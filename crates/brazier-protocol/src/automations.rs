//! Shared wire types for Zot persistent agents, daemon dreaming, and scheduled tasks.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The canonical default name for each user's primary personal persistent agent.
pub const PRIMARY_AGENT_DEFAULT_NAME: &str = "Zot";

/// Safe, read-only default tools granted to newly provisioned Zots so they can
/// search the web, fetch public URLs, check the time, and do math out of the box.
pub const DEFAULT_ZOT_TOOLS: &[&str] =
    &["web_search", "fetch_url", "get_current_time", "calculator"];

pub fn default_zot_tools() -> Vec<String> {
    DEFAULT_ZOT_TOOLS.iter().map(|s| (*s).to_owned()).collect()
}

pub const DEFAULT_DREAM_PROMPT: &str = r#"You are consolidating the user's long-term memory. Below are TODAY's date, the
current saved memories with their created/updated dates, recent conversation
summaries, and (when present) recent agent outcomes. Produce a single JSON
object with exactly these three arrays:
{
  "new_memories": [{"text": "<self-contained fact>", "tags": ["<short-tag>"]}],
  "updates": [{"id": "<memory-id-from-list>", "text": "<updated fact>"}],
  "deletes": ["<memory-id-from-list>"]
}

Rules:
- Keep the store small and high-signal. Merge overlapping memories into one,
  delete duplicates and facts the recent inputs contradict, and add anything new
  from the conversations or recent agent outcomes that is not already covered.
- Use TODAY and the [created]/[updated] dates on each memory to judge freshness:
  update memories that have been superseded, and drop memories that are clearly
  outdated or contradicted. Pinned memories are exempt from pruning.
- When adding a time-sensitive memory, anchor it with the relevant date from
  TODAY or the source (for example "As of <TODAY>, ..." or a specific date).
- Do not invent facts that are not supported by the input.
- Do not touch memories marked [pinned].
- Every id in "updates" and "deletes" must appear in the CURRENT MEMORIES list.
- Each new memory is one specific, self-contained sentence.
- If nothing new is revealed and the store is already accurate, return empty
  arrays: {"new_memories": [], "updates": [], "deletes": []}.
- Return ONLY the JSON object, with no surrounding text or markdown."#;

// ---------------------------------------------------------------------------
// Admin access & quotas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAccessDefaults {
    /// Whether non-admin members can enable Zot by default. Admins are always allowed.
    pub persistent_agent_allowed: bool,
    /// Whether non-admin members can create additional named agents beyond Zot.
    pub additional_agents_allowed: bool,
    /// Default cap on additional named agents (excluding primary Zot) per user.
    pub max_additional_agents: i64,
}

impl Default for AgentAccessDefaults {
    fn default() -> Self {
        Self {
            persistent_agent_allowed: false,
            additional_agents_allowed: false,
            max_additional_agents: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAgentAccessOverride {
    pub user_id: String,
    pub persistent_agent_allowed: Option<bool>,
    pub additional_agents_allowed: Option<bool>,
    pub max_additional_agents: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveAgentAccess {
    pub persistent_agent_allowed: bool,
    pub additional_agents_allowed: bool,
    pub max_additional_agents: i64,
    pub primary_agent_exists: bool,
    pub active_additional_agents: i64,
    pub available_additional_slots: i64,
    pub over_quota: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminUserAccessRow {
    pub user_id: String,
    pub user_name: String,
    pub is_admin: bool,
    pub override_policy: UserAgentAccessOverride,
    pub effective: EffectiveAgentAccess,
    pub runs_today: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminAccessSummary {
    pub defaults: AgentAccessDefaults,
    pub users: Vec<AdminUserAccessRow>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateUserAccessRequest {
    pub persistent_agent_allowed: Option<bool>,
    pub additional_agents_allowed: Option<bool>,
    pub max_additional_agents: Option<i64>,
    /// When lowering `max_additional_agents` below the user's current active
    /// additional agents, the admin chooses which agent IDs stay active; excess
    /// agents are paused (history preserved).
    #[serde(default)]
    pub keep_agent_ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// Per-user automation settings (window, limits, pause/stop, consent)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationSettings {
    /// Master switch for automatic background work on this host.
    pub enabled: bool,
    /// Temporarily halts automatic dispatch (scheduled jobs, goals, dreaming).
    pub paused: bool,
    /// Set by "Stop all background work"; requires explicit re-enablement.
    pub stopped_at: Option<String>,
    /// Whether this user has opted into Zot persistent agents on this host.
    pub persistent_agent_enabled: bool,
    /// Optional model override for daemon dreaming; falls back to default chat model.
    pub dream_model: Option<String>,
    /// Display timezone name (e.g. "America/Denver" or "UTC").
    pub timezone: String,
    /// Local offset from UTC in minutes used for execution-window evaluation.
    pub utc_offset_minutes: i32,
    /// Optional start hour (0..=23) in user's local time.
    pub window_start_hour: Option<u8>,
    /// Optional end hour (0..=23) in user's local time.
    pub window_end_hour: Option<u8>,
    /// Defer background inference while interactive chat/voice is active.
    pub idle_only: bool,
    /// Hint to defer when the host reports battery power.
    pub require_ac_power: bool,
    /// Minimum available host RAM (in MiB) required to launch automatic background runs.
    #[serde(default)]
    pub min_free_memory_mb: Option<i64>,
    /// Optional memory ceiling (in MiB) for selecting local models during background runs.
    #[serde(default)]
    pub max_background_memory_mb: Option<i64>,
    /// Optional 1-minute CPU load ceiling (percent of logical cores) for background runs.
    #[serde(default)]
    pub max_cpu_load_percent: Option<i64>,
    /// Resource-aware model selection policy:
    /// `configured_only`, `prefer_loaded`, or `auto_fit_fallback`.
    #[serde(default = "default_model_selection_policy")]
    pub model_selection_policy: String,
    /// Optional smaller local model used when `model_selection_policy == "auto_fit_fallback"`
    /// and the configured model exceeds available host memory.
    #[serde(default)]
    pub fallback_model: Option<String>,
    /// Optional HTTP(S) webhook URL notified when a Zot posts a proactive or
    /// `needs_input` message (supports ntfy plain-text endpoints or generic JSON webhooks).
    #[serde(default)]
    pub notify_webhook_url: Option<String>,
    /// Maximum simultaneous background runs for this user across all agents/jobs.
    pub max_concurrent_runs: i64,
    /// Per-run wall-clock timeout in seconds.
    pub max_run_seconds: i64,
    /// Maximum automated runs allowed in a 24-hour rolling window.
    pub max_daily_runs: i64,
    /// Optional daily token cap across automated runs.
    pub max_daily_tokens: Option<i64>,
    /// Separate from the existing welcome flag; tracks background-tasks consent.
    pub onboarding_completed: bool,
    /// Monotonic memory revision used for transactional dreaming conflict checks.
    pub memory_revision: i64,
    pub dream_source_cursor_ms: i64,
    pub dream_last_attempt_ms: Option<i64>,
    pub dream_last_success_ms: Option<i64>,
}

impl Default for AutomationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            stopped_at: None,
            persistent_agent_enabled: false,
            dream_model: None,
            timezone: "UTC".to_owned(),
            utc_offset_minutes: 0,
            window_start_hour: None,
            window_end_hour: None,
            idle_only: true,
            require_ac_power: false,
            min_free_memory_mb: None,
            max_background_memory_mb: None,
            max_cpu_load_percent: None,
            model_selection_policy: default_model_selection_policy(),
            fallback_model: None,
            notify_webhook_url: None,
            max_concurrent_runs: 1,
            max_run_seconds: 180,
            max_daily_runs: 24,
            max_daily_tokens: None,
            onboarding_completed: false,
            memory_revision: 0,
            dream_source_cursor_ms: 0,
            dream_last_attempt_ms: None,
            dream_last_success_ms: None,
        }
    }
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateAutomationSettings {
    pub enabled: Option<bool>,
    pub paused: Option<bool>,
    pub persistent_agent_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub dream_model: Option<Option<String>>,
    pub timezone: Option<String>,
    pub utc_offset_minutes: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub window_start_hour: Option<Option<u8>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub window_end_hour: Option<Option<u8>>,
    pub idle_only: Option<bool>,
    pub require_ac_power: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub min_free_memory_mb: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_background_memory_mb: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_cpu_load_percent: Option<Option<i64>>,
    pub model_selection_policy: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub fallback_model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub notify_webhook_url: Option<Option<String>>,
    pub max_concurrent_runs: Option<i64>,
    pub max_run_seconds: Option<i64>,
    pub max_daily_runs: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_daily_tokens: Option<Option<i64>>,
    pub onboarding_completed: Option<bool>,
}

// ---------------------------------------------------------------------------
// Persistent agents (Zot + named project agents) & Goals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentAgent {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub is_primary: bool,
    pub role_description: String,
    pub instructions: String,
    pub model: Option<String>,
    /// `active`, `paused`, or `retired`. Paused still occupies a quota slot;
    /// retired releases its slot while preserving history.
    pub status: String,
    /// Explicit opt-in to read the user's shared chat memories.
    pub use_shared_memory: bool,
    /// Explicit standing tool grants (bundled or `mcp/<server>/<tool>` names).
    pub allowed_tools: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatePersistentAgent {
    pub name: String,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub role_description: String,
    #[serde(default)]
    pub instructions: String,
    pub model: Option<String>,
    #[serde(default = "default_true")]
    pub use_shared_memory: bool,
    #[serde(default = "default_zot_tools")]
    pub allowed_tools: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdatePersistentAgent {
    pub name: Option<String>,
    pub role_description: Option<String>,
    pub instructions: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub model: Option<Option<String>>,
    pub use_shared_memory: Option<bool>,
    pub allowed_tools: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentGoal {
    pub id: String,
    pub agent_id: String,
    pub user_id: String,
    pub title: String,
    pub instructions: String,
    pub success_criteria: String,
    /// `active`, `paused`, `completed`, or `needs_input`.
    pub status: String,
    /// Minutes between automatic reviews (default 720 = 12 hours).
    pub cadence_minutes: i64,
    pub next_review_at_ms: Option<i64>,
    pub last_review_at_ms: Option<i64>,
    pub progress_summary: String,
    pub steering_note: Option<String>,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatePersistentGoal {
    pub title: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub success_criteria: String,
    #[serde(default = "default_cadence_minutes")]
    pub cadence_minutes: i64,
}

fn default_cadence_minutes() -> i64 {
    720
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdatePersistentGoal {
    pub title: Option<String>,
    pub instructions: Option<String>,
    pub success_criteria: Option<String>,
    pub status: Option<String>,
    pub cadence_minutes: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SteerGoalRequest {
    pub note: String,
}

// ---------------------------------------------------------------------------
// Scheduled jobs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub id: String,
    pub user_id: String,
    pub agent_id: Option<String>,
    pub name: String,
    /// `agent_prompt` or `dreaming`.
    pub kind: String,
    pub prompt: String,
    pub model: Option<String>,
    pub allowed_tools: Vec<String>,
    /// `interval`, `daily`, or `once`.
    pub schedule_kind: String,
    pub interval_minutes: Option<i64>,
    pub daily_hour: Option<u8>,
    pub daily_minute: Option<u8>,
    pub run_at_ms: Option<i64>,
    pub next_run_at_ms: Option<i64>,
    /// `coalesce` (run once for missed occurrences) or `skip`.
    pub missed_policy: String,
    pub enabled: bool,
    pub last_run_at_ms: Option<i64>,
    pub last_status: Option<String>,
    pub last_result: Option<String>,
    pub defer_reason: Option<String>,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateScheduledJob {
    pub name: String,
    pub agent_id: Option<String>,
    #[serde(default = "default_job_kind")]
    pub kind: String,
    #[serde(default)]
    pub prompt: String,
    pub model: Option<String>,
    #[serde(default = "default_zot_tools")]
    pub allowed_tools: Vec<String>,
    #[serde(default = "default_schedule_kind")]
    pub schedule_kind: String,
    pub interval_minutes: Option<i64>,
    pub daily_hour: Option<u8>,
    pub daily_minute: Option<u8>,
    pub run_at_ms: Option<i64>,
    #[serde(default = "default_missed_policy")]
    pub missed_policy: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_job_kind() -> String {
    "agent_prompt".to_owned()
}

fn default_schedule_kind() -> String {
    "daily".to_owned()
}

fn default_missed_policy() -> String {
    "coalesce".to_owned()
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateScheduledJob {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub agent_id: Option<Option<String>>,
    pub prompt: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub model: Option<Option<String>>,
    pub allowed_tools: Option<Vec<String>>,
    pub schedule_kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub interval_minutes: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub daily_hour: Option<Option<u8>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub daily_minute: Option<Option<u8>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub run_at_ms: Option<Option<i64>>,
    pub missed_policy: Option<String>,
    pub enabled: Option<bool>,
}

// ---------------------------------------------------------------------------
// Activity, dreaming history & overview
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationActivity {
    pub id: String,
    pub user_id: String,
    pub agent_id: Option<String>,
    pub goal_id: Option<String>,
    pub job_id: Option<String>,
    /// `zot_goal`, `scheduled_job`, `dreaming`, or `system`.
    pub kind: String,
    pub title: String,
    /// `running`, `queued`, `awaiting_approval`, `deferred`, `completed`, `failed`, `cancelled`, `no_change`.
    pub status: String,
    pub summary: String,
    pub detail: Option<String>,
    pub model: Option<String>,
    pub tokens_used: Option<i64>,
    pub elapsed_ms: Option<i64>,
    pub created_at: String,
    #[serde(default)]
    pub created_at_ms: i64,
    pub finished_at: Option<String>,
    #[serde(default)]
    pub finished_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamMemoryChange {
    /// `created`, `updated`, or `deleted`.
    pub action: String,
    pub memory_id: String,
    pub before_text: Option<String>,
    pub after_text: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamRunRecord {
    pub id: String,
    pub user_id: String,
    /// `applied`, `no_change`, `reverted`, or `failed`.
    pub status: String,
    pub model: Option<String>,
    pub created_count: i64,
    pub updated_count: i64,
    pub deleted_count: i64,
    pub changes: Vec<DreamMemoryChange>,
    pub memory_revision_before: i64,
    pub memory_revision_after: i64,
    pub source_cursor_ms: i64,
    pub created_at: String,
    /// Creation time as Unix epoch milliseconds, so clients can render it in
    /// local time without parsing SQLite's UTC timestamp format.
    #[serde(default)]
    pub created_at_ms: i64,
    pub reverted_at: Option<String>,
    #[serde(default)]
    pub reverted_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDreamRequest {
    pub id: String,
    pub user_id: String,
    pub created_at: String,
    pub reason: String,
    pub source_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationUsageToday {
    pub runs_today: i64,
    pub tokens_today: i64,
    pub active_runs: i64,
}

fn default_model_selection_policy() -> String {
    "configured_only".to_owned()
}

/// Live host resource snapshot surfaced in Automations overview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostResources {
    pub total_memory_bytes: Option<u64>,
    pub available_memory_bytes: Option<u64>,
    pub on_ac_power: Option<bool>,
    pub battery_percent: Option<u8>,
    pub cpu_load_ratio: Option<f64>,
    /// Steady GPU use by any program, when background work waits for an idle host.
    #[serde(default)]
    pub gpu_busy_percent: Option<u8>,
    pub logical_cpus: usize,
    pub loaded_chat_model: Option<String>,
    pub loaded_chat_model_bytes: Option<u64>,
    pub launch_blocked_reason: Option<String>,
}

/// Compact summary of a tool call Zot executed while replying in chat (e.g. `add_task`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZotToolEvent {
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub task_id: Option<String>,
    pub ok: bool,
}

/// One message in a Zot's dedicated chat timeline (user messages, Zot replies,
/// and proactive updates posted by background runs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZotMessage {
    pub id: String,
    pub agent_id: String,
    pub user_id: String,
    /// `user` or `assistant`.
    pub role: String,
    /// `chat`, `proactive`, `task_update`, or `needs_input`.
    pub kind: String,
    pub content: String,
    pub goal_id: Option<String>,
    pub activity_id: Option<String>,
    #[serde(default)]
    pub tool_events: Vec<ZotToolEvent>,
    pub model: Option<String>,
    pub read_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendZotMessageRequest {
    pub content: String,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendZotMessageResponse {
    pub user_message: ZotMessage,
    pub assistant_message: ZotMessage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationsOverview {
    pub host_name: String,
    pub host_instance_id: String,
    pub daemon_version: String,
    pub settings: AutomationSettings,
    /// Host-derived local timezone and UTC offset, so a client can show the
    /// system-derived values without trusting its own clock.
    #[serde(default)]
    pub system_timezone: String,
    #[serde(default)]
    pub system_utc_offset_minutes: i32,
    #[serde(default)]
    pub system_utc_offset: String,
    #[serde(default)]
    pub dream_last_success_ms: Option<i64>,
    #[serde(default)]
    pub dream_last_attempt_ms: Option<i64>,
    #[serde(default)]
    pub host_resources: Option<HostResources>,
    pub memory_preference: Value,
    pub access: EffectiveAgentAccess,
    pub admin_access: Option<AdminAccessSummary>,
    pub agents: Vec<PersistentAgent>,
    pub goals: Vec<PersistentGoal>,
    pub jobs: Vec<ScheduledJob>,
    pub pending_dream: Option<PendingDreamRequest>,
    pub dream_history: Vec<DreamRunRecord>,
    pub activity: Vec<AutomationActivity>,
    pub usage_today: AutomationUsageToday,
    /// Count of unread proactive messages per agent ID.
    #[serde(default)]
    pub unread_counts: HashMap<String, i64>,
    /// Canonical default dreaming prompt so clients share one source of truth.
    #[serde(default)]
    pub default_dream_prompt: String,
    /// Total activity/dream rows available before overview pagination.
    #[serde(default)]
    pub activity_total: i64,
    #[serde(default)]
    pub dream_history_total: i64,
    #[serde(default)]
    pub activity_offset: i64,
    #[serde(default)]
    pub activity_limit: i64,
    #[serde(default)]
    pub dream_history_offset: i64,
    #[serde(default)]
    pub dream_history_limit: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_option_distinguishes_absent_null_and_value() {
        let cleared: UpdateAutomationSettings =
            serde_json::from_str(r#"{"notify_webhook_url": null}"#).unwrap();
        assert_eq!(cleared.notify_webhook_url, Some(None));
        assert_eq!(cleared.fallback_model, None);

        let set: UpdateAutomationSettings =
            serde_json::from_str(r#"{"notify_webhook_url": "https://ntfy.sh/zot"}"#).unwrap();
        assert_eq!(
            set.notify_webhook_url,
            Some(Some("https://ntfy.sh/zot".to_owned()))
        );
    }
}
