//! Shared Voice domain types: actions, jobs, events, and live session configuration.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoicePhase {
    #[default]
    Idle,
    Starting,
    Live,
    Ending,
}

#[derive(Clone, Debug)]
pub struct LiveSessionConfig {
    pub voice_model: String,
    pub persona: String,
    pub speaker: String,
}

#[derive(Clone, Debug)]
pub enum VoiceAction {
    Start(Box<LiveSessionConfig>),
    ActivateRuntime(String),
    AcceptLicense {
        license_id: String,
        version: String,
    },
}

#[derive(Clone, Debug)]
pub enum VoiceJob {
    StopSpeaking(bool),
}

#[derive(Clone, Debug)]
pub enum VoiceEvent {
    Phase(VoicePhase),
    SessionInfo {
        engine: String,
        wire_protocol: String,
        native_tools: bool,
    },
    Levels {
        input: f32,
        output: f32,
        playback_muted: bool,
    },
    UserTranscript(String),
    ToolCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        call_id: String,
        name: String,
        output: String,
        ok: bool,
    },
    Notice(String),
}
