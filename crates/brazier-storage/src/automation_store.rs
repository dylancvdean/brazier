//! SQLite persistence for Zot persistent agents, scheduled tasks, daemon dreaming,
//! admin access/quotas, and durable background task leases.

use std::collections::HashMap;

use anyhow::{Context, bail, ensure};
use brazier_protocol::automations::{
    AdminAccessSummary, AdminUserAccessRow, AgentAccessDefaults, AutomationActivity,
    AutomationSettings, AutomationUsageToday, CreatePersistentAgent, CreatePersistentGoal,
    CreateScheduledJob, DreamMemoryChange, DreamRunRecord, EffectiveAgentAccess,
    PRIMARY_AGENT_DEFAULT_NAME, PendingDreamRequest, PersistentAgent, PersistentGoal, ScheduledJob,
    UpdateAutomationSettings, UpdatePersistentAgent, UpdatePersistentGoal, UpdateScheduledJob,
    UpdateUserAccessRequest, UserAgentAccessOverride, ZotMessage, ZotToolEvent, default_zot_tools,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Sqlite, Transaction};
use uuid::Uuid;

use crate::{db::Database, users::ADMIN_USER_ID};

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Applies schema migration 21 for Zot persistent agents, scheduled tasks,
/// admin access policies, and daemon dreaming.
pub async fn migrate(tx: &mut Transaction<'_, Sqlite>) -> anyhow::Result<()> {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS automation_access_defaults (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            persistent_agent_allowed INTEGER NOT NULL DEFAULT 0,
            additional_agents_allowed INTEGER NOT NULL DEFAULT 0,
            max_additional_agents INTEGER NOT NULL DEFAULT 3,
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"INSERT OR IGNORE INTO automation_access_defaults
           (id, persistent_agent_allowed, additional_agents_allowed, max_additional_agents)
           VALUES (1, 0, 0, 3)"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS automation_user_access (
            user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
            persistent_agent_allowed INTEGER,
            additional_agents_allowed INTEGER,
            max_additional_agents INTEGER,
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS automation_settings (
            user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
            enabled INTEGER NOT NULL DEFAULT 0,
            paused INTEGER NOT NULL DEFAULT 0,
            stopped_at TEXT,
            persistent_agent_enabled INTEGER NOT NULL DEFAULT 0,
            dream_model TEXT,
            timezone TEXT NOT NULL DEFAULT 'UTC',
            utc_offset_minutes INTEGER NOT NULL DEFAULT 0,
            window_start_hour INTEGER,
            window_end_hour INTEGER,
            idle_only INTEGER NOT NULL DEFAULT 1,
            require_ac_power INTEGER NOT NULL DEFAULT 0,
            min_free_memory_mb INTEGER,
            max_background_memory_mb INTEGER,
            max_cpu_load_percent INTEGER,
            model_selection_policy TEXT NOT NULL DEFAULT 'configured_only',
            fallback_model TEXT,
            notify_webhook_url TEXT,
            max_concurrent_runs INTEGER NOT NULL DEFAULT 1,
            max_run_seconds INTEGER NOT NULL DEFAULT 180,
            max_daily_runs INTEGER NOT NULL DEFAULT 24,
            max_daily_tokens INTEGER,
            onboarding_completed INTEGER NOT NULL DEFAULT 0,
            memory_revision INTEGER NOT NULL DEFAULT 0,
            dream_source_cursor_ms INTEGER NOT NULL DEFAULT 0,
            dream_last_attempt_ms INTEGER,
            dream_last_success_ms INTEGER,
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS persistent_agents (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            is_primary INTEGER NOT NULL DEFAULT 0,
            role_description TEXT NOT NULL DEFAULT '',
            instructions TEXT NOT NULL DEFAULT '',
            model TEXT,
            status TEXT NOT NULL DEFAULT 'active',
            use_shared_memory INTEGER NOT NULL DEFAULT 1,
            allowed_tools_json TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE UNIQUE INDEX IF NOT EXISTS persistent_agents_one_primary_per_user
           ON persistent_agents(user_id)
           WHERE is_primary = 1 AND status != 'retired'"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS persistent_goals (
            id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL REFERENCES persistent_agents(id) ON DELETE CASCADE,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            title TEXT NOT NULL,
            instructions TEXT NOT NULL DEFAULT '',
            success_criteria TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'active',
            cadence_minutes INTEGER NOT NULL DEFAULT 720,
            next_review_at_ms INTEGER,
            last_review_at_ms INTEGER,
            progress_summary TEXT NOT NULL DEFAULT '',
            steering_note TEXT,
            revision INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS scheduled_jobs (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            agent_id TEXT REFERENCES persistent_agents(id) ON DELETE SET NULL,
            name TEXT NOT NULL,
            kind TEXT NOT NULL DEFAULT 'agent_prompt',
            prompt TEXT NOT NULL DEFAULT '',
            model TEXT,
            allowed_tools_json TEXT NOT NULL DEFAULT '[]',
            schedule_kind TEXT NOT NULL DEFAULT 'daily',
            interval_minutes INTEGER,
            daily_hour INTEGER,
            daily_minute INTEGER,
            run_at_ms INTEGER,
            next_run_at_ms INTEGER,
            missed_policy TEXT NOT NULL DEFAULT 'coalesce',
            enabled INTEGER NOT NULL DEFAULT 1,
            last_run_at_ms INTEGER,
            last_status TEXT,
            last_result TEXT,
            defer_reason TEXT,
            revision INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS automation_tasks (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            occurrence_key TEXT NOT NULL UNIQUE,
            kind TEXT NOT NULL,
            agent_id TEXT,
            goal_id TEXT,
            job_id TEXT,
            status TEXT NOT NULL DEFAULT 'queued',
            lease_owner TEXT,
            lease_expires_ms INTEGER,
            attempts INTEGER NOT NULL DEFAULT 0,
            created_at_ms INTEGER NOT NULL,
            finished_at_ms INTEGER
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS automation_activity (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            agent_id TEXT,
            goal_id TEXT,
            job_id TEXT,
            kind TEXT NOT NULL,
            title TEXT NOT NULL,
            status TEXT NOT NULL,
            summary TEXT NOT NULL DEFAULT '',
            detail TEXT,
            model TEXT,
            tokens_used INTEGER,
            elapsed_ms INTEGER,
            created_at_ms INTEGER NOT NULL,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            finished_at TEXT
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE INDEX IF NOT EXISTS automation_activity_user_created
           ON automation_activity(user_id, created_at_ms DESC)"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS dream_runs (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            status TEXT NOT NULL,
            model TEXT,
            created_count INTEGER NOT NULL DEFAULT 0,
            updated_count INTEGER NOT NULL DEFAULT 0,
            deleted_count INTEGER NOT NULL DEFAULT 0,
            changes_json TEXT NOT NULL DEFAULT '[]',
            memory_revision_before INTEGER NOT NULL DEFAULT 0,
            memory_revision_after INTEGER NOT NULL DEFAULT 0,
            source_cursor_ms INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            reverted_at TEXT
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS dream_pending_requests (
            user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
            id TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (datetime('now')),
            reason TEXT NOT NULL DEFAULT '',
            source_count INTEGER NOT NULL DEFAULT 0
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Migration v22: add resource-aware launch guard and model-selection policy
/// columns to `automation_settings` for databases upgraded from v21.
pub(crate) async fn migrate_v22(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> anyhow::Result<()> {
    let existing: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('automation_settings')")
            .fetch_all(&mut **tx)
            .await?;
    let additions = [
        ("min_free_memory_mb", "INTEGER"),
        ("max_background_memory_mb", "INTEGER"),
        ("max_cpu_load_percent", "INTEGER"),
        (
            "model_selection_policy",
            "TEXT NOT NULL DEFAULT 'configured_only'",
        ),
        ("fallback_model", "TEXT"),
    ];
    for (col, def) in additions {
        if !existing.iter().any(|name| name == col) {
            sqlx::query(&format!(
                "ALTER TABLE automation_settings ADD COLUMN {col} {def}"
            ))
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

/// Migration v23: dedicated per-Zot chat messages table supporting interactive
/// replies, inline tool actions, and proactive background messages with unread tracking.
pub(crate) async fn migrate_v23(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> anyhow::Result<()> {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS persistent_agent_messages (
            id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL REFERENCES persistent_agents(id) ON DELETE CASCADE,
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            role TEXT NOT NULL,
            kind TEXT NOT NULL DEFAULT 'chat',
            content TEXT NOT NULL,
            goal_id TEXT REFERENCES persistent_goals(id) ON DELETE SET NULL,
            activity_id TEXT,
            tool_events_json TEXT NOT NULL DEFAULT '[]',
            model TEXT,
            read_at_ms INTEGER,
            created_at_ms INTEGER NOT NULL,
            created_at TEXT NOT NULL DEFAULT (datetime('now'))
        )"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE INDEX IF NOT EXISTS persistent_agent_messages_agent_created
           ON persistent_agent_messages(agent_id, created_at_ms ASC)"#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"CREATE INDEX IF NOT EXISTS persistent_agent_messages_user_unread
           ON persistent_agent_messages(user_id, agent_id, read_at_ms)"#,
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Migration v24: add optional `notify_webhook_url` column to `automation_settings`
/// for best-effort push notifications on unattended Zot updates.
pub(crate) async fn migrate_v24(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> anyhow::Result<()> {
    let existing: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('automation_settings')")
            .fetch_all(&mut **tx)
            .await?;
    if !existing.iter().any(|name| name == "notify_webhook_url") {
        sqlx::query("ALTER TABLE automation_settings ADD COLUMN notify_webhook_url TEXT")
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Internal row decoders
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct AccessDefaultsRow {
    persistent_agent_allowed: i64,
    additional_agents_allowed: i64,
    max_additional_agents: i64,
}

#[derive(FromRow)]
struct UserAccessRow {
    user_id: String,
    persistent_agent_allowed: Option<i64>,
    additional_agents_allowed: Option<i64>,
    max_additional_agents: Option<i64>,
}

#[derive(FromRow)]
struct SettingsRow {
    enabled: i64,
    paused: i64,
    stopped_at: Option<String>,
    persistent_agent_enabled: i64,
    dream_model: Option<String>,
    timezone: String,
    utc_offset_minutes: i64,
    window_start_hour: Option<i64>,
    window_end_hour: Option<i64>,
    idle_only: i64,
    require_ac_power: i64,
    min_free_memory_mb: Option<i64>,
    max_background_memory_mb: Option<i64>,
    max_cpu_load_percent: Option<i64>,
    model_selection_policy: String,
    fallback_model: Option<String>,
    notify_webhook_url: Option<String>,
    max_concurrent_runs: i64,
    max_run_seconds: i64,
    max_daily_runs: i64,
    max_daily_tokens: Option<i64>,
    onboarding_completed: i64,
    memory_revision: i64,
    dream_source_cursor_ms: i64,
    dream_last_attempt_ms: Option<i64>,
    dream_last_success_ms: Option<i64>,
}

impl From<SettingsRow> for AutomationSettings {
    fn from(r: SettingsRow) -> Self {
        Self {
            enabled: r.enabled != 0,
            paused: r.paused != 0,
            stopped_at: r.stopped_at,
            persistent_agent_enabled: r.persistent_agent_enabled != 0,
            dream_model: r.dream_model,
            timezone: r.timezone,
            utc_offset_minutes: r.utc_offset_minutes as i32,
            window_start_hour: r.window_start_hour.map(|h| h.clamp(0, 23) as u8),
            window_end_hour: r.window_end_hour.map(|h| h.clamp(0, 23) as u8),
            idle_only: r.idle_only != 0,
            require_ac_power: r.require_ac_power != 0,
            min_free_memory_mb: r.min_free_memory_mb,
            max_background_memory_mb: r.max_background_memory_mb,
            max_cpu_load_percent: r.max_cpu_load_percent,
            model_selection_policy: match r.model_selection_policy.as_str() {
                "prefer_loaded" => "prefer_loaded".to_owned(),
                "auto_fit_fallback" => "auto_fit_fallback".to_owned(),
                _ => "configured_only".to_owned(),
            },
            fallback_model: r.fallback_model,
            notify_webhook_url: r.notify_webhook_url,
            max_concurrent_runs: r.max_concurrent_runs.max(1),
            max_run_seconds: r.max_run_seconds.clamp(15, 3600),
            max_daily_runs: r.max_daily_runs.clamp(1, 500),
            max_daily_tokens: r.max_daily_tokens,
            onboarding_completed: r.onboarding_completed != 0,
            memory_revision: r.memory_revision,
            dream_source_cursor_ms: r.dream_source_cursor_ms,
            dream_last_attempt_ms: r.dream_last_attempt_ms,
            dream_last_success_ms: r.dream_last_success_ms,
        }
    }
}

#[derive(FromRow)]
struct AgentRow {
    id: String,
    user_id: String,
    name: String,
    is_primary: i64,
    role_description: String,
    instructions: String,
    model: Option<String>,
    status: String,
    use_shared_memory: i64,
    allowed_tools_json: String,
    created_at: String,
    updated_at: String,
}

impl TryFrom<AgentRow> for PersistentAgent {
    type Error = anyhow::Error;
    fn try_from(r: AgentRow) -> anyhow::Result<Self> {
        let allowed_tools: Vec<String> = serde_json::from_str(&r.allowed_tools_json)
            .with_context(|| format!("decode agent {} allowed_tools", r.id))?;
        Ok(Self {
            id: r.id,
            user_id: r.user_id,
            name: r.name,
            is_primary: r.is_primary != 0,
            role_description: r.role_description,
            instructions: r.instructions,
            model: r.model,
            status: r.status,
            use_shared_memory: r.use_shared_memory != 0,
            allowed_tools,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(FromRow)]
struct GoalRow {
    id: String,
    agent_id: String,
    user_id: String,
    title: String,
    instructions: String,
    success_criteria: String,
    status: String,
    cadence_minutes: i64,
    next_review_at_ms: Option<i64>,
    last_review_at_ms: Option<i64>,
    progress_summary: String,
    steering_note: Option<String>,
    revision: i64,
    created_at: String,
    updated_at: String,
}

impl From<GoalRow> for PersistentGoal {
    fn from(r: GoalRow) -> Self {
        Self {
            id: r.id,
            agent_id: r.agent_id,
            user_id: r.user_id,
            title: r.title,
            instructions: r.instructions,
            success_criteria: r.success_criteria,
            status: r.status,
            cadence_minutes: r.cadence_minutes,
            next_review_at_ms: r.next_review_at_ms,
            last_review_at_ms: r.last_review_at_ms,
            progress_summary: r.progress_summary,
            steering_note: r.steering_note,
            revision: r.revision,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(FromRow)]
struct JobRow {
    id: String,
    user_id: String,
    agent_id: Option<String>,
    name: String,
    kind: String,
    prompt: String,
    model: Option<String>,
    allowed_tools_json: String,
    schedule_kind: String,
    interval_minutes: Option<i64>,
    daily_hour: Option<i64>,
    daily_minute: Option<i64>,
    run_at_ms: Option<i64>,
    next_run_at_ms: Option<i64>,
    missed_policy: String,
    enabled: i64,
    last_run_at_ms: Option<i64>,
    last_status: Option<String>,
    last_result: Option<String>,
    defer_reason: Option<String>,
    revision: i64,
    created_at: String,
    updated_at: String,
}

impl TryFrom<JobRow> for ScheduledJob {
    type Error = anyhow::Error;
    fn try_from(r: JobRow) -> anyhow::Result<Self> {
        let allowed_tools: Vec<String> = serde_json::from_str(&r.allowed_tools_json)
            .with_context(|| format!("decode job {} allowed_tools", r.id))?;
        Ok(Self {
            id: r.id,
            user_id: r.user_id,
            agent_id: r.agent_id,
            name: r.name,
            kind: r.kind,
            prompt: r.prompt,
            model: r.model,
            allowed_tools,
            schedule_kind: r.schedule_kind,
            interval_minutes: r.interval_minutes,
            daily_hour: r.daily_hour.map(|h| h.clamp(0, 23) as u8),
            daily_minute: r.daily_minute.map(|m| m.clamp(0, 59) as u8),
            run_at_ms: r.run_at_ms,
            next_run_at_ms: r.next_run_at_ms,
            missed_policy: r.missed_policy,
            enabled: r.enabled != 0,
            last_run_at_ms: r.last_run_at_ms,
            last_status: r.last_status,
            last_result: r.last_result,
            defer_reason: r.defer_reason,
            revision: r.revision,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(FromRow)]
struct ActivityRow {
    id: String,
    user_id: String,
    agent_id: Option<String>,
    goal_id: Option<String>,
    job_id: Option<String>,
    kind: String,
    title: String,
    status: String,
    summary: String,
    detail: Option<String>,
    model: Option<String>,
    tokens_used: Option<i64>,
    elapsed_ms: Option<i64>,
    created_at: String,
    created_at_ms: i64,
    finished_at: Option<String>,
    finished_at_ms: Option<i64>,
}

impl From<ActivityRow> for AutomationActivity {
    fn from(r: ActivityRow) -> Self {
        Self {
            id: r.id,
            user_id: r.user_id,
            agent_id: r.agent_id,
            goal_id: r.goal_id,
            job_id: r.job_id,
            kind: r.kind,
            title: r.title,
            status: r.status,
            summary: r.summary,
            detail: r.detail,
            model: r.model,
            tokens_used: r.tokens_used,
            elapsed_ms: r.elapsed_ms,
            created_at: r.created_at,
            created_at_ms: r.created_at_ms,
            finished_at: r.finished_at,
            finished_at_ms: r.finished_at_ms,
        }
    }
}

#[derive(FromRow)]
struct DreamRunRow {
    id: String,
    user_id: String,
    status: String,
    model: Option<String>,
    created_count: i64,
    updated_count: i64,
    deleted_count: i64,
    changes_json: String,
    memory_revision_before: i64,
    memory_revision_after: i64,
    source_cursor_ms: i64,
    created_at: String,
    created_at_ms: i64,
    reverted_at: Option<String>,
    reverted_at_ms: Option<i64>,
}

impl TryFrom<DreamRunRow> for DreamRunRecord {
    type Error = anyhow::Error;
    fn try_from(r: DreamRunRow) -> anyhow::Result<Self> {
        let changes: Vec<DreamMemoryChange> = serde_json::from_str(&r.changes_json)
            .with_context(|| format!("decode dream run {} changes", r.id))?;
        Ok(Self {
            id: r.id,
            user_id: r.user_id,
            status: r.status,
            model: r.model,
            created_count: r.created_count,
            updated_count: r.updated_count,
            deleted_count: r.deleted_count,
            changes,
            memory_revision_before: r.memory_revision_before,
            memory_revision_after: r.memory_revision_after,
            source_cursor_ms: r.source_cursor_ms,
            created_at: r.created_at,
            created_at_ms: r.created_at_ms,
            reverted_at: r.reverted_at,
            reverted_at_ms: r.reverted_at_ms,
        })
    }
}

#[derive(FromRow)]
struct PendingDreamRow {
    id: String,
    user_id: String,
    created_at: String,
    reason: String,
    source_count: i64,
}

impl From<PendingDreamRow> for PendingDreamRequest {
    fn from(r: PendingDreamRow) -> Self {
        Self {
            id: r.id,
            user_id: r.user_id,
            created_at: r.created_at,
            reason: r.reason,
            source_count: r.source_count,
        }
    }
}

/// Validated dreaming consolidation ready for transactional application.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValidatedDreamProposal {
    pub new_memories: Vec<(String, Vec<String>)>,
    pub updates: Vec<(String, String)>,
    pub deletes: Vec<String>,
}

/// Outcome of an occurrence-keyed enqueue attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Created(String),
    Duplicate,
}

fn validate_schedule_kind(
    schedule_kind: &str,
    enabled: bool,
    _interval_minutes: Option<i64>,
    _daily_hour: Option<u8>,
    _daily_minute: Option<u8>,
    run_at_ms: Option<i64>,
) -> anyhow::Result<()> {
    match schedule_kind {
        "once" => {
            let at = run_at_ms.context("a one-time schedule requires run_at_ms")?;
            if enabled {
                ensure!(
                    at > now_ms(),
                    "an enabled one-time schedule requires run_at_ms in the future"
                );
            }
        }
        "interval" | "daily" => {}
        other => anyhow::bail!("unsupported schedule kind `{other}`"),
    }
    Ok(())
}

/// Next scheduled run timestamp calculation (UTC epoch ms), coalescing missed occurrences
/// into a single future tick after `now`.
///
/// A saved offset that is the host's current one follows the host's zone
/// rules, so a daily run on the far side of a daylight saving change keeps its
/// local time. Any other offset is taken as fixed.
pub fn compute_next_run_ms(
    schedule_kind: &str,
    interval_minutes: Option<i64>,
    daily_hour: Option<u8>,
    daily_minute: Option<u8>,
    run_at_ms: Option<i64>,
    utc_offset_minutes: i32,
    now: i64,
) -> Option<i64> {
    let follows_host = !matches!(schedule_kind, "once" | "interval")
        && utc_offset_minutes == host_utc_offset_minutes(now);
    let offset_at = |at: i64| {
        if follows_host {
            host_utc_offset_minutes(at)
        } else {
            utc_offset_minutes
        }
    };
    compute_next_run_ms_with(
        schedule_kind,
        interval_minutes,
        daily_hour,
        daily_minute,
        run_at_ms,
        &offset_at,
        now,
    )
}

/// The host clock's UTC offset in minutes at `utc_ms`, by its own time zone
/// rules, daylight saving included.
pub fn host_utc_offset_minutes(utc_ms: i64) -> i32 {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(utc_ms)
        .single()
        .map_or(0, |at| at.offset().local_minus_utc() / 60)
}

/// [`compute_next_run_ms`] with the zone given as the UTC offset in minutes
/// at each UTC instant.
pub fn compute_next_run_ms_with(
    schedule_kind: &str,
    interval_minutes: Option<i64>,
    daily_hour: Option<u8>,
    daily_minute: Option<u8>,
    run_at_ms: Option<i64>,
    offset_at: &dyn Fn(i64) -> i32,
    now: i64,
) -> Option<i64> {
    match schedule_kind {
        "once" => run_at_ms.filter(|t| *t > now),
        "interval" => {
            let mins = interval_minutes.unwrap_or(60).clamp(5, 60 * 24 * 365);
            Some(now + mins * 60 * 1000)
        }
        _ => {
            // Daily at local (hour:minute).
            let hour = i64::from(daily_hour.unwrap_or(9).min(23));
            let minute = i64::from(daily_minute.unwrap_or(0).min(59));
            let local_now = now + i64::from(offset_at(now)) * 60 * 1000;
            let local_day_start = local_now.div_euclid(DAY_MS) * DAY_MS;
            let time_of_day = (hour * 60 + minute) * 60 * 1000;
            (0..3)
                .map(|day| local_to_utc_ms(local_day_start + day * DAY_MS + time_of_day, offset_at))
                .find(|candidate| *candidate > now)
        }
    }
}

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The UTC instant of a local wall time. A time that happens twice when the
/// clocks go back is its first occurrence, so a daily job runs once; a time
/// skipped when they go forward is read with the offset from before the jump
/// (02:30 becomes 03:30).
fn local_to_utc_ms(local_ms: i64, offset_at: &dyn Fn(i64) -> i32) -> i64 {
    let shift = |offset: i32| local_ms - i64::from(offset) * 60 * 1000;
    let before = offset_at(local_ms - DAY_MS);
    let after = offset_at(local_ms + DAY_MS);
    [before, after]
        .into_iter()
        .filter(|offset| offset_at(shift(*offset)) == *offset)
        .map(shift)
        .min()
        .unwrap_or_else(|| shift(before))
}

/// Whether `now` (UTC ms) falls inside the user's configured local execution window.
pub fn within_execution_window(settings: &AutomationSettings, now: i64) -> bool {
    let (Some(start), Some(end)) = (settings.window_start_hour, settings.window_end_hour) else {
        return true;
    };
    if start == end {
        return true;
    }
    let offset_ms = i64::from(settings.utc_offset_minutes) * 60 * 1000;
    let day_ms: i64 = 24 * 60 * 60 * 1000;
    let local_ms = (now + offset_ms).rem_euclid(day_ms);
    let hour = (local_ms / (60 * 60 * 1000)) as u8;
    if start < end {
        hour >= start && hour < end
    } else {
        // Overnight window, e.g. 22:00 -> 06:00.
        hour >= start || hour < end
    }
}

/// A bounded goal review. Only a committed report may trigger a webhook.
pub struct GoalReview<'a> {
    pub goal: &'a PersistentGoal,
    pub activity_id: &'a str,
    pub status: &'a str,
    pub progress: &'a str,
    pub report: Option<&'a str>,
    pub next_review_at_ms: i64,
    pub tokens: Option<i64>,
    pub elapsed_ms: i64,
    pub tool_events: &'a [ZotToolEvent],
}

impl Database {
    async fn ensure_automation_settings_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        user_id: &str,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT OR IGNORE INTO automation_settings(user_id) VALUES (?)")
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Increment the user's memory revision after any direct memory mutation so
    /// an in-flight dreaming pass will detect concurrent user edits.
    pub(crate) async fn bump_memory_revision(&self, user_id: &str) -> anyhow::Result<()> {
        let mut conn = self.pool.acquire().await?;
        Self::bump_memory_revision_in(&mut conn, user_id).await
    }

    /// The same bump, inside a caller's transaction.
    pub(crate) async fn bump_memory_revision_in(
        conn: &mut sqlx::SqliteConnection,
        user_id: &str,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT OR IGNORE INTO automation_settings(user_id) VALUES (?)")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "UPDATE automation_settings SET memory_revision = memory_revision + 1, updated_at = datetime('now') WHERE user_id = ?",
        )
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Admin access & quotas
    // -----------------------------------------------------------------------

    pub async fn agent_access_defaults(&self) -> anyhow::Result<AgentAccessDefaults> {
        let row = sqlx::query_as::<_, AccessDefaultsRow>(
            "SELECT persistent_agent_allowed, additional_agents_allowed, max_additional_agents
             FROM automation_access_defaults WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some(r) => AgentAccessDefaults {
                persistent_agent_allowed: r.persistent_agent_allowed != 0,
                additional_agents_allowed: r.additional_agents_allowed != 0,
                max_additional_agents: r.max_additional_agents.clamp(0, 100),
            },
            None => AgentAccessDefaults::default(),
        })
    }

    pub async fn save_agent_access_defaults(
        &self,
        defaults: AgentAccessDefaults,
    ) -> anyhow::Result<AgentAccessDefaults> {
        let max_additional = defaults.max_additional_agents.clamp(0, 100);
        sqlx::query(
            "INSERT INTO automation_access_defaults(id, persistent_agent_allowed, additional_agents_allowed, max_additional_agents, updated_at)
             VALUES (1, ?, ?, ?, datetime('now'))
             ON CONFLICT(id) DO UPDATE SET
               persistent_agent_allowed = excluded.persistent_agent_allowed,
               additional_agents_allowed = excluded.additional_agents_allowed,
               max_additional_agents = excluded.max_additional_agents,
               updated_at = datetime('now')",
        )
        .bind(i64::from(defaults.persistent_agent_allowed))
        .bind(i64::from(defaults.additional_agents_allowed))
        .bind(max_additional)
        .execute(&self.pool)
        .await?;
        self.agent_access_defaults().await
    }

    async fn effective_access_tx(
        tx: &mut Transaction<'_, Sqlite>,
        user_id: &str,
    ) -> anyhow::Result<EffectiveAgentAccess> {
        let is_admin: bool = sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await?
            .map(|role| role == "admin")
            .unwrap_or(user_id == ADMIN_USER_ID);

        let defaults = sqlx::query_as::<_, AccessDefaultsRow>(
            "SELECT persistent_agent_allowed, additional_agents_allowed, max_additional_agents
             FROM automation_access_defaults WHERE id = 1",
        )
        .fetch_optional(&mut **tx)
        .await?;
        let def_persistent = defaults
            .as_ref()
            .map(|r| r.persistent_agent_allowed != 0)
            .unwrap_or(false);
        let def_additional = defaults
            .as_ref()
            .map(|r| r.additional_agents_allowed != 0)
            .unwrap_or(false);
        let def_max = defaults
            .as_ref()
            .map(|r| r.max_additional_agents.clamp(0, 100))
            .unwrap_or(3);

        let ov = sqlx::query_as::<_, UserAccessRow>(
            "SELECT user_id, persistent_agent_allowed, additional_agents_allowed, max_additional_agents
             FROM automation_user_access WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?;

        let persistent_allowed = if is_admin {
            ov.as_ref()
                .and_then(|o| o.persistent_agent_allowed)
                .map(|v| v != 0)
                .unwrap_or(true)
        } else {
            ov.as_ref()
                .and_then(|o| o.persistent_agent_allowed)
                .map(|v| v != 0)
                .unwrap_or(def_persistent)
        };

        let additional_allowed = persistent_allowed
            && if is_admin {
                ov.as_ref()
                    .and_then(|o| o.additional_agents_allowed)
                    .map(|v| v != 0)
                    .unwrap_or(true)
            } else {
                ov.as_ref()
                    .and_then(|o| o.additional_agents_allowed)
                    .map(|v| v != 0)
                    .unwrap_or(def_additional)
            };

        let max_additional = if additional_allowed {
            ov.as_ref()
                .and_then(|o| o.max_additional_agents)
                .unwrap_or(def_max)
                .clamp(0, 100)
        } else {
            0
        };

        let primary_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM persistent_agents WHERE user_id = ? AND is_primary = 1 AND status != 'retired'",
        )
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;

        // Both active and paused additional agents occupy a slot; retired agents release their slot.
        let occupied_additional: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM persistent_agents WHERE user_id = ? AND is_primary = 0 AND status != 'retired'",
        )
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;

        let over_quota = occupied_additional > max_additional;
        let available = (max_additional - occupied_additional).max(0);
        let reason = if !persistent_allowed {
            Some(
                "An administrator has not enabled Zot persistent agents for this account."
                    .to_owned(),
            )
        } else if over_quota {
            Some("This account is over its additional-agent quota. Retire an agent before creating or restoring another.".to_owned())
        } else if !additional_allowed {
            Some("Additional named agents are disabled by host policy.".to_owned())
        } else {
            None
        };

        Ok(EffectiveAgentAccess {
            persistent_agent_allowed: persistent_allowed,
            additional_agents_allowed: additional_allowed,
            max_additional_agents: max_additional,
            primary_agent_exists: primary_exists > 0,
            active_additional_agents: occupied_additional,
            available_additional_slots: available,
            over_quota,
            reason,
        })
    }

    pub async fn effective_agent_access(
        &self,
        user_id: &str,
    ) -> anyhow::Result<EffectiveAgentAccess> {
        let mut tx = self.pool.begin().await?;
        let access = Self::effective_access_tx(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(access)
    }

    pub async fn admin_access_summary(&self) -> anyhow::Result<AdminAccessSummary> {
        let defaults = self.agent_access_defaults().await?;
        let users = self.list_users().await?;
        let mut rows = Vec::with_capacity(users.len());
        for user in users {
            let ov = sqlx::query_as::<_, UserAccessRow>(
                "SELECT user_id, persistent_agent_allowed, additional_agents_allowed, max_additional_agents
                 FROM automation_user_access WHERE user_id = ?",
            )
            .bind(&user.id)
            .fetch_optional(&self.pool)
            .await?;
            let override_policy = match ov {
                Some(r) => UserAgentAccessOverride {
                    user_id: r.user_id,
                    persistent_agent_allowed: r.persistent_agent_allowed.map(|v| v != 0),
                    additional_agents_allowed: r.additional_agents_allowed.map(|v| v != 0),
                    max_additional_agents: r.max_additional_agents,
                },
                None => UserAgentAccessOverride {
                    user_id: user.id.clone(),
                    persistent_agent_allowed: None,
                    additional_agents_allowed: None,
                    max_additional_agents: None,
                },
            };
            let effective = self.effective_agent_access(&user.id).await?;
            let usage = self.automation_usage_today(&user.id).await?;
            let is_admin = user.is_admin();
            rows.push(AdminUserAccessRow {
                user_id: user.id,
                user_name: user.name,
                is_admin,
                override_policy,
                effective,
                runs_today: usage.runs_today,
            });
        }
        Ok(AdminAccessSummary {
            defaults,
            users: rows,
        })
    }

    /// Updates one user's admin access/quota override transactionally.
    ///
    /// - Revoking `persistent_agent_allowed` pauses all of the user's agents and
    ///   returns `revoked = true` so the caller can cancel any live runs.
    /// - Lowering `max_additional_agents` below active additional agents pauses
    ///   agents not in `keep_agent_ids` without deleting their history.
    pub async fn update_user_agent_access(
        &self,
        user_id: &str,
        req: UpdateUserAccessRequest,
    ) -> anyhow::Result<(EffectiveAgentAccess, bool)> {
        let mut tx = self.pool.begin().await?;
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
        ensure!(exists == 1, "user {user_id} not found");

        let max_clamped = req.max_additional_agents.map(|v| v.clamp(0, 100));
        sqlx::query(
            "INSERT INTO automation_user_access
             (user_id, persistent_agent_allowed, additional_agents_allowed, max_additional_agents, updated_at)
             VALUES (?, ?, ?, ?, datetime('now'))
             ON CONFLICT(user_id) DO UPDATE SET
               persistent_agent_allowed = excluded.persistent_agent_allowed,
               additional_agents_allowed = excluded.additional_agents_allowed,
               max_additional_agents = excluded.max_additional_agents,
               updated_at = datetime('now')",
        )
        .bind(user_id)
        .bind(req.persistent_agent_allowed.map(i64::from))
        .bind(req.additional_agents_allowed.map(i64::from))
        .bind(max_clamped)
        .execute(&mut *tx)
        .await?;

        let access = Self::effective_access_tx(&mut tx, user_id).await?;
        let mut revoked = false;
        if !access.persistent_agent_allowed {
            revoked = true;
            sqlx::query(
                "UPDATE persistent_agents SET status = 'paused', updated_at = datetime('now')
                 WHERE user_id = ? AND status = 'active'",
            )
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE automation_tasks SET status = 'cancelled', finished_at_ms = ?
                 WHERE user_id = ? AND status IN ('queued', 'running')",
            )
            .bind(now_ms())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        } else if access.over_quota {
            // Pause excess active additional agents, keeping the admin's chosen IDs first.
            let active_additional: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM persistent_agents
                 WHERE user_id = ? AND is_primary = 0 AND status = 'active'
                 ORDER BY created_at ASC",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await?;
            let cap = access.max_additional_agents.max(0) as usize;
            if active_additional.len() > cap {
                let mut kept = 0usize;
                for id in &active_additional {
                    let chosen = req.keep_agent_ids.iter().any(|k| k == id);
                    if chosen && kept < cap {
                        kept += 1;
                    }
                }
                for id in &active_additional {
                    let chosen = req.keep_agent_ids.iter().any(|k| k == id);
                    if chosen {
                        continue;
                    }
                    if kept < cap {
                        kept += 1;
                    } else {
                        sqlx::query(
                            "UPDATE persistent_agents SET status = 'paused', updated_at = datetime('now')
                             WHERE id = ? AND user_id = ?",
                        )
                        .bind(id)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
            }
        }

        let updated = Self::effective_access_tx(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok((updated, revoked))
    }

    // -----------------------------------------------------------------------
    // User automation settings, pause, resume, stop
    // -----------------------------------------------------------------------

    pub async fn automation_settings(&self, user_id: &str) -> anyhow::Result<AutomationSettings> {
        let row = sqlx::query_as::<_, SettingsRow>(
            "SELECT enabled, paused, stopped_at, persistent_agent_enabled, dream_model,
                    timezone, utc_offset_minutes, window_start_hour, window_end_hour,
                    idle_only, require_ac_power, min_free_memory_mb, max_background_memory_mb,
                    max_cpu_load_percent, model_selection_policy, fallback_model,
                    notify_webhook_url, max_concurrent_runs, max_run_seconds,
                    max_daily_runs, max_daily_tokens, onboarding_completed, memory_revision,
                    dream_source_cursor_ms, dream_last_attempt_ms, dream_last_success_ms
             FROM automation_settings WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into).unwrap_or_default())
    }

    pub async fn update_automation_settings(
        &self,
        user_id: &str,
        patch: UpdateAutomationSettings,
    ) -> anyhow::Result<AutomationSettings> {
        let mut current = self.automation_settings(user_id).await?;
        let previous_offset = current.utc_offset_minutes;
        if let Some(enabled) = patch.enabled {
            current.enabled = enabled;
            if enabled {
                // Explicitly re-enabling clears a prior emergency stop.
                current.stopped_at = None;
            }
        }
        if let Some(paused) = patch.paused {
            current.paused = paused;
        }
        if let Some(persistent) = patch.persistent_agent_enabled {
            if persistent {
                let access = self.effective_agent_access(user_id).await?;
                ensure!(
                    access.persistent_agent_allowed,
                    "Persistent agent access is not enabled for this user."
                );
            }
            current.persistent_agent_enabled = persistent;
        }
        if let Some(dream_model) = patch.dream_model {
            current.dream_model = dream_model.and_then(|s| {
                let t = s.trim().to_owned();
                (!t.is_empty()).then_some(t)
            });
        }
        if let Some(tz) = patch.timezone {
            let trimmed = tz.trim();
            if !trimmed.is_empty() && trimmed.len() <= 64 {
                current.timezone = trimmed.to_owned();
            }
        }
        if let Some(offset) = patch.utc_offset_minutes {
            current.utc_offset_minutes = offset.clamp(-720, 840);
        }
        if let Some(start) = patch.window_start_hour {
            current.window_start_hour = start.map(|h| h.min(23));
        }
        if let Some(end) = patch.window_end_hour {
            current.window_end_hour = end.map(|h| h.min(23));
        }
        if let Some(idle_only) = patch.idle_only {
            current.idle_only = idle_only;
        }
        if let Some(ac) = patch.require_ac_power {
            current.require_ac_power = ac;
        }
        if let Some(min_mem) = patch.min_free_memory_mb {
            current.min_free_memory_mb = min_mem.map(|m| m.clamp(256, 1_048_576));
        }
        if let Some(max_mem) = patch.max_background_memory_mb {
            current.max_background_memory_mb = max_mem.map(|m| m.clamp(512, 1_048_576));
        }
        if let Some(max_cpu) = patch.max_cpu_load_percent {
            current.max_cpu_load_percent = max_cpu.map(|p| p.clamp(10, 400));
        }
        if let Some(policy) = patch.model_selection_policy {
            match policy.as_str() {
                "configured_only" | "prefer_loaded" | "auto_fit_fallback" => {
                    current.model_selection_policy = policy;
                }
                other => anyhow::bail!(
                    "Unsupported model_selection_policy '{other}' (expected configured_only, prefer_loaded, or auto_fit_fallback)"
                ),
            }
        }
        if let Some(fallback) = patch.fallback_model {
            current.fallback_model = fallback.and_then(|s| {
                let t = s.trim().to_owned();
                (!t.is_empty()).then_some(t)
            });
        }
        if let Some(webhook) = patch.notify_webhook_url {
            current.notify_webhook_url = match webhook {
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        ensure!(
                            trimmed.len() <= 2048
                                && (trimmed.starts_with("http://")
                                    || trimmed.starts_with("https://")),
                            "notify_webhook_url must be a valid http:// or https:// URL"
                        );
                        Some(trimmed.to_owned())
                    }
                }
                None => None,
            };
        }
        if let Some(conc) = patch.max_concurrent_runs {
            current.max_concurrent_runs = conc.clamp(1, 4);
        }
        if let Some(secs) = patch.max_run_seconds {
            current.max_run_seconds = secs.clamp(15, 3600);
        }
        if let Some(daily) = patch.max_daily_runs {
            current.max_daily_runs = daily.clamp(1, 500);
        }
        if let Some(tokens) = patch.max_daily_tokens {
            current.max_daily_tokens = tokens.map(|t| t.clamp(1000, 50_000_000));
        }
        if let Some(done) = patch.onboarding_completed {
            current.onboarding_completed = done;
        }

        let mut tx = self.pool.begin().await?;
        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;
        sqlx::query(
            "UPDATE automation_settings SET
               enabled = ?, paused = ?, stopped_at = ?, persistent_agent_enabled = ?,
               dream_model = ?, timezone = ?, utc_offset_minutes = ?,
               window_start_hour = ?, window_end_hour = ?, idle_only = ?,
               require_ac_power = ?, min_free_memory_mb = ?, max_background_memory_mb = ?,
               max_cpu_load_percent = ?, model_selection_policy = ?, fallback_model = ?,
               notify_webhook_url = ?, max_concurrent_runs = ?, max_run_seconds = ?,
               max_daily_runs = ?, max_daily_tokens = ?, onboarding_completed = ?,
               updated_at = datetime('now')
             WHERE user_id = ?",
        )
        .bind(i64::from(current.enabled))
        .bind(i64::from(current.paused))
        .bind(&current.stopped_at)
        .bind(i64::from(current.persistent_agent_enabled))
        .bind(&current.dream_model)
        .bind(&current.timezone)
        .bind(i64::from(current.utc_offset_minutes))
        .bind(current.window_start_hour.map(i64::from))
        .bind(current.window_end_hour.map(i64::from))
        .bind(i64::from(current.idle_only))
        .bind(i64::from(current.require_ac_power))
        .bind(current.min_free_memory_mb)
        .bind(current.max_background_memory_mb)
        .bind(current.max_cpu_load_percent)
        .bind(&current.model_selection_policy)
        .bind(&current.fallback_model)
        .bind(&current.notify_webhook_url)
        .bind(current.max_concurrent_runs)
        .bind(current.max_run_seconds)
        .bind(current.max_daily_runs)
        .bind(current.max_daily_tokens)
        .bind(i64::from(current.onboarding_completed))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        // A daily job's next run was worked out from the old offset, so it
        // would fire at the old local time until it had run once.
        if current.utc_offset_minutes != previous_offset {
            let now = now_ms();
            let daily: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
                "SELECT id, daily_hour, daily_minute FROM scheduled_jobs
                 WHERE user_id = ? AND enabled = 1 AND schedule_kind = 'daily'",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await?;
            for (id, hour, minute) in daily {
                let hour = hour.and_then(|h| u8::try_from(h).ok());
                let minute = minute.and_then(|m| u8::try_from(m).ok());
                let next = compute_next_run_ms(
                    "daily",
                    None,
                    hour,
                    minute,
                    None,
                    current.utc_offset_minutes,
                    now,
                );
                sqlx::query(
                    "UPDATE scheduled_jobs SET next_run_at_ms = ?, updated_at = datetime('now')
                     WHERE id = ? AND user_id = ?",
                )
                .bind(next)
                .bind(&id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            }
        }

        // Provision primary personal agent (Zot) automatically when the user enables it.
        if current.persistent_agent_enabled {
            let primary_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM persistent_agents
                 WHERE user_id = ? AND is_primary = 1 AND status != 'retired'",
            )
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
            if primary_count == 0 {
                let id = Uuid::new_v4().to_string();
                let default_tools_json = serde_json::to_string(&default_zot_tools())?;
                sqlx::query(
                    "INSERT INTO persistent_agents
                     (id, user_id, name, is_primary, role_description, instructions, status, use_shared_memory, allowed_tools_json)
                     VALUES (?, ?, ?, 1, ?, ?, 'active', 1, ?)",
                )
                .bind(id)
                .bind(user_id)
                .bind(PRIMARY_AGENT_DEFAULT_NAME)
                .bind("Your primary personal persistent agent.")
                .bind("Follow assigned responsibilities carefully, report substantive progress concisely, and stay quiet when nothing has changed.")
                .bind(&default_tools_json)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        self.automation_settings(user_id).await
    }

    pub async fn pause_automations(&self, user_id: &str) -> anyhow::Result<AutomationSettings> {
        let mut tx = self.pool.begin().await?;
        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;
        sqlx::query(
            "UPDATE automation_settings SET paused = 1, updated_at = datetime('now') WHERE user_id = ?",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.automation_settings(user_id).await
    }

    pub async fn resume_automations(&self, user_id: &str) -> anyhow::Result<AutomationSettings> {
        let mut tx = self.pool.begin().await?;
        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;
        sqlx::query(
            "UPDATE automation_settings SET enabled = 1, paused = 0, stopped_at = NULL, updated_at = datetime('now') WHERE user_id = ?",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.automation_settings(user_id).await
    }

    /// Emergency stop: halts future dispatch, marks all queued/running tasks cancelled,
    /// clears pending dream requests, and requires explicit re-enablement.
    pub async fn stop_all_automations(&self, user_id: &str) -> anyhow::Result<AutomationSettings> {
        let mut tx = self.pool.begin().await?;
        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;
        sqlx::query(
            "UPDATE automation_settings SET enabled = 0, paused = 1, stopped_at = datetime('now'), updated_at = datetime('now') WHERE user_id = ?",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE automation_tasks SET status = 'cancelled', finished_at_ms = ?
             WHERE user_id = ? AND status IN ('queued', 'running')",
        )
        .bind(now_ms())
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE automation_activity SET status = 'cancelled', finished_at = datetime('now')
             WHERE user_id = ? AND status IN ('queued', 'running')",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM dream_pending_requests WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.automation_settings(user_id).await
    }

    // -----------------------------------------------------------------------
    // Persistent agents (Zot + named project agents)
    // -----------------------------------------------------------------------

    pub async fn list_persistent_agents(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<PersistentAgent>> {
        let rows = sqlx::query_as::<_, AgentRow>(
            "SELECT id, user_id, name, is_primary, role_description, instructions, model, status,
                    use_shared_memory, allowed_tools_json, created_at, updated_at
             FROM persistent_agents WHERE user_id = ?
             ORDER BY is_primary DESC, CASE status WHEN 'active' THEN 0 WHEN 'paused' THEN 1 ELSE 2 END, created_at ASC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub async fn get_persistent_agent(
        &self,
        user_id: &str,
        agent_id: &str,
    ) -> anyhow::Result<PersistentAgent> {
        let row = sqlx::query_as::<_, AgentRow>(
            "SELECT id, user_id, name, is_primary, role_description, instructions, model, status,
                    use_shared_memory, allowed_tools_json, created_at, updated_at
             FROM persistent_agents WHERE id = ? AND user_id = ?",
        )
        .bind(agent_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .with_context(|| format!("persistent agent {agent_id} not found"))?;
        row.try_into()
    }

    /// Creates a primary or additional persistent agent, enforcing access and quota
    /// transactionally inside `BEGIN IMMEDIATE` so concurrent clients cannot exceed limits.
    pub async fn create_persistent_agent(
        &self,
        user_id: &str,
        input: CreatePersistentAgent,
    ) -> anyhow::Result<PersistentAgent> {
        let name = input.name.trim().to_owned();
        ensure!(!name.is_empty(), "agent name must not be empty");
        ensure!(name.chars().count() <= 80, "agent name is too long");

        let mut tx = self.pool.begin().await?;
        let access = Self::effective_access_tx(&mut tx, user_id).await?;
        ensure!(
            access.persistent_agent_allowed,
            "Persistent agents are not enabled for this account."
        );

        if input.is_primary {
            ensure!(
                !access.primary_agent_exists,
                "Primary personal agent already exists for this user."
            );
        } else {
            ensure!(
                access.additional_agents_allowed,
                "Creating additional named agents is disabled by host policy."
            );
            ensure!(
                !access.over_quota && access.available_additional_slots > 0,
                "Additional agent quota reached ({} / {}). Retire an agent before creating another.",
                access.active_additional_agents,
                access.max_additional_agents
            );
        }

        let id = Uuid::new_v4().to_string();
        let tools_json = serde_json::to_string(&input.allowed_tools)?;
        let model = input.model.and_then(|m| {
            let t = m.trim().to_owned();
            (!t.is_empty()).then_some(t)
        });
        sqlx::query(
            "INSERT INTO persistent_agents
             (id, user_id, name, is_primary, role_description, instructions, model, status, use_shared_memory, allowed_tools_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)",
        )
        .bind(&id)
        .bind(user_id)
        .bind(&name)
        .bind(i64::from(input.is_primary))
        .bind(input.role_description.trim())
        .bind(input.instructions.trim())
        .bind(&model)
        .bind(i64::from(input.use_shared_memory))
        .bind(tools_json)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.get_persistent_agent(user_id, &id).await
    }

    pub async fn update_persistent_agent(
        &self,
        user_id: &str,
        agent_id: &str,
        patch: UpdatePersistentAgent,
    ) -> anyhow::Result<PersistentAgent> {
        let mut agent = self.get_persistent_agent(user_id, agent_id).await?;
        if let Some(name) = patch.name {
            let trimmed = name.trim();
            ensure!(!trimmed.is_empty(), "agent name must not be empty");
            ensure!(trimmed.chars().count() <= 80, "agent name is too long");
            agent.name = trimmed.to_owned();
        }
        if let Some(role) = patch.role_description {
            agent.role_description = role.trim().to_owned();
        }
        if let Some(instructions) = patch.instructions {
            agent.instructions = instructions.trim().to_owned();
        }
        if let Some(model) = patch.model {
            agent.model = model.and_then(|m| {
                let t = m.trim().to_owned();
                (!t.is_empty()).then_some(t)
            });
        }
        if let Some(shared) = patch.use_shared_memory {
            agent.use_shared_memory = shared;
        }
        if let Some(tools) = patch.allowed_tools {
            agent.allowed_tools = tools;
        }
        let tools_json = serde_json::to_string(&agent.allowed_tools)?;
        sqlx::query(
            "UPDATE persistent_agents SET
               name = ?, role_description = ?, instructions = ?, model = ?,
               use_shared_memory = ?, allowed_tools_json = ?, updated_at = datetime('now')
             WHERE id = ? AND user_id = ?",
        )
        .bind(&agent.name)
        .bind(&agent.role_description)
        .bind(&agent.instructions)
        .bind(&agent.model)
        .bind(i64::from(agent.use_shared_memory))
        .bind(tools_json)
        .bind(agent_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        self.get_persistent_agent(user_id, agent_id).await
    }

    /// Transitions an agent between `active`, `paused`, and `retired`.
    /// Restoring a retired agent enforces quota transactionally.
    pub async fn set_persistent_agent_status(
        &self,
        user_id: &str,
        agent_id: &str,
        next_status: &str,
    ) -> anyhow::Result<PersistentAgent> {
        ensure!(
            matches!(next_status, "active" | "paused" | "retired"),
            "invalid agent status {next_status}"
        );
        let mut tx = self.pool.begin().await?;
        let current = sqlx::query_as::<_, AgentRow>(
            "SELECT id, user_id, name, is_primary, role_description, instructions, model, status,
                    use_shared_memory, allowed_tools_json, created_at, updated_at
             FROM persistent_agents WHERE id = ? AND user_id = ?",
        )
        .bind(agent_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .with_context(|| format!("persistent agent {agent_id} not found"))?;
        let agent: PersistentAgent = current.try_into()?;

        if next_status == "active" || (agent.status == "retired" && next_status != "retired") {
            let access = Self::effective_access_tx(&mut tx, user_id).await?;
            ensure!(
                access.persistent_agent_allowed,
                "Persistent agents are not enabled for this account."
            );
            if agent.status == "retired" {
                if agent.is_primary {
                    ensure!(
                        !access.primary_agent_exists,
                        "Another primary agent is already active."
                    );
                } else {
                    ensure!(
                        access.additional_agents_allowed
                            && !access.over_quota
                            && access.available_additional_slots > 0,
                        "Cannot restore agent: additional-agent quota reached."
                    );
                }
            } else if next_status == "active" && !agent.is_primary && access.over_quota {
                bail!("Cannot resume agent while account is over its additional-agent quota.");
            }
        }

        sqlx::query(
            "UPDATE persistent_agents SET status = ?, updated_at = datetime('now')
             WHERE id = ? AND user_id = ?",
        )
        .bind(next_status)
        .bind(agent_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.get_persistent_agent(user_id, agent_id).await
    }

    // -----------------------------------------------------------------------
    // Goals & steering
    // -----------------------------------------------------------------------

    pub async fn list_persistent_goals(
        &self,
        user_id: &str,
        agent_id: Option<&str>,
    ) -> anyhow::Result<Vec<PersistentGoal>> {
        let rows = if let Some(agent_id) = agent_id {
            sqlx::query_as::<_, GoalRow>(
                "SELECT id, agent_id, user_id, title, instructions, success_criteria, status,
                        cadence_minutes, next_review_at_ms, last_review_at_ms, progress_summary,
                        steering_note, revision, created_at, updated_at
                 FROM persistent_goals WHERE user_id = ? AND agent_id = ?
                 ORDER BY CASE status WHEN 'needs_input' THEN 0 WHEN 'active' THEN 1 WHEN 'paused' THEN 2 ELSE 3 END, created_at ASC, rowid ASC",
            )
            .bind(user_id)
            .bind(agent_id)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as::<_, GoalRow>(
                "SELECT id, agent_id, user_id, title, instructions, success_criteria, status,
                        cadence_minutes, next_review_at_ms, last_review_at_ms, progress_summary,
                        steering_note, revision, created_at, updated_at
                 FROM persistent_goals WHERE user_id = ?
                 ORDER BY CASE status WHEN 'needs_input' THEN 0 WHEN 'active' THEN 1 WHEN 'paused' THEN 2 ELSE 3 END, created_at ASC, rowid ASC",
            )
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn get_persistent_goal(
        &self,
        user_id: &str,
        goal_id: &str,
    ) -> anyhow::Result<PersistentGoal> {
        let row = sqlx::query_as::<_, GoalRow>(
            "SELECT id, agent_id, user_id, title, instructions, success_criteria, status,
                    cadence_minutes, next_review_at_ms, last_review_at_ms, progress_summary,
                    steering_note, revision, created_at, updated_at
             FROM persistent_goals WHERE id = ? AND user_id = ?",
        )
        .bind(goal_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .with_context(|| format!("goal {goal_id} not found"))?;
        Ok(row.into())
    }

    pub async fn create_persistent_goal(
        &self,
        user_id: &str,
        agent_id: &str,
        input: CreatePersistentGoal,
    ) -> anyhow::Result<PersistentGoal> {
        let _ = self.get_persistent_agent(user_id, agent_id).await?;
        let title = input.title.trim().to_owned();
        ensure!(!title.is_empty(), "goal title must not be empty");
        ensure!(title.chars().count() <= 140, "goal title is too long");
        let cadence = input.cadence_minutes.clamp(5, 60 * 24 * 84);
        let id = Uuid::new_v4().to_string();
        // Schedule the first check promptly (~15s) instead of waiting a full cadence
        // interval before the Zot ever looks at a newly assigned task.
        let next_review = now_ms() + 15_000;
        sqlx::query(
            "INSERT INTO persistent_goals
             (id, agent_id, user_id, title, instructions, success_criteria, status, cadence_minutes, next_review_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, 'active', ?, ?)",
        )
        .bind(&id)
        .bind(agent_id)
        .bind(user_id)
        .bind(&title)
        .bind(input.instructions.trim())
        .bind(input.success_criteria.trim())
        .bind(cadence)
        .bind(next_review)
        .execute(&self.pool)
        .await?;
        self.get_persistent_goal(user_id, &id).await
    }

    pub async fn update_persistent_goal(
        &self,
        user_id: &str,
        goal_id: &str,
        patch: UpdatePersistentGoal,
    ) -> anyhow::Result<PersistentGoal> {
        let mut goal = self.get_persistent_goal(user_id, goal_id).await?;
        if let Some(title) = patch.title {
            let trimmed = title.trim();
            ensure!(!trimmed.is_empty(), "goal title must not be empty");
            goal.title = trimmed.to_owned();
        }
        if let Some(instructions) = patch.instructions {
            goal.instructions = instructions.trim().to_owned();
        }
        if let Some(criteria) = patch.success_criteria {
            goal.success_criteria = criteria.trim().to_owned();
        }
        let prev_status = goal.status.clone();
        if let Some(status) = patch.status {
            ensure!(
                matches!(
                    status.as_str(),
                    "active" | "paused" | "completed" | "needs_input"
                ),
                "invalid goal status {status}"
            );
            goal.status = status;
        }
        if let Some(cadence) = patch.cadence_minutes {
            goal.cadence_minutes = cadence.clamp(5, 60 * 24 * 84);
            goal.next_review_at_ms = Some(now_ms() + goal.cadence_minutes * 60 * 1000);
        } else if prev_status == "needs_input" && goal.status == "active" {
            // Resuming a goal that was waiting for input should trigger a prompt review.
            goal.next_review_at_ms = Some(now_ms() + 5_000);
        }
        sqlx::query(
            "UPDATE persistent_goals SET
               title = ?, instructions = ?, success_criteria = ?, status = ?,
               cadence_minutes = ?, next_review_at_ms = ?, revision = revision + 1,
               updated_at = datetime('now')
             WHERE id = ? AND user_id = ?",
        )
        .bind(&goal.title)
        .bind(&goal.instructions)
        .bind(&goal.success_criteria)
        .bind(&goal.status)
        .bind(goal.cadence_minutes)
        .bind(goal.next_review_at_ms)
        .bind(goal_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        self.get_persistent_goal(user_id, goal_id).await
    }

    /// Records a user steering instruction on a goal and bumps its revision so any
    /// in-flight worker cannot overwrite the newer instruction.
    pub async fn steer_persistent_goal(
        &self,
        user_id: &str,
        goal_id: &str,
        note: &str,
    ) -> anyhow::Result<PersistentGoal> {
        let note = note.trim();
        ensure!(!note.is_empty(), "steering note must not be empty");
        let updated = sqlx::query(
            "UPDATE persistent_goals SET
               steering_note = ?,
               status = CASE WHEN status = 'needs_input' THEN 'active' ELSE status END,
               next_review_at_ms = ?,
               revision = revision + 1,
               updated_at = datetime('now')
             WHERE id = ? AND user_id = ?",
        )
        .bind(note)
        .bind(now_ms())
        .bind(goal_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        ensure!(updated.rows_affected() == 1, "goal {goal_id} not found");
        self.get_persistent_goal(user_id, goal_id).await
    }

    /// Reserve this occurrence and leave a future check scheduled even if the
    /// worker exits before it can commit a result. Never consume steering here.
    pub async fn claim_due_goal(
        &self,
        user_id: &str,
        goal: &PersistentGoal,
        now: i64,
        max_run_seconds: i64,
    ) -> anyhow::Result<bool> {
        let delay = (goal.cadence_minutes * 60).max(max_run_seconds + 60);
        let result = sqlx::query(
            "UPDATE persistent_goals SET next_review_at_ms = ?, revision = revision + 1
             WHERE user_id = ? AND id = ? AND revision = ?
               AND status = 'active' AND next_review_at_ms <= ?",
        )
        .bind(now + delay * 1000)
        .bind(user_id)
        .bind(&goal.id)
        .bind(goal.revision)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Commit the new goal revision, its activity and any unread message together.
    /// A superseded review can only close its own activity.
    pub async fn finish_goal_review(
        &self,
        review: GoalReview<'_>,
    ) -> anyhow::Result<AutomationActivity> {
        let goal = review.goal;
        let mut tx = self.pool.begin().await?;
        let applied = sqlx::query(
            "UPDATE persistent_goals SET
               status = ?, progress_summary = ?, steering_note = NULL,
               last_review_at_ms = ?, next_review_at_ms = ?,
               revision = revision + 1, updated_at = datetime('now')
             WHERE id = ? AND user_id = ? AND agent_id = ? AND revision = ?",
        )
        .bind(review.status)
        .bind(review.progress)
        .bind(now_ms())
        .bind(review.next_review_at_ms)
        .bind(&goal.id)
        .bind(&goal.user_id)
        .bind(&goal.agent_id)
        .bind(goal.revision)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;

        let report = review.report.filter(|_| applied);
        let (status, summary) = if !applied {
            ("cancelled", "Task changed during review.")
        } else if review.status == "needs_input" {
            ("awaiting_approval", review.progress)
        } else if report.is_some() || review.status == "completed" {
            ("completed", review.progress)
        } else {
            ("no_change", "No new findings.")
        };
        let activity = sqlx::query_as::<_, ActivityRow>(
            "UPDATE automation_activity SET
               status = ?, summary = ?, detail = ?, tokens_used = ?, elapsed_ms = ?,
               finished_at = datetime('now')
             WHERE id = ? AND user_id = ? AND goal_id = ? AND agent_id = ?
               AND kind = 'zot_goal' AND status = 'running'
             RETURNING id, user_id, agent_id, goal_id, job_id, kind, title, status, summary,
                       detail, model, tokens_used, elapsed_ms, created_at, created_at_ms,
                       finished_at,
                       CASE WHEN finished_at IS NOT NULL
                            THEN CAST(strftime('%s', finished_at) AS INTEGER) * 1000
                            ELSE NULL END AS finished_at_ms",
        )
        .bind(status)
        .bind(summary)
        .bind(report)
        .bind(review.tokens)
        .bind(review.elapsed_ms)
        .bind(review.activity_id)
        .bind(&goal.user_id)
        .bind(&goal.id)
        .bind(&goal.agent_id)
        .fetch_one(&mut *tx)
        .await?;
        if let Some(body) = report {
            let kind = if review.status == "needs_input" {
                "needs_input"
            } else {
                "proactive"
            };
            Self::insert_zot_message(
                &mut *tx,
                &goal.user_id,
                &goal.agent_id,
                "assistant",
                kind,
                &format!("**{}**\n\n{}", goal.title, body),
                Some(&goal.id),
                Some(review.activity_id),
                review.tool_events,
                activity.model.as_deref(),
                false,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(activity.into())
    }

    pub async fn delete_persistent_goal(
        &self,
        user_id: &str,
        goal_id: &str,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM persistent_goals WHERE id = ? AND user_id = ?")
            .bind(goal_id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // -----------------------------------------------------------------------
    // Scheduled jobs
    // -----------------------------------------------------------------------

    pub async fn list_scheduled_jobs(&self, user_id: &str) -> anyhow::Result<Vec<ScheduledJob>> {
        let rows = sqlx::query_as::<_, JobRow>(
            "SELECT id, user_id, agent_id, name, kind, prompt, model, allowed_tools_json,
                    schedule_kind, interval_minutes, daily_hour, daily_minute, run_at_ms,
                    next_run_at_ms, missed_policy, enabled, last_run_at_ms, last_status,
                    last_result, defer_reason, revision, created_at, updated_at
             FROM scheduled_jobs WHERE user_id = ? ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub async fn get_scheduled_job(
        &self,
        user_id: &str,
        job_id: &str,
    ) -> anyhow::Result<ScheduledJob> {
        let row = sqlx::query_as::<_, JobRow>(
            "SELECT id, user_id, agent_id, name, kind, prompt, model, allowed_tools_json,
                    schedule_kind, interval_minutes, daily_hour, daily_minute, run_at_ms,
                    next_run_at_ms, missed_policy, enabled, last_run_at_ms, last_status,
                    last_result, defer_reason, revision, created_at, updated_at
             FROM scheduled_jobs WHERE id = ? AND user_id = ?",
        )
        .bind(job_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .with_context(|| format!("scheduled job {job_id} not found"))?;
        row.try_into()
    }

    pub async fn create_scheduled_job(
        &self,
        user_id: &str,
        input: CreateScheduledJob,
    ) -> anyhow::Result<ScheduledJob> {
        let name = input.name.trim().to_owned();
        ensure!(!name.is_empty(), "job name must not be empty");
        ensure!(
            matches!(input.kind.as_str(), "agent_prompt" | "dreaming"),
            "unsupported job kind"
        );
        ensure!(
            matches!(input.schedule_kind.as_str(), "interval" | "daily" | "once"),
            "unsupported schedule kind"
        );
        ensure!(
            matches!(input.missed_policy.as_str(), "coalesce" | "skip"),
            "unsupported missed policy"
        );
        validate_schedule_kind(
            &input.schedule_kind,
            input.enabled,
            input.interval_minutes,
            input.daily_hour,
            input.daily_minute,
            input.run_at_ms,
        )?;
        if let Some(ref agent_id) = input.agent_id {
            let _ = self.get_persistent_agent(user_id, agent_id).await?;
        }
        let settings = self.automation_settings(user_id).await?;
        let next_run = if input.enabled {
            compute_next_run_ms(
                &input.schedule_kind,
                input.interval_minutes,
                input.daily_hour,
                input.daily_minute,
                input.run_at_ms,
                settings.utc_offset_minutes,
                now_ms(),
            )
        } else {
            None
        };
        let id = Uuid::new_v4().to_string();
        let tools_json = serde_json::to_string(&input.allowed_tools)?;
        let model = input.model.and_then(|m| {
            let t = m.trim().to_owned();
            (!t.is_empty()).then_some(t)
        });
        sqlx::query(
            "INSERT INTO scheduled_jobs
             (id, user_id, agent_id, name, kind, prompt, model, allowed_tools_json,
              schedule_kind, interval_minutes, daily_hour, daily_minute, run_at_ms,
              next_run_at_ms, missed_policy, enabled)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(user_id)
        .bind(&input.agent_id)
        .bind(&name)
        .bind(&input.kind)
        .bind(input.prompt.trim())
        .bind(&model)
        .bind(tools_json)
        .bind(&input.schedule_kind)
        .bind(input.interval_minutes.map(|m| m.clamp(5, 60 * 24 * 365)))
        .bind(input.daily_hour.map(|h| i64::from(h.min(23))))
        .bind(input.daily_minute.map(|m| i64::from(m.min(59))))
        .bind(input.run_at_ms)
        .bind(next_run)
        .bind(&input.missed_policy)
        .bind(i64::from(input.enabled))
        .execute(&self.pool)
        .await?;
        self.get_scheduled_job(user_id, &id).await
    }

    pub async fn update_scheduled_job(
        &self,
        user_id: &str,
        job_id: &str,
        patch: UpdateScheduledJob,
    ) -> anyhow::Result<ScheduledJob> {
        let mut job = self.get_scheduled_job(user_id, job_id).await?;
        if let Some(name) = patch.name {
            let trimmed = name.trim();
            ensure!(!trimmed.is_empty(), "job name must not be empty");
            job.name = trimmed.to_owned();
        }
        if let Some(agent_id) = patch.agent_id {
            if let Some(ref id) = agent_id {
                let _ = self.get_persistent_agent(user_id, id).await?;
            }
            job.agent_id = agent_id;
        }
        if let Some(prompt) = patch.prompt {
            job.prompt = prompt.trim().to_owned();
        }
        if let Some(model) = patch.model {
            job.model = model.and_then(|m| {
                let t = m.trim().to_owned();
                (!t.is_empty()).then_some(t)
            });
        }
        if let Some(tools) = patch.allowed_tools {
            job.allowed_tools = tools;
        }
        if let Some(kind) = patch.schedule_kind {
            ensure!(
                matches!(kind.as_str(), "interval" | "daily" | "once"),
                "unsupported schedule kind"
            );
            job.schedule_kind = kind;
        }
        if let Some(interval) = patch.interval_minutes {
            job.interval_minutes = interval.map(|m| m.clamp(5, 60 * 24 * 365));
        }
        if let Some(hour) = patch.daily_hour {
            job.daily_hour = hour.map(|h| h.min(23));
        }
        if let Some(minute) = patch.daily_minute {
            job.daily_minute = minute.map(|m| m.min(59));
        }
        if let Some(run_at) = patch.run_at_ms {
            job.run_at_ms = run_at;
        }
        if let Some(policy) = patch.missed_policy {
            ensure!(
                matches!(policy.as_str(), "coalesce" | "skip"),
                "unsupported missed policy"
            );
            job.missed_policy = policy;
        }
        if let Some(enabled) = patch.enabled {
            job.enabled = enabled;
        }
        validate_schedule_kind(
            &job.schedule_kind,
            job.enabled,
            job.interval_minutes,
            job.daily_hour,
            job.daily_minute,
            job.run_at_ms,
        )?;
        let settings = self.automation_settings(user_id).await?;
        job.next_run_at_ms = if job.enabled {
            compute_next_run_ms(
                &job.schedule_kind,
                job.interval_minutes,
                job.daily_hour,
                job.daily_minute,
                job.run_at_ms,
                settings.utc_offset_minutes,
                now_ms(),
            )
        } else {
            None
        };
        let tools_json = serde_json::to_string(&job.allowed_tools)?;
        sqlx::query(
            "UPDATE scheduled_jobs SET
               name = ?, agent_id = ?, prompt = ?, model = ?, allowed_tools_json = ?,
               schedule_kind = ?, interval_minutes = ?, daily_hour = ?, daily_minute = ?,
               run_at_ms = ?, next_run_at_ms = ?, missed_policy = ?, enabled = ?,
               defer_reason = NULL, revision = revision + 1, updated_at = datetime('now')
             WHERE id = ? AND user_id = ?",
        )
        .bind(&job.name)
        .bind(&job.agent_id)
        .bind(&job.prompt)
        .bind(&job.model)
        .bind(tools_json)
        .bind(&job.schedule_kind)
        .bind(job.interval_minutes)
        .bind(job.daily_hour.map(i64::from))
        .bind(job.daily_minute.map(i64::from))
        .bind(job.run_at_ms)
        .bind(job.next_run_at_ms)
        .bind(&job.missed_policy)
        .bind(i64::from(job.enabled))
        .bind(job_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        self.get_scheduled_job(user_id, job_id).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_scheduled_job_outcome(
        &self,
        user_id: &str,
        job_id: &str,
        status: &str,
        result: Option<&str>,
        defer_reason: Option<&str>,
        next_run_at_ms: Option<i64>,
        disable_after_once: bool,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE scheduled_jobs SET
               last_run_at_ms = ?, last_status = ?, last_result = ?, defer_reason = ?,
               next_run_at_ms = ?, enabled = CASE WHEN ? THEN 0 ELSE enabled END,
               updated_at = datetime('now')
             WHERE id = ? AND user_id = ?",
        )
        .bind(now_ms())
        .bind(status)
        .bind(result)
        .bind(defer_reason)
        .bind(next_run_at_ms)
        .bind(i64::from(disable_after_once))
        .bind(job_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Move a due job's next run past the occurrence being started, so a run
    /// that never records an outcome (the daemon stopped, or the run failed
    /// early) cannot leave the job due at an occurrence that has already been
    /// taken. False when the job is no longer due at `due`.
    pub async fn reserve_scheduled_job_run(
        &self,
        user_id: &str,
        job_id: &str,
        due: i64,
        next_run_at_ms: Option<i64>,
    ) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE scheduled_jobs SET next_run_at_ms = ?
             WHERE id = ? AND user_id = ? AND next_run_at_ms = ?",
        )
        .bind(next_run_at_ms)
        .bind(job_id)
        .bind(user_id)
        .bind(due)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn delete_scheduled_job(&self, user_id: &str, job_id: &str) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM scheduled_jobs WHERE id = ? AND user_id = ?")
            .bind(job_id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // -----------------------------------------------------------------------
    // Task queue deduplication, leases & activity journal
    // -----------------------------------------------------------------------

    /// Deduplicates by `occurrence_key` so duplicate triggers or concurrent clients
    /// never enqueue the same scheduled occurrence twice.
    pub async fn enqueue_automation_task(
        &self,
        user_id: &str,
        occurrence_key: &str,
        kind: &str,
        agent_id: Option<&str>,
        goal_id: Option<&str>,
        job_id: Option<&str>,
    ) -> anyhow::Result<EnqueueOutcome> {
        let id = Uuid::new_v4().to_string();
        let res = sqlx::query(
            "INSERT OR IGNORE INTO automation_tasks
             (id, user_id, occurrence_key, kind, agent_id, goal_id, job_id, status, created_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
        )
        .bind(&id)
        .bind(user_id)
        .bind(occurrence_key)
        .bind(kind)
        .bind(agent_id)
        .bind(goal_id)
        .bind(job_id)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 1 {
            Ok(EnqueueOutcome::Created(id))
        } else {
            Ok(EnqueueOutcome::Duplicate)
        }
    }

    /// Reclaims abandoned task leases after a daemon restart (conservative recovery:
    /// marks interrupted running tasks failed/interrupted rather than replaying side effects).
    pub async fn interrupt_running_automation_tasks(&self) -> anyhow::Result<u64> {
        let now = now_ms();
        let res = sqlx::query(
            "UPDATE automation_tasks SET status = 'interrupted', finished_at_ms = ?
             WHERE status = 'running'",
        )
        .bind(now)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "UPDATE automation_activity SET status = 'failed',
               summary = CASE WHEN summary = '' THEN 'Interrupted by host restart.' ELSE summary END,
               finished_at = datetime('now')
             WHERE status = 'running'",
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_automation_activity(
        &self,
        user_id: &str,
        agent_id: Option<&str>,
        goal_id: Option<&str>,
        job_id: Option<&str>,
        kind: &str,
        title: &str,
        status: &str,
        summary: &str,
        detail: Option<&str>,
        model: Option<&str>,
    ) -> anyhow::Result<String> {
        let id = Uuid::new_v4().to_string();
        let finished = !matches!(status, "running" | "queued");
        sqlx::query(
            "INSERT INTO automation_activity
             (id, user_id, agent_id, goal_id, job_id, kind, title, status, summary, detail, model, created_at_ms, finished_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, CASE WHEN ? THEN datetime('now') ELSE NULL END)",
        )
        .bind(&id)
        .bind(user_id)
        .bind(agent_id)
        .bind(goal_id)
        .bind(job_id)
        .bind(kind)
        .bind(title)
        .bind(status)
        .bind(summary)
        .bind(detail)
        .bind(model)
        .bind(now_ms())
        .bind(i64::from(finished))
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn finish_automation_activity(
        &self,
        activity_id: &str,
        status: &str,
        summary: &str,
        detail: Option<&str>,
        tokens_used: Option<i64>,
        elapsed_ms: Option<i64>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE automation_activity SET
               status = ?, summary = ?, detail = ?, tokens_used = ?, elapsed_ms = ?,
               finished_at = datetime('now')
             WHERE id = ?",
        )
        .bind(status)
        .bind(summary)
        .bind(detail)
        .bind(tokens_used)
        .bind(elapsed_ms)
        .bind(activity_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_automation_activity(
        &self,
        user_id: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<AutomationActivity>> {
        let rows = sqlx::query_as::<_, ActivityRow>(
            "SELECT id, user_id, agent_id, goal_id, job_id, kind, title, status, summary,
                    detail, model, tokens_used, elapsed_ms, created_at, created_at_ms,
                    finished_at,
                    CASE WHEN finished_at IS NOT NULL
                         THEN CAST(strftime('%s', finished_at) AS INTEGER) * 1000
                         ELSE NULL END AS finished_at_ms
             FROM automation_activity WHERE user_id = ?
             ORDER BY created_at_ms DESC, rowid DESC LIMIT ? OFFSET ?",
        )
        .bind(user_id)
        .bind(limit.clamp(1, 200))
        .bind(0_i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// Paginated activity feed plus total matching rows.
    pub async fn list_automation_activity_page(
        &self,
        user_id: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<AutomationActivity>, i64)> {
        let total: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM automation_activity WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&self.pool)
                .await?;
        let rows = sqlx::query_as::<_, ActivityRow>(
            "SELECT id, user_id, agent_id, goal_id, job_id, kind, title, status, summary,
                    detail, model, tokens_used, elapsed_ms, created_at, created_at_ms,
                    finished_at,
                    CASE WHEN finished_at IS NOT NULL
                         THEN CAST(strftime('%s', finished_at) AS INTEGER) * 1000
                         ELSE NULL END AS finished_at_ms
             FROM automation_activity WHERE user_id = ?
             ORDER BY created_at_ms DESC, rowid DESC LIMIT ? OFFSET ?",
        )
        .bind(user_id)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        Ok((rows.into_iter().map(Into::into).collect(), total))
    }

    pub async fn automation_usage_today(
        &self,
        user_id: &str,
    ) -> anyhow::Result<AutomationUsageToday> {
        let since = now_ms() - 24 * 60 * 60 * 1000;
        let runs_today: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_activity
             WHERE user_id = ? AND created_at_ms >= ? AND status NOT IN ('deferred', 'cancelled')",
        )
        .bind(user_id)
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        let tokens_today: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(tokens_used), 0) FROM automation_activity
             WHERE user_id = ? AND created_at_ms >= ?",
        )
        .bind(user_id)
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        let active_runs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_activity WHERE user_id = ? AND status = 'running'",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(AutomationUsageToday {
            runs_today,
            tokens_today,
            active_runs,
        })
    }

    // -----------------------------------------------------------------------
    // Daemon dreaming: pending ask-first requests, transactional apply & revert
    // -----------------------------------------------------------------------

    pub async fn pending_dream_request(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Option<PendingDreamRequest>> {
        let row = sqlx::query_as::<_, PendingDreamRow>(
            "SELECT id, user_id, created_at, reason, source_count
             FROM dream_pending_requests WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// Creates at most one durable pending request for ask-first dreaming.
    pub async fn upsert_pending_dream_request(
        &self,
        user_id: &str,
        reason: &str,
        source_count: i64,
    ) -> anyhow::Result<PendingDreamRequest> {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO dream_pending_requests(user_id, id, reason, source_count)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(user_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(&id)
        .bind(reason)
        .bind(source_count)
        .execute(&self.pool)
        .await?;
        self.pending_dream_request(user_id)
            .await?
            .context("pending dream request missing after insert")
    }

    /// Declines a pending ask-first request: updates `dream_last_attempt_ms` for
    /// cooldown WITHOUT recording a successful consolidation or advancing the cursor.
    pub async fn decline_pending_dream_request(&self, user_id: &str) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;
        sqlx::query("DELETE FROM dream_pending_requests WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE automation_settings SET dream_last_attempt_ms = ?, updated_at = datetime('now') WHERE user_id = ?",
        )
        .bind(now_ms())
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn clear_pending_dream_request(&self, user_id: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM dream_pending_requests WHERE user_id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_dream_runs(
        &self,
        user_id: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<DreamRunRecord>> {
        Ok(self.list_dream_runs_page(user_id, limit, 0).await?.0)
    }

    pub async fn list_dream_runs_page(
        &self,
        user_id: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<DreamRunRecord>, i64)> {
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dream_runs WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&self.pool)
            .await?;
        let rows = sqlx::query_as::<_, DreamRunRow>(
            "SELECT id, user_id, status, model, created_count, updated_count, deleted_count,
                    changes_json, memory_revision_before, memory_revision_after,
                    source_cursor_ms, created_at,
                    CAST(strftime('%s', created_at) AS INTEGER) * 1000 AS created_at_ms,
                    reverted_at,
                    CASE WHEN reverted_at IS NOT NULL
                         THEN CAST(strftime('%s', reverted_at) AS INTEGER) * 1000
                         ELSE NULL END AS reverted_at_ms
             FROM dream_runs WHERE user_id = ?
             ORDER BY created_at DESC, rowid DESC LIMIT ? OFFSET ?",
        )
        .bind(user_id)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        let runs = rows
            .into_iter()
            .map(TryInto::try_into)
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok((runs, total))
    }

    /// Applies a validated dreaming consolidation in ONE SQLite transaction.
    ///
    /// - Verifies `expected_memory_revision` so concurrent user edits are never overwritten.
    /// - Re-verifies ownership and `pinned = 0` inside the transaction.
    /// - Records exact before/after snapshots for diff inspection and safe revert.
    /// - Advances `dream_source_cursor_ms`, `dream_last_attempt_ms`, and `dream_last_success_ms`.
    pub async fn apply_dream_proposal_tx(
        &self,
        user_id: &str,
        model: Option<&str>,
        expected_memory_revision: i64,
        new_source_cursor_ms: i64,
        proposal: &ValidatedDreamProposal,
    ) -> anyhow::Result<DreamRunRecord> {
        let mut tx = self.pool.begin().await?;
        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;

        let live_rev: i64 =
            sqlx::query_scalar("SELECT memory_revision FROM automation_settings WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        ensure!(
            live_rev == expected_memory_revision,
            "Memories changed while dreaming was running (expected revision {expected_memory_revision}, found {live_rev})."
        );

        let mut changes: Vec<DreamMemoryChange> = Vec::new();
        let mut created_count = 0i64;
        let mut updated_count = 0i64;
        let mut deleted_count = 0i64;

        for (text, tags) in &proposal.new_memories {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let id = Uuid::new_v4().to_string();
            let tags_json = serde_json::to_string(tags)?;
            sqlx::query(
                "INSERT INTO memories(id, text, kind, pinned, tags_json, source, user_id)
                 VALUES (?, ?, 'summary', 0, ?, 'dreaming', ?)",
            )
            .bind(&id)
            .bind(trimmed)
            .bind(tags_json)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            created_count += 1;
            changes.push(DreamMemoryChange {
                action: "created".to_owned(),
                memory_id: id,
                before_text: None,
                after_text: Some(trimmed.to_owned()),
                tags: tags.clone(),
                before_kind: None,
                before_source: None,
            });
        }

        for (id, new_text) in &proposal.updates {
            let trimmed = new_text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let existing: Option<(String, i64)> =
                sqlx::query_as("SELECT text, pinned FROM memories WHERE id = ? AND user_id = ?")
                    .bind(id)
                    .bind(user_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some((before, pinned)) = existing else {
                continue;
            };
            if pinned != 0 || before == trimmed {
                continue;
            }
            sqlx::query(
                "UPDATE memories SET text = ?, updated_at = datetime('now')
                 WHERE id = ? AND user_id = ? AND pinned = 0",
            )
            .bind(trimmed)
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            updated_count += 1;
            changes.push(DreamMemoryChange {
                action: "updated".to_owned(),
                memory_id: id.clone(),
                before_text: Some(before),
                after_text: Some(trimmed.to_owned()),
                tags: vec![],
                before_kind: None,
                before_source: None,
            });
        }

        for id in &proposal.deletes {
            let existing: Option<(String, i64, String, String, String)> = sqlx::query_as(
                "SELECT text, pinned, tags_json, kind, source FROM memories WHERE id = ? AND user_id = ?",
            )
            .bind(id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((before, pinned, tags_json, kind, source)) = existing else {
                continue;
            };
            if pinned != 0 {
                continue;
            }
            let res =
                sqlx::query("DELETE FROM memories WHERE id = ? AND user_id = ? AND pinned = 0")
                    .bind(id)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
            if res.rows_affected() == 1 {
                deleted_count += 1;
                let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                changes.push(DreamMemoryChange {
                    action: "deleted".to_owned(),
                    memory_id: id.clone(),
                    before_text: Some(before),
                    after_text: None,
                    tags,
                    before_kind: Some(kind),
                    before_source: Some(source),
                });
            }
        }

        let any_change = created_count + updated_count + deleted_count > 0;
        let next_rev = if any_change { live_rev + 1 } else { live_rev };
        let status = if any_change { "applied" } else { "no_change" };
        let now = now_ms();

        sqlx::query(
            "UPDATE automation_settings SET
               memory_revision = ?,
               dream_source_cursor_ms = MAX(dream_source_cursor_ms, ?),
               dream_last_attempt_ms = ?,
               dream_last_success_ms = ?,
               updated_at = datetime('now')
             WHERE user_id = ?",
        )
        .bind(next_rev)
        .bind(new_source_cursor_ms)
        .bind(now)
        .bind(now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM dream_pending_requests WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

        let run_id = Uuid::new_v4().to_string();
        let changes_json = serde_json::to_string(&changes)?;
        sqlx::query(
            "INSERT INTO dream_runs
             (id, user_id, status, model, created_count, updated_count, deleted_count,
              changes_json, memory_revision_before, memory_revision_after, source_cursor_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&run_id)
        .bind(user_id)
        .bind(status)
        .bind(model)
        .bind(created_count)
        .bind(updated_count)
        .bind(deleted_count)
        .bind(changes_json)
        .bind(live_rev)
        .bind(next_rev)
        .bind(new_source_cursor_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let row = sqlx::query_as::<_, DreamRunRow>(
            "SELECT id, user_id, status, model, created_count, updated_count, deleted_count,
                    changes_json, memory_revision_before, memory_revision_after,
                    source_cursor_ms, created_at,
                    CAST(strftime('%s', created_at) AS INTEGER) * 1000 AS created_at_ms,
                    reverted_at,
                    CASE WHEN reverted_at IS NOT NULL
                         THEN CAST(strftime('%s', reverted_at) AS INTEGER) * 1000
                         ELSE NULL END AS reverted_at_ms
             FROM dream_runs WHERE id = ?",
        )
        .bind(&run_id)
        .fetch_one(&self.pool)
        .await?;
        row.try_into()
    }

    /// Reverts a previously applied dream run transactionally, refusing to overwrite
    /// any memory the user has edited since the dream ran.
    pub async fn revert_dream_run_tx(
        &self,
        user_id: &str,
        run_id: &str,
    ) -> anyhow::Result<DreamRunRecord> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query_as::<_, DreamRunRow>(
            "SELECT id, user_id, status, model, created_count, updated_count, deleted_count,
                    changes_json, memory_revision_before, memory_revision_after,
                    source_cursor_ms, created_at,
                    CAST(strftime('%s', created_at) AS INTEGER) * 1000 AS created_at_ms,
                    reverted_at,
                    CASE WHEN reverted_at IS NOT NULL
                         THEN CAST(strftime('%s', reverted_at) AS INTEGER) * 1000
                         ELSE NULL END AS reverted_at_ms
             FROM dream_runs WHERE id = ? AND user_id = ?",
        )
        .bind(run_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .with_context(|| format!("dream run {run_id} not found"))?;
        let run: DreamRunRecord = row.try_into()?;
        ensure!(
            run.status == "applied",
            "only applied dream runs can be reverted"
        );

        // Conflict check: ensure no created/updated memory was subsequently edited or pinned.
        for change in &run.changes {
            match change.action.as_str() {
                "created" | "updated" => {
                    let live: Option<(String, i64)> = sqlx::query_as(
                        "SELECT text, pinned FROM memories WHERE id = ? AND user_id = ?",
                    )
                    .bind(&change.memory_id)
                    .bind(user_id)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if let Some((live_text, pinned)) = live {
                        ensure!(
                            pinned == 0 && Some(live_text.as_str()) == change.after_text.as_deref(),
                            "Cannot revert cleanly: a memory from this pass was edited or pinned afterwards."
                        );
                    }
                }
                _ => {}
            }
        }

        // Apply inverse operations in reverse order.
        for change in run.changes.iter().rev() {
            match change.action.as_str() {
                "created" => {
                    sqlx::query("DELETE FROM memories WHERE id = ? AND user_id = ?")
                        .bind(&change.memory_id)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await?;
                }
                "updated" => {
                    if let Some(ref before) = change.before_text {
                        sqlx::query(
                            "UPDATE memories SET text = ?, updated_at = datetime('now')
                             WHERE id = ? AND user_id = ?",
                        )
                        .bind(before)
                        .bind(&change.memory_id)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                "deleted" => {
                    if let Some(ref before) = change.before_text {
                        let tags_json = serde_json::to_string(&change.tags)?;
                        let kind = change.before_kind.as_deref().unwrap_or("fact");
                        let source = change.before_source.as_deref().unwrap_or("manual");
                        sqlx::query(
                            "INSERT OR IGNORE INTO memories(id, text, kind, pinned, tags_json, source, user_id)
                             VALUES (?, ?, ?, 0, ?, ?, ?)",
                        )
                        .bind(&change.memory_id)
                        .bind(before)
                        .bind(kind)
                        .bind(tags_json)
                        .bind(source)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                _ => {}
            }
        }

        Self::ensure_automation_settings_row_tx(&mut tx, user_id).await?;
        sqlx::query(
            "UPDATE automation_settings SET memory_revision = memory_revision + 1, updated_at = datetime('now') WHERE user_id = ?",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE dream_runs SET status = 'reverted', reverted_at = datetime('now') WHERE id = ? AND user_id = ?",
        )
        .bind(run_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let updated = sqlx::query_as::<_, DreamRunRow>(
            "SELECT id, user_id, status, model, created_count, updated_count, deleted_count,
                    changes_json, memory_revision_before, memory_revision_after,
                    source_cursor_ms, created_at,
                    CAST(strftime('%s', created_at) AS INTEGER) * 1000 AS created_at_ms,
                    reverted_at,
                    CASE WHEN reverted_at IS NOT NULL
                         THEN CAST(strftime('%s', reverted_at) AS INTEGER) * 1000
                         ELSE NULL END AS reverted_at_ms
             FROM dream_runs WHERE id = ?",
        )
        .bind(run_id)
        .fetch_one(&self.pool)
        .await?;
        updated.try_into()
    }

    /// Lists all user IDs that currently have automations enabled (not paused, not stopped).
    pub async fn list_enabled_automation_users(&self) -> anyhow::Result<Vec<String>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT user_id FROM automation_settings
             WHERE enabled = 1 AND paused = 0 AND stopped_at IS NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    // -----------------------------------------------------------------------
    // Zot per-agent chat messages (interactive & proactive)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn append_zot_message(
        &self,
        user_id: &str,
        agent_id: &str,
        role: &str,
        kind: &str,
        content: &str,
        goal_id: Option<&str>,
        activity_id: Option<&str>,
        tool_events: &[ZotToolEvent],
        model: Option<&str>,
        mark_read: bool,
    ) -> anyhow::Result<ZotMessage> {
        Self::insert_zot_message(
            &self.pool,
            user_id,
            agent_id,
            role,
            kind,
            content,
            goal_id,
            activity_id,
            tool_events,
            model,
            mark_read,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_zot_message<'e>(
        executor: impl sqlx::Executor<'e, Database = Sqlite>,
        user_id: &str,
        agent_id: &str,
        role: &str,
        kind: &str,
        content: &str,
        goal_id: Option<&str>,
        activity_id: Option<&str>,
        tool_events: &[ZotToolEvent],
        model: Option<&str>,
        mark_read: bool,
    ) -> anyhow::Result<ZotMessage> {
        let id = Uuid::new_v4().to_string();
        let now = now_ms();
        let read_at = mark_read.then_some(now);
        let tool_events_json = serde_json::to_string(tool_events)?;

        let row = sqlx::query_as::<_, ZotMessageRow>(
            "INSERT INTO persistent_agent_messages
             (id, agent_id, user_id, role, kind, content, goal_id, activity_id,
              tool_events_json, model, read_at_ms, created_at_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             RETURNING id, agent_id, user_id, role, kind, content, goal_id, activity_id,
                       tool_events_json, model, read_at_ms, created_at_ms, created_at",
        )
        .bind(&id)
        .bind(agent_id)
        .bind(user_id)
        .bind(role)
        .bind(kind)
        .bind(content)
        .bind(goal_id)
        .bind(activity_id)
        .bind(&tool_events_json)
        .bind(model)
        .bind(read_at)
        .bind(now)
        .fetch_one(executor)
        .await?;
        Ok(row.into())
    }

    pub async fn latest_goal_report(
        &self,
        user_id: &str,
        agent_id: &str,
        goal_id: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT content FROM persistent_agent_messages
             WHERE user_id = ? AND agent_id = ? AND goal_id = ? AND kind = 'proactive'
             ORDER BY created_at_ms DESC, rowid DESC LIMIT 1",
        )
        .bind(user_id)
        .bind(agent_id)
        .bind(goal_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn list_zot_messages(
        &self,
        user_id: &str,
        agent_id: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<ZotMessage>> {
        Ok(self
            .list_zot_messages_page(user_id, agent_id, limit, 0)
            .await?
            .0)
    }

    /// Page through a Zot's chat timeline. `offset` counts from the newest
    /// message backwards, and each page is returned oldest-to-newest like the
    /// unpaginated list. Returns `(messages, total)`.
    pub async fn list_zot_messages_page(
        &self,
        user_id: &str,
        agent_id: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<ZotMessage>, i64)> {
        // Confirm agent belongs to this user first.
        let _ = self.get_persistent_agent(user_id, agent_id).await?;
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM persistent_agent_messages
             WHERE user_id = ? AND agent_id = ?",
        )
        .bind(user_id)
        .bind(agent_id)
        .fetch_one(&self.pool)
        .await?;
        let capped = limit.clamp(1, 500);
        let mut rows = sqlx::query_as::<_, ZotMessageRow>(
            "SELECT id, agent_id, user_id, role, kind, content, goal_id, activity_id,
                    tool_events_json, model, read_at_ms, created_at_ms, created_at
             FROM persistent_agent_messages
             WHERE user_id = ? AND agent_id = ?
             ORDER BY created_at_ms DESC, rowid DESC
             LIMIT ? OFFSET ?",
        )
        .bind(user_id)
        .bind(agent_id)
        .bind(capped)
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        rows.reverse();
        Ok((rows.into_iter().map(Into::into).collect(), total))
    }

    pub async fn mark_zot_messages_read(
        &self,
        user_id: &str,
        agent_id: &str,
    ) -> anyhow::Result<u64> {
        let now = now_ms();
        let res = sqlx::query(
            "UPDATE persistent_agent_messages
             SET read_at_ms = ?
             WHERE user_id = ? AND agent_id = ? AND read_at_ms IS NULL",
        )
        .bind(now)
        .bind(user_id)
        .bind(agent_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// A receipt covers only the page the client saw. Use the same ordering as
    /// list_zot_messages_page, even for replies saved in the same millisecond.
    pub async fn mark_zot_messages_read_through(
        &self,
        user_id: &str,
        agent_id: &str,
        through: &str,
    ) -> anyhow::Result<(u64, i64)> {
        let mut tx = self.pool.begin().await?;
        let marked = sqlx::query(
            "UPDATE persistent_agent_messages SET read_at_ms = ?
             WHERE user_id = ? AND agent_id = ? AND read_at_ms IS NULL
               AND (created_at_ms, rowid) <= (
                   SELECT created_at_ms, rowid FROM persistent_agent_messages
                   WHERE user_id = ? AND agent_id = ? AND id = ?
               )",
        )
        .bind(now_ms())
        .bind(user_id)
        .bind(agent_id)
        .bind(user_id)
        .bind(agent_id)
        .bind(through)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let remaining = sqlx::query_scalar(
            "SELECT COUNT(*) FROM persistent_agent_messages
             WHERE user_id = ? AND agent_id = ? AND role = 'assistant' AND read_at_ms IS NULL",
        )
        .bind(user_id)
        .bind(agent_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((marked, remaining))
    }

    pub async fn clear_zot_messages(&self, user_id: &str, agent_id: &str) -> anyhow::Result<u64> {
        let _ = self.get_persistent_agent(user_id, agent_id).await?;
        let res =
            sqlx::query("DELETE FROM persistent_agent_messages WHERE user_id = ? AND agent_id = ?")
                .bind(user_id)
                .bind(agent_id)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected())
    }

    pub async fn zot_unread_counts(&self, user_id: &str) -> anyhow::Result<HashMap<String, i64>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT agent_id, COUNT(*)
             FROM persistent_agent_messages
             WHERE user_id = ? AND role = 'assistant' AND read_at_ms IS NULL
             GROUP BY agent_id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }
}

#[derive(FromRow)]
struct ZotMessageRow {
    id: String,
    agent_id: String,
    user_id: String,
    role: String,
    kind: String,
    content: String,
    goal_id: Option<String>,
    activity_id: Option<String>,
    tool_events_json: String,
    model: Option<String>,
    read_at_ms: Option<i64>,
    created_at_ms: i64,
    created_at: String,
}

impl From<ZotMessageRow> for ZotMessage {
    fn from(r: ZotMessageRow) -> Self {
        let tool_events = serde_json::from_str(&r.tool_events_json).unwrap_or_default();
        Self {
            id: r.id,
            agent_id: r.agent_id,
            user_id: r.user_id,
            role: r.role,
            kind: r.kind,
            content: r.content,
            goal_id: r.goal_id,
            activity_id: r.activity_id,
            tool_events,
            model: r.model,
            read_at_ms: r.read_at_ms,
            created_at_ms: r.created_at_ms,
            created_at: r.created_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_ms(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        chrono::NaiveDate::from_ymd_opt(y, mo, d)
            .and_then(|day| day.and_hms_opt(h, mi, 0))
            .map(|t| t.and_utc().timestamp_millis())
            .unwrap()
    }

    // America/Denver in 2027: MDT (UTC-6) from Mar 14 09:00Z to Nov 7 08:00Z,
    // MST (UTC-7) otherwise.
    fn denver_2027(at: i64) -> i32 {
        if (utc_ms(2027, 3, 14, 9, 0)..utc_ms(2027, 11, 7, 8, 0)).contains(&at) {
            -360
        } else {
            -420
        }
    }

    fn daily(hour: u8, minute: u8, now: i64) -> Option<i64> {
        compute_next_run_ms_with(
            "daily",
            None,
            Some(hour),
            Some(minute),
            None,
            &denver_2027,
            now,
        )
    }

    #[test]
    fn daily_runs_keep_their_local_time_across_daylight_saving() {
        // Computed on Mar 13 (MST) for 09:00 on Mar 14 (MDT).
        let noon_mar_13 = utc_ms(2027, 3, 13, 19, 0);
        assert_eq!(daily(9, 0, noon_mar_13), Some(utc_ms(2027, 3, 14, 15, 0)));
        // And from the run itself on to the next day.
        assert_eq!(
            daily(9, 0, utc_ms(2027, 3, 14, 15, 0)),
            Some(utc_ms(2027, 3, 15, 15, 0))
        );
        // 02:30 does not exist on Mar 14; it runs at 03:30 MDT.
        assert_eq!(daily(2, 30, noon_mar_13), Some(utc_ms(2027, 3, 14, 9, 30)));
        // Back to MST in November.
        let noon_nov_6 = utc_ms(2027, 11, 6, 18, 0);
        assert_eq!(daily(9, 0, noon_nov_6), Some(utc_ms(2027, 11, 7, 16, 0)));
        // 01:30 happens twice on Nov 7; the job runs at the first and not again.
        assert_eq!(daily(1, 30, noon_nov_6), Some(utc_ms(2027, 11, 7, 7, 30)));
        assert_eq!(
            daily(1, 30, utc_ms(2027, 11, 7, 7, 30)),
            Some(utc_ms(2027, 11, 8, 8, 30))
        );
        assert_eq!(
            daily(1, 30, utc_ms(2027, 11, 7, 8, 10)),
            Some(utc_ms(2027, 11, 8, 8, 30))
        );
    }

    // The host's zone, set for a child test process so the test does not
    // depend on the machine's own.
    #[cfg(unix)]
    #[test]
    fn saved_host_offset_follows_the_host_zone_rules() {
        const NAME: &str = "automation_store::tests::saved_host_offset_follows_the_host_zone_rules";
        if std::env::var_os("BRAZIER_TZ_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--test-threads=1"])
                .env("TZ", "MST7MDT,M3.2.0,M11.1.0")
                .env("BRAZIER_TZ_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let noon_mar_13 = utc_ms(2027, 3, 13, 19, 0);
        assert_eq!(host_utc_offset_minutes(noon_mar_13), -420);
        let next = |offset| {
            compute_next_run_ms("daily", None, Some(9), Some(0), None, offset, noon_mar_13)
        };
        assert_eq!(next(-420), Some(utc_ms(2027, 3, 14, 15, 0)));
        // An offset the host is not on stays fixed.
        assert_eq!(next(-300), Some(utc_ms(2027, 3, 14, 14, 0)));
    }
}
