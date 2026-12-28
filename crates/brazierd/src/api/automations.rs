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
            get(get_job).patch(update_job).delete(delete_job),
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

/// Host-derived local timezone name and UTC offset in minutes. Uses the OS
/// `date` command so the daemon does not need a new dependency; falls back to
/// UTC when unavailable.
pub(super) fn system_timezone_info() -> (String, i32) {
    if let Ok(output) = brazier_protocol::desktop::background_command("date")
        .args(["+%Z|%z"])
        .output()
        && output.status.success()
    {
        let raw = String::from_utf8_lossy(&output.stdout);
        let raw = raw.trim();
        if let Some((name, offset)) = raw.split_once('|') {
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let digits: String = offset.chars().filter(|c| c.is_ascii_digit()).collect();
            if digits.len() == 4 {
                let hours: i32 = digits[..2].parse().unwrap_or(0);
                let minutes: i32 = digits[2..].parse().unwrap_or(0);
                let total = sign * (hours * 60 + minutes);
                let name = if name.trim().is_empty() {
                    format_utc_offset(total)
                } else {
                    name.trim().to_owned()
                };
                return (name, total);
            }
        }
    }
    if cfg!(windows)
        && let Ok(output) = brazier_protocol::desktop::background_command("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "[int][System.TimeZoneInfo]::Local.GetUtcOffset([DateTime]::Now).TotalMinutes",
            ])
            .output()
        && output.status.success()
        && let Ok(minutes) = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<i32>()
    {
        return (format_utc_offset(minutes), minutes);
    }
    ("UTC".to_owned(), 0)
}

async fn system_timezone_info_async() -> (String, i32) {
    tokio::task::spawn_blocking(system_timezone_info)
        .await
        .unwrap_or_else(|_| ("UTC".to_owned(), 0))
}

pub(super) fn format_utc_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let absolute = minutes.abs();
    format!("UTC{sign}{:02}:{:02}", absolute / 60, absolute % 60)
}

fn civil_timestamp_local(epoch_ms: i64, offset_minutes: i32) -> String {
    let total_seconds = epoch_ms.div_euclid(1000) + i64::from(offset_minutes) * 60;
    let days = total_seconds.div_euclid(86_400);
    let seconds_of_day = total_seconds.rem_euclid(86_400);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_position = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_position + 2) / 5 + 1;
    let month = if month_position < 10 {
        month_position + 3
    } else {
        month_position - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60
    )
}

#[derive(Debug, Default, Deserialize)]
struct OverviewQuery {
    activity_limit: Option<i64>,
    activity_offset: Option<i64>,
    dream_limit: Option<i64>,
    dream_offset: Option<i64>,
}

async fn overview(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<OverviewQuery>,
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
    let dream_limit = query.dream_limit.unwrap_or(20).clamp(1, 100);
    let dream_offset = query.dream_offset.unwrap_or(0).max(0);
    let (dream_history, dream_history_total) = state
        .db
        .list_dream_runs_page(&auth.user_id, dream_limit, dream_offset)
        .await
        .map_err(ApiError::internal)?;
    let activity_limit = query.activity_limit.unwrap_or(40).clamp(1, 200);
    let activity_offset = query.activity_offset.unwrap_or(0).max(0);
    let (activity, activity_total) = state
        .db
        .list_automation_activity_page(&auth.user_id, activity_limit, activity_offset)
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
    let (system_timezone, system_utc_offset_minutes) = system_timezone_info_async().await;
    let dream_last_success_ms = settings.dream_last_success_ms;
    let dream_last_attempt_ms = settings.dream_last_attempt_ms;

    Ok(Json(AutomationsOverview {
        host_name: identity.display_name,
        host_instance_id: identity.instance_id,
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        settings,
        system_timezone: system_timezone.clone(),
        system_utc_offset_minutes,
        system_utc_offset: format_utc_offset(system_utc_offset_minutes),
        dream_last_success_ms,
        dream_last_attempt_ms,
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
        activity_total,
        dream_history_total,
        activity_offset,
        activity_limit,
        dream_history_offset: dream_offset,
        dream_history_limit: dream_limit,
    }))
}

async fn update_settings(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(mut patch): Json<UpdateAutomationSettings>,
) -> ApiResult<Json<AutomationSettings>> {
    // Enabling a time window without naming a zone uses the host's local time,
    // unless the user already configured a non-default timezone/offset.
    // Clearing a window (`Some(None)`) or sending explicit values preserves
    // the configured zone.
    let setting_window_hour = matches!(patch.window_start_hour, Some(Some(_)))
        || matches!(patch.window_end_hour, Some(Some(_)));
    let timezone_missing = patch
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none();
    if setting_window_hour && timezone_missing && patch.utc_offset_minutes.is_none() {
        let current = state
            .db
            .automation_settings(&auth.user_id)
            .await
            .map_err(ApiError::internal)?;
        if current.timezone == "UTC" && current.utc_offset_minutes == 0 {
            let (timezone, offset) = system_timezone_info_async().await;
            patch.timezone = Some(timezone);
            patch.utc_offset_minutes = Some(offset);
        }
    }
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

fn activity_json(activity: AutomationActivity) -> Value {
    let mut value = serde_json::to_value(&activity).unwrap_or_else(|_| json!({}));
    value["summary_text"] = json!(activity.summary);
    value["result"] = json!(
        activity
            .detail
            .clone()
            .unwrap_or_else(|| activity.summary.clone())
    );
    value
}

async fn run_goal(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(goal_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let activity = worker::run_goal_now(&state, &auth.user_id, &goal_id, None)
        .await
        .map_err(map_store_error)?;
    Ok(Json(activity_json(activity)))
}

// ---------------------------------------------------------------------------
// Scheduled jobs
// ---------------------------------------------------------------------------

fn schedule_summary(job: &ScheduledJob, utc_offset_minutes: i32) -> String {
    match job.schedule_kind.as_str() {
        "once" => job
            .run_at_ms
            .map(|ms| format!("Once at {}", civil_timestamp_local(ms, utc_offset_minutes)))
            .unwrap_or_else(|| "Once".to_owned()),
        "interval" => format!("Every {} minutes", job.interval_minutes.unwrap_or(60)),
        _ => format!(
            "Daily at {:02}:{:02} ({})",
            job.daily_hour.unwrap_or(9),
            job.daily_minute.unwrap_or(0),
            format_utc_offset(utc_offset_minutes)
        ),
    }
}

async fn job_json(
    state: &AppState,
    auth: &AuthContext,
    settings: &AutomationSettings,
    agents: &HashMap<String, PersistentAgent>,
    job: &ScheduledJob,
) -> Value {
    let mut value = serde_json::to_value(job).unwrap_or_else(|_| json!({}));
    let agent = job.agent_id.as_deref().and_then(|id| agents.get(id));
    let effective_model = job
        .model
        .clone()
        .or_else(|| agent.and_then(|agent| agent.model.clone()));
    let effective_tools = if job.allowed_tools.is_empty() {
        agent
            .map(|agent| agent.allowed_tools.clone())
            .unwrap_or_default()
    } else {
        job.allowed_tools.clone()
    };
    let owner_name = state
        .db
        .get_user(&auth.user_id)
        .await
        .ok()
        .flatten()
        .map(|user| user.name)
        .unwrap_or_else(|| auth.user_id.clone());
    let next_run_local = job
        .next_run_at_ms
        .map(|ms| civil_timestamp_local(ms, settings.utc_offset_minutes));
    value["owner"] = json!({
        "user_id": auth.user_id,
        "name": owner_name,
    });
    value["owner_id"] = json!(auth.user_id);
    value["zot"] = json!(agent.map(|agent| json!({
        "id": agent.id,
        "name": agent.name,
        "status": agent.status,
        "is_primary": agent.is_primary,
        "model": agent.model,
    })));
    value["agent_name"] = json!(agent.map(|agent| json!(agent.name)));
    value["effective_model"] = json!(effective_model);
    value["effective_tools"] = json!(effective_tools);
    value["tool_count"] = json!(effective_tools.len());
    value["schedule_summary"] = json!(schedule_summary(job, settings.utc_offset_minutes));
    value["next_run_at_local"] = json!(next_run_local);
    value["can_run_now"] = json!(true);
    value
}

#[derive(Debug, Default, Deserialize)]
struct JobListQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_jobs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<JobListQuery>,
) -> ApiResult<Json<Value>> {
    let jobs = state
        .db
        .list_scheduled_jobs(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let agents: HashMap<String, PersistentAgent> = state
        .db
        .list_persistent_agents(&auth.user_id)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|agent| (agent.id.clone(), agent))
        .collect();
    let total = jobs.len();
    let offset = query.offset.unwrap_or(0).max(0) as usize;
    let limit = query
        .limit
        .unwrap_or(jobs.len().max(1) as i64)
        .clamp(1, 500) as usize;
    let mut data = Vec::new();
    for job in jobs.iter().skip(offset).take(limit) {
        data.push(job_json(&state, &auth, &settings, &agents, job).await);
    }
    let next_offset = offset.saturating_add(data.len());
    Ok(Json(json!({
        "data": data,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": next_offset < total,
    })))
}

async fn get_job(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let job = state
        .db
        .get_scheduled_job(&auth.user_id, &job_id)
        .await
        .map_err(map_store_error)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let agents: HashMap<String, PersistentAgent> = state
        .db
        .list_persistent_agents(&auth.user_id)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|agent| (agent.id.clone(), agent))
        .collect();
    Ok(Json(json!({
        "job": job_json(&state, &auth, &settings, &agents, &job).await,
        "settings": {
            "timezone": settings.timezone,
            "utc_offset_minutes": settings.utc_offset_minutes,
        },
    })))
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
) -> ApiResult<Json<Value>> {
    let activity = worker::run_job_now(&state, &auth.user_id, &job_id, true)
        .await
        .map_err(map_store_error)?;
    Ok(Json(activity_json(activity)))
}

// ---------------------------------------------------------------------------
// Daemon dreaming controls & history
// ---------------------------------------------------------------------------

fn dream_json(mut record: DreamRunRecord, utc_offset_minutes: i32) -> Value {
    let local = civil_timestamp_local(record.created_at_ms, utc_offset_minutes);
    let summary = format!(
        "Dreaming: {} added, {} updated, {} removed.",
        record.created_count, record.updated_count, record.deleted_count
    );
    let mut value = serde_json::to_value(&record).unwrap_or_else(|_| json!({}));
    value["local_created_at"] = json!(local);
    value["summary"] = json!(summary);
    let _ = &mut record;
    value
}

async fn run_dream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let record = worker::run_dream_now(&state, &auth.user_id, true)
        .await
        .map_err(map_store_error)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(dream_json(record, settings.utc_offset_minutes)))
}

async fn approve_dream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let _ = state.db.clear_pending_dream_request(&auth.user_id).await;
    let record = worker::run_dream_now(&state, &auth.user_id, true)
        .await
        .map_err(map_store_error)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(dream_json(record, settings.utc_offset_minutes)))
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

#[derive(Debug, Default, Deserialize)]
struct PageQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn dream_history(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(30).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).max(0);
    let history = state
        .db
        .list_dream_runs_page(&auth.user_id, limit, offset)
        .await
        .map_err(ApiError::internal)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let data: Vec<Value> = history
        .0
        .into_iter()
        .map(|record| dream_json(record, settings.utc_offset_minutes))
        .collect();
    Ok(Json(json!({
        "data": data,
        "total": history.1,
        "limit": limit,
        "offset": offset,
        "has_more": offset.saturating_add(limit) < history.1,
        "dream_last_success_ms": settings.dream_last_success_ms,
        "dream_last_attempt_ms": settings.dream_last_attempt_ms,
    })))
}

async fn revert_dream_run(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(run_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let reverted = state
        .db
        .revert_dream_run_tx(&auth.user_id, &run_id)
        .await
        .map_err(map_store_error)?;
    let settings = state
        .db
        .automation_settings(&auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let mut value = dream_json(reverted, settings.utc_offset_minutes);
    value["summary"] = json!("Reverted the dream run; its memory changes were undone.");
    Ok(Json(value))
}

// ---------------------------------------------------------------------------
// Activity feed & live cancellation
// ---------------------------------------------------------------------------

async fn list_activity(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    let (activity, total) = state
        .db
        .list_automation_activity_page(&auth.user_id, limit, offset)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "data": activity,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": offset.saturating_add(limit) < total,
    })))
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
    Ok(Json(json!({
        "activity_id": activity_id,
        "cancelled": cancelled,
        "summary": if cancelled {
            "Cancelled the running automation. Its activity will be marked cancelled."
        } else {
            "That automation is not currently running."
        },
    })))
}

// ---------------------------------------------------------------------------
// Zot per-agent chat messages (interactive, streaming, proactive & read state)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct MessageListQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_agent_messages(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Query(query): Query<MessageListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    let (messages, total) = state
        .db
        .list_zot_messages_page(&auth.user_id, &agent_id, limit, offset)
        .await
        .map_err(map_store_error)?;
    Ok(Json(json!({
        "data": messages,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": offset.saturating_add(limit) < total,
    })))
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

#[derive(Deserialize)]
struct MessageReadQuery {
    through: Option<String>,
}

async fn mark_agent_messages_read(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(agent_id): Path<String>,
    Query(query): Query<MessageReadQuery>,
) -> ApiResult<Json<Value>> {
    if let Some(through) = query.through {
        let (marked, remaining) = state
            .db
            .mark_zot_messages_read_through(&auth.user_id, &agent_id, &through)
            .await
            .map_err(map_store_error)?;
        return Ok(Json(
            json!({ "marked_read": marked, "remaining_unread": remaining }),
        ));
    }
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
