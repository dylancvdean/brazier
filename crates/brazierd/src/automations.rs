//! Daemon-owned background scheduler and workers for Zot persistent agents,
//! scheduled tasks, and transactional dreaming.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use brazier_protocol::{
    automations::{
        AutomationActivity, AutomationSettings, DEFAULT_DREAM_PROMPT, DreamRunRecord,
        HostResources, PersistentAgent, PersistentGoal, ScheduledJob,
    },
    types::{ChatCompletionRequest, Memory, ModelDescriptor, OpenAiMessage},
};
use brazier_runtime::engine::StreamEvent;
use brazier_storage::automation_store::{
    EnqueueOutcome, ValidatedDreamProposal, compute_next_run_ms, now_ms, within_execution_window,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, watch};

use crate::{AppState, api::MEMORY_PREFERENCE_KEY};

/// Tracks live background runs so Pause/Stop/Revoke/Cancel can halt in-flight inference promptly.
#[derive(Default)]
pub struct AutomationsRuntime {
    active: Mutex<HashMap<String, ActiveRun>>,
    wake: Notify,
}

struct ActiveRun {
    user_id: String,
    cancel: watch::Sender<bool>,
}

impl AutomationsRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notify_change(&self) {
        self.wake.notify_one();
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
    for user_id in users {
        if let Err(error) = tick_user(state, &user_id).await {
            tracing::warn!(%user_id, %error, "automation scheduler tick for user failed");
        }
    }
    Ok(())
}

async fn tick_user(state: &AppState, user_id: &str) -> anyhow::Result<()> {
    let settings = state.db.automation_settings(user_id).await?;
    if !settings.enabled || settings.paused || settings.stopped_at.is_some() {
        return Ok(());
    }

    let now = now_ms();
    if !within_execution_window(&settings, now) {
        return Ok(());
    }

    // Foreground chat/voice takes priority over background inference.
    if settings.idle_only && state.gpu_queue.status(user_id).running > 0 {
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
        let occurrence_key = format!("job:{}:{}:{due}", job.id, job.revision);
        if matches!(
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
        ) {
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
                let occurrence_key = format!("goal:{}:{}:{due}", goal.id, goal.revision);
                if matches!(
                    state
                        .db
                        .enqueue_automation_task(
                            user_id,
                            &occurrence_key,
                            "zot_goal",
                            Some(&goal.agent_id),
                            Some(&goal.id),
                            None,
                        )
                        .await?,
                    EnqueueOutcome::Created(_)
                ) {
                    let state = state.clone();
                    let user_id = user_id.to_owned();
                    let goal_id = goal.id.clone();
                    tokio::spawn(async move {
                        if let Err(error) = run_goal_now(&state, &user_id, &goal_id, false).await {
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
        logical_cpus: snap.logical_cpus,
        loaded_chat_model,
        loaded_chat_model_bytes,
        launch_blocked_reason: None,
    };
    resources.launch_blocked_reason = check_host_launch_guard(settings, &resources);
    resources
}

/// Evaluates whether automatic background runs should be deferred right now
/// based on live host power, available RAM, and CPU load.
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
    })
}

fn simple_request(
    model: String,
    system: String,
    user: String,
    allowed_tools: Vec<String>,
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
        enable_reasoning: None,
        reasoning_budget_tokens: None,
        tool_choice: Some(Value::String(
            if use_tools { "auto" } else { "none" }.to_owned(),
        )),
        builtin_tools: use_tools.then_some(true),
        builtin_tool_names: use_tools.then_some(allowed_tools),
        brazier_mode: Some("chat".to_owned()),
        brazier_memory: None,
        llama_slot: None,
    }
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

    let conversations = state.db.user(user_id).list_conversations(None).await?;
    let memories = state.db.user(user_id).list_memories().await?;
    let recent_activity = state.db.list_automation_activity(user_id, 10).await?;

    let new_cursor = now_ms();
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

    let user_input = render_dream_input(&memories, &conversations, &recent_activity, new_cursor);
    let request = simple_request(model.clone(), custom_prompt, user_input, vec![]);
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

    let proposal = extract_json_object(&outcome.text)
        .filter(|obj| obj.get("nop").and_then(Value::as_bool) != Some(true))
        .and_then(|obj| normalize_dream_proposal(&obj, &memories))
        .unwrap_or_default();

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

const ZOT_GOAL_SYSTEM_PROMPT: &str = r#"You are Zot, a persistent background agent running on the user's Brazier host.
You have been woken for one bounded review of an ongoing responsibility (goal).
Review the goal instructions, success criteria, previous progress, any user steering note,
and available context. Use allowed tools only when helpful.

Reply with a single JSON object with these fields:
{
  "status": "active" | "completed" | "needs_input",
  "substantive_update": true | false,
  "progress_summary": "concise updated status of the goal",
  "report": "what the user should see (empty if substantive_update is false)",
  "next_review_minutes": 360
}

Rules:
- Stay quiet (`"substantive_update": false`) when nothing meaningful changed so the user is not spammed.
- If the success criteria are fully met, set `"status": "completed"`.
- If you need a user decision or clarification, set `"status": "needs_input"` and ask clearly in `"report"`.
- Keep `"next_review_minutes"` between 15 and 10080.
- Return ONLY the JSON object."#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalOutcome {
    pub status: String,
    pub substantive_update: bool,
    pub progress_summary: String,
    pub report: Option<String>,
    pub next_review_minutes: i64,
}

pub fn parse_goal_outcome(raw: &str, default_cadence_minutes: i64) -> GoalOutcome {
    if let Some(obj) = extract_json_object(raw) {
        let status = match obj.get("status").and_then(Value::as_str) {
            Some("completed") => "completed",
            Some("needs_input") => "needs_input",
            _ => "active",
        }
        .to_owned();
        let substantive = obj
            .get("substantive_update")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let progress = obj
            .get("progress_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Reviewed goal.")
            .to_owned();
        let report = obj
            .get("report")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let next_mins = obj
            .get("next_review_minutes")
            .and_then(Value::as_i64)
            .unwrap_or(default_cadence_minutes)
            .clamp(15, 60 * 24 * 7);
        return GoalOutcome {
            status,
            substantive_update: substantive,
            progress_summary: progress,
            report,
            next_review_minutes: next_mins,
        };
    }

    let trimmed = raw.trim();
    GoalOutcome {
        status: "active".to_owned(),
        substantive_update: !trimmed.is_empty(),
        progress_summary: trimmed.chars().take(240).collect(),
        report: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
        next_review_minutes: default_cadence_minutes.clamp(15, 60 * 24 * 7),
    }
}

pub async fn run_goal_now(
    state: &AppState,
    user_id: &str,
    goal_id: &str,
    manual: bool,
) -> anyhow::Result<AutomationActivity> {
    let settings = state.db.automation_settings(user_id).await?;
    let access = state.db.effective_agent_access(user_id).await?;
    ensure!(
        access.persistent_agent_allowed,
        "Persistent agent access is not enabled for this account."
    );
    if !manual {
        ensure!(
            settings.enabled && !settings.paused && settings.stopped_at.is_none(),
            "Automations are paused or stopped."
        );
    }

    let goal: PersistentGoal = state.db.get_persistent_goal(user_id, goal_id).await?;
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

    let mut system = String::from(ZOT_GOAL_SYSTEM_PROMPT);
    if !agent.instructions.is_empty() {
        system.push_str("\n\nAgent persona & instructions:\n");
        system.push_str(&agent.instructions);
    }

    let mut user_msg = format!(
        "TODAY: {}\nAGENT: {}\nGOAL: {}\nINSTRUCTIONS:\n{}\nSUCCESS CRITERIA:\n{}\nPREVIOUS PROGRESS:\n{}",
        format_utc_day(now_ms()),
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
    if let Some(ref steering) = goal.steering_note {
        user_msg.push_str("\n\nUSER STEERING NOTE (prioritize this):\n");
        user_msg.push_str(steering);
    }
    if agent.use_shared_memory {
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

    let request = simple_request(model.clone(), system, user_msg, agent.allowed_tools.clone());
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
    let next_review = now_ms() + parsed.next_review_minutes * 60 * 1000;
    let _ = state
        .db
        .apply_goal_run_outcome(
            user_id,
            &goal.id,
            goal.revision,
            &parsed.status,
            &parsed.progress_summary,
            next_review,
        )
        .await?;

    let activity_status = if parsed.status == "needs_input" {
        "awaiting_approval"
    } else if !parsed.substantive_update {
        "no_change"
    } else {
        "completed"
    };
    let summary = if parsed.substantive_update || parsed.status == "needs_input" {
        parsed.progress_summary.clone()
    } else {
        "Checked responsibility — nothing new to report.".to_owned()
    };
    state
        .db
        .finish_automation_activity(
            &activity_id,
            activity_status,
            &summary,
            parsed.report.as_deref(),
            outcome.tokens,
            Some(outcome.elapsed_ms),
        )
        .await?;

    state
        .db
        .list_automation_activity(user_id, 20)
        .await?
        .into_iter()
        .find(|a| a.id == activity_id)
        .context("recorded goal activity not found")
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

    let mut system = format!(
        "You are executing a scheduled Brazier task named \"{}\". Today is {}. Be accurate and concise.",
        job.name,
        format_utc_day(now)
    );
    if let Some(ref agent) = agent
        && !agent.instructions.is_empty()
    {
        system.push_str("\n\nAgent instructions:\n");
        system.push_str(&agent.instructions);
    }

    let tools = if !job.allowed_tools.is_empty() {
        job.allowed_tools.clone()
    } else {
        agent
            .as_ref()
            .map(|a| a.allowed_tools.clone())
            .unwrap_or_default()
    };
    let request = simple_request(model.clone(), system, job.prompt.clone(), tools);
    let completion =
        run_bounded_completion(state, request, settings.max_run_seconds, cancel_rx).await;
    state.automations.unregister(&activity_id).await;

    match completion {
        Ok(outcome) => {
            let trimmed = outcome.text.trim();
            let summary: String = trimmed.chars().take(240).collect();
            state
                .db
                .finish_automation_activity(
                    &activity_id,
                    "completed",
                    if summary.is_empty() {
                        "Completed."
                    } else {
                        &summary
                    },
                    (!trimmed.is_empty()).then_some(trimmed),
                    outcome.tokens,
                    Some(outcome.elapsed_ms),
                )
                .await?;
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

fn short_day(ts: &str) -> &str {
    let trimmed = ts.trim();
    if trimmed.len() >= 10 && trimmed.as_bytes()[4] == b'-' && trimmed.as_bytes()[7] == b'-' {
        &trimmed[..10]
    } else {
        "unknown"
    }
}

fn count_conversations_since(
    conversations: &[brazier_protocol::types::Conversation],
    cursor_ms: i64,
) -> i64 {
    if cursor_ms <= 0 {
        return conversations.len() as i64;
    }
    let cursor_day = format_utc_day(cursor_ms);
    conversations
        .iter()
        .filter(|c| short_day(&c.updated_at) >= cursor_day.as_str())
        .count() as i64
}

pub fn render_dream_input(
    memories: &[Memory],
    conversations: &[brazier_protocol::types::Conversation],
    recent_activity: &[AutomationActivity],
    now: i64,
) -> String {
    let today = format_utc_day(now);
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
    let conversation_lines = if conversations.is_empty() {
        "(none)".to_owned()
    } else {
        conversations
            .iter()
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
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    let parsed: Value = serde_json::from_str(&raw[start..=end]).ok()?;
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
        assert!(
            !db.apply_goal_run_outcome(
                ADMIN_USER_ID,
                &goal.id,
                stale_rev,
                "active",
                "Old worker summary",
                now_ms() + 60_000,
            )
            .await
            .unwrap()
        );
        let after = db
            .get_persistent_goal(ADMIN_USER_ID, &goal.id)
            .await
            .unwrap();
        assert_eq!(
            after.steering_note.as_deref(),
            Some("Focus on Rust releases")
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
}
