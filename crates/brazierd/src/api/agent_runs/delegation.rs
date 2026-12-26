use super::*;
mod recovery;
use crate::agent_harness::report::{self, ChildReport};
use crate::agent_worktree::{self, WorktreeInfo};
pub use recovery::recover_delegations;

pub(super) fn is_control(name: &str) -> bool {
    crate::agent_tools::SUBAGENT_CONTROLS.contains(&name)
}

pub(super) fn report_ids(value: &Value) -> Vec<&str> {
    value["reports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["childRunId"].as_str())
        .collect()
}

pub(super) struct Team {
    changes: Arc<SummaryMutex<report::Changes>>,
    jobs: SummaryMutex<Vec<Arc<Job>>>,
    slots: Arc<Semaphore>,
    models: SummaryMutex<HashMap<String, Arc<ModelSlots>>>,
}

impl Team {
    pub(super) fn new(profile: Option<&model_settings::TextProfile>) -> Self {
        Self {
            changes: Default::default(),
            jobs: Default::default(),
            slots: Arc::new(Semaphore::new(subagent::limit(profile))),
            models: Default::default(),
        }
    }

    pub(super) async fn close(&self) {
        // Let supervisors finish a merge or persist a retained checkout.
        // The drop guard still cancels a worker that fails to acknowledge.
        let jobs = self.jobs();
        for job in &jobs {
            job.mailbox.send_modify(|m| m.stopped = true);
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(4),
            join_all(jobs.iter().map(|job| job.wait())),
        )
        .await;
        self.jobs.lock().unwrap().clear();
    }

    pub(super) fn include_changes(&self, summary: &mut RunSummary) {
        for path in self.changes.lock().unwrap().paths() {
            if !summary.files_changed.contains(path) {
                summary.files_changed.push(path.clone());
            }
        }
    }

    pub(super) fn has_unread(&self) -> bool {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .any(|j| !j.mailbox.borrow().delivered)
    }

    fn jobs(&self) -> Vec<Arc<Job>> {
        self.jobs.lock().unwrap().clone()
    }
}

pub(super) type Mailbox = watch::Sender<Progress>;

#[derive(Default)]
pub(super) struct Progress {
    run_id: Option<String>,
    status: String,
    pub(super) pending: Vec<String>,
    report: Option<ChildReport>,
    delivered: bool,
    pub(super) stopped: bool,
}

pub(super) fn take_messages(mailbox: &Mailbox) -> Option<String> {
    let mut text = None;
    mailbox.send_if_modified(|m| {
        if m.pending.is_empty() {
            return false;
        }
        text = Some(std::mem::take(&mut m.pending).join("\n\n"));
        true
    });
    text
}

struct Job {
    inbox: Arc<Mutex<()>>,
    id: String,
    role: subagent::Role,
    model: String,
    name: String,
    task: String,
    mailbox: Mailbox,
    supervisor: tokio::task::AbortHandle,
}

// A supervisor owns the ChildRun guard. Dropping the parent's registry cancels
// running children and discards queued work, including on a failed parent turn.
impl Drop for Job {
    fn drop(&mut self) {
        self.supervisor.abort();
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ChildAction {
    Message {
        message: String,
        #[serde(default, rename = "childRunId")]
        child_run_id: Option<String>,
    },
    Stop {
        #[serde(default, rename = "childRunId")]
        child_run_id: Option<String>,
    },
}

/// Operate on a live child without handing the paired client a second runner.
/// Match the exact generation shown on the phone, including the queued state.
pub(super) async fn manage(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session, run, child)): Path<(String, String, String)>,
    Json(action): Json<ChildAction>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_inference(&auth)?;
    authorized_agent_session(&state, &auth, &session).await?;
    let team = state
        .agent_runs
        .active
        .lock()
        .await
        .get(&session)
        .filter(|a| a.id == run && !*a.cancel.borrow())
        .and_then(|a| a.team.upgrade())
        .ok_or_else(|| ApiError::conflict("Parent run is no longer active."))?;
    let job = find_job(&team.jobs(), &json!(child))?;
    let _inbox = job.inbox.lock().await;
    let expected = match &action {
        ChildAction::Message { child_run_id, .. } | ChildAction::Stop { child_run_id } => {
            child_run_id.as_ref()
        }
    };
    {
        let current = job.mailbox.borrow();
        if current.stopped || current.report.is_some() || current.run_id.as_ref() != expected {
            return Err(ApiError::conflict(
                "The child changed. Refresh before trying again.",
            ));
        }
    }
    match action {
        ChildAction::Stop { .. } => job.stop(&state, &run).await?,
        ChildAction::Message { message, .. } => {
            let trimmed = message.trim();
            if trimmed.is_empty() || trimmed.len() > 65536 {
                return Err(ApiError::bad_request(
                    "Provide a nonempty message up to 64 KiB.",
                ));
            }
            job.enqueue(&state, &run, trimmed).await?;
            state.agent_runs.changed.notify_waiters();
        }
    }
    Ok((StatusCode::ACCEPTED, Json(job.describe())))
}

impl Job {
    async fn enqueue(&self, state: &AppState, parent: &str, message: &str) -> ApiResult<()> {
        {
            let current = self.mailbox.borrow();
            if current.stopped {
                return Err(ApiError::bad_request("Child stopped."));
            }
            if current.pending.len() >= 8 {
                return Err(ApiError::bad_request("Child stopped or inbox full."));
            }
        }
        state
            .db
            .enqueue_delegation(parent, &self.id, message)
            .await
            .map_err(ApiError::bad_request)?;
        if !self.mailbox.send_if_modified(|m| {
            if m.stopped || m.pending.len() >= 8 {
                return false;
            }
            if m.report.take().is_some() {
                m.run_id = None;
                m.status = "queued".into();
            }
            m.delivered = false;
            m.pending.push(message.into());
            true
        }) {
            return Err(ApiError::bad_request("Child stopped or inbox full."));
        }

        Ok(())
    }
    async fn stop(&self, state: &AppState, parent: &str) -> ApiResult<()> {
        state
            .db
            .stop_delegation(parent, &self.id)
            .await
            .map_err(ApiError::internal)?;
        self.mailbox.send_modify(|m| {
            m.stopped = true;
            m.pending.clear();
        });
        Ok(())
    }

    fn describe(&self) -> Value {
        let m = self.mailbox.borrow();
        json!({"agent_id":self.id,"name":self.name,"role":self.role.name(),"model":self.model,"task":self.task,"status":m.status,"pending":m.pending.len()})
    }

    async fn wait(&self) {
        let mut receiver = self.mailbox.subscribe();
        let _ = receiver
            .wait_for(|m| m.report.is_some() && m.pending.is_empty())
            .await;
    }
}

// Lease the same KV slot for all tool rounds of a child. The guard releases
// the slot even when the supervisor is cancelled in the middle of inference.
struct ModelSlots(Vec<Mutex<u32>>);

impl ModelSlots {
    fn new(limit: usize, dedicated: bool) -> Self {
        Self(
            (1..=limit)
                .map(|i| Mutex::new(if dedicated { i as u32 } else { 0 }))
                .collect(),
        )
    }

    async fn acquire(&self) -> tokio::sync::MutexGuard<'_, u32> {
        futures::future::select_all(self.0.iter().map(|slot| Box::pin(slot.lock())))
            .await
            .0
    }
}

struct Supervisor {
    name: String,
    inbox: Arc<Mutex<()>>,
    source: Option<String>,
    changes: Arc<SummaryMutex<report::Changes>>,
    state: AppState,
    auth: AuthContext,
    parent_run: AgentRunRecord,
    child: AgentSessionRecord,
    call_id: String,
    role: subagent::Role,
    mailbox: Mailbox,
    slots: Arc<Semaphore>,
    shared_generation: bool,
    model_slots: Arc<ModelSlots>,
}

impl Supervisor {
    async fn emit_event(&self, kind: &str, fields: Value) -> ApiResult<()> {
        self.state
            .db
            .append_agent_run_event(&self.parent_run, kind, fields, None, RunUpdate::Event)
            .await
            .map_err(ApiError::internal)?;
        self.state.agent_runs.changed.notify_waiters();
        Ok(())
    }

    async fn supervise(self, mut task: String, mut saved: Option<Value>) {
        struct ExitGuard(Mailbox, String);
        impl Drop for ExitGuard {
            fn drop(&mut self) {
                self.0.send_modify(|m| {
                    m.stopped = true;
                    m.pending.clear();
                    if m.report.is_none() {
                        let mut report = ChildReport::new(
                            "failed",
                            "Subagent supervisor exited unexpectedly.".into(),
                            &[],
                        );
                        report.agent_id = self.1.clone();
                        m.status = report.status.clone();
                        m.report = Some(report);
                    }
                });
            }
        }
        let _exit_guard = ExitGuard(self.mailbox.clone(), self.child.id.clone());
        let mut updates = self.mailbox.subscribe();
        loop {
            let result = self.run_task(&task, saved.take()).await;
            let mut report =
                result.unwrap_or_else(|error| ChildReport::new("failed", error.message, &[]));
            report.agent_id = self.child.id.clone();
            if report.child_run_id.is_empty() {
                let fields = json!({"childSessionId":self.child.id,"name":self.name,"parentRunId":self.parent_run.id,
                    "status":report.status,"summary":report.summary,"error":report.summary,"report":report,
                    "recoveryState":if report.status=="cancelled" && report.worktree_path.is_none() {"cancelled"} else {"needs-review"}});
                if let Err(error) = self.patch(fields.clone()).await {
                    tracing::error!(error=%error.message,"failed to record child failure");
                }
                let _ = self.emit_event("subagent-completed", fields).await;
            }
            self.changes.lock().unwrap().record(&report);
            let inbox = self.inbox.lock().await;
            let retained = report.worktree_path.is_some() && report.status != "partial";
            if retained {
                let _ = self
                    .state
                    .db
                    .stop_delegation(&self.parent_run.id, &self.child.id)
                    .await;
            }
            self.mailbox.send_modify(|m| {
                if retained {
                    m.stopped = true;
                }
                if m.stopped {
                    m.pending.clear();
                }
                if m.pending.is_empty() {
                    m.status = report.status.clone();
                    m.report = Some(report);
                } else {
                    m.run_id = None;
                    m.status = "queued".into();
                }
            });
            drop(inbox);
            if updates
                .wait_for(|m| m.stopped || !m.pending.is_empty())
                .await
                .is_err()
                || self.mailbox.borrow().stopped
            {
                return;
            }
            let Some(next) = take_messages(&self.mailbox) else {
                return;
            };
            task = next;
        }
    }

    async fn run_task(&self, prompt: &str, saved: Option<Value>) -> ApiResult<ChildReport> {
        // A partial writer must continue in its existing checkout. Only reuse
        // the writer metadata, never replay the already delivered report.
        let saved = match saved {
            Some(row) => row,
            None if !self.role.read_only() => {
                let rows = self
                    .state
                    .db
                    .delegations(&self.parent_run.id)
                    .await
                    .map_err(ApiError::internal)?;
                let row = rows
                    .iter()
                    .find(|row| row["agent_id"] == self.child.id)
                    .ok_or_else(|| ApiError::conflict("Missing delegated writer."))?;
                json!({"writer":row["writer"]})
            }
            None => Value::Null,
        };
        if saved["report"].is_object()
            && saved["status"] != "running"
            && saved["pending"].as_array().is_none_or(Vec::is_empty)
        {
            return recovery::read_report(&saved);
        }
        let mut stop = self.mailbox.subscribe();
        let permits = async {
            let model = self.model_slots.acquire().await;
            let global = self.slots.acquire().await.map_err(ApiError::internal)?;
            Ok::<_, ApiError>((model, global))
        };
        let (slot, _permit) = tokio::select! {
            biased;
            _=stop.wait_for(|m|m.stopped)=>return Ok(ChildReport::new("cancelled","Cancelled before launch.".into(),&[])),
            result=permits=>result?,
        };
        let child = &self.child;
        let model = &child.model;
        let auth = current_auth(&self.state, &self.auth).await?;
        require_inference(&auth)?;
        let previous = self.previous_run(&saved).await?;
        let writer = self.workspace(&saved, previous.is_some()).await?;
        if let Some(run) = &previous
            && run.status != "interrupted"
        {
            return self.finish_child(run, prompt, writer).await;
        }
        let child_run = {
            let _inbox = self.inbox.lock().await;
            // A stop can arrive while waiting for the workspace or creating a checkout.
            if self.mailbox.borrow().stopped {
                let mut report =
                    ChildReport::new("cancelled", "Cancelled before launch.".into(), &[]);
                report.worktree_path = writer.map(|w| w.path);
                return Ok(report);
            }
            let mut active = self.state.agent_runs.active.lock().await;
            self.state.agent_runs.require_running()?;
            let mode = if previous.is_some() {
                RunMode::Resume
            } else {
                RunMode::Start
            };
            let run = if let Some(run) = previous {
                self.state.db.resume_agent_run(&run).await
            } else {
                self.state
                    .db
                    .create_delegated_run(
                        &self.parent_run.id,
                        &child.id,
                        &auth.user_id,
                        &Uuid::new_v4().to_string(),
                    )
                    .await
            }
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::conflict("Could not start the delegated run."))?;
            let queued = if matches!(mode, RunMode::Start) {
                take_messages(&self.mailbox)
            } else {
                None
            };
            let effective_prompt = match queued {
                Some(extra) if !extra.trim().is_empty() && extra.trim() != prompt.trim() => {
                    format!("{prompt}\n\n{extra}")
                }
                _ => prompt.to_owned(),
            };
            self.mailbox.send_modify(|m| {
                m.run_id = Some(run.id.clone());
                m.status = "running".into();
            });
            let cancel = launch(
                &self.state,
                auth,
                &mut active,
                run.clone(),
                mode,
                Some(Delegation {
                    parent_run: self.parent_run.id.clone(),
                    inbox: self.inbox.clone(),
                    parent: self.parent_run.session_id.clone(),
                    task: effective_prompt.clone(),
                    role: self.role,
                    slot: *slot,
                    mailbox: self.mailbox.clone(),
                }),
            );
            (run, ChildRun(cancel), effective_prompt)
        };
        let (run, cancel_on_drop, effective_prompt) = child_run;
        self.patch(json!({"recoveryState":"running", "sharedGeneration":self.shared_generation, "task":effective_prompt,"report":null,"summary":null,"error":null})).await?;
        self.emit_event(
            "subagent-started",
            json!({
                "parentSessionId": self.parent_run.session_id,
                "parentRunId": self.parent_run.id,
                "toolCallId": self.call_id,
                "childSessionId": child.id,
                "name": self.name,
                "childRunId": run.id,
                "model": model,
                "prompt": effective_prompt,
                "task": effective_prompt,
                "sharedGeneration":self.shared_generation,
                "status": "running","recoveryState":"running","role":self.role.name(),"worktreePath":writer.as_ref().map(|w|&w.path),
            }),
        )
        .await?;
        let mut usage_sequence = 0;
        let mut usage = Value::Null;
        let mut last_progress: Option<Value> = None;
        let completed = loop {
            let notify = self.state.agent_runs.changed.notified();
            tokio::pin!(notify);
            notify.as_mut().enable();
            let current = self
                .state
                .db
                .agent_run(&child.id, &run.id)
                .await
                .map_err(ApiError::internal)?
                .ok_or_else(|| ApiError::not_found("Delegated run not found."))?;
            let executions = self
                .state
                .db
                .list_tool_executions(&child.id)
                .await
                .unwrap_or_default();
            let pending = self
                .state
                .db
                .pending_approvals(&child.id)
                .await
                .unwrap_or_default();
            let tool_activity: Vec<Value> = executions
                .iter()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|execution| {
                    json!({
                        "tool": execution.tool,
                        "toolCallId": execution.tool_call_id,
                        "status": execution.status,
                        "environment": execution.environment,
                        "error": execution.error,
                    })
                })
                .collect();
            let approvals: Vec<Value> = pending
                .iter()
                .map(|approval| {
                    json!({
                        "approvalId": approval.id,
                        "tool": approval.tool,
                        "risk": approval.risk,
                        "status": approval.status,
                        "summary": approval.summary,
                        "environment": approval.environment,
                        "execution_location": approval.execution_location,
                    })
                })
                .collect();
            // Consume each durable turn once, including turns completed between polls.
            loop {
                let events = self
                    .state
                    .db
                    .agent_run_events(&run.id, usage_sequence)
                    .await
                    .map_err(ApiError::internal)?;
                if events.is_empty() {
                    break;
                }
                let before = usage_sequence;
                for event in events {
                    usage_sequence =
                        usage_sequence.max(event["sequence"].as_i64().unwrap_or_default());
                    if event["type"] == "token-usage" {
                        for field in ["promptTokens", "completionTokens"] {
                            if let Some(count) = event[field].as_u64() {
                                usage[field] = json!(
                                    usage[field]
                                        .as_u64()
                                        .unwrap_or_default()
                                        .saturating_add(count)
                                );
                            }
                        }
                    }
                }
                if before == usage_sequence {
                    break;
                }
            }
            let progress = json!({
                "usage": usage,
                "parentSessionId": self.parent_run.session_id,
                "parentRunId": self.parent_run.id,
                "toolCallId": self.call_id,
                "childSessionId": child.id,
                "name": self.name,
                "childRunId": run.id,
                "model": model,
                "prompt": effective_prompt,
                "task": effective_prompt,
                "status": current.status,
                "approvalId": current.approval_id,
                "error": current.error,
                "toolCount": executions.len(),
                "toolActivity": tool_activity,
                "approvals": approvals,
            });
            if last_progress.as_ref() != Some(&progress) {
                self.patch(json!({"usage": usage, "approvals":progress["approvals"],"toolActivity":progress["toolActivity"],
                    "toolCount":progress["toolCount"],"approvalId":current.approval_id})).await?;
                self.emit_event("subagent-progress", progress.clone())
                    .await?;
                last_progress = Some(progress);
            }
            if !matches!(current.status.as_str(), "running" | "awaiting-approval") {
                break current;
            }
            self.mailbox
                .send_modify(|m| m.status = current.status.clone());
            tokio::select! {
                // Every streaming run shares this signal. Pause so a burst of
                // text costs one poll instead of one per event.
                _=async { notify.await; tokio::time::sleep(Duration::from_millis(100)).await }=>{},
                _ = stop.wait_for(|m| m.stopped), if !*cancel_on_drop.0.borrow() => {
                    cancel_on_drop.0.send_replace(true);
                }
            }
        };
        self.finish_child(&completed, prompt, writer).await
    }

    async fn finish_child(
        &self,
        completed: &AgentRunRecord,
        prompt: &str,
        writer: Option<WorktreeInfo>,
    ) -> ApiResult<ChildReport> {
        let child = &self.child;
        let run = completed;
        let model = &child.model;
        let (status, summary) = match completed.status.as_str() {
            "completed" => {
                let messages = self
                    .state
                    .db
                    .agent_messages(&child.id)
                    .await
                    .map_err(ApiError::internal)?;
                let partial = messages
                    .last()
                    .is_some_and(|m| m.payload["partial"] == true);
                (
                    if partial { "partial" } else { "completed" },
                    subagent::summary(messages.into_iter().map(|message| message.payload)),
                )
            }
            "cancelled" => ("cancelled", "Subagent was cancelled.".into()),
            _ => (
                "failed",
                format!(
                    "Subagent failed: {}",
                    completed
                        .error
                        .as_deref()
                        .unwrap_or("the child run was interrupted")
                ),
            ),
        };
        let mut report = report::load(&self.state.db, &run.id, status, summary)
            .await
            .map_err(ApiError::internal)?;
        report.agent_id = child.id.clone();
        report.child_run_id = run.id.clone();
        let retained_writer = if status == "partial" {
            json!(&writer)
        } else {
            Value::Null
        };
        let recovery = self.integrate(&mut report, writer).await?;
        self.patch(json!({
            "status":report.status, "summary":report.summary, "report":report,
            "allPaths":report.all_paths, "recoveryState":recovery,
            "worktreePath":report.worktree_path, "approvals":[], "approvalId":null,
            "writer":retained_writer, "error":if report.status=="completed"{None}else{Some(&report.summary)}
        }))
        .await?;
        self.emit_event(
            "subagent-completed",
            json!({
                "parentSessionId": self.parent_run.session_id,
                "parentRunId": self.parent_run.id,
                "toolCallId": self.call_id,
                "childSessionId": child.id,
                "name": self.name,
                "childRunId": run.id,
                "model": model,
                "prompt": prompt,
                "task": prompt,
                "status": report.status, "recoveryState":recovery,"worktreePath":report.worktree_path,
                "summary": report.summary, "report": report,
                "error": if report.status=="completed" {None} else {Some(&report.summary)},
            }),
        )
        .await?;
        Ok(report)
    }
}

impl Runner<'_> {
    async fn spawn_batch(
        &self,
        auth: &AuthContext,
        parent: &AgentSessionRecord,
        call: &Call,
    ) -> ApiResult<Value> {
        let profiles = model_settings::load(&self.state.data_dir);
        let batch = subagent::batch(&call.arguments, profiles.text(&parent.model), &parent.model)
            .map_err(ApiError::bad_request)?;
        let model = subagent::route_model(&self.run.model, &parent.model, batch.model);
        let Json(config) = agent_system_prompt(
            State(self.state.clone()),
            Extension(auth.clone()),
            Path(parent.id.clone()),
        )
        .await?;
        let names = config["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| {
                !is_control(name)
                    && (parent.runtime_id == crate::agent_types::AGENT_RUNTIME_HEAVY
                        || is_light_mode_tool(name))
            })
            .filter(|name| !batch.role.read_only() || read_only_tool(name));
        let tools = subagent::child_tools(names);
        let mut jobs: Vec<Arc<Job>> = Vec::new();
        let launch_result: ApiResult<()> = async {
            for (index, prompt) in batch.prompts.iter().enumerate() {
                let mut settings = parent.permission_settings;
                settings.auto_approve_host_actions = false;
                let child = self
                    .state
                    .db
                    .create_agent_session_owned(
                        CreateAgentSession {
                            title: Some("Subagent".into()),
                            workspace_path: parent.workspace_path.clone(),
                            model: model.clone(),
                            runtime_id: Some(parent.runtime_id.clone()),
                            permission_mode: Some(match parent.permission_mode {
                                AgentPermissionMode::SkipPermissions => AgentPermissionMode::Ask,
                                mode => mode,
                            }),
                            permission_settings: Some(settings),
                            enabled_tools: Some(tools.to_vec()),
                            confine_to_worktree: false,
                            confirm_elevated_permissions: false,
                            computer_use_targets: None,
                        },
                        auth.decision_actor_id(),
                        &auth.user_id,
                    )
                    .await
                    .map_err(ApiError::internal)?;
                let name = batch
                    .names
                    .get(index)
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| brazier_protocol::agent_types::subagent_name(&child.id));
                self.state
                    .db
                    .update_agent_session(
                        &child.id,
                        UpdateAgentSession {
                            title: Some(name.clone()),
                            runtime_metadata: Some(subagent::metadata(
                                &parent.id,
                                parent.runtime_metadata.as_ref(),
                            )),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(ApiError::internal)?;

                let saved = json!({"name":name,"initialTask":prompt,"task":prompt,"role":batch.role.name(),"model":model,
                  "status":"queued","recoveryState":"queued","toolCallId":call.id,"parentRunId":self.run.id,
                  "parentSessionId":parent.id,"childSessionId":child.id,"source":parent.workspace_path,
                  "actor":auth.decision_actor_id(),"user":auth.user_id,"batchSize":batch.prompts.len()});
                self.state
                    .db
                    .patch_delegation(&self.run.id, &child.id, saved.clone())
                    .await
                    .map_err(ApiError::internal)?;
                self.emit_event(
                    "subagent-queued",
                    json!({
                        "childSessionId":child.id,"parentRunId":self.run.id,"parentSessionId":parent.id,
                        "toolCallId":call.id,"name":name,"task":prompt,"role":batch.role.name(),"model":model,
                        "status":"queued","recoveryState":"queued"
                    }),
                )
                .await?;
                jobs.push(
                    self.register_child(auth, child, batch.role, saved, false)
                        .await,
                );
            }
            Ok(())
        }
        .await;
        if let Err(err) = launch_result {
            for job in &jobs {
                job.supervisor.abort();
            }
            return Err(err);
        }
        if batch.background {
            return Ok(describe(&jobs));
        }
        join_all(jobs.iter().map(|j| j.wait())).await;
        Ok(self.reports(&jobs))
    }

    async fn register_child(
        &self,
        auth: &AuthContext,
        child: AgentSessionRecord,
        role: subagent::Role,
        saved: Value,
        delivered: bool,
    ) -> Arc<Job> {
        let model = child.model.clone();
        let profiles = model_settings::load(&self.state.data_dir);
        let prompt = saved["task"].as_str().unwrap_or_default().to_string();
        let residency = self.state.runtime.loaded_model_residency(&model).await;
        let limit = subagent::concurrency(
            subagent::limit(profiles.text(&self.run.model)),
            profiles.text(&model),
            &model,
            &residency,
        );
        let dedicated = brazier_runtime::remote::is_remote_model(&model)
            || (model == self.run.model
                && residency.backend == "llama.cpp"
                && residency
                    .parallel_slots
                    .is_some_and(|slots| slots as usize > limit));
        // Only the current server's slot count is known. A different
        // model may load with fewer slots than its configured maximum.
        let shared = residency.backend == "llama.cpp"
            && model == self.run.model
            && residency.parallel_slots == Some(1);
        let limit = if residency.backend == "llama.cpp"
            && residency.parallel_slots.is_some()
            && !dedicated
            && !shared
        {
            1
        } else {
            limit
        };
        let model_slots = self
            .team
            .models
            .lock()
            .unwrap()
            .entry(model.clone())
            .or_insert_with(|| Arc::new(ModelSlots::new(limit, dedicated)))
            .clone();
        let mailbox = watch::Sender::new(Progress {
            status: saved["status"].as_str().unwrap_or("queued").into(),
            delivered,
            stopped: saved["stopped"] == true,
            pending: if saved["status"] == "running" {
                serde_json::from_value(saved["pending"].clone()).unwrap_or_default()
            } else {
                vec![]
            },
            ..Default::default()
        });
        let id = child.id.clone();
        let inbox = Arc::new(Mutex::new(()));
        let name = saved["name"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| brazier_protocol::agent_types::subagent_name(&child.id));
        let supervisor = Supervisor {
            name: name.clone(),
            source: saved["source"].as_str().map(str::to_string),
            inbox: inbox.clone(),
            changes: self.team.changes.clone(),
            state: self.state.clone(),
            auth: auth.clone(),
            parent_run: self.run.clone(),
            child,
            call_id: saved["toolCallId"].as_str().unwrap_or_default().into(),
            role,
            mailbox: mailbox.clone(),
            slots: self.team.slots.clone(),
            shared_generation: shared,
            model_slots: model_slots.clone(),
        };
        let handle = tokio::spawn(supervisor.supervise(prompt.clone(), Some(saved)));
        let job = Arc::new(Job {
            name,
            inbox,
            id,
            role,
            model: model.clone(),
            task: prompt.chars().take(100).collect(),
            mailbox,
            supervisor: handle.abort_handle(),
        });
        self.team.jobs.lock().unwrap().push(job.clone());
        job
    }

    fn reports(&self, jobs: &[Arc<Job>]) -> Value {
        let mut reports = Vec::new();
        for job in jobs {
            job.mailbox.send_modify(|m| {
                if let Some(report) = &m.report {
                    reports.push(report.clone());
                    m.delivered = true;
                }
            });
        }
        let parent = self.summary.lock().unwrap().files_changed.clone();
        let mut result = self.team.changes.lock().unwrap().batch(&reports, &parent);
        result["agents"] = describe(jobs)["agents"].take();
        result
    }

    pub(super) async fn collect_background(&self) -> Value {
        let jobs = self
            .team
            .jobs()
            .into_iter()
            .filter(|job| !job.mailbox.borrow().delivered)
            .collect::<Vec<_>>();
        join_all(jobs.iter().map(|j| j.wait())).await;
        self.reports(&jobs)
    }

    // A new parent turn owns a fresh inbox. Never replay a previous task,
    // pending guidance, or a report when reattaching a historical child.
    async fn restart_child(
        &self,
        parent: &AgentSessionRecord,
        id: &Value,
        message: &str,
        call: &Call,
    ) -> ApiResult<()> {
        let history = self
            .state
            .db
            .session_delegations(&parent.id)
            .await
            .map_err(ApiError::internal)?;
        let prior = history
            .iter()
            .rev()
            .find(|r| r["childSessionId"] == *id && id.is_string())
            .ok_or_else(|| ApiError::bad_request("Unknown child ID for this session."))?;
        let run = prior["parentRunId"].as_str().unwrap_or_default();
        if run == self.run.id
            || !matches!(
                prior["status"].as_str(),
                Some("completed" | "failed" | "cancelled" | "partial")
            )
        {
            return Err(ApiError::conflict("Child is not available for restart."));
        }
        let row = self
            .state
            .db
            .delegations(run)
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .find(|r| r["agent_id"] == *id)
            .ok_or_else(|| ApiError::conflict("Child no longer available."))?;
        recovery::validate_child(self.state, &self.auth, parent, &row).await?;
        let child = authorized_agent_session(self.state, &self.auth, id.as_str().unwrap()).await?;
        let mut settings = parent.permission_settings;
        settings.auto_approve_host_actions = false;
        let mode = match parent.permission_mode {
            AgentPermissionMode::SkipPermissions => AgentPermissionMode::Ask,
            mode => mode,
        };
        if child.runtime_id != parent.runtime_id
            || child.permission_mode != mode
            || json!(child.permission_settings) != json!(settings)
            || parent.enabled_tools.as_ref().is_some_and(|tools| {
                child
                    .enabled_tools
                    .as_ref()
                    .is_none_or(|old| old.iter().any(|t| !tools.contains(t)))
            })
        {
            return Err(ApiError::conflict(
                "Child permissions changed. Spawn a new child.",
            ));
        }
        let role = recovery::role(&row)?;
        let saved = json!({"name":row["name"],"initialTask":message,"task":message,"role":role.name(),"model":child.model,
            "status":"queued","recoveryState":"queued","toolCallId":call.id,"parentRunId":self.run.id,
            "parentSessionId":parent.id,"childSessionId":child.id,"source":parent.workspace_path,
            "actor":self.auth.decision_actor_id(),"user":self.auth.user_id,"batchSize":1,"writer":row["writer"],"worktreePath":row["worktreePath"]});
        self.state
            .db
            .patch_delegation(&self.run.id, &child.id, saved.clone())
            .await
            .map_err(ApiError::internal)?;
        self.emit_event("subagent-queued", json!({
            "childSessionId":child.id,"parentRunId":self.run.id,"parentSessionId":parent.id,
            "toolCallId":call.id,"name":row["name"],"task":message,"role":role.name(),"model":child.model,
            "status":"queued","recoveryState":"queued"
        })).await?;
        self.register_child(&self.auth, child, role, saved, false)
            .await;
        Ok(())
    }

    async fn control(&self, parent: &AgentSessionRecord, call: &Call) -> ApiResult<Value> {
        let args = &call.arguments;
        let mut jobs = self.team.jobs();
        match call.name.as_str() {
            "list_agents" => {
                let mut agents = jobs.iter().map(|j| j.describe()).collect::<Vec<_>>();
                let mut seen = jobs.iter().map(|j| j.id.clone()).collect::<HashSet<_>>();
                for row in self
                    .state
                    .db
                    .session_delegations(&parent.id)
                    .await
                    .map_err(ApiError::internal)?
                    .into_iter()
                    .rev()
                {
                    if let Some(id) = row["childSessionId"].as_str()
                        && seen.insert(id.to_owned())
                    {
                        agents.push(json!({"agent_id":id,"name":row["name"],"model":row["model"],"role":row["role"],
                            "task":row["task"].as_str().unwrap_or_default().chars().take(100).collect::<String>(),
                            "status":row["status"],"historical":true,"recoveryState":row["recoveryState"]}));
                    }
                }
                Ok(json!({"agents":agents}))
            }
            "wait_agent" => {
                if let Some(ids) = args.get("agent_ids") {
                    let ids = ids
                        .as_array()
                        .filter(|v| !v.is_empty() && v.len() <= jobs.len())
                        .ok_or_else(|| {
                            ApiError::bad_request(
                                "Expected a nonempty array of distinct child IDs.",
                            )
                        })?;
                    if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
                        return Err(ApiError::bad_request("Duplicate child ID."));
                    }
                    jobs = ids
                        .iter()
                        .map(|id| find_job(&jobs, id))
                        .collect::<ApiResult<_>>()?;
                } else {
                    let undelivered: Vec<_> = jobs
                        .iter()
                        .filter(|job| !job.mailbox.borrow().delivered)
                        .cloned()
                        .collect();
                    if !undelivered.is_empty() {
                        jobs = undelivered;
                    }
                }
                let ms = match args.get("timeout_ms") {
                    None => 30000,
                    Some(v) => v
                        .as_u64()
                        .filter(|n| (1..=300000).contains(n))
                        .ok_or_else(|| ApiError::bad_request("timeout_ms must be 1 to 300000."))?,
                };
                let timed_out = tokio::time::timeout(
                    Duration::from_millis(ms),
                    join_all(jobs.iter().map(|j| j.wait())),
                )
                .await
                .is_err();
                let mut result = self.reports(&jobs);
                result["timed_out"] = json!(timed_out);
                Ok(result)
            }
            "send_message" => {
                let message = args["message"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 65536)
                    .ok_or_else(|| {
                        ApiError::bad_request("Provide a nonempty message up to 64 KiB.")
                    })?;
                let Ok(job) = find_job(&jobs, &args["agent_id"]) else {
                    self.restart_child(parent, &args["agent_id"], message, call)
                        .await?;
                    return Ok(json!({"agent_id":args["agent_id"],"queued":true}));
                };
                let _inbox = job.inbox.lock().await;
                job.enqueue(self.state, &self.run.id, message).await?;
                Ok(json!({"agent_id":job.id,"queued":true}))
            }
            "stop_agent" => {
                let job = find_job(&jobs, &args["agent_id"])?;
                {
                    let _inbox = job.inbox.lock().await;
                    job.stop(self.state, &self.run.id).await?;
                }
                job.wait().await;
                Ok(self.reports(&[job]))
            }
            _ => Err(ApiError::bad_request("Unknown delegation tool.")),
        }
    }

    pub(super) async fn delegate(
        &self,
        auth: &AuthContext,
        parent: &AgentSessionRecord,
        call: &Call,
        mut fields: Value,
    ) -> ApiResult<(String, bool)> {
        if self.delegation.is_some() || is_subagent_session(parent.runtime_metadata.as_ref()) {
            return self
                .tool_failure(fields, "Subagents cannot manage other agents.".into(), true)
                .await;
        }
        fields["sandbox"] = json!(self.state.agent_broker.backend().describe_host(None));
        self.emit_event("tool-started", fields.clone()).await?;
        let start = Instant::now();
        let result = if call.name == subagent::TOOL {
            self.spawn_batch(auth, parent, call).await
        } else {
            self.control(parent, call).await
        };
        fields["durationMs"] = json!(start.elapsed().as_millis() as u64);
        let value = match result {
            Ok(v) => v,
            Err(e) => return self.tool_failure(fields, e.message, false).await,
        };
        let output = value.to_string();
        if call.name == subagent::TOOL
            && value["reports"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v["status"] != "completed"))
        {
            return self.tool_failure(fields, output, false).await;
        }
        fields["output"] = json!(output);
        fields["truncated"] = json!(value["truncated"] == true);
        self.emit_event("tool-completed", fields).await?;
        Ok((output, false))
    }
}

pub(super) fn read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "skill"
            | "ls"
            | "grep"
            | "find"
            | "workspace_info"
            | "fs_list"
            | "fs_read"
            | "doc_read"
            | "fs_stat"
            | "fs_search"
            | "fs_find"
            | "fs_read_many"
            | "fs_tree"
            | "git_status"
            | "git_diff"
            | "git_show"
            | "git_log"
            | "git_blame"
            | "git_grep"
            | "git_branch"
            | "git_tags"
            | "git_diff_check"
            | "code_symbols"
            | "knowledge_sources"
            | "knowledge_search"
            | "knowledge_read"
            | "knowledge_query"
            | "knowledge_entity"
            | "wikipedia"
            | "web_search"
            | "web_fetch"
    )
}

fn describe(jobs: &[Arc<Job>]) -> Value {
    json!({"agents":jobs.iter().map(|job|job.describe()).collect::<Vec<_>>()})
}

fn find_job(jobs: &[Arc<Job>], id: &Value) -> ApiResult<Arc<Job>> {
    jobs.iter()
        .find(|j| Some(j.id.as_str()) == id.as_str())
        .cloned()
        .ok_or_else(|| ApiError::bad_request("Unknown child ID for this parent run."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slots_are_distinct_and_released_on_drop() {
        let slots = ModelSlots::new(2, true);
        let a = slots.acquire().await;
        let b = slots.acquire().await;
        assert_eq!((*a, *b), (1, 2));
        drop(a);
        assert_eq!(*slots.acquire().await, 1);
        let shared = ModelSlots::new(2, false);
        let first = shared.acquire().await;
        let second = tokio::time::timeout(Duration::from_secs(1), shared.acquire())
            .await
            .unwrap();
        assert_eq!((*first, *second), (0, 0));
    }

    #[test]
    fn messages_drain_in_order_once() {
        let mailbox = watch::Sender::new(Progress {
            pending: vec!["one".into(), "two".into()],
            ..Default::default()
        });
        assert_eq!(take_messages(&mailbox).as_deref(), Some("one\n\ntwo"));
        assert!(take_messages(&mailbox).is_none());
    }
}
