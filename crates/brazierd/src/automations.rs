//! Daemon-owned background scheduler and workers for Zot persistent agents,
//! scheduled tasks, and transactional dreaming.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use brazier_protocol::{
    automations::{
        AutomationActivity, AutomationSettings, CreatePersistentGoal, DEFAULT_DREAM_PROMPT,
        DreamRunRecord, HostResources, PersistentAgent, PersistentGoal, ScheduledJob,
        SendZotMessageResponse, UpdateAutomationSettings, UpdatePersistentGoal, ZotMessage,
        ZotToolEvent,
    },
    types::{ChatCompletionRequest, Memory, MemoryTurn, ModelDescriptor, OpenAiMessage},
};
use brazier_runtime::engine::StreamEvent;
use brazier_storage::automation_store::{
    EnqueueOutcome, GoalReview, ValidatedDreamProposal, compute_next_run_ms,
    host_utc_offset_minutes, now_ms, within_execution_window,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, watch};

use crate::{AppState, api::MEMORY_PREFERENCE_KEY};

/// Tracks live background runs so Pause/Stop/Revoke/Cancel can halt in-flight inference promptly,
/// plus active interactive Zot chat turns so mobile clients can wait for replies across reconnects.
#[derive(Default)]
pub struct AutomationsRuntime {
    active: Mutex<HashMap<String, ActiveRun>>,
    chat_turns: StdMutex<HashMap<(String, String), ActiveChatTurn>>,
    wake: Notify,
}

struct ActiveRun {
    user_id: String,
    cancel: watch::Sender<bool>,
}

struct ActiveChatTurn {
    count: usize,
    done: watch::Sender<bool>,
}

/// RAII guard tracking an in-flight interactive Zot chat turn.
pub struct ZotChatTurnGuard {
    runtime: Arc<AutomationsRuntime>,
    key: (String, String),
}

impl Drop for ZotChatTurnGuard {
    fn drop(&mut self) {
        let mut turns = self
            .runtime
            .chat_turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let finished = if let Some(entry) = turns.get_mut(&self.key) {
            entry.count = entry.count.saturating_sub(1);
            entry.count == 0
        } else {
            false
        };
        if finished && let Some(entry) = turns.remove(&self.key) {
            let _ = entry.done.send(true);
        }
    }
}

impl AutomationsRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notify_change(&self) {
        self.wake.notify_one();
    }

    /// Marks an interactive Zot chat turn active until the returned guard drops.
    pub fn begin_zot_chat_turn(
        self: &Arc<Self>,
        user_id: &str,
        agent_id: &str,
    ) -> ZotChatTurnGuard {
        let key = (user_id.to_owned(), agent_id.to_owned());
        let mut turns = self
            .chat_turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        turns
            .entry(key.clone())
            .and_modify(|entry| entry.count += 1)
            .or_insert_with(|| {
                let (done, _) = watch::channel(false);
                ActiveChatTurn { count: 1, done }
            });
        ZotChatTurnGuard {
            runtime: Arc::clone(self),
            key,
        }
    }

    /// Whether an interactive Zot chat turn is currently running for `(user_id, agent_id)`.
    pub fn zot_chat_turn_active(&self, user_id: &str, agent_id: &str) -> bool {
        let turns = self
            .chat_turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        turns.contains_key(&(user_id.to_owned(), agent_id.to_owned()))
    }

    /// Waits up to `limit` for an interactive Zot chat turn to finish.
    /// Returns `true` if the turn is still running afterwards.
    pub async fn wait_zot_chat_turn(&self, user_id: &str, agent_id: &str, limit: Duration) -> bool {
        let key = (user_id.to_owned(), agent_id.to_owned());
        let rx = {
            let turns = self
                .chat_turns
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            turns.get(&key).map(|entry| entry.done.subscribe())
        };
        let Some(mut rx) = rx else {
            return false;
        };
        let _ = tokio::time::timeout(limit, rx.wait_for(|finished| *finished)).await;
        self.zot_chat_turn_active(user_id, agent_id)
    }

    pub async fn active_count_for(&self, user_id: &str) -> usize {
        self.active
            .lock()
            .await
            .values()
            .filter(|run| run.user_id == user_id)
            .count()
    }

    async fn register(&self, activity_id: String, user_id: String) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        self.active.lock().await.insert(
            activity_id,
            ActiveRun {
                user_id,
                cancel: tx,
            },
        );
        rx
    }

    async fn unregister(&self, activity_id: &str) {
        self.active.lock().await.remove(activity_id);
    }

    /// Cancels all live background runs belonging to `user_id`.
    pub async fn cancel_for_user(&self, user_id: &str) {
        let active = self.active.lock().await;
        for run in active.values() {
            if run.user_id == user_id {
                run.cancel.send_replace(true);
            }
        }
    }

    /// Cancels one live background run owned by `user_id`.
    pub async fn cancel_activity(&self, user_id: &str, activity_id: &str) -> bool {
        let active = self.active.lock().await;
        if let Some(run) = active.get(activity_id)
            && run.user_id == user_id
        {
            run.cancel.send_replace(true);
            return true;
        }
        false
    }

    pub async fn shutdown(&self) {
        let active = self.active.lock().await;
        for run in active.values() {
            run.cancel.send_replace(true);
        }
    }
}

/// Spawns the background scheduler loop. It sleeps between checks without
/// keeping any model loaded until admitted work is actually due.
pub fn spawn_scheduler(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = state.automations.wake.notified() => {}
            }
            if let Err(error) = tick_all_users(&state).await {
                tracing::warn!(%error, "automation scheduler tick failed");
            }
        }
    })
}

async fn tick_all_users(state: &AppState) -> anyhow::Result<()> {
    let users = state.db.list_enabled_automation_users().await?;
    let host_offset = host_utc_offset_minutes(now_ms());
    for user_id in users {
        if let Err(error) = tick_user(state, &user_id, host_offset).await {
            tracing::warn!(%user_id, %error, "automation scheduler tick for user failed");
        }
    }
    Ok(())
}

/// The host's local time zone name and current UTC offset in minutes. The
/// offset is the one the scheduler follows; the OS `date` command only names
/// the zone, and a plain `UTC+hh:mm` label stands in when it gives no name for
/// that offset.
pub fn system_timezone_info() -> (String, i32) {
    let offset = host_utc_offset_minutes(now_ms());
    (host_zone_name(offset), offset)
}

fn host_zone_name(offset: i32) -> String {
    if let Ok(output) = brazier_protocol::desktop::background_command("date")
        .args(["+%Z|%z"])
        .output()
        && output.status.success()
    {
        let raw = String::from_utf8_lossy(&output.stdout);
        if let Some((name, date_offset)) = raw.trim().split_once('|') {
            let sign = if date_offset.starts_with('-') { -1 } else { 1 };
            let digits: String = date_offset.chars().filter(|c| c.is_ascii_digit()).collect();
            if digits.len() == 4 && !name.trim().is_empty() {
                let hours: i32 = digits[..2].parse().unwrap_or(0);
                let minutes: i32 = digits[2..].parse().unwrap_or(0);
                if sign * (hours * 60 + minutes) == offset {
                    return name.trim().to_owned();
                }
            }
        }
    }
    format_utc_offset(offset)
}

pub fn format_utc_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let absolute = minutes.abs();
    format!("UTC{sign}{:02}:{:02}", absolute / 60, absolute % 60)
}

/// Whether interactive inference holds the GPU queue. Another user's chat
/// counts too: the queue reports it as `busy_with_other_user`, not `running`,
/// and background work started then competes with it for the same GPU.
fn foreground_inference_active(status: &crate::fair_queue::QueueStatus) -> bool {
    status.running > 0 || status.busy_with_other_user
}

/// Take a due job's occurrence. True when this tick should start it.
///
/// The occurrence key keeps two ticks from starting the same run. The job's
/// next run moves past it here, before the run starts, because the run only
/// records its outcome when it gets that far: a daemon that stops mid-run, or
/// a run that fails early, would otherwise leave the job due at a key that is
/// already taken, and it would never run again. A job already stuck that way
/// is moved on to its next occurrence.
pub(crate) async fn dispatch_due_job(
    state: &AppState,
    user_id: &str,
    job: &ScheduledJob,
    due: i64,
    now: i64,
    utc_offset_minutes: i32,
) -> anyhow::Result<bool> {
    let occurrence_key = format!("job:{}:{}:{due}", job.id, job.revision);
    let created = matches!(
        state
            .db
            .enqueue_automation_task(
                user_id,
                &occurrence_key,
                "scheduled_job",
                job.agent_id.as_deref(),
                None,
                Some(&job.id),
            )
            .await?,
        EnqueueOutcome::Created(_)
    );
    // A one-off job has no later occurrence, so it is reserved to none.
    let next = if job.schedule_kind == "once" {
        None
    } else {
        compute_next_run_ms(
            &job.schedule_kind,
            job.interval_minutes,
            job.daily_hour,
            job.daily_minute,
            job.run_at_ms,
            utc_offset_minutes,
            now,
        )
    };
    let reserved = state
        .db
        .reserve_scheduled_job_run(user_id, &job.id, due, next)
        .await?;
    // Still due at a key already taken: its only run never finished. Like a
    // recurring job's interrupted occurrence it is not run again, and with
    // nothing left to run it is switched off and shown as interrupted.
    if job.schedule_kind == "once" && reserved && !created {
        state
            .db
            .record_scheduled_job_outcome(
                user_id,
                &job.id,
                "interrupted",
                Some("The run was interrupted before it finished."),
                None,
                None,
                true,
            )
            .await?;
    }
    Ok(created)
}

pub(crate) async fn tick_user(
    state: &AppState,
    user_id: &str,
    host_offset: i32,
) -> anyhow::Result<()> {
    let mut settings = state.db.automation_settings(user_id).await?;
    // Schedules follow the host's clock, so when its offset moves (daylight
    // saving, or a new time zone) the saved one follows and daily jobs move
    // to the same local time. This is checked first because the execution
    // window below reads the saved offset too.
    if settings.utc_offset_minutes != host_offset {
        let timezone = tokio::task::spawn_blocking(move || host_zone_name(host_offset))
            .await
            .unwrap_or_else(|_| format_utc_offset(host_offset));
        settings = state
            .db
            .update_automation_settings(
                user_id,
                UpdateAutomationSettings {
                    timezone: Some(timezone),
                    utc_offset_minutes: Some(host_offset),
                    ..Default::default()
                },
            )
            .await?;
    }
    if !settings.enabled || settings.paused || settings.stopped_at.is_some() {
        return Ok(());
    }

    let now = now_ms();
    if !within_execution_window(&settings, now) {
        return Ok(());
    }

    // Foreground chat/voice takes priority over background inference.
    if settings.idle_only && foreground_inference_active(&state.gpu_queue.status(user_id)) {
        return Ok(());
    }

    // Live host resource guards (AC power, minimum free RAM, CPU load ceiling).
    let resources = probe_host_resources(state, &settings).await;
    if let Some(reason) = resources.launch_blocked_reason.as_deref() {
        tracing::debug!(%user_id, %reason, "deferring automated work due to host resources");
        return Ok(());
    }

    let active_now = state.automations.active_count_for(user_id).await as i64;
    if active_now >= settings.max_concurrent_runs {
        return Ok(());
    }

    let usage = state.db.automation_usage_today(user_id).await?;
    if usage.runs_today >= settings.max_daily_runs {
        return Ok(());
    }
    if let Some(cap) = settings.max_daily_tokens
        && usage.tokens_today >= cap
    {
        return Ok(());
    }

    // 1. Due scheduled jobs (coalesced, deduplicated by occurrence key).
    let jobs = state.db.list_scheduled_jobs(user_id).await?;
    for job in jobs {
        if !job.enabled {
            continue;
        }
        let Some(due) = job.next_run_at_ms else {
            continue;
        };
        if due > now {
            continue;
        }
        if dispatch_due_job(state, user_id, &job, due, now, settings.utc_offset_minutes).await? {
            let state = state.clone();
            let user_id = user_id.to_owned();
            let job_id = job.id.clone();
            tokio::spawn(async move {
                if let Err(error) = run_job_now(&state, &user_id, &job_id, false).await {
                    tracing::warn!(%user_id, %job_id, %error, "scheduled job run failed");
                }
            });
            return Ok(());
        }
    }

    // 2. Due Zot persistent agent goals (requires admin access + user opt-in).
    if settings.persistent_agent_enabled {
        let access = state.db.effective_agent_access(user_id).await?;
        if access.persistent_agent_allowed && !access.over_quota {
            let agents: HashMap<String, PersistentAgent> = state
                .db
                .list_persistent_agents(user_id)
                .await?
                .into_iter()
                .filter(|a| a.status == "active")
                .map(|a| (a.id.clone(), a))
                .collect();
            let goals = state.db.list_persistent_goals(user_id, None).await?;
            for goal in goals {
                if goal.status != "active" || !agents.contains_key(&goal.agent_id) {
                    continue;
                }
                let Some(due) = goal.next_review_at_ms else {
                    continue;
                };
                if due > now {
                    continue;
                }
                if state
                    .db
                    .claim_due_goal(user_id, &goal, now, settings.max_run_seconds)
                    .await?
                {
                    let state = state.clone();
                    let user_id = user_id.to_owned();
                    let goal_id = goal.id.clone();
                    tokio::spawn(async move {
                        if let Err(error) =
                            run_goal_now(&state, &user_id, &goal_id, Some(goal.revision + 1)).await
                        {
                            tracing::warn!(%user_id, %goal_id, %error, "Zot goal review failed");
                        }
                    });
                    return Ok(());
                }
            }
        }
    }

    // 3. Scheduled daemon dreaming (independent of Zot persistent agent).
    maybe_schedule_dream(state, user_id, &settings, now).await?;

    Ok(())
}

async fn maybe_schedule_dream(
    state: &AppState,
    user_id: &str,
    settings: &AutomationSettings,
    now: i64,
) -> anyhow::Result<()> {
    let mem_pref = state
        .db
        .user(user_id)
        .preference(MEMORY_PREFERENCE_KEY)
        .await?;
    let enabled = mem_pref
        .as_ref()
        .and_then(|v| v.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if !enabled {
        return Ok(());
    }
    let mode = mem_pref
        .as_ref()
        .and_then(|v| v.get("dreaming"))
        .and_then(Value::as_str)
        .unwrap_or("off");
    if mode == "off" {
        return Ok(());
    }
    let interval_days = mem_pref
        .as_ref()
        .and_then(|v| v.get("dream_interval_days"))
        .and_then(Value::as_i64)
        .unwrap_or(7)
        .max(1);
    let interval_ms = interval_days * 24 * 60 * 60 * 1000;
    let last_attempt = settings
        .dream_last_attempt_ms
        .or(settings.dream_last_success_ms)
        .or_else(|| {
            mem_pref
                .as_ref()
                .and_then(|v| v.get("last_dream_at"))
                .and_then(Value::as_i64)
        })
        .unwrap_or(0);
    if now - last_attempt < interval_ms {
        return Ok(());
    }

    // Check whether there are new conversations or activity since the source cursor.
    let conversations = state.db.user(user_id).list_conversations(None).await?;
    let new_sources = count_conversations_since(&conversations, settings.dream_source_cursor_ms);
    if new_sources == 0 {
        return Ok(());
    }

    if mode == "ask" {
        if state.db.pending_dream_request(user_id).await?.is_none() {
            state
                .db
                .upsert_pending_dream_request(
                    user_id,
                    "New conversation history is ready for memory consolidation.",
                    new_sources,
                )
                .await?;
        }
        return Ok(());
    }

    // Auto mode: enqueue deduplicated occurrence for this interval bucket.
    let bucket = now / interval_ms.max(1);
    let occurrence_key = format!("dream:{user_id}:{bucket}");
    if matches!(
        state
            .db
            .enqueue_automation_task(user_id, &occurrence_key, "dreaming", None, None, None)
            .await?,
        EnqueueOutcome::Created(_)
    ) {
        let state = state.clone();
        let user_id = user_id.to_owned();
        tokio::spawn(async move {
            if let Err(error) = run_dream_now(&state, &user_id, false).await {
                tracing::warn!(%user_id, %error, "daemon dreaming pass failed");
            }
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Live host resource admission & resource-aware model selection
// ---------------------------------------------------------------------------

const MIB: u64 = 1024 * 1024;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Probe live host resources (available RAM, AC/battery state, CPU load, and
/// currently resident local chat model) and evaluate launch guards for `settings`.
pub async fn probe_host_resources(
    state: &AppState,
    settings: &AutomationSettings,
) -> HostResources {
    let snap = tokio::task::spawn_blocking(brazier_runtime::system_resources::probe)
        .await
        .unwrap_or(brazier_runtime::system_resources::HostResourceSnapshot {
            total_memory_bytes: None,
            available_memory_bytes: None,
            on_ac_power: None,
            battery_percent: None,
            cpu_load_ratio: None,
            logical_cpus: 1,
        });
    // Our own background run uses the GPU too, and must not hold back the next.
    let gpu_busy_percent = if settings.idle_only && state.automations.active.lock().await.is_empty()
    {
        tokio::task::spawn_blocking(brazier_runtime::system_resources::gpu_busy_percent)
            .await
            .unwrap_or(None)
    } else {
        None
    };
    let loaded = state.runtime.loaded_chat_model().await;
    let (loaded_chat_model, loaded_chat_model_bytes) = match loaded {
        Some((id, bytes)) => (Some(id), bytes),
        None => (None, None),
    };
    let mut resources = HostResources {
        total_memory_bytes: snap.total_memory_bytes,
        available_memory_bytes: snap.available_memory_bytes,
        on_ac_power: snap.on_ac_power,
        battery_percent: snap.battery_percent,
        cpu_load_ratio: snap.cpu_load_ratio,
        gpu_busy_percent,
        logical_cpus: snap.logical_cpus,
        loaded_chat_model,
        loaded_chat_model_bytes,
        launch_blocked_reason: None,
    };
    resources.launch_blocked_reason = check_host_launch_guard(settings, &resources);
    resources
}

/// Evaluates whether automatic background runs should be deferred right now
/// based on live host power, available RAM, CPU load, and GPU use.
pub fn check_host_launch_guard(
    settings: &AutomationSettings,
    resources: &HostResources,
) -> Option<String> {
    if settings.require_ac_power && resources.on_ac_power == Some(false) {
        let pct = resources
            .battery_percent
            .map(|p| format!(" ({p}%)"))
            .unwrap_or_default();
        return Some(format!(
            "Deferred: host is on battery power{pct} and AC power is required."
        ));
    }

    if let Some(min_mb) = settings.min_free_memory_mb
        && min_mb > 0
        && let Some(avail) = resources.available_memory_bytes
    {
        let required = (min_mb as u64).saturating_mul(MIB);
        if avail < required {
            return Some(format!(
                "Deferred: {:.1} GiB RAM available (minimum {:.1} GiB required).",
                avail as f64 / GIB,
                required as f64 / GIB
            ));
        }
    }

    if let Some(max_cpu) = settings.max_cpu_load_percent
        && max_cpu > 0
        && let Some(ratio) = resources.cpu_load_ratio
    {
        let current_pct = (ratio * 100.0).round() as i64;
        if current_pct > max_cpu {
            return Some(format!(
                "Deferred: CPU load is {current_pct}% (limit {max_cpu}%)."
            ));
        }
    }

    if settings.idle_only
        && let Some(gpu) = resources.gpu_busy_percent
        && gpu >= brazier_runtime::system_resources::GPU_BUSY_PERCENT
    {
        return Some(format!(
            "Deferred: the GPU is {gpu}% busy, and background work waits until it is idle."
        ));
    }

    None
}

fn is_remote_model(model_id: &str, descriptor: Option<&ModelDescriptor>) -> bool {
    model_id.starts_with("remote:") || descriptor.is_some_and(|d| d.engine == "remote")
}

/// Conservative RAM estimate for loading a local model: ~1.2× weight size + 512 MiB KV/runtime overhead.
pub fn estimated_model_ram_bytes(size_bytes: u64) -> u64 {
    size_bytes
        .saturating_mul(12)
        .checked_div(10)
        .unwrap_or(size_bytes)
        .saturating_add(512 * MIB)
}

fn effective_background_budget_bytes(
    settings: &AutomationSettings,
    resources: &HostResources,
) -> Option<u64> {
    let reserve_bytes = settings
        .min_free_memory_mb
        .filter(|&m| m > 0)
        .map(|m| (m as u64).saturating_mul(MIB))
        .unwrap_or(1024 * MIB);
    let from_avail = resources
        .available_memory_bytes
        .map(|avail| avail.saturating_sub(reserve_bytes));
    let from_cap = settings
        .max_background_memory_mb
        .filter(|&m| m > 0)
        .map(|m| (m as u64).saturating_mul(MIB));
    match (from_avail, from_cap) {
        (Some(a), Some(c)) => Some(a.min(c)),
        (Some(a), None) => Some(a),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

/// Pure model-selection decision given the preferred model, resource settings,
/// live host snapshot, and installed model catalog.
///
/// Guarantees:
/// - Never silently switches from a local model to a remote (potentially paid) provider.
/// - Reuses an already-loaded local model when `model_selection_policy == "prefer_loaded"`.
/// - Steps down to `fallback_model` or the largest fitting local chat model when
///   `model_selection_policy == "auto_fit_fallback"`.
pub fn select_model_for_resources(
    preferred_model: &str,
    settings: &AutomationSettings,
    resources: &HostResources,
    installed_models: &[ModelDescriptor],
) -> Result<String, String> {
    let find_desc = |id: &str| installed_models.iter().find(|m| m.id == id);
    let loaded = resources.loaded_chat_model.as_deref();
    let policy = settings.model_selection_policy.as_str();

    // 1. `prefer_loaded`: reuse an already-resident local chat model to avoid weight churn.
    if policy == "prefer_loaded"
        && let Some(loaded_id) = loaded
    {
        let desc = find_desc(loaded_id);
        let is_local_chat = !is_remote_model(loaded_id, desc)
            && desc.is_none_or(|d| d.operations.iter().any(|op| op == "chat"));
        if is_local_chat {
            return Ok(loaded_id.to_owned());
        }
    }

    let preferred_desc = find_desc(preferred_model);
    if is_remote_model(preferred_model, preferred_desc) {
        // Remote inference does not consume local host RAM.
        return Ok(preferred_model.to_owned());
    }

    if loaded == Some(preferred_model) {
        // Already loaded in memory — zero additional load footprint.
        return Ok(preferred_model.to_owned());
    }

    let budget = effective_background_budget_bytes(settings, resources);
    let preferred_fits = match (preferred_desc.and_then(|d| d.size_bytes), budget) {
        (Some(size), Some(limit)) => estimated_model_ram_bytes(size) <= limit,
        _ => true,
    };
    if preferred_fits {
        return Ok(preferred_model.to_owned());
    }

    let limit = budget.unwrap_or(0);
    let needed = preferred_desc
        .and_then(|d| d.size_bytes)
        .map(estimated_model_ram_bytes)
        .unwrap_or(0);

    if policy != "auto_fit_fallback" {
        return Err(format!(
            "Deferred: '{preferred_model}' needs ~{:.1} GiB RAM, exceeding background budget (~{:.1} GiB).",
            needed as f64 / GIB,
            limit as f64 / GIB
        ));
    }

    // 2. `auto_fit_fallback`: try explicit local fallback first.
    if let Some(fallback_id) = settings
        .fallback_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fb_desc = find_desc(fallback_id);
        if !is_remote_model(fallback_id, fb_desc)
            && fb_desc.is_some_and(|d| d.operations.iter().any(|op| op == "chat"))
        {
            let fb_fits = loaded == Some(fallback_id)
                || fb_desc
                    .and_then(|d| d.size_bytes)
                    .is_none_or(|sz| estimated_model_ram_bytes(sz) <= limit);
            if fb_fits {
                return Ok(fallback_id.to_owned());
            }
        }
    }

    // 3. Otherwise pick the largest installed local chat model that fits the budget
    //    (or an already-loaded local chat model if present).
    if let Some(loaded_id) = loaded {
        let desc = find_desc(loaded_id);
        if !is_remote_model(loaded_id, desc)
            && desc.is_some_and(|d| d.operations.iter().any(|op| op == "chat"))
        {
            return Ok(loaded_id.to_owned());
        }
    }

    let best_local = installed_models
        .iter()
        .filter(|m| {
            !is_remote_model(&m.id, Some(m))
                && m.operations.iter().any(|op| op == "chat")
                && m.size_bytes
                    .is_some_and(|sz| estimated_model_ram_bytes(sz) <= limit)
        })
        .max_by_key(|m| m.size_bytes.unwrap_or(0));

    if let Some(chosen) = best_local {
        return Ok(chosen.id.clone());
    }

    Err(format!(
        "Deferred: no installed local chat model fits within the current memory budget (~{:.1} GiB).",
        limit as f64 / GIB
    ))
}

// ---------------------------------------------------------------------------
// Inference helpers
// ---------------------------------------------------------------------------

async fn resolve_model_for_user(
    state: &AppState,
    settings: &AutomationSettings,
    explicit: Option<&str>,
    fallback: Option<&str>,
    manual: bool,
) -> anyhow::Result<String> {
    let models = state.runtime.cached_models().await.unwrap_or_default();
    let preferred = if let Some(m) = explicit.map(str::trim).filter(|m| !m.is_empty()) {
        m.to_owned()
    } else if let Some(m) = fallback.map(str::trim).filter(|m| !m.is_empty()) {
        m.to_owned()
    } else {
        let runtime_settings = state.runtime.settings().await;
        if let Some(m) = runtime_settings
            .default_chat_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            m.to_owned()
        } else {
            models
                .iter()
                .find(|m| m.operations.iter().any(|op| op == "chat"))
                .map(|m| m.id.clone())
                .context("No chat model is configured or installed on this host.")?
        }
    };

    if manual && settings.model_selection_policy == "configured_only" {
        return Ok(preferred);
    }

    let resources = probe_host_resources(state, settings).await;
    if !manual && let Some(reason) = resources.launch_blocked_reason {
        bail!("{reason}");
    }
    select_model_for_resources(&preferred, settings, &resources, &models)
        .map_err(|reason| anyhow::anyhow!(reason))
}

struct CompletionOutcome {
    text: String,
    tokens: Option<i64>,
    elapsed_ms: i64,
    tool_events: Vec<ZotToolEvent>,
}

fn summarize_builtin_tool_invocation(inv: &brazier_runtime::tools::ToolInvocation) -> ZotToolEvent {
    let args: Value = serde_json::from_str(&inv.arguments).unwrap_or(Value::Null);
    let hint = args
        .get("query")
        .or_else(|| args.get("url"))
        .or_else(|| args.get("expression"))
        .or_else(|| args.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let summary = match hint {
        Some(h) => {
            let short: String = h.chars().take(72).collect();
            if inv.is_error {
                format!("Tool {} failed ({short})", inv.name)
            } else {
                format!("Used {}: {short}", inv.name)
            }
        }
        None => {
            if inv.is_error {
                format!("Tool {} failed", inv.name)
            } else {
                format!("Used {}", inv.name)
            }
        }
    };
    ZotToolEvent {
        name: inv.name.clone(),
        summary,
        task_id: None,
        ok: !inv.is_error,
    }
}

async fn run_bounded_completion(
    state: &AppState,
    request: ChatCompletionRequest,
    max_seconds: i64,
    mut cancel_rx: watch::Receiver<bool>,
) -> anyhow::Result<CompletionOutcome> {
    let started = Instant::now();
    let mut stream = state.runtime.generate_stream(&request).await?;
    let mut text = String::new();
    let mut tokens: Option<i64> = None;
    let mut tool_events: Vec<ZotToolEvent> = Vec::new();
    let deadline = tokio::time::sleep(Duration::from_secs(max_seconds.clamp(15, 3600) as u64));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    bail!("cancelled");
                }
            }
            _ = &mut deadline => {
                bail!("exceeded per-run time limit ({max_seconds}s)");
            }
            next = stream.recv() => {
                match next {
                    Some(Ok(StreamEvent::Content(delta))) => text.push_str(&delta),
                    Some(Ok(StreamEvent::Tool(inv))) => {
                        tool_events.push(summarize_builtin_tool_invocation(&inv));
                    }
                    Some(Ok(StreamEvent::GenerationStats {
                        prompt_tokens,
                        completion_tokens,
                        ..
                    })) => {
                        tokens = Some((prompt_tokens.unwrap_or(0) + completion_tokens) as i64);
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return Err(err),
                    None => break,
                }
            }
        }
    }

    Ok(CompletionOutcome {
        text,
        tokens,
        elapsed_ms: started.elapsed().as_millis() as i64,
        tool_events,
    })
}

fn simple_request(
    model: String,
    system: String,
    user: String,
    allowed_tools: Vec<String>,
    enable_reasoning: Option<bool>,
) -> ChatCompletionRequest {
    let use_tools = !allowed_tools.is_empty();
    ChatCompletionRequest {
        model,
        messages: vec![
            OpenAiMessage {
                role: "system".to_owned(),
                content: Value::String(system),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
            },
            OpenAiMessage {
                role: "user".to_owned(),
                content: Value::String(user),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ],
        stream: true,
        tools: None,
        temperature: Some(0.2),
        top_p: None,
        max_tokens: Some(1500),
        seed: None,
        enable_reasoning,
        reasoning_budget_tokens: None,
        reasoning_effort: None,
        tool_choice: Some(Value::String(
            if use_tools { "auto" } else { "none" }.to_owned(),
        )),
        builtin_tools: use_tools.then_some(true),
        builtin_tool_names: use_tools.then_some(allowed_tools),
        brazier_mode: Some("chat".to_owned()),
        brazier_memory: None,
        llama_slot: None,
        skip_profile_system_prompt: true,
        stream_options: None,
        prompt_cache_user: None,
    }
}

/// Whether a webhook URL targets an ntfy-compatible plain-text push endpoint.
pub fn is_ntfy_webhook(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|parsed| {
        let host_hit = parsed
            .host_str()
            .is_some_and(|host| host.to_ascii_lowercase().contains("ntfy"));
        let path_hit = parsed.path().to_ascii_lowercase().contains("ntfy");
        host_hit || path_hit
    })
}

const PUSHOVER_ENDPOINT: &str = "https://api.pushover.net/1/messages.json";

fn pushover_credentials(url: &reqwest::Url) -> Option<(&str, &str)> {
    let (token, user) = url.fragment()?.split_once(':')?;
    let valid = |key: &str| key.len() == 30 && key.bytes().all(|b| b.is_ascii_alphanumeric());
    (valid(token) && valid(user)).then_some((token, user))
}

fn pushover_request(
    http: &reqwest::Client,
    url: &reqwest::Url,
    title: &str,
    message: &str,
) -> Option<reqwest::RequestBuilder> {
    let (token, user) = pushover_credentials(url)?;
    let title: String = title.chars().take(250).collect();
    let message: String = message.chars().take(1024).collect();
    Some(http.post(PUSHOVER_ENDPOINT).form(&[
        ("token", token),
        ("user", user),
        ("title", title.as_str()),
        ("message", message.as_str()),
    ]))
}

/// Best-effort non-blocking webhook notification for unattended Zot updates.
fn spawn_zot_webhook_notification(
    http: reqwest::Client,
    webhook_url: Option<&str>,
    title: String,
    message: String,
    agent: String,
    kind: &'static str,
) {
    let Some(raw) = webhook_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let Ok(parsed) = reqwest::Url::parse(raw) else {
        return;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return;
    }
    let pushover = parsed.host_str() == Some("api.pushover.net");
    let url = parsed.to_string();
    let ntfy = is_ntfy_webhook(&url);
    tokio::spawn(async move {
        let req = if pushover {
            let Some(request) = pushover_request(&http, &parsed, &title, &message) else {
                tracing::warn!("Zot Pushover notification is missing valid credentials");
                return;
            };
            request.timeout(Duration::from_secs(8))
        } else if ntfy {
            let safe_title: String = title
                .chars()
                .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                .take(160)
                .collect();
            http.post(&url)
                .timeout(Duration::from_secs(8))
                .header("Title", safe_title)
                .body(message)
        } else {
            http.post(&url)
                .timeout(Duration::from_secs(8))
                .json(&json!({
                    "title": title,
                    "message": message,
                    "agent": agent,
                    "kind": kind,
                }))
        };
        match req.send().await {
            Ok(response) if !response.status().is_success() => {
                tracing::warn!(status = %response.status(), "Zot notification rejected");
            }
            Err(err) => {
                tracing::warn!(error = %err.without_url(), "failed to deliver Zot notification");
            }
            _ => {}
        }
    });
}

// ---------------------------------------------------------------------------
// Daemon Dreaming worker
// ---------------------------------------------------------------------------

/// Runs one dreaming pass directly inside the daemon and applies changes in a
/// single SQLite transaction with conflict detection and revert history.
pub async fn run_dream_now(
    state: &AppState,
    user_id: &str,
    force: bool,
) -> anyhow::Result<DreamRunRecord> {
    let settings = state.db.automation_settings(user_id).await?;
    let mem_pref = state
        .db
        .user(user_id)
        .preference(MEMORY_PREFERENCE_KEY)
        .await?;
    let mem_enabled = mem_pref
        .as_ref()
        .and_then(|v| v.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    ensure!(
        mem_enabled,
        "Chat memory is turned off; enable it in Manage → Chat before dreaming."
    );

    let model = resolve_model_for_user(
        state,
        &settings,
        settings.dream_model.as_deref(),
        None,
        force,
    )
    .await?;
    let custom_prompt = mem_pref
        .as_ref()
        .and_then(|v| v.get("dream_prompt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or(DEFAULT_DREAM_PROMPT)
        .to_owned();

    // Updates made while loading the inputs belong to the next run.
    let new_cursor = now_ms();
    let conversations = state.db.user(user_id).list_conversations(None).await?;
    let memories = state.db.user(user_id).list_memories().await?;
    let recent_activity = state.db.list_automation_activity(user_id, 10).await?;

    if !force && count_conversations_since(&conversations, settings.dream_source_cursor_ms) == 0 {
        return state
            .db
            .apply_dream_proposal_tx(
                user_id,
                Some(&model),
                settings.memory_revision,
                new_cursor,
                &ValidatedDreamProposal::default(),
            )
            .await;
    }

    let activity_id = state
        .db
        .record_automation_activity(
            user_id,
            None,
            None,
            None,
            "dreaming",
            "Memory dreaming",
            "running",
            "Reviewing recent conversations and memories…",
            None,
            Some(&model),
        )
        .await?;
    let cancel_rx = state
        .automations
        .register(activity_id.clone(), user_id.to_owned())
        .await;

    let user_input = render_dream_input(
        &memories,
        &conversations,
        &recent_activity,
        new_cursor,
        i64::from(settings.utc_offset_minutes),
    );
    let request = simple_request(
        model.clone(),
        custom_prompt,
        user_input,
        vec![],
        Some(false),
    );
    let completion =
        run_bounded_completion(state, request, settings.max_run_seconds, cancel_rx).await;
    state.automations.unregister(&activity_id).await;

    let outcome = match completion {
        Ok(outcome) => outcome,
        Err(error) => {
            let status = if error.to_string().contains("cancelled") {
                "cancelled"
            } else {
                "failed"
            };
            let _ = state
                .db
                .finish_automation_activity(
                    &activity_id,
                    status,
                    &error.to_string(),
                    None,
                    None,
                    None,
                )
                .await;
            return Err(error);
        }
    };

    let Some(obj) = extract_json_object(&outcome.text) else {
        let msg = "Dreaming model did not return valid JSON; will retry later.";
        let _ = state
            .db
            .finish_automation_activity(
                &activity_id,
                "failed",
                msg,
                None,
                outcome.tokens,
                Some(outcome.elapsed_ms),
            )
            .await;
        bail!("{msg}");
    };
    let proposal = if obj.get("nop").and_then(Value::as_bool) == Some(true) {
        ValidatedDreamProposal::default()
    } else {
        normalize_dream_proposal(&obj, &memories).unwrap_or_default()
    };

    let applied = state
        .db
        .apply_dream_proposal_tx(
            user_id,
            Some(&model),
            settings.memory_revision,
            new_cursor,
            &proposal,
        )
        .await;

    match applied {
        Ok(record) => {
            let changed = record.created_count + record.updated_count + record.deleted_count;
            let (status, summary) = if changed == 0 {
                ("no_change", "Dreaming found nothing to change.".to_owned())
            } else {
                (
                    "completed",
                    format!(
                        "Dreaming applied {} added, {} updated, {} removed.",
                        record.created_count, record.updated_count, record.deleted_count
                    ),
                )
            };
            let _ = state
                .db
                .finish_automation_activity(
                    &activity_id,
                    status,
                    &summary,
                    None,
                    outcome.tokens,
                    Some(outcome.elapsed_ms),
                )
                .await;
            // Keep legacy memory preference timestamp in sync for older clients.
            if let Ok(Some(mut pref)) = state
                .db
                .user(user_id)
                .preference(MEMORY_PREFERENCE_KEY)
                .await
                && let Some(obj) = pref.as_object_mut()
            {
                obj.insert("last_dream_at".to_owned(), json!(new_cursor));
                let _ = state
                    .db
                    .user(user_id)
                    .set_preference(MEMORY_PREFERENCE_KEY, &pref)
                    .await;
            }
            Ok(record)
        }
        Err(error) => {
            let _ = state
                .db
                .finish_automation_activity(
                    &activity_id,
                    "failed",
                    &error.to_string(),
                    None,
                    outcome.tokens,
                    Some(outcome.elapsed_ms),
                )
                .await;
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Zot Persistent Agent goal worker
// ---------------------------------------------------------------------------

const DEFAULT_CADENCE_MINUTES: i64 = 720;
const MAX_CADENCE_MINUTES: i64 = 60 * 24 * 84; // 12 weeks

fn build_goal_system_prompt(agent: &PersistentAgent) -> String {
    let mut system = format!(
        r#"You are {}, a persistent background agent running on the user's Brazier host.
You have been woken for one bounded review of a single ongoing task (goal).
Review the task instructions, success criteria, previous progress, any user steering note,
and available context, then perform the work directly.

Reply with a single valid JSON object with these fields:
{{
  "status": "active",
  "substantive_update": false,
  "progress_summary": "concise updated status of the task",
  "report": ""
}}

Allowed values:
- "status": one of "active", "completed", or "needs_input".
- "substantive_update": boolean true or false.

Rules:
- Work on THIS task directly right now. Do NOT defer the work to a later check or invent sub-tasks.
- If the task needs live information and you have enabled tools, call those tools FIRST before writing your final JSON response.
- Never write filler or placeholder replies such as "Initiated search", "Goal initialized", or "I will check later". Either report concrete findings (titles, key facts, dates, URLs) or set `"substantive_update": false` if nothing meaningful changed.
- Stay quiet (`"substantive_update": false`) when nothing new or useful was found so the user is not spammed.
- Whenever you have a substantive update, complete a task, or need input, write `"report"` as a clear, direct message to the user — it will be posted proactively into your chat window.
- Compare against the last delivered report. A repeated finding, a successful check, and a promise to keep monitoring are all silent reviews. Keep the last useful facts in progress_summary.
- Keep recurring tasks active after each delivery. For a one-time task, if the success criteria are fully met, set `"status": "completed"`.
- If you genuinely need a user decision, clarification, or a disabled capability (such as web tools), set `"status": "needs_input"` and ask clearly in `"report"`.
- The review schedule is managed automatically by the host. Return ONLY the JSON object."#,
        agent.name
    );
    if !agent.role_description.trim().is_empty() {
        system.push_str("\n\nRole: ");
        system.push_str(agent.role_description.trim());
    }
    if !agent.allowed_tools.is_empty() {
        system.push_str("\n\nEnabled tools you may call during this review: ");
        system.push_str(&agent.allowed_tools.join(", "));
        let has_web = agent
            .allowed_tools
            .iter()
            .any(|t| t == "web_search" || t == "fetch_url");
        if has_web {
            system.push_str(
                ". Actually call them (e.g. `web_search` / `fetch_url`) when the task needs live information.",
            );
        } else {
            system.push_str(". Call them directly whenever they help complete this task.");
        }
    } else {
        system.push_str(
            "\n\nYou currently have NO web or external tools enabled. Never pretend to check the internet; if this task requires web access, set `\"status\": \"needs_input\"` and ask the user to enable Web search & Web fetch in your Settings tab.",
        );
    }
    if !agent.instructions.trim().is_empty() {
        system.push_str("\n\nAgent persona & instructions:\n");
        system.push_str(agent.instructions.trim());
    }
    system
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalOutcome {
    pub status: String,
    pub substantive_update: bool,
    pub progress_summary: String,
    pub report: Option<String>,
    pub next_review_minutes: i64,
    pub malformed_json: bool,
}

fn report_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(['*', '.', '!', ' '])
        .to_lowercase()
}

fn quiet_check_in(key: &str) -> bool {
    // Some smaller models mark their own routine check-ins as substantive.
    if key.is_empty() || key == "no_update" {
        return true;
    }
    let first = key.split(['.', '!', ';']).next().unwrap_or_default();
    let first = first
        .strip_suffix(" since the last check")
        .or_else(|| first.strip_suffix(" since last check"))
        .or_else(|| first.strip_suffix(" at this time"))
        .or_else(|| first.strip_suffix(" today"))
        .unwrap_or(first);
    matches!(
        first,
        "no change"
            | "no changes"
            | "no updates"
            | "no new updates"
            | "nothing new"
            | "nothing new to report"
            | "no news"
            | "no changes detected"
            | "no significant changes"
            | "no significant updates"
            | "no new findings"
            | "no new developments"
            | "no new information"
            | "no changes to report"
            | "no updates to report"
            | "still monitoring"
            | "goal initialized"
            | "initiated search"
            | "reviewed goal"
    ) && (!key.contains(['.', '!', ';'])
        || key.contains("continue monitoring")
        || key.contains("keep checking"))
}

impl GoalOutcome {
    fn notification(&self, previous: Option<&str>) -> Option<&str> {
        if self.status == "needs_input" || self.status == "completed" {
            return self.report.as_deref().or_else(|| {
                (!self.progress_summary.is_empty()).then_some(self.progress_summary.as_str())
            });
        }
        let body = self.report.as_deref().filter(|_| self.substantive_update)?;
        let key = report_key(body);
        if previous.is_some_and(|last| report_key(last) == key) {
            return None;
        }
        if quiet_check_in(&key) {
            return None;
        }
        Some(body)
    }
}

pub fn parse_goal_outcome(raw: &str, default_cadence_minutes: i64) -> GoalOutcome {
    if let Some(obj) = extract_json_object(raw) {
        let status = match obj.get("status").and_then(Value::as_str).map(str::trim) {
            Some("completed") => "completed",
            Some("needs_input") => "needs_input",
            _ => "active",
        }
        .to_owned();
        let substantive = obj.get("substantive_update").and_then(|v| {
            v.as_bool().or_else(|| {
                v.as_str()
                    .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    })
            })
        });
        let progress = obj
            .get("progress_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_owned();
        let report = obj
            .get("report")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let valid = if status == "active" {
            substantive.is_some() && (substantive != Some(true) || report.is_some())
        } else {
            report.is_some() || !progress.is_empty()
        };
        if !valid {
            return invalid_goal_response(default_cadence_minutes);
        }
        let next_mins = obj
            .get("next_review_minutes")
            .and_then(Value::as_i64)
            .unwrap_or(default_cadence_minutes)
            .clamp(15, MAX_CADENCE_MINUTES);
        return GoalOutcome {
            status,
            substantive_update: substantive.unwrap_or(false),
            progress_summary: progress,
            report,
            next_review_minutes: next_mins,
            malformed_json: false,
        };
    }

    invalid_goal_response(default_cadence_minutes)
}

fn invalid_goal_response(default_cadence_minutes: i64) -> GoalOutcome {
    GoalOutcome {
        status: "active".to_owned(),
        substantive_update: false,
        progress_summary: "Invalid goal review response. Will retry later.".to_owned(),
        report: None,
        next_review_minutes: default_cadence_minutes.clamp(15, MAX_CADENCE_MINUTES),
        malformed_json: true,
    }
}

pub async fn run_goal_now(
    state: &AppState,
    user_id: &str,
    goal_id: &str,
    claimed_revision: Option<i64>,
) -> anyhow::Result<AutomationActivity> {
    let settings = state.db.automation_settings(user_id).await?;
    let access = state.db.effective_agent_access(user_id).await?;
    ensure!(
        access.persistent_agent_allowed,
        "Persistent agent access is not enabled for this account."
    );
    let manual = claimed_revision.is_none();
    if !manual {
        ensure!(
            settings.enabled
                && settings.persistent_agent_enabled
                && !access.over_quota
                && !settings.paused
                && settings.stopped_at.is_none(),
            "Automations are paused or stopped."
        );
    }

    let goal: PersistentGoal = state.db.get_persistent_goal(user_id, goal_id).await?;
    if let Some(revision) = claimed_revision {
        ensure!(
            goal.revision == revision && goal.status == "active",
            "Task changed before review."
        );
    }
    let agent: PersistentAgent = state
        .db
        .get_persistent_agent(user_id, &goal.agent_id)
        .await?;
    ensure!(
        agent.status == "active" || manual,
        "Agent {} is not active.",
        agent.name
    );

    let model =
        resolve_model_for_user(state, &settings, agent.model.as_deref(), None, manual).await?;
    let last_message = state
        .db
        .latest_goal_report(user_id, &agent.id, &goal.id)
        .await?;
    let previous = last_message
        .as_deref()
        .map(|message| message.split_once("\n\n").map_or(message, |(_, body)| body));
    let title = format!("{}: {}", agent.name, goal.title);
    let activity_id = state
        .db
        .record_automation_activity(
            user_id,
            Some(&agent.id),
            Some(&goal.id),
            None,
            "zot_goal",
            &title,
            "running",
            "Reviewing responsibility…",
            None,
            Some(&model),
        )
        .await?;
    let cancel_rx = state
        .automations
        .register(activity_id.clone(), user_id.to_owned())
        .await;

    let system = build_goal_system_prompt(&agent);

    let mut user_msg = format!(
        "TODAY: {}\nAGENT: {}\nGOAL: {}\nINSTRUCTIONS:\n{}\nSUCCESS CRITERIA:\n{}\nPREVIOUS PROGRESS:\n{}",
        format_local_day(now_ms(), i64::from(settings.utc_offset_minutes)),
        agent.name,
        goal.title,
        if goal.instructions.is_empty() {
            "(none)"
        } else {
            &goal.instructions
        },
        if goal.success_criteria.is_empty() {
            "(none)"
        } else {
            &goal.success_criteria
        },
        if goal.progress_summary.is_empty() {
            "(first review)"
        } else {
            &goal.progress_summary
        }
    );
    if let Some(body) = previous {
        user_msg.push_str("\n\nLAST DELIVERED REPORT:\n");
        user_msg.extend(body.chars().take(3000));
    }
    if let Some(ref steering) = goal.steering_note {
        user_msg.push_str("\n\nUSER STEERING NOTE (prioritize this):\n");
        user_msg.push_str(steering);
    }
    let global_memory_enabled = state
        .db
        .user(user_id)
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get("enabled").and_then(Value::as_bool))
        .unwrap_or(true);
    if agent.use_shared_memory && global_memory_enabled {
        let memories = state
            .db
            .user(user_id)
            .search_memories(Some(&goal.title), 8)
            .await
            .unwrap_or_default();
        if !memories.is_empty() {
            user_msg.push_str("\n\nUSER MEMORIES:\n");
            for m in memories {
                user_msg.push_str(&format!("- {}\n", m.text));
            }
        }
    }

    let request = simple_request(
        model.clone(),
        system,
        user_msg,
        agent.allowed_tools.clone(),
        Some(false),
    );
    let completion =
        run_bounded_completion(state, request, settings.max_run_seconds, cancel_rx).await;
    state.automations.unregister(&activity_id).await;

    let outcome = match completion {
        Ok(res) => res,
        Err(error) => {
            let status = if error.to_string().contains("cancelled") {
                "cancelled"
            } else {
                "failed"
            };
            let _ = state
                .db
                .finish_automation_activity(
                    &activity_id,
                    status,
                    &error.to_string(),
                    None,
                    None,
                    None,
                )
                .await;
            return Err(error);
        }
    };

    let parsed = parse_goal_outcome(&outcome.text, goal.cadence_minutes);
    // Always honor the task's configured cadence so reviews stay on the user's chosen schedule.
    let next_review = now_ms() + goal.cadence_minutes.clamp(15, MAX_CADENCE_MINUTES) * 60 * 1000;
    if parsed.malformed_json {
        // A scheduled review already has its next occurrence reserved. Leave
        // progress and pending steering intact until a valid review succeeds.
        state
            .db
            .finish_automation_activity(
                &activity_id,
                "failed",
                &parsed.progress_summary,
                None,
                outcome.tokens,
                Some(outcome.elapsed_ms),
            )
            .await?;
        return state
            .db
            .list_automation_activity(user_id, 20)
            .await?
            .into_iter()
            .find(|a| a.id == activity_id)
            .context("recorded goal activity not found");
    }

    let notification = parsed.notification(previous);
    let progress = match notification {
        None => goal.progress_summary.as_str(),
        Some(body) if parsed.progress_summary.is_empty() => body,
        Some(_) => parsed.progress_summary.as_str(),
    };
    let activity = state
        .db
        .finish_goal_review(GoalReview {
            goal: &goal,
            activity_id: &activity_id,
            status: &parsed.status,
            progress,
            report: notification,
            next_review_at_ms: next_review,
            tokens: outcome.tokens,
            elapsed_ms: outcome.elapsed_ms,
            tool_events: &outcome.tool_events,
        })
        .await?;

    if let Some(body) = activity.detail.as_deref() {
        let kind = if parsed.status == "needs_input" {
            "needs_input"
        } else {
            "proactive"
        };
        spawn_zot_webhook_notification(
            state.http.clone(),
            settings.notify_webhook_url.as_deref(),
            format!("{}: {}", agent.name, goal.title),
            body.to_owned(),
            agent.name.clone(),
            kind,
        );
    }

    Ok(activity)
}

// ---------------------------------------------------------------------------
// Scheduled Job worker
// ---------------------------------------------------------------------------

pub async fn run_job_now(
    state: &AppState,
    user_id: &str,
    job_id: &str,
    manual: bool,
) -> anyhow::Result<AutomationActivity> {
    let settings = state.db.automation_settings(user_id).await?;
    let job: ScheduledJob = state.db.get_scheduled_job(user_id, job_id).await?;
    let now = now_ms();
    let next_run = if job.schedule_kind == "once" {
        None
    } else {
        compute_next_run_ms(
            &job.schedule_kind,
            job.interval_minutes,
            job.daily_hour,
            job.daily_minute,
            job.run_at_ms,
            settings.utc_offset_minutes,
            now,
        )
    };
    let disable_once = job.schedule_kind == "once";

    if job.kind == "dreaming" {
        let record = run_dream_now(state, user_id, manual).await?;
        let summary = format!(
            "Dreaming: {} added, {} updated, {} removed.",
            record.created_count, record.updated_count, record.deleted_count
        );
        state
            .db
            .record_scheduled_job_outcome(
                user_id,
                &job.id,
                "completed",
                Some(&summary),
                None,
                next_run,
                disable_once,
            )
            .await?;
        return state
            .db
            .list_automation_activity(user_id, 5)
            .await?
            .into_iter()
            .next()
            .context("dreaming activity missing");
    }

    let agent = if let Some(ref agent_id) = job.agent_id {
        state.db.get_persistent_agent(user_id, agent_id).await.ok()
    } else {
        None
    };

    let model = match resolve_model_for_user(
        state,
        &settings,
        job.model.as_deref(),
        agent.as_ref().and_then(|a| a.model.as_deref()),
        manual,
    )
    .await
    {
        Ok(m) => m,
        Err(err) => {
            let reason = err.to_string();
            state
                .db
                .record_scheduled_job_outcome(
                    user_id,
                    &job.id,
                    "deferred",
                    None,
                    Some(&reason),
                    next_run,
                    false,
                )
                .await?;
            let id = state
                .db
                .record_automation_activity(
                    user_id,
                    job.agent_id.as_deref(),
                    None,
                    Some(&job.id),
                    "scheduled_job",
                    &job.name,
                    "deferred",
                    &reason,
                    None,
                    None,
                )
                .await?;
            return state
                .db
                .list_automation_activity(user_id, 5)
                .await?
                .into_iter()
                .find(|a| a.id == id)
                .context("deferred activity missing");
        }
    };

    let activity_id = state
        .db
        .record_automation_activity(
            user_id,
            job.agent_id.as_deref(),
            None,
            Some(&job.id),
            "scheduled_job",
            &job.name,
            "running",
            "Running scheduled task…",
            None,
            Some(&model),
        )
        .await?;
    let cancel_rx = state
        .automations
        .register(activity_id.clone(), user_id.to_owned())
        .await;

    let today = format_local_day(now, i64::from(settings.utc_offset_minutes));
    let system = if let Some(ref agent) = agent {
        let mut s = format!(
            "You are {}, executing a scheduled Brazier task named \"{}\". Today is {}. Be accurate and concise.",
            agent.name, job.name, today
        );
        s.push_str("\nFor monitoring tasks, reply only NO_UPDATE when there is no new finding. Always deliver explicitly requested reminders and scheduled briefings.");
        if !agent.role_description.trim().is_empty() {
            s.push_str("\n\nRole: ");
            s.push_str(agent.role_description.trim());
        }
        if !agent.instructions.trim().is_empty() {
            s.push_str("\n\nAgent instructions:\n");
            s.push_str(agent.instructions.trim());
        }
        s
    } else {
        format!(
            "You are executing a scheduled Brazier task named \"{}\". Today is {}. Be accurate and concise.",
            job.name, today
        )
    };

    let tools = if !job.allowed_tools.is_empty() {
        job.allowed_tools.clone()
    } else {
        agent
            .as_ref()
            .map(|a| a.allowed_tools.clone())
            .unwrap_or_default()
    };
    let request = simple_request(model.clone(), system, job.prompt.clone(), tools, None);
    let completion =
        run_bounded_completion(state, request, settings.max_run_seconds, cancel_rx).await;
    state.automations.unregister(&activity_id).await;

    match completion {
        Ok(outcome) => {
            let visible = brazier_runtime::tool_registry::strip_think_tags(&outcome.text);
            let trimmed = visible.trim();
            let quiet = job.agent_id.is_some() && quiet_check_in(&report_key(trimmed));
            let status = if quiet { "no_change" } else { "completed" };
            let summary: String = if quiet {
                "No new findings.".to_owned()
            } else {
                trimmed.chars().take(240).collect()
            };
            state
                .db
                .finish_automation_activity(
                    &activity_id,
                    status,
                    if summary.is_empty() {
                        "Completed."
                    } else {
                        &summary
                    },
                    (!quiet && !trimmed.is_empty()).then_some(trimmed),
                    outcome.tokens,
                    Some(outcome.elapsed_ms),
                )
                .await?;
            state
                .db
                .record_scheduled_job_outcome(
                    user_id,
                    &job.id,
                    status,
                    Some(&summary),
                    None,
                    next_run,
                    disable_once,
                )
                .await?;
            // If this scheduled job belongs to a Zot, post its result proactively into that Zot's chat.
            if let Some(ref agent_id) = job.agent_id
                && !quiet
            {
                let proactive_content = format!("**{}**\n\n{}", job.name, trimmed);
                state
                    .db
                    .append_zot_message(
                        user_id,
                        agent_id,
                        "assistant",
                        "proactive",
                        &proactive_content,
                        None,
                        Some(&activity_id),
                        &outcome.tool_events,
                        Some(&model),
                        false,
                    )
                    .await?;
                let agent_name = agent
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| "Zot".to_owned());
                spawn_zot_webhook_notification(
                    state.http.clone(),
                    settings.notify_webhook_url.as_deref(),
                    format!("{agent_name}: {}", job.name),
                    trimmed.to_owned(),
                    agent_name,
                    "proactive",
                );
            }
        }
        Err(error) => {
            let status = if error.to_string().contains("cancelled") {
                "cancelled"
            } else {
                "failed"
            };
            let msg = error.to_string();
            let _ = state
                .db
                .finish_automation_activity(&activity_id, status, &msg, None, None, None)
                .await;
            let _ = state
                .db
                .record_scheduled_job_outcome(
                    user_id,
                    &job.id,
                    status,
                    Some(&msg),
                    None,
                    next_run,
                    false,
                )
                .await;
            return Err(error);
        }
    }

    state
        .db
        .list_automation_activity(user_id, 20)
        .await?
        .into_iter()
        .find(|a| a.id == activity_id)
        .context("recorded job activity not found")
}

// ---------------------------------------------------------------------------
// Zot Interactive Chat & Self-Task Tools
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ZotChatStreamEvent {
    UserMessage { message: ZotMessage },
    Delta { content: String },
    Tool { event: ZotToolEvent },
    AssistantMessage { message: ZotMessage },
    Error { message: String },
    Done,
}

/// OpenAI function-tool schemas offered to a Zot so it can add, inspect, and
/// update its own ongoing tasks directly from chat.
pub fn zot_self_tools_schema() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "add_task",
                "description": "Add a new ongoing background task (responsibility) for yourself to track and work on proactively. Whenever you have a substantive update or need input, you will message the user in this chat.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": {
                            "type": "string",
                            "description": "Concise task title (e.g. 'Daily release notes digest')."
                        },
                        "instructions": {
                            "type": "string",
                            "description": "Clear instructions for what you should monitor, research, or prepare."
                        },
                        "success_criteria": {
                            "type": "string",
                            "description": "Optional definition of done; leave empty for continuous tracking."
                        },
                        "cadence_minutes": {
                            "type": "integer",
                            "description": "Minutes between automatic reviews. Prefer 4h–12h (2h steps), 12h–24h (4h steps), 1–7 days, or weekly (default 720 = 12 hours; max 120960 = 12 weeks)."
                        }
                    },
                    "required": ["title", "instructions"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_tasks",
                "description": "List all of your current tasks (responsibilities), including their IDs, statuses, cadences, and latest progress.",
                "parameters": {
                    "type": "object",
                    "properties": {}
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "update_task",
                "description": "Modify, rename, steer, pause, resume, or complete one of your existing tasks.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task_id": {
                            "type": "string",
                            "description": "The ID of the task from list_tasks."
                        },
                        "title": {
                            "type": "string",
                            "description": "Optional new concise title for the task."
                        },
                        "instructions": {
                            "type": "string",
                            "description": "Optional updated instructions."
                        },
                        "success_criteria": {
                            "type": "string",
                            "description": "Optional updated success criteria."
                        },
                        "status": {
                            "type": "string",
                            "enum": ["active", "paused", "completed"],
                            "description": "Optional new status for the task."
                        },
                        "cadence_minutes": {
                            "type": "integer",
                            "description": "Optional new review cadence in minutes (default 720 = 12 hours; up to 120960 = 12 weeks)."
                        },
                        "steering_note": {
                            "type": "string",
                            "description": "Optional steering note to prioritize on the next review."
                        }
                    },
                    "required": ["task_id"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "remove_task",
                "description": "Permanently remove one of your own tasks when it is no longer needed or the user asks to delete it.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task_id": {
                            "type": "string",
                            "description": "The ID of the task from list_tasks to remove."
                        }
                    },
                    "required": ["task_id"]
                }
            }
        }
    ])
}

const ZOT_SELF_TOOLS: &[&str] = &["add_task", "list_tasks", "update_task", "remove_task"];

/// Executes one Zot self-task tool call strictly scoped to `(user_id, agent.id)`.
pub async fn execute_zot_tool_call(
    db: &brazier_storage::db::Database,
    user_id: &str,
    agent: &PersistentAgent,
    name: &str,
    raw_arguments: &str,
) -> (String, ZotToolEvent) {
    let args: Value = brazier_runtime::tool_registry::parse_json_arguments(raw_arguments)
        .map(brazier_runtime::tool_registry::unwrap_builtin_argument_wrappers)
        .unwrap_or_else(|_| json!({}));
    match name {
        "add_task" => {
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                let ev = ZotToolEvent {
                    name: "add_task".to_owned(),
                    summary: "Could not add task: missing title.".to_owned(),
                    task_id: None,
                    ok: false,
                };
                return (
                    json!({ "ok": false, "error": "title is required" }).to_string(),
                    ev,
                );
            }
            if let Ok(existing) = db.list_persistent_goals(user_id, Some(&agent.id)).await {
                let normalized = title.to_lowercase();
                if let Some(dup) = existing.iter().find(|g| {
                    g.status != "completed" && g.title.trim().to_lowercase() == normalized
                }) {
                    let msg = format!(
                        "A task titled '{}' already exists (id: {}). Use update_task instead of creating a duplicate.",
                        dup.title, dup.id
                    );
                    let ev = ZotToolEvent {
                        name: "add_task".to_owned(),
                        summary: format!("Skipped duplicate task: {}", dup.title),
                        task_id: Some(dup.id.clone()),
                        ok: false,
                    };
                    return (
                        json!({ "ok": false, "error": msg, "existing_task_id": dup.id })
                            .to_string(),
                        ev,
                    );
                }
            }
            let instructions = args
                .get("instructions")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let success_criteria = args
                .get("success_criteria")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let cadence_minutes = args
                .get("cadence_minutes")
                .and_then(Value::as_i64)
                .unwrap_or(DEFAULT_CADENCE_MINUTES)
                .clamp(15, MAX_CADENCE_MINUTES);
            match db
                .create_persistent_goal(
                    user_id,
                    &agent.id,
                    CreatePersistentGoal {
                        title: title.to_owned(),
                        instructions,
                        success_criteria,
                        cadence_minutes,
                    },
                )
                .await
            {
                Ok(goal) => {
                    let ev = ZotToolEvent {
                        name: "add_task".to_owned(),
                        summary: format!(
                            "Added task: {} (every {})",
                            goal.title,
                            format_cadence_human(goal.cadence_minutes)
                        ),
                        task_id: Some(goal.id.clone()),
                        ok: true,
                    };
                    (json!({ "ok": true, "task": goal }).to_string(), ev)
                }
                Err(err) => {
                    let msg = err.to_string();
                    let ev = ZotToolEvent {
                        name: "add_task".to_owned(),
                        summary: format!("Failed to add task: {msg}"),
                        task_id: None,
                        ok: false,
                    };
                    (json!({ "ok": false, "error": msg }).to_string(), ev)
                }
            }
        }
        "list_tasks" => match db.list_persistent_goals(user_id, Some(&agent.id)).await {
            Ok(goals) => {
                let ev = ZotToolEvent {
                    name: "list_tasks".to_owned(),
                    summary: format!("Checked tasks ({} total)", goals.len()),
                    task_id: None,
                    ok: true,
                };
                (json!({ "ok": true, "tasks": goals }).to_string(), ev)
            }
            Err(err) => {
                let msg = err.to_string();
                let ev = ZotToolEvent {
                    name: "list_tasks".to_owned(),
                    summary: format!("Failed to list tasks: {msg}"),
                    task_id: None,
                    ok: false,
                };
                (json!({ "ok": false, "error": msg }).to_string(), ev)
            }
        },
        "update_task" => {
            let task_id = args
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if task_id.is_empty() {
                let ev = ZotToolEvent {
                    name: "update_task".to_owned(),
                    summary: "Could not update task: missing task_id.".to_owned(),
                    task_id: None,
                    ok: false,
                };
                return (
                    json!({ "ok": false, "error": "task_id is required" }).to_string(),
                    ev,
                );
            }
            match db.get_persistent_goal(user_id, task_id).await {
                Ok(existing) if existing.agent_id == agent.id => {
                    if let Some(note) = args
                        .get("steering_note")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && let Err(err) = db.steer_persistent_goal(user_id, task_id, note).await
                    {
                        let msg = err.to_string();
                        let ev = ZotToolEvent {
                            name: "update_task".to_owned(),
                            summary: format!("Failed to steer task: {msg}"),
                            task_id: Some(task_id.to_owned()),
                            ok: false,
                        };
                        return (json!({ "ok": false, "error": msg }).to_string(), ev);
                    }
                    let patch = UpdatePersistentGoal {
                        title: args
                            .get("title")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty()),
                        instructions: args
                            .get("instructions")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_owned()),
                        success_criteria: args
                            .get("success_criteria")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_owned()),
                        status: args
                            .get("status")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty()),
                        cadence_minutes: args
                            .get("cadence_minutes")
                            .and_then(Value::as_i64)
                            .map(|m| m.clamp(15, MAX_CADENCE_MINUTES)),
                    };
                    match db.update_persistent_goal(user_id, task_id, patch).await {
                        Ok(updated) => {
                            let ev = ZotToolEvent {
                                name: "update_task".to_owned(),
                                summary: format!(
                                    "Updated task: {} ({})",
                                    updated.title, updated.status
                                ),
                                task_id: Some(updated.id.clone()),
                                ok: true,
                            };
                            (json!({ "ok": true, "task": updated }).to_string(), ev)
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            let ev = ZotToolEvent {
                                name: "update_task".to_owned(),
                                summary: format!("Failed to update task: {msg}"),
                                task_id: Some(task_id.to_owned()),
                                ok: false,
                            };
                            (json!({ "ok": false, "error": msg }).to_string(), ev)
                        }
                    }
                }
                _ => {
                    let ev = ZotToolEvent {
                        name: "update_task".to_owned(),
                        summary: "Task not found for this Zot.".to_owned(),
                        task_id: Some(task_id.to_owned()),
                        ok: false,
                    };
                    (
                        json!({ "ok": false, "error": "Task not found for this Zot." }).to_string(),
                        ev,
                    )
                }
            }
        }
        "remove_task" => {
            let task_id = args
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if task_id.is_empty() {
                let ev = ZotToolEvent {
                    name: "remove_task".to_owned(),
                    summary: "Could not remove task: missing task_id.".to_owned(),
                    task_id: None,
                    ok: false,
                };
                return (
                    json!({ "ok": false, "error": "task_id is required" }).to_string(),
                    ev,
                );
            }
            match db.get_persistent_goal(user_id, task_id).await {
                Ok(existing) if existing.agent_id == agent.id => {
                    match db.delete_persistent_goal(user_id, task_id).await {
                        Ok(true) => {
                            let ev = ZotToolEvent {
                                name: "remove_task".to_owned(),
                                summary: format!("Removed task: {}", existing.title),
                                task_id: Some(task_id.to_owned()),
                                ok: true,
                            };
                            (
                                json!({
                                    "ok": true,
                                    "removed_task_id": task_id,
                                    "title": existing.title
                                })
                                .to_string(),
                                ev,
                            )
                        }
                        Ok(false) => {
                            let ev = ZotToolEvent {
                                name: "remove_task".to_owned(),
                                summary: "Task not found for this Zot.".to_owned(),
                                task_id: Some(task_id.to_owned()),
                                ok: false,
                            };
                            (
                                json!({ "ok": false, "error": "Task not found for this Zot." })
                                    .to_string(),
                                ev,
                            )
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            let ev = ZotToolEvent {
                                name: "remove_task".to_owned(),
                                summary: format!("Failed to remove task: {msg}"),
                                task_id: Some(task_id.to_owned()),
                                ok: false,
                            };
                            (json!({ "ok": false, "error": msg }).to_string(), ev)
                        }
                    }
                }
                _ => {
                    let ev = ZotToolEvent {
                        name: "remove_task".to_owned(),
                        summary: "Task not found for this Zot.".to_owned(),
                        task_id: Some(task_id.to_owned()),
                        ok: false,
                    };
                    (
                        json!({ "ok": false, "error": "Task not found for this Zot." }).to_string(),
                        ev,
                    )
                }
            }
        }
        other => {
            let ev = ZotToolEvent {
                name: other.to_owned(),
                summary: format!("Unsupported tool '{other}'."),
                task_id: None,
                ok: false,
            };
            (
                json!({ "ok": false, "error": format!("Unknown tool '{other}'") }).to_string(),
                ev,
            )
        }
    }
}

fn format_cadence_human(minutes: i64) -> String {
    if minutes >= 10_080 && minutes % 10_080 == 0 {
        let weeks = minutes / 10_080;
        if weeks == 1 {
            "week".to_owned()
        } else {
            format!("{weeks} weeks")
        }
    } else if minutes >= 1440 && minutes % 1440 == 0 {
        let days = minutes / 1440;
        if days == 1 {
            "day".to_owned()
        } else {
            format!("{days} days")
        }
    } else if minutes >= 60 && minutes % 60 == 0 {
        let hours = minutes / 60;
        if hours == 1 {
            "hour".to_owned()
        } else {
            format!("{hours} hours")
        }
    } else {
        format!("{minutes}m")
    }
}

/// Sends a chat message to a specific Zot, runs a bounded tool-enabled response
/// (giving Zot `add_task`, `list_tasks`, and `update_task` tools plus its
/// configured standing tools and optional shared memory), persists both sides,
/// and optionally streams live events to `stream_tx`.
pub async fn send_zot_chat_message(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    content: &str,
    model_override: Option<&str>,
    stream_tx: Option<tokio::sync::mpsc::Sender<ZotChatStreamEvent>>,
) -> anyhow::Result<SendZotMessageResponse> {
    let trimmed = content.trim();
    ensure!(!trimmed.is_empty(), "Message content cannot be empty.");

    let agent = state.db.get_persistent_agent(user_id, agent_id).await?;
    ensure!(
        agent.status != "retired",
        "{} is retired. Restore it before chatting.",
        agent.name
    );

    let _turn_guard = state.automations.begin_zot_chat_turn(user_id, &agent.id);

    let settings = state.db.automation_settings(user_id).await?;
    let model = resolve_model_for_user(
        state,
        &settings,
        model_override,
        agent.model.as_deref(),
        true,
    )
    .await?;

    // Mark any unread proactive messages read now that the user is replying in this window.
    let _ = state.db.mark_zot_messages_read(user_id, &agent.id).await;

    let user_message = state
        .db
        .append_zot_message(
            user_id,
            &agent.id,
            "user",
            "chat",
            trimmed,
            None,
            None,
            &[],
            None,
            true,
        )
        .await?;

    if let Some(ref tx) = stream_tx {
        let _ = tx
            .send(ZotChatStreamEvent::UserMessage {
                message: user_message.clone(),
            })
            .await;
    }

    let tasks = state
        .db
        .list_persistent_goals(user_id, Some(&agent.id))
        .await
        .unwrap_or_default();
    let history = state
        .db
        .list_zot_messages(user_id, &agent.id, 30)
        .await
        .unwrap_or_default();

    let global_memory_enabled = state
        .db
        .user(user_id)
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get("enabled").and_then(Value::as_bool))
        .unwrap_or(true);
    let memory_active = agent.use_shared_memory && global_memory_enabled;

    let mut system = format!(
        "You are {}, a persistent agent on the user's Brazier host. Today is {}.\n\
         You are chatting directly with the user in your dedicated chat window.\n\
         - Respond conversationally, accurately, and concisely.\n\
         - You have tools (`add_task`, `list_tasks`, `update_task`, `remove_task`) to add, inspect, modify, or remove your own ongoing background tasks.\n\
         - Whenever the user asks you to monitor, track, research, remind, change, or stop tracking something, call the appropriate task tool right away so your Tasks list stays in sync, and confirm what you changed.\n\
         - Background task updates will be posted proactively into this same chat window.",
        agent.name,
        format_local_day(now_ms(), i64::from(settings.utc_offset_minutes))
    );
    if memory_active {
        system.push_str(
            "\n- Shared long-term memory is enabled: use `save_memory` to remember durable user facts or preferences, and `recall_memory` to search saved memories.",
        );
    }
    if !agent.role_description.trim().is_empty() {
        system.push_str("\n\nRole: ");
        system.push_str(agent.role_description.trim());
    }
    if !agent.allowed_tools.is_empty() {
        system.push_str("\n\nEnabled external/host tools: ");
        system.push_str(&agent.allowed_tools.join(", "));
        system.push_str(". Use them whenever live lookup or calculation is helpful.");
    } else {
        system.push_str(
            "\n\nYou currently have NO web or external host tools enabled (only your own task tools). Do not claim to browse the web; if the user asks for web monitoring, let them know they can enable Web search & Web fetch in your Settings tab.",
        );
    }
    if !agent.instructions.trim().is_empty() {
        system.push_str("\n\nStanding instructions:\n");
        system.push_str(agent.instructions.trim());
    }
    if !tasks.is_empty() {
        system.push_str("\n\nYour current tasks:\n");
        let mut any_needs_input = false;
        for g in &tasks {
            if g.status == "needs_input" {
                any_needs_input = true;
            }
            system.push_str(&format!(
                "- [id: {}] {} ({}, every {})",
                g.id,
                g.title,
                g.status,
                format_cadence_human(g.cadence_minutes)
            ));
            if !g.progress_summary.is_empty() {
                system.push_str(&format!(" — {}", g.progress_summary));
            }
            system.push('\n');
        }
        if any_needs_input {
            system.push_str(
                "Note: One or more tasks are waiting for user input (`needs_input`). If the user answers your question or tells you to proceed, call `update_task` with `status: \"active\"` and a `steering_note` capturing their guidance so the task resumes right away.\n",
            );
        }
    }
    if memory_active {
        let memories = state
            .db
            .user(user_id)
            .search_memories(Some(trimmed), 6)
            .await
            .unwrap_or_default();
        if !memories.is_empty() {
            system.push_str("\n\nRelevant user memories:\n");
            for m in memories {
                system.push_str(&format!("- {}\n", m.text));
            }
        }
    }

    let mut messages = Vec::with_capacity(history.len() + 1);
    messages.push(OpenAiMessage {
        role: "system".to_owned(),
        content: Value::String(system),
        reasoning_content: None,
        tool_calls: None,
        tool_call_id: None,
    });
    for msg in &history {
        let role = if msg.role == "user" {
            "user"
        } else {
            "assistant"
        };
        messages.push(OpenAiMessage {
            role: role.to_owned(),
            content: Value::String(msg.content.clone()),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
        });
    }

    let mut collected_text = String::new();
    let mut tool_events: Vec<ZotToolEvent> = Vec::new();
    let max_rounds = 4usize;

    for _round in 0..max_rounds {
        let use_builtin = !agent.allowed_tools.is_empty();
        let request = ChatCompletionRequest {
            model: model.clone(),
            messages: messages.clone(),
            stream: true,
            tools: Some(zot_self_tools_schema()),
            temperature: Some(0.5),
            top_p: None,
            max_tokens: None,
            seed: None,
            enable_reasoning: None,
            reasoning_budget_tokens: None,
            reasoning_effort: None,
            tool_choice: None,
            builtin_tools: use_builtin.then_some(true),
            builtin_tool_names: use_builtin.then(|| agent.allowed_tools.clone()),
            brazier_mode: Some("chat".to_owned()),
            brazier_memory: memory_active.then(|| MemoryTurn {
                user_id: user_id.to_owned(),
                source_conversation_id: None,
                source_message_id: None,
            }),
            llama_slot: None,
            skip_profile_system_prompt: false,
            stream_options: None,
            prompt_cache_user: None,
        };

        let mut stream = state.runtime.generate_stream(&request).await?;
        let mut round_text = String::new();
        let mut round_reasoning = String::new();
        let mut client_calls = Vec::new();

        while let Some(event) = stream.recv().await {
            match event {
                Ok(StreamEvent::Content(delta)) => {
                    round_text.push_str(&delta);
                    collected_text.push_str(&delta);
                    if let Some(ref tx) = stream_tx {
                        let _ = tx.send(ZotChatStreamEvent::Delta { content: delta }).await;
                    }
                }
                Ok(StreamEvent::Reasoning(delta)) => {
                    round_reasoning.push_str(&delta);
                }
                Ok(StreamEvent::Tool(inv)) => {
                    let ev = summarize_builtin_tool_invocation(&inv);
                    if let Some(ref tx) = stream_tx {
                        let _ = tx
                            .send(ZotChatStreamEvent::Tool { event: ev.clone() })
                            .await;
                    }
                    tool_events.push(ev);
                }
                Ok(StreamEvent::ClientToolCalls(calls)) => {
                    client_calls.extend(calls);
                }
                Ok(StreamEvent::TranscriptMessage(tm)) => {
                    messages.push(tm);
                }
                Ok(_) => {}
                // The caller reports every failure, this one included.
                Err(err) => return Err(err),
            }
        }

        if client_calls.is_empty() && !round_text.is_empty() {
            let (cleaned_text, extracted) =
                crate::agent_harness::stream::extract(&round_text, ZOT_SELF_TOOLS);
            if !extracted.is_empty() {
                if collected_text.ends_with(&round_text) {
                    let new_len = collected_text.len() - round_text.len();
                    collected_text.truncate(new_len);
                    collected_text.push_str(cleaned_text.trim_end());
                }
                round_text = cleaned_text;
                client_calls = extracted;
            }
        }

        if client_calls.is_empty() {
            break;
        }

        let tool_calls_json: Vec<Value> = client_calls
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "type": "function",
                    "function": {
                        "name": c.name,
                        "arguments": c.arguments,
                    }
                })
            })
            .collect();
        messages.push(OpenAiMessage {
            role: "assistant".to_owned(),
            content: if round_text.is_empty() {
                Value::Null
            } else {
                Value::String(round_text)
            },
            reasoning_content: (!round_reasoning.is_empty()).then_some(round_reasoning),
            tool_calls: Some(Value::Array(tool_calls_json)),
            tool_call_id: None,
        });

        for call in client_calls {
            let (result_json, ev) =
                execute_zot_tool_call(&state.db, user_id, &agent, &call.name, &call.arguments)
                    .await;
            if let Some(ref tx) = stream_tx {
                let _ = tx
                    .send(ZotChatStreamEvent::Tool { event: ev.clone() })
                    .await;
            }
            tool_events.push(ev);
            messages.push(OpenAiMessage {
                role: "tool".to_owned(),
                content: Value::String(result_json),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: Some(call.id),
            });
        }
    }

    let final_reply = if collected_text.trim().is_empty() && !tool_events.is_empty() {
        tool_events
            .iter()
            .map(|e| e.summary.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        collected_text.trim().to_owned()
    };

    let assistant_message = state
        .db
        .append_zot_message(
            user_id,
            &agent.id,
            "assistant",
            "chat",
            &final_reply,
            None,
            None,
            &tool_events,
            Some(&model),
            true,
        )
        .await?;

    if !tool_events.is_empty() {
        state.automations.notify_change();
    }

    if let Some(ref tx) = stream_tx {
        let _ = tx
            .send(ZotChatStreamEvent::AssistantMessage {
                message: assistant_message.clone(),
            })
            .await;
        let _ = tx.send(ZotChatStreamEvent::Done).await;
    }

    Ok(SendZotMessageResponse {
        user_message,
        assistant_message,
    })
}

// ---------------------------------------------------------------------------
// Pure dreaming / date helpers
// ---------------------------------------------------------------------------

pub fn format_utc_day(epoch_ms: i64) -> String {
    let days = epoch_ms.div_euclid(86_400_000);
    // Howard Hinnant's civil-from-days algorithm (UTC, Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

pub fn format_local_day(epoch_ms: i64, utc_offset_minutes: i64) -> String {
    format_utc_day(epoch_ms.saturating_add(utc_offset_minutes.saturating_mul(60_000)))
}

fn short_day(ts: &str) -> &str {
    ts.trim_start()
        .get(..10)
        .filter(|date| {
            date.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
        })
        .unwrap_or("unknown")
}

fn count_conversations_since(
    conversations: &[brazier_protocol::types::Conversation],
    cursor_ms: i64,
) -> i64 {
    // SQLite datetime('now') stores UTC timestamps at whole-second precision.
    let seconds = cursor_ms.div_euclid(1000).rem_euclid(86_400);
    let cursor = format!(
        "{} {:02}:{:02}:{:02}",
        format_utc_day(cursor_ms),
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    conversations
        .iter()
        .filter(|c| !c.incognito && (cursor_ms <= 0 || c.updated_at.as_str() > cursor.as_str()))
        .count() as i64
}

pub fn render_dream_input(
    memories: &[Memory],
    conversations: &[brazier_protocol::types::Conversation],
    recent_activity: &[AutomationActivity],
    now: i64,
    utc_offset_minutes: i64,
) -> String {
    let today = format_local_day(now, utc_offset_minutes);
    let memory_lines = if memories.is_empty() {
        "(none)".to_owned()
    } else {
        memories
            .iter()
            .map(|m| {
                format!(
                    "[id: {}]{} [created: {}] [updated: {}] {}",
                    m.id,
                    if m.pinned { " [pinned]" } else { "" },
                    short_day(&m.created_at),
                    short_day(&m.updated_at),
                    m.text
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut conversations = conversations.iter().filter(|c| !c.incognito).peekable();
    let conversation_lines = if conversations.peek().is_none() {
        "(none)".to_owned()
    } else {
        conversations
            .take(15)
            .map(|c| {
                let summary = c
                    .summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("no summary");
                format!("- {} ({}): {}", c.title, short_day(&c.updated_at), summary)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let task_lines: Vec<String> = recent_activity
        .iter()
        .filter(|a| a.kind != "dreaming" && a.status == "completed" && !a.summary.is_empty())
        .take(8)
        .map(|a| {
            format!(
                "- {} ({}): {}",
                a.title,
                short_day(&a.created_at),
                a.summary
            )
        })
        .collect();
    let mut out = format!(
        "TODAY: {today}\n\nCURRENT MEMORIES:\n{memory_lines}\n\nRECENT CONVERSATIONS:\n{conversation_lines}"
    );
    if !task_lines.is_empty() {
        out.push_str("\n\nRECENT AGENT OUTCOMES:\n");
        out.push_str(&task_lines.join("\n"));
    }
    out
}

pub fn extract_json_object(raw: &str) -> Option<Value> {
    let stripped = brazier_runtime::tool_registry::strip_think_tags(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = brazier_runtime::tool_registry::parse_json_arguments(trimmed).ok()?;
    parsed.is_object().then_some(parsed)
}

pub fn normalize_dream_proposal(raw: &Value, current: &[Memory]) -> Option<ValidatedDreamProposal> {
    let valid_ids: HashSet<&str> = current.iter().map(|m| m.id.as_str()).collect();
    let pinned_ids: HashSet<&str> = current
        .iter()
        .filter(|m| m.pinned)
        .map(|m| m.id.as_str())
        .collect();

    let mut new_memories = Vec::new();
    if let Some(items) = raw.get("new_memories").and_then(Value::as_array) {
        for entry in items {
            let text = entry
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() {
                continue;
            }
            let tags: Vec<String> = entry
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            new_memories.push((text.to_owned(), tags));
        }
    }

    let mut updates = Vec::new();
    if let Some(items) = raw.get("updates").and_then(Value::as_array) {
        for entry in items {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            let text = entry
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if id.is_empty()
                || text.is_empty()
                || !valid_ids.contains(id)
                || pinned_ids.contains(id)
            {
                continue;
            }
            updates.push((id.to_owned(), text.to_owned()));
        }
    }

    let mut deletes = Vec::new();
    if let Some(items) = raw.get("deletes").and_then(Value::as_array) {
        for entry in items {
            if let Some(id) = entry.as_str()
                && valid_ids.contains(id)
                && !pinned_ids.contains(id)
                && !deletes.iter().any(|d| d == id)
            {
                deletes.push(id.to_owned());
            }
        }
    }

    if new_memories.is_empty() && updates.is_empty() && deletes.is_empty() {
        return None;
    }
    Some(ValidatedDreamProposal {
        new_memories,
        updates,
        deletes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use brazier_protocol::automations::{
        CreatePersistentAgent, CreatePersistentGoal, UpdateAutomationSettings,
        UpdateUserAccessRequest,
    };
    use brazier_protocol::types::{CreateMemory, UpdateMemory};
    use brazier_storage::{db::Database, users::ADMIN_USER_ID};
    use tempfile::tempdir;

    #[tokio::test]
    async fn waiting_for_idle_counts_another_users_chat() {
        let queue = std::sync::Arc::new(crate::fair_queue::FairQueue::default());
        assert!(!foreground_inference_active(&queue.status("ben")));
        let permit = queue.enter("ana").await;
        assert!(foreground_inference_active(&queue.status("ana")));
        assert!(foreground_inference_active(&queue.status("ben")));
        drop(permit);
        assert!(!foreground_inference_active(&queue.status("ben")));
    }

    #[test]
    fn pushover_sends_credentials_in_the_form_not_the_url() -> anyhow::Result<()> {
        let token = "a".repeat(30);
        let user = "b".repeat(30);
        let url = reqwest::Url::parse(&format!("{PUSHOVER_ENDPOINT}#{token}:{user}"))?;
        let request = pushover_request(&reqwest::Client::new(), &url, "Zot: report", "A & B")
            .context("expected a Pushover request")?
            .build()?;
        assert_eq!(request.url().as_str(), PUSHOVER_ENDPOINT);
        assert_eq!(
            request.headers()["content-type"],
            "application/x-www-form-urlencoded"
        );
        let form = std::str::from_utf8(request.body().and_then(reqwest::Body::as_bytes).unwrap())?;
        assert_eq!(
            form,
            format!("token={token}&user={user}&title=Zot%3A+report&message=A+%26+B")
        );
        assert!(pushover_credentials(&reqwest::Url::parse(PUSHOVER_ENDPOINT)?).is_none());
        Ok(())
    }
    #[test]
    fn goal_delivery_requires_new_findings_or_a_user_action() {
        for text in [
            "NO_UPDATE",
            "No changes since the last check.",
            "Nothing new today.",
        ] {
            assert!(quiet_check_in(&report_key(text)));
        }
        assert!(!quiet_check_in(&report_key(
            "No changes. The next release is now confirmed for Friday."
        )));
        for raw in [
            "Nothing new today.",
            r#"{"substantive_update":true,"report":"No significant updates today."}"#,
            r#"{"report":"Checking in"}"#,
            r#"{"substantive_update":true,"progress_summary":"Checked"}"#,
            r#"{"substantive_update":false,"report":"Ignored"}"#,
            r#"{"substantive_update":true,"report":"Nothing new to report. I will continue monitoring."}"#,
        ] {
            assert_eq!(parse_goal_outcome(raw, 60).notification(None), None);
        }
        for raw in [
            "{}",
            r#"{"status":"needs_input"}"#,
            r#"{"status":"completed"}"#,
        ] {
            assert!(parse_goal_outcome(raw, 60).malformed_json);
        }
        let finding = parse_goal_outcome(
            r#"{"substantive_update":true,"report":"Release 2.1 shipped."}"#,
            60,
        );
        assert_eq!(
            finding.notification(Some("Release 2.0 shipped.")),
            Some("Release 2.1 shipped.")
        );
        assert_eq!(finding.notification(Some("Release  2.1 shipped")), None);
        for status in ["completed", "needs_input"] {
            let raw =
                serde_json::json!({"status":status, "substantive_update":false, "report":"Result"});
            assert_eq!(
                parse_goal_outcome(&raw.to_string(), 60).notification(None),
                Some("Result")
            );
        }
    }

    #[test]
    fn occurrence_window_and_goal_parsing() {
        let settings = AutomationSettings {
            window_start_hour: Some(22),
            window_end_hour: Some(6),
            utc_offset_minutes: 0,
            ..Default::default()
        };
        // 23:00 UTC -> inside overnight window
        assert!(within_execution_window(&settings, 23 * 3600 * 1000));
        // 03:00 UTC -> inside overnight window
        assert!(within_execution_window(&settings, 3 * 3600 * 1000));
        // 12:00 UTC -> outside overnight window
        assert!(!within_execution_window(&settings, 12 * 3600 * 1000));

        let parsed = parse_goal_outcome(
            r#"{"status":"needs_input","substantive_update":true,"progress_summary":"Need choice","report":"Option A or B?","next_review_minutes":120}"#,
            360,
        );
        assert_eq!(parsed.status, "needs_input");
        assert!(parsed.substantive_update);
        assert_eq!(parsed.report.as_deref(), Some("Option A or B?"));
        assert_eq!(parsed.next_review_minutes, 120);

        let quiet = parse_goal_outcome(
            r#"{"status":"active","substantive_update":false,"progress_summary":"Unchanged"}"#,
            360,
        );
        assert!(!quiet.substantive_update);
        assert_eq!(quiet.next_review_minutes, 360);
    }

    async fn start_review(db: &Database, goal: &PersistentGoal) -> String {
        db.record_automation_activity(
            &goal.user_id,
            Some(&goal.agent_id),
            Some(&goal.id),
            None,
            "zot_goal",
            &goal.title,
            "running",
            "Reviewing",
            None,
            Some("test-model"),
        )
        .await
        .unwrap()
    }

    fn review<'a>(
        goal: &'a PersistentGoal,
        activity_id: &'a str,
        report: Option<&'a str>,
    ) -> GoalReview<'a> {
        GoalReview {
            goal,
            activity_id,
            status: "active",
            progress: report.unwrap_or(&goal.progress_summary),
            report,
            next_review_at_ms: now_ms() + 60_000,
            tokens: Some(5),
            elapsed_ms: 20,
            tool_events: &[],
        }
    }

    #[tokio::test]
    async fn goal_review_commits_activity_progress_and_unread_message_together() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .unwrap();
        db.update_automation_settings(
            ADMIN_USER_ID,
            UpdateAutomationSettings {
                enabled: Some(true),
                persistent_agent_enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let agent = db
            .list_persistent_agents(ADMIN_USER_ID)
            .await
            .unwrap()
            .remove(0);
        let goal = db
            .create_persistent_goal(
                ADMIN_USER_ID,
                &agent.id,
                CreatePersistentGoal {
                    title: "Release watch".into(),
                    instructions: String::new(),
                    success_criteria: String::new(),
                    cadence_minutes: 60,
                },
            )
            .await
            .unwrap();
        // Failure after the revision update must roll back the transaction.
        assert!(
            db.finish_goal_review(review(&goal, "missing", Some("Lost result")))
                .await
                .is_err()
        );
        assert_eq!(
            db.get_persistent_goal(ADMIN_USER_ID, &goal.id)
                .await
                .unwrap(),
            goal
        );

        let id = start_review(&db, &goal).await;
        let activity = db
            .finish_goal_review(review(&goal, &id, Some("Version 2 is live")))
            .await
            .unwrap();
        assert_eq!(activity.detail.as_deref(), Some("Version 2 is live"));
        let goal = db
            .get_persistent_goal(ADMIN_USER_ID, &goal.id)
            .await
            .unwrap();
        assert_eq!(goal.progress_summary, "Version 2 is live");

        let id2 = start_review(&db, &goal).await;
        let quiet = db
            .finish_goal_review(review(&goal, &id2, None))
            .await
            .unwrap();
        assert_eq!(quiet.status, "no_change");
        assert!(quiet.detail.is_none());
        let messages = db
            .list_zot_messages(ADMIN_USER_ID, &agent.id, 10)
            .await
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].activity_id.as_deref(), Some(id.as_str()));
        assert_eq!(
            messages[0].content,
            "**Release watch**\n\nVersion 2 is live"
        );
        assert_eq!(
            db.zot_unread_counts(ADMIN_USER_ID)
                .await
                .unwrap()
                .get(&agent.id),
            Some(&1)
        );
    }

    #[tokio::test]
    async fn zot_provisioning_quotas_revocation_and_goal_revisions() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .unwrap();

        // Occurrence deduplication.
        assert!(matches!(
            db.enqueue_automation_task(
                ADMIN_USER_ID,
                "job:1:100",
                "scheduled_job",
                None,
                None,
                None
            )
            .await
            .unwrap(),
            EnqueueOutcome::Created(_)
        ));
        assert_eq!(
            db.enqueue_automation_task(
                ADMIN_USER_ID,
                "job:1:100",
                "scheduled_job",
                None,
                None,
                None
            )
            .await
            .unwrap(),
            EnqueueOutcome::Duplicate
        );

        // Enabling persistent agent provisions primary "Zot".
        let settings = db
            .update_automation_settings(
                ADMIN_USER_ID,
                UpdateAutomationSettings {
                    enabled: Some(true),
                    persistent_agent_enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(settings.persistent_agent_enabled);
        let agents = db.list_persistent_agents(ADMIN_USER_ID).await.unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].name, "Zot");
        assert!(agents[0].is_primary);

        // Limit admin to 1 additional agent and enforce slot accounting.
        db.update_user_agent_access(
            ADMIN_USER_ID,
            UpdateUserAccessRequest {
                persistent_agent_allowed: Some(true),
                additional_agents_allowed: Some(true),
                max_additional_agents: Some(1),
                keep_agent_ids: vec![],
            },
        )
        .await
        .unwrap();

        let research = db
            .create_persistent_agent(
                ADMIN_USER_ID,
                CreatePersistentAgent {
                    name: "Research Watch".into(),
                    is_primary: false,
                    role_description: "Tracks papers".into(),
                    instructions: String::new(),
                    model: None,
                    use_shared_memory: true,
                    allowed_tools: vec![],
                },
            )
            .await
            .unwrap();

        // Second additional agent must fail quota check.
        assert!(
            db.create_persistent_agent(
                ADMIN_USER_ID,
                CreatePersistentAgent {
                    name: "Second".into(),
                    is_primary: false,
                    role_description: String::new(),
                    instructions: String::new(),
                    model: None,
                    use_shared_memory: false,
                    allowed_tools: vec![],
                },
            )
            .await
            .is_err()
        );

        // Pausing still occupies the slot; retiring frees it while preserving history.
        db.set_persistent_agent_status(ADMIN_USER_ID, &research.id, "paused")
            .await
            .unwrap();
        assert_eq!(
            db.effective_agent_access(ADMIN_USER_ID)
                .await
                .unwrap()
                .available_additional_slots,
            0
        );
        db.set_persistent_agent_status(ADMIN_USER_ID, &research.id, "retired")
            .await
            .unwrap();
        assert_eq!(
            db.effective_agent_access(ADMIN_USER_ID)
                .await
                .unwrap()
                .available_additional_slots,
            1
        );
        db.set_persistent_agent_status(ADMIN_USER_ID, &research.id, "active")
            .await
            .unwrap();

        // Goal revision guard: user steering invalidates stale worker write.
        let goal = db
            .create_persistent_goal(
                ADMIN_USER_ID,
                &agents[0].id,
                CreatePersistentGoal {
                    title: "Daily briefing".into(),
                    instructions: "Summarize updates".into(),
                    success_criteria: String::new(),
                    cadence_minutes: 60,
                },
            )
            .await
            .unwrap();
        let stale_rev = goal.revision;
        let steered = db
            .steer_persistent_goal(ADMIN_USER_ID, &goal.id, "Focus on Rust releases")
            .await
            .unwrap();
        assert!(steered.revision > stale_rev);
        let activity_id = start_review(&db, &goal).await;
        let result = db
            .finish_goal_review(review(&goal, &activity_id, Some("Obsolete report")))
            .await
            .unwrap();
        assert_eq!(result.status, "cancelled");
        assert!(result.detail.is_none());
        assert!(
            db.list_zot_messages(ADMIN_USER_ID, &goal.agent_id, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let after = db
            .get_persistent_goal(ADMIN_USER_ID, &goal.id)
            .await
            .unwrap();
        assert_eq!(
            after.steering_note.as_deref(),
            Some("Focus on Rust releases")
        );

        // Simulate a worker disappearing after dispatch. A second tick cannot
        // claim the same occurrence, but the next interval remains runnable.
        let due = steered.next_review_at_ms.unwrap();
        assert!(
            db.claim_due_goal(ADMIN_USER_ID, &steered, due, 180)
                .await
                .unwrap()
        );
        assert!(
            !db.claim_due_goal(ADMIN_USER_ID, &steered, due, 180)
                .await
                .unwrap()
        );
        let reserved = db
            .get_persistent_goal(ADMIN_USER_ID, &goal.id)
            .await
            .unwrap();
        assert_eq!(reserved.steering_note, steered.steering_note);
        assert_eq!(reserved.next_review_at_ms, Some(due + 3_600_000));
        assert!(
            !db.claim_due_goal(ADMIN_USER_ID, &reserved, due, 180)
                .await
                .unwrap()
        );
        assert!(
            db.claim_due_goal(ADMIN_USER_ID, &reserved, due + 3_600_000, 180)
                .await
                .unwrap()
        );

        for body in ["Earlier result", "Latest result"] {
            db.append_zot_message(
                ADMIN_USER_ID,
                &agents[0].id,
                "assistant",
                "proactive",
                body,
                Some(&goal.id),
                None,
                &[],
                None,
                false,
            )
            .await
            .unwrap();
        }
        assert_eq!(
            db.latest_goal_report(ADMIN_USER_ID, &agents[0].id, &goal.id)
                .await
                .unwrap()
                .as_deref(),
            Some("Latest result")
        );
        assert_eq!(
            db.latest_goal_report(ADMIN_USER_ID, &agents[0].id, "unrelated")
                .await
                .unwrap(),
            None
        );

        // Revoking access pauses all active agents for that user.
        let (_, revoked) = db
            .update_user_agent_access(
                ADMIN_USER_ID,
                UpdateUserAccessRequest {
                    persistent_agent_allowed: Some(false),
                    additional_agents_allowed: None,
                    max_additional_agents: None,
                    keep_agent_ids: vec![],
                },
            )
            .await
            .unwrap();
        assert!(revoked);
        let paused_agents = db.list_persistent_agents(ADMIN_USER_ID).await.unwrap();
        assert!(paused_agents.iter().all(|a| a.status != "active"));
    }

    #[tokio::test]
    async fn transactional_dream_apply_conflict_and_revert() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .unwrap();

        let pinned = db
            .user(ADMIN_USER_ID)
            .create_memory(CreateMemory {
                text: "Pinned fact".into(),
                kind: None,
                pinned: Some(true),
                tags: None,
                source: None,
                source_conversation_id: None,
                source_message_id: None,
            })
            .await
            .unwrap();
        let mutable = db
            .user(ADMIN_USER_ID)
            .create_memory(CreateMemory {
                text: "Old preference".into(),
                kind: None,
                pinned: Some(false),
                tags: None,
                source: None,
                source_conversation_id: None,
                source_message_id: None,
            })
            .await
            .unwrap();
        let rev = db
            .automation_settings(ADMIN_USER_ID)
            .await
            .unwrap()
            .memory_revision;

        // Concurrent user edit bumps memory_revision -> stale dream proposal fails safely.
        db.user(ADMIN_USER_ID)
            .create_memory(CreateMemory {
                text: "Concurrent note".into(),
                kind: None,
                pinned: Some(false),
                tags: None,
                source: None,
                source_conversation_id: None,
                source_message_id: None,
            })
            .await
            .unwrap();
        assert!(
            db.apply_dream_proposal_tx(
                ADMIN_USER_ID,
                Some("test-model"),
                rev,
                now_ms(),
                &ValidatedDreamProposal {
                    new_memories: vec![("Should not apply".into(), vec![])],
                    updates: vec![],
                    deletes: vec![],
                },
            )
            .await
            .is_err()
        );

        // Fresh revision applies cleanly and protects pinned memories.
        let fresh_rev = db
            .automation_settings(ADMIN_USER_ID)
            .await
            .unwrap()
            .memory_revision;
        let run = db
            .apply_dream_proposal_tx(
                ADMIN_USER_ID,
                Some("test-model"),
                fresh_rev,
                now_ms(),
                &ValidatedDreamProposal {
                    new_memories: vec![("Consolidated fact".into(), vec!["summary".into()])],
                    updates: vec![
                        (pinned.id.clone(), "Attempted overwrite".into()),
                        (mutable.id.clone(), "Updated preference".into()),
                    ],
                    deletes: vec![pinned.id.clone()],
                },
            )
            .await
            .unwrap();
        assert_eq!(run.status, "applied");
        assert_eq!(run.created_count, 1);
        assert_eq!(run.updated_count, 1);
        assert_eq!(run.deleted_count, 0);
        assert_eq!(
            db.user(ADMIN_USER_ID)
                .get_memory(&pinned.id)
                .await
                .unwrap()
                .text,
            "Pinned fact"
        );
        assert_eq!(
            db.user(ADMIN_USER_ID)
                .get_memory(&mutable.id)
                .await
                .unwrap()
                .text,
            "Updated preference"
        );

        // Editing a touched memory afterwards blocks unsafe revert.
        db.user(ADMIN_USER_ID)
            .update_memory(
                &mutable.id,
                UpdateMemory {
                    text: Some("Manual correction".into()),
                    kind: None,
                    pinned: None,
                    tags: None,
                    source: None,
                },
            )
            .await
            .unwrap();
        assert!(
            db.revert_dream_run_tx(ADMIN_USER_ID, &run.id)
                .await
                .is_err()
        );

        // A clean dream run reverts completely.
        let clean_rev = db
            .automation_settings(ADMIN_USER_ID)
            .await
            .unwrap()
            .memory_revision;
        let clean_run = db
            .apply_dream_proposal_tx(
                ADMIN_USER_ID,
                Some("test-model"),
                clean_rev,
                now_ms(),
                &ValidatedDreamProposal {
                    new_memories: vec![("Temporary insight".into(), vec![])],
                    updates: vec![],
                    deletes: vec![mutable.id.clone()],
                },
            )
            .await
            .unwrap();
        let reverted = db
            .revert_dream_run_tx(ADMIN_USER_ID, &clean_run.id)
            .await
            .unwrap();
        assert_eq!(reverted.status, "reverted");
        assert_eq!(
            db.user(ADMIN_USER_ID)
                .get_memory(&mutable.id)
                .await
                .unwrap()
                .text,
            "Manual correction"
        );
    }

    #[test]
    fn resource_launch_guard_and_model_selection_policies() {
        use brazier_protocol::types::ModelCapabilities;

        let gib = 1024 * 1024 * 1024u64;
        let mk_model = |id: &str, engine: &str, size_gib: u64| ModelDescriptor {
            operations: vec!["chat".into()],
            id: id.into(),
            name: id.into(),
            engine: engine.into(),
            capabilities: ModelCapabilities::default(),
            size_bytes: Some(size_gib * gib),
            read_only: false,
            library_label: None,
        };
        let models = vec![
            mk_model("local-70b", "llama", 40),
            mk_model("local-14b", "llama", 8),
            mk_model("local-3b", "llama", 2),
            mk_model("remote:openai/gpt-4o", "remote", 0),
        ];

        // Launch guard: battery, low free RAM, high CPU load.
        let mut settings = AutomationSettings {
            require_ac_power: true,
            min_free_memory_mb: Some(4096),
            max_cpu_load_percent: Some(80),
            ..Default::default()
        };
        let mut res = HostResources {
            total_memory_bytes: Some(32 * gib),
            available_memory_bytes: Some(10 * gib),
            on_ac_power: Some(false),
            battery_percent: Some(55),
            cpu_load_ratio: Some(0.25),
            gpu_busy_percent: None,
            logical_cpus: 8,
            loaded_chat_model: None,
            loaded_chat_model_bytes: None,
            launch_blocked_reason: None,
        };
        assert!(
            check_host_launch_guard(&settings, &res)
                .unwrap()
                .contains("battery")
        );

        res.on_ac_power = Some(true);
        res.available_memory_bytes = Some(2 * gib);
        assert!(
            check_host_launch_guard(&settings, &res)
                .unwrap()
                .contains("RAM available")
        );

        res.available_memory_bytes = Some(10 * gib);
        res.cpu_load_ratio = Some(0.95);
        assert!(
            check_host_launch_guard(&settings, &res)
                .unwrap()
                .contains("CPU load")
        );

        res.cpu_load_ratio = Some(0.30);
        assert!(check_host_launch_guard(&settings, &res).is_none());

        // Another program holding the GPU defers work that waits for idle.
        settings.idle_only = true;
        res.gpu_busy_percent = Some(97);
        assert!(
            check_host_launch_guard(&settings, &res)
                .unwrap()
                .contains("GPU is 97% busy")
        );
        settings.idle_only = false;
        assert!(check_host_launch_guard(&settings, &res).is_none());
        settings.idle_only = true;
        res.gpu_busy_percent = Some(12);
        assert!(check_host_launch_guard(&settings, &res).is_none());

        // `configured_only` defers when preferred local model exceeds budget (~6 GiB budget: 10 - 4 GiB).
        settings.model_selection_policy = "configured_only".into();
        assert!(select_model_for_resources("local-70b", &settings, &res, &models).is_err());
        // Already loaded model is allowed with zero extra load footprint.
        res.loaded_chat_model = Some("local-70b".into());
        assert_eq!(
            select_model_for_resources("local-70b", &settings, &res, &models).unwrap(),
            "local-70b"
        );

        // `prefer_loaded` reuses resident local model instead of churning weights.
        settings.model_selection_policy = "prefer_loaded".into();
        res.loaded_chat_model = Some("local-3b".into());
        assert_eq!(
            select_model_for_resources("local-14b", &settings, &res, &models).unwrap(),
            "local-3b"
        );

        // `auto_fit_fallback` picks the largest fitting local model (never silently switching to remote).
        res.loaded_chat_model = None;
        settings.model_selection_policy = "auto_fit_fallback".into();
        // Available = 10 GiB, reserve = 4 GiB => budget = 6 GiB. local-3b needs ~2.9 GiB (fits); local-14b needs ~10.1 GiB.
        assert_eq!(
            select_model_for_resources("local-70b", &settings, &res, &models).unwrap(),
            "local-3b"
        );

        // If configured fallback is a remote model, it is ignored (local-only rule) and local-3b is chosen.
        settings.fallback_model = Some("remote:openai/gpt-4o".into());
        assert_eq!(
            select_model_for_resources("local-70b", &settings, &res, &models).unwrap(),
            "local-3b"
        );

        // If budget is too small for any local model, defer cleanly instead of using remote.
        settings.max_background_memory_mb = Some(1024);
        assert!(select_model_for_resources("local-70b", &settings, &res, &models).is_err());
    }

    #[tokio::test]
    async fn zot_chat_messages_self_task_tool_and_proactive_unread() {
        use brazier_protocol::automations::{CreatePersistentAgent, UpdateAutomationSettings};
        use brazier_storage::{db::Database, users::ADMIN_USER_ID};

        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).await.unwrap();
        db.update_automation_settings(
            ADMIN_USER_ID,
            UpdateAutomationSettings {
                enabled: Some(true),
                persistent_agent_enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let agents = db.list_persistent_agents(ADMIN_USER_ID).await.unwrap();
        let primary = &agents[0];
        let other = db
            .create_persistent_agent(
                ADMIN_USER_ID,
                CreatePersistentAgent {
                    name: "Scout".into(),
                    is_primary: false,
                    role_description: String::new(),
                    instructions: String::new(),
                    model: None,
                    use_shared_memory: true,
                    allowed_tools: vec![],
                },
            )
            .await
            .unwrap();

        // Zot uses its own add_task tool to create a task for itself.
        let (out, ev) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            primary,
            "add_task",
            r#"{"title":"Daily digest","instructions":"Summarize news","cadence_minutes":1440}"#,
        )
        .await;
        assert!(ev.ok, "{out}");
        let created_id = ev.task_id.clone().unwrap();

        // Duplicate title (case-insensitive) is rejected instead of spawning copies.
        let (dup_out, dup_ev) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            primary,
            "add_task",
            r#"{"title":"  daily DIGEST ","instructions":"Duplicate","cadence_minutes":720}"#,
        )
        .await;
        assert!(!dup_ev.ok, "duplicate should be rejected: {dup_out}");
        assert!(dup_out.contains("already exists"));

        // list_tasks returns the created task.
        let (list_out, list_ev) =
            execute_zot_tool_call(&db, ADMIN_USER_ID, primary, "list_tasks", "{}").await;
        assert!(list_ev.ok);
        assert!(list_out.contains("Daily digest"));

        // Another Zot cannot update primary's task.
        let (_, cross_ev) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            &other,
            "update_task",
            &format!(r#"{{"task_id":"{created_id}","status":"paused"}}"#),
        )
        .await;
        assert!(!cross_ev.ok);

        // Primary Zot can modify its own task (title, instructions, criteria, cadence, status).
        let (upd_out, upd_ev) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            primary,
            "update_task",
            &format!(
                r#"{{"task_id":"{created_id}","title":"Evening digest","instructions":"Summarize evening news","success_criteria":"Under 5 bullets","cadence_minutes":720,"status":"paused"}}"#
            ),
        )
        .await;
        assert!(upd_ev.ok, "{upd_out}");
        let modified = db
            .get_persistent_goal(ADMIN_USER_ID, &created_id)
            .await
            .unwrap();
        assert_eq!(modified.title, "Evening digest");
        assert_eq!(modified.instructions, "Summarize evening news");
        assert_eq!(modified.success_criteria, "Under 5 bullets");
        assert_eq!(modified.cadence_minutes, 720);
        assert_eq!(modified.status, "paused");

        // Another Zot cannot remove primary's task.
        let (_, cross_rm) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            &other,
            "remove_task",
            &format!(r#"{{"task_id":"{created_id}"}}"#),
        )
        .await;
        assert!(!cross_rm.ok);

        // Primary Zot can remove its own task.
        let (rm_out, rm_ev) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            primary,
            "remove_task",
            &format!(r#"{{"task_id":"{created_id}"}}"#),
        )
        .await;
        assert!(rm_ev.ok, "{rm_out}");
        assert!(
            db.list_persistent_goals(ADMIN_USER_ID, Some(&primary.id))
                .await
                .unwrap()
                .is_empty()
        );

        // Proactive message shows up as unread until marked read.
        let proactive = db
            .append_zot_message(
                ADMIN_USER_ID,
                &primary.id,
                "assistant",
                "proactive",
                "**Daily digest**\n\nHere is what changed.",
                None,
                None,
                &[],
                Some("qwen"),
                false,
            )
            .await
            .unwrap();
        assert!(proactive.read_at_ms.is_none());
        let unread = db.zot_unread_counts(ADMIN_USER_ID).await.unwrap();
        assert_eq!(unread.get(&primary.id).copied(), Some(1));

        db.mark_zot_messages_read(ADMIN_USER_ID, &primary.id)
            .await
            .unwrap();
        let unread_after = db.zot_unread_counts(ADMIN_USER_ID).await.unwrap();
        assert_eq!(unread_after.get(&primary.id).copied(), None);

        let msgs = db
            .list_zot_messages(ADMIN_USER_ID, &primary.id, 50)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, "proactive");

        // Wrapped/fenced/think-tagged args from smaller models parse cleanly in execute_zot_tool_call.
        let (wrapped_out, wrapped_ev) = execute_zot_tool_call(
            &db,
            ADMIN_USER_ID,
            primary,
            "add_task",
            "<think>creating task</think>\n```json\n{\"parameters\":{\"title\":\"Wrapped task\",\"instructions\":\"Watch logs\"}}\n```",
        )
        .await;
        assert!(wrapped_ev.ok, "{wrapped_out}");
    }

    #[test]
    fn dreaming_only_counts_new_public_conversations_and_omits_private_content() {
        let cursor = 1_781_488_800_123;
        let conversation = |time: &str, incognito: bool| {
            serde_json::from_value(json!({
                "id": time,
                "title": if incognito { "private title" } else { "public title" },
                "created_at": time,
                "updated_at": time,
                "incognito": incognito
            }))
            .unwrap()
        };
        let chats = [
            conversation("2026-06-15 01:59:59", false),
            conversation("2026-06-15 02:00:00", false),
            conversation("2026-06-15 02:00:01", false),
            conversation("2026-06-16 00:00:00", true),
        ];
        assert_eq!(count_conversations_since(&chats, 0), 3);
        assert_eq!(count_conversations_since(&chats, cursor), 1);
        let input = render_dream_input(&[], &chats, &[], cursor, 0);
        assert!(input.contains("public title"));
        assert!(!input.contains("private title"));
        assert_eq!(short_day("2026-06-1é"), "unknown");
    }

    #[test]
    fn local_day_goal_prompt_malformed_json_and_webhook_helpers() {
        // 2026-06-15 02:00:00 UTC
        let epoch_ms = 1_781_488_800_000i64;
        assert_eq!(format_utc_day(epoch_ms), "2026-06-15");
        assert_eq!(format_local_day(epoch_ms, -360), "2026-06-14");
        assert_eq!(format_local_day(epoch_ms, 180), "2026-06-15");

        // extract_json_object strips <think> tags and returns None for think-only responses.
        assert_eq!(
            extract_json_object("<think>{\"wrong\":1}</think>\n```json\n{\"ok\":true}\n```")
                .unwrap(),
            json!({ "ok": true })
        );
        assert!(extract_json_object("<think>{\"only_thought\":true}</think>").is_none());

        // String boolean coercion & malformed JSON handling in parse_goal_outcome.
        let coerced = parse_goal_outcome(
            r#"<think>checking</think>{"status":"active","substantive_update":"false","progress_summary":"No change","report":""}"#,
            720,
        );
        assert!(!coerced.malformed_json);
        assert!(!coerced.substantive_update);

        let broken = parse_goal_outcome(r#"{"status":"active","substantive_update":"#, 720);
        assert!(broken.malformed_json);
        assert!(!broken.substantive_update);
        assert!(broken.report.is_none());

        let thought_only = parse_goal_outcome("<think>still thinking...", 720);
        assert!(thought_only.malformed_json);
        assert!(!thought_only.substantive_update);

        // Goal prompt interpolates agent name, role_description, valid JSON, and gates web tool hints.
        let agent = PersistentAgent {
            id: "a1".into(),
            user_id: ADMIN_USER_ID.into(),
            name: "Atlas".into(),
            is_primary: false,
            role_description: "Tracks release notes".into(),
            instructions: "Be thorough.".into(),
            model: None,
            status: "active".into(),
            use_shared_memory: false,
            allowed_tools: vec!["calculator".into()],
            created_at: String::new(),
            updated_at: String::new(),
        };
        let prompt = build_goal_system_prompt(&agent);
        assert!(prompt.starts_with("You are Atlas,"));
        assert!(prompt.contains("Role: Tracks release notes"));
        assert!(!prompt.contains("web_search"));
        assert!(!prompt.contains("\"active\" | \"completed\""));

        let mut web_agent = agent.clone();
        web_agent.allowed_tools = vec!["web_search".into(), "fetch_url".into()];
        let web_prompt = build_goal_system_prompt(&web_agent);
        assert!(web_prompt.contains("web_search"));

        // ntfy detection.
        assert!(is_ntfy_webhook("https://ntfy.sh/my-brazier-topic"));
        assert!(is_ntfy_webhook("https://alerts.example.com/ntfy/zot"));
        assert!(!is_ntfy_webhook("https://hooks.example.com/webhook/zot"));
    }

    #[tokio::test]
    async fn zot_chat_turn_tracking_and_webhook_setting_persistence() {
        let runtime = Arc::new(AutomationsRuntime::new());
        assert!(!runtime.zot_chat_turn_active("u1", "a1"));
        assert!(
            !runtime
                .wait_zot_chat_turn("u1", "a1", Duration::from_millis(5))
                .await
        );

        let guard1 = runtime.begin_zot_chat_turn("u1", "a1");
        let guard2 = runtime.begin_zot_chat_turn("u1", "a1");
        assert!(runtime.zot_chat_turn_active("u1", "a1"));
        assert!(
            runtime
                .wait_zot_chat_turn("u1", "a1", Duration::from_millis(5))
                .await
        );

        let rt_wait = Arc::clone(&runtime);
        let waiter = tokio::spawn(async move {
            rt_wait
                .wait_zot_chat_turn("u1", "a1", Duration::from_secs(2))
                .await
        });
        tokio::task::yield_now().await;
        drop(guard1);
        assert!(runtime.zot_chat_turn_active("u1", "a1"));
        drop(guard2);
        assert!(!waiter.await.unwrap());
        assert!(!runtime.zot_chat_turn_active("u1", "a1"));

        // Webhook URL persists and validates scheme.
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("webhook.db"))
            .await
            .unwrap();
        let saved = db
            .update_automation_settings(
                ADMIN_USER_ID,
                UpdateAutomationSettings {
                    notify_webhook_url: Some(Some("https://ntfy.sh/brazier-alerts".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            saved.notify_webhook_url.as_deref(),
            Some("https://ntfy.sh/brazier-alerts")
        );
        assert!(
            db.update_automation_settings(
                ADMIN_USER_ID,
                UpdateAutomationSettings {
                    notify_webhook_url: Some(Some("ftp://invalid.example.com".into())),
                    ..Default::default()
                },
            )
            .await
            .is_err()
        );
    }
}
