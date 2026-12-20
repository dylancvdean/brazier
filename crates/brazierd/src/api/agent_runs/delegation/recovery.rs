//! Durable child state. A run may restart inference, never an unacknowledged
//! command or a patch whose application could have been interrupted.
use super::*;
use std::path::Path as FsPath;

impl Supervisor {
    pub(super) async fn patch(&self, fields: Value) -> ApiResult<()> {
        self.state
            .db
            .patch_delegation(&self.parent_run.id, &self.child.id, fields)
            .await
            .map_err(ApiError::internal)
    }

    pub(super) async fn previous_run(&self, row: &Value) -> ApiResult<Option<AgentRunRecord>> {
        if row["status"] != "running" {
            return Ok(None);
        }
        let run = self
            .state
            .db
            .agent_run(
                &self.child.id,
                row["childRunId"].as_str().unwrap_or_default(),
            )
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::conflict("Missing delegated run."))?;
        if run.is_live() || run.status == "interrupted" && !run.can_resume {
            return Err(ApiError::conflict(
                "Child requires review before another action.",
            ));
        }
        Ok(Some(run))
    }

    pub(super) async fn workspace(
        &self,
        row: &Value,
        resuming: bool,
    ) -> ApiResult<Option<WorktreeInfo>> {
        let Some(source) = self.source.as_deref().filter(|_| !self.role.read_only()) else {
            return Ok(None);
        };
        let _guard = self
            .state
            .agent_runs
            .workspace_lock(source)
            .lock_owned()
            .await;
        let path = FsPath::new(source);
        if validate_workspace_path(&self.state, source)? != path {
            return Err(ApiError::conflict("Workspace was redirected."));
        }
        let writer = if row["writer"].is_object() {
            let info: WorktreeInfo =
                serde_json::from_value(row["writer"].clone()).map_err(ApiError::internal)?;
            if FsPath::new(&info.source_path).canonicalize().ok() != path.canonicalize().ok() {
                return Err(ApiError::conflict("The delegation source changed."));
            }
            agent_worktree::writer_patch(&info)
                .await
                .map_err(ApiError::internal)?;
            info
        } else if !resuming && agent_worktree::is_git_root(path).await {
            let info = agent_worktree::create_writer(path)
                .await
                .map_err(ApiError::internal)?;
            self.patch(json!({"writer":info,"worktreePath":info.path,"recoveryState":"isolated"}))
                .await?;
            info
        } else {
            if self.child.workspace_path.as_deref() != Some(source) {
                return Err(ApiError::conflict(
                    "Cannot reuse a missing writer checkout.",
                ));
            }
            return Ok(None);
        };
        if !resuming {
            validate_workspace_path(&self.state, &writer.path)?;
            let metadata = subagent::metadata(&self.parent_run.session_id, None);
            self.state
                .db
                .set_delegation_workspace(&self.child.id, &writer.path, metadata)
                .await
                .map_err(ApiError::internal)?;
        } else if self.child.workspace_path.as_deref() != Some(&writer.path) {
            return Err(ApiError::conflict(
                "Writer workspace changed before recovery.",
            ));
        }
        Ok(Some(writer))
    }

    pub(super) async fn integrate(
        &self,
        report: &mut ChildReport,
        writer: Option<WorktreeInfo>,
    ) -> ApiResult<&'static str> {
        let Some(writer) = writer else {
            return Ok(match report.status.as_str() {
                "completed" => "completed",
                "partial" => "partial",
                "cancelled" => "cancelled",
                _ => "failed",
            });
        };
        self.state
            .agent_broker
            .terminate_session_processes(&self.child.id)
            .await;
        report.worktree_path = Some(writer.path.clone());
        if report.status == "partial" {
            if let Ok(paths) = agent_worktree::writer_patch(&writer).await {
                report.record_paths(paths);
            }
            return Ok("partial");
        }
        if report.status != "completed" {
            return Ok("needs-review");
        }
        if let Err(error) = current_auth(&self.state, &self.auth)
            .await
            .and_then(|a| require_inference(&a))
        {
            report.status = "failed".into();
            report.summary = error.message;
            return Ok("needs-review");
        }
        let _guard = self
            .state
            .agent_runs
            .workspace_lock(&writer.source_path)
            .lock_owned()
            .await;
        let parent =
            match authorized_agent_session(&self.state, &self.auth, &self.parent_run.session_id)
                .await
            {
                Ok(parent) => parent,
                Err(error) => {
                    report.status = "failed".into();
                    report.summary = error.message;
                    return Ok("needs-review");
                }
            };
        if parent.workspace_path != self.source {
            report.status = "failed".into();
            report.summary = "Parent workspace changed before integration.".into();
            return Ok("needs-review");
        }
        let paths = match agent_worktree::writer_patch(&writer).await {
            Ok(paths) => paths,
            Err(error) => {
                report.status = "failed".into();
                report.summary = format!("Writer retained for review: {error}");
                return Ok("needs-review");
            }
        };
        if self.mailbox.borrow().stopped {
            report.status = "cancelled".into();
            report.summary =
                "Stopped before merging. The writer checkout is available for review.".into();
            report.record_paths(paths);
            return Ok("needs-review");
        }
        self.patch(json!({"recoveryState":"applying","patchPaths":paths}))
            .await?;
        match agent_worktree::merge_writer(&writer).await {
            Ok(applied) => {
                report.record_paths(applied.changed_paths);
                report.merged = true;
                if FsPath::new(&writer.path).exists() {
                    report.summary.push_str("\nFile changes merged. The private checkout was retained for its Git history or refs.");
                } else {
                    report.worktree_path = None;
                }
                Ok("merged")
            }
            Err(error) => {
                report.record_paths(paths);
                report.status = "failed".into();
                report.summary = format!(
                    "Review the retained writer at {} before continuing: {error}",
                    writer.path
                );
                Ok(if error.to_string().contains("writer conflict") {
                    "conflict"
                } else {
                    "needs-review"
                })
            }
        }
    }
}

pub(super) fn read_report(row: &Value) -> ApiResult<ChildReport> {
    let mut report: ChildReport =
        serde_json::from_value(row["report"].clone()).map_err(ApiError::internal)?;
    report.all_paths = serde_json::from_value(row["allPaths"].clone())
        .unwrap_or_else(|_| report.files_changed.clone());
    Ok(report)
}

pub(super) fn role(row: &Value) -> ApiResult<subagent::Role> {
    match row["role"].as_str() {
        Some("researcher") => Ok(subagent::Role::Researcher),
        Some("reviewer") => Ok(subagent::Role::Reviewer),
        Some("implementer") => Ok(subagent::Role::Implementer),
        _ => Err(ApiError::conflict("Unknown child role.")),
    }
}

impl Runner<'_> {
    pub(in crate::api::agent_runs) async fn restore_team(&mut self) -> ApiResult<()> {
        let db = &self.state.db;
        let rows = db
            .delegations(&self.run.id)
            .await
            .map_err(ApiError::internal)?;
        if rows.is_empty() {
            return Ok(());
        }
        // A model has seen a result only when the parent transcript transaction
        // committed. Tool-completed alone can precede a crash before that commit.
        let mut delivered = HashSet::new();
        let mut after = 0;
        loop {
            let events = db
                .agent_run_events(&self.run.id, after)
                .await
                .map_err(ApiError::internal)?;
            if events.is_empty() {
                break;
            }
            for event in events {
                after = event["sequence"].as_i64().expect("event sequence");
                if event["type"] == "message-committed" {
                    delivered.extend(
                        event["message"]["delegatedRunIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned),
                    );
                }
            }
        }
        let parent = authorized_agent_session(self.state, &self.auth, &self.run.session_id).await?;
        let mut restored = Vec::new();
        for row in rows {
            validate_child(self.state, &self.auth, &parent, &row).await?;
            let child = authorized_agent_session(
                self.state,
                &self.auth,
                row["agent_id"].as_str().unwrap_or_default(),
            )
            .await?;
            let seen = row["childRunId"]
                .as_str()
                .is_some_and(|id| delivered.contains(id))
                && row["pending"].as_array().is_none_or(Vec::is_empty);
            if row["report"].is_object() {
                self.team
                    .changes
                    .lock()
                    .unwrap()
                    .record(&read_report(&row)?);
            }
            self.emit_event("subagent-recovery",json!({
                "parentRunId":self.run.id,"childSessionId":child.id,"childRunId":row["childRunId"],
                "task":row["task"],"role":row["role"],"model":row["model"],"status":row["status"],
                "recoveryState":"recovered","worktreePath":row["worktreePath"],"report":row["report"]
            })).await?;
            let call_id = row["toolCallId"].clone();
            let job = self
                .register_child(&self.auth, child, role(&row)?, row, seen)
                .await;
            restored.push((call_id, job));
        }
        // Complete any outstanding coordination calls before asking the model
        // for another turn. A journaled result must never launch its task twice.
        let transcript = db
            .agent_messages(&self.run.session_id)
            .await
            .map_err(ApiError::internal)?;
        if let Some(index) = transcript.iter().rposition(|m| m.role == "assistant") {
            let tail = &transcript[index + 1..];
            if tail.iter().all(|m| m.role == "tool") {
                for item in transcript[index].payload["toolCalls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if tail.iter().any(|m| m.payload["toolCallId"] == item["id"]) {
                        continue;
                    }
                    let call = Call {
                        id: item["id"].as_str().unwrap_or_default().into(),
                        name: item["name"].as_str().unwrap_or_default().into(),
                        arguments: item["arguments"].clone(),
                        invalid: false,
                    };
                    let data = match call.name.as_str() {
                        "spawn_subagent" => {
                            let jobs = restored
                                .iter()
                                .filter(|(id, _)| id == &item["id"])
                                .map(|(_, j)| j.clone())
                                .collect::<Vec<_>>();
                            if jobs.is_empty() {
                                continue;
                            }
                            if call.arguments["background"] == true {
                                describe(&jobs)
                            } else {
                                join_all(jobs.iter().map(|j| j.wait())).await;
                                self.reports(&jobs)
                            }
                        }
                        "wait_agent" | "list_agents" => self.control(&parent, &call).await?,
                        _ => continue,
                    };
                    self.commit_tool(
                        &call,
                        &data.to_string(),
                        data["reports"]
                            .as_array()
                            .is_some_and(|r| r.iter().any(|v| v["status"] != "completed")),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }
}

pub(super) async fn validate_child(
    state: &AppState,
    auth: &AuthContext,
    parent: &AgentSessionRecord,
    row: &Value,
) -> ApiResult<()> {
    let child =
        authorized_agent_session(state, auth, row["agent_id"].as_str().unwrap_or_default()).await?;
    let metadata = child.runtime_metadata.as_ref();
    if !is_subagent_session(metadata)
        || metadata.and_then(|m| m["parent_session_id"].as_str()) != Some(parent.id.as_str())
        || row["source"].as_str() != parent.workspace_path.as_deref()
        || row["model"] != child.model
        || row["actor"] != auth.decision_actor_id()
        || row["user"] != auth.user_id
        || parent
            .enabled_tools
            .as_ref()
            .is_some_and(|tools| !tools.iter().any(|t| t == subagent::TOOL))
        || matches!(
            row["recoveryState"].as_str(),
            Some("applying" | "needs-review")
        )
    {
        return Err(ApiError::conflict(
            "Review interrupted delegation before continuing. Workspace, credentials or patch outcome is uncertain.",
        ));
    }
    role(row)?;
    if row["status"] == "running" {
        let run = state
            .db
            .agent_run(&child.id, row["childRunId"].as_str().unwrap_or_default())
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::conflict("Delegated run missing."))?;
        if run.status == "interrupted" && !run.can_resume || run.is_live() || row["stopped"] == true
        {
            return Err(ApiError::conflict(
                "Child interrupted during a tool or cancellation. Review its outcome before starting another run.",
            ));
        }
    }
    Ok(())
}

async fn recovery_auth(state: &AppState, row: &Value) -> ApiResult<AuthContext> {
    let actor = row["actor"]
        .as_str()
        .ok_or_else(|| ApiError::forbidden("Missing delegation owner"))?;
    let auth = if actor == "owner" {
        AuthContext::owner("Delegation recovery")
    } else {
        let client = state
            .db
            .api_client(actor)
            .await
            .map_err(ApiError::internal)?
            .filter(|c| c.revoked_at.is_none() && c.user_id == row["user"])
            .ok_or_else(|| ApiError::forbidden("Device access changed."))?;
        let user = state
            .db
            .get_user(&client.user_id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::forbidden("User no longer exists."))?;
        AuthContext::paired(client, &user)
    };
    require_inference(&auth)?;
    if !auth.has_scope(ClientScope::Agent) {
        return Err(ApiError::forbidden("Agent access revoked."));
    }
    Ok(auth)
}

// Only reopen a pending tool boundary when every call was a read-only
// coordination action or an already registered batch. No tool is replayed.
fn registered_batch(assistant: &Value, rows: &[Value]) -> bool {
    assistant["toolCalls"].as_array().is_some_and(|calls| {
        !calls.is_empty()
            && calls.iter().all(|call| match call["name"].as_str() {
                Some("wait_agent" | "list_agents") => true,
                Some("spawn_subagent") => {
                    let Ok(batch) = subagent::batch(&call["arguments"], None, "parent") else {
                        return false;
                    };
                    let matching = rows
                        .iter()
                        .filter(|row| row["toolCallId"] == call["id"])
                        .collect::<Vec<_>>();
                    matching.len() == batch.prompts.len()
                        && matching
                            .iter()
                            .zip(batch.prompts)
                            .all(|(row, task)| row["initialTask"] == task || row["task"] == task)
                }
                _ => false,
            })
    })
}

async fn restart(state: &AppState, run: &AgentRunRecord, rows: &[Value]) -> ApiResult<()> {
    let auth = recovery_auth(
        state,
        rows.first()
            .ok_or_else(|| ApiError::conflict("No delegations."))?,
    )
    .await?;
    let parent = authorized_agent_session(state, &auth, &run.session_id).await?;
    if is_subagent_session(parent.runtime_metadata.as_ref()) {
        return Err(ApiError::conflict("Cannot restore nested delegation."));
    }
    for row in rows {
        validate_child(state, &auth, &parent, row).await?;
    }
    if !run.can_resume {
        let messages = state
            .db
            .agent_messages(&run.session_id)
            .await
            .map_err(ApiError::internal)?;
        if !messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .is_some_and(|m| registered_batch(&m.payload, rows))
        {
            return Err(ApiError::conflict(
                "A pending action has no safe checkpoint. Inspect the workspace before continuing.",
            ));
        }
        state
            .db
            .allow_delegation_resume(run)
            .await
            .map_err(ApiError::internal)?;
    }
    let mut active = state.agent_runs.active.lock().await;
    state.agent_runs.require_running()?;
    if let Some(resumed) = state
        .db
        .resume_agent_run(run)
        .await
        .map_err(ApiError::internal)?
    {
        launch(state, auth, &mut active, resumed, RunMode::Resume, None);
    }
    Ok(())
}

pub async fn recover_delegations(state: &AppState) -> anyhow::Result<()> {
    for run in state.db.interrupted_delegation_parents().await? {
        let rows = state.db.delegations(&run.id).await?;
        if let Err(error) = restart(state, &run, &rows).await {
            tracing::warn!(run_id=%run.id,reason=%error.message,"delegation recovery paused");
            for row in rows {
                let Some(id) = row["agent_id"].as_str() else {
                    continue;
                };
                if row["status"] == "completed"
                    && row["pending"].as_array().is_none_or(Vec::is_empty)
                {
                    continue;
                }
                let fields = json!({"parentRunId":run.id,"childSessionId":id,"childRunId":row["childRunId"],
                    "recoveryState":"needs-review","error":error.message,"worktreePath":row["worktreePath"],"approvals":[]});
                state
                    .db
                    .patch_delegation(&run.id, id, fields.clone())
                    .await?;
                state
                    .db
                    .append_agent_run_event(
                        &run,
                        "subagent-recovery",
                        fields,
                        None,
                        RunUpdate::Event,
                    )
                    .await?;
            }
        }
    }
    Ok(())
}
