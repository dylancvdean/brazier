//! Authenticated HTTP routes for Zot persistent agents, scheduled tasks,
//! daemon dreaming, and administrator agent access controls.

use axum::{
    extract::Query,
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, patch, post, put},
};
use brazier_protocol::automations::{
    AdminAccessSummary, AgentAccessDefaults, AutomationActivity, AutomationSettings,
    AutomationsOverview, CreatePersistentAgent, CreatePersistentGoal, CreateScheduledJob,
    DreamRunRecord, PersistentAgent, PersistentGoal, ScheduledJob, SendZotMessageRequest,
    SendZotMessageResponse, SteerGoalRequest, UpdateAutomationSettings, UpdatePersistentAgent,
    UpdatePersistentGoal, UpdateScheduledJob, UpdateUserAccessRequest,
};
use futures::stream::Stream;

use super::*;
use crate::automations as worker;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/automations/overview", get(overview))
        .route("/api/v1/automations/settings", put(update_settings))
        .route("/api/v1/automations/pause", post(pause))
        .route("/api/v1/automations/resume", post(resume))
        .route("/api/v1/automations/stop", post(stop_all))
        .route("/api/v1/automations/access", get(get_admin_access))
        .route(
            "/api/v1/automations/access/defaults",
            put(update_access_defaults),
        )
        .route(
            "/api/v1/automations/access/users/{user_id}",
            put(update_user_access),
        )
        .route(
            "/api/v1/automations/agents",
            get(list_agents).post(create_agent),
        )
        .route("/api/v1/automations/agents/{agent_id}", patch(update_agent))
        .route(
            "/api/v1/automations/agents/{agent_id}/pause",
            post(pause_agent),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/resume",
            post(resume_agent),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/retire",
            post(retire_agent),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/restore",
            post(restore_agent),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/goals",
            get(list_agent_goals).post(create_goal),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/messages",
            get(list_agent_messages)
                .post(send_agent_message)
                .delete(clear_agent_messages),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/messages/stream",
            post(stream_agent_message),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/messages/read",
            post(mark_agent_messages_read),
        )
        .route(
            "/api/v1/automations/agents/{agent_id}/turn",
            get(agent_turn),
        )
        .route(
            "/api/v1/automations/goals/{goal_id}",
            patch(update_goal).delete(delete_goal),
        )
        .route(
            "/api/v1/automations/goals/{goal_id}/steer",
            post(steer_goal),
        )
        .route("/api/v1/automations/goals/{goal_id}/run", post(run_goal))
        .route("/api/v1/automations/jobs", get(list_jobs).post(create_job))
        .route(
            "/api/v1/automations/jobs/{job_id}",
            patch(update_job).delete(delete_job),
        )
        .route("/api/v1/automations/jobs/{job_id}/run", post(run_job))
        .route("/api/v1/automations/dream/run", post(run_dream))
        .route("/api/v1/automations/dream/approve", post(approve_dream))
        .route("/api/v1/automations/dream/decline", post(decline_dream))
        .route("/api/v1/automations/dream/history", get(dream_history))
        .route(
            "/api/v1/automations/dream/history/{run_id}/revert",
            post(revert_dream_run),
        )
        .route("/api/v1/automations/activity", get(list_activity))
        .route(
            "/api/v1/automations/activity/{activity_id}/cancel",
            post(cancel_activity),
        )
}

fn map_store_error(error: anyhow::Error) -> ApiError {
    let msg = error.to_string();
    if msg.contains("not found") {
        ApiError::not_found(msg)
    } else if msg.contains("not enabled") || msg.contains("disabled by host policy") {
        ApiError::forbidden(msg)
    } else if msg.contains("quota")
        || msg.contains("already exists")
        || msg.contains("already active")
        || msg.contains("Cannot revert")
        || msg.contains("changed while dreaming")
    {
        ApiError::conflict(msg)
    } else {
        ApiError::bad_request(msg)
    }
}

fn require_admin(auth: &AuthContext) -> ApiResult<()> {
    if !auth.admin {
        return Err(ApiError::forbidden(
            "Managing host agent access and quotas requires an administrator.",
        ));
    }
    Ok(())
}

async fn overview(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<AutomationsOverview>> {
    let identity = state
        .db
        .daemon_identity(None)
        .await
        .map_err(ApiError::internal)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let stored_mem = auth
        .store(&state)
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let memory_preference = normalized_memory_preference(stored_mem.as_ref());
    let access = state
        .db
        .effective_agent_access(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let admin_access = if auth.admin {
        Some(
            state
                .db
                .admin_access_summary()
                .await
                .map_err(ApiError::internal)?,
        )
    } else {
        None
    };
    let agents = state
        .db
        .list_persistent_agents(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let goals = state
        .db
        .list_persistent_goals(&auth.user_id, None)
        .await
        .map_err(ApiError::internal)?;
    let jobs = state
        .db
        .list_scheduled_jobs(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let pending_dream = state
        .db
        .pending_dream_request(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let dream_history = state
        .db
        .list_dream_runs(&auth.user_id, 20)
        .await
        .map_err(ApiError::internal)?;
    let activity = state
        .db
        .list_automation_activity(&auth.user_id, 40)
        .await
        .map_err(ApiError::internal)?;
    let usage_today = state
        .db
        .automation_usage_today(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let unread_counts = state
        .db
        .zot_unread_counts(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let host_resources = worker::probe_host_resources(&state, &settings).await;

    Ok(Json(AutomationsOverview {
        host_name: identity.display_name,
        host_instance_id: identity.instance_id,
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        settings,
        host_resources: Some(host_resources),
        memory_preference,
        access,
        admin_access,
        agents,
        goals,
        jobs,
        pending_dream,
        dream_history,
        activity,
        usage_today,
        unread_counts,
        default_dream_prompt: brazier_protocol::automations::DEFAULT_DREAM_PROMPT.to_owned(),
    }))
}

async fn update_settings(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(patch): Json<UpdateAutomationSettings>,
) -> ApiResult<Json<AutomationSettings>> {
    let saved = state
        .db
        .update_automation_settings(&auth.user_id, patch)
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok(Json(saved))
}

async fn pause(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<AutomationSettings>> {
    let saved = state
        .db
        .pause_automations(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(saved))
}

async fn resume(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<AutomationSettings>> {
    let saved = state
        .db
        .resume_automations(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    state.automations.notify_change();
    Ok(Json(saved))
}

async fn stop_all(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<AutomationSettings>> {
    state.automations.cancel_for_user(&auth.user_id).await;
    let saved = state
        .db
        .stop_all_automations(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(saved))
}

// ---------------------------------------------------------------------------
// Admin access policy & quotas
// ---------------------------------------------------------------------------

async fn get_admin_access(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<AdminAccessSummary>> {
    require_admin(&auth)?;
    let summary = state
        .db
        .admin_access_summary()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(summary))
}

async fn update_access_defaults(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(defaults): Json<AgentAccessDefaults>,
) -> ApiResult<Json<AdminAccessSummary>> {
    require_admin(&auth)?;
    state
        .db
        .save_agent_access_defaults(defaults)
        .await
        .map_err(ApiError::internal)?;
    let summary = state
        .db
        .admin_access_summary()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(summary))
}

async fn update_user_access(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(user_id): Path<String>,
    Json(req): Json<UpdateUserAccessRequest>,
) -> ApiResult<Json<AdminAccessSummary>> {
    require_admin(&auth)?;
    let (_, revoked) = state
        .db
        .update_user_agent_access(&user_id, req)
        .await
        .map_err(map_store_error)?;
    if revoked {
        state.automations.cancel_for_user(&user_id).await;
    }
    let summary = state
        .db
        .admin_access_summary()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(summary))
}

// ---------------------------------------------------------------------------
// Persistent agents (Zot + named project agents)
// ---------------------------------------------------------------------------

async fn list_agents(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let agents = state
        .db
        .list_persistent_agents(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": agents })))
}

async fn create_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(input): Json<CreatePersistentAgent>,
) -> ApiResult<(StatusCode, Json<PersistentAgent>)> {
    let created = state
        .db
        .create_persistent_agent(&auth.user_id, input)
        .await
        .map_err(map_store_error)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Json(patch): Json<UpdatePersistentAgent>,
) -> ApiResult<Json<PersistentAgent>> {
    let updated = state
        .db
        .update_persistent_agent(&auth.user_id, &agent_id, patch)
        .await
        .map_err(map_store_error)?;
    Ok(Json(updated))
}

async fn pause_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<PersistentAgent>> {
    let updated = state
        .db
        .set_persistent_agent_status(&auth.user_id, &agent_id, "paused")
        .await
        .map_err(map_store_error)?;
    Ok(Json(updated))
}

async fn resume_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<PersistentAgent>> {
    let updated = state
        .db
        .set_persistent_agent_status(&auth.user_id, &agent_id, "active")
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok(Json(updated))
}

async fn retire_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<PersistentAgent>> {
    let updated = state
        .db
        .set_persistent_agent_status(&auth.user_id, &agent_id, "retired")
        .await
        .map_err(map_store_error)?;
    Ok(Json(updated))
}

async fn restore_agent(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<PersistentAgent>> {
    let updated = state
        .db
        .set_persistent_agent_status(&auth.user_id, &agent_id, "active")
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok(Json(updated))
}

// ---------------------------------------------------------------------------
// Goals & steering
// ---------------------------------------------------------------------------

async fn list_agent_goals(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state
        .db
        .get_persistent_agent(&auth.user_id, &agent_id)
        .await
        .map_err(map_store_error)?;
    let goals = state
        .db
        .list_persistent_goals(&auth.user_id, Some(&agent_id))
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": goals })))
}

async fn create_goal(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Json(input): Json<CreatePersistentGoal>,
) -> ApiResult<(StatusCode, Json<PersistentGoal>)> {
    let created = state
        .db
        .create_persistent_goal(&auth.user_id, &agent_id, input)
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_goal(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(goal_id): Path<String>,
    Json(patch): Json<UpdatePersistentGoal>,
) -> ApiResult<Json<PersistentGoal>> {
    let updated = state
        .db
        .update_persistent_goal(&auth.user_id, &goal_id, patch)
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok(Json(updated))
}

async fn delete_goal(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(goal_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let deleted = state
        .db
        .delete_persistent_goal(&auth.user_id, &goal_id)
        .await
        .map_err(ApiError::internal)?;
    if !deleted {
        return Err(ApiError::not_found(format!("goal {goal_id} not found")));
    }
    Ok(Json(json!({ "deleted": true })))
}

async fn steer_goal(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(goal_id): Path<String>,
    Json(req): Json<SteerGoalRequest>,
) -> ApiResult<Json<PersistentGoal>> {
    let updated = state
        .db
        .steer_persistent_goal(&auth.user_id, &goal_id, &req.note)
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok(Json(updated))
}

async fn run_goal(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(goal_id): Path<String>,
) -> ApiResult<Json<AutomationActivity>> {
    let activity = worker::run_goal_now(&state, &auth.user_id, &goal_id, None)
        .await
        .map_err(map_store_error)?;
    Ok(Json(activity))
}

// ---------------------------------------------------------------------------
// Scheduled jobs
// ---------------------------------------------------------------------------

async fn list_jobs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let jobs = state
        .db
        .list_scheduled_jobs(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": jobs })))
}

async fn create_job(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(input): Json<CreateScheduledJob>,
) -> ApiResult<(StatusCode, Json<ScheduledJob>)> {
    let created = state
        .db
        .create_scheduled_job(&auth.user_id, input)
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_job(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(job_id): Path<String>,
    Json(patch): Json<UpdateScheduledJob>,
) -> ApiResult<Json<ScheduledJob>> {
    let updated = state
        .db
        .update_scheduled_job(&auth.user_id, &job_id, patch)
        .await
        .map_err(map_store_error)?;
    state.automations.notify_change();
    Ok(Json(updated))
}

async fn delete_job(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let deleted = state
        .db
        .delete_scheduled_job(&auth.user_id, &job_id)
        .await
        .map_err(ApiError::internal)?;
    if !deleted {
        return Err(ApiError::not_found(format!("job {job_id} not found")));
    }
    Ok(Json(json!({ "deleted": true })))
}

async fn run_job(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(job_id): Path<String>,
) -> ApiResult<Json<AutomationActivity>> {
    let activity = worker::run_job_now(&state, &auth.user_id, &job_id, true)
        .await
        .map_err(map_store_error)?;
    Ok(Json(activity))
}

// ---------------------------------------------------------------------------
// Daemon dreaming controls & history
// ---------------------------------------------------------------------------

async fn run_dream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<DreamRunRecord>> {
    let record = worker::run_dream_now(&state, &auth.user_id, true)
        .await
        .map_err(map_store_error)?;
    Ok(Json(record))
}

async fn approve_dream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<DreamRunRecord>> {
    let _ = state.db.clear_pending_dream_request(&auth.user_id).await;
    let record = worker::run_dream_now(&state, &auth.user_id, true)
        .await
        .map_err(map_store_error)?;
    Ok(Json(record))
}

async fn decline_dream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    state
        .db
        .decline_pending_dream_request(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "declined": true })))
}

async fn dream_history(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let history = state
        .db
        .list_dream_runs(&auth.user_id, 30)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": history })))
}

async fn revert_dream_run(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(run_id): Path<String>,
) -> ApiResult<Json<DreamRunRecord>> {
    let reverted = state
        .db
        .revert_dream_run_tx(&auth.user_id, &run_id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(reverted))
}

// ---------------------------------------------------------------------------
// Activity feed & live cancellation
// ---------------------------------------------------------------------------

async fn list_activity(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let activity = state
        .db
        .list_automation_activity(&auth.user_id, 50)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": activity })))
}

async fn cancel_activity(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(activity_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let cancelled = state
        .automations
        .cancel_activity(&auth.user_id, &activity_id)
        .await;
    Ok(Json(json!({ "cancelled": cancelled })))
}

// ---------------------------------------------------------------------------
// Zot per-agent chat messages (interactive, streaming, proactive & read state)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct MessageListQuery {
    limit: Option<i64>,
}

async fn list_agent_messages(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Query(query): Query<MessageListQuery>,
) -> ApiResult<Json<Value>> {
    let messages = state
        .db
        .list_zot_messages(&auth.user_id, &agent_id, query.limit.unwrap_or(100))
        .await
        .map_err(map_store_error)?;
    Ok(Json(json!({ "data": messages })))
}

async fn send_agent_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Json(body): Json<SendZotMessageRequest>,
) -> ApiResult<Json<SendZotMessageResponse>> {
    let response = worker::send_zot_chat_message(
        &state,
        &auth.user_id,
        &agent_id,
        &body.content,
        body.model.as_deref(),
        None,
    )
    .await
    .map_err(map_store_error)?;
    Ok(Json(response))
}

async fn stream_agent_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Json(body): Json<SendZotMessageRequest>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>>> {
    let content = body.content.trim().to_owned();
    if content.is_empty() {
        return Err(ApiError::bad_request("Message content cannot be empty."));
    }
    // Validate agent existence/status synchronously before opening the SSE stream.
    let agent = state
        .db
        .get_persistent_agent(&auth.user_id, &agent_id)
        .await
        .map_err(map_store_error)?;
    if agent.status == "retired" {
        return Err(ApiError::conflict(format!(
            "{} is retired. Restore it before chatting.",
            agent.name
        )));
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<worker::ZotChatStreamEvent>(64);
    let user_id = auth.user_id.clone();
    let model = body.model.clone();
    let turn_guard = state.automations.begin_zot_chat_turn(&user_id, &agent_id);
    tokio::spawn(async move {
        let _turn_guard = turn_guard;
        if let Err(err) = worker::send_zot_chat_message(
            &state,
            &user_id,
            &agent_id,
            &content,
            model.as_deref(),
            Some(tx.clone()),
        )
        .await
        {
            let _ = tx
                .send(worker::ZotChatStreamEvent::Error {
                    message: err.to_string(),
                })
                .await;
            let _ = tx.send(worker::ZotChatStreamEvent::Done).await;
        }
    });

    let stream = futures::stream::unfold(rx, |mut rx| async move {
        let ev = rx.recv().await?;
        let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_owned());
        Some((Ok(Event::default().data(payload)), rx))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn mark_agent_messages_read(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let updated = state
        .db
        .mark_zot_messages_read(&auth.user_id, &agent_id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(json!({ "marked_read": updated })))
}

async fn clear_agent_messages(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let deleted = state
        .db
        .clear_zot_messages(&auth.user_id, &agent_id)
        .await
        .map_err(map_store_error)?;
    Ok(Json(json!({ "deleted": deleted })))
}

/// Whether the host is still working on a chat reply for this Zot agent.
/// With `wait`, holds the request until the turn finishes or the timeout elapses.
async fn agent_turn(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Query(query): Query<TurnQuery>,
) -> Json<Value> {
    if state
        .db
        .get_persistent_agent(&auth.user_id, &agent_id)
        .await
        .is_err()
    {
        return Json(json!({ "active": false }));
    }
    let active = match query.wait {
        Some(seconds) => {
            state
                .automations
                .wait_zot_chat_turn(
                    &auth.user_id,
                    &agent_id,
                    Duration::from_secs(seconds.min(MAX_WAIT_SECS)),
                )
                .await
        }
        None => state
            .automations
            .zot_chat_turn_active(&auth.user_id, &agent_id),
    };
    Json(json!({ "active": active }))
}
