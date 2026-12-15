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
    /// Rendered persona + bounded context prompt sent to the voice backend.
    pub persona: String,
    pub speaker: String,
    /// Recreate the live session after this long; 0 disables renewal.
    pub max_duration_ms: u64,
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
    /// Live partial transcript progress; display-only and never routed as a turn.
    UserTranscriptPartial(String),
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
    /// Informational routing/renewal/status text shown in the voice panel.
    RouteStatus(String),
    /// Local VAD detected that the user spoke over model playback.
    BargeIn,
    /// Live VAD diagnostics used by the hardware qualification report.
    Capture {
        vad_samples: u64,
        vad_window_p95_ms: f64,
        vad_queue_lag_p95_ms: f64,
        capture_vad: &'static str,
        processed_windows: u64,
        last_inference_ms: f64,
        average_inference_ms: f64,
        current_queue_lag_ms: f64,
    },
    /// Measured delay from local end-of-speech to a finalized transcript.
    TranscriptWait(f64),
    /// Measured delay from barge-in detection until model playback stopped.
    InterruptLatency(f64),
}
