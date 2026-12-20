//! Streaming Silero VAD v5 inference over captured microphone frames.
//!
//! The bundled model wants 16 kHz
//! 512-sample windows, a `[2, 1, 128]` recurrent state tensor, and a sample
//! rate tensor. Capture frames at 24 kHz or 48 kHz are resampled linearly to
//! 16 kHz and each model probability is apportioned back onto the original
//! frames it covered.

use ort::{
    session::{Session, builder::GraphOptimizationLevel},
    value::Tensor,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};

pub const VAD_SAMPLE_RATE: u32 = 16_000;
pub const VAD_WINDOW_SAMPLES: usize = 512;
const STATE_LEN: usize = 2 * 128;
/// Fall back instead of letting a slower-than-realtime detector lag forever.
const MAX_QUEUED_VAD_MS: f64 = 2_000.0;
/// Bound the percentile history while keeping roughly ten minutes of windows.
const MAX_DIAGNOSTIC_SAMPLES: usize = 20_000;

static MODEL_BYTES: &[u8] = include_bytes!("../../../assets/silero_vad_v5.onnx");

/// The bundled model's content hash, checked by the synthetic/compatibility
/// tests and documented in `assets/README.md`.
#[allow(dead_code)]
pub const MODEL_SHA256: &str = "2623a2953f6ff3d2c1e61740c6cdb7168133479b267dfef114a4a3cc5bdd788f";

/// Stateful recurrent tensor between windows.
pub type VadState = [f32; STATE_LEN];

/// A compact interface over the ONNX run so streaming buffering, frame
/// apportionment and failure behavior can be tested without a real model.
pub trait VadScorer: Send + Sync {
    fn process(&self, state: &mut VadState, window: &[f32]) -> Result<f32, String>;
}

struct SharedModel {
    session: Mutex<Session>,
}

pub struct SileroVadModel {
    inner: SharedModel,
}

impl SileroVadModel {
    fn load() -> Result<Self, String> {
        let _ = ort::init()
            .with_name("brazier-voice")
            .with_telemetry(false)
            .commit();
        let session = Session::builder()
            .map_err(|error| format!("ONNX Runtime session builder failed: {error}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|error| format!("ONNX Runtime optimization option failed: {error}"))?
            .with_intra_threads(1)
            .map_err(|error| format!("ONNX Runtime thread option failed: {error}"))?
            .commit_from_memory(MODEL_BYTES)
            .map_err(|error| format!("Silero VAD model failed to load: {error}"))?;
        Ok(Self {
            inner: SharedModel {
                session: Mutex::new(session),
            },
        })
    }

    /// Load and share one optimized session for the whole process. A failed
    /// initialization is remembered so callers fall back to energy VAD without
    /// retrying a broken ONNX Runtime environment on every utterance.
    pub fn shared() -> Result<Arc<Self>, String> {
        static MODEL: OnceLock<Result<Arc<SileroVadModel>, String>> = OnceLock::new();
        MODEL
            .get_or_init(|| Self::load().map(Arc::new))
            .clone()
    }

    fn run(&self, state: &mut VadState, window: &[f32]) -> Result<f32, String> {
        if window.len() != VAD_WINDOW_SAMPLES {
            return Err(format!(
                "Silero VAD needs {VAD_WINDOW_SAMPLES} samples, received {}.",
                window.len()
            ));
        }
        if state.iter().any(|value| !value.is_finite()) {
            return Err("Silero VAD state contains non-finite values.".into());
        }
        let input = Tensor::from_array(([1usize, VAD_WINDOW_SAMPLES], window.to_vec()))
            .map_err(|error| format!("Silero input tensor failed: {error}"))?;
        let state_tensor = Tensor::from_array(([2usize, 1, 128], state.to_vec()))
            .map_err(|error| format!("Silero state tensor failed: {error}"))?;
        let sample_rate = Tensor::from_array(([1usize], vec![VAD_SAMPLE_RATE as i64]))
            .map_err(|error| format!("Silero sample-rate tensor failed: {error}"))?;
        let mut session = self
            .inner
            .session
            .lock()
            .map_err(|_| "Silero VAD session lock poisoned".to_owned())?;
        let outputs = session
            .run(ort::inputs![
                "input" => input,
                "state" => state_tensor,
                "sr" => sample_rate,
            ])
            .map_err(|error| format!("Silero VAD inference failed: {error}"))?;
        let (_, probability) = outputs["output"]
            .try_extract_tensor::<f32>()
            .map_err(|error| format!("Silero VAD output missing: {error}"))?;
        let probability = *probability
            .first()
            .ok_or_else(|| "Silero VAD returned an empty probability tensor.".to_owned())?;
        if !probability.is_finite() {
            return Err("Silero VAD returned a non-finite probability.".into());
        }
        let (_, next_state) = outputs["stateN"]
            .try_extract_tensor::<f32>()
            .map_err(|error| format!("Silero VAD next state missing: {error}"))?;
        if next_state.len() != STATE_LEN || next_state.iter().any(|value| !value.is_finite()) {
            return Err("Silero VAD returned an invalid state tensor.".into());
        }
        state.copy_from_slice(next_state);
        Ok(probability.clamp(0.0, 1.0))
    }
}

impl VadScorer for SileroVadModel {
    fn process(&self, state: &mut VadState, window: &[f32]) -> Result<f32, String> {
        self.run(state, window)
    }
}

pub fn zero_state() -> VadState {
    [0.0; STATE_LEN]
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SileroDiagnostics {
    pub processed_windows: u64,
    pub current_queue_lag_ms: f64,
    #[allow(dead_code)]
    pub max_queue_lag_ms: f64,
    pub last_inference_ms: f64,
    pub average_inference_ms: f64,
    pub p95_inference_ms: f64,
    pub p95_queue_lag_ms: f64,
}

#[derive(Clone, Debug)]
pub struct VadFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub speech_probability: f32,
    pub captured_at: Instant,
}

struct PendingFrame {
    samples: Vec<f32>,
    sample_rate: u32,
    captured_at: Instant,
    vad_samples: usize,
    consumed: usize,
    weighted_probability: f64,
}

/// Serializes stateful inference and maps its 32 ms windows back onto capture
/// frames in order, mirroring `StreamingSileroVad` from Electron.
pub struct StreamingSileroVad {
    model: Arc<dyn VadScorer>,
    state: VadState,
    samples: Vec<f32>,
    frames: VecDeque<PendingFrame>,
    healthy: bool,
    failure: Option<String>,
    processed_windows: u64,
    total_inference_ms: f64,
    last_inference_ms: f64,
    max_queue_lag_ms: f64,
    inference_times_ms: Vec<f64>,
    queue_lags_ms: Vec<f64>,
}

impl StreamingSileroVad {
    pub fn new(model: Arc<dyn VadScorer>) -> Self {
        Self {
            model,
            state: zero_state(),
            samples: Vec::new(),
            frames: VecDeque::new(),
            healthy: true,
            failure: None,
            processed_windows: 0,
            total_inference_ms: 0.0,
            last_inference_ms: 0.0,
            max_queue_lag_ms: 0.0,
            inference_times_ms: Vec::new(),
            queue_lags_ms: Vec::new(),
        }
    }

    pub fn from_shared_model() -> Result<Self, String> {
        let model = SileroVadModel::shared()?;
        Ok(Self::new(model))
    }

    #[allow(dead_code)]
    pub fn is_healthy(&self) -> bool {
        self.healthy
    }

    #[allow(dead_code)]
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    #[allow(dead_code)]
    pub fn speech_probability_state(&self) -> &VadState {
        &self.state
    }

    /// Clear recurrent state and partially buffered audio between utterances
    /// while preserving cumulative diagnostics.
    pub fn reset(&mut self) {
        self.state = zero_state();
        self.samples.clear();
        self.frames.clear();
    }

    #[allow(dead_code)]
    pub fn push(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
    ) -> Result<Vec<VadFrame>, String> {
        self.push_at(samples, sample_rate, Instant::now())
    }

    pub fn push_at(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        captured_at: Instant,
    ) -> Result<Vec<VadFrame>, String> {
        if !self.healthy {
            return Err(self
                .failure
                .clone()
                .unwrap_or_else(|| "Silero VAD is unavailable.".into()));
        }
        let resampled = resample_linear(samples, sample_rate, VAD_SAMPLE_RATE);
        let next_queue_lag_ms =
            ((self.samples.len() + resampled.len()) as f64 / VAD_SAMPLE_RATE as f64) * 1_000.0;
        self.max_queue_lag_ms = self.max_queue_lag_ms.max(next_queue_lag_ms);
        self.queue_lags_ms.push(next_queue_lag_ms);
        trim_history(&mut self.queue_lags_ms);
        if next_queue_lag_ms > MAX_QUEUED_VAD_MS {
            return Err(self.fail(format!(
                "Silero VAD fell {:.0} ms behind realtime; using energy fallback.",
                next_queue_lag_ms
            )));
        }
        self.samples.extend_from_slice(&resampled);
        self.frames.push_back(PendingFrame {
            samples: samples.to_vec(),
            sample_rate,
            captured_at,
            vad_samples: resampled.len(),
            consumed: 0,
            weighted_probability: 0.0,
        });
        let mut completed = Vec::new();
        while self.samples.len() >= VAD_WINDOW_SAMPLES {
            let window: Vec<f32> = self.samples.drain(..VAD_WINDOW_SAMPLES).collect();
            let started_at = Instant::now();
            let probability = match self.model.process(&mut self.state, &window) {
                Ok(probability) if probability.is_finite() => probability.clamp(0.0, 1.0),
                Ok(_) => {
                    return Err(self.fail("Silero VAD returned a non-finite probability.".into()));
                }
                Err(error) => return Err(self.fail(error)),
            };
            self.last_inference_ms = started_at.elapsed().as_secs_f64() * 1_000.0;
            self.total_inference_ms += self.last_inference_ms;
            self.inference_times_ms.push(self.last_inference_ms);
            trim_history(&mut self.inference_times_ms);
            self.processed_windows += 1;
            self.distribute(probability, VAD_WINDOW_SAMPLES, &mut completed);
        }
        // A zero-sample frame has nothing to wait for; deliver it with 0.0.
        if resampled.is_empty() && self.frames.front().is_some_and(|frame| frame.vad_samples == 0)
        {
            self.drain_empty_frames(&mut completed);
        }
        Ok(completed)
    }

    fn distribute(&mut self, probability: f32, count: usize, completed: &mut Vec<VadFrame>) {
        let mut remaining = count;
        while remaining > 0 {
            let Some(frame) = self.frames.front_mut() else {
                break;
            };
            let available = frame.vad_samples.saturating_sub(frame.consumed);
            if available == 0 {
                self.drain_empty_frames(completed);
                continue;
            }
            let used = available.min(remaining);
            frame.consumed += used;
            frame.weighted_probability += probability as f64 * used as f64;
            remaining -= used;
            if frame.consumed >= frame.vad_samples {
                let frame = self.frames.pop_front().expect("front frame exists");
                completed.push(VadFrame {
                    samples: frame.samples,
                    sample_rate: frame.sample_rate,
                    speech_probability: (frame.weighted_probability
                        / frame.vad_samples.max(1) as f64)
                        .clamp(0.0, 1.0) as f32,
                    captured_at: frame.captured_at,
                });
            }
        }
    }

    fn drain_empty_frames(&mut self, completed: &mut Vec<VadFrame>) {
        while self
            .frames
            .front()
            .is_some_and(|frame| frame.vad_samples == 0)
        {
            if let Some(frame) = self.frames.pop_front() {
                completed.push(VadFrame {
                    samples: frame.samples,
                    sample_rate: frame.sample_rate,
                    speech_probability: 0.0,
                    captured_at: frame.captured_at,
                });
            }
        }
    }

    fn fail(&mut self, message: String) -> String {
        self.healthy = false;
        self.failure = Some(message.clone());
        self.samples.clear();
        self.frames.clear();
        message
    }

    pub fn diagnostics(&self) -> SileroDiagnostics {
        SileroDiagnostics {
            processed_windows: self.processed_windows,
            current_queue_lag_ms: (self.samples.len() as f64 / VAD_SAMPLE_RATE as f64) * 1_000.0,
            max_queue_lag_ms: self.max_queue_lag_ms,
            last_inference_ms: self.last_inference_ms,
            average_inference_ms: if self.processed_windows == 0 {
                0.0
            } else {
                self.total_inference_ms / self.processed_windows as f64
            },
            p95_inference_ms: percentile(&self.inference_times_ms, 0.95),
            p95_queue_lag_ms: percentile(&self.queue_lags_ms, 0.95),
        }
    }
}

fn trim_history(values: &mut Vec<f64>) {
    if values.len() > MAX_DIAGNOSTIC_SAMPLES {
        values.drain(..MAX_DIAGNOSTIC_SAMPLES / 2);
    }
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f64> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    if sorted.is_empty() {
        return 0.0;
    }
    sorted.sort_by(|left, right| left.total_cmp(right));
    let index = ((sorted.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

/// Linear resampling is sufficient for a binary speech detector and is cheap.
pub fn resample_linear(samples: &[f32], source_rate: u32, target_rate: u32) -> Vec<f32> {
    if source_rate == target_rate {
        return samples.to_vec();
    }
    if samples.is_empty() || source_rate == 0 || target_rate == 0 {
        return Vec::new();
    }
    let output_length =
        (((samples.len() as u64 * target_rate as u64) as f64 / source_rate as f64).round() as usize)
            .max(1);
    let mut output = Vec::with_capacity(output_length);
    let scale = source_rate as f64 / target_rate as f64;
    for index in 0..output_length {
        let position = index as f64 * scale;
        let left = (position.floor() as usize).min(samples.len().saturating_sub(1));
        let right = (left + 1).min(samples.len().saturating_sub(1));
        let fraction = (position - left as f64) as f32;
        output.push(samples[left] * (1.0 - fraction) + samples[right] * fraction);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeModel {
        probabilities: Mutex<VecDeque<f32>>,
        windows: Mutex<Vec<Vec<f32>>>,
        calls: AtomicUsize,
    }

    impl FakeModel {
        fn new(probabilities: &[f32]) -> Arc<Self> {
            Arc::new(Self {
                probabilities: Mutex::new(probabilities.iter().copied().collect()),
                windows: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl VadScorer for FakeModel {
        fn process(&self, state: &mut VadState, window: &[f32]) -> Result<f32, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            state[0] += 1.0;
            self.windows.lock().unwrap().push(window.to_vec());
            Ok(self
                .probabilities
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(0.0))
        }
    }

    struct FailingModel {
        calls: AtomicUsize,
        message: String,
        delay: Option<std::time::Duration>,
    }

    impl VadScorer for FailingModel {
        fn process(&self, _state: &mut VadState, _window: &[f32]) -> Result<f32, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(delay) = self.delay {
                std::thread::sleep(delay);
            }
            Err(self.message.clone())
        }
    }

    #[test]
    fn resample_frame_converts_24k_capture_to_16k_vad_samples() {
        let input: Vec<f32> = (0..480).map(|index| index as f32 / 480.0).collect();
        let output = resample_linear(&input, 24_000, 16_000);
        assert_eq!(output.len(), 320);
        assert!(output[0].abs() < 1e-4);
        assert!(*output.last().unwrap() > 0.99);
        assert!(resample_linear(&[], 24_000, 16_000).is_empty());
        assert_eq!(resample_linear(&[1.0, 2.0], 16_000, 16_000), vec![1.0, 2.0]);
    }

    #[test]
    fn maps_overlapping_windows_back_to_capture_frames_in_order() {
        let model = FakeModel::new(&[0.8, 0.4]);
        let mut stream = StreamingSileroVad::new(model.clone());
        let mut received = Vec::new();
        for marker in 1..=4 {
            let frames = stream
                .push(&vec![marker as f32; 480], 24_000)
                .expect("inference should succeed");
            for frame in frames {
                received.push((
                    frame.samples[0] as i32,
                    frame.speech_probability,
                    frame.sample_rate,
                ));
            }
        }
        let windows = model.windows.lock().unwrap();
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|window| window.len() == VAD_WINDOW_SAMPLES));
        drop(windows);
        let markers: Vec<i32> = received.iter().map(|(marker, _, _)| *marker).collect();
        assert_eq!(markers, vec![1, 2, 3]);
        assert!((received[0].1 - 0.8).abs() < 1e-4);
        // Frame two straddles the two windows: 192 samples at .8, 128 at .4.
        assert!((received[1].1 - 0.64).abs() < 1e-4);
        assert!((received[2].1 - 0.4).abs() < 1e-4);
        assert!(received.iter().all(|(_, _, rate)| *rate == 24_000));
        let diagnostics = stream.diagnostics();
        assert_eq!(diagnostics.processed_windows, 2);
        assert!(diagnostics.p95_inference_ms >= 0.0);
        assert!(diagnostics.p95_queue_lag_ms > 0.0);
        assert!(diagnostics.average_inference_ms >= 0.0);
        assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn inference_failure_marks_fallback_and_clears_buffers() {
        let model = Arc::new(FailingModel {
            calls: AtomicUsize::new(0),
            message: "bad model".into(),
            delay: None,
        });
        let mut stream = StreamingSileroVad::new(model.clone());
        let first = stream.push(&vec![0.0; 480], 24_000);
        assert!(first.is_ok());
        let error = stream
            .push(&vec![0.0; 480], 24_000)
            .expect_err("second frame fills a window and fails");
        assert_eq!(error, "bad model");
        assert!(!stream.is_healthy());
        assert_eq!(stream.failure(), Some("bad model"));
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
        let again = stream.push(&vec![0.0; 480], 24_000);
        assert_eq!(again.unwrap_err(), "bad model");
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
        assert_eq!(stream.diagnostics().processed_windows, 0);
    }

    #[test]
    fn falls_back_instead_of_accumulating_unbounded_lag() {
        let model = FakeModel::new(&[0.5]);
        let mut stream = StreamingSileroVad::new(model);
        let error = stream
            .push(&vec![0.0; 40_000], VAD_SAMPLE_RATE)
            .expect_err("a single oversized push goes behind realtime");
        assert!(error.contains("behind realtime"), "{error}");
        assert!(stream.diagnostics().max_queue_lag_ms > 2_000.0);
        assert!(!stream.is_healthy());
    }

    #[test]
    fn reset_clears_state_and_pending_windows_between_utterances() {
        let model = FakeModel::new(&[0.9, 0.9, 0.9, 0.9]);
        let mut stream = StreamingSileroVad::new(model);
        let frames = stream.push(&vec![0.1; 512], 16_000).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(stream.diagnostics().processed_windows, 1);
        assert_eq!(stream.speech_probability_state()[0], 1.0);
        stream.push(&vec![0.1; 480], 24_000).unwrap();
        stream.reset();
        assert!(stream.speech_probability_state().iter().all(|v| *v == 0.0));
        // Diagnostics are cumulative across utterance resets.
        assert_eq!(stream.diagnostics().processed_windows, 1);
        let frames = stream.push(&vec![0.1; 512], 16_000).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(stream.diagnostics().processed_windows, 2);
    }

    #[test]
    fn real_model_runs_statefully_and_is_deterministic() {
        let model = SileroVadModel::shared().expect("bundled Silero VAD model loads");
        let mut scorer = StreamingSileroVad::new(model.clone());
        let mut other = StreamingSileroVad::new(model);
        let first = scorer
            .push(&vec![0.0; 512], VAD_SAMPLE_RATE)
            .expect("zero window inference");
        let same = other
            .push(&vec![0.0; 512], VAD_SAMPLE_RATE)
            .expect("second instance inference");
        assert_eq!(first.len(), 1);
        assert_eq!(same.len(), 1);
        assert!(first[0].speech_probability.is_finite());
        assert!((first[0].speech_probability - same[0].speech_probability).abs() < 1e-6);
        assert!(
            first[0].speech_probability >= 0.0 && first[0].speech_probability <= 1.0,
            "probability must be clamped"
        );
        // A 440 Hz tone is speech-like enough to stay in range and produces
        // a finite state update; determinism check covers the recurrent path.
        let tone: Vec<f32> = (0..512)
            .map(|index| {
                0.3 * (index as f32 * 2.0 * std::f32::consts::PI * 440.0 / 16_000.0).sin()
            })
            .collect();
        let frames = scorer.push(&tone, VAD_SAMPLE_RATE).expect("tone inference");
        assert_eq!(frames.len(), 1);
        let diagnostics = scorer.diagnostics();
        assert_eq!(diagnostics.processed_windows, 2);
        assert!(diagnostics.last_inference_ms > 0.0);
        assert!(diagnostics.average_inference_ms > 0.0);
        assert!(diagnostics.p95_inference_ms > 0.0);
        assert!(diagnostics.p95_queue_lag_ms > 0.0);
        assert!(diagnostics.max_queue_lag_ms >= diagnostics.p95_queue_lag_ms);
        assert_eq!(MODEL_SHA256.len(), 64);
    }

    #[test]
    fn synthetic_noise_corpus_meets_qualification_budgets() {
        use sha2::{Digest as _, Sha256};

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace root");
        let corpus_bytes =
            std::fs::read(root.join("qualification/voice/synthetic-noise-corpus.json"))
                .expect("read synthetic noise corpus");
        let corpus: serde_json::Value =
            serde_json::from_slice(&corpus_bytes).expect("parse synthetic noise corpus");
        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("qualification/beta-manifest.json"))
                .expect("read beta manifest"),
        )
        .expect("parse beta manifest");

        let model_sha256 = hex::encode(Sha256::digest(MODEL_BYTES));
        assert_eq!(
            model_sha256, MODEL_SHA256,
            "bundled Silero VAD v5 SHA-256 mismatch"
        );
        let corpus_sha256 = hex::encode(Sha256::digest(&corpus_bytes));

        let sample_rate = corpus["sample_rate"].as_u64().unwrap_or(16_000) as usize;
        let window_samples = corpus["window_samples"].as_u64().unwrap_or(512) as usize;
        let window_ms = (window_samples as f64 / sample_rate as f64) * 1_000.0;
        let model = SileroVadModel::shared().expect("bundled Silero VAD model loads");

        let mut inference_times = Vec::new();
        let mut queue_lags = Vec::new();
        let mut scene_results = Vec::new();
        let mut false_sustained = 0usize;
        let mut noise_seconds = 0.0f64;

        for scene in corpus["scenes"].as_array().expect("corpus scenes array") {
            let id = scene["id"].as_str().unwrap_or("unknown");
            let kind = scene["kind"].as_str().unwrap_or("silence");
            let duration_seconds = scene["duration_seconds"].as_f64().unwrap_or(20.0);
            let amplitude = scene["amplitude"].as_f64().unwrap_or(0.0);
            let frequency_hz = scene["frequency_hz"].as_f64().unwrap_or(60.0);
            let interval_ms = scene["interval_ms"].as_f64().unwrap_or(180.0);
            let mut rng_state = scene["seed"].as_u64().unwrap_or(1) as u32;
            let mut next_rand = || -> f64 {
                rng_state ^= rng_state << 13;
                rng_state ^= rng_state >> 17;
                rng_state ^= rng_state << 5;
                f64::from(rng_state) / f64::from(u32::MAX)
            };

            let frames = ((duration_seconds * sample_rate as f64) / window_samples as f64).ceil()
                as usize;
            let mut state: VadState = [0.0; STATE_LEN];
            let mut speech_run_ms = 0.0f64;
            let mut interruption_latched = false;
            let mut scene_false_sustained = 0usize;
            let mut simulated_queue_lag_ms = 0.0f64;
            let mut max_probability = 0.0f32;

            for frame_index in 0..frames {
                let mut frame = vec![0.0f32; window_samples];
                for (index, sample) in frame.iter_mut().enumerate() {
                    let sample_index = frame_index * window_samples + index;
                    let seconds = sample_index as f64 / sample_rate as f64;
                    let value = match kind {
                        "white-noise" => (next_rand() * 2.0 - 1.0) * amplitude,
                        "hum" => {
                            (seconds * std::f64::consts::TAU * frequency_hz).sin() * amplitude
                        }
                        "impulses" => {
                            let interval = ((interval_ms / 1_000.0) * sample_rate as f64)
                                .round()
                                .max(1.0) as usize;
                            let phase = sample_index % interval;
                            if phase < 80 {
                                (next_rand() * 2.0 - 1.0)
                                    * amplitude
                                    * (-(phase as f64) / 12.0).exp()
                            } else {
                                0.0
                            }
                        }
                        "harmonic-noise" => {
                            let carrier = (seconds * std::f64::consts::TAU * 180.0).sin()
                                + 0.5 * (seconds * std::f64::consts::TAU * 360.0).sin()
                                + 0.25 * (seconds * std::f64::consts::TAU * 720.0).sin();
                            let env_sin = (seconds * std::f64::consts::PI * 3.0).sin();
                            let envelope = 0.4 + 0.6 * env_sin * env_sin;
                            (carrier * envelope + (next_rand() * 2.0 - 1.0) * 0.2) * amplitude
                        }
                        _ => 0.0,
                    };
                    *sample = value as f32;
                }
                let started = Instant::now();
                let probability = model
                    .process(&mut state, &frame)
                    .expect("Silero VAD inference succeeds");
                let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
                inference_times.push(elapsed_ms);
                simulated_queue_lag_ms = (simulated_queue_lag_ms + elapsed_ms - window_ms).max(0.0);
                queue_lags.push(simulated_queue_lag_ms);
                max_probability = max_probability.max(probability);
                if probability >= 0.5 {
                    speech_run_ms += window_ms;
                } else {
                    speech_run_ms = 0.0;
                    interruption_latched = false;
                }
                if speech_run_ms >= 300.0 && !interruption_latched {
                    scene_false_sustained += 1;
                    interruption_latched = true;
                }
            }
            false_sustained += scene_false_sustained;
            noise_seconds += duration_seconds;
            scene_results.push(serde_json::json!({
                "id": id,
                "false_sustained_interruptions": scene_false_sustained,
                "max_speech_probability": max_probability,
            }));
        }

        let rate = false_sustained as f64 / (noise_seconds / 60.0).max(f64::EPSILON);
        let p95_ms = percentile(&inference_times, 0.95);
        let lag_p95_ms = percentile(&queue_lags, 0.95);
        let report = serde_json::json!({
            "schema_version": 1,
            "kind": "voice-corpus",
            "corpus_sha256": corpus_sha256,
            "model": "silero_vad_v5.onnx",
            "model_sha256": model_sha256,
            "metrics": {
                "false_sustained_interruptions_per_noise_minute": rate,
                "vad_window_p95_ms": p95_ms,
                "vad_queue_lag_p95_ms": lag_p95_ms,
            },
            "scenes": scene_results,
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap());

        let budgets = &manifest["voice_budgets"];
        assert!(
            rate <= budgets["false_sustained_interruptions_per_noise_minute_max"]
                .as_f64()
                .unwrap(),
            "false sustained interruptions/min {rate} exceeded budget"
        );
        assert!(
            p95_ms <= budgets["vad_window_p95_ms_max"].as_f64().unwrap(),
            "VAD p95 inference {p95_ms} ms exceeded budget"
        );
        assert!(
            lag_p95_ms <= budgets["vad_queue_lag_p95_ms_max"].as_f64().unwrap(),
            "VAD p95 queue lag {lag_p95_ms} ms exceeded budget"
        );
    }
}
