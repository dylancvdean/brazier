//! Unified local speech capture: streaming Silero VAD as the primary detector,
//! with the segmenter's adaptive energy gate as the fallback when Silero cannot
//! initialize or run. Shared by dictation and live voice.

use super::{
    segmenter::{SegmentEvent, SegmenterOptions, UtteranceSegmenter},
    silero::{SileroDiagnostics, StreamingSileroVad},
};
use std::time::Instant;

pub struct SpeechCapture {
    streamer: Option<StreamingSileroVad>,
    segmenter: UtteranceSegmenter,
    healthy: bool,
    fallback_reason: Option<String>,
    energy_times_ms: Vec<f64>,
    processed_frames: u64,
    guarded: bool,
}

impl Default for SpeechCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechCapture {
    pub fn new() -> Self {
        let options = SegmenterOptions::default();
        let segmenter = UtteranceSegmenter::new(options);
        match StreamingSileroVad::from_shared_model() {
            Ok(streamer) => Self {
                streamer: Some(streamer),
                segmenter,
                healthy: true,
                fallback_reason: None,
                energy_times_ms: Vec::new(),
                processed_frames: 0,
                guarded: false,
            },
            Err(error) => Self {
                streamer: None,
                segmenter,
                healthy: false,
                fallback_reason: Some(error),
                energy_times_ms: Vec::new(),
                processed_frames: 0,
                guarded: false,
            },
        }
    }

    /// Construct with an explicit streamer for tests.
    #[cfg(test)]
    pub fn with_streamer(streamer: Result<StreamingSileroVad, String>) -> Self {
        let segmenter = UtteranceSegmenter::new(SegmenterOptions::default());
        match streamer {
            Ok(streamer) => Self {
                streamer: Some(streamer),
                segmenter,
                healthy: true,
                fallback_reason: None,
                energy_times_ms: Vec::new(),
                processed_frames: 0,
                guarded: false,
            },
            Err(error) => Self {
                streamer: None,
                segmenter,
                healthy: false,
                fallback_reason: Some(error),
                energy_times_ms: Vec::new(),
                processed_frames: 0,
                guarded: false,
            },
        }
    }

    pub fn is_silero(&self) -> bool {
        self.healthy
    }

    pub fn capture_vad(&self) -> &'static str {
        if self.healthy {
            "silero-v5"
        } else {
            "energy-fallback"
        }
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        if self.healthy {
            None
        } else {
            self.fallback_reason.as_deref()
        }
    }

    pub fn set_guarded(&mut self, guarded: bool) {
        self.guarded = guarded;
        self.segmenter.set_guarded(guarded);
    }

    /// Feed one 48 kHz (or other rate) capture frame and return segmentation
    /// events. A transition from Silero to energy fallback returns the reason
    /// once so the caller can surface it.
    pub fn push_frame(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        now: Instant,
    ) -> (Vec<SegmentEvent>, Option<String>) {
        self.processed_frames += 1;
        let mut events = Vec::new();
        let mut fallback_error = None;
        if self.healthy {
            let result = self
                .streamer
                .as_mut()
                .map(|streamer| streamer.push_at(samples, sample_rate, now));
            match result {
                Some(Ok(frames)) => {
                    for frame in frames {
                        events.extend(self.segmenter.push_at(
                            &frame.samples,
                            frame.sample_rate,
                            Some(frame.speech_probability),
                            frame.captured_at,
                        ));
                    }
                }
                Some(Err(error)) => {
                    self.healthy = false;
                    self.fallback_reason = Some(error.clone());
                    fallback_error = Some(error);
                    self.segmenter.set_guarded(self.guarded);
                    events.extend(self.segmenter.push_at(samples, sample_rate, None, now));
                }
                None => {
                    self.healthy = false;
                    events.extend(self.segmenter.push_at(samples, sample_rate, None, now));
                }
            }
        } else {
            let started_at = Instant::now();
            events.extend(self.segmenter.push_at(samples, sample_rate, None, now));
            self.energy_times_ms
                .push(started_at.elapsed().as_secs_f64() * 1_000.0);
            if self.energy_times_ms.len() > 512 {
                let drop = self.energy_times_ms.len() - 512;
                self.energy_times_ms.drain(..drop);
            }
        }
        let closed = events
            .iter()
            .any(|event| matches!(event, SegmentEvent::Utterance(_) | SegmentEvent::Discarded { .. }));
        if closed && let Some(streamer) = &mut self.streamer {
            // Reset recurrent state at utterance boundaries as required for a
            // clean next turn.
            streamer.reset();
        }
        (events, fallback_error)
    }

    pub fn flush(&mut self, now: Instant) -> Vec<SegmentEvent> {
        let events = self.segmenter.flush(now);
        if let Some(streamer) = &mut self.streamer {
            streamer.reset();
        }
        events
    }

    pub fn diagnostics(&self) -> SileroDiagnostics {
        if let Some(streamer) = &self.streamer
            && self.healthy
        {
            return streamer.diagnostics();
        }
        let p95 = percentile(&self.energy_times_ms, 0.95);
        let last = self.energy_times_ms.last().copied().unwrap_or(0.0);
        SileroDiagnostics {
            processed_windows: self.processed_frames,
            current_queue_lag_ms: 0.0,
            max_queue_lag_ms: 0.0,
            last_inference_ms: last,
            average_inference_ms: if self.energy_times_ms.is_empty() {
                0.0
            } else {
                self.energy_times_ms.iter().sum::<f64>() / self.energy_times_ms.len() as f64
            },
            p95_inference_ms: p95,
            p95_queue_lag_ms: 0.0,
        }
    }
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(|left, right| left.total_cmp(right));
    let index = ((sorted.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

/// Convert captured 48 kHz frames into 16 kHz mono PCM16LE, matching dictation
/// WAV output and the ASR endpoint's preferred format.
#[allow(dead_code)]
pub fn append_frames_pcm_16k(pcm: &mut Vec<u8>, frames: &[Vec<f32>], sample_rate: u32) {
    if sample_rate == crate::domains::voice::vad::RATE {
        for frame in frames {
            super::vad::append_pcm_16k(pcm, frame);
        }
        return;
    }
    for frame in frames {
        let resampled = super::silero::resample_linear(
            frame,
            sample_rate,
            crate::domains::voice::vad::RATE,
        );
        let mut padded = resampled;
        while !padded.len().is_multiple_of(3) {
            padded.push(0.0);
        }
        super::vad::append_pcm_16k(pcm, &padded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::voice::silero::VadScorer;
    use std::sync::Arc;
    use std::time::Duration;

    struct FixedModel(f32);
    impl VadScorer for FixedModel {
        fn process(&self, _state: &mut super::super::silero::VadState, _window: &[f32]) -> Result<f32, String> {
            Ok(self.0)
        }
    }

    #[test]
    fn speech_capture_uses_silero() {
        let model: Arc<dyn VadScorer> = Arc::new(FixedModel(0.9));
        let streamer = StreamingSileroVad::new(model);
        let mut capture = SpeechCapture::with_streamer(Ok(streamer));
        assert!(capture.is_silero());
        assert_eq!(capture.capture_vad(), "silero-v5");
        let now = Instant::now();
        let mut events = Vec::new();
        for index in 0..6 {
            let (frames, error) = capture.push_frame(&vec![0.02; 960], 48_000, now + Duration::from_millis(index * 20));
            assert!(error.is_none());
            events.extend(frames);
        }
        assert!(events.iter().any(|event| matches!(event, SegmentEvent::SpeechStarted { .. })));
        assert!(capture.diagnostics().processed_windows > 0);
    }

    #[test]
    fn speech_capture_starts_in_energy_fallback_when_silero_unavailable() {
        let mut capture = SpeechCapture::with_streamer(Err("missing model".into()));
        assert!(!capture.is_silero());
        assert_eq!(capture.capture_vad(), "energy-fallback");
        assert_eq!(capture.fallback_reason(), Some("missing model"));
        let now = Instant::now();
        let (events, error) = capture.push_frame(&vec![0.0; 960], 48_000, now);
        assert!(error.is_none());
        assert!(events.is_empty());
        assert!(capture.diagnostics().last_inference_ms >= 0.0);
    }
}
