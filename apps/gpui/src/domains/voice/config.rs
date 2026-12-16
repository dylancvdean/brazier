//! Persisted local voice preferences and ASR engine resolution.
//!
//! Live voice now talks directly to native-tool duplex models (vLLM-Omni /
//! Fish MLX); there is no transcript routing to Chat or Agent. These
//! preferences cover dictation/WAV transcription and voice panel display.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_VOICE_SESSION_MAX_DURATION_MS: u64 = 20 * 60 * 1000;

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

/// Old preference documents also carried Chat/Agent routing fields
/// (`voiceSessionTarget`, `voiceBackgroundRouting`, context budgets, and
/// `interruptCancelsAgent`). Serde ignores those unknown fields, so existing
/// files keep loading without migration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceConfig {
    #[serde(default)]
    pub asr_preference: AsrPreference,
    #[serde(default = "default_true")]
    pub show_voice_transcripts: bool,
    #[serde(default = "default_max_duration")]
    pub voice_session_max_duration_ms: u64,
}

fn default_true() -> bool {
    true
}

fn default_max_duration() -> u64 {
    DEFAULT_VOICE_SESSION_MAX_DURATION_MS
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            asr_preference: AsrPreference::Auto,
            show_voice_transcripts: true,
            voice_session_max_duration_ms: DEFAULT_VOICE_SESSION_MAX_DURATION_MS,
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
/// Returns `None` when no fallback interface is available, `Some(None)` to fall
/// back to the default Whisper batch engine, or `Some(Some("streaming-asr"))`
/// to fall back to Nemotron streaming.
pub fn resolve_asr_fallback(
    preference: AsrPreference,
    available: AsrAvailability,
    primary: Option<&str>,
) -> Option<Option<&'static str>> {
    if !available.batch || !available.streaming {
        return None;
    }
    let resolved = resolve_asr_engine(preference, available);
    let primary = primary.or(resolved);
    if primary == Some("streaming-asr") {
        Some(None)
    } else {
        Some(Some("streaming-asr"))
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
    fn persisted_document_round_trips_and_ignores_removed_routing_fields() {
        let config = VoiceConfig {
            asr_preference: AsrPreference::StreamingAsr,
            show_voice_transcripts: false,
            voice_session_max_duration_ms: 600_000,
        };
        let value = config.to_preferences();
        assert_eq!(value["asrPreference"], "streaming-asr");
        assert_eq!(value["showVoiceTranscripts"], false);
        assert_eq!(value["voiceSessionMaxDurationMs"], 600_000);
        let prefs = json!({ "model": "x", "voice": value });
        assert_eq!(VoiceConfig::from_preferences(&prefs), config);
        assert_eq!(VoiceConfig::from_preferences(&json!({})), VoiceConfig::default());
        // Older files with removed orchestration keys still load.
        let legacy = json!({ "voice": {
            "voiceSessionTarget": "agent",
            "voiceBackgroundRouting": "always",
            "interruptCancelsAgent": true,
            "asrPreference": "auto"
        }});
        let loaded = VoiceConfig::from_preferences(&legacy);
        assert!(loaded.show_voice_transcripts);
        assert_eq!(loaded.asr_preference, AsrPreference::Auto);
        assert_eq!(loaded.max_duration_ms(), 20 * 60 * 1000);
    }

    #[test]
    fn asr_engine_and_fallback_follow_preference_and_availability() {
        use AsrPreference::{Auto, StreamingAsr, WhisperCpp};
        let streaming = Some("streaming-asr");
        for (preference, installed, primary, fallback) in [
            (Auto, BOTH, None, Some(streaming)),
            (Auto, WHISPER_ONLY, None, None),
            (Auto, STREAMING_ONLY, streaming, None),
            (Auto, NEITHER, None, None),
            (StreamingAsr, WHISPER_ONLY, streaming, None),
            (WhisperCpp, STREAMING_ONLY, None, None),
            (WhisperCpp, BOTH, None, Some(streaming)),
            (StreamingAsr, BOTH, streaming, Some(None)),
        ] {
            assert_eq!(resolve_asr_engine(preference, installed), primary);
            assert_eq!(resolve_asr_fallback(preference, installed, primary), fallback);
        }
        assert_eq!(resolve_asr_fallback(Auto, BOTH, streaming), Some(None));
    }

}
