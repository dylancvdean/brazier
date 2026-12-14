//! Shared Voice domain types: actions, jobs, events, and live session configuration.
use super::routing::{AsrAvailability, AsrPreference, VoiceRouting, VoiceTarget};
use crate::session::Options;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoicePhase {
    #[default]
    Idle,
    Starting,
    Live,
    Ending,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HearingState {
    #[default]
    Listening,
    Speaking,
    Transcribing,
}

#[derive(Clone, Debug)]
pub struct LiveSessionConfig {
    pub voice_model: String,
    pub persona: String,
    pub speaker: String,
    pub target: VoiceTarget,
    pub routing: VoiceRouting,
    pub asr_preference: AsrPreference,
    pub asr_available: AsrAvailability,
    pub interrupt_cancels_agent: bool,
    pub conversation_id: String,
    pub conversation_summary: Option<String>,
    pub recent_messages: Vec<Value>,
    pub chat_model: String,
    pub chat_options: Options,
    pub agent_session_id: Option<String>,
}

impl LiveSessionConfig {
    pub fn routes_to_background(&self) -> bool {
        self.target.needs_transcripts() && self.asr_available.any()
    }
}

#[derive(Clone, Debug)]
pub enum VoiceAction {
    Start(Box<LiveSessionConfig>),
    ActivateRuntime(String),
    SaveAsrModel {
        key: &'static str,
        model: Option<String>,
    },
    BindAgentSession {
        session_id: Option<String>,
        conversation_id: String,
        model: String,
        workspace_path: Option<String>,
        permission_mode: String,
        enabled_tools: Option<Vec<String>>,
    },
}

#[derive(Clone, Debug)]
pub enum VoiceJob {
    StopSpeaking(bool),
    CancelTask,
    DecideApproval { id: String, approve: bool },
}

#[derive(Clone, Debug)]
pub enum VoiceEvent {
    Phase(VoicePhase),
    Levels {
        input: f32,
        output: f32,
        noise_floor: f32,
        speaking: bool,
        playback_muted: bool,
    },
    Hearing(HearingState),
    TranscriptPartial(String),
    TranscriptFinal {
        text: String,
        route_status: String,
    },
    AsrMetric {
        engine: String,
        duration_ms: u64,
        audio_ms: u64,
        wait_ms: u64,
    },
    ChatWorking(bool),
    ChatDelta(String),
    ConversationSynced {
        id: String,
        messages: Vec<Value>,
    },
    AgentWorking(bool),
    AgentDelta(String),
    ApprovalRequired(Value),
    ApprovalResolved,
    ApprovalCancelled,
    ApprovalSubmitting(String),
    ApprovalSubmitted {
        id: String,
        approve: bool,
        spoken: bool,
        error: Option<String>,
    },
    AgentSessionBound(String, Value),
    SettingsUpdated(Value),
    Notice(String),
}
