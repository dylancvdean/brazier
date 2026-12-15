//! Persisted local voice integration configuration and ASR engine resolution.
//!
//! Mirrors the Electron renderer's `session/config.ts`: the defaults, JSON
//! field names, and engine preference rules are shared so both clients describe
//! the same session before it starts.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_VOICE_SESSION_MAX_DURATION_MS: u64 = 20 * 60 * 1000;
pub const DEFAULT_VOICE_CONTEXT_RECENT_TURN_LIMIT: u32 = 4;
pub const DEFAULT_VOICE_CONTEXT_SUMMARY_LIMIT_CHARS: u32 = 600;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceSessionTarget {
    #[default]
    Chat,
    Agent,
    Neither,
}

impl VoiceSessionTarget {
    pub const ALL: [Self; 3] = [Self::Chat, Self::Agent, Self::Neither];

    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Agent => "Agent",
            Self::Neither => "Neither",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Chat => "Your words go to the chat model and are saved in this conversation.",
            Self::Agent => {
                "Your words go to this conversation’s agent task. Without a task attached, turns are refused."
            }
            Self::Neither => "Talk to the voice model directly. Nothing is saved.",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceBackgroundRouting {
    Always,
    #[default]
    Auto,
    Explicit,
}

impl VoiceBackgroundRouting {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Always, Self::Explicit];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Always => "Always",
            Self::Explicit => "When asked",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Auto => {
                "Small talk stays with the voice model. Requests for work, tools, or current facts go to the background model."
            }
            Self::Always => "Every turn goes to the background model. Slowest.",
            Self::Explicit => {
                "The background model runs only when you ask it to check, search, run, or edit something."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AsrPreference {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "whisper.cpp")]
    WhisperCpp,
    #[serde(rename = "streaming-asr")]
    StreamingAsr,
}

impl AsrPreference {
    pub const ALL: [Self; 3] = [Self::Auto, Self::WhisperCpp, Self::StreamingAsr];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::WhisperCpp => "Whisper",
            Self::StreamingAsr => "Nemotron streaming",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AsrAvailability {
    pub batch: bool,
    pub streaming: bool,
}

impl AsrAvailability {
    pub fn any(self) -> bool {
        self.batch || self.streaming
    }

    pub fn from_capabilities(caps: &Value) -> Self {
        let interfaces = &caps["features"]["audio_interfaces"];
        Self {
            batch: interfaces["batch_asr"]["available"] == true,
            streaming: interfaces["streaming_asr"]["available"] == true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceConfig {
    #[serde(default = "default_target")]
    pub voice_session_target: VoiceSessionTarget,
    #[serde(default)]
    pub voice_background_routing: VoiceBackgroundRouting,
    #[serde(default)]
    pub asr_preference: AsrPreference,
    #[serde(default = "default_true")]
    pub show_voice_transcripts: bool,
    #[serde(default = "default_max_duration")]
    pub voice_session_max_duration_ms: u64,
    #[serde(default = "default_recent_turn_limit")]
    pub voice_context_recent_turn_limit: u32,
    #[serde(default = "default_summary_limit")]
    pub voice_context_summary_limit_chars: u32,
    #[serde(default)]
    pub interrupt_cancels_agent: bool,
}

fn default_target() -> VoiceSessionTarget {
    VoiceSessionTarget::Chat
}

fn default_true() -> bool {
    true
}

fn default_max_duration() -> u64 {
    DEFAULT_VOICE_SESSION_MAX_DURATION_MS
}

fn default_recent_turn_limit() -> u32 {
    DEFAULT_VOICE_CONTEXT_RECENT_TURN_LIMIT
}

fn default_summary_limit() -> u32 {
    DEFAULT_VOICE_CONTEXT_SUMMARY_LIMIT_CHARS
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            voice_session_target: VoiceSessionTarget::Chat,
            voice_background_routing: VoiceBackgroundRouting::Auto,
            asr_preference: AsrPreference::Auto,
            show_voice_transcripts: true,
            voice_session_max_duration_ms: DEFAULT_VOICE_SESSION_MAX_DURATION_MS,
            voice_context_recent_turn_limit: DEFAULT_VOICE_CONTEXT_RECENT_TURN_LIMIT,
            voice_context_summary_limit_chars: DEFAULT_VOICE_CONTEXT_SUMMARY_LIMIT_CHARS,
            interrupt_cancels_agent: false,
        }
    }
}

impl VoiceConfig {
    /// Read the `voice` object from a persisted GPUI preference document.
    pub fn from_preferences(prefs: &Value) -> Self {
        let raw = prefs.get("voice").cloned().unwrap_or(Value::Null);
        serde_json::from_value(raw).unwrap_or_default()
    }

    pub fn to_preferences(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| Value::Null)
    }

    pub fn max_duration_ms(&self) -> u64 {
        self.voice_session_max_duration_ms
    }
}

/// Load the local voice configuration for a preference scope from
/// `gpui-<scope>.json`. Missing or malformed preferences yield the defaults.
pub fn load_persisted(scope: &str) -> VoiceConfig {
    if scope.is_empty() {
        return VoiceConfig::default();
    }
    let path = brazier_protocol::desktop::default_data_dir().join(format!("gpui-{scope}.json"));
    let Ok(file) = std::fs::File::open(path) else {
        return VoiceConfig::default();
    };
    let Ok(prefs) = serde_json::from_reader::<_, Value>(file) else {
        return VoiceConfig::default();
    };
    VoiceConfig::from_preferences(&prefs)
}

/// Resolve the engine id to ask the daemon for, or `None` to take its default.
///
/// `auto` prefers whisper because an utterance is submitted whole and that is
/// what it is best at, and falls back to the Nemotron worker when that is the
/// interface installed. An explicit choice is honoured even when the capability
/// report disagrees, so the resulting error names the real problem rather than
/// silently transcribing with something the user did not pick.
pub fn resolve_asr_engine(
    preference: AsrPreference,
    available: AsrAvailability,
) -> Option<&'static str> {
    if preference == AsrPreference::WhisperCpp {
        return None;
    }
    if preference == AsrPreference::StreamingAsr {
        return Some("streaming-asr");
    }
    if available.batch || !available.streaming {
        None
    } else {
        Some("streaming-asr")
    }
}

/// The alternate installed interface used when the primary attempt fails or
/// returns empty text.
///
/// Mirrors Electron's coordinator: a fallback is only configured when both
/// interfaces are installed, and streaming-asr is never its own fallback.
pub fn resolve_asr_fallback(
    preference: AsrPreference,
    available: AsrAvailability,
    primary: Option<&str>,
) -> Option<&'static str> {
    if !available.batch || !available.streaming {
        return None;
    }
    let resolved = resolve_asr_engine(preference, available);
    let primary = primary.or(resolved);
    if primary == Some("streaming-asr") {
        None
    } else {
        Some("streaming-asr")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOTH: AsrAvailability = AsrAvailability {
        batch: true,
        streaming: true,
    };
    const WHISPER_ONLY: AsrAvailability = AsrAvailability {
        batch: true,
        streaming: false,
    };
    const STREAMING_ONLY: AsrAvailability = AsrAvailability {
        batch: false,
        streaming: true,
    };
    const NEITHER: AsrAvailability = AsrAvailability {
        batch: false,
        streaming: false,
    };

    #[test]
    fn defaults_match_electron_session_config() {
        let config = VoiceConfig::default();
        assert_eq!(config.voice_session_target, VoiceSessionTarget::Chat);
        assert_eq!(
            config.voice_background_routing,
            VoiceBackgroundRouting::Auto
        );
        assert_eq!(config.asr_preference, AsrPreference::Auto);
        assert!(config.show_voice_transcripts);
        assert_eq!(config.voice_session_max_duration_ms, 20 * 60 * 1000);
        assert_eq!(config.voice_context_recent_turn_limit, 4);
        assert_eq!(config.voice_context_summary_limit_chars, 600);
        assert!(!config.interrupt_cancels_agent);
    }

    #[test]
    fn persisted_document_round_trips_with_electron_field_names() {
        let config = VoiceConfig {
            voice_session_target: VoiceSessionTarget::Agent,
            voice_background_routing: VoiceBackgroundRouting::Explicit,
            asr_preference: AsrPreference::StreamingAsr,
            show_voice_transcripts: false,
            voice_session_max_duration_ms: 600_000,
            voice_context_recent_turn_limit: 2,
            voice_context_summary_limit_chars: 300,
            interrupt_cancels_agent: true,
        };
        let value = config.to_preferences();
        assert_eq!(value["voiceSessionTarget"], "agent");
        assert_eq!(value["voiceBackgroundRouting"], "explicit");
        assert_eq!(value["asrPreference"], "streaming-asr");
        assert_eq!(value["showVoiceTranscripts"], false);
        assert_eq!(value["voiceSessionMaxDurationMs"], 600_000);
        assert_eq!(value["interruptCancelsAgent"], true);
        let prefs = json!({ "model": "x", "voice": value });
        assert_eq!(VoiceConfig::from_preferences(&prefs), config);
        assert_eq!(VoiceConfig::from_preferences(&json!({})), VoiceConfig::default());
    }

    #[test]
    fn resolve_asr_engine_prefers_whisper_and_honours_explicit_choices() {
        assert_eq!(resolve_asr_engine(AsrPreference::Auto, BOTH), None);
        assert_eq!(resolve_asr_engine(AsrPreference::Auto, WHISPER_ONLY), None);
        assert_eq!(
            resolve_asr_engine(AsrPreference::Auto, STREAMING_ONLY),
            Some("streaming-asr")
        );
        assert_eq!(
            resolve_asr_engine(AsrPreference::StreamingAsr, WHISPER_ONLY),
            Some("streaming-asr")
        );
        assert_eq!(resolve_asr_engine(AsrPreference::WhisperCpp, STREAMING_ONLY), None);
        assert_eq!(resolve_asr_engine(AsrPreference::Auto, NEITHER), None);
    }

    #[test]
    fn fallback_is_only_configured_when_both_interfaces_are_installed() {
        assert_eq!(
            resolve_asr_fallback(AsrPreference::Auto, BOTH, None),
            Some("streaming-asr")
        );
        assert_eq!(
            resolve_asr_fallback(AsrPreference::Auto, BOTH, Some("streaming-asr")),
            None
        );
        assert_eq!(
            resolve_asr_fallback(AsrPreference::Auto, WHISPER_ONLY, None),
            None
        );
        assert_eq!(
            resolve_asr_fallback(AsrPreference::Auto, STREAMING_ONLY, Some("streaming-asr")),
            None
        );
        assert_eq!(resolve_asr_fallback(AsrPreference::Auto, NEITHER, None), None);
        // The Electron coordinator configures the streaming alternate whenever
        // both are installed and the primary is not streaming yet.
        assert_eq!(
            resolve_asr_fallback(AsrPreference::WhisperCpp, BOTH, None),
            Some("streaming-asr")
        );
    }
}
