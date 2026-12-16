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
    /// Persona / system instructions sent to the voice backend.
    pub persona: String,
    /// Recreate the live session after this long; 0 disables renewal.
    pub max_duration_ms: u64,
}

#[derive(Clone, Debug)]
pub enum VoiceAction {
    Start(Box<LiveSessionConfig>),
    ActivateRuntime(String),
    /// Update one host runtime voice preference (for example the whisper.cpp or
    /// streaming ASR model used by dictation and WAV transcription).
    SetHostVoiceSetting {
        key: String,
        value: serde_json::Value,
    },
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
    /// Streaming partial user transcription; an empty string clears it.
    UserPartial(String),
    /// Server finished an assistant transcript; empty text just closes the
    /// streaming entry.
    AssistantDone(String),
    ResponseDone,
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
    /// Informational renewal/status text shown in the voice panel.
    Status(String),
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
    /// Dictation capture progress for the global recording banner.
    DictationLevel {
        input: f32,
        elapsed_ms: u64,
        limit_ms: u64,
        speaking: bool,
    },
    /// Dictation reached the duration cap and is waiting for Transcribe/Discard.
    DictationLimit,
}
