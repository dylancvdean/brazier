#![allow(dead_code)]
//! Shared session coordinator: one conversation shared by text chat, voice,
//! and the agent.
//!
//! This is a bounded, synchronous state machine ported from the Electron
//! renderer's `session/coordinator.ts`. It owns conversation binding, turn
//! correlation and response ownership, queueing/superseding, agent task and
//! approval state, voice session lifecycle/claims/echo guards, diagnostics and
//! metrics. I/O and adapter calls are expressed as [`CoordinatorEffect`] values
//! drained by the host, so the state machine stays deterministic and testable.

use crate::domains::voice::config::{VoiceConfig, VoiceSessionTarget};
use crate::domains::voice::routing::{
    self, ContextMessage, TaskState as ContextTaskState, VoiceContext, VoiceContextInput,
};
use anyhow::Result as AnyResult;
use brazier_protocol::execution_location::ExecutionLocation;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

// ---------------------------------------------------------------------------
// Classifiers (ported from interruption.ts / confirmation.ts / echoGuard.ts /
// speculativeTranscript.ts)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Affirmative,
    Negative,
    Unclear,
}

/// Normalize punctuation/case without changing the meaning of a short answer.
fn normalize_confirmation(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    for ch in lower.chars() {
        match ch {
            '.' | '!' | '?' | ':' => out.push(' '),
            _ => out.push(ch),
        }
    }
    // Surround separators with no spaces.
    let out = out
        .replace(" ,", ",")
        .replace(" ;", ";")
        .replace(", ", ",")
        .replace("; ", ";");
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_end_matches(|c| c == ',' || c == ';')
        .trim()
        .to_owned()
}

fn leading_filler(phrase: &str) -> Option<usize> {
    const FILLERS: &[&str] = &[
        "okay so", "um", "uh", "er", "well", "so", "right", "hey", "hmm",
    ];
    for filler in FILLERS {
        if let Some(rest) = phrase.strip_prefix(filler) {
            if rest.starts_with(',') || rest.starts_with(';') || rest.starts_with(' ') {
                let mut consumed = filler.len();
                let bytes = rest.as_bytes();
                if bytes.first().is_some_and(|b| *b == b',' || *b == b';') {
                    consumed += 1;
                    if bytes.get(1) == Some(&b' ') {
                        consumed += 1;
                    }
                } else {
                    let trimmed = rest.trim_start();
                    consumed += rest.len() - trimmed.len();
                }
                return Some(consumed);
            }
        }
    }
    None
}

pub fn classify_confirmation(text: &str) -> Confirmation {
    const AFFIRMATIVE: &[&str] = &[
        "yes",
        "yes please",
        "yeah",
        "yep",
        "yup",
        "sure",
        "ok",
        "okay",
        "go ahead",
        "go for it",
        "do it",
        "please do",
        "approve",
        "approved",
        "allow it",
        "allow",
        "confirm",
        "confirmed",
        "affirmative",
        "that is correct",
        "that's correct",
        "correct",
    ];
    const NEGATIVE: &[&str] = &[
        "no",
        "no thanks",
        "no thank you",
        "nope",
        "nah",
        "stop",
        "cancel",
        "deny",
        "denied",
        "refuse",
        "reject",
        "do not",
        "don't",
        "do not do that",
        "don't do that",
        "never mind",
        "nevermind",
        "wait",
        "hold on",
        "negative",
        "abort",
    ];
    let mut phrase = normalize_confirmation(text);
    while let Some(consumed) = leading_filler(&phrase) {
        phrase = phrase[consumed..].to_owned();
    }
    for suffix in [" please", " thanks", " thank you", " brazier"] {
        if let Some(rest) = phrase.strip_suffix(suffix) {
            phrase = rest.trim().to_owned();
        }
    }
    if phrase.is_empty() {
        return Confirmation::Unclear;
    }
    let normalized = phrase.replace(" and ", ",").replace(" then ", ",");
    let parts: Vec<&str> = normalized
        .split([',', ';'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Confirmation::Unclear;
    }
    if parts.iter().all(|part| NEGATIVE.contains(part)) {
        return Confirmation::Negative;
    }
    if parts.iter().all(|part| AFFIRMATIVE.contains(part)) {
        return Confirmation::Affirmative;
    }
    Confirmation::Unclear
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UtteranceIntent {
    StopSpeaking,
    CancelTask,
    Correction,
    FollowUp,
    NewRequest,
}

pub fn is_control_intent(intent: UtteranceIntent) -> bool {
    matches!(
        intent,
        UtteranceIntent::StopSpeaking | UtteranceIntent::CancelTask
    )
}

fn utterance_words(text: &str) -> Vec<String> {
    let normalized = text.to_lowercase().replace('’', "'").replace("n't", "nt");
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in normalized.chars() {
        if ch.is_alphanumeric() || ch == '\'' {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn has_phrase(words: &[String], phrase: &str) -> bool {
    let needle = phrase.split_whitespace().collect::<Vec<_>>();
    if needle.is_empty() || needle.len() > words.len() {
        return false;
    }
    words
        .windows(needle.len())
        .any(|window| window.iter().zip(&needle).all(|(a, b)| a == b))
}

fn has_any_phrase(words: &[String], phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| has_phrase(words, phrase))
}

pub fn classify_utterance(transcript: &str, task_active: bool) -> UtteranceIntent {
    let normalized = transcript
        .to_lowercase()
        .replace('’', "'")
        .replace("don't", "dont");
    let text = normalized.trim();
    if text.is_empty() {
        return UtteranceIntent::FollowUp;
    }
    let words = utterance_words(text);
    // "cancel" with an explicit object or at the end of the utterance.
    let cancel_verb = words.iter().position(|word| word == "cancel");
    if let Some(index) = cancel_verb {
        let after = &words[index + 1..];
        if after.is_empty()
            || after.first().is_some_and(|word| {
                *word == "that" || *word == "it" || *word == "this" || *word == "the"
            })
        {
            return UtteranceIntent::CancelTask;
        }
    }
    if has_phrase(&words, "never mind")
        || has_phrase(&words, "nevermind")
        || has_phrase(&words, "forget it")
        || has_phrase(&words, "forget that")
        || has_phrase(&words, "dont bother")
        || has_phrase(&words, "dont do it")
        || has_phrase(&words, "dont do that")
        || has_phrase(&words, "stop working on that")
        || has_phrase(&words, "stop working on it")
        || has_phrase(&words, "stop working on this")
    {
        return UtteranceIntent::CancelTask;
    }
    for verb in ["stop", "abort", "kill"] {
        if let Some(index) = words.iter().position(|word| word == verb) {
            let rest = &words[index + 1..];
            let rest = if rest.first().is_some_and(|word| word == "the") {
                &rest[1..]
            } else {
                rest
            };
            if rest.first().is_some_and(|word| {
                matches!(
                    word.as_str(),
                    "task" | "run" | "job" | "build" | "command" | "agent" | "work"
                )
            }) {
                return UtteranceIntent::CancelTask;
            }
        }
    }

    if has_phrase(&words, "stop talking")
        || has_phrase(&words, "stop speaking")
        || has_phrase(&words, "stop reading")
        || has_phrase(&words, "be quiet")
        || has_phrase(&words, "quiet down")
        || has_phrase(&words, "shut up")
        || has_phrase(&words, "that's enough")
        || words.last().is_some_and(|word| word == "stop")
    {
        return UtteranceIntent::StopSpeaking;
    }
    if has_phrase(&words, "hold on")
        || has_phrase(&words, "one second")
        || has_phrase(&words, "one moment")
        || has_phrase(&words, "hang on")
        || words.last().is_some_and(|word| word == "wait")
    {
        return UtteranceIntent::StopSpeaking;
    }
    if has_phrase(&words, "skip that")
        || has_phrase(&words, "skip it")
        || has_phrase(&words, "skip ahead")
        || words.iter().any(|word| word == "shush" || word == "hush")
    {
        return UtteranceIntent::StopSpeaking;
    }

    let stripped = normalized.trim_start();
    let starts_correction = stripped.starts_with("no,")
        || stripped.starts_with("no.")
        || stripped.starts_with("no ")
        || stripped.starts_with("nope")
        || stripped.starts_with("not that");
    if starts_correction
        || has_phrase(&words, "i meant")
        || has_phrase(&words, "i said")
        || has_phrase(&words, "that's not right")
        || has_phrase(&words, "that's not wrong")
        || has_phrase(&words, "that's not correct")
        || has_phrase(&words, "that's the right")
        || has_phrase(&words, "that's the wrong")
        || has_phrase(&words, "that's the correct")
        || has_phrase(&words, "actually i")
        || has_phrase(&words, "actually the")
        || has_phrase(&words, "actually it")
        || has_phrase(&words, "actually use")
        || has_phrase(&words, "actually check")
        || has_phrase(&words, "actually look")
    {
        return UtteranceIntent::Correction;
    }
    // "not the Metal one, the Vulkan one"
    if let Some(start) = normalized.find("not the ")
        && normalized[start..].len() <= 40
        && normalized[start..].contains(", the ")
    {
        return UtteranceIntent::Correction;
    }

    if task_active
        && (has_any_phrase(
            &words,
            &["while that", "while it", "while this", "while you"],
        ) || has_any_phrase(
            &words,
            &[
                "how's that",
                "how's it",
                "how's the",
                "hows that",
                "hows it",
                "how is that",
                "how is it",
                "how is the",
            ],
        ) || has_any_phrase(
            &words,
            &[
                "is it done",
                "is it finished",
                "is it working",
                "is it running",
            ],
        ) || has_any_phrase(&words, &["any luck", "any progress"])
            || has_any_phrase(&words, &["what about", "what else"])
            || has_any_phrase(&words, &["and then", "and also"]))
    {
        return UtteranceIntent::FollowUp;
    }
    if task_active {
        UtteranceIntent::FollowUp
    } else {
        UtteranceIntent::NewRequest
    }
}

fn words_for_echo(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in text.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

pub fn is_echo_of_spoken_text(transcript: &str, spoken: Option<&str>) -> bool {
    let Some(spoken) = spoken.filter(|spoken| !spoken.is_empty()) else {
        return false;
    };
    let heard = words_for_echo(transcript);
    let said = words_for_echo(spoken);
    if heard.is_empty() || said.is_empty() {
        return false;
    }
    if heard.len() as f64 > said.len() as f64 * 1.5 {
        return false;
    }
    let mut remaining = HashMap::new();
    for word in said {
        *remaining.entry(word).or_insert(0usize) += 1;
    }
    let mut matched = 0usize;
    for word in &heard {
        if let Some(count) = remaining.get_mut(word)
            && *count > 0
        {
            *count -= 1;
            matched += 1;
        }
    }
    matched as f64 / heard.len() as f64 >= 0.8
}

pub fn is_too_thin_to_submit(transcript: &str) -> bool {
    let cleaned = transcript
        .to_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch == ' ' || ch == '\'' {
                ch
            } else {
                ' '
            }
        })
        .collect::<String>();
    let cleaned = cleaned.trim();
    if cleaned.chars().count() < 2 {
        return true;
    }
    const FILLER: &[&str] = &[
        "uh", "um", "erm", "hmm", "mm", "mhm", "ah", "oh", "eh", "huh", "er",
    ];
    cleaned
        .split_whitespace()
        .all(|word| FILLER.contains(&word))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeculativeTranscript {
    pub utterance_id: String,
    pub voiced_frames: u64,
    pub sample_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedUtterance {
    pub id: String,
    pub voiced_frames: u64,
    pub sample_count: u64,
}

pub fn covers_utterance(
    speculative: Option<&SpeculativeTranscript>,
    utterance: &ClosedUtterance,
) -> bool {
    speculative.is_some_and(|speculative| {
        speculative.utterance_id == utterance.id
            && speculative.voiced_frames == utterance.voiced_frames
            && speculative.sample_count == utterance.sample_count
    })
}

// ---------------------------------------------------------------------------
// Shared conversation types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationRole {
    User,
    Assistant,
    Tool,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageSource {
    UserText,
    UserVoice,
    AssistantChat,
    AssistantAgent,
    AssistantVoice,
    Tool,
    System,
}

impl MessageSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserText => "user_text",
            Self::UserVoice => "user_voice",
            Self::AssistantChat => "assistant_chat",
            Self::AssistantAgent => "assistant_agent",
            Self::AssistantVoice => "assistant_voice",
            Self::Tool => "tool",
            Self::System => "system",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStatus {
    Partial,
    Final,
    Cancelled,
    Superseded,
    Failed,
}

impl MessageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Partial => "partial",
            Self::Final => "final",
            Self::Cancelled => "cancelled",
            Self::Superseded => "superseded",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConversationMessage {
    pub id: String,
    pub conversation_id: String,
    pub role: ConversationRole,
    pub source: MessageSource,
    pub content: String,
    pub created_at: u64,
    pub correlation_id: Option<String>,
    pub status: MessageStatus,
    pub metadata: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseOwner {
    Chat,
    Agent,
}

impl ResponseOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Agent => "agent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseStatus {
    Pending,
    Running,
    Delivered,
    Cancelled,
    Failed,
    Superseded,
}

impl ResponseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Superseded => "superseded",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResponseState {
    pub correlation_id: String,
    pub owner: ResponseOwner,
    pub status: ResponseStatus,
    pub cancellable: bool,
    pub authoritative_message_id: Option<String>,
    pub origin_source: MessageSource,
    pub user_text: String,
    pub utterance_id: Option<String>,
    pub user_message_id: Option<String>,
    pub created_at: u64,
    pub started_at: Option<u64>,
    pub finalized_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskState {
    pub correlation_id: String,
    pub label: String,
    pub status: TaskStatus,
    pub active_tool: Option<String>,
    pub confirmed_results: Vec<String>,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueuedTurn {
    pub correlation_id: String,
    pub text: String,
    pub source: MessageSource,
    pub user_message_id: String,
    pub queued_at: u64,
    pub supersedes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    pub approval_id: String,
    pub correlation_id: String,
    pub tool: String,
    pub summary: String,
    pub risk: String,
    pub environment: String,
    pub execution_location: ExecutionLocation,
    pub asked_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceStatus {
    Off,
    Starting,
    Live,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hearing {
    Idle,
    Speaking,
    Transcribing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureSnapshot {
    pub frames: u64,
    pub peak: f32,
    pub status: String,
    pub gate: f32,
    pub noise_floor: f32,
    pub vad: String,
    pub speech_probability: Option<f32>,
    pub vad_queue_lag_ms: f64,
    pub vad_inference_ms: f64,
    pub vad_inference_p95_ms: f64,
    pub vad_queue_lag_p95_ms: f64,
    pub vad_processed_windows: u64,
}

impl Default for CaptureSnapshot {
    fn default() -> Self {
        Self {
            frames: 0,
            peak: 0.0,
            status: String::new(),
            gate: 0.0,
            noise_floor: 0.0,
            vad: "energy-fallback".into(),
            speech_probability: None,
            vad_queue_lag_ms: 0.0,
            vad_inference_ms: 0.0,
            vad_inference_p95_ms: 0.0,
            vad_queue_lag_p95_ms: 0.0,
            vad_processed_windows: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptionCost {
    pub engine: String,
    pub utterances: u64,
    pub last_ms: f64,
    pub average_ms: i64,
    pub average_wait_ms: i64,
    pub started_at_pause: u64,
    pub real_time_factor: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoordinatorSnapshot {
    pub conversation_id: Option<String>,
    pub agent_session_id: Option<String>,
    pub voice_session_id: Option<String>,
    pub voice_status: VoiceStatus,
    pub voice_error: Option<String>,
    pub messages: Vec<ConversationMessage>,
    pub responses: Vec<ResponseState>,
    pub active_correlation_id: Option<String>,
    pub queue: Vec<QueuedTurn>,
    pub task: Option<TaskState>,
    pub summary: String,
    pub streaming_text: String,
    pub partial_transcript: String,
    pub voice_model_text: String,
    pub hearing: Hearing,
    pub capture: CaptureSnapshot,
    pub transcription: Vec<TranscriptionCost>,
    pub pending_approval: Option<PendingApproval>,
    pub notice: Option<String>,
}

// ---------------------------------------------------------------------------
// Session events, diagnostics, metrics
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEventType {
    UserTextSubmitted,
    UserVoicePartial,
    UserVoiceTranscribed,
    UserVoiceFinal,
    AgentRequested,
    AgentStarted,
    AgentStatusUpdated,
    AgentResponsePartial,
    AgentResponseFinal,
    AgentFailed,
    ToolStarted,
    ToolCompleted,
    ToolFailed,
    ResponseCancelRequested,
    SessionSummaryUpdated,
    VoiceSessionRenewed,
    ApprovalRequired,
    ApprovalDecided,
    ApprovalUnclear,
}

impl SessionEventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserTextSubmitted => "USER_TEXT_SUBMITTED",
            Self::UserVoicePartial => "USER_VOICE_PARTIAL",
            Self::UserVoiceTranscribed => "USER_VOICE_TRANSCRIBED",
            Self::UserVoiceFinal => "USER_VOICE_FINAL",
            Self::AgentRequested => "AGENT_REQUESTED",
            Self::AgentStarted => "AGENT_STARTED",
            Self::AgentStatusUpdated => "AGENT_STATUS_UPDATED",
            Self::AgentResponsePartial => "AGENT_RESPONSE_PARTIAL",
            Self::AgentResponseFinal => "AGENT_RESPONSE_FINAL",
            Self::AgentFailed => "AGENT_FAILED",
            Self::ToolStarted => "TOOL_STARTED",
            Self::ToolCompleted => "TOOL_COMPLETED",
            Self::ToolFailed => "TOOL_FAILED",
            Self::ResponseCancelRequested => "RESPONSE_CANCEL_REQUESTED",
            Self::SessionSummaryUpdated => "SESSION_SUMMARY_UPDATED",
            Self::VoiceSessionRenewed => "VOICE_SESSION_RENEWED",
            Self::ApprovalRequired => "APPROVAL_REQUIRED",
            Self::ApprovalDecided => "APPROVAL_DECIDED",
            Self::ApprovalUnclear => "APPROVAL_UNCLEAR",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSource {
    Chat,
    Voice,
    Agent,
    Coordinator,
}

impl EventSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Voice => "voice",
            Self::Agent => "agent",
            Self::Coordinator => "coordinator",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionEvent {
    pub event_id: String,
    pub conversation_id: String,
    pub correlation_id: String,
    pub timestamp: u64,
    pub source: EventSource,
    pub event_type: SessionEventType,
    pub payload: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticEventType {
    Session(SessionEventType),
    DuplicateIgnored,
    VoiceClaimRejected,
    VoiceSessionError,
}

impl DiagnosticEventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session(event) => event.as_str(),
            Self::DuplicateIgnored => "DUPLICATE_IGNORED",
            Self::VoiceClaimRejected => "VOICE_CLAIM_REJECTED",
            Self::VoiceSessionError => "VOICE_SESSION_ERROR",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticRecord {
    pub conversation_id: String,
    pub correlation_id: String,
    pub event_type: DiagnosticEventType,
    pub source: EventSource,
    pub response_owner: Option<ResponseOwner>,
    pub agent_run_status: Option<ResponseStatus>,
    pub voice_session_id: Option<String>,
    pub timestamp: u64,
    pub latency_ms: Option<u64>,
    pub error_category: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionMetrics {
    pub transcript_texts: Vec<String>,
    pub transcript_wait_ms: Vec<f64>,
    pub transcript_to_agent_start_ms: Vec<u64>,
    pub response_to_speech_start_ms: Vec<u64>,
    pub interrupt_to_speech_stop_ms: Vec<u64>,
    pub duplicate_events_ignored: usize,
    pub voice_session_renewals: usize,
    pub agent_tasks_cancelled_by_interruption: usize,
    pub voice_claims_rejected: usize,
    pub approvals_spoken_approved: usize,
    pub approvals_spoken_denied: usize,
    pub approvals_unclear: usize,
}

const DEDUPE_CAPACITY: usize = 512;

#[derive(Clone, Debug, Default)]
pub struct SessionEventLog {
    seen: HashSet<String>,
    seen_order: VecDeque<String>,
    history: VecDeque<SessionEvent>,
    duplicates: usize,
}

impl SessionEventLog {
    pub fn emit(&mut self, event: SessionEvent, dedupe_key: Option<&str>) -> bool {
        let key = dedupe_key.unwrap_or(&event.event_id).to_owned();
        if self.seen.contains(&key) {
            self.duplicates += 1;
            return false;
        }
        self.remember(&key);
        self.history.push_back(event);
        while self.history.len() > DEDUPE_CAPACITY {
            self.history.pop_front();
        }
        true
    }

    pub fn has_seen(&self, key: &str) -> bool {
        self.seen.contains(key)
    }

    pub fn remember(&mut self, key: &str) {
        self.seen.insert(key.to_owned());
        self.seen_order.push_back(key.to_owned());
        while self.seen_order.len() > DEDUPE_CAPACITY {
            if let Some(evicted) = self.seen_order.pop_front() {
                self.seen.remove(&evicted);
            }
        }
    }

    pub fn duplicate_count(&self) -> usize {
        self.duplicates
    }

    pub fn recent(&self, limit: usize) -> Vec<SessionEvent> {
        let skip = self.history.len().saturating_sub(limit);
        self.history.iter().skip(skip).cloned().collect()
    }

    pub fn events_of_type(&self, event_type: SessionEventType) -> Vec<SessionEvent> {
        self.history
            .iter()
            .filter(|event| event.event_type == event_type)
            .cloned()
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Adapter-facing events & coordinator effects
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum AgentCoordinatorEvent {
    RunStarted {
        correlation_id: String,
    },
    StatusUpdated {
        correlation_id: String,
        status: String,
        active_tool: Option<String>,
    },
    ResponsePartial {
        correlation_id: String,
        delta: String,
    },
    ResponseFinal {
        correlation_id: String,
        text: String,
    },
    ApprovalRequired {
        correlation_id: String,
        approval_id: String,
        tool: String,
        summary: String,
        risk: String,
        environment: String,
        execution_location: ExecutionLocation,
    },
    ApprovalResolved {
        correlation_id: String,
        approval_id: String,
    },
    ToolStarted {
        correlation_id: String,
        tool_call_id: String,
        tool: String,
    },
    ToolCompleted {
        correlation_id: String,
        tool_call_id: String,
        tool: String,
        outcome: String,
    },
    ToolFailed {
        correlation_id: String,
        tool_call_id: String,
        tool: String,
        error: String,
    },
    RunFailed {
        correlation_id: String,
        error: String,
    },
    RunCancelled {
        correlation_id: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CoordinatorVoiceEvent {
    UserSpeechStarted {
        utterance_id: String,
    },
    CaptureLevel {
        frames: u64,
        peak: f32,
        status: String,
        gate: f32,
        noise_floor: f32,
        vad: String,
        speech_probability: Option<f32>,
        vad_queue_lag_ms: f64,
        vad_inference_ms: f64,
        vad_inference_p95_ms: f64,
        vad_queue_lag_p95_ms: f64,
        vad_processed_windows: u64,
    },
    TranscriptionStarted {
        utterance_id: String,
    },
    TranscriptionMeasured {
        utterance_id: String,
        engine: String,
        round_trip_ms: f64,
        waited_ms: f64,
        engine_ms: Option<f64>,
        audio_seconds: f64,
        started_at_pause: bool,
    },
    TranscriptionEmpty {
        utterance_id: String,
        reason: Option<String>,
    },
    UtteranceDiscarded {
        utterance_id: String,
    },
    UserTranscriptPartial {
        utterance_id: String,
        text: String,
    },
    UserTranscriptFinal {
        utterance_id: String,
        text: String,
    },
    ModelText {
        text: String,
    },
    SessionError {
        error: String,
        fatal: bool,
    },
    SessionLimitApproaching {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CoordinatorEffect {
    AppendMessage {
        conversation_id: String,
        message: ConversationMessage,
    },
    PatchMessage {
        conversation_id: String,
        message_id: String,
        status: Option<MessageStatus>,
        metadata: Value,
    },
    MarkMessageCancelled {
        message_id: String,
    },
    ShowStatus(Option<String>),
    PersistSummary {
        conversation_id: String,
        summary: String,
    },
    ChatResponseStarted {
        correlation_id: String,
        text: String,
    },
    ChatResponsePartial {
        correlation_id: String,
        delta: String,
    },
    ChatResponseCancelled {
        correlation_id: String,
    },
    AgentSubmit {
        correlation_id: String,
        text: String,
        source: MessageSource,
        supersedes: Option<String>,
    },
    AgentCancel {
        correlation_id: String,
        scope: Option<String>,
    },
    AgentDecideApproval {
        approval: PendingApproval,
        decision: String,
        note: Option<String>,
        via: String,
    },
    VoiceStopSpeaking,
    VoiceSetModelAudioEnabled(bool),
    VoiceStartSession {
        generation: u64,
        context: VoiceContext,
        renewal_reason: Option<String>,
        previous_voice_session_id: Option<String>,
    },
    VoiceEndSession,
    VoiceUpdateContext {
        context: VoiceContext,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum ApprovalCompletion {
    Spoken {
        pending: PendingApproval,
        decision: String,
        via: String,
    },
    Ui {
        pending: PendingApproval,
        decision: String,
    },
}

// ---------------------------------------------------------------------------
// Coordinator
// ---------------------------------------------------------------------------

pub struct SessionCoordinator {
    pub events: SessionEventLog,
    config: VoiceConfig,
    persona: String,
    chat_available: bool,

    conversation_id: Option<String>,
    agent_session_id: Option<String>,
    messages: Vec<ConversationMessage>,
    responses: Vec<ResponseState>,
    active_correlation_id: Option<String>,
    queue: VecDeque<QueuedTurn>,
    task: Option<TaskState>,
    summary: String,
    streaming_text: String,
    partial_transcript: String,
    voice_model_text: String,
    last_spoken_text: Option<String>,

    voice_session_id: Option<String>,
    voice_started_at: u64,
    voice_status: VoiceStatus,
    voice_error: Option<String>,
    notice: Option<String>,
    hearing: Hearing,
    capture: CaptureSnapshot,
    transcription: Vec<(String, TranscriptionTotals)>,
    pending_approval: Option<PendingApproval>,
    pending_renewal: Option<String>,
    renewal_generation: Option<(u64, String, Option<String>)>,
    voice_generation: u64,
    attach_generation: u64,
    persona_plex_held_for_routing: bool,
    voice_output_stopped: bool,
    approval_completions: Vec<ApprovalCompletion>,

    clock: u64,
    id_counters: HashMap<String, u64>,
    metrics_state: SessionMetrics,
    turn_started_at: HashMap<String, u64>,
    diagnostics: Vec<DiagnosticRecord>,
    effects: Vec<CoordinatorEffect>,
}

#[derive(Clone, Debug, Default)]
struct TranscriptionTotals {
    utterances: u64,
    last_ms: f64,
    total_ms: f64,
    total_waited_ms: f64,
    total_audio_seconds: f64,
    started_at_pause: u64,
}

#[derive(Default)]
pub struct CoordinatorBuilder {
    config: VoiceConfig,
    persona: Option<String>,
    chat_available: bool,
}

impl SessionCoordinator {
    pub fn new(config: VoiceConfig) -> Self {
        Self::with_persona(config, "You are a helpful assistant.")
    }

    pub fn with_persona(config: VoiceConfig, persona: &str) -> Self {
        Self {
            events: SessionEventLog::default(),
            config,
            persona: persona.to_owned(),
            chat_available: true,
            conversation_id: None,
            agent_session_id: None,
            messages: Vec::new(),
            responses: Vec::new(),
            active_correlation_id: None,
            queue: VecDeque::new(),
            task: None,
            summary: String::new(),
            streaming_text: String::new(),
            partial_transcript: String::new(),
            voice_model_text: String::new(),
            last_spoken_text: None,
            voice_session_id: None,
            voice_started_at: 0,
            voice_status: VoiceStatus::Off,
            voice_error: None,
            notice: None,
            hearing: Hearing::Idle,
            capture: CaptureSnapshot::default(),
            transcription: Vec::new(),
            pending_approval: None,
            pending_renewal: None,
            renewal_generation: None,
            voice_generation: 0,
            attach_generation: 0,
            persona_plex_held_for_routing: false,
            voice_output_stopped: false,
            approval_completions: Vec::new(),
            clock: 0,
            id_counters: HashMap::new(),
            metrics_state: SessionMetrics::default(),
            turn_started_at: HashMap::new(),
            diagnostics: Vec::new(),
            effects: Vec::new(),
        }
    }

    // --- Test / host control seams -----------------------------------------

    pub fn set_clock(&mut self, now: u64) {
        self.clock = now;
    }

    pub fn advance_clock(&mut self, ms: u64) {
        self.clock = self.clock.saturating_add(ms);
    }

    pub fn now(&self) -> u64 {
        self.clock
    }

    pub fn set_chat_available(&mut self, available: bool) {
        self.chat_available = available;
    }

    pub fn set_persona(&mut self, persona: &str) {
        self.persona = persona.to_owned();
    }

    pub fn config(&self) -> &VoiceConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: VoiceConfig) {
        let previous = self.config.clone();
        let prompt_changed = (previous.voice_session_target == VoiceSessionTarget::Neither)
            != (config.voice_session_target == VoiceSessionTarget::Neither)
            || previous.voice_background_routing != config.voice_background_routing;
        let target_changed = previous.voice_session_target != config.voice_session_target;
        self.config = config;
        if prompt_changed {
            if self.voice_session_id.is_some() {
                self.apply_audio_ownership();
                self.request_renewal("voice routing settings changed");
            } else {
                self.apply_audio_ownership();
            }
        } else if target_changed {
            self.apply_audio_ownership();
        }
    }

    pub fn set_agent_session(&mut self, session_id: Option<String>) {
        self.agent_session_id = session_id;
    }

    pub fn attached_agent_session_id(&self) -> Option<&str> {
        self.agent_session_id.as_deref()
    }

    pub fn drain_effects(&mut self) -> Vec<CoordinatorEffect> {
        std::mem::take(&mut self.effects)
    }

    pub fn take_effects(&mut self) -> Vec<CoordinatorEffect> {
        self.drain_effects()
    }

    pub fn diagnostics(&self) -> &[DiagnosticRecord] {
        &self.diagnostics
    }

    fn effect(&mut self, effect: CoordinatorEffect) {
        self.effects.push(effect);
    }

    fn new_id(&mut self, prefix: &str) -> String {
        let counter = self.id_counters.entry(prefix.to_owned()).or_insert(0);
        *counter += 1;
        format!("{prefix}-{counter}")
    }

    // --- Lifecycle ---------------------------------------------------------

    pub fn attach(
        &mut self,
        conversation_id: &str,
        messages: Vec<ConversationMessage>,
        summary: Option<String>,
        agent_session_id: Option<String>,
    ) {
        self.attach_generation += 1;
        let same = self.conversation_id.as_deref() == Some(conversation_id);
        if same {
            if !messages.is_empty() {
                self.messages = messages;
            }
            if let Some(summary) = summary {
                self.summary = summary;
            }
            if agent_session_id.is_some() {
                self.agent_session_id = agent_session_id;
            }
            return;
        }
        self.conversation_id = Some(conversation_id.to_owned());
        self.abandon_active_work();
        self.messages = messages;
        self.summary = summary.unwrap_or_default();
        self.agent_session_id = agent_session_id;
        self.voice_model_text.clear();
        self.last_spoken_text = None;
        self.hearing = Hearing::Idle;
        if matches!(self.voice_status, VoiceStatus::Live | VoiceStatus::Starting) {
            self.request_renewal("conversation changed");
        }
    }

    pub fn attach_generation(&self) -> u64 {
        self.attach_generation
    }

    /// Rebind the conversation id without cancelling in-flight work. Used when
    /// the daemon assigns an id to a conversation started locally.
    pub fn retarget_conversation(&mut self, conversation_id: &str) {
        if self.conversation_id.as_deref() == Some(conversation_id) {
            return;
        }
        self.conversation_id = Some(conversation_id.to_owned());
        for message in &mut self.messages {
            message.conversation_id = conversation_id.to_owned();
        }
    }

    /// Mark the coordinator's voice view live for hosts whose audio session is
    /// managed outside this state machine.
    pub fn note_voice_live(&mut self) {
        if self.voice_status != VoiceStatus::Live {
            self.voice_status = VoiceStatus::Live;
            if self.voice_session_id.is_none() {
                self.voice_session_id = Some("desktop-voice".into());
            }
        }
    }

    pub fn note_voice_off(&mut self) {
        self.voice_status = VoiceStatus::Off;
        self.voice_session_id = None;
        self.hearing = Hearing::Idle;
        self.partial_transcript.clear();
    }

    /// Register an agent run the host already submitted externally (GPUI's
    /// agent workspace / routed voice), mapping its correlation for events.
    pub fn track_external_agent_started(
        &mut self,
        correlation_id: &str,
        text: &str,
        source: MessageSource,
    ) {
        if self.conversation_id.is_none() {
            self.conversation_id = Some("external".into());
        }
        let user_id = self.new_id("msg");
        let message = ConversationMessage {
            id: user_id.clone(),
            conversation_id: self.conversation_id.clone().unwrap_or_default(),
            role: ConversationRole::User,
            source,
            content: text.to_owned(),
            created_at: self.clock,
            correlation_id: Some(correlation_id.to_owned()),
            status: MessageStatus::Final,
            metadata: Value::Null,
        };
        self.record_message(message);
        self.responses.push(ResponseState {
            correlation_id: correlation_id.to_owned(),
            owner: ResponseOwner::Agent,
            status: ResponseStatus::Running,
            cancellable: true,
            authoritative_message_id: None,
            origin_source: source,
            user_text: text.to_owned(),
            utterance_id: None,
            user_message_id: Some(user_id),
            created_at: self.clock,
            started_at: Some(self.clock),
            finalized_at: None,
        });
        if let Some(active) = self.active_correlation_id.clone()
            && active != correlation_id
            && let Some(previous) = self.response_mut(&active)
            && previous.status != ResponseStatus::Delivered
        {
            previous.status = ResponseStatus::Running;
        }
        self.active_correlation_id = Some(correlation_id.to_owned());
        self.streaming_text.clear();
        self.task = Some(TaskState {
            correlation_id: correlation_id.to_owned(),
            label: "Agent task".into(),
            status: TaskStatus::Running,
            active_tool: None,
            confirmed_results: Vec::new(),
            updated_at: self.clock,
        });
    }

    fn abandon_active_work(&mut self) {
        let queued = std::mem::take(&mut self.queue);
        for turn in queued {
            if let Some(response) = self.response_mut(&turn.correlation_id)
                && response.status != ResponseStatus::Delivered
            {
                response.status = ResponseStatus::Cancelled;
                response.cancellable = false;
            }
        }
        let active = self.active_correlation_id.take();
        self.pending_approval = None;
        self.streaming_text.clear();
        self.partial_transcript.clear();
        self.hearing = Hearing::Idle;
        self.release_persona_plex_routing_hold();
        if let Some(active) = active {
            let owner = self.response(&active).map(|response| response.owner);
            if let Some(response) = self.response_mut(&active)
                && response.status != ResponseStatus::Delivered
            {
                response.status = ResponseStatus::Cancelled;
                response.cancellable = false;
            }
            match owner {
                Some(ResponseOwner::Agent) => self.effect(CoordinatorEffect::AgentCancel {
                    correlation_id: active,
                    scope: None,
                }),
                Some(ResponseOwner::Chat) => {
                    self.effect(CoordinatorEffect::ChatResponseCancelled {
                        correlation_id: active,
                    })
                }
                None => {}
            }
        }
        self.responses.clear();
        self.task = None;
    }

    pub fn sync_messages(
        &mut self,
        conversation_id: &str,
        messages: Vec<ConversationMessage>,
        summary: Option<String>,
    ) {
        if self.conversation_id.as_deref() != Some(conversation_id) {
            return;
        }
        self.messages = messages;
        if let Some(summary) = summary {
            self.summary = summary;
        }
    }

    pub fn snapshot(&self) -> CoordinatorSnapshot {
        CoordinatorSnapshot {
            conversation_id: self.conversation_id.clone(),
            agent_session_id: self.agent_session_id.clone(),
            voice_session_id: self.voice_session_id.clone(),
            voice_status: self.voice_status,
            voice_error: self.voice_error.clone(),
            messages: self.messages.clone(),
            responses: self.responses.clone(),
            active_correlation_id: self.active_correlation_id.clone(),
            queue: self.queue.iter().cloned().collect(),
            task: self.task.clone(),
            summary: self.summary.clone(),
            streaming_text: self.streaming_text.clone(),
            partial_transcript: self.partial_transcript.clone(),
            voice_model_text: self.voice_model_text.clone(),
            hearing: self.hearing,
            capture: self.capture.clone(),
            transcription: self
                .transcription
                .iter()
                .map(|(engine, totals)| TranscriptionCost {
                    engine: engine.clone(),
                    utterances: totals.utterances,
                    last_ms: totals.last_ms,
                    average_ms: (totals.total_ms / totals.utterances.max(1) as f64).round() as i64,
                    average_wait_ms: (totals.total_waited_ms / totals.utterances.max(1) as f64)
                        .round() as i64,
                    started_at_pause: totals.started_at_pause,
                    real_time_factor: if totals.total_audio_seconds > 0.0 {
                        totals.total_ms / 1000.0 / totals.total_audio_seconds
                    } else {
                        0.0
                    },
                })
                .collect(),
            pending_approval: self.pending_approval.clone(),
            notice: self.notice.clone(),
        }
    }

    pub fn metrics(&self) -> SessionMetrics {
        let mut metrics = self.metrics_state.clone();
        metrics.duplicate_events_ignored =
            self.metrics_state.duplicate_events_ignored + self.events.duplicate_count();
        metrics
    }

    fn report(&mut self, status: Option<String>) {
        self.notice = status.clone();
        self.effect(CoordinatorEffect::ShowStatus(status));
    }

    // --- Submission --------------------------------------------------------

    pub fn submit_text(&mut self, text: &str, interrupt: bool) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let correlation_id = self.new_id("turn");
        self.emit(
            SessionEventType::UserTextSubmitted,
            &correlation_id,
            EventSource::Chat,
            json!({ "text": trimmed }),
            None,
        );
        self.submit_turn(SubmitTurn {
            correlation_id,
            text: trimmed.to_owned(),
            source: MessageSource::UserText,
            utterance_id: None,
            supersedes: None,
            interrupt,
            record_user_message: true,
        })
    }

    /// Submit a typed turn with a host-chosen correlation id (e.g. a GPUI turn UUID).
    pub fn submit_text_with_id(
        &mut self,
        correlation_id: &str,
        text: &str,
        interrupt: bool,
    ) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.emit(
            SessionEventType::UserTextSubmitted,
            correlation_id,
            EventSource::Chat,
            json!({ "text": trimmed }),
            None,
        );
        self.submit_turn(SubmitTurn {
            correlation_id: correlation_id.to_owned(),
            text: trimmed.to_owned(),
            source: MessageSource::UserText,
            utterance_id: None,
            supersedes: None,
            interrupt,
            record_user_message: true,
        })
    }

    pub fn clear_queued_turns(&mut self) {
        let queued = std::mem::take(&mut self.queue);
        for turn in queued {
            if let Some(response) = self.response_mut(&turn.correlation_id)
                && response.status == ResponseStatus::Pending
            {
                response.status = ResponseStatus::Cancelled;
                response.cancellable = false;
            }
            self.effect(CoordinatorEffect::MarkMessageCancelled {
                message_id: turn.user_message_id.clone(),
            });
            self.patch_message(
                &turn.user_message_id,
                None,
                json!({ "queued": false, "cancelled": true }),
            );
        }
    }

    fn submit_turn(&mut self, input: SubmitTurn) -> Option<String> {
        let Some(conversation_id) = self.conversation_id.clone() else {
            self.release_persona_plex_routing_hold();
            self.report(Some(
                "No conversation is open, so that turn was not recorded.".into(),
            ));
            return None;
        };

        let user_message = if input.record_user_message {
            let id = self.new_id("msg");
            let message = ConversationMessage {
                id,
                conversation_id,
                role: ConversationRole::User,
                source: input.source,
                content: input.text.clone(),
                created_at: self.clock,
                correlation_id: Some(input.correlation_id.clone()),
                status: MessageStatus::Final,
                metadata: Value::Null,
            };
            self.record_message(message.clone());
            self.effect(CoordinatorEffect::AppendMessage {
                conversation_id: self.conversation_id.clone().unwrap_or_default(),
                message: message.clone(),
            });
            message
        } else {
            match self
                .messages
                .iter()
                .rev()
                .find(|message| {
                    message.correlation_id.as_deref() == Some(input.correlation_id.as_str())
                })
                .cloned()
            {
                Some(message) => message,
                None => {
                    let id = self.new_id("msg");
                    let message = ConversationMessage {
                        id,
                        conversation_id,
                        role: ConversationRole::User,
                        source: input.source,
                        content: input.text.clone(),
                        created_at: self.clock,
                        correlation_id: Some(input.correlation_id.clone()),
                        status: MessageStatus::Final,
                        metadata: Value::Null,
                    };
                    self.record_message(message.clone());
                    message
                }
            }
        };

        let owner = self.owner_for(input.source);
        let Some(owner) = owner else {
            self.release_persona_plex_routing_hold();
            self.report(Some(
                "Voice is set to reach the agent, but no agent session is bound to this conversation. Start a task in Agent mode, or change what voice is connected to."
                    .into(),
            ));
            self.patch_message(&user_message.id, Some(MessageStatus::Failed), Value::Null);
            self.emit(
                SessionEventType::AgentFailed,
                &input.correlation_id,
                EventSource::Agent,
                json!({ "error": "No agent session bound" }),
                None,
            );
            return Some(input.correlation_id);
        };

        self.responses.push(ResponseState {
            correlation_id: input.correlation_id.clone(),
            owner,
            status: ResponseStatus::Pending,
            cancellable: true,
            authoritative_message_id: None,
            origin_source: input.source,
            user_text: input.text.clone(),
            utterance_id: input.utterance_id.clone(),
            user_message_id: Some(user_message.id.clone()),
            created_at: self.clock,
            started_at: None,
            finalized_at: None,
        });

        if let Some(active) = self.active_correlation_id.clone() {
            let queued = QueuedTurn {
                correlation_id: input.correlation_id.clone(),
                text: input.text.clone(),
                source: input.source,
                user_message_id: user_message.id.clone(),
                queued_at: self.clock,
                supersedes: input.supersedes.clone(),
            };
            if input.interrupt {
                self.queue.push_front(queued);
            } else {
                self.queue.push_back(queued);
            }
            self.patch_message(&user_message.id, None, json!({ "queued": true }));
            if input.interrupt {
                self.cancel_current_response(Some(&active));
            }
            return Some(input.correlation_id);
        }

        self.start_turn(StartTurn {
            correlation_id: input.correlation_id.clone(),
            text: input.text,
            supersedes: input.supersedes,
        });
        Some(input.correlation_id)
    }

    fn start_turn(&mut self, input: StartTurn) {
        let Some(owner) = self
            .response(&input.correlation_id)
            .map(|response| response.owner)
        else {
            return;
        };
        self.active_correlation_id = Some(input.correlation_id.clone());
        self.streaming_text.clear();
        let now = self.clock;
        if let Some(response) = self.response_mut(&input.correlation_id) {
            response.status = ResponseStatus::Running;
            response.started_at = Some(now);
        }

        if owner == ResponseOwner::Agent {
            self.emit(
                SessionEventType::AgentRequested,
                &input.correlation_id,
                EventSource::Coordinator,
                json!({ "text": input.text }),
                None,
            );
            let source = self
                .response(&input.correlation_id)
                .map(|response| response.origin_source)
                .unwrap_or(MessageSource::UserText);
            self.effect(CoordinatorEffect::AgentSubmit {
                correlation_id: input.correlation_id,
                text: input.text,
                source,
                supersedes: input.supersedes,
            });
            return;
        }

        if !self.chat_available {
            self.fail_response(
                &input.correlation_id,
                "No model is available to answer. Select a chat model or start an agent task.",
            );
            return;
        }
        self.effect(CoordinatorEffect::ChatResponseStarted {
            correlation_id: input.correlation_id,
            text: input.text,
        });
    }

    fn owner_for(&self, source: MessageSource) -> Option<ResponseOwner> {
        let bound = self.agent_session_id.is_some();
        if source != MessageSource::UserVoice {
            return Some(if bound {
                ResponseOwner::Agent
            } else {
                ResponseOwner::Chat
            });
        }
        if self.config.voice_session_target == VoiceSessionTarget::Agent {
            return bound.then_some(ResponseOwner::Agent);
        }
        Some(ResponseOwner::Chat)
    }

    // --- Chat responder / external completion ------------------------------

    pub fn chat_partial(&mut self, correlation_id: &str, delta: &str) {
        if self.active_correlation_id.as_deref() != Some(correlation_id) {
            return;
        }
        self.streaming_text.push_str(delta);
        self.effect(CoordinatorEffect::ChatResponsePartial {
            correlation_id: correlation_id.to_owned(),
            delta: delta.to_owned(),
        });
    }

    /// Complete a chat-owned response. Appends the authoritative message once.
    pub fn chat_completed(&mut self, correlation_id: &str, text: &str) {
        self.deliver_final(correlation_id, text, true);
    }

    /// Complete a turn whose authoritative answer was already persisted by the
    /// host runner (GPUI's stream job). `Ok(text)` appends a local assistant
    /// message only when `persist_answer` is true; `Ok(None)` marks delivered.
    pub fn finish_external_response(
        &mut self,
        correlation_id: &str,
        result: AnyResult<Option<String>>,
    ) {
        match result {
            Ok(Some(text)) => self.deliver_final(correlation_id, &text, true),
            Ok(None) => self.deliver_final(correlation_id, "", false),
            Err(error) => {
                let message = format!("{error:#}");
                self.fail_response(correlation_id, &message);
            }
        }
    }

    pub fn fail_response(&mut self, correlation_id: &str, error: &str) {
        let Some(response) = self.response(correlation_id).cloned() else {
            // Late failure with no known response still clears a matching active slot.
            if self.active_correlation_id.as_deref() == Some(correlation_id) {
                self.streaming_text.clear();
                self.release_persona_plex_routing_hold();
                self.finish_active(correlation_id);
            }
            return;
        };
        if matches!(
            response.status,
            ResponseStatus::Delivered | ResponseStatus::Cancelled | ResponseStatus::Failed
        ) {
            return;
        }
        if self
            .pending_approval
            .as_ref()
            .is_some_and(|pending| pending.correlation_id == correlation_id)
        {
            self.pending_approval = None;
        }
        let now = self.clock;
        if let Some(response) = self.response_mut(correlation_id) {
            response.status = ResponseStatus::Failed;
            response.cancellable = false;
            response.finalized_at = Some(now);
        }
        if let Some(user_message_id) = response.user_message_id.as_deref() {
            self.patch_message(
                user_message_id,
                Some(MessageStatus::Failed),
                json!({ "failed": true }),
            );
        }
        if self
            .task
            .as_ref()
            .is_some_and(|task| task.correlation_id == correlation_id)
            && let Some(task) = self.task.as_mut()
        {
            task.status = TaskStatus::Failed;
            task.active_tool = None;
            task.updated_at = self.clock;
        }
        self.streaming_text.clear();
        self.release_persona_plex_routing_hold();
        self.report(Some(error.to_owned()));
        self.emit(
            SessionEventType::AgentFailed,
            correlation_id,
            EventSource::Agent,
            json!({ "error": error }),
            None,
        );
        self.diagnose(
            DiagnosticEventType::Session(SessionEventType::AgentFailed),
            correlation_id,
            EventSource::Agent,
            Some("agent_run_failed"),
        );
        self.finish_active(correlation_id);
    }

    fn deliver_final(&mut self, correlation_id: &str, text: &str, persist_answer: bool) {
        let Some(response) = self.response(correlation_id).cloned() else {
            return;
        };
        if matches!(
            response.status,
            ResponseStatus::Delivered | ResponseStatus::Cancelled | ResponseStatus::Failed
        ) {
            return;
        }
        let trimmed = text.trim();
        let mut message = None;
        if !trimmed.is_empty() && persist_answer {
            let id = self.new_id("msg");
            let message_value = ConversationMessage {
                id,
                conversation_id: self.conversation_id.clone().unwrap_or_default(),
                role: ConversationRole::Assistant,
                source: if response.owner == ResponseOwner::Agent {
                    MessageSource::AssistantAgent
                } else {
                    MessageSource::AssistantChat
                },
                content: text.to_owned(),
                created_at: self.clock,
                correlation_id: Some(correlation_id.to_owned()),
                status: MessageStatus::Final,
                metadata: Value::Null,
            };
            self.record_message(message_value.clone());
            self.effect(CoordinatorEffect::AppendMessage {
                conversation_id: self.conversation_id.clone().unwrap_or_default(),
                message: message_value.clone(),
            });
            message = Some(message_value);
        }
        let latest = self.response(correlation_id).cloned();
        let Some(latest) = latest else {
            return;
        };
        if matches!(
            latest.status,
            ResponseStatus::Cancelled | ResponseStatus::Failed | ResponseStatus::Delivered
        ) {
            if let Some(message) = message {
                self.patch_message(&message.id, Some(MessageStatus::Cancelled), Value::Null);
            }
            return;
        }
        if let Some(message) = message
            && let Some(response) = self.response_mut(correlation_id)
        {
            response.authoritative_message_id = Some(message.id);
        }
        if self
            .pending_approval
            .as_ref()
            .is_some_and(|pending| pending.correlation_id == correlation_id)
        {
            self.pending_approval = None;
        }
        let now = self.clock;
        if let Some(response) = self.response_mut(correlation_id) {
            response.status = ResponseStatus::Delivered;
            response.cancellable = false;
            response.finalized_at = Some(now);
        }
        self.streaming_text.clear();
        if self
            .task
            .as_ref()
            .is_some_and(|task| task.correlation_id == correlation_id)
            && let Some(task) = self.task.as_mut()
        {
            task.status = TaskStatus::Completed;
            task.active_tool = None;
            task.updated_at = self.clock;
        }
        self.report(None);
        self.release_persona_plex_routing_hold();
        self.finish_active(correlation_id);
    }

    fn finish_active(&mut self, correlation_id: &str) {
        if self.active_correlation_id.as_deref() != Some(correlation_id) {
            return;
        }
        self.active_correlation_id = None;
        self.release_persona_plex_routing_hold();
        self.drain_queue();
    }

    fn drain_queue(&mut self) {
        loop {
            if self.active_correlation_id.is_some() {
                return;
            }
            let Some(next) = self.queue.pop_front() else {
                self.maybe_renew();
                return;
            };
            let skip = self.response(&next.correlation_id).is_none_or(|response| {
                matches!(
                    response.status,
                    ResponseStatus::Superseded | ResponseStatus::Cancelled
                )
            });
            if skip {
                continue;
            }
            self.patch_message(&next.user_message_id, None, json!({ "queued": false }));
            self.start_turn(StartTurn {
                correlation_id: next.correlation_id,
                text: next.text,
                supersedes: next.supersedes,
            });
            return;
        }
    }

    // --- Agent events ------------------------------------------------------

    pub fn on_agent_event(&mut self, event: AgentCoordinatorEvent) {
        match event {
            AgentCoordinatorEvent::RunStarted { correlation_id } => {
                let now = self.clock;
                if let Some(response) = self.response_mut(&correlation_id) {
                    response.status = ResponseStatus::Running;
                    if response.started_at.is_none() {
                        response.started_at = Some(now);
                    }
                }
                if let Some(started_at) = self.turn_started_at.remove(&correlation_id) {
                    self.metrics_state
                        .transcript_to_agent_start_ms
                        .push(self.clock.saturating_sub(started_at));
                }
                self.task = Some(TaskState {
                    correlation_id: correlation_id.clone(),
                    label: "Agent task".into(),
                    status: TaskStatus::Running,
                    active_tool: None,
                    confirmed_results: Vec::new(),
                    updated_at: self.clock,
                });
                self.emit(
                    SessionEventType::AgentStarted,
                    &correlation_id,
                    EventSource::Agent,
                    json!({}),
                    None,
                );
            }
            AgentCoordinatorEvent::StatusUpdated {
                correlation_id,
                status,
                active_tool,
            } => {
                if let Some(task) = self.task.as_mut()
                    && task.correlation_id == correlation_id
                {
                    task.active_tool = active_tool;
                    task.updated_at = self.clock;
                }
                self.report(Some(status.clone()));
                self.emit(
                    SessionEventType::AgentStatusUpdated,
                    &correlation_id,
                    EventSource::Agent,
                    json!({ "status": status }),
                    None,
                );
            }
            AgentCoordinatorEvent::ResponsePartial {
                correlation_id,
                delta,
            } => {
                if self.active_correlation_id.as_deref() != Some(correlation_id.as_str()) {
                    return;
                }
                self.streaming_text.push_str(&delta);
                self.emit(
                    SessionEventType::AgentResponsePartial,
                    &correlation_id,
                    EventSource::Agent,
                    json!({ "delta": delta }),
                    None,
                );
            }
            AgentCoordinatorEvent::ResponseFinal {
                correlation_id,
                text,
            } => {
                let dedupe_key = format!("{correlation_id}:AGENT_RESPONSE_FINAL");
                let published = self.emit(
                    SessionEventType::AgentResponseFinal,
                    &correlation_id,
                    EventSource::Agent,
                    json!({ "text": text }),
                    Some(&dedupe_key),
                );
                if !published {
                    self.diagnose(
                        DiagnosticEventType::DuplicateIgnored,
                        &correlation_id,
                        EventSource::Agent,
                        None,
                    );
                    return;
                }
                self.deliver_final(&correlation_id, &text, true);
            }
            AgentCoordinatorEvent::ApprovalRequired {
                correlation_id,
                approval_id,
                tool,
                summary,
                risk,
                environment,
                execution_location,
            } => {
                self.pending_approval = Some(PendingApproval {
                    approval_id: approval_id.clone(),
                    correlation_id: correlation_id.clone(),
                    tool: tool.clone(),
                    summary: summary.clone(),
                    risk: risk.clone(),
                    environment: environment.clone(),
                    execution_location: execution_location.clone(),
                    asked_at: self.clock,
                });
                self.emit(
                    SessionEventType::ApprovalRequired,
                    &correlation_id,
                    EventSource::Agent,
                    json!({
                        "approvalId": approval_id,
                        "tool": tool,
                        "risk": risk,
                        "environment": environment,
                        "executionLocation": execution_location,
                    }),
                    None,
                );
                self.ask_for_approval();
            }
            AgentCoordinatorEvent::ApprovalResolved {
                correlation_id,
                approval_id,
            } => {
                if self
                    .pending_approval
                    .as_ref()
                    .is_some_and(|pending| pending.approval_id == approval_id)
                {
                    self.pending_approval = None;
                }
                let _ = correlation_id;
            }
            AgentCoordinatorEvent::ToolStarted {
                correlation_id,
                tool,
                ..
            } => {
                if self
                    .pending_approval
                    .as_ref()
                    .is_some_and(|pending| pending.correlation_id == correlation_id)
                {
                    self.pending_approval = None;
                }
                if let Some(task) = self.task.as_mut()
                    && task.correlation_id == correlation_id
                {
                    task.active_tool = Some(tool.clone());
                    task.updated_at = self.clock;
                }
                self.emit(
                    SessionEventType::ToolStarted,
                    &correlation_id,
                    EventSource::Agent,
                    json!({ "tool": tool }),
                    None,
                );
            }
            AgentCoordinatorEvent::ToolCompleted {
                correlation_id,
                tool,
                outcome,
                ..
            } => {
                if self
                    .pending_approval
                    .as_ref()
                    .is_some_and(|pending| pending.correlation_id == correlation_id)
                {
                    self.pending_approval = None;
                }
                if let Some(task) = self.task.as_mut()
                    && task.correlation_id == correlation_id
                {
                    task.active_tool = None;
                    task.confirmed_results.push(outcome.clone());
                    let overflow = task.confirmed_results.len().saturating_sub(8);
                    if overflow > 0 {
                        task.confirmed_results.drain(..overflow);
                    }
                    task.updated_at = self.clock;
                }
                self.emit(
                    SessionEventType::ToolCompleted,
                    &correlation_id,
                    EventSource::Agent,
                    json!({ "tool": tool, "outcome": outcome }),
                    None,
                );
            }
            AgentCoordinatorEvent::ToolFailed {
                correlation_id,
                tool,
                error,
                ..
            } => {
                if self
                    .pending_approval
                    .as_ref()
                    .is_some_and(|pending| pending.correlation_id == correlation_id)
                {
                    self.pending_approval = None;
                }
                if let Some(task) = self.task.as_mut()
                    && task.correlation_id == correlation_id
                {
                    task.active_tool = None;
                    task.updated_at = self.clock;
                }
                self.emit(
                    SessionEventType::ToolFailed,
                    &correlation_id,
                    EventSource::Agent,
                    json!({ "tool": tool, "error": error }),
                    None,
                );
            }
            AgentCoordinatorEvent::RunFailed {
                correlation_id,
                error,
            } => {
                self.fail_response(&correlation_id, &error);
            }
            AgentCoordinatorEvent::RunCancelled { correlation_id } => {
                if let Some(response) = self.response_mut(&correlation_id)
                    && response.status != ResponseStatus::Delivered
                {
                    response.status = ResponseStatus::Cancelled;
                    response.cancellable = false;
                }
                if self
                    .pending_approval
                    .as_ref()
                    .is_some_and(|pending| pending.correlation_id == correlation_id)
                {
                    self.pending_approval = None;
                }
                if let Some(task) = self.task.as_mut()
                    && task.correlation_id == correlation_id
                {
                    task.status = TaskStatus::Cancelled;
                    task.active_tool = None;
                    task.updated_at = self.clock;
                }
                self.release_persona_plex_routing_hold();
                self.streaming_text.clear();
                self.finish_active(&correlation_id);
            }
        }
    }

    pub fn agent_submit_failed(&mut self, correlation_id: &str, error: &str) {
        self.fail_response(correlation_id, error);
    }

    pub fn agent_run_cancelled(&mut self, correlation_id: &str) {
        self.on_agent_event(AgentCoordinatorEvent::RunCancelled {
            correlation_id: correlation_id.to_owned(),
        });
    }

    // --- Voice events ------------------------------------------------------

    pub fn on_voice_event(&mut self, event: CoordinatorVoiceEvent) {
        match event {
            CoordinatorVoiceEvent::UserSpeechStarted { .. } => {
                self.voice_output_stopped = false;
                self.hearing = Hearing::Speaking;
                self.last_spoken_text = None;
                if self.config.interrupt_cancels_agent
                    && let Some(active) = self.active_correlation_id.clone()
                {
                    self.metrics_state.agent_tasks_cancelled_by_interruption += 1;
                    self.cancel_agent_task(Some(&active));
                }
            }
            CoordinatorVoiceEvent::CaptureLevel {
                frames,
                peak,
                status,
                gate,
                noise_floor,
                vad,
                speech_probability,
                vad_queue_lag_ms,
                vad_inference_ms,
                vad_inference_p95_ms,
                vad_queue_lag_p95_ms,
                vad_processed_windows,
            } => {
                self.capture = CaptureSnapshot {
                    frames,
                    peak,
                    status,
                    gate,
                    noise_floor,
                    vad,
                    speech_probability,
                    vad_queue_lag_ms,
                    vad_inference_ms,
                    vad_inference_p95_ms,
                    vad_queue_lag_p95_ms,
                    vad_processed_windows,
                };
            }
            CoordinatorVoiceEvent::TranscriptionStarted { .. } => {
                self.hearing = Hearing::Transcribing;
            }
            CoordinatorVoiceEvent::TranscriptionMeasured {
                utterance_id,
                engine,
                round_trip_ms,
                waited_ms,
                engine_ms,
                audio_seconds,
                started_at_pause,
            } => {
                let totals = if let Some((_, totals)) = self
                    .transcription
                    .iter_mut()
                    .find(|(name, _)| name == &engine)
                {
                    totals
                } else {
                    self.transcription
                        .push((engine.clone(), TranscriptionTotals::default()));
                    &mut self.transcription.last_mut().expect("just pushed").1
                };
                totals.utterances += 1;
                totals.last_ms = round_trip_ms;
                totals.total_ms += round_trip_ms;
                totals.total_waited_ms += waited_ms;
                totals.total_audio_seconds += audio_seconds;
                if started_at_pause {
                    totals.started_at_pause += 1;
                }
                self.metrics_state.transcript_wait_ms.push(waited_ms);
                self.emit(
                    SessionEventType::UserVoiceTranscribed,
                    &utterance_id,
                    EventSource::Voice,
                    json!({
                        "engine": engine,
                        "roundTripMs": round_trip_ms,
                        "waitedMs": waited_ms,
                        "engineMs": engine_ms,
                        "audioSeconds": (audio_seconds * 100.0).round() / 100.0,
                        "startedAtPause": started_at_pause,
                    }),
                    None,
                );
            }
            CoordinatorVoiceEvent::TranscriptionEmpty { reason, .. } => {
                self.hearing = Hearing::Idle;
                self.release_persona_plex_routing_hold();
                if reason.as_deref() == Some("echo") {
                    return;
                }
                self.report(Some(
                    "That came back with no words even after short-speech recovery. Try it once more or switch ASR engines."
                        .into(),
                ));
            }
            CoordinatorVoiceEvent::UtteranceDiscarded { .. } => {
                self.hearing = Hearing::Idle;
                self.release_persona_plex_routing_hold();
            }
            CoordinatorVoiceEvent::UserTranscriptPartial { text, .. } => {
                self.partial_transcript = text.clone();
                if self.mute_on_route_enabled()
                    && routing::should_route_voice_to_background(
                        &text,
                        self.config.voice_background_routing,
                        self.active_correlation_id.is_some(),
                    )
                {
                    self.hold_persona_plex_for_routing();
                }
                let correlation = self
                    .active_correlation_id
                    .clone()
                    .unwrap_or_else(|| "none".into());
                self.emit(
                    SessionEventType::UserVoicePartial,
                    &correlation,
                    EventSource::Voice,
                    json!({ "text": text }),
                    None,
                );
            }
            CoordinatorVoiceEvent::UserTranscriptFinal { utterance_id, text } => {
                if is_echo_of_spoken_text(&text, self.last_spoken_text.as_deref()) {
                    self.hearing = Hearing::Idle;
                    self.partial_transcript.clear();
                    self.release_persona_plex_routing_hold();
                    return;
                }
                self.metrics_state.transcript_texts.push(text.clone());
                self.on_transcript_final(&utterance_id, &text);
            }
            CoordinatorVoiceEvent::ModelText { text } => {
                self.on_voice_model_text(&text);
            }
            CoordinatorVoiceEvent::SessionError { error, fatal } => {
                self.hearing = Hearing::Idle;
                if !fatal {
                    self.release_persona_plex_routing_hold();
                }
                self.on_voice_session_error(&error, fatal);
            }
            CoordinatorVoiceEvent::SessionLimitApproaching { reason } => {
                self.request_renewal(&reason);
            }
        }
    }

    fn on_transcript_final(&mut self, utterance_id: &str, text: &str) {
        if self.voice_status != VoiceStatus::Live {
            return;
        }
        let trimmed = text.trim();
        self.hearing = Hearing::Idle;
        self.partial_transcript.clear();
        if trimmed.is_empty() {
            self.release_persona_plex_routing_hold();
            return;
        }
        let dedupe_key = format!("utterance:{utterance_id}");
        let published = self.emit(
            SessionEventType::UserVoiceFinal,
            utterance_id,
            EventSource::Voice,
            json!({ "text": trimmed }),
            Some(&dedupe_key),
        );
        if !published {
            self.diagnose(
                DiagnosticEventType::DuplicateIgnored,
                utterance_id,
                EventSource::Voice,
                None,
            );
            return;
        }
        if is_too_thin_to_submit(trimmed) {
            self.release_persona_plex_routing_hold();
            self.report(Some(format!("Ignored “{trimmed}” — too little to act on.")));
            return;
        }
        let task_active = self.active_correlation_id.is_some();
        let intent = classify_utterance(trimmed, task_active);
        if let Some(pending) = self.pending_approval.clone() {
            let lower = trimmed.to_lowercase();
            let words = utterance_words(&lower);
            let explicit_voice_silence = intent == UtteranceIntent::StopSpeaking
                && (has_any_phrase(
                    &words,
                    &["talking", "speaking", "reading", "quiet", "shut up"],
                ));
            let explicit_task_cancel = intent == UtteranceIntent::CancelTask
                && has_any_phrase(&words, &["task", "job", "that", "it", "everything"]);
            if explicit_voice_silence || explicit_task_cancel {
                self.apply_control(intent, trimmed);
                return;
            }
            let _ = pending;
            self.answer_approval(trimmed);
            return;
        }
        if is_control_intent(intent) {
            self.apply_control(intent, trimmed);
            return;
        }
        if self.config.voice_session_target == VoiceSessionTarget::Neither {
            self.release_persona_plex_routing_hold();
            self.partial_transcript.clear();
            return;
        }
        let routes_to_background = self.config.voice_session_target == VoiceSessionTarget::Agent
            || routing::should_route_voice_to_background(
                trimmed,
                self.config.voice_background_routing,
                task_active,
            );
        if !routes_to_background {
            self.release_persona_plex_routing_hold();
            self.report(Some(format!(
                "PersonaPlex-only: “{trimmed}” — background model not called."
            )));
            return;
        }
        self.hold_persona_plex_for_routing();
        let correlation_id = self.new_id("turn");
        self.turn_started_at
            .insert(correlation_id.clone(), self.clock);
        if intent == UtteranceIntent::Correction {
            self.supersede_queued(&correlation_id);
        }
        let supersedes = if intent == UtteranceIntent::Correction {
            self.active_correlation_id.clone()
        } else {
            None
        };
        self.submit_turn(SubmitTurn {
            correlation_id,
            text: trimmed.to_owned(),
            source: MessageSource::UserVoice,
            utterance_id: Some(utterance_id.to_owned()),
            supersedes,
            interrupt: false,
            record_user_message: true,
        });
    }

    fn ask_for_approval(&mut self) {
        let Some(pending) = self.pending_approval.clone() else {
            return;
        };
        let Some(response) = self.response(&pending.correlation_id) else {
            return;
        };
        if response.origin_source != MessageSource::UserVoice {
            return;
        }
        self.report(Some(format!(
            "Waiting for you to allow on {}: {}",
            pending.execution_location.daemon_display_name, pending.summary
        )));
    }

    pub fn answer_approval(&mut self, text: &str) {
        let Some(pending) = self.pending_approval.clone() else {
            return;
        };
        let verdict = classify_confirmation(text);
        if verdict == Confirmation::Unclear {
            self.metrics_state.approvals_unclear += 1;
            let correlation = pending.correlation_id.clone();
            self.emit(
                SessionEventType::ApprovalUnclear,
                &correlation,
                EventSource::Voice,
                json!({ "text": text }),
                None,
            );
            self.report(Some(format!(
                "That was not a yes or a no, so nothing has run. On {}: {}. Say yes to allow it, or no to stop.",
                pending.execution_location.daemon_display_name, pending.summary
            )));
            return;
        }
        let decision = if verdict == Confirmation::Affirmative {
            self.metrics_state.approvals_spoken_approved += 1;
            "approve"
        } else {
            self.metrics_state.approvals_spoken_denied += 1;
            "deny"
        };
        self.pending_approval = None;
        self.emit(
            SessionEventType::ApprovalDecided,
            &pending.correlation_id,
            EventSource::Voice,
            json!({
                "approvalId": pending.approval_id,
                "decision": decision,
                "text": text
            }),
            None,
        );
        let note = format!("Spoken answer: “{text}”");
        self.approval_completions.push(ApprovalCompletion::Spoken {
            pending: pending.clone(),
            decision: decision.to_owned(),
            via: format!("voice (“{text}”)"),
        });
        self.effect(CoordinatorEffect::AgentDecideApproval {
            approval: pending,
            decision: decision.to_owned(),
            note: Some(note),
            via: "voice".into(),
        });
    }

    pub fn resolve_approval(&mut self, decision: &str) {
        let Some(pending) = self.pending_approval.clone() else {
            return;
        };
        let decision = if decision == "approve" {
            "approve"
        } else {
            "deny"
        };
        self.pending_approval = None;
        let note = if decision == "approve" {
            "Allowed by the UI"
        } else {
            "Refused by the UI"
        };
        self.approval_completions.push(ApprovalCompletion::Ui {
            pending: pending.clone(),
            decision: decision.to_owned(),
        });
        self.effect(CoordinatorEffect::AgentDecideApproval {
            approval: pending,
            decision: decision.to_owned(),
            note: Some(note.to_owned()),
            via: "the UI".into(),
        });
    }

    /// Complete the async approval decision launched by `answer_approval` /
    /// `resolve_approval`. On failure the held call is restored unless the
    /// broker already settled it.
    pub fn complete_approval_decision(&mut self, approval_id: &str, result: AnyResult<()>) {
        let Some(index) = self.approval_completions.iter().position(|completion| {
            let pending = match completion {
                ApprovalCompletion::Spoken { pending, .. }
                | ApprovalCompletion::Ui { pending, .. } => pending,
            };
            pending.approval_id == approval_id
        }) else {
            return;
        };
        let completion = self.approval_completions.remove(index);
        match result {
            Ok(()) => {
                let (pending, decision, via) = match completion {
                    ApprovalCompletion::Spoken {
                        pending,
                        decision,
                        via,
                    } => (pending, decision, via),
                    ApprovalCompletion::Ui { pending, decision } => {
                        let via = "the UI".to_owned();
                        (pending, decision, via)
                    }
                };
                if let Some(conversation_id) = self.conversation_id.clone() {
                    let content = if decision == "approve" {
                        format!("Allowed by {via}: {}", pending.summary)
                    } else {
                        format!("Refused by {via}: {}", pending.summary)
                    };
                    let id = self.new_id("msg");
                    let message = ConversationMessage {
                        id,
                        conversation_id,
                        role: ConversationRole::System,
                        source: MessageSource::System,
                        content,
                        created_at: self.clock,
                        correlation_id: Some(pending.correlation_id.clone()),
                        status: MessageStatus::Final,
                        metadata: Value::Null,
                    };
                    self.record_message(message.clone());
                    self.effect(CoordinatorEffect::AppendMessage {
                        conversation_id: self.conversation_id.clone().unwrap_or_default(),
                        message,
                    });
                }
            }
            Err(cause) => {
                let message = format!("{cause:#}");
                let pending = match completion {
                    ApprovalCompletion::Spoken { pending, .. }
                    | ApprovalCompletion::Ui { pending, .. } => pending,
                };
                if approval_settled_error(&message) {
                    self.pending_approval = None;
                } else {
                    self.pending_approval = Some(pending);
                    self.report(Some(format!("Could not record that decision: {message}")));
                }
            }
        }
    }

    fn apply_control(&mut self, intent: UtteranceIntent, text: &str) {
        if intent == UtteranceIntent::StopSpeaking {
            self.cancel_voice_output();
            return;
        }
        let target = self.active_correlation_id.clone();
        self.cancel_voice_output();
        if self.pending_approval.is_some() {
            self.pending_approval = None;
        }
        if let Some(target) = target {
            self.cancel_agent_task(Some(&target));
            if let Some(conversation_id) = self.conversation_id.clone() {
                let id = self.new_id("msg");
                let message = ConversationMessage {
                    id,
                    conversation_id,
                    role: ConversationRole::System,
                    source: MessageSource::System,
                    content: format!("Cancelled at your request (“{text}”)."),
                    created_at: self.clock,
                    correlation_id: Some(target),
                    status: MessageStatus::Final,
                    metadata: Value::Null,
                };
                self.record_message(message.clone());
                self.effect(CoordinatorEffect::AppendMessage {
                    conversation_id: self.conversation_id.clone().unwrap_or_default(),
                    message,
                });
            }
        }
    }

    fn supersede_queued(&mut self, by_superseding_id: &str) {
        if self.queue.is_empty() {
            return;
        }
        let superseded = std::mem::take(&mut self.queue);
        for turn in superseded {
            if let Some(response) = self.response_mut(&turn.correlation_id) {
                response.status = ResponseStatus::Superseded;
            }
            self.patch_message(
                &turn.user_message_id,
                Some(MessageStatus::Superseded),
                json!({ "queued": false, "supersededBy": by_superseding_id }),
            );
        }
    }

    fn on_voice_model_text(&mut self, text: &str) {
        self.voice_model_text.push_str(text);
        let overflow = self.voice_model_text.chars().count().saturating_sub(2000);
        if overflow > 0 {
            let tail: String = self.voice_model_text.chars().skip(overflow).collect();
            self.voice_model_text = tail;
        }
        self.last_spoken_text = Some(self.voice_model_text.clone());
        let agent_owns_turn = self
            .active_correlation_id
            .as_ref()
            .and_then(|correlation| self.response(correlation))
            .is_some_and(|response| response.owner == ResponseOwner::Agent);
        if agent_owns_turn {
            self.metrics_state.voice_claims_rejected += 1;
            let correlation = self
                .active_correlation_id
                .clone()
                .unwrap_or_else(|| "none".into());
            self.diagnose(
                DiagnosticEventType::VoiceClaimRejected,
                &correlation,
                EventSource::Voice,
                Some("unbacked_voice_claim"),
            );
        }
    }

    fn on_voice_session_error(&mut self, error: &str, fatal: bool) {
        self.voice_error = Some(error.to_owned());
        let correlation = self
            .active_correlation_id
            .clone()
            .unwrap_or_else(|| "none".into());
        self.diagnose(
            DiagnosticEventType::VoiceSessionError,
            &correlation,
            EventSource::Voice,
            Some(if fatal {
                "voice_fatal"
            } else {
                "voice_recoverable"
            }),
        );
        if fatal {
            self.voice_generation = self.voice_generation.wrapping_add(1);
            self.voice_status = VoiceStatus::Error;
            self.hearing = Hearing::Idle;
            self.effect(CoordinatorEffect::VoiceEndSession);
            self.voice_session_id = None;
            self.pending_renewal = None;
            self.renewal_generation = None;
        }
        self.report(Some(format!("Voice mode: {error}")));
    }

    // --- Cancellation ------------------------------------------------------

    pub fn cancel_voice_output(&mut self) {
        self.voice_output_stopped = true;
        self.effect(CoordinatorEffect::VoiceStopSpeaking);
    }

    pub fn cancel_current_response(&mut self, correlation_id: Option<&str>) -> bool {
        let target = match correlation_id {
            Some(id) => id.to_owned(),
            None => match self.active_correlation_id.clone() {
                Some(id) => id,
                None => return false,
            },
        };
        if correlation_id.is_some() && self.active_correlation_id.as_deref() != Some(&target) {
            self.diagnose(
                DiagnosticEventType::Session(SessionEventType::ResponseCancelRequested),
                &target,
                EventSource::Coordinator,
                Some("stale_cancellation"),
            );
            return false;
        }
        self.emit(
            SessionEventType::ResponseCancelRequested,
            &target,
            EventSource::Coordinator,
            json!({}),
            None,
        );
        let response = self.response(&target).cloned();
        let now = self.clock;
        if let Some(response) = self.response_mut(&target)
            && response.status != ResponseStatus::Delivered
        {
            response.status = ResponseStatus::Cancelled;
            response.cancellable = false;
            response.finalized_at = Some(now);
            if let Some(user_message_id) = response.user_message_id.clone() {
                self.effect(CoordinatorEffect::MarkMessageCancelled {
                    message_id: user_message_id.clone(),
                });
                self.patch_message(&user_message_id, None, json!({ "cancelled": true }));
            }
        }
        if self
            .pending_approval
            .as_ref()
            .is_some_and(|pending| pending.correlation_id == target)
        {
            self.pending_approval = None;
        }
        if self
            .task
            .as_ref()
            .is_some_and(|task| task.correlation_id == target)
            && let Some(task) = self.task.as_mut()
        {
            task.status = TaskStatus::Cancelled;
            task.active_tool = None;
            task.updated_at = self.clock;
        }
        self.streaming_text.clear();
        self.release_persona_plex_routing_hold();
        match response.map(|response| response.owner) {
            Some(ResponseOwner::Agent) => {
                self.effect(CoordinatorEffect::AgentCancel {
                    correlation_id: target.clone(),
                    scope: None,
                });
                self.finish_active(&target);
            }
            _ => {
                self.effect(CoordinatorEffect::ChatResponseCancelled {
                    correlation_id: target.clone(),
                });
                self.finish_active(&target);
            }
        }
        true
    }

    pub fn cancel_agent_task(&mut self, correlation_id: Option<&str>) -> bool {
        let target = match correlation_id {
            Some(id) => id.to_owned(),
            None => match self.active_correlation_id.clone() {
                Some(id) => id,
                None => return false,
            },
        };
        if correlation_id.is_some() && self.active_correlation_id.as_deref() != Some(&target) {
            self.diagnose(
                DiagnosticEventType::Session(SessionEventType::ResponseCancelRequested),
                &target,
                EventSource::Coordinator,
                Some("stale_cancellation"),
            );
            return false;
        }
        self.emit(
            SessionEventType::ResponseCancelRequested,
            &target,
            EventSource::Coordinator,
            json!({ "scope": "agent_task" }),
            None,
        );
        if self
            .pending_approval
            .as_ref()
            .is_some_and(|pending| pending.correlation_id == target)
        {
            self.pending_approval = None;
        }
        self.effect(CoordinatorEffect::AgentCancel {
            correlation_id: target.clone(),
            scope: Some("agent_task".into()),
        });
        let now = self.clock;
        if let Some(response) = self.response_mut(&target)
            && response.status != ResponseStatus::Delivered
        {
            response.status = ResponseStatus::Cancelled;
            response.cancellable = false;
            response.finalized_at = Some(now);
        }
        if self
            .task
            .as_ref()
            .is_some_and(|task| task.correlation_id == target)
            && let Some(task) = self.task.as_mut()
        {
            task.status = TaskStatus::Cancelled;
            task.active_tool = None;
            task.updated_at = self.clock;
        }
        self.streaming_text.clear();
        self.release_persona_plex_routing_hold();
        self.finish_active(&target);
        true
    }

    // --- Audio ownership ---------------------------------------------------

    fn mute_on_route_enabled(&self) -> bool {
        self.config.voice_session_target != VoiceSessionTarget::Neither
    }

    fn apply_audio_ownership(&mut self) {
        if !self.mute_on_route_enabled() {
            self.persona_plex_held_for_routing = false;
        }
        if self.persona_plex_held_for_routing {
            self.effect(CoordinatorEffect::VoiceSetModelAudioEnabled(false));
            return;
        }
        if self.voice_output_stopped {
            return;
        }
        self.effect(CoordinatorEffect::VoiceSetModelAudioEnabled(true));
    }

    fn hold_persona_plex_for_routing(&mut self) {
        if !self.mute_on_route_enabled() {
            return;
        }
        self.persona_plex_held_for_routing = true;
        self.effect(CoordinatorEffect::VoiceSetModelAudioEnabled(false));
    }

    fn release_persona_plex_routing_hold(&mut self) {
        if !self.persona_plex_held_for_routing {
            return;
        }
        self.persona_plex_held_for_routing = false;
        if !self.voice_output_stopped {
            self.effect(CoordinatorEffect::VoiceSetModelAudioEnabled(true));
        }
    }

    // --- Voice session lifecycle -------------------------------------------

    pub fn start_voice_session(&mut self) -> Option<u64> {
        if matches!(self.voice_status, VoiceStatus::Starting | VoiceStatus::Live) {
            return None;
        }
        self.voice_generation = self.voice_generation.wrapping_add(1);
        let generation = self.voice_generation;
        self.voice_status = VoiceStatus::Starting;
        self.persona_plex_held_for_routing = false;
        self.voice_output_stopped = false;
        self.voice_error = None;
        self.pending_renewal = None;
        self.renewal_generation = None;
        self.hearing = Hearing::Idle;
        let context = self.build_context(None);
        self.effect(CoordinatorEffect::VoiceStartSession {
            generation,
            context,
            renewal_reason: None,
            previous_voice_session_id: None,
        });
        Some(generation)
    }

    pub fn voice_started(&mut self, generation: u64, session_id: &str, started_at: u64) {
        if generation != self.voice_generation {
            self.effect(CoordinatorEffect::VoiceEndSession);
            return;
        }
        let renewal = self
            .renewal_generation
            .take()
            .filter(|(renewal_generation, _, _)| *renewal_generation == generation);
        self.voice_session_id = Some(session_id.to_owned());
        self.voice_started_at = started_at;
        self.voice_status = VoiceStatus::Live;
        self.apply_audio_ownership();
        if let Some((_, reason, previous)) = renewal {
            self.metrics_state.voice_session_renewals += 1;
            let correlation = self
                .active_correlation_id
                .clone()
                .unwrap_or_else(|| "none".into());
            self.emit(
                SessionEventType::VoiceSessionRenewed,
                &correlation,
                EventSource::Coordinator,
                json!({
                    "reason": reason,
                    "previousVoiceSessionId": previous,
                    "voiceSessionId": session_id,
                }),
                None,
            );
        }
        if self.pending_renewal.is_some() {
            self.maybe_renew();
        }
    }

    pub fn voice_start_failed(&mut self, generation: u64, error: &str) {
        if generation != self.voice_generation {
            return;
        }
        self.voice_status = VoiceStatus::Error;
        self.voice_session_id = None;
        self.voice_error = Some(error.to_owned());
        self.report(Some(format!("Voice mode: {error}")));
    }

    pub fn end_voice_session(&mut self) {
        self.voice_generation = self.voice_generation.wrapping_add(1);
        self.pending_renewal = None;
        self.renewal_generation = None;
        let had_session =
            self.voice_session_id.is_some() || self.voice_status == VoiceStatus::Starting;
        if !had_session && self.voice_status == VoiceStatus::Off {
            return;
        }
        self.effect(CoordinatorEffect::VoiceEndSession);
        self.voice_session_id = None;
        self.persona_plex_held_for_routing = false;
        self.voice_output_stopped = false;
        self.hearing = Hearing::Idle;
        self.partial_transcript.clear();
        self.voice_status = VoiceStatus::Off;
        self.voice_error = None;
    }

    pub fn refresh_voice_context(&mut self, directive: Option<&str>) {
        if self.voice_session_id.is_none() {
            return;
        }
        let context = self.build_context(directive);
        self.effect(CoordinatorEffect::VoiceUpdateContext { context });
    }

    pub fn tick(&mut self) {
        if self.voice_session_id.is_none() || self.voice_status != VoiceStatus::Live {
            return;
        }
        if self.renewal_generation.is_some() {
            return;
        }
        if self.clock.saturating_sub(self.voice_started_at)
            >= self.config.voice_session_max_duration_ms
        {
            self.request_renewal("voice session duration limit");
        }
    }

    pub fn set_voice_started_at(&mut self, started_at: u64) {
        self.voice_started_at = started_at;
    }

    pub fn request_renewal(&mut self, reason: &str) {
        self.pending_renewal = Some(reason.to_owned());
        self.maybe_renew();
    }

    fn at_safe_boundary(&self) -> bool {
        self.active_correlation_id.is_none() && self.queue.is_empty()
    }

    fn maybe_renew(&mut self) {
        if self.renewal_generation.is_some() {
            return;
        }
        let Some(reason) = self.pending_renewal.clone() else {
            return;
        };
        if self.voice_session_id.is_none() || !self.at_safe_boundary() {
            return;
        }
        self.pending_renewal = None;
        let previous = self.voice_session_id.take();
        self.voice_generation = self.voice_generation.wrapping_add(1);
        let generation = self.voice_generation;
        self.update_summary(None);
        self.hearing = Hearing::Idle;
        self.partial_transcript.clear();
        self.effect(CoordinatorEffect::VoiceEndSession);
        self.renewal_generation = Some((generation, reason.clone(), previous.clone()));
        let context = self.build_context(None);
        self.effect(CoordinatorEffect::VoiceStartSession {
            generation,
            context,
            renewal_reason: Some(reason),
            previous_voice_session_id: previous,
        });
    }

    pub fn renewal_pending(&self) -> bool {
        self.pending_renewal.is_some() || self.renewal_generation.is_some()
    }

    /// Re-run a deferred renewal after a host-side completion that may have
    /// opened a safe boundary (drainQueue also calls this automatically).
    pub fn flush_pending_renewal(&mut self) {
        self.maybe_renew();
    }

    // --- Summary & context -------------------------------------------------

    pub fn update_summary(&mut self, agent_summary: Option<&str>) -> String {
        let messages: Vec<ContextMessage> = self.messages.iter().map(message_to_context).collect();
        let task = self.task.as_ref().map(task_to_context);
        let summary = routing::summarize_for_voice(
            &messages,
            self.config.voice_context_summary_limit_chars as usize,
            agent_summary,
            task.as_ref(),
        );
        if summary != self.summary {
            self.summary = summary;
            if let Some(conversation_id) = self.conversation_id.clone() {
                self.effect(CoordinatorEffect::PersistSummary {
                    conversation_id,
                    summary: self.summary.clone(),
                });
            }
            let correlation = self
                .active_correlation_id
                .clone()
                .unwrap_or_else(|| "none".into());
            self.emit(
                SessionEventType::SessionSummaryUpdated,
                &correlation,
                EventSource::Coordinator,
                json!({ "length": self.summary.chars().count() }),
                None,
            );
        }
        self.summary.clone()
    }

    pub fn context(&self, directive: Option<&str>) -> VoiceContext {
        self.build_context(directive)
    }

    fn build_context(&self, directive: Option<&str>) -> VoiceContext {
        let messages: Vec<ContextMessage> = self.messages.iter().map(message_to_context).collect();
        let task = self.task.as_ref().map(task_to_context);
        let current_status = self
            .task
            .as_ref()
            .map(|task| task.status.as_str().to_owned())
            .unwrap_or_else(|| "idle".into());
        routing::build_voice_context(VoiceContextInput {
            persona_instructions: &self.persona,
            conversation_summary: &self.summary,
            messages: &messages,
            task: task.as_ref(),
            response_directive: directive,
            current_status: Some(&current_status),
            config: &self.config,
        })
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    // --- Plumbing ----------------------------------------------------------

    fn response(&self, correlation_id: &str) -> Option<&ResponseState> {
        self.responses
            .iter()
            .find(|response| response.correlation_id == correlation_id)
    }

    fn response_mut(&mut self, correlation_id: &str) -> Option<&mut ResponseState> {
        self.responses
            .iter_mut()
            .find(|response| response.correlation_id == correlation_id)
    }

    fn record_message(&mut self, message: ConversationMessage) {
        if let Some(existing) = self
            .messages
            .iter_mut()
            .find(|entry| entry.id == message.id)
        {
            *existing = message;
        } else {
            self.messages.push(message);
        }
    }

    fn patch_message(&mut self, message_id: &str, status: Option<MessageStatus>, metadata: Value) {
        let conversation_id = self.conversation_id.clone().unwrap_or_default();
        if let Some(message) = self
            .messages
            .iter_mut()
            .find(|message| message.id == message_id)
        {
            if let Some(status) = status {
                message.status = status;
            }
            merge_metadata(&mut message.metadata, &metadata);
        }
        self.effect(CoordinatorEffect::PatchMessage {
            conversation_id,
            message_id: message_id.to_owned(),
            status,
            metadata,
        });
    }

    fn emit(
        &mut self,
        event_type: SessionEventType,
        correlation_id: &str,
        source: EventSource,
        payload: Value,
        dedupe_key: Option<&str>,
    ) -> bool {
        let event_id = self.new_id("evt");
        let event = SessionEvent {
            event_id,
            conversation_id: self
                .conversation_id
                .clone()
                .unwrap_or_else(|| "unbound".into()),
            correlation_id: correlation_id.to_owned(),
            timestamp: self.clock,
            source,
            event_type,
            payload,
        };
        let published = self.events.emit(event, dedupe_key);
        if published {
            self.diagnose(
                DiagnosticEventType::Session(event_type),
                correlation_id,
                source,
                None,
            );
        }
        published
    }

    fn diagnose(
        &mut self,
        event_type: DiagnosticEventType,
        correlation_id: &str,
        source: EventSource,
        error_category: Option<&str>,
    ) {
        let response = self.response(correlation_id).cloned();
        self.diagnostics.push(DiagnosticRecord {
            conversation_id: self
                .conversation_id
                .clone()
                .unwrap_or_else(|| "unbound".into()),
            correlation_id: correlation_id.to_owned(),
            event_type,
            source,
            response_owner: response.as_ref().map(|response| response.owner),
            agent_run_status: response.as_ref().map(|response| response.status),
            voice_session_id: self.voice_session_id.clone(),
            timestamp: self.clock,
            latency_ms: None,
            error_category: error_category.map(str::to_owned),
        });
    }
}

struct SubmitTurn {
    correlation_id: String,
    text: String,
    source: MessageSource,
    utterance_id: Option<String>,
    supersedes: Option<String>,
    interrupt: bool,
    record_user_message: bool,
}

struct StartTurn {
    correlation_id: String,
    text: String,
    supersedes: Option<String>,
}

fn approval_settled_error(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("already decided")
        || message.contains("already approved")
        || message.contains("already denied")
        || message.contains("already consumed")
        || message.contains("expired")
        || message.contains("cancelled")
        || message.contains("not found")
        || message.contains("status 404")
        || message.contains("status 409")
        || message.contains("status 410")
        || message.contains("404") && message.contains("not found")
}

fn merge_metadata(base: &mut Value, patch: &Value) {
    if patch.is_null() {
        return;
    }
    if let (Value::Object(target), Value::Object(patch_map)) = (&mut *base, patch) {
        for (key, value) in patch_map {
            target.insert(key.clone(), value.clone());
        }
    } else {
        *base = patch.clone();
    }
    if base.is_null() {
        *base = Value::Object(serde_json::Map::new());
    }
}

fn message_to_context(message: &ConversationMessage) -> ContextMessage {
    ContextMessage {
        role: match message.role {
            ConversationRole::User => "user".into(),
            ConversationRole::Assistant => "assistant".into(),
            ConversationRole::Tool => "tool".into(),
            ConversationRole::System => "system".into(),
        },
        content: message.content.clone(),
        final_status: message.status == MessageStatus::Final,
        assistant_voice: message.source == MessageSource::AssistantVoice,
        source: Some(message.source.as_str().to_owned()),
    }
}

fn task_to_context(task: &TaskState) -> ContextTaskState {
    ContextTaskState {
        label: task.label.clone(),
        status: task.status.as_str().to_owned(),
        active_tool: task.active_tool.clone(),
        confirmed_results: task.confirmed_results.clone(),
    }
}

// Keep the builder type referenced without forcing callers to use it; the host
// mostly constructs coordinators with `SessionCoordinator::new`.
impl CoordinatorBuilder {
    pub fn new(config: VoiceConfig) -> Self {
        Self {
            config,
            persona: None,
            chat_available: true,
        }
    }

    pub fn persona(mut self, persona: &str) -> Self {
        self.persona = Some(persona.to_owned());
        self
    }

    pub fn build(self) -> SessionCoordinator {
        let mut coordinator = SessionCoordinator::with_persona(
            self.config,
            self.persona
                .as_deref()
                .unwrap_or("You are a helpful assistant."),
        );
        coordinator.set_chat_available(self.chat_available);
        coordinator
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::voice::config::{VoiceBackgroundRouting, VoiceConfig, VoiceSessionTarget};
    use anyhow::anyhow;

    fn config() -> VoiceConfig {
        VoiceConfig {
            voice_session_target: VoiceSessionTarget::Chat,
            voice_background_routing: VoiceBackgroundRouting::Always,
            ..Default::default()
        }
    }

    fn location() -> ExecutionLocation {
        ExecutionLocation {
            kind: brazier_protocol::execution_location::ExecutionLocationKind::Daemon,
            daemon_instance_id: "daemon-remote-1".into(),
            daemon_display_name: "Lab GPU".into(),
            platform: "linux".into(),
            arch: "x64".into(),
        }
    }

    fn harness(config: VoiceConfig) -> SessionCoordinator {
        let mut coordinator =
            SessionCoordinator::with_persona(config, "You are a helpful assistant.");
        coordinator.attach("conv-1", Vec::new(), None, Some("agent-1".into()));
        coordinator
    }

    fn live_with(overrides: impl FnOnce(&mut VoiceConfig)) -> SessionCoordinator {
        let mut cfg = config();
        overrides(&mut cfg);
        if cfg.voice_session_target == VoiceSessionTarget::Chat {
            cfg.voice_session_target = VoiceSessionTarget::Agent;
        }
        let mut coordinator = harness(cfg);
        let generation = coordinator.start_voice_session().expect("start voice");
        coordinator.voice_started(generation, "voice-1", coordinator.now());
        coordinator.drain_effects();
        coordinator
    }

    fn speak(coordinator: &mut SessionCoordinator, utterance_id: &str, text: &str) {
        coordinator.on_voice_event(CoordinatorVoiceEvent::UserTranscriptFinal {
            utterance_id: utterance_id.into(),
            text: text.into(),
        });
    }

    fn submitted_agents(effects: &[CoordinatorEffect]) -> Vec<(String, String, MessageSource)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                CoordinatorEffect::AgentSubmit {
                    correlation_id,
                    text,
                    source,
                    ..
                } => Some((correlation_id.clone(), text.clone(), *source)),
                _ => None,
            })
            .collect()
    }

    fn agent_starts(coordinator: &mut SessionCoordinator) -> Vec<(String, String)> {
        let effects = coordinator.drain_effects();
        submitted_agents(&effects)
            .into_iter()
            .map(|(correlation_id, text, _)| (correlation_id, text))
            .collect()
    }

    fn complete_agent(
        coordinator: &mut SessionCoordinator,
        correlation_id: &str,
        text: &str,
    ) -> Vec<CoordinatorEffect> {
        coordinator.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation_id.into(),
        });
        coordinator.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation_id.into(),
            text: text.into(),
        });
        coordinator.drain_effects()
    }

    fn assistant_messages(coordinator: &SessionCoordinator) -> Vec<ConversationMessage> {
        coordinator
            .snapshot()
            .messages
            .into_iter()
            .filter(|message| message.role == ConversationRole::Assistant)
            .collect()
    }

    #[test]
    fn classifier_confirmation_parity() {
        for text in [
            "Yes", "yeah", "Yep.", "go ahead", "Do it!", "Approve", "okay",
        ] {
            assert_eq!(
                classify_confirmation(text),
                Confirmation::Affirmative,
                "{text}"
            );
        }
        for text in [
            "No",
            "nope",
            "Stop.",
            "cancel",
            "don't",
            "never mind",
            "wait",
        ] {
            assert_eq!(
                classify_confirmation(text),
                Confirmation::Negative,
                "{text}"
            );
        }
        assert_eq!(classify_confirmation("No, stop."), Confirmation::Negative);
        assert_eq!(
            classify_confirmation("yes, go ahead"),
            Confirmation::Affirmative
        );
        assert_eq!(
            classify_confirmation("no, cancel that"),
            Confirmation::Unclear
        );
        assert_eq!(
            classify_confirmation("Um, yes please"),
            Confirmation::Affirmative
        );
        assert_eq!(
            classify_confirmation("uh no thanks"),
            Confirmation::Negative
        );
        for text in [
            "yes but not the second one",
            "yes if it is only the build directory",
            "well I think so",
            "sure, after you show me the diff",
            "delete the temp files instead",
            "no wait yes",
        ] {
            assert_eq!(classify_confirmation(text), Confirmation::Unclear, "{text}");
        }
        assert_eq!(classify_confirmation(""), Confirmation::Unclear);
        assert_eq!(classify_confirmation("   "), Confirmation::Unclear);
    }

    #[test]
    fn classifier_interruption_parity() {
        for text in [
            "Stop talking.",
            "Be quiet",
            "That's enough",
            "stop",
            "Hold on",
            "Shut up!",
        ] {
            assert_eq!(
                classify_utterance(text, true),
                UtteranceIntent::StopSpeaking,
                "{text}"
            );
        }
        for text in [
            "Never mind, cancel that.",
            "Cancel that",
            "Forget it",
            "Stop the build",
            "Abort the run",
            "Don't bother",
            "Stop working on that",
        ] {
            assert_eq!(
                classify_utterance(text, true),
                UtteranceIntent::CancelTask,
                "{text}"
            );
        }
        for text in [
            "No, I meant the Vulkan backend.",
            "Actually, check the docs instead.",
            "That's not right",
            "Not the Metal one, the Vulkan one",
        ] {
            assert_eq!(
                classify_utterance(text, true),
                UtteranceIntent::Correction,
                "{text}"
            );
        }
        for text in [
            "While that runs, what time is the meeting?",
            "How's it going?",
            "Is it done yet?",
            "Any progress?",
        ] {
            assert_eq!(
                classify_utterance(text, true),
                UtteranceIntent::FollowUp,
                "{text}"
            );
        }
        assert_eq!(
            classify_utterance("Why did the build stop working last week?", false),
            UtteranceIntent::NewRequest
        );
        assert_eq!(
            classify_utterance("Can you explain how cancellation works?", false),
            UtteranceIntent::NewRequest
        );
        assert_eq!(
            classify_utterance("What cancels a download?", false),
            UtteranceIntent::NewRequest
        );
        assert_eq!(
            classify_utterance("What time is the standup?", false),
            UtteranceIntent::NewRequest
        );
        assert_eq!(
            classify_utterance("What time is the standup?", true),
            UtteranceIntent::FollowUp
        );
        assert!(is_control_intent(UtteranceIntent::StopSpeaking));
        assert!(is_control_intent(UtteranceIntent::CancelTask));
        assert!(!is_control_intent(UtteranceIntent::Correction));
        assert_eq!(classify_utterance("   ", false), UtteranceIntent::FollowUp);
    }

    #[test]
    fn echo_guard_and_thin_transcripts() {
        let spoken = "One test failed: the oggOpus muxer test in the audio suite.";
        assert!(is_echo_of_spoken_text(
            "one test failed the oggopus muxer test",
            Some(spoken)
        ));
        assert!(is_echo_of_spoken_text(
            "ONE TEST FAILED THE OGGOPUS MUXER TEST!",
            Some(spoken)
        ));
        assert!(!is_echo_of_spoken_text("Why did it fail?", Some(spoken)));
        assert!(!is_echo_of_spoken_text(
            "Show me the oggOpus muxer test",
            Some(spoken)
        ));
        assert!(!is_echo_of_spoken_text(
            "You said one test failed in the oggOpus muxer test, so please open that file and explain what the audio suite is checking there.",
            Some(spoken)
        ));
        assert!(!is_echo_of_spoken_text("Stop talking.", Some(spoken)));
        assert!(!is_echo_of_spoken_text(
            "No, I meant the Vulkan backend.",
            Some(spoken)
        ));
        assert!(!is_echo_of_spoken_text("anything at all", None));
        assert!(!is_echo_of_spoken_text("anything at all", Some("")));
        assert!(!is_echo_of_spoken_text("", Some(spoken)));
        assert!(!is_echo_of_spoken_text("test test test test", Some(spoken)));

        for text in [
            "", " ", ".", "a", "uh", "um", "hmm", "uh um", "Mm-hmm", "...",
        ] {
            assert!(is_too_thin_to_submit(text), "{text}");
        }
        for text in ["yes", "No.", "stop", "One.", "Vulkan", "the docs"] {
            assert!(!is_too_thin_to_submit(text), "{text}");
        }
    }

    #[test]
    fn speculative_transcript_exact_audio_match() {
        let snapshot = SpeculativeTranscript {
            utterance_id: "utt-1".into(),
            voiced_frames: 25,
            sample_count: 14400,
        };
        let closed = |id: &str, frames, samples| ClosedUtterance {
            id: id.into(),
            voiced_frames: frames,
            sample_count: samples,
        };
        assert!(covers_utterance(
            Some(&snapshot),
            &closed("utt-1", 25, 14400)
        ));
        assert!(!covers_utterance(
            Some(&snapshot),
            &closed("utt-1", 40, 21600)
        ));
        assert!(!covers_utterance(
            Some(&snapshot),
            &closed("utt-2", 25, 14400)
        ));
        assert!(!covers_utterance(
            Some(&snapshot),
            &closed("utt-1", 25, 19200)
        ));
        assert!(!covers_utterance(None, &closed("utt-1", 25, 14400)));
    }

    #[test]
    fn spoken_question_answers_through_agent_once() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Which test is failing?");
        let started = agent_starts(&mut c);
        assert_eq!(started.len(), 1);
        let correlation = started[0].0.clone();
        complete_agent(&mut c, &correlation, "The voice adapter test is failing.");
        let snapshot = c.snapshot();
        let sources: Vec<_> = snapshot.messages.iter().map(|m| m.source).collect();
        assert_eq!(
            sources,
            vec![MessageSource::UserVoice, MessageSource::AssistantAgent]
        );
        assert_eq!(assistant_messages(&c).len(), 1);
        assert_eq!(snapshot.responses[0].status, ResponseStatus::Delivered);
        assert_eq!(
            snapshot.responses[0].authoritative_message_id,
            Some(snapshot.messages[1].id.clone())
        );
    }

    #[test]
    fn mutes_personaplex_while_background_turn_runs_and_unmutes_on_answer() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Run the tests and tell me what broke.");
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(false)))
        );
        let correlation = submitted_agents(&effects)[0].0.clone();

        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        c.on_agent_event(AgentCoordinatorEvent::ToolStarted {
            correlation_id: correlation.clone(),
            tool_call_id: "c1".into(),
            tool: "shell".into(),
        });
        assert!(
            c.drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(true)))
        );
        c.on_agent_event(AgentCoordinatorEvent::ToolCompleted {
            correlation_id: correlation.clone(),
            tool_call_id: "c1".into(),
            tool: "shell".into(),
            outcome: "1 test failed".into(),
        });
        assert_eq!(
            c.snapshot().task.unwrap().confirmed_results,
            vec!["1 test failed"]
        );

        c.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation,
            text: "One test failed: oggOpus.".into(),
        });
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(true)))
        );
        assert_eq!(
            c.snapshot().messages.last().unwrap().content,
            "One test failed: oggOpus."
        );
    }

    #[test]
    fn typed_input_routes_to_same_agent_without_speaking_and_falls_back_to_chat() {
        let mut c = live_with(|cfg| {
            cfg.voice_background_routing = VoiceBackgroundRouting::Always;
        });
        c.submit_text("Check the Vulkan backend.", false);
        let started = agent_starts(&mut c);
        assert_eq!(started[0].1, "Check the Vulkan backend.");
        complete_agent(&mut c, &started[0].0, "Vulkan builds cleanly.");
        let snapshot = c.snapshot();
        assert_eq!(snapshot.messages[0].source, MessageSource::UserText);
        assert_eq!(assistant_messages(&c).len(), 1);

        let mut no_agent = SessionCoordinator::new(config());
        no_agent.set_agent_session(None);
        no_agent.attach("conv-1", Vec::new(), None, None);
        no_agent.submit_text("Hello there.", false);
        let effects = no_agent.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::ChatResponseStarted { .. }))
        );
        assert_eq!(no_agent.snapshot().responses[0].owner, ResponseOwner::Chat);
        no_agent.chat_completed("turn-1", "Hi!");
        assert_eq!(
            no_agent.snapshot().messages[1].source,
            MessageSource::AssistantChat
        );
    }

    #[test]
    fn voice_destination_routing_matches_coordinator_policy() {
        let mut auto = harness(VoiceConfig {
            voice_session_target: VoiceSessionTarget::Chat,
            voice_background_routing: VoiceBackgroundRouting::Auto,
            ..Default::default()
        });
        let generation = auto.start_voice_session().unwrap();
        auto.voice_started(generation, "voice-1", 0);
        auto.drain_effects();
        speak(&mut auto, "utt-1", "How are you?");
        assert!(submitted_agents(&auto.drain_effects()).is_empty());
        assert!(auto.snapshot().messages.is_empty());
        assert!(
            auto.snapshot()
                .notice
                .unwrap()
                .contains("background model not called")
        );

        let mut explicit = harness(VoiceConfig {
            voice_session_target: VoiceSessionTarget::Chat,
            voice_background_routing: VoiceBackgroundRouting::Explicit,
            ..Default::default()
        });
        explicit.set_agent_session(None);
        let generation = explicit.start_voice_session().unwrap();
        explicit.voice_started(generation, "voice-1", 0);
        explicit.drain_effects();
        speak(
            &mut explicit,
            "utt-1",
            "Could you explain why that approach would be safer than the alternative?",
        );
        assert!(
            explicit
                .drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::ChatResponseStarted { .. }))
        );
        assert!(explicit.snapshot().messages.is_empty());
        speak(&mut explicit, "utt-2", "Check the repository");
        assert!(
            explicit
                .drain_effects()
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::ChatResponseStarted { .. }))
        );

        let mut neither = live_with(|cfg| {
            cfg.voice_session_target = VoiceSessionTarget::Neither;
            cfg.voice_background_routing = VoiceBackgroundRouting::Always;
        });
        speak(&mut neither, "utt-1", "Just talking.");
        assert!(neither.drain_effects().is_empty());
        assert!(neither.snapshot().messages.is_empty());

        let mut agent_only = live_with(|cfg| {
            cfg.voice_session_target = VoiceSessionTarget::Agent;
        });
        agent_only.set_agent_session(None);
        speak(&mut agent_only, "utt-1", "Run the tests.");
        assert!(assistant_messages(&agent_only).is_empty());
        assert_eq!(
            agent_only.snapshot().messages.last().unwrap().status,
            MessageStatus::Failed
        );
        assert!(
            agent_only
                .snapshot()
                .notice
                .unwrap()
                .contains("no agent session")
        );
    }

    #[test]
    fn mute_on_route_opens_and_closes_around_speculative_transcripts() {
        // Keep the explicit Chat target here rather than live_with's Agent default.
        let mut c = {
            let mut cfg = config();
            cfg.voice_session_target = VoiceSessionTarget::Chat;
            cfg.voice_background_routing = VoiceBackgroundRouting::Auto;
            let mut coordinator = harness(cfg);
            let generation = coordinator.start_voice_session().unwrap();
            coordinator.voice_started(generation, "voice-1", 0);
            coordinator.drain_effects();
            coordinator
        };
        c.on_voice_event(CoordinatorVoiceEvent::UserSpeechStarted {
            utterance_id: "utt-1".into(),
        });
        assert!(
            c.drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(false)))
        );
        c.on_voice_event(CoordinatorVoiceEvent::UserTranscriptPartial {
            utterance_id: "utt-1".into(),
            text: "Run the tests".into(),
        });
        assert!(
            c.drain_effects()
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(false)))
        );
        speak(&mut c, "utt-1", "How are you?");
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(true)))
        );

        c.on_voice_event(CoordinatorVoiceEvent::UserTranscriptPartial {
            utterance_id: "utt-2".into(),
            text: "Run the tests".into(),
        });
        c.drain_effects();
        c.on_voice_event(CoordinatorVoiceEvent::TranscriptionEmpty {
            utterance_id: "utt-2".into(),
            reason: None,
        });
        assert!(
            c.drain_effects()
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(true)))
        );

        let mut neither = live_with(|cfg| {
            cfg.voice_session_target = VoiceSessionTarget::Neither;
            cfg.voice_background_routing = VoiceBackgroundRouting::Auto;
        });
        neither.on_voice_event(CoordinatorVoiceEvent::UserSpeechStarted {
            utterance_id: "u".into(),
        });
        neither.on_voice_event(CoordinatorVoiceEvent::UserTranscriptPartial {
            utterance_id: "u".into(),
            text: "Run the tests".into(),
        });
        assert!(
            neither
                .drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::VoiceSetModelAudioEnabled(false)))
        );
    }

    #[test]
    fn interruption_controls_are_separate_and_cancel_targets_the_right_turn() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Start the long job.");
        let correlation = agent_starts(&mut c)[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        c.drain_effects();

        speak(&mut c, "utt-2", "Stop talking.");
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceStopSpeaking))
        );
        assert!(
            effects
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::AgentCancel { .. }))
        );
        assert_eq!(
            c.snapshot().active_correlation_id.as_deref(),
            Some(correlation.as_str())
        );
        assert!(agent_starts(&mut c).is_empty());

        speak(&mut c, "utt-3", "Never mind, cancel that.");
        let effects = c.drain_effects();
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentCancel { correlation_id, .. } if correlation_id == &correlation)));
        assert!(c.snapshot().active_correlation_id.is_none());
        assert_eq!(
            c.snapshot().messages.last().unwrap().role,
            ConversationRole::System
        );
    }

    #[test]
    fn correction_supersedes_queued_turns_without_touching_active() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Check the Metal backend.");
        let first = agent_starts(&mut c)[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: first.clone(),
        });
        c.drain_effects();

        speak(&mut c, "utt-2", "And also check the docs.");
        c.drain_effects();
        assert_eq!(c.snapshot().queue.len(), 1);
        speak(&mut c, "utt-3", "No, I meant the Vulkan backend.");
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::AgentCancel { .. }))
        );
        assert_eq!(
            c.snapshot().active_correlation_id.as_deref(),
            Some(first.as_str())
        );
        let snapshot = c.snapshot();
        let queued = snapshot
            .messages
            .iter()
            .find(|m| m.content.contains("the docs"))
            .unwrap();
        assert_eq!(queued.status, MessageStatus::Superseded);
        assert!(
            c.snapshot()
                .messages
                .iter()
                .any(|m| m.content.contains("Vulkan"))
        );
        assert_eq!(
            c.snapshot()
                .messages
                .iter()
                .filter(|m| m.role == ConversationRole::User)
                .count(),
            3
        );
    }

    #[test]
    fn stale_cancellation_ignored_and_barge_in_configurable() {
        let mut c = live_with(|cfg| {
            cfg.interrupt_cancels_agent = true;
        });
        speak(&mut c, "utt-1", "Kick off the build.");
        let first = agent_starts(&mut c)[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: first.clone(),
        });
        complete_agent(&mut c, &first, "First answer.");
        speak(&mut c, "utt-2", "Second question.");
        let second = agent_starts(&mut c)[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: second.clone(),
        });
        c.drain_effects();
        assert!(!c.cancel_agent_task(Some(&first)));
        assert!(
            c.drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::AgentCancel { .. }))
        );
        assert_eq!(
            c.snapshot().active_correlation_id.as_deref(),
            Some(second.as_str())
        );

        c.on_voice_event(CoordinatorVoiceEvent::UserSpeechStarted {
            utterance_id: "utt-3".into(),
        });
        let effects = c.drain_effects();
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentCancel { correlation_id, .. } if correlation_id == &second)));
        assert_eq!(c.metrics().agent_tasks_cancelled_by_interruption, 1);
    }

    #[test]
    fn queueing_runs_one_agent_turn_at_a_time_and_interrupt_ahead() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "One.");
        let first = agent_starts(&mut c)[0].0.clone();
        speak(&mut c, "utt-2", "Two.");
        c.drain_effects();
        assert_eq!(c.snapshot().queue.len(), 1);
        let effects = complete_agent(&mut c, &first, "Answer one.");
        let started = submitted_agents(&effects);
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].1, "Two.");
        assert_eq!(c.snapshot().queue.len(), 0);

        let mut typed = live_with(|_| {});
        typed.submit_text("First.", false);
        let first_corr = agent_starts(&mut typed)[0].0.clone();
        typed.submit_text("Second.", false);
        typed.submit_text("Urgent.", true);
        let effects = typed.drain_effects();
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentCancel { correlation_id, .. } if correlation_id == &first_corr)));
        let started = submitted_agents(&effects);
        assert_eq!(started.last().unwrap().1, "Urgent.");
        assert_eq!(
            typed
                .snapshot()
                .queue
                .iter()
                .map(|t| t.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Second."]
        );
    }

    #[test]
    fn clear_queued_turns_keeps_running_and_failed_response_drains_queue() {
        let mut c = live_with(|_| {});
        c.submit_text("First.", false);
        let first = agent_starts(&mut c)[0].0.clone();
        c.submit_text("Second.", false);
        c.clear_queued_turns();
        assert_eq!(c.snapshot().queue.len(), 0);
        assert_eq!(c.snapshot().responses[1].status, ResponseStatus::Cancelled);
        c.agent_run_cancelled(&first);
        assert!(agent_starts(&mut c).is_empty());

        let mut failed = live_with(|_| {});
        failed.submit_text("First.", false);
        let first = agent_starts(&mut failed)[0].0.clone();
        failed.submit_text("Second.", false);
        failed.on_agent_event(AgentCoordinatorEvent::RunFailed {
            correlation_id: first,
            error: "daemon unavailable".into(),
        });
        let effects = failed.drain_effects();
        assert!(effects.iter().any(
            |e| matches!(e, CoordinatorEffect::AgentSubmit { text, .. } if text == "Second.")
        ));
        assert!(
            failed
                .snapshot()
                .notice
                .unwrap()
                .contains("daemon unavailable")
        );
        assert_eq!(
            failed.snapshot().responses[0].status,
            ResponseStatus::Failed
        );
    }

    #[test]
    fn voice_session_renewal_config_change_duration_and_safe_boundary() {
        let mut c = live_with(|cfg| {
            cfg.voice_session_target = VoiceSessionTarget::Agent;
            cfg.voice_background_routing = VoiceBackgroundRouting::Auto;
        });
        assert!(
            c.context(None)
                .behavioral_rules
                .join(" ")
                .contains("lightweight turns")
        );
        let mut new_config = c.config().clone();
        new_config.voice_session_target = VoiceSessionTarget::Agent;
        new_config.voice_background_routing = VoiceBackgroundRouting::Always;
        c.set_config(new_config);
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceEndSession))
        );
        let renewal = effects.iter().find_map(|e| match e {
            CoordinatorEffect::VoiceStartSession {
                generation,
                renewal_reason,
                ..
            } => Some((*generation, renewal_reason.clone())),
            _ => None,
        });
        let (generation, reason) = renewal.expect("renewal start");
        assert_eq!(reason.as_deref(), Some("voice routing settings changed"));
        c.voice_started(generation, "voice-2", c.now());
        assert_eq!(c.metrics().voice_session_renewals, 1);
        assert_eq!(
            c.events
                .events_of_type(SessionEventType::VoiceSessionRenewed)
                .len(),
            1
        );
        assert!(
            c.context(None)
                .behavioral_rules
                .join(" ")
                .contains("background assistant")
        );

        // Duration limit defers until active turn completes.
        let mut deferred = live_with(|cfg| {
            cfg.voice_session_max_duration_ms = 1_000;
        });
        speak(&mut deferred, "utt-1", "Start something long.");
        let correlation = agent_starts(&mut deferred)[0].0.clone();
        deferred.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        deferred.drain_effects();
        deferred.advance_clock(1_500);
        deferred.tick();
        assert!(deferred.renewal_pending());
        assert!(
            deferred
                .drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::VoiceEndSession))
        );
        deferred.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation,
            text: "Finished.".into(),
        });
        let effects = deferred.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceEndSession))
        );
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::VoiceStartSession { renewal_reason: Some(reason), .. } if reason == "voice session duration limit")));

        // Confirmed tool results and summary survive renewal.
        let mut context = live_with(|cfg| {
            cfg.voice_session_target = VoiceSessionTarget::Agent;
        });
        speak(&mut context, "utt-1", "Remember this task.");
        let corr = agent_starts(&mut context)[0].0.clone();
        context.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: corr.clone(),
        });
        context.on_agent_event(AgentCoordinatorEvent::ToolCompleted {
            correlation_id: corr.clone(),
            tool_call_id: "c1".into(),
            tool: "shell".into(),
            outcome: "oggOpus failed".into(),
        });
        complete_agent(&mut context, &corr, "Noted: the failing oggOpus test.");
        context.drain_effects();
        context.update_summary(None);
        let summary = context.summary().to_owned();
        assert!(summary.contains("oggOpus"));
        let effects = context.drain_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::PersistSummary { .. }))
        );
    }

    #[test]
    fn voice_lifecycle_abort_error_and_late_transcript() {
        let mut c = harness(config());
        let generation = c.start_voice_session().unwrap();
        assert_eq!(c.snapshot().voice_status, VoiceStatus::Starting);
        c.end_voice_session();
        assert_eq!(c.snapshot().voice_status, VoiceStatus::Off);
        c.voice_started(generation, "stale", 0);
        assert!(
            c.drain_effects()
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceEndSession))
        );
        assert!(c.snapshot().voice_session_id.is_none());

        let mut live = live_with(|_| {});
        let correlation = {
            speak(&mut live, "utt-1", "Keep going without me.");
            agent_starts(&mut live)[0].0.clone()
        };
        live.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        live.on_voice_event(CoordinatorVoiceEvent::SessionError {
            error: "PersonaPlex process exited.".into(),
            fatal: true,
        });
        assert_eq!(live.snapshot().voice_status, VoiceStatus::Error);
        assert!(
            live.drain_effects()
                .iter()
                .any(|e| matches!(e, CoordinatorEffect::VoiceEndSession))
        );
        live.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation,
            text: "Still finished the job.".into(),
        });
        assert_eq!(
            assistant_messages(&live)[0].content,
            "Still finished the job."
        );

        let mut ended = live_with(|_| {});
        ended.end_voice_session();
        ended.drain_effects();
        speak(&mut ended, "utt-late", "This should not submit.");
        assert!(ended.drain_effects().is_empty());
    }

    #[test]
    fn attach_behaviour_and_conversation_summary() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Keep going.");
        let correlation = agent_starts(&mut c)[0].0.clone();
        c.attach("conv-1", Vec::new(), None, Some("agent-1".into()));
        assert_eq!(
            c.snapshot().active_correlation_id.as_deref(),
            Some(correlation.as_str())
        );
        c.attach("conv-2", Vec::new(), None, Some("agent-2".into()));
        let effects = c.drain_effects();
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentCancel { correlation_id, .. } if correlation_id == &correlation)));
        assert!(c.snapshot().active_correlation_id.is_none());
        assert_eq!(c.snapshot().conversation_id.as_deref(), Some("conv-2"));

        let mut restored = SessionCoordinator::new(config());
        restored.attach(
            "conv-1",
            vec![ConversationMessage {
                id: "msg-old".into(),
                conversation_id: "conv-1".into(),
                role: ConversationRole::User,
                source: MessageSource::UserVoice,
                content: "Earlier, by voice.".into(),
                created_at: 0,
                correlation_id: None,
                status: MessageStatus::Final,
                metadata: Value::Null,
            }],
            Some("Investigating a failing test.".into()),
            Some("agent-1".into()),
        );
        assert_eq!(
            restored.snapshot().agent_session_id.as_deref(),
            Some("agent-1")
        );
        assert_eq!(restored.snapshot().messages.len(), 1);
        let generation = restored.start_voice_session().unwrap();
        let effects = restored.drain_effects();
        let context = effects.iter().find_map(|e| match e {
            CoordinatorEffect::VoiceStartSession { context, .. } => Some(context.clone()),
            _ => None,
        });
        assert_eq!(
            context.unwrap().conversation_summary,
            "Investigating a failing test."
        );
        let _ = generation;
    }

    #[test]
    fn duplicate_transcript_response_and_partial_display() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Only once, please.");
        speak(&mut c, "utt-1", "Only once, please.");
        assert_eq!(agent_starts(&mut c).len(), 1);
        assert_eq!(c.snapshot().queue.len(), 0);
        assert_eq!(c.metrics().duplicate_events_ignored, 1);

        let mut final_dup = live_with(|_| {});
        speak(&mut final_dup, "utt-1", "Answer me.");
        let correlation = agent_starts(&mut final_dup)[0].0.clone();
        final_dup.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        final_dup.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation.clone(),
            text: "The answer.".into(),
        });
        final_dup.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation,
            text: "The answer.".into(),
        });
        final_dup.drain_effects();
        assert_eq!(assistant_messages(&final_dup).len(), 1);
        assert_eq!(final_dup.metrics().duplicate_events_ignored, 1);

        let mut partial = live_with(|_| {});
        partial.on_voice_event(CoordinatorVoiceEvent::UserTranscriptPartial {
            utterance_id: "utt-1".into(),
            text: "delete every".into(),
        });
        partial.on_voice_event(CoordinatorVoiceEvent::UserTranscriptPartial {
            utterance_id: "utt-1".into(),
            text: "delete everything?".into(),
        });
        assert_eq!(partial.snapshot().partial_transcript, "delete everything?");
        assert!(
            partial
                .drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::AgentSubmit { .. }))
        );
        speak(
            &mut partial,
            "utt-1",
            "Tell me about everything in the repository.",
        );
        let started = agent_starts(&mut partial);
        assert_eq!(started[0].1, "Tell me about everything in the repository.");
        assert_eq!(partial.snapshot().partial_transcript, "");
    }

    #[test]
    fn trust_boundary_rejects_voice_claims_and_echo() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Did the build pass?");
        let correlation = agent_starts(&mut c)[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation,
        });
        c.drain_effects();
        c.on_voice_event(CoordinatorVoiceEvent::ModelText {
            text: "Yes, the build passed!".into(),
        });
        assert!(assistant_messages(&c).is_empty());
        assert_eq!(c.metrics().voice_claims_rejected, 1);
        assert!(c.snapshot().voice_model_text.contains("the build passed"));

        let mut echo = live_with(|_| {});
        echo.on_voice_event(CoordinatorVoiceEvent::ModelText {
            text: "one test failed the oggopus muxer test".into(),
        });
        echo.drain_effects();
        speak(
            &mut echo,
            "utt-echo",
            "One test failed the oggOpus muxer test!",
        );
        assert!(echo.drain_effects().is_empty());
        assert!(echo.snapshot().messages.is_empty());
    }

    #[test]
    fn failure_flows_surface_notice_and_keep_conversation_clean() {
        let mut c = live_with(|_| {});
        speak(&mut c, "utt-1", "Run the build.");
        let correlation = agent_starts(&mut c)[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        c.on_agent_event(AgentCoordinatorEvent::ToolFailed {
            correlation_id: correlation.clone(),
            tool_call_id: "c1".into(),
            tool: "shell".into(),
            error: "exit 1".into(),
        });
        assert_eq!(
            c.events.events_of_type(SessionEventType::ToolFailed).len(),
            1
        );
        c.on_agent_event(AgentCoordinatorEvent::RunFailed {
            correlation_id: correlation,
            error: "The model engine crashed.".into(),
        });
        assert!(assistant_messages(&c).is_empty());
        assert!(
            c.snapshot()
                .notice
                .unwrap()
                .contains("The model engine crashed")
        );
        assert_eq!(c.snapshot().responses[0].status, ResponseStatus::Failed);
        assert_eq!(
            c.snapshot().messages.last().unwrap().status,
            MessageStatus::Failed
        );
        assert!(c.snapshot().active_correlation_id.is_none());

        let mut submit_fail = live_with(|_| {});
        speak(&mut submit_fail, "utt-1", "Try anyway.");
        let correlation = agent_starts(&mut submit_fail)[0].0.clone();
        submit_fail.agent_submit_failed(&correlation, "The agent worker is not running.");
        assert_eq!(
            submit_fail.snapshot().responses[0].status,
            ResponseStatus::Failed
        );
        assert!(submit_fail.snapshot().active_correlation_id.is_none());
        assert!(submit_fail.snapshot().messages.last().unwrap().status == MessageStatus::Failed);
    }

    #[test]
    fn spoken_confirmation_approvals_fail_closed_and_record_decisions() {
        let hold = |cfg: Option<fn(&mut VoiceConfig)>| {
            let mut c = match cfg {
                Some(f) => live_with(f),
                None => live_with(|_| {}),
            };
            c.set_clock(1_000);
            speak(&mut c, "utt-1", "Clean up the build directory.");
            let correlation = agent_starts(&mut c)[0].0.clone();
            c.on_agent_event(AgentCoordinatorEvent::RunStarted {
                correlation_id: correlation.clone(),
            });
            c.on_agent_event(AgentCoordinatorEvent::ApprovalRequired {
                correlation_id: correlation.clone(),
                approval_id: "apv-1".into(),
                tool: "shell_run".into(),
                summary: "Run rm -rf build in /work/brazier".into(),
                risk: "destructive".into(),
                environment: "host".into(),
                execution_location: location(),
            });
            c.drain_effects();
            (c, correlation)
        };

        let (mut c, _) = hold(None);
        assert!(c.snapshot().notice.unwrap().contains("Run rm -rf build"));
        assert_eq!(c.snapshot().pending_approval.unwrap().approval_id, "apv-1");
        assert_eq!(
            c.snapshot().pending_approval.unwrap().execution_location,
            location()
        );

        speak(&mut c, "utt-2", "Yes");
        let effects = c.drain_effects();
        let decision = effects.iter().find_map(|e| match e {
            CoordinatorEffect::AgentDecideApproval {
                approval,
                decision,
                note,
                ..
            } => Some((approval.approval_id.clone(), decision.clone(), note.clone())),
            _ => None,
        });
        assert_eq!(
            decision,
            Some((
                "apv-1".into(),
                "approve".into(),
                Some("Spoken answer: “Yes”".into())
            ))
        );
        assert!(c.snapshot().pending_approval.is_none());
        c.complete_approval_decision("apv-1", Ok(()));
        c.drain_effects();
        assert!(
            c.snapshot()
                .messages
                .last()
                .unwrap()
                .content
                .contains("Allowed by voice")
        );
        assert_eq!(c.metrics().approvals_spoken_approved, 1);
        assert_eq!(
            c.snapshot()
                .messages
                .iter()
                .filter(|m| m.role == ConversationRole::User)
                .count(),
            1
        );

        let (mut deny, _) = hold(None);
        speak(&mut deny, "utt-2", "No, stop.");
        let effects = deny.drain_effects();
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentDecideApproval { decision, .. } if decision == "deny")));
        deny.complete_approval_decision("apv-1", Ok(()));
        deny.drain_effects();
        assert!(
            deny.snapshot()
                .messages
                .last()
                .unwrap()
                .content
                .contains("Refused by voice")
        );
        assert_eq!(deny.metrics().approvals_spoken_denied, 1);

        let (mut unclear, _) = hold(None);
        speak(&mut unclear, "utt-2", "yes but only the temp files");
        assert!(
            unclear
                .drain_effects()
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::AgentDecideApproval { .. }))
        );
        assert_eq!(
            unclear.snapshot().pending_approval.unwrap().approval_id,
            "apv-1"
        );
        assert!(
            unclear
                .snapshot()
                .notice
                .unwrap()
                .contains("not a yes or a no")
        );
        assert_eq!(unclear.metrics().approvals_unclear, 1);

        let (mut failed, _) = hold(None);
        speak(&mut failed, "utt-2", "Yes");
        failed.drain_effects();
        failed.complete_approval_decision("apv-1", Err(anyhow!("daemon unreachable")));
        assert_eq!(
            failed.snapshot().pending_approval.unwrap().approval_id,
            "apv-1"
        );
        assert!(
            failed
                .snapshot()
                .notice
                .unwrap()
                .contains("daemon unreachable")
        );

        let (mut expired, _) = hold(None);
        speak(&mut expired, "utt-2", "Yes");
        expired.drain_effects();
        expired.complete_approval_decision("apv-1", Err(anyhow!("approval already decided")));
        assert!(expired.snapshot().pending_approval.is_none());

        let (mut manual, _) = hold(None);
        manual.resolve_approval("deny");
        let effects = manual.drain_effects();
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentDecideApproval { decision, via, .. } if decision == "deny" && via == "the UI")));
        manual.complete_approval_decision("apv-1", Ok(()));
        manual.drain_effects();
        assert!(
            manual
                .snapshot()
                .messages
                .last()
                .unwrap()
                .content
                .contains("Refused by the UI")
        );

        // cancel that cancels the held task instead of answering approval
        let (mut cancelled, correlation) = hold(None);
        speak(&mut cancelled, "utt-2", "Cancel that.");
        let effects = cancelled.drain_effects();
        assert!(
            effects
                .iter()
                .all(|e| !matches!(e, CoordinatorEffect::AgentDecideApproval { .. }))
        );
        assert!(effects.iter().any(|e| matches!(e, CoordinatorEffect::AgentCancel { correlation_id, .. } if correlation_id == &correlation)));
        assert!(cancelled.snapshot().pending_approval.is_none());
    }

    #[test]
    fn observability_metrics_transcription_and_diagnostics() {
        let mut c = live_with(|_| {});
        c.set_clock(1_000);
        speak(&mut c, "utt-1", "How long did that take?");
        let correlation = agent_starts(&mut c)[0].0.clone();
        c.advance_clock(120);
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        assert_eq!(c.metrics().transcript_to_agent_start_ms, vec![120]);
        c.drain_effects();

        let mut costs = live_with(|_| {});
        costs.on_voice_event(CoordinatorVoiceEvent::TranscriptionMeasured {
            utterance_id: "utt-1".into(),
            engine: "whisper.cpp".into(),
            round_trip_ms: 400.0,
            waited_ms: 20.0,
            engine_ms: Some(380.0),
            audio_seconds: 2.0,
            started_at_pause: true,
        });
        costs.on_voice_event(CoordinatorVoiceEvent::TranscriptionMeasured {
            utterance_id: "utt-2".into(),
            engine: "whisper.cpp".into(),
            round_trip_ms: 600.0,
            waited_ms: 600.0,
            engine_ms: Some(560.0),
            audio_seconds: 2.0,
            started_at_pause: false,
        });
        costs.on_voice_event(CoordinatorVoiceEvent::TranscriptionMeasured {
            utterance_id: "utt-3".into(),
            engine: "streaming-asr".into(),
            round_trip_ms: 180.0,
            waited_ms: 180.0,
            engine_ms: Some(150.0),
            audio_seconds: 2.0,
            started_at_pause: false,
        });
        costs.drain_effects();
        let snapshot = costs.snapshot();
        assert_eq!(
            snapshot.transcription,
            vec![
                TranscriptionCost {
                    engine: "whisper.cpp".into(),
                    utterances: 2,
                    last_ms: 600.0,
                    average_ms: 500,
                    average_wait_ms: 310,
                    started_at_pause: 1,
                    real_time_factor: 0.25,
                },
                TranscriptionCost {
                    engine: "streaming-asr".into(),
                    utterances: 1,
                    last_ms: 180.0,
                    average_ms: 180,
                    average_wait_ms: 180,
                    started_at_pause: 0,
                    real_time_factor: 0.09,
                },
            ]
        );
        assert_eq!(costs.metrics().transcript_wait_ms, vec![20.0, 600.0, 180.0]);
        assert!(!costs.diagnostics().is_empty());
        assert_eq!(
            costs
                .events
                .events_of_type(SessionEventType::UserVoiceTranscribed)
                .len(),
            3
        );
    }

    #[test]
    fn event_log_dedupes_and_bounds_history() {
        let mut log = SessionEventLog::default();
        let event = |id: &str| SessionEvent {
            event_id: id.into(),
            conversation_id: "conv".into(),
            correlation_id: "turn".into(),
            timestamp: 0,
            source: EventSource::Coordinator,
            event_type: SessionEventType::AgentStarted,
            payload: json!({}),
        };
        assert!(log.emit(event("e1"), Some("key")));
        assert!(!log.emit(event("e2"), Some("key")));
        assert_eq!(log.duplicate_count(), 1);
        assert!(log.has_seen("key"));
        for index in 0..600 {
            log.remember(&format!("key-{index}"));
        }
        assert!(!log.has_seen("key"));
    }

    #[test]
    fn hearing_state_and_voice_session_tick_reset() {
        let mut c = live_with(|cfg| {
            cfg.voice_session_max_duration_ms = 1_000;
        });
        c.on_voice_event(CoordinatorVoiceEvent::UserSpeechStarted {
            utterance_id: "utt-mid".into(),
        });
        c.on_voice_event(CoordinatorVoiceEvent::UserTranscriptPartial {
            utterance_id: "utt-mid".into(),
            text: "half-finished".into(),
        });
        c.on_voice_event(CoordinatorVoiceEvent::TranscriptionStarted {
            utterance_id: "utt-mid".into(),
        });
        assert_eq!(c.snapshot().hearing, Hearing::Transcribing);
        assert_eq!(c.snapshot().partial_transcript, "half-finished");
        c.advance_clock(1_500);
        c.tick();
        let effects = c.drain_effects();
        let generation = effects
            .iter()
            .find_map(|e| match e {
                CoordinatorEffect::VoiceStartSession { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("renewal start");
        c.voice_started(generation, "voice-2", c.now());
        assert_eq!(c.snapshot().voice_status, VoiceStatus::Live);
        assert_eq!(c.snapshot().hearing, Hearing::Idle);
        assert_eq!(c.snapshot().partial_transcript, "");

        c.on_voice_event(CoordinatorVoiceEvent::TranscriptionEmpty {
            utterance_id: "utt-echo".into(),
            reason: Some("echo".into()),
        });
        assert!(c.snapshot().notice.is_none());
        assert_eq!(c.snapshot().hearing, Hearing::Idle);
        c.on_voice_event(CoordinatorVoiceEvent::UserSpeechStarted {
            utterance_id: "u2".into(),
        });
        assert_eq!(c.snapshot().hearing, Hearing::Speaking);
        c.on_voice_event(CoordinatorVoiceEvent::UtteranceDiscarded {
            utterance_id: "u2".into(),
        });
        assert_eq!(c.snapshot().hearing, Hearing::Idle);
    }
}
