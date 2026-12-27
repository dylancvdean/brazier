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
    collapsed.trim_end_matches([',', ';']).trim().to_owned()
}

fn leading_filler(phrase: &str) -> Option<usize> {
    const FILLERS: &[&str] = &[
        "okay so", "um", "uh", "er", "well", "so", "right", "hey", "hmm",
    ];
    for filler in FILLERS {
        if let Some(rest) = phrase.strip_prefix(filler)
            && (rest.starts_with(',') || rest.starts_with(';') || rest.starts_with(' '))
        {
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
}

#[derive(Clone, Debug, PartialEq)]
enum ApprovalCompletion {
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

impl SessionCoordinator {
    pub fn new() -> Self {
        Self {
            events: SessionEventLog::default(),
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

    pub fn set_agent_session(&mut self, session_id: Option<String>) {
        self.agent_session_id = session_id;
    }

    pub fn has_conversation(&self) -> bool {
        self.conversation_id.is_some()
    }

    pub fn has_response(&self, correlation_id: &str) -> bool {
        self.response(correlation_id).is_some()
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

    fn owner_for(&self, _source: MessageSource) -> Option<ResponseOwner> {
        Some(if self.agent_session_id.is_some() {
            ResponseOwner::Agent
        } else {
            ResponseOwner::Chat
        })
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
        self.finish_active(correlation_id);
    }

    fn finish_active(&mut self, correlation_id: &str) {
        if self.active_correlation_id.as_deref() != Some(correlation_id) {
            return;
        }
        self.active_correlation_id = None;
        self.drain_queue();
    }

    fn drain_queue(&mut self) {
        loop {
            if self.active_correlation_id.is_some() {
                return;
            }
            let Some(next) = self.queue.pop_front() else {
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
                ApprovalCompletion::Ui { pending, .. } => pending,
            };
            pending.approval_id == approval_id
        }) else {
            return;
        };
        let completion = self.approval_completions.remove(index);
        match result {
            Ok(()) => {
                let (pending, decision, via) = match completion {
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
                    ApprovalCompletion::Ui { pending, .. } => pending,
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
        self.finish_active(&target);
        true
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
        if self.diagnostics.len() >= 500 {
            let overflow = self.diagnostics.len() - 499;
            self.diagnostics.drain(..overflow);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn harness() -> SessionCoordinator {
        let mut coordinator = SessionCoordinator::new();
        coordinator.attach("conv-1", Vec::new(), None, Some("agent-1".into()));
        coordinator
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

    #[test]
    fn typed_chat_routes_to_chat_without_agent_binding() {
        let mut c = SessionCoordinator::new();
        c.attach("conv-1", Vec::new(), None, None);
        c.submit_text("Hello", false);
        let effects = c.drain_effects();
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, CoordinatorEffect::ChatResponseStarted { .. }))
        );
        c.chat_completed("turn-1", "Hi!");
        let snapshot = c.snapshot();
        assert_eq!(snapshot.responses[0].owner, ResponseOwner::Chat);
        assert_eq!(snapshot.messages[1].source, MessageSource::AssistantChat);
    }

    #[test]
    fn typed_text_with_agent_binding_submits_agent_turn() {
        let mut c = harness();
        c.submit_text("Check the Vulkan backend.", false);
        let started = submitted_agents(&c.drain_effects());
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].1, "Check the Vulkan backend.");
        assert_eq!(started[0].2, MessageSource::UserText);
        let correlation = started[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        c.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: correlation,
            text: "Vulkan builds cleanly.".into(),
        });
        let snapshot = c.snapshot();
        assert_eq!(snapshot.messages[0].source, MessageSource::UserText);
        assert_eq!(snapshot.messages[1].source, MessageSource::AssistantAgent);
        assert_eq!(snapshot.responses[0].status, ResponseStatus::Delivered);
    }

    #[test]
    fn agent_approval_resolves_from_ui_and_records_decision() {
        let mut c = harness();
        c.set_clock(1_000);
        c.submit_text("Clean up the build directory.", false);
        let correlation = submitted_agents(&c.drain_effects())[0].0.clone();
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: correlation.clone(),
        });
        c.on_agent_event(AgentCoordinatorEvent::ApprovalRequired {
            correlation_id: correlation.clone(),
            approval_id: "apv-1".into(),
            tool: "shell_run".into(),
            summary: "Run rm -rf build".into(),
            risk: "destructive".into(),
            environment: "host".into(),
            execution_location: ExecutionLocation::daemon("d1", "Lab GPU"),
        });
        assert_eq!(c.snapshot().pending_approval.unwrap().approval_id, "apv-1");
        c.resolve_approval("approve");
        let effects = c.drain_effects();
        assert!(effects.iter().any(|effect| matches!(
            effect,
            CoordinatorEffect::AgentDecideApproval { approval, decision, .. }
                if approval.approval_id == "apv-1" && decision == "approve"
        )));
        c.complete_approval_decision("apv-1", Ok(()));
        c.drain_effects();
        assert!(
            c.snapshot()
                .messages
                .last()
                .unwrap()
                .content
                .contains("Allowed by the UI")
        );
    }

    #[test]
    fn queueing_runs_one_agent_turn_at_a_time() {
        let mut c = harness();
        c.submit_text("One.", false);
        let first = submitted_agents(&c.drain_effects())[0].0.clone();
        c.submit_text("Two.", false);
        c.drain_effects();
        assert_eq!(c.snapshot().queue.len(), 1);
        c.on_agent_event(AgentCoordinatorEvent::RunStarted {
            correlation_id: first.clone(),
        });
        c.on_agent_event(AgentCoordinatorEvent::ResponseFinal {
            correlation_id: first,
            text: "Answer one.".into(),
        });
        let effects = c.drain_effects();
        let started = submitted_agents(&effects);
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].1, "Two.");
        assert_eq!(c.snapshot().queue.len(), 0);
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
}
