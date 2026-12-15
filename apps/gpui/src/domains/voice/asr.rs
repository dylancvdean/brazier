//! Local live-transcription helpers: ASR attempt planning, model playback echo
//! guard, duplicate-transcript suppression, and cancellation of concurrent
//! per-utterance ASR tasks.

use super::config::{AsrAvailability, AsrPreference, resolve_asr_engine, resolve_asr_fallback};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::task::JoinSet;

const MODEL_TEXT_LIMIT_CHARS: usize = 2_000;
const EXACT_DUPLICATE_WINDOW: Duration = Duration::from_secs(5);
const SIMILAR_DUPLICATE_WINDOW: Duration = Duration::from_secs(8);
const RECENT_TRANSCRIPT_LIMIT: usize = 24;
const ECHO_WORD_OVERLAP: f32 = 0.8;
const ECHO_LENGTH_LIMIT: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsrAttempt {
    Streaming,
    Whisper,
}

/// Resolve the ordered ASR attempts for one live utterance.
///
/// This follows the persisted `VoiceConfig` preference and capability
/// resolution: `auto` prefers Whisper batch when installed, streaming is the
/// configured alternate, and an explicit streaming choice falls back to
/// Whisper batch if that interface is available.
pub fn live_asr_attempts(
    preference: AsrPreference,
    available: AsrAvailability,
) -> Vec<AsrAttempt> {
    if !available.any() {
        return Vec::new();
    }
    let primary = resolve_asr_engine(preference, available);
    if primary == Some("streaming-asr") {
        let mut attempts = vec![AsrAttempt::Streaming];
        if available.batch {
            attempts.push(AsrAttempt::Whisper);
        }
        return attempts;
    }
    let mut attempts = vec![AsrAttempt::Whisper];
    let fallback = resolve_asr_fallback(preference, available, primary);
    if fallback == Some("streaming-asr") && available.streaming {
        attempts.push(AsrAttempt::Streaming);
    }
    attempts
}

fn normalized_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .chars()
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Guard against the assistant hearing itself through the speakers.
///
/// One-directional like Electron/Swift: a short fragment of the model's own
/// speech is echo, while a longer utterance that merely quotes it is the user
/// talking and must get through.
pub fn is_echo_of_spoken_text(transcript: &str, spoken: Option<&str>) -> bool {
    let Some(spoken) = spoken else {
        return false;
    };
    let heard = normalized_words(transcript);
    let said = normalized_words(spoken);
    if heard.is_empty() || said.is_empty() {
        return false;
    }
    if heard.len() as f32 > said.len() as f32 * ECHO_LENGTH_LIMIT {
        return false;
    }
    let mut remaining = std::collections::HashMap::<String, usize>::new();
    for word in &said {
        *remaining.entry(word.clone()).or_default() += 1;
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
    matched as f32 / heard.len() as f32 >= ECHO_WORD_OVERLAP
}

fn similar_transcript(left: &[String], right: &[String]) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    if left.len() < 3 || right.len() < 3 {
        return false;
    }
    let right_set: std::collections::HashSet<&str> =
        right.iter().map(String::as_str).collect();
    let matched = left
        .iter()
        .filter(|word| right_set.contains(word.as_str()))
        .count();
    let shorter = left.len().min(right.len()) as f32;
    matched as f32 / shorter.max(1.0) >= 0.75
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptVerdict {
    Accept,
    Empty,
    Echo,
    Duplicate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptSource {
    Local,
    Backend,
}

#[derive(Clone, Debug)]
struct RecentTranscript {
    words: Vec<String>,
    at: Instant,
}

/// Shared state guarding user transcripts against duplicates and model echo.
pub struct TranscriptGate {
    model_text: String,
    recent: VecDeque<RecentTranscript>,
}

impl Default for TranscriptGate {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptGate {
    pub fn new() -> Self {
        Self {
            model_text: String::new(),
            recent: VecDeque::new(),
        }
    }

    pub fn push_model_text(&mut self, delta: &str) {
        self.model_text.push_str(delta);
        let count = self.model_text.chars().count();
        if count > MODEL_TEXT_LIMIT_CHARS {
            let keep = count - MODEL_TEXT_LIMIT_CHARS;
            let cut = self
                .model_text
                .char_indices()
                .nth(keep)
                .map(|(index, _)| index)
                .unwrap_or(0);
            self.model_text.drain(..cut);
        }
    }

    pub fn is_echo(&self, text: &str) -> bool {
        is_echo_of_spoken_text(text, Some(&self.model_text))
    }

    pub fn prune(&mut self, now: Instant) {
        self.recent
            .retain(|entry| now.saturating_duration_since(entry.at) <= SIMILAR_DUPLICATE_WINDOW);
    }

    pub fn accept_user_transcript(
        &mut self,
        text: &str,
        _source: TranscriptSource,
        now: Instant,
    ) -> TranscriptVerdict {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return TranscriptVerdict::Empty;
        }
        if self.is_echo(trimmed) {
            return TranscriptVerdict::Echo;
        }
        let words = normalized_words(trimmed);
        if words.is_empty() {
            return TranscriptVerdict::Empty;
        }
        self.prune(now);
        for recent in &self.recent {
            let age = now.saturating_duration_since(recent.at);
            let identical = recent.words == words;
            let similar = similar_transcript(&words, &recent.words);
            if (identical && age <= EXACT_DUPLICATE_WINDOW)
                || (similar && age <= SIMILAR_DUPLICATE_WINDOW)
            {
                return TranscriptVerdict::Duplicate;
            }
        }
        self.recent.push_back(RecentTranscript { words, at: now });
        while self.recent.len() > RECENT_TRANSCRIPT_LIMIT {
            self.recent.pop_front();
        }
        TranscriptVerdict::Accept
    }

    pub fn has_recent_user_transcript(&self, now: Instant, within: Duration) -> bool {
        self.recent
            .iter()
            .any(|entry| now.saturating_duration_since(entry.at) <= within)
    }
}

/// Owns per-utterance ASR tasks and cancels them promptly on session teardown,
/// mute, or renewal so the daemon's single ASR worker is never left busy by a
/// dead session.
#[derive(Default)]
pub struct TaskScope {
    tasks: JoinSet<()>,
}

impl TaskScope {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn<F>(&mut self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.tasks.spawn(future);
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Drop finished task handles without touching tasks still running.
    pub fn reap_finished(&mut self) {
        while self.tasks.try_join_next().is_some() {}
    }

    pub async fn cancel_all(&mut self) {
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
    }

    pub async fn shutdown(&mut self) {
        self.cancel_all().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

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
    fn live_asr_attempts_honor_preference_and_fallbacks() {
        assert_eq!(
            live_asr_attempts(AsrPreference::Auto, BOTH),
            vec![AsrAttempt::Whisper, AsrAttempt::Streaming]
        );
        assert_eq!(
            live_asr_attempts(AsrPreference::WhisperCpp, BOTH),
            vec![AsrAttempt::Whisper, AsrAttempt::Streaming]
        );
        assert_eq!(
            live_asr_attempts(AsrPreference::StreamingAsr, BOTH),
            vec![AsrAttempt::Streaming, AsrAttempt::Whisper]
        );
        assert_eq!(
            live_asr_attempts(AsrPreference::Auto, WHISPER_ONLY),
            vec![AsrAttempt::Whisper]
        );
        assert_eq!(
            live_asr_attempts(AsrPreference::Auto, STREAMING_ONLY),
            vec![AsrAttempt::Streaming]
        );
        assert_eq!(
            live_asr_attempts(AsrPreference::StreamingAsr, STREAMING_ONLY),
            vec![AsrAttempt::Streaming]
        );
        assert!(live_asr_attempts(AsrPreference::Auto, NEITHER).is_empty());
    }

    #[test]
    fn echo_guard_is_one_directional_like_electron() {
        let spoken = "The quick brown fox walks past the sleeping dog";
        assert!(is_echo_of_spoken_text("the quick brown fox", Some(spoken)));
        assert!(is_echo_of_spoken_text(
            "Quick brown fox walks past sleeping dog.",
            Some(spoken)
        ));
        // A longer user sentence that merely quotes the model is not echo.
        assert!(!is_echo_of_spoken_text(
            "Wait, the quick brown fox walks past the sleeping dog is what you said, please summarize the blue note beside the window today",
            Some(spoken)
        ));
        assert!(!is_echo_of_spoken_text("open the project", Some(spoken)));
        assert!(!is_echo_of_spoken_text("open the project", None));
        assert!(!is_echo_of_spoken_text("", Some(spoken)));
    }

    #[test]
    fn transcript_gate_suppresses_duplicates_echo_and_accepts_new_speech() {
        let mut gate = TranscriptGate::new();
        gate.push_model_text("The quick brown fox walks past the sleeping dog.");
        let now = Instant::now();
        assert_eq!(
            gate.accept_user_transcript("Open the project", TranscriptSource::Local, now),
            TranscriptVerdict::Accept
        );
        // Same wording from the backend for the same utterance is duplicate.
        assert_eq!(
            gate.accept_user_transcript(
                "open   the PROJECT!",
                TranscriptSource::Backend,
                now + Duration::from_millis(500)
            ),
            TranscriptVerdict::Duplicate
        );
        // Slight ASR wording variation is still recognized as duplicate.
        assert_eq!(
            gate.accept_user_transcript(
                "open the project now",
                TranscriptSource::Backend,
                now + Duration::from_millis(800)
            ),
            TranscriptVerdict::Duplicate
        );
        // Model playback echo is ignored.
        assert_eq!(
            gate.accept_user_transcript(
                "quick brown fox walks past the sleeping dog",
                TranscriptSource::Local,
                now + Duration::from_secs(1)
            ),
            TranscriptVerdict::Echo
        );
        // Distinct user speech is accepted.
        assert_eq!(
            gate.accept_user_transcript(
                "Summarize today's weather report",
                TranscriptSource::Local,
                now + Duration::from_secs(2)
            ),
            TranscriptVerdict::Accept
        );
        assert!(gate.has_recent_user_transcript(now + Duration::from_secs(3), Duration::from_secs(10)));
        // A short repeated command is allowed once the exact dedupe window passes.
        assert_eq!(
            gate.accept_user_transcript(
                "yes",
                TranscriptSource::Local,
                now + Duration::from_secs(10)
            ),
            TranscriptVerdict::Accept
        );
        assert_eq!(
            gate.accept_user_transcript(
                "yes",
                TranscriptSource::Backend,
                now + Duration::from_secs(11)
            ),
            TranscriptVerdict::Duplicate
        );
    }

    #[tokio::test]
    async fn task_scope_cancels_concurrent_tasks_without_leaks() {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        let mut scope = TaskScope::new();
        for flag in [first.clone(), second.clone()] {
            let guard = DropFlag(flag);
            scope.spawn(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            });
        }
        // Let both spawned tasks start before cancelling.
        tokio::task::yield_now().await;
        assert_eq!(scope.len(), 2);
        scope.cancel_all().await;
        assert!(scope.is_empty());
        assert!(first.load(Ordering::SeqCst));
        assert!(second.load(Ordering::SeqCst));
        // Shutdown after cancellation is idempotent.
        scope.shutdown().await;
        assert!(scope.is_empty());
    }
}
