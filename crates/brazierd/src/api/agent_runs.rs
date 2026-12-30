mod delegation;
mod interaction;
pub(super) mod turns;
use brazier_storage::agent_run_store::{AgentRunRecord, RunUpdate};
pub use delegation::recover_delegations;
use delegation::{Mailbox, Team};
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
    agent_harness::{
        self, LoopDecision, LoopGuard, RunSummary, compaction, goal, review, subagent,
    },
    agent_types::{
        AgentApproval, AgentEnvironment, AgentPermissionMode, AgentSessionRecord,
        AppendAgentMessage, ApprovalDecisionRequest, ApprovalScope, ApprovalStatus,
        CreateAgentSession, ToolExecRequest, ToolExecResponse, ToolExecStatus, ToolImage,
        UpdateAgentSession,
    },
    client_auth::ClientScope,
};

#[derive(PartialEq, Eq, Hash)]
enum LockKey {
    Workspace(PathBuf),
    Account(String),
}

#[derive(Default)]
pub struct AgentRuns {
    locks: SummaryMutex<HashMap<LockKey, std::sync::Weak<Mutex<()>>>>,
    pub(super) active: Mutex<HashMap<String, ActiveRun>>,
    changed: Notify,
    stopping: AtomicBool,
    close_streams: AtomicBool,
}

pub(super) struct ActiveRun {
    team: std::sync::Weak<Team>,
    id: String,
    cancel: watch::Sender<bool>,
    live: Arc<interaction::Live>,
}

impl AgentRuns {
    pub(super) fn workspace_lock(&self, path: &str) -> Arc<Mutex<()>> {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        self.lock_for(LockKey::Workspace(key))
    }

    /// Serialize changes to folder membership, session settings and run start
    /// for this account only. Never hold the global active map while waiting
    /// for Git. Running tasks do not hold this lock during inference or tools.
    pub(super) fn account_lock(&self, user_id: &str) -> Arc<Mutex<()>> {
        self.lock_for(LockKey::Account(user_id.to_owned()))
    }

    fn lock_for(&self, key: LockKey) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().expect("agent locks");
        locks.retain(|_, lock| lock.strong_count() > 0);
        let entry = locks.entry(key).or_default();
        if let Some(lock) = entry.upgrade() {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        *entry = Arc::downgrade(&lock);
        lock
    }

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
    parent_run: String,
    inbox: Arc<Mutex<()>>,
    parent: String,
    task: String,
    role: subagent::Role,
    slot: u32,
    mailbox: Mailbox,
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
        .route(
            "/api/v1/agent/sessions/{session_id}/undo",
            post(turns::undo),
        )
        .route(
            "/api/v1/agent/sessions/{session_id}/redo",
            post(turns::redo),
        )
        .route(&format!("{RUN}/events"), get(events))
        .route(&format!("{RUN}/wait"), get(wait_run))
        .route(&format!("{RUN}/cancel"), post(cancel))
        .route(
            &format!("{RUN}/delegations/{{child_id}}"),
            post(delegation::manage),
        )
        .route(&format!("{RUN}/resume"), post(resume))
        .route(&format!("{RUN}/approvals/{{approval_id}}"), post(decide))
        .route(
            &format!("{RUN}/steer"),
            post(interaction::steer).layer(DefaultBodyLimit::max(20 * 1024 * 1024)),
        )
        .route(
            &format!("{RUN}/steer/{{steer_id}}"),
            delete(interaction::retract),
        )
        .route(
            &format!("{RUN}/questions/{{question_id}}"),
            post(interaction::answer),
        )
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

fn validate_prompt(text: &str, images: &[String]) -> ApiResult<()> {
    if text.trim().is_empty() && images.is_empty() {
        return Err(ApiError::bad_request("Supply text or at least one image."));
    }
    if images.len() > 8
        || images.iter().any(|url| {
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
    Ok(())
}

async fn start(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(input): Json<StartRun>,
) -> ApiResult<(StatusCode, Json<AgentRunRecord>)> {
    let _account = state
        .agent_runs
        .account_lock(&auth.user_id)
        .lock_owned()
        .await;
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
    validate_prompt(&input.text, &input.images)?;
    let mut active = state.agent_runs.active.lock().await;
    // A client that missed the confirmation sends its steered message again as
    // a new run. It was already read, so answer with the run that read it.
    if let Some(run) = state
        .db
        .run_steered_by(&session_id, &id)
        .await
        .map_err(ApiError::internal)?
    {
        return Ok((StatusCode::OK, Json(run)));
    }
    state.agent_runs.require_running()?;
    let mut payload = json!({ "role": "user", "text": input.text });
    goal::annotate(&mut payload).map_err(ApiError::bad_request)?;
    turns::annotate(&mut payload, &session)?;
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
    let _account = state
        .agent_runs
        .account_lock(&auth.user_id)
        .lock_owned()
        .await;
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

#[derive(Deserialize)]
struct WaitQuery {
    wait: Option<u64>,
}

async fn wait_run(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
    Query(query): Query<WaitQuery>,
) -> ApiResult<Json<Value>> {
    let run = authorized_run(&state, &auth, &session_id, &run_id).await?;
    let Some(seconds) = query.wait else {
        return Ok(Json(json!({ "active": run.is_live() })));
    };
    if !run.is_live() {
        return Ok(Json(json!({ "active": false })));
    }
    let deadline = Instant::now() + Duration::from_secs(seconds.min(3600));
    loop {
        let changed = state.agent_runs.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if current_auth(&state, &auth).await.is_err()
            || state.agent_runs.close_streams.load(Ordering::Acquire)
        {
            return Ok(Json(json!({ "active": false })));
        }
        let Some(current) = state
            .db
            .agent_run(&session_id, &run_id)
            .await
            .map_err(ApiError::internal)?
        else {
            return Ok(Json(json!({ "active": false })));
        };
        if !current.is_live() {
            return Ok(Json(json!({ "active": false })));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Json(json!({ "active": true })));
        }
        let _ = tokio::time::timeout(remaining.min(Duration::from_secs(5)), changed).await;
    }
}

async fn events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
    Query(query): Query<Cursor>,
    headers: HeaderMap,
) -> ApiResult<Sse<impl futures::Stream<Item = Result<Event, Infallible>>>> {
    authorized_run(&state, &auth, &session_id, &run_id).await?;
    let query_after = query.after.unwrap_or_default();
    let header_after = match headers.get("last-event-id") {
        Some(value) => {
            let text = value
                .to_str()
                .map_err(|_| ApiError::bad_request("Last-Event-ID must be an integer."))?
                .trim();
            if text.is_empty() {
                None
            } else {
                Some(
                    text.parse::<i64>()
                        .map_err(|_| ApiError::bad_request("Last-Event-ID must be an integer."))?,
                )
            }
        }
        None => None,
    };
    if query_after < 0 || header_after.is_some_and(|n| n < 0) {
        return Err(ApiError::bad_request(
            "The event cursor cannot be negative.",
        ));
    }
    let mut after = header_after.unwrap_or(query_after);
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
            let start_after = after;
            for row in rows {
                let Some(seq) = row["sequence"].as_i64() else {
                    tracing::warn!(%run_id, "skipping malformed durable agent event without sequence");
                    continue;
                };
                after = after.max(seq);
                let Some(kind) = row["type"].as_str() else {
                    tracing::warn!(%run_id, seq, "skipping malformed durable agent event without type");
                    continue;
                };
                yield Ok(Event::default().id(after.to_string()).event(kind).data(row.to_string()));
            }
            if after == start_after {
                tracing::error!(%run_id, after, "aborting SSE replay after non-advancing event batch");
                break;
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))))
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
            .stop_delegations(&run.id)
            .await
            .map_err(ApiError::internal)?;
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
    let _account = state
        .agent_runs
        .account_lock(&auth.user_id)
        .lock_owned()
        .await;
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
    let profile = model_settings::load(&state.data_dir);
    let team = Arc::new(Team::new(profile.text(&run.model)));
    let live = Arc::new(interaction::Live::default());
    if matches!(mode, RunMode::Compact) {
        live.close();
    }
    active.insert(
        run.session_id.clone(),
        ActiveRun {
            team: Arc::downgrade(&team),
            id: run.id.clone(),
            cancel: cancel.clone(),
            live: Arc::clone(&live),
        },
    );
    state.agent_runs.changed.notify_waiters();
    let worker: futures::future::BoxFuture<'static, ()> = Box::pin(async move {
        let mut runner = Runner {
            pending_delta: None,
            state: &state,
            auth,
            run,
            summary: SummaryMutex::default(),
            live_text: String::new(),
            live_reasoning: String::new(),
            reasoning_started: None,
            reasoning_elapsed: Duration::ZERO,
            delegation,
            team,
            live,
            tool_images: HashMap::new(),
            computer_shots: VecDeque::new(),
            files_before: tokio::sync::OnceCell::new(),
            seen_context: HashSet::new(),
        };
        let session_id = runner.run.session_id.clone();
        let execution = tokio::select! {
            biased;
            _ = cancellation.wait_for(|cancel| *cancel) => None,
            result = runner.execute(mode) => Some(result),
        };
        runner.team.close().await;
        let (status, kind, error, fields, mut message) = match execution {
            Some(Ok(message)) => {
                runner
                    .team
                    .include_changes(runner.summary.get_mut().expect("run summary lock"));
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
            if runner.delegation.is_none()
                && let Err(error) = state.db.stop_delegations(&runner.run.id).await
            {
                tracing::error!(%error, %session_id, "failed to record cancelled delegations");
            }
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
        runner.finish_turn(status).await;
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

pub(super) async fn current_auth(state: &AppState, auth: &AuthContext) -> ApiResult<AuthContext> {
    let Some(id) = &auth.client_id else {
        return Ok(auth.clone());
    };
    let client = state
        .db
        .api_client(id)
        .await
        .map_err(ApiError::internal)?
        .filter(|client| client.revoked_at.is_none() && client.user_id == auth.user_id)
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

/// How often a turn that ended early is asked to continue before the run fails.
const MAX_UNFINISHED_TURNS: u32 = 2;

/// Streamed text reaches clients in batches this long. Every event is a durable
/// write that wakes each follower, so one per token is far too many.
const DELTA_BATCH: Duration = Duration::from_millis(50);
/// Give up on an internal summary only once the model goes quiet. A busy local
/// model may need minutes just to read the prompt.
const SUMMARY_IDLE: Duration = Duration::from_secs(90);
const SUMMARY_LIMIT: Duration = Duration::from_secs(300);

struct PendingDelta {
    channel: String,
    text: String,
    since: Instant,
}

struct Runner<'a> {
    pending_delta: Option<PendingDelta>,
    state: &'a AppState,
    auth: AuthContext,
    run: AgentRunRecord,
    summary: SummaryMutex<RunSummary>,
    live_text: String,
    live_reasoning: String,
    reasoning_started: Option<Instant>,
    reasoning_elapsed: Duration,
    delegation: Option<Delegation>,
    team: Arc<Team>,
    live: Arc<interaction::Live>,
    tool_images: HashMap<String, Vec<ToolImage>>,
    computer_shots: VecDeque<String>,
    /// The workspace's files before this run first changed any.
    files_before: tokio::sync::OnceCell<Option<(PathBuf, String)>>,
    /// Folder instructions already shown in this run.
    seen_context: HashSet<String>,
}

/// How often a failing workspace check sends the agent back to work.
const MAX_FAILED_CHECKS: u32 = 3;

/// The end of a command's output, where failures are summed up.
fn tail(text: &str, chars: usize) -> &str {
    match text.char_indices().rev().nth(chars.saturating_sub(1)) {
        Some((start, _)) => &text[start..],
        None => text,
    }
}

#[derive(serde::Serialize)]
struct Call {
    id: String,
    name: String,
    arguments: Value,
    /// Why the arguments could not be read, in words for the model.
    #[serde(skip_serializing)]
    invalid: Option<String>,
}

struct StartedTool {
    request: ToolExecRequest,
    response: ApiResult<ToolExecResponse>,
    fields: Value,
}

/// What the approve-for-me reviewer decided for one held approval.
enum ApprovalReviewOutcome {
    AutoApproved,
    AutoDeclined(String),
    UserDecided,
    NeedsUser,
}

enum ReviewWait {
    Completed(Result<String, String>),
    UserDecided,
}

/// A one-shot internal question that is not part of the conversation.
fn utility_request(model: &str, system: &str, text: &str, max_tokens: u32) -> Value {
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": text},
        ],
        "stream": true,
        "brazier_mode": "agent",
        "max_tokens": max_tokens,
        "temperature": 0.2,
        "enable_reasoning": false,
        "skip_profile_system_prompt": true,
    })
}

fn concurrent_tool(call: &Call, catalog: &[&Value]) -> bool {
    catalog.iter().any(|entry| {
        entry["name"] == call.name
            && call.name != interaction::ASK_TOOL
            && entry["default_environment"] != "host"
            && (call.name == subagent::TOOL
                || matches!(entry["risk"].as_str(), Some("safe" | "read")))
    })
}

/// The answer to a call for a tool this turn does not have, with the names it
/// does have so the next call can be a real one.
fn unknown_tool_error(name: &str, catalog: &[&Value]) -> String {
    let names: Vec<_> = catalog
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    format!(
        "There is no tool named `{name}` in this turn. Nothing was run. The tools you have are: {}.",
        names.join(", ")
    )
}

impl Call {
    fn prepare(call: llama::AccumulatedToolCall, enabled: &[&str], catalog: &[&Value]) -> Self {
        let name = agent_harness::stream::logical_name(&call.name, enabled);
        let schema = catalog
            .iter()
            .find(|tool| tool["name"] == name)
            .map_or(&Value::Null, |tool| &tool["input_schema"]);
        let arguments = agent_harness::stream::repair_arguments(&name, &call.arguments, schema);
        let invalid = arguments
            .is_none()
            .then(|| agent_harness::stream::argument_error(&name, &call.arguments, schema));
        Self {
            id: call.id,
            name,
            invalid,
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
                self.compact(&transcript, None, false, true).await?;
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
        let request: ChatCompletionRequest =
            serde_json::from_value(utility_request(&self.run.model, system, text, max_tokens))?;
        let mut tokens = queued_model_stream(self.state, &self.auth.user_id, request, true)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
        let mut splitter = agent_harness::stream::Splitter::default();
        let mut prose = String::new();
        while let Some(event) = tokens.recv().await {
            match event? {
                StreamEvent::Content(delta) => {
                    for (channel, chunk) in splitter.push(&delta) {
                        if channel == "text" {
                            prose.push_str(&chunk);
                        }
                    }
                }
                StreamEvent::Reasoning(_) => splitter.backend_reasoning(),
                StreamEvent::End => {
                    if let (Some(("text", chunk)), _) = splitter.finish() {
                        prose.push_str(&chunk);
                    }
                    return Ok(prose);
                }
                _ => {}
            }
        }
        anyhow::bail!("agent model stream closed early")
    }

    /// Prose for a compaction. Whatever was written before a stall still beats
    /// dropping the whole summary.
    async fn summarize(&self, input: &str) -> Option<String> {
        let request: ChatCompletionRequest = serde_json::from_value(utility_request(
            &self.run.model,
            compaction::SUMMARY_PROMPT,
            input,
            1200,
        ))
        .ok()?;
        let mut prose = String::new();
        let outcome = tokio::time::timeout(SUMMARY_LIMIT, async {
            let mut tokens = queued_model_stream(self.state, &self.auth.user_id, request, true)
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?;
            loop {
                match tokio::time::timeout(SUMMARY_IDLE, tokens.recv()).await? {
                    Some(event) => match event? {
                        StreamEvent::Content(delta) => prose.push_str(&delta),
                        StreamEvent::End => return anyhow::Ok(()),
                        _ => {}
                    },
                    None => anyhow::bail!("stream closed early"),
                }
            }
        })
        .await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, run_id = %self.run.id, "compaction summary cut short")
            }
            Err(_) => tracing::warn!(run_id = %self.run.id, "compaction summary took too long"),
        }
        (!prose.trim().is_empty()).then_some(prose)
    }

    async fn compact(
        &self,
        transcript: &[crate::agent_types::AgentMessageRecord],
        context: Option<u32>,
        clip_tail: bool,
        manual: bool,
    ) -> ApiResult<bool> {
        let ledger = self
            .state
            .db
            .list_tool_executions(&self.run.session_id)
            .await
            .map_err(ApiError::internal)?;
        let roster = self
            .state
            .db
            .session_delegations(&self.run.session_id)
            .await
            .map_err(ApiError::internal)?;
        let plan = compaction::plan(
            transcript,
            &ledger,
            &roster,
            compaction::keep_budget(context),
            clip_tail,
        );
        if manual {
            self.summary
                .lock()
                .expect("run summary lock")
                .compacted_messages = Some(plan.removed);
        }
        // A manual request on a short task should neither reassign message IDs
        // nor copy every retained attachment into another durable event.
        if plan.removed == 0 && !plan.clipped {
            return Ok(false);
        }
        let narrative = if plan.removed > 0 {
            self.emit_event(
                "model-loading",
                json!({"phase":"compacting","message":"Compacting context…"}),
            )
            .await?;
            self.summarize(&plan.narrative_input).await
        } else {
            None
        };
        let (summary, narrative, source) =
            compaction::merge(narrative.as_deref(), plan.previous.as_deref(), &plan.facts);
        self.state
            .db
            .compact_agent_run(
                &self.run,
                json!({
                    "activeGoal": goal::active(transcript), "turnMode": turns::mode(transcript).map(turns::TurnMode::as_str), "summary": summary, "removedMessages": plan.removed, "summarySource": source,
                    "narrative": narrative, "carriedRequests": plan.requests,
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
            "declined" => "auto_declined",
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

    async fn record_review_decision(
        &self,
        approval: &AgentApproval,
        approved: bool,
        note: String,
    ) -> ApiResult<bool> {
        let auth = current_auth(self.state, &self.auth).await?;
        let recorded = decide_agent_approval(
            State(self.state.clone()),
            Extension(auth),
            Path(approval.id.clone()),
            Json(ApprovalDecisionRequest {
                decision: if approved { "approve" } else { "deny" }.into(),
                scope: Some(ApprovalScope::Once),
                note: Some(note),
                expected_execution_location: Some(approval.execution_location.clone()),
            }),
        )
        .await;
        let wanted = if approved {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Denied
        };
        Ok(matches!(recorded, Ok(Json(decision)) if decision.status == wanted))
    }

    async fn wait_for_review_or_decision(
        &self,
        approval: &AgentApproval,
        input: &str,
    ) -> ApiResult<ReviewWait> {
        let review = tokio::time::timeout(
            Duration::from_secs(120),
            self.model_text(review::SYSTEM, input, 1024),
        );
        tokio::pin!(review);
        let notifier = self.state.agent_broker.approvals_notifier();
        loop {
            let notified = notifier.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let current = self
                .state
                .db
                .approval(&approval.id)
                .await
                .map_err(ApiError::internal)?;
            if current.status != ApprovalStatus::Pending {
                return Ok(ReviewWait::UserDecided);
            }
            tokio::select! {
                biased;
                response = &mut review => {
                    return Ok(ReviewWait::Completed(match response {
                        Ok(Ok(text)) => Ok(text),
                        Ok(Err(_)) | Err(_) => Err("The review could not complete.".into()),
                    }));
                }
                _ = &mut notified => {}
            }
        }
    }

    async fn decline_reviewed_approval(
        &mut self,
        call: &Call,
        approval: &AgentApproval,
        reason: &str,
    ) -> ApiResult<ApprovalReviewOutcome> {
        self.review_event(call, approval, "declined", Some(reason), RunUpdate::Event)
            .await?;
        let note = format!("Approve for me declined: {reason}");
        if self.record_review_decision(approval, false, note).await? {
            return Ok(ApprovalReviewOutcome::AutoDeclined(reason.to_owned()));
        }
        let current = self
            .state
            .db
            .approval(&approval.id)
            .await
            .map_err(ApiError::internal)?;
        if current.status != ApprovalStatus::Pending {
            return Ok(ApprovalReviewOutcome::UserDecided);
        }
        Err(ApiError::internal(
            "Approve for me could not record its declined decision.",
        ))
    }

    async fn review_approval(
        &mut self,
        call: &Call,
        approval: &AgentApproval,
    ) -> ApiResult<ApprovalReviewOutcome> {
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
            return Ok(ApprovalReviewOutcome::NeedsUser);
        }
        let compacted = session.compaction.as_ref().is_some_and(|compaction| {
            compaction["instructionsCompacted"].as_bool() == Some(true)
                || compaction["removedMessages"]
                    .as_u64()
                    .is_none_or(|count| count != 0)
        });
        if let Some(reason) = review::ineligible(approval)
            .or(compacted
                .then_some("Instructions were compacted. Please review this action directly."))
        {
            self.review_event(call, approval, "escalated", Some(reason), RunUpdate::Event)
                .await?;
            return Ok(ApprovalReviewOutcome::NeedsUser);
        }
        let reason = {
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
            let input = match review::input(
                &instructions,
                approval,
                call.arguments["reason"].as_str(),
                self.delegation
                    .as_ref()
                    .map(|delegation| delegation.task.as_str()),
            ) {
                Ok(input) => input,
                Err(reason) => return self.decline_reviewed_approval(call, approval, reason).await,
            };
            self.review_event(call, approval, "started", None, RunUpdate::Event)
                .await?;
            match self.wait_for_review_or_decision(approval, &input).await? {
                ReviewWait::UserDecided => {
                    return Ok(ApprovalReviewOutcome::UserDecided);
                }
                ReviewWait::Completed(Ok(text)) => {
                    let verdict = review::verdict(&text);
                    if verdict.approved {
                        let latest = self
                            .state
                            .db
                            .agent_session(&session.id)
                            .await
                            .map_err(ApiError::internal)?;
                        if latest.permission_mode != AgentPermissionMode::ApproveForMe {
                            self.review_event(
                                call,
                                approval,
                                "escalated",
                                Some("Approve for me was turned off during the review."),
                                RunUpdate::Event,
                            )
                            .await?;
                            return Ok(ApprovalReviewOutcome::NeedsUser);
                        }
                        let note = format!("Approved for you by model review: {}", verdict.reason);
                        if self.record_review_decision(approval, true, note).await? {
                            self.review_event(
                                call,
                                approval,
                                "approved",
                                Some(&verdict.reason),
                                RunUpdate::Event,
                            )
                            .await?;
                            return Ok(ApprovalReviewOutcome::AutoApproved);
                        }
                        let current = self
                            .state
                            .db
                            .approval(&approval.id)
                            .await
                            .map_err(ApiError::internal)?;
                        if current.status != ApprovalStatus::Pending {
                            return Ok(ApprovalReviewOutcome::UserDecided);
                        }
                        return self
                            .decline_reviewed_approval(
                                call,
                                approval,
                                "The review approval could not be recorded.",
                            )
                            .await;
                    }
                    verdict.reason
                }
                ReviewWait::Completed(Err(reason)) => reason,
            }
        };
        self.decline_reviewed_approval(call, approval, &reason)
            .await
    }

    async fn emit_delta(&mut self, channel: &str, delta: &str) -> ApiResult<()> {
        if delta.is_empty() {
            return Ok(());
        }
        if channel == "reasoning" {
            self.reasoning_started.get_or_insert_with(Instant::now);
            self.live_reasoning.push_str(delta);
        } else {
            self.pause_reasoning_timer();
            self.live_text.push_str(delta);
        }
        // A parent may draft an answer before collecting its background work.
        // Hold both text and reasoning deltas so clients never display a
        // discarded draft or leak stale reasoning into reconciliation.
        if !self.team.has_unread() {
            if self
                .pending_delta
                .as_ref()
                .is_some_and(|pending| pending.channel != channel)
            {
                self.flush_delta().await?;
            }
            let pending = self.pending_delta.get_or_insert_with(|| PendingDelta {
                channel: channel.to_owned(),
                text: String::new(),
                since: Instant::now(),
            });
            pending.text.push_str(delta);
            if pending.since.elapsed() >= DELTA_BATCH {
                self.flush_delta().await?;
            }
        }
        Ok(())
    }

    async fn flush_delta(&mut self) -> ApiResult<()> {
        if let Some(pending) = self.pending_delta.take() {
            self.emit_event(
                "text-delta",
                json!({"channel":pending.channel, "delta":pending.text}),
            )
            .await?;
        }
        Ok(())
    }

    /// The next stream item. Text already received is published on time even
    /// when the model pauses, and always before any other kind of event.
    async fn next_item(
        &mut self,
        tokens: &mut mpsc::Receiver<anyhow::Result<StreamEvent>>,
    ) -> ApiResult<Option<anyhow::Result<StreamEvent>>> {
        let item = match self.pending_delta.as_ref().map(|pending| pending.since) {
            None => tokens.recv().await,
            Some(since) => {
                let wait = DELTA_BATCH.saturating_sub(since.elapsed());
                match tokio::time::timeout(wait, tokens.recv()).await {
                    Ok(item) => item,
                    Err(_) => {
                        self.flush_delta().await?;
                        tokens.recv().await
                    }
                }
            }
        };
        if !matches!(
            item,
            Some(Ok(StreamEvent::Content(_) | StreamEvent::Reasoning(_)))
        ) {
            self.flush_delta().await?;
        }
        Ok(item)
    }

    fn pause_reasoning_timer(&mut self) {
        if let Some(started) = self.reasoning_started.take() {
            self.reasoning_elapsed += started.elapsed();
        }
    }

    fn take_reasoning_ms(&mut self) -> Option<u64> {
        self.pause_reasoning_timer();
        let ms = std::mem::take(&mut self.reasoning_elapsed).as_millis() as u64;
        (ms > 0).then_some(ms)
    }

    fn take_partial_message(&mut self, error: &str) -> Option<AppendAgentMessage> {
        let reasoning_ms = self.take_reasoning_ms();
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
            if let Some(ms) = reasoning_ms {
                payload["reasoningMs"] = json!(ms);
            }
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
                let start_after = after;
                for event in events {
                    let Some(seq) = event["sequence"].as_i64() else {
                        tracing::warn!(run_id = %self.run.id, "skipping malformed durable agent event on resume");
                        continue;
                    };
                    after = after.max(seq);
                    let Some(kind) = event["type"].as_str() else {
                        tracing::warn!(run_id = %self.run.id, seq, "skipping malformed durable agent event without type on resume");
                        continue;
                    };
                    self.summary
                        .get_mut()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .observe(kind, &event);
                }
                if after == start_after {
                    tracing::error!(run_id = %self.run.id, after, "aborting resume replay after non-advancing event batch");
                    break;
                }
            }
        }
        if resumed && self.delegation.is_none() {
            self.restore_team().await?;
        }
        let session_id = self.run.session_id.clone();
        let settings = self.state.runtime.settings().await;
        let mut guard = LoopGuard::default();
        let mut progress = subagent::ProgressGuard::default();
        let mut pause = None;
        let mut last_goal_check = None;
        let mut rounds = 0;
        let mut overflow_retried = false;
        let mut already_compacted = false;
        // Files changed since the workspace's check last ran.
        let mut unchecked = false;
        let mut failed_checks = 0;
        // Consecutive turns that neither answered nor called a tool.
        let mut unfinished_turns = 0;
        let mut context = model_settings::load(&self.state.data_dir)
            .text(&self.run.model)
            .and_then(|profile| profile.context_size)
            .or_else(|| {
                (!remote::is_remote_model(&self.run.model)).then_some(settings.context_size)
            });
        let parallel = agent_harness::parallel_tools(&self.run.model);
        'turn: loop {
            self.reasoning_started = None;
            self.reasoning_elapsed = Duration::ZERO;
            self.auth = current_auth(self.state, &self.auth).await?;
            require_inference(&self.auth)?;
            let Json(prompt) = agent_system_prompt(
                State(self.state.clone()),
                Extension(self.auth.clone()),
                Path(session_id.clone()),
            )
            .await?;
            if let Some(child) = &self.delegation {
                let _inbox = child.inbox.lock().await;
                if !child.mailbox.borrow().pending.is_empty() {
                    self.state
                        .db
                        .consume_delegation(&child.parent_run, &self.run)
                        .await
                        .map_err(ApiError::internal)?;
                    delegation::take_messages(&child.mailbox);
                    guard = LoopGuard::default();
                    progress = subagent::ProgressGuard::default();
                    pause = None;
                    self.state.agent_runs.changed.notify_waiters();
                }
            }
            let steering = self.live.take_steering();
            if !steering.is_empty() {
                for message in steering {
                    self.commit("user", message, RunUpdate::Checkpoint).await?;
                }
                // New instructions deserve a fresh allowance.
                guard = LoopGuard::default();
                progress = subagent::ProgressGuard::default();
                pause = None;
                rounds = 0;
                unfinished_turns = 0;
            }
            let transcript = self
                .state
                .db
                .agent_messages(&session_id)
                .await
                .map_err(ApiError::internal)?;
            let mode = turns::mode(&transcript).filter(|_| self.delegation.is_none());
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
                .filter(|tool| {
                    self.delegation.as_ref().is_none_or(|child| {
                        let name = tool["name"].as_str().unwrap_or_default();
                        name != subagent::TOOL
                            && name != interaction::ASK_TOOL
                            && name != crate::agent_computer::TOOL_NAME
                            && !delegation::is_control(name)
                            && (!child.role.read_only() || delegation::read_only_tool(name))
                    })
                })
                .filter(|tool| {
                    mode.is_none()
                        || turns::TurnMode::allows(tool["name"].as_str().unwrap_or_default())
                })
                .filter(|tool| {
                    self.auth.computer_use || tool["name"] != crate::agent_computer::TOOL_NAME
                })
                .collect::<Vec<_>>();
            let exhausted = pause.is_some()
                || settings
                    .max_tool_rounds
                    .is_some_and(|limit| rounds >= limit);
            let computer_targets: Vec<String> = prompt["computer_use_targets"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let definitions: Vec<_> = if exhausted {
                Vec::new()
            } else {
                prepared_tools
                    .iter()
                    .map(|tool| {
                        if tool["name"] == crate::agent_computer::TOOL_NAME {
                            json!({
                                "type": "function",
                                "function": {
                                    "name": tool["name"],
                                    "description": crate::agent_computer::description_for_targets(&computer_targets),
                                    "parameters": crate::agent_computer::schema_for_targets(&computer_targets),
                                }
                            })
                        } else {
                            json!({
                                "type": "function",
                                "function": {
                                    "name": tool["name"],
                                    "description": tool["description"],
                                    "parameters": tool["input_schema"],
                                }
                            })
                        }
                    })
                    .collect()
            };
            let mut system_prompt_value = if let Some(child) = &self.delegation {
                let base = prompt["system_prompt"].as_str().unwrap_or_default();
                json!(format!(
                    "{base}\n\nYou are a delegated subagent executing a focused task for a parent agent. Report concise, concrete findings back to the parent agent.\nDo not ask the human user clarifying questions; state any assumptions or blockers in your final report.\n{}",
                    child.role.instructions()
                ))
            } else {
                prompt["system_prompt"].clone()
            };
            if let Some(mode) = mode {
                system_prompt_value = json!(format!(
                    "{}\n{}",
                    system_prompt_value.as_str().unwrap_or_default(),
                    mode.guide()
                ));
            }
            let objective = if self.delegation.is_none() && mode.is_none() {
                let active = goal::active(&transcript);
                if let Some(command) = transcript
                    .last()
                    .and_then(|m| m.payload["goalCommand"].as_str())
                {
                    let text = match (command, active) {
                        ("clear", _) => "Goal cleared.".to_owned(),
                        (_, Some(current)) => format!("Active goal: {current}"),
                        _ => "No active goal. Use /goal followed by an objective.".to_owned(),
                    };
                    return Ok(Some(AppendAgentMessage {
                        role: "assistant".into(),
                        payload: json!({"role":"assistant","text":text}),
                    }));
                }
                active
            } else {
                None
            };
            if objective.is_some() {
                system_prompt_value = json!(format!(
                    "{}\n{}",
                    system_prompt_value.as_str().unwrap_or_default(),
                    goal::GUIDE
                ));
            }
            let partial = (self.delegation.is_some() || objective.is_some()) && exhausted;
            if partial {
                let reason = pause.unwrap_or("configured tool round limit reached");
                system_prompt_value = json!(format!(
                    "{}\nTool use paused: {reason}. Give a partial report now, including findings, edits, verification, and what remains. Do not call tools.",
                    system_prompt_value.as_str().unwrap_or_default()
                ));
            }
            if exhausted && !partial {
                system_prompt_value = json!(format!(
                    "{}\nYou have used all the tool calls this turn allows. Do not call tools. Answer the user now from what you already have, and say what is left undone.",
                    system_prompt_value.as_str().unwrap_or_default()
                ));
            }
            let messages = agent_harness::request_messages(
                &system_prompt_value,
                objective
                    .map(|text| json!({"role":"user","text":format!("Active goal: {text}")}))
                    .into_iter()
                    .chain(transcript.iter().map(|entry| entry.payload.clone())),
                settings.drop_reasoning_between_turns,
                &self.tool_images,
            );
            if !already_compacted
                && let Some(context) = context
                && compaction::should_compact(
                    &transcript,
                    system_prompt_value.as_str().map_or(0, str::len)
                        + objective.map_or(0, str::len)
                        + definitions
                            .iter()
                            .map(|tool| tool.to_string().len())
                            .sum::<usize>(),
                    context,
                )
            {
                already_compacted = true;
                if self
                    .compact(&transcript, Some(context), false, false)
                    .await?
                {
                    continue;
                }
            }
            require_request_blobs(self.state, &self.auth, &messages).await?;
            let mut request: ChatCompletionRequest = serde_json::from_value(json!({
                "model": self.run.model, "messages": messages, "stream": true, "brazier_mode": "agent",
                "llama_slot": self.delegation.as_ref().map_or(0, |d| d.slot),
                "tools": (!definitions.is_empty()).then_some(definitions),
            })).map_err(ApiError::internal)?;
            request.prompt_cache_user = Some(self.auth.user_id.clone());
            let mut tokens =
                queued_model_stream(self.state, &self.auth.user_id, request, true).await?;
            let mut splitter = agent_harness::stream::Splitter::default();
            let mut calls = Vec::new();
            let mut ended = false;
            let mut cut_off = false;
            while let Some(item) = self.next_item(&mut tokens).await? {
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
                            if self.compact(&transcript, None, true, false).await? {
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
                    StreamEvent::ClientToolCalls(turn_calls) => {
                        self.pause_reasoning_timer();
                        calls = turn_calls;
                    }
                    StreamEvent::Load { phase, message } => {
                        self.emit_event(
                            "model-loading",
                            json!({ "phase": phase, "message": message }),
                        )
                        .await?
                    }
                    StreamEvent::GenerationStats {
                        prompt_tokens,
                        completion_tokens,
                        ..
                    } => {
                        self.emit_event("token-usage", json!({"promptTokens":prompt_tokens,"completionTokens":completion_tokens})).await?;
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
                    StreamEvent::FinishReason(reason) => {
                        cut_off = crate::engine::answer_finish_reason(Some(&reason)) == "length";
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
            self.flush_delta().await?;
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
            let reasoning_ms = self.take_reasoning_ms();
            if !reasoning.is_empty() {
                assistant["reasoning"] = json!(reasoning);
                if let Some(ms) = reasoning_ms {
                    assistant["reasoningMs"] = json!(ms);
                }
            }
            if partial {
                let reason = pause.unwrap_or("configured tool round limit reached");
                assistant["partial"] = json!(true);
                assistant["text"] = json!(format!(
                    "Partial report ({reason}). {}",
                    assistant["text"].as_str().unwrap_or_default()
                ));
            }
            if calls.is_empty() {
                if self.team.has_unread() {
                    let reports = self.collect_background().await;
                    let text = format!(
                        "Delegation results (tool data). Reconcile these before answering: {reports}"
                    );
                    self.commit(
                        "system",
                        json!({"role":"system","text":text,"delegatedRunIds":delegation::report_ids(&reports)}),
                        RunUpdate::Checkpoint,
                    )
                    .await?;
                    continue;
                }
                if let Some(child) = &self.delegation
                    && !child.mailbox.borrow().stopped
                    && !child.mailbox.borrow().pending.is_empty()
                {
                    self.commit("assistant", assistant, RunUpdate::Checkpoint)
                        .await?;
                    continue;
                }
                let empty = assistant["text"]
                    .as_str()
                    .is_none_or(|text| text.trim().is_empty());
                if self.live.has_steering() {
                    if !empty {
                        self.commit("assistant", assistant, RunUpdate::Checkpoint)
                            .await?;
                    }
                    continue;
                }
                if !exhausted && (empty || cut_off) {
                    if unfinished_turns >= MAX_UNFINISHED_TURNS {
                        if !empty {
                            self.commit("assistant", assistant, RunUpdate::Checkpoint)
                                .await?;
                        }
                        return Err(ApiError::engine_failure(if cut_off {
                            "The model kept reaching its response token limit, so the task may be unfinished."
                        } else {
                            "The model stopped without a reply, so the task may be unfinished."
                        }));
                    }
                    unfinished_turns += 1;
                    if !empty {
                        self.commit("assistant", assistant, RunUpdate::Checkpoint)
                            .await?;
                    }
                    let text = if cut_off {
                        "Your last turn was cut off at the response token limit. Continue from where it stopped, and be brief."
                    } else {
                        "Your last turn had no reply and no tool call. Continue the task with a tool call, or give your final answer if it is done."
                    };
                    self.commit(
                        "system",
                        json!({"role":"system","text":text}),
                        RunUpdate::Checkpoint,
                    )
                    .await?;
                    continue;
                }
                if !exhausted && let Some(command) = self.check_command().await? {
                    let bash_enabled = prepared_tools.iter().any(|tool| tool["name"] == "bash");
                    if !bash_enabled {
                        if unchecked {
                            unchecked = false;
                            assistant["text"] = json!(format!(
                                "{}\n\nSkipped workspace check `{command}` because the `bash` tool is disabled in this session.",
                                assistant["text"].as_str().unwrap_or_default()
                            ));
                        }
                    } else {
                        if unchecked && failed_checks < MAX_FAILED_CHECKS {
                            unchecked = false;
                            let call = Call {
                                id: format!("check-{}", uuid::Uuid::new_v4()),
                                name: "bash".into(),
                                arguments: json!({"command": command}),
                                invalid: None,
                            };
                            let (output, failed) =
                                match self.start_tool(&call, &prepared_tools, None).await? {
                                    Ok(started) => self.finish_tool(&call, started).await?,
                                    Err(result) => result,
                                };
                            if failed {
                                failed_checks += 1;
                                self.commit("assistant", assistant, RunUpdate::Checkpoint)
                                    .await?;
                                let output = tail(&output, 4000);
                                self.commit("system", json!({"role":"system","text":format!(
                                    "This workspace's check runs when you finish. `{command}` did not pass:\n{output}\n\nFix what your changes broke. If it is not caused by them, say so and finish."
                                )}), RunUpdate::Checkpoint).await?;
                                continue;
                            }
                            failed_checks = 0;
                        }
                        if failed_checks > 0 {
                            assistant["text"] = json!(format!(
                                "{}\n\nThe workspace check `{command}` did not pass when it last ran.",
                                assistant["text"].as_str().unwrap_or_default()
                            ));
                        }
                    }
                }
                if let Some(objective) = objective
                    && !exhausted
                {
                    let answer = assistant["text"].as_str().unwrap_or_default();
                    let input = goal::review_input(objective, &transcript, answer);
                    let verdict = self
                        .model_text(goal::REVIEW, &input, 256)
                        .await
                        .unwrap_or_default();
                    match normalize_goal_verdict(&verdict) {
                        Some("VERIFIED") => {
                            assistant["activeGoal"] = Value::Null;
                            assistant["goalStatus"] = json!("verified");
                        }
                        Some("CONTINUE") if last_goal_check != Some(rounds) => {
                            last_goal_check = Some(rounds);
                            self.commit("system", json!({"role":"system","text":"Goal verification found unfinished work. Continue with a concrete action or report the specific blocker."}), RunUpdate::Checkpoint).await?;
                            continue;
                        }
                        _ => {
                            assistant["text"] = json!(format!(
                                "{answer}\n\nGoal paused. Completion could not be verified."
                            ));
                            assistant["goalStatus"] = json!("blocked");
                        }
                    }
                }
                if !self.live.close() {
                    self.commit("assistant", assistant, RunUpdate::Checkpoint)
                        .await?;
                    continue;
                }
                return Ok(Some(AppendAgentMessage {
                    role: "assistant".into(),
                    payload: assistant,
                }));
            }
            unfinished_turns = 0;
            let narration = assistant["text"].as_str().unwrap_or_default().to_owned();
            let mut outcomes = Vec::new();
            assistant["toolCalls"] = json!(calls);
            self.commit("assistant", assistant, RunUpdate::ToolsPending)
                .await?;
            rounds += 1;
            let mut halt = false;
            for wave in agent_harness::tool_waves_by_group(&calls, |call| {
                if call.name == subagent::TOOL {
                    Some(0u8)
                } else if parallel && concurrent_tool(call, &prepared_tools) {
                    Some(1u8)
                } else {
                    None
                }
            }) {
                let checks = wave.iter().map(|call| {
                    let exempt = matches!(call.name.as_str(), "wait_agent" | "list_agents");
                    let notice = if halt {
                        Some("Tool skipped after repeated calls.")
                    } else if exempt {
                        None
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
                    (call, notice, exempt)
                }).collect::<Vec<_>>();
                let mut results = Vec::with_capacity(wave.len());
                for group in checks.chunks(crate::model_settings::MAX_SUBAGENTS_LIMIT as usize) {
                    let mut batch = Vec::with_capacity(group.len());
                    for &(call, notice, _) in group {
                        batch.push(self.start_tool(call, &prepared_tools, notice));
                    }
                    results.extend(join_all(batch).await);
                }
                for ((call, notice, exempt), result) in checks.into_iter().zip(results) {
                    let (output, error) = match result? {
                        Ok(started) => self.finish_tool(call, started).await?,
                        Err(result) => result,
                    };
                    if self.delegation.is_some() || objective.is_some() {
                        use std::hash::{DefaultHasher, Hash, Hasher};
                        let mut hash = DefaultHasher::new();
                        (&call.name, &output).hash(&mut hash);
                        outcomes.push((error, hash.finish()));
                    }
                    let output = if notice.is_none() && !exempt {
                        guard.after(&call.name, &call.arguments, error, &output)
                    } else {
                        output
                    };
                    let delivered_edits = (call.name == subagent::TOOL
                        || delegation::is_control(&call.name))
                        && serde_json::from_str::<Value>(&output)
                            .is_ok_and(|result| !delegation::report_ids(&result).is_empty());
                    if delivered_edits || (!error && agent_harness::changes_files(&call.name)) {
                        guard.workspace_changed();
                        unchecked = true;
                    }
                    let output = if error {
                        output
                    } else {
                        self.after_tool(call, output).await?
                    };
                    self.commit_tool(call, &output, error).await?;
                }
            }
            if self.delegation.is_some() || objective.is_some() {
                pause = if halt {
                    Some("repeated blocked tool call")
                } else {
                    progress.observe(&narration, &outcomes)
                };
            } else if halt && self.live.close() {
                return Ok(None);
            }
            self.emit("run-checkpoint", json!({}), None, RunUpdate::Checkpoint)
                .await?;
            already_compacted = false;
            overflow_retried = false;
        }
    }

    /// The command this workspace runs before a task that edited files may end.
    /// Subagents leave it to the task that started them.
    async fn check_command(&self) -> ApiResult<Option<String>> {
        if self.delegation.is_some() {
            return Ok(None);
        }
        let session =
            authorized_agent_session(self.state, &self.auth, &self.run.session_id).await?;
        match agent_session_workspace_key(self.state, &session)? {
            Some(workspace) => {
                workspace_check_command(self.state, &session.user_id, &workspace).await
            }
            None => Ok(None),
        }
    }

    async fn commit_tool(&mut self, call: &Call, output: &str, error: bool) -> ApiResult<()> {
        let mut payload = json!({
            "role":"tool","tool":call.name,"toolCallId":call.id,"output":output,"isError":error,
        });
        if (call.name == subagent::TOOL || delegation::is_control(&call.name))
            && let Ok(result) = serde_json::from_str::<Value>(output)
        {
            payload["delegatedRunIds"] = json!(delegation::report_ids(&result));
        }
        self.commit("tool", payload, RunUpdate::Event).await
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
            return Ok(Err((unknown_tool_error(&call.name, catalog), true)));
        };
        if let Some(problem) = &call.invalid {
            return Ok(Err((problem.clone(), true)));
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
            Ok(session) if delegation::is_control(&call.name) || call.name == subagent::TOOL => {
                self.remember_files(&session).await;
                let output = self.delegate(&auth, &session, call, fields).await?;
                return Ok(Err(output));
            }
            Ok(_) if call.name == interaction::ASK_TOOL => {
                return self.ask_user(call, fields).await.map(Err);
            }
            Ok(session) => {
                if let Some(problem) = self.before_hooks(&session, call).await? {
                    return self.tool_failure(fields, problem, true).await.map(Err);
                }
                self.exec_tool(&session, &request, &mut fields).await
            }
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
            // Present the approval before the model review runs so the user can
            // override the reviewer while it is still evaluating.
            self.emit(
                "approval-required",
                json!({ "toolCallId":call.id, "approval":approval }),
                None,
                RunUpdate::AwaitingApproval(&id),
            )
            .await?;
            let review = self.review_approval(call, approval).await?;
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
            let source = match review {
                ApprovalReviewOutcome::AutoApproved | ApprovalReviewOutcome::AutoDeclined(_) => {
                    "model-review"
                }
                ApprovalReviewOutcome::NeedsUser | ApprovalReviewOutcome::UserDecided => {
                    if matches!(
                        decided.status,
                        ApprovalStatus::Approved | ApprovalStatus::Denied
                    ) {
                        "user"
                    } else {
                        "system"
                    }
                }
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
                    "autoApproved": matches!(review, ApprovalReviewOutcome::AutoApproved),
                    "scope": decided.scope,
                    "note": decided.note,
                }),
                None,
                RunUpdate::ApprovalResolved,
            )
            .await?;
            if decided.status != ApprovalStatus::Approved {
                let error = match &review {
                    ApprovalReviewOutcome::AutoDeclined(reason) => format!(
                        "Approve for me declined this action: {}.\n\
                         Do not retry or rephrase this action; adapt or explain the blocker.",
                        reason.trim_end_matches('.')
                    ),
                    _ if decided.status == ApprovalStatus::Denied => match decided
                        .note
                        .as_deref()
                        .map(str::trim)
                        .filter(|note| !note.is_empty())
                    {
                        Some(note) => {
                            format!("The user denied this action. Note from user: {note}")
                        }
                        None => "The user denied this action.".to_owned(),
                    },
                    _ => "The approval is no longer available.".to_owned(),
                };
                return self.tool_failure(fields, error, true).await;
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
                fields["exitCode"] = json!(response.exit_code);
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
        let command_rules = turns::command_rules(self.state, session).await?;
        let context = crate::agent_exec::BrokerContext {
            command_rules: &command_rules,
            broker: &self.state.agent_broker,
            db: &self.state.db,
            data_dir: &self.state.data_dir,
            session,
            computer: Some(&self.state.computer_broker),
        };
        let (sender, mut output) = mpsc::unbounded_channel();
        let _workspace = if !delegation::read_only_tool(&request.tool)
            && let Some(path) = session.workspace_path.as_deref()
        {
            Some(
                self.state
                    .agent_runs
                    .workspace_lock(path)
                    .lock_owned()
                    .await,
            )
        } else {
            None
        };
        if !delegation::read_only_tool(&request.tool) {
            self.remember_files(session).await;
        }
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

fn normalize_goal_verdict(raw: &str) -> Option<&'static str> {
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return None;
    }
    let inspect = |token: &str| {
        let upper = token
            .trim_matches(|ch: char| !ch.is_ascii_alphanumeric())
            .to_ascii_uppercase();
        match upper.as_str() {
            "VERIFIED" => Some("VERIFIED"),
            "CONTINUE" => Some("CONTINUE"),
            _ => None,
        }
    };
    if let Some(verdict) = inspect(cleaned) {
        return Some(verdict);
    }
    cleaned.lines().rev().find_map(|line| {
        let trimmed = line.trim();
        inspect(trimmed).or_else(|| trimmed.split_whitespace().next().and_then(inspect))
    })
}

#[cfg(test)]
mod goal_verdict_tests {
    use super::normalize_goal_verdict;

    #[test]
    fn normalizes_goal_verdict_with_punctuation_and_casing() {
        assert_eq!(normalize_goal_verdict("VERIFIED"), Some("VERIFIED"));
        assert_eq!(normalize_goal_verdict("  verified.\n"), Some("VERIFIED"));
        assert_eq!(normalize_goal_verdict("**CONTINUE**"), Some("CONTINUE"));
        assert_eq!(
            normalize_goal_verdict("Analysis complete.\nVERIFIED"),
            Some("VERIFIED")
        );
        assert_eq!(normalize_goal_verdict("BLOCKED"), None);
    }
}
