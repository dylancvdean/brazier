use brazier_storage::agent_run_store::{AgentRunRecord, RunUpdate};
use futures::future::join_all;
use std::{
    collections::VecDeque,
    sync::{
        Mutex as SummaryMutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Mutex, Notify, Semaphore, watch};

use super::*;
use crate::{
    agent_harness::{self, LoopDecision, LoopGuard, RunSummary, compaction, review, subagent},
    agent_types::{
        AgentApproval, AgentEnvironment, AgentPermissionMode, AgentSessionRecord,
        AppendAgentMessage, ApprovalDecisionRequest, ApprovalScope, ApprovalStatus,
        CreateAgentSession, ToolExecRequest, ToolExecResponse, ToolExecStatus, ToolImage,
        UpdateAgentSession,
    },
    client_auth::ClientScope,
};

#[derive(Default)]
pub struct AgentRuns {
    pub(super) active: Mutex<HashMap<String, ActiveRun>>,
    changed: Notify,
    stopping: AtomicBool,
    close_streams: AtomicBool,
}

pub(super) struct ActiveRun {
    id: String,
    cancel: watch::Sender<bool>,
}

impl AgentRuns {
    pub async fn shutdown(&self) {
        {
            let active = self.active.lock().await;
            self.stopping.store(true, Ordering::Release);
            for run in active.values() {
                run.cancel.send_replace(true);
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self.active.lock().await.is_empty() {
                    break;
                }
                changed.await;
            }
        })
        .await;
        self.close_streams.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }

    fn require_running(&self) -> ApiResult<()> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(ApiError::conflict("The agent daemon is shutting down."));
        }
        Ok(())
    }

    pub(super) fn signal_cancel(active: &HashMap<String, ActiveRun>, session_id: &str) -> bool {
        if let Some(run) = active.get(session_id) {
            run.cancel.send_replace(true);
            true
        } else {
            false
        }
    }
}

const RUNS: &str = "/api/v1/agent/sessions/{session_id}/runs";
const RUN: &str = "/api/v1/agent/sessions/{session_id}/runs/{run_id}";

struct Delegation {
    parent: String,
    task: String,
}

struct ChildRun(watch::Sender<bool>);

impl Drop for ChildRun {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            RUNS,
            get(list)
                .post(start)
                .layer(DefaultBodyLimit::max(20 * 1024 * 1024)),
        )
        .route(RUN, get(read))
        .route("/api/v1/agent/sessions/{session_id}/compact", post(compact))
        .route(&format!("{RUN}/events"), get(events))
        .route(&format!("{RUN}/cancel"), post(cancel))
        .route(&format!("{RUN}/resume"), post(resume))
        .route(&format!("{RUN}/approvals/{{approval_id}}"), post(decide))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartRun {
    run_id: Option<String>,
    inference_connection: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompactSession {
    inference_connection: Option<String>,
}

enum RunMode {
    Start,
    Resume,
    Compact,
}

fn require_inference(auth: &AuthContext) -> ApiResult<()> {
    if !auth.has_scope(ClientScope::Inference) {
        return Err(ApiError::forbidden(
            "Starting, resuming, and compacting runs requires the inference scope.",
        ));
    }
    Ok(())
}

async fn start(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(input): Json<StartRun>,
) -> ApiResult<(StatusCode, Json<AgentRunRecord>)> {
    require_inference(&auth)?;
    let session = authorized_agent_session(&state, &auth, &session_id).await?;
    if is_subagent_session(session.runtime_metadata.as_ref()) {
        return Err(ApiError::conflict(
            "A delegated session can only be started by its parent run.",
        ));
    }
    let model_override = inference_model(&state, &session, input.inference_connection.as_deref())?;
    let id = input.run_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ApiError::bad_request(
            "runId must be 1–128 letters, digits, hyphens or underscores",
        ));
    }
    if input.text.trim().is_empty() && input.images.is_empty() {
        return Err(ApiError::bad_request("Supply text or at least one image."));
    }
    if input.images.len() > 8
        || input.images.iter().any(|url| {
            !url.split_once(',').is_some_and(|(kind, data)| {
                matches!(
                    kind,
                    "data:image/png;base64"
                        | "data:image/jpeg;base64"
                        | "data:image/webp;base64"
                        | "data:image/gif;base64"
                ) && !data.is_empty()
            })
        })
    {
        return Err(ApiError::bad_request(
            "Supply at most eight base64-encoded image data URLs.",
        ));
    }
    let mut active = state.agent_runs.active.lock().await;
    state.agent_runs.require_running()?;
    let mut payload = json!({ "role": "user", "text": input.text });
    if !input.images.is_empty() {
        payload["images"] = json!(input.images);
    }
    let message = AppendAgentMessage {
        role: "user".into(),
        payload,
    };
    let run = state
        .db
        .create_agent_run(
            &session_id,
            &auth.user_id,
            &id,
            Some(&message),
            model_override.as_deref(),
        )
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::conflict(
                "The run ID is already in use or the session already has an active run.",
            )
        })?;
    launch(&state, auth, &mut active, run.clone(), RunMode::Start, None);
    Ok((StatusCode::ACCEPTED, Json(run)))
}

fn inference_model(
    state: &AppState,
    session: &AgentSessionRecord,
    connection: Option<&str>,
) -> ApiResult<Option<String>> {
    connection
        .map(|id| {
            let connection = remote::find(&state.data_dir, id)
                .filter(|connection| connection.enabled)
                .ok_or_else(|| {
                    ApiError::bad_request("Select an enabled saved inference connection.")
                })?;
            Ok(remote::model_id(&connection.id, &session.model))
        })
        .transpose()
}

async fn compact(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<String>,
    input: Option<Json<CompactSession>>,
) -> ApiResult<(StatusCode, Json<AgentRunRecord>)> {
    require_inference(&auth)?;
    let session = authorized_agent_session(&state, &auth, &session_id).await?;
    if is_subagent_session(session.runtime_metadata.as_ref()) {
        return Err(ApiError::conflict(
            "A delegated session cannot be compacted independently.",
        ));
    }
    let connection = input
        .as_ref()
        .and_then(|input| input.inference_connection.as_deref());
    let model = inference_model(&state, &session, connection)?;
    let mut active = state.agent_runs.active.lock().await;
    state.agent_runs.require_running()?;
    let run = state
        .db
        .create_agent_run(
            &session_id,
            &auth.user_id,
            &Uuid::new_v4().to_string(),
            None,
            model.as_deref(),
        )
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::conflict("The session already has an active run."))?;
    launch(
        &state,
        auth,
        &mut active,
        run.clone(),
        RunMode::Compact,
        None,
    );
    Ok((StatusCode::ACCEPTED, Json(run)))
}

async fn list(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_agent_session(&state, &auth, &session_id).await?;
    let data = state
        .db
        .list_agent_runs(&session_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": data })))
}

async fn authorized_run(
    state: &AppState,
    auth: &AuthContext,
    session_id: &str,
    run_id: &str,
) -> ApiResult<AgentRunRecord> {
    authorized_agent_session(state, auth, session_id).await?;
    state
        .db
        .agent_run(session_id, run_id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Agent run does not exist."))
}

async fn read(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
) -> ApiResult<Json<AgentRunRecord>> {
    authorized_run(&state, &auth, &session_id, &run_id)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct Cursor {
    after: Option<i64>,
}

async fn events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
    Query(query): Query<Cursor>,
    headers: HeaderMap,
) -> ApiResult<Sse<impl futures::Stream<Item = Result<Event, Infallible>>>> {
    authorized_run(&state, &auth, &session_id, &run_id).await?;
    let mut after = match headers.get("last-event-id") {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| ApiError::bad_request("Last-Event-ID must be an integer."))?,
        None => query.after.unwrap_or_default(),
    };
    if after < 0 {
        return Err(ApiError::bad_request(
            "The event cursor cannot be negative.",
        ));
    }
    let stream = stream! {
        loop {
            let changed = state.agent_runs.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if current_auth(&state, &auth).await.is_err() {
                break;
            }
            // Only close on an empty batch read after shutdown signalled closure.
            // If shutdown races this query, the registered waiter wakes us to
            // read again, including any cancellation committed in the meantime.
            let closing = state.agent_runs.close_streams.load(Ordering::Acquire);
            // Read the status before the batch: once terminal, the transaction
            // which wrote the status also made the terminal event visible.
            let Ok(Some(run)) = state.db.agent_run(&session_id, &run_id).await else { break };
            let rows = match state.db.agent_run_events(&run_id, after).await {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!(%error, %run_id, "failed to replay agent events");
                    break;
                }
            };
            if rows.is_empty() {
                if !run.is_live() || closing {
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_secs(1), changed).await;
                continue;
            }
            for row in rows {
                let kind = row["type"].as_str().expect("durable event type");
                after = row["sequence"].as_i64().expect("durable event sequence");
                yield Ok(Event::default().id(after.to_string()).event(kind).data(row.to_string()));
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn cancel(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
) -> ApiResult<(StatusCode, Json<AgentRunRecord>)> {
    let active = state.agent_runs.active.lock().await;
    let run = authorized_run(&state, &auth, &session_id, &run_id).await?;
    if let Some(current) = active
        .get(&session_id)
        .filter(|current| current.id == run_id)
    {
        current.cancel.send_replace(true);
        return Ok((StatusCode::ACCEPTED, Json(run)));
    }
    if run.status == "interrupted" {
        state
            .db
            .append_agent_run_event(
                &run,
                "run-cancelled",
                json!({}),
                None,
                RunUpdate::Terminal {
                    status: "cancelled",
                    error: None,
                },
            )
            .await
            .map_err(ApiError::internal)?;
        state.agent_runs.changed.notify_waiters();
    }
    let run = authorized_run(&state, &auth, &session_id, &run_id).await?;
    Ok((StatusCode::OK, Json(run)))
}

async fn resume(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
) -> ApiResult<(StatusCode, Json<AgentRunRecord>)> {
    require_inference(&auth)?;
    let mut active = state.agent_runs.active.lock().await;
    state.agent_runs.require_running()?;
    let run = authorized_run(&state, &auth, &session_id, &run_id).await?;
    let session = authorized_agent_session(&state, &auth, &session_id).await?;
    if is_subagent_session(session.runtime_metadata.as_ref()) {
        return Err(ApiError::conflict(
            "A delegated session cannot be resumed independently.",
        ));
    }
    let run = state
        .db
        .resume_agent_run(&run)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::conflict("Run is not interrupted at a resumable checkpoint."))?;
    launch(
        &state,
        auth,
        &mut active,
        run.clone(),
        RunMode::Resume,
        None,
    );
    Ok((StatusCode::ACCEPTED, Json(run)))
}

async fn decide(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id, approval_id)): Path<(String, String, String)>,
    Json(decision): Json<ApprovalDecisionRequest>,
) -> ApiResult<Json<crate::agent_types::AgentApproval>> {
    let active = state.agent_runs.active.lock().await;
    let run = authorized_run(&state, &auth, &session_id, &run_id).await?;
    if run.approval_id.as_deref() != Some(&approval_id) {
        return Err(ApiError::not_found("Run is not holding this approval."));
    }
    if active
        .get(&session_id)
        .is_none_or(|current| current.id != run_id || *current.cancel.borrow())
    {
        return Err(ApiError::conflict("The run is stopping."));
    }
    if decision.expected_execution_location.is_none() {
        return Err(ApiError::bad_request(
            "Include the execution_location shown in the held approval.",
        ));
    }
    decide_agent_approval(
        State(state.clone()),
        Extension(auth),
        Path(approval_id),
        Json(decision),
    )
    .await
}

fn launch(
    state: &AppState,
    auth: AuthContext,
    active: &mut HashMap<String, ActiveRun>,
    run: AgentRunRecord,
    mode: RunMode,
    delegation: Option<Delegation>,
) -> watch::Sender<bool> {
    let state = state.clone();
    let (cancel, mut cancellation) = watch::channel(false);
    active.insert(
        run.session_id.clone(),
        ActiveRun {
            id: run.id.clone(),
            cancel: cancel.clone(),
        },
    );
    state.agent_runs.changed.notify_waiters();
    let worker: futures::future::BoxFuture<'static, ()> = Box::pin(async move {
        let profile = model_settings::load(&state.data_dir);
        let limit = subagent::batch(&Value::Null, profile.text(&run.model), &run.model).limit;
        let mut runner = Runner {
            state: &state,
            auth,
            run,
            summary: SummaryMutex::default(),
            live_text: String::new(),
            live_reasoning: String::new(),
            delegation,
            subagent_slots: Semaphore::new(limit),
            tool_images: HashMap::new(),
            computer_shots: VecDeque::new(),
        };
        let session_id = runner.run.session_id.clone();
        let execution = tokio::select! {
            biased;
            _ = cancellation.wait_for(|cancel| *cancel) => None,
            result = runner.execute(mode) => Some(result),
        };
        let (status, kind, error, fields, mut message) = match execution {
            Some(Ok(message)) => {
                let summary =
                    std::mem::take(runner.summary.get_mut().expect("run summary lock")).finish();
                (
                    "completed",
                    "run-completed",
                    None,
                    summary.event_fields(),
                    message,
                )
            }
            Some(Err(error)) => {
                let error = error.message;
                (
                    "failed",
                    "run-failed",
                    Some(error.clone()),
                    json!({ "error": error }),
                    None,
                )
            }
            None => ("cancelled", "run-cancelled", None, json!({}), None),
        };
        if status != "completed" {
            message = runner.take_partial_message(
                error
                    .as_deref()
                    .unwrap_or("Stopped before the reply finished."),
            );
            state
                .agent_broker
                .terminate_session_processes(&session_id)
                .await;
            if let Err(error) = state.db.expire_pending_approvals(Some(&session_id)).await {
                tracing::error!(%error, %session_id, "failed to expire agent approvals");
            }
            state.agent_broker.notify_approvals();
        }
        let mut active = state.agent_runs.active.lock().await;
        if let Err(error) = runner
            .emit(
                kind,
                fields,
                message.as_ref(),
                RunUpdate::Terminal {
                    status,
                    error: error.as_deref(),
                },
            )
            .await
        {
            tracing::error!(message = %error.message, %session_id, "failed to finish an agent run");
        }
        active.remove(&session_id);
        state.agent_runs.changed.notify_waiters();
    });
    tokio::spawn(worker);
    cancel
}

async fn current_auth(state: &AppState, auth: &AuthContext) -> ApiResult<AuthContext> {
    let Some(id) = &auth.client_id else {
        return Ok(auth.clone());
    };
    let client = state
        .db
        .api_client(id)
        .await
        .map_err(ApiError::internal)?
        .filter(|client| client.revoked_at.is_none())
        .ok_or_else(|| ApiError::forbidden("The device is no longer authorized."))?;
    let user = state
        .db
        .get_user(&auth.user_id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::forbidden("The user no longer exists."))?;
    let auth = AuthContext::paired(client, &user);
    if !auth.has_scope(ClientScope::Agent) {
        return Err(ApiError::forbidden(
            "The device no longer has Agent access.",
        ));
    }
    Ok(auth)
}

struct Runner<'a> {
    state: &'a AppState,
    auth: AuthContext,
    run: AgentRunRecord,
    summary: SummaryMutex<RunSummary>,
    live_text: String,
    live_reasoning: String,
    delegation: Option<Delegation>,
    subagent_slots: Semaphore,
    tool_images: HashMap<String, Vec<ToolImage>>,
    computer_shots: VecDeque<String>,
}

#[derive(serde::Serialize)]
struct Call {
    id: String,
    name: String,
    arguments: Value,
    #[serde(skip_serializing)]
    invalid: bool,
}

struct StartedTool {
    request: ToolExecRequest,
    response: ApiResult<ToolExecResponse>,
    fields: Value,
}

fn concurrent_tool(call: &Call, catalog: &[&Value]) -> bool {
    catalog.iter().any(|entry| {
        entry["name"] == call.name
            && entry["default_environment"] != "host"
            && (call.name == subagent::TOOL
                || matches!(entry["risk"].as_str(), Some("safe" | "read")))
    })
}

impl Call {
    fn prepare(call: llama::AccumulatedToolCall, enabled: &[&str], catalog: &[&Value]) -> Self {
        let name = agent_harness::stream::logical_name(&call.name, enabled);
        let arguments = catalog
            .iter()
            .find(|tool| tool["name"] == name)
            .and_then(|tool| {
                agent_harness::stream::repair_arguments(
                    &name,
                    &call.arguments,
                    &tool["input_schema"],
                )
            });
        Self {
            id: call.id,
            name,
            invalid: arguments.is_none(),
            arguments: arguments.unwrap_or_else(|| json!({})),
        }
    }
}

impl Runner<'_> {
    async fn execute(&mut self, mode: RunMode) -> ApiResult<Option<AppendAgentMessage>> {
        match mode {
            RunMode::Start => self.run(false).await,
            RunMode::Resume => self.run(true).await,
            RunMode::Compact => {
                self.auth = current_auth(self.state, &self.auth).await?;
                require_inference(&self.auth)?;
                let transcript = self
                    .state
                    .db
                    .agent_messages(&self.run.session_id)
                    .await
                    .map_err(ApiError::internal)?;
                self.compact(&transcript, false, true).await?;
                Ok(None)
            }
        }
    }
    async fn model_text(
        &self,
        system: &str,
        text: &str,
        max_tokens: u32,
    ) -> anyhow::Result<String> {
        let request: ChatCompletionRequest = serde_json::from_value(json!({
            "model": self.run.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": text},
            ],
            "stream": true,
            "brazier_mode": "agent",
            "llama_slot": 0,
            "max_tokens": max_tokens,
            "temperature": 0.2,
            "enable_reasoning": false,
            "skip_profile_system_prompt": true,
        }))?;
        let mut tokens = queued_model_stream(self.state, &self.auth.user_id, request, true)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
        let mut prose = String::new();
        while let Some(event) = tokens.recv().await {
            match event? {
                StreamEvent::Content(delta) => prose.push_str(&delta),
                StreamEvent::End => return Ok(prose),
                _ => {}
            }
        }
        anyhow::bail!("agent model stream closed early")
    }

    async fn compact(
        &self,
        transcript: &[crate::agent_types::AgentMessageRecord],
        clip_tail: bool,
        manual: bool,
    ) -> ApiResult<bool> {
        let ledger = self
            .state
            .db
            .list_tool_executions(&self.run.session_id)
            .await
            .map_err(ApiError::internal)?;
        let plan = compaction::plan(transcript, &ledger, clip_tail);
        if plan.removed == 0 && !plan.clipped && !manual {
            return Ok(false);
        }
        let narrative = if plan.removed > 0 {
            tokio::time::timeout(
                Duration::from_secs(30),
                self.model_text(compaction::SUMMARY_PROMPT, &plan.narrative_input, 600),
            )
            .await
            .ok()
            .and_then(Result::ok)
        } else {
            None
        };
        let (summary, source) = compaction::merge(narrative.as_deref(), &plan.facts);
        self.state
            .db
            .compact_agent_run(
                &self.run,
                json!({
                    "summary": summary, "removedMessages": plan.removed, "summarySource": source,
                }),
                plan.kept,
            )
            .await
            .map_err(ApiError::internal)?;
        self.state.agent_runs.changed.notify_waiters();
        Ok(true)
    }

    async fn review_event(
        &mut self,
        call: &Call,
        approval: &AgentApproval,
        phase: &str,
        reason: Option<&str>,
        update: RunUpdate<'_>,
    ) -> ApiResult<()> {
        let decision = match phase {
            "approved" => "auto_approved",
            "escalated" => "escalated_to_user",
            _ => "reviewing",
        };
        let mut fields = json!({
            "toolCallId": call.id,
            "approvalId": approval.id,
            "tool": approval.tool,
            "phase": phase,
            "decision": decision,
            "autoApproved": phase == "approved",
        });
        if let Some(reason) = reason {
            fields["reason"] = json!(reason);
            fields["auto_approval_reason"] = json!(reason);
        }
        self.emit("approval-reviewed", fields, None, update).await
    }

    async fn review_approval(&mut self, call: &Call, approval: &AgentApproval) -> ApiResult<bool> {
        let session_id = self
            .delegation
            .as_ref()
            .map_or(self.run.session_id.as_str(), |delegation| {
                &delegation.parent
            });
        let session = self
            .state
            .db
            .agent_session(session_id)
            .await
            .map_err(ApiError::internal)?;
        if session.permission_mode != AgentPermissionMode::ApproveForMe {
            return Ok(false);
        }
        let mut escalation = review::ineligible(approval).map(str::to_owned);
        if escalation.is_none()
            && session.compaction.as_ref().is_some_and(|compaction| {
                compaction["instructionsCompacted"].as_bool() == Some(true)
                    || compaction["removedMessages"]
                        .as_u64()
                        .is_none_or(|count| count != 0)
            })
        {
            escalation = Some("Some user instructions may have been compacted. Please review this action directly.".into());
        }
        if escalation.is_none() {
            let transcript = self
                .state
                .db
                .agent_messages(&session.id)
                .await
                .map_err(ApiError::internal)?;
            let instructions: Vec<_> = transcript
                .iter()
                .filter(|message| message.role == "user")
                .filter_map(|message| message.payload["text"].as_str())
                .collect();
            if let Some(input) = review::input(
                &instructions,
                approval,
                call.arguments["reason"].as_str(),
                self.delegation
                    .as_ref()
                    .map(|delegation| delegation.task.as_str()),
            ) {
                self.review_event(
                    call,
                    approval,
                    "started",
                    None,
                    RunUpdate::AwaitingApproval(&approval.id),
                )
                .await?;
                let response = tokio::time::timeout(
                    Duration::from_secs(120),
                    self.model_text(review::SYSTEM, &input, 256),
                )
                .await;
                match response {
                    Ok(Ok(text)) => {
                        let verdict = review::verdict(&text);
                        if verdict.approved {
                            let auth = current_auth(self.state, &self.auth).await?;
                            let latest = self
                                .state
                                .db
                                .agent_session(&session.id)
                                .await
                                .map_err(ApiError::internal)?;
                            if latest.permission_mode == AgentPermissionMode::ApproveForMe {
                                let recorded = decide(
                                    State(self.state.clone()),
                                    Extension(auth),
                                    Path((
                                        self.run.session_id.clone(),
                                        self.run.id.clone(),
                                        approval.id.clone(),
                                    )),
                                    Json(ApprovalDecisionRequest {
                                        decision: "approve".into(),
                                        scope: Some(ApprovalScope::Once),
                                        note: Some(format!(
                                            "Approved for you by model review: {}",
                                            verdict.reason
                                        )),
                                        expected_execution_location: Some(
                                            approval.execution_location.clone(),
                                        ),
                                    }),
                                )
                                .await;
                                if matches!(recorded, Ok(Json(decision)) if decision.status == ApprovalStatus::Approved)
                                {
                                    self.review_event(
                                        call,
                                        approval,
                                        "approved",
                                        Some(&verdict.reason),
                                        RunUpdate::Event,
                                    )
                                    .await?;
                                    return Ok(true);
                                }
                                escalation = Some(
                                    "The approval could not be recorded or was already decided."
                                        .into(),
                                );
                            } else {
                                escalation =
                                    Some("Approve for me was turned off during the review.".into());
                            }
                        } else {
                            escalation = Some(verdict.reason);
                        }
                    }
                    _ => escalation = Some("The review could not complete.".into()),
                }
            } else {
                escalation = Some("No user instructions were available for review.".into());
            }
        }
        self.review_event(
            call,
            approval,
            "escalated",
            escalation.as_deref(),
            RunUpdate::Event,
        )
        .await?;
        Ok(false)
    }

    async fn emit_delta(&mut self, channel: &str, delta: &str) -> ApiResult<()> {
        if delta.is_empty() {
            return Ok(());
        }
        self.emit_event("text-delta", json!({"channel":channel, "delta":delta}))
            .await?;
        if channel == "reasoning" {
            self.live_reasoning.push_str(delta);
        } else {
            self.live_text.push_str(delta);
        }
        Ok(())
    }

    fn take_partial_message(&mut self, error: &str) -> Option<AppendAgentMessage> {
        if self.live_text.trim().is_empty() {
            return None;
        }
        let mut payload = json!({
            "role": "assistant",
            "text": std::mem::take(&mut self.live_text),
            "error": error,
        });
        if !self.live_reasoning.trim().is_empty() {
            payload["reasoning"] = json!(std::mem::take(&mut self.live_reasoning));
        }
        Some(AppendAgentMessage {
            role: "assistant".into(),
            payload,
        })
    }

    async fn emit(
        &self,
        kind: &str,
        fields: Value,
        message: Option<&AppendAgentMessage>,
        update: RunUpdate<'_>,
    ) -> ApiResult<()> {
        self.summary
            .lock()
            .expect("run summary lock")
            .observe(kind, &fields);
        self.state
            .db
            .append_agent_run_event(&self.run, kind, fields, message, update)
            .await
            .map_err(ApiError::internal)?;
        self.state.agent_runs.changed.notify_waiters();
        Ok(())
    }

    async fn emit_event(&self, kind: &str, fields: Value) -> ApiResult<()> {
        self.emit(kind, fields, None, RunUpdate::Event).await
    }

    async fn commit(&mut self, role: &str, payload: Value, update: RunUpdate<'_>) -> ApiResult<()> {
        self.emit(
            "message-committed",
            json!({}),
            Some(&AppendAgentMessage {
                role: role.into(),
                payload,
            }),
            update,
        )
        .await
    }

    async fn run(&mut self, resumed: bool) -> ApiResult<Option<AppendAgentMessage>> {
        if resumed {
            let mut after = 0;
            loop {
                let events = self
                    .state
                    .db
                    .agent_run_events(&self.run.id, after)
                    .await
                    .map_err(ApiError::internal)?;
                if events.is_empty() {
                    break;
                }
                for event in events {
                    after = event["sequence"].as_i64().expect("durable event sequence");
                    self.summary
                        .get_mut()
                        .expect("run summary lock")
                        .observe(event["type"].as_str().expect("durable event type"), &event);
                }
            }
        }
        let session_id = self.run.session_id.clone();
        let settings = self.state.runtime.settings().await;
        let mut guard = LoopGuard::default();
        let mut rounds = 0;
        let mut overflow_retried = false;
        let mut already_compacted = false;
        let mut context = model_settings::load(&self.state.data_dir)
            .text(&self.run.model)
            .and_then(|profile| profile.context_size)
            .or_else(|| {
                (!remote::is_remote_model(&self.run.model)).then_some(settings.context_size)
            });
        let parallel = agent_harness::parallel_tools(&self.run.model);
        'turn: loop {
            self.auth = current_auth(self.state, &self.auth).await?;
            require_inference(&self.auth)?;
            let Json(prompt) = agent_system_prompt(
                State(self.state.clone()),
                Extension(self.auth.clone()),
                Path(session_id.clone()),
            )
            .await?;
            let is_child = self.delegation.is_some();
            let catalog = agent_tool_definitions(&self.state.data_dir);
            let prepared_tools = catalog["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|tool| {
                    prompt["tools"]
                        .as_array()
                        .is_some_and(|enabled| enabled.contains(&tool["name"]))
                })
                .filter(|tool| !is_child || tool["name"] != subagent::TOOL)
                .filter(|tool| {
                    self.auth.computer_use || tool["name"] != crate::agent_computer::TOOL_NAME
                })
                .collect::<Vec<_>>();
            let exhausted = settings
                .max_tool_rounds
                .is_some_and(|limit| rounds >= limit);
            let definitions: Vec<_> = if exhausted {
                Vec::new()
            } else {
                prepared_tools.iter().map(|tool| json!({
                    "type": "function",
                    "function": {
                        "name": tool["name"], "description": tool["description"], "parameters": tool["input_schema"],
                    }
                })).collect()
            };
            let transcript = self
                .state
                .db
                .agent_messages(&session_id)
                .await
                .map_err(ApiError::internal)?;
            let system_prompt_value = if is_child {
                let base = prompt["system_prompt"].as_str().unwrap_or_default();
                json!(format!(
                    "{base}\n\nYou are a delegated subagent executing a focused task for a parent agent. Report concise, concrete findings back to the parent agent.\nDo not ask the human user clarifying questions; state any assumptions or blockers in your final report."
                ))
            } else {
                prompt["system_prompt"].clone()
            };
            let messages = agent_harness::request_messages(
                &system_prompt_value,
                transcript.iter().map(|entry| entry.payload.clone()),
                settings.drop_reasoning_between_turns,
                &self.tool_images,
            );
            if !already_compacted
                && let Some(context) = context
                && compaction::should_compact(
                    &transcript,
                    system_prompt_value.as_str().map_or(0, str::len)
                        + definitions
                            .iter()
                            .map(|tool| tool.to_string().len())
                            .sum::<usize>(),
                    context,
                )
            {
                already_compacted = true;
                if self.compact(&transcript, false, false).await? {
                    continue;
                }
            }
            require_request_blobs(self.state, &self.auth, &messages).await?;
            let mut request: ChatCompletionRequest = serde_json::from_value(json!({
                "model": self.run.model, "messages": messages, "stream": true, "brazier_mode": "agent",
                "llama_slot": 0, "tools": (!definitions.is_empty()).then_some(definitions),
            })).map_err(ApiError::internal)?;
            request.prompt_cache_user = Some(self.auth.user_id.clone());
            let mut tokens =
                queued_model_stream(self.state, &self.auth.user_id, request, true).await?;
            let mut splitter = agent_harness::stream::Splitter::default();
            let mut calls = Vec::new();
            let mut ended = false;
            while let Some(item) = tokens.recv().await {
                let item = match item {
                    Ok(item) => item,
                    Err(error) if compaction::context_overflow(&error.to_string()) => {
                        if !overflow_retried
                            && self.live_text.is_empty()
                            && self.live_reasoning.is_empty()
                        {
                            drop(tokens);
                            overflow_retried = true;
                            already_compacted = true;
                            if self.compact(&transcript, true, false).await? {
                                continue 'turn;
                            }
                        }
                        return Err(ApiError::engine_failure(error));
                    }
                    Err(error) => return Err(ApiError::from_anyhow(error)),
                };
                match item {
                    StreamEvent::Content(delta) => {
                        for (channel, delta) in splitter.push(&delta) {
                            self.emit_delta(channel, &delta).await?;
                        }
                    }
                    StreamEvent::Reasoning(delta) => {
                        splitter.backend_reasoning();
                        self.emit_delta("reasoning", &delta).await?;
                    }
                    StreamEvent::ClientToolCalls(turn_calls) => calls = turn_calls,
                    StreamEvent::Load { phase, message } => {
                        self.emit_event(
                            "model-loading",
                            json!({ "phase": phase, "message": message }),
                        )
                        .await?
                    }
                    StreamEvent::PrefillProgress {
                        total,
                        cached,
                        processed,
                        elapsed_ms,
                        context_total,
                    } => {
                        if let Some(size) = context_total.filter(|size| *size > 0) {
                            context = Some(size);
                        }
                        self.emit_event("prefill-progress", json!({ "total":total,"cached":cached,"processed":processed,"elapsedMs":elapsed_ms,"contextTotal":context_total })).await?;
                    }
                    StreamEvent::End => {
                        ended = true;
                        break;
                    }
                    _ => {}
                }
            }
            if !ended {
                return Err(ApiError::engine_failure(
                    "The model stream closed before completing the turn.",
                ));
            }
            drop(tokens);
            let (remainder, held) = splitter.finish();
            if let Some((channel, delta)) = remainder {
                self.emit_delta(channel, &delta).await?;
            }
            let enabled: Vec<_> = if exhausted {
                Vec::new()
            } else {
                prepared_tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect()
            };
            if calls.is_empty() && !enabled.is_empty() {
                if held.is_empty() {
                    let (text, extracted) =
                        agent_harness::stream::extract(&self.live_text, &enabled);
                    if !extracted.is_empty() {
                        self.live_text = text;
                        calls = extracted;
                    }
                } else {
                    let (text, extracted) = agent_harness::stream::extract(&held, &enabled);
                    self.emit_delta("text", &text).await?;
                    calls = extracted;
                }
            } else if calls.is_empty() {
                self.emit_delta("text", &held).await?;
            }
            if exhausted {
                calls.clear();
            }
            let calls: Vec<_> = calls
                .into_iter()
                .map(|call| Call::prepare(call, &enabled, &prepared_tools))
                .collect();
            let mut assistant =
                json!({ "role":"assistant","text":std::mem::take(&mut self.live_text) });
            let reasoning = std::mem::take(&mut self.live_reasoning);
            if !reasoning.is_empty() {
                assistant["reasoning"] = json!(reasoning);
            }
            if calls.is_empty() {
                return Ok(Some(AppendAgentMessage {
                    role: "assistant".into(),
                    payload: assistant,
                }));
            }
            assistant["toolCalls"] = json!(calls);
            self.commit("assistant", assistant, RunUpdate::ToolsPending)
                .await?;
            rounds += 1;
            let mut halt = false;
            let executable = if parallel { calls.len() } else { 1 };
            for wave in agent_harness::tool_waves(&calls[..executable], |call| {
                concurrent_tool(call, &prepared_tools)
            }) {
                let checks = wave.iter().map(|call| {
                    let notice = if halt {
                        Some("Tool skipped after repeated calls.")
                    } else {
                        match guard.before(&call.name, &call.arguments) {
                            LoopDecision::Skip => Some("[harness notice: Repeated identical call blocked. Change strategy or explain the blocker.]"),
                            LoopDecision::Halt => {
                                halt = true;
                                Some("[harness notice: Stopped after the model repeated a blocked tool call.]")
                            }
                            LoopDecision::Allow => None,
                        }
                    };
                    (call, notice)
                }).collect::<Vec<_>>();
                let mut results = Vec::with_capacity(wave.len());
                for group in checks.chunks(4) {
                    let mut batch = Vec::with_capacity(group.len());
                    for &(call, notice) in group {
                        batch.push(self.start_tool(call, &prepared_tools, notice));
                    }
                    results.extend(join_all(batch).await);
                }
                for ((call, notice), result) in checks.into_iter().zip(results) {
                    let (output, error) = match result? {
                        Ok(started) => self.finish_tool(call, started).await?,
                        Err(result) => result,
                    };
                    let output = if notice.is_none() {
                        guard.after(&call.name, &call.arguments, error, &output)
                    } else {
                        output
                    };
                    self.commit_tool(call, &output, error).await?;
                }
            }
            for call in &calls[executable..] {
                self.commit_tool(call, "This model is limited to one tool per turn. Reissue the call in the next turn if it is still needed.", true).await?;
            }
            if halt {
                return Ok(None);
            }
            self.emit("run-checkpoint", json!({}), None, RunUpdate::Checkpoint)
                .await?;
            already_compacted = false;
            overflow_retried = false;
        }
    }

    async fn commit_tool(&mut self, call: &Call, output: &str, error: bool) -> ApiResult<()> {
        self.commit(
            "tool",
            json!({
                "role":"tool","tool":call.name,"toolCallId":call.id,"output":output,"isError":error,
            }),
            RunUpdate::Event,
        )
        .await
    }

    async fn spawn_subagents(
        &self,
        auth: &AuthContext,
        parent: &AgentSessionRecord,
        call: &Call,
        fields: &mut Value,
    ) -> ApiResult<(String, bool)> {
        if self.delegation.is_some() || is_subagent_session(parent.runtime_metadata.as_ref()) {
            return self
                .tool_failure(
                    fields.clone(),
                    "Subagents cannot spawn further subagents.".into(),
                    false,
                )
                .await;
        }
        let profile = model_settings::load(&self.state.data_dir);
        let batch = subagent::batch(&call.arguments, profile.text(&parent.model), &parent.model);
        let model = subagent::route_model(&self.run.model, &parent.model, batch.model);
        if batch.prompts.is_empty() || batch.model.len() > 512 {
            return self
                .tool_failure(
                    fields.clone(),
                    "Provide a non-empty task and valid model ID.".into(),
                    false,
                )
                .await;
        }
        fields["sandbox"] = json!(self.state.agent_broker.backend().describe_host(None));
        self.emit_event("tool-started", fields.clone()).await?;
        let started = std::time::Instant::now();
        let Json(prompt) = agent_system_prompt(
            State(self.state.clone()),
            Extension(auth.clone()),
            Path(parent.id.clone()),
        )
        .await?;
        let names = prompt["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| {
                parent.runtime_id == crate::agent_types::AGENT_RUNTIME_POWERFUL
                    || is_simple_mode_tool(name)
            });
        let tools = subagent::child_tools(names);
        let mut tasks = Vec::new();
        for prompt in &batch.prompts {
            tasks.push(self.run_subagent(auth, parent, call, prompt, &model, &tools));
        }
        let results = join_all(tasks).await;
        let mut output = Vec::new();
        let mut failed = false;
        for (index, result) in results.into_iter().enumerate() {
            let (status, summary) = match result {
                Ok(result) => result,
                Err(error) => ("failed", format!("Subagent failed: {}", error.message)),
            };
            failed |= status != "completed";
            if batch.prompts.len() == 1 {
                output.push(summary);
            } else {
                let label: String = batch.prompts[index].chars().take(60).collect();
                output.push(format!(
                    "### Subagent {}: {label}\nStatus: {status}\n{summary}",
                    index + 1
                ));
            }
        }
        let output = output.join("\n\n");
        fields["durationMs"] = json!(started.elapsed().as_millis() as u64);
        if failed {
            return self.tool_failure(fields.clone(), output, false).await;
        }
        fields["output"] = json!(output);
        fields["truncated"] = json!(false);
        fields["changedPaths"] = json!([]);
        self.emit_event("tool-completed", fields.clone()).await?;
        Ok((output, false))
    }

    async fn run_subagent(
        &self,
        auth: &AuthContext,
        parent: &AgentSessionRecord,
        call: &Call,
        prompt: &str,
        model: &str,
        tools: &[String],
    ) -> ApiResult<(&'static str, String)> {
        let _permit = self
            .subagent_slots
            .acquire()
            .await
            .map_err(ApiError::internal)?;
        let auth = current_auth(self.state, auth).await?;
        require_inference(&auth)?;
        let mut settings = parent.permission_settings;
        settings.auto_approve_host_actions = false;
        let title: String = prompt.chars().take(48).collect();
        let child = self
            .state
            .db
            .create_agent_session_owned(
                CreateAgentSession {
                    title: Some(format!("Subagent · {title}")),
                    workspace_path: parent.workspace_path.clone(),
                    model: model.into(),
                    runtime_id: Some(parent.runtime_id.clone()),
                    permission_mode: Some(match parent.permission_mode {
                        AgentPermissionMode::SkipPermissions => AgentPermissionMode::Ask,
                        mode => mode,
                    }),
                    permission_settings: Some(settings),
                    enabled_tools: Some(tools.to_vec()),
                    confine_to_worktree: false,
                    confirm_elevated_permissions: false,
                },
                auth.decision_actor_id(),
                &auth.user_id,
            )
            .await
            .map_err(ApiError::internal)?;
        self.state
            .db
            .update_agent_session(
                &child.id,
                UpdateAgentSession {
                    runtime_metadata: Some(subagent::metadata(
                        &parent.id,
                        parent.runtime_metadata.as_ref(),
                    )),
                    ..Default::default()
                },
            )
            .await
            .map_err(ApiError::internal)?;
        let child_run = {
            let mut active = self.state.agent_runs.active.lock().await;
            self.state.agent_runs.require_running()?;
            let run = self
                .state
                .db
                .create_agent_run(
                    &child.id,
                    &auth.user_id,
                    &Uuid::new_v4().to_string(),
                    Some(&AppendAgentMessage {
                        role: "user".into(),
                        payload: json!({"role":"user","text":prompt}),
                    }),
                    None,
                )
                .await
                .map_err(ApiError::internal)?
                .ok_or_else(|| ApiError::conflict("Could not start the delegated run."))?;
            let cancel = launch(
                self.state,
                auth,
                &mut active,
                run.clone(),
                RunMode::Start,
                Some(Delegation {
                    parent: parent.id.clone(),
                    task: prompt.into(),
                }),
            );
            (run, ChildRun(cancel))
        };
        let (run, _cancel_on_drop) = child_run;
        self.emit_event(
            "subagent-started",
            json!({
                "parentSessionId": parent.id,
                "parentRunId": self.run.id,
                "toolCallId": call.id,
                "childSessionId": child.id,
                "childRunId": run.id,
                "model": model,
                "prompt": prompt,
                "task": prompt,
                "status": "running",
            }),
        )
        .await?;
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
                    })
                })
                .collect();
            let progress = json!({
                "parentSessionId": parent.id,
                "parentRunId": self.run.id,
                "toolCallId": call.id,
                "childSessionId": child.id,
                "childRunId": run.id,
                "model": model,
                "prompt": prompt,
                "task": prompt,
                "status": current.status,
                "approvalId": current.approval_id,
                "error": current.error,
                "toolCount": executions.len(),
                "toolActivity": tool_activity,
                "approvals": approvals,
            });
            if last_progress.as_ref() != Some(&progress) {
                self.emit_event("subagent-progress", progress.clone())
                    .await?;
                last_progress = Some(progress);
            }
            if !matches!(current.status.as_str(), "running" | "awaiting-approval") {
                break current;
            }
            notify.await;
        };
        let (status, summary) = match completed.status.as_str() {
            "completed" => {
                let messages = self
                    .state
                    .db
                    .agent_messages(&child.id)
                    .await
                    .map_err(ApiError::internal)?;
                (
                    "completed",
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
        self.emit_event(
            "subagent-completed",
            json!({
                "parentSessionId": parent.id,
                "parentRunId": self.run.id,
                "toolCallId": call.id,
                "childSessionId": child.id,
                "childRunId": run.id,
                "model": model,
                "prompt": prompt,
                "task": prompt,
                "status": status,
                "summary": summary,
                "error": completed.error,
            }),
        )
        .await?;
        Ok((status, summary))
    }

    async fn start_tool(
        &self,
        call: &Call,
        catalog: &[&Value],
        notice: Option<&str>,
    ) -> ApiResult<Result<StartedTool, (String, bool)>> {
        if let Some(notice) = notice {
            return Ok(Err((notice.to_owned(), true)));
        }
        let Some(definition) = catalog.iter().find(|entry| entry["name"] == call.name) else {
            return Ok(Err((
                format!("Tool `{}` was not offered for this turn.", call.name),
                true,
            )));
        };
        if call.invalid {
            return Ok(Err((
                "Tool arguments must be a valid JSON object.".into(),
                true,
            )));
        }
        let auth = current_auth(self.state, &self.auth).await?;
        let environment = if definition["default_environment"] == "host" {
            AgentEnvironment::Host
        } else {
            AgentEnvironment::Sandbox
        };
        let request = ToolExecRequest {
            session_id: self.run.session_id.clone(),
            run_id: Some(self.run.id.clone()),
            tool_call_id: Some(call.id.clone()),
            tool: call.name.clone(),
            arguments: call.arguments.clone(),
            environment: Some(environment),
            reason: call.arguments["reason"].as_str().map(str::to_owned),
            approval_id: None,
        };
        let mut fields = json!({ "toolCallId":call.id, "tool":call.name, "args":call.arguments, "environment":environment });
        let mut proposed = fields.clone();
        proposed["risk"] = definition["risk"].clone();
        self.emit_event("tool-call-proposed", proposed).await?;
        let response = match authorize_agent_tool(self.state, &auth, &request).await {
            Ok(session) if call.name == subagent::TOOL => {
                let output = self
                    .spawn_subagents(&auth, &session, call, &mut fields)
                    .await?;
                return Ok(Err(output));
            }
            Ok(session) => self.exec_tool(&session, &request, &mut fields).await,
            Err(error) => {
                return self
                    .tool_failure(fields, error.message, true)
                    .await
                    .map(Err);
            }
        };
        Ok(Ok(StartedTool {
            request,
            response,
            fields,
        }))
    }

    async fn finish_tool(
        &mut self,
        call: &Call,
        started: StartedTool,
    ) -> ApiResult<(String, bool)> {
        let StartedTool {
            mut request,
            mut response,
            mut fields,
        } = started;
        if let Ok(held) = &response
            && let Some(approval) = &held.approval
        {
            let id = approval.id.clone();
            let reviewed = self.review_approval(call, approval).await?;
            if !reviewed {
                self.emit(
                    "approval-required",
                    json!({ "toolCallId":call.id, "approval":approval }),
                    None,
                    RunUpdate::AwaitingApproval(&id),
                )
                .await?;
            }
            let decided = loop {
                let auth = current_auth(self.state, &self.auth).await?;
                let Json(decided) = get_agent_approval(
                    State(self.state.clone()),
                    Extension(auth),
                    Path(id.clone()),
                    Query(ApprovalWaitQuery {
                        wait_ms: Some(1000),
                    }),
                )
                .await?;
                if decided.status != ApprovalStatus::Pending {
                    break decided;
                }
            };
            let source = if reviewed {
                "model-review"
            } else if matches!(
                decided.status,
                ApprovalStatus::Approved | ApprovalStatus::Denied
            ) {
                "user"
            } else {
                "system"
            };
            self.emit(
                "approval-resolved",
                json!({
                    "toolCallId": call.id,
                    "approvalId": id,
                    "tool": call.name,
                    "status": decided.status,
                    "decision": decided.status,
                    "decidedBy": source,
                    "autoApproved": source == "model-review",
                    "scope": decided.scope,
                    "note": decided.note,
                }),
                None,
                RunUpdate::ApprovalResolved,
            )
            .await?;
            if decided.status != ApprovalStatus::Approved {
                let error = if decided.status == ApprovalStatus::Denied {
                    "The user denied this action."
                } else {
                    "The approval is no longer available."
                };
                return self.tool_failure(fields, error.to_owned(), true).await;
            }
            request.approval_id = Some(id);
            let auth = current_auth(self.state, &self.auth).await?;
            let session = match authorize_agent_tool(self.state, &auth, &request).await {
                Ok(session) => session,
                Err(error) => return self.tool_failure(fields, error.message, true).await,
            };
            response = self.exec_tool(&session, &request, &mut fields).await;
        }
        match response {
            Ok(response) if response.status == ToolExecStatus::Completed && !response.is_error => {
                if !response.images.is_empty() {
                    self.tool_images.insert(call.id.clone(), response.images);
                    if call.name == crate::agent_computer::TOOL_NAME {
                        self.computer_shots.push_back(call.id.clone());
                        if self.computer_shots.len() > 3
                            && let Some(old) = self.computer_shots.pop_front()
                        {
                            self.tool_images.remove(&old);
                        }
                    }
                }
                self.emit_event("tool-completed", json!({
                    "toolCallId":call.id, "tool":call.name,"environment":response.environment,"sandbox":response.sandbox,
                    "output":response.output,"truncated":response.truncated,"artifactId":response.artifact_id,
                    "exitCode":response.exit_code,"changedPaths":response.changed_paths,
                    "durationMs":response.duration_ms,"executionId":response.execution_id,
                })).await?;
                Ok((response.output, false))
            }
            Ok(response) => {
                fields["durationMs"] = json!(response.duration_ms);
                let denied = matches!(
                    response.status,
                    ToolExecStatus::Denied | ToolExecStatus::ApprovalRequired
                );
                self.tool_failure(
                    fields,
                    response.denied_reason.unwrap_or(response.output),
                    denied,
                )
                .await
            }
            Err(error) => self.tool_failure(fields, error.message, false).await,
        }
    }

    async fn tool_failure(
        &self,
        mut fields: Value,
        error: String,
        denied: bool,
    ) -> ApiResult<(String, bool)> {
        fields["error"] = json!(error);
        fields["denied"] = json!(denied);
        if fields["durationMs"].is_null() {
            fields["durationMs"] = json!(0);
        }
        if fields["sandbox"].is_null() {
            fields["sandbox"] = json!(self.state.agent_broker.backend().describe_host(None));
        }
        self.emit_event("tool-failed", fields).await?;
        Ok((error, true))
    }

    async fn exec_tool(
        &self,
        session: &AgentSessionRecord,
        request: &ToolExecRequest,
        fields: &mut Value,
    ) -> ApiResult<ToolExecResponse> {
        fields["sandbox"] = json!(self.state.agent_broker.backend().describe_host(None));
        self.emit_event("tool-started", fields.clone()).await?;
        let context = crate::agent_exec::BrokerContext {
            broker: &self.state.agent_broker,
            db: &self.state.db,
            data_dir: &self.state.data_dir,
            session,
            computer: Some(&self.state.computer_broker),
        };
        let (sender, mut output) = mpsc::unbounded_channel();
        let execution = crate::agent_exec::execute_streaming(&context, request, sender);
        tokio::pin!(execution);
        let response = loop {
            tokio::select! {
                biased;
                Some(chunk) = output.recv() => {
                    self.emit_event("tool-output", json!({"toolCallId":request.tool_call_id,"tool":request.tool,"chunk":chunk})).await?;
                }
                result = &mut execution => {
                    while let Ok(chunk) = output.try_recv() {
                        self.emit_event("tool-output", json!({"toolCallId":request.tool_call_id,"tool":request.tool,"chunk":chunk})).await?;
                    }
                    break result.map_err(ApiError::from_anyhow)?;
                }
            }
        };
        fields["sandbox"] = json!(response.sandbox);
        fields["environment"] = json!(response.environment);
        Ok(response)
    }
}
