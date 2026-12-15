//! 48 kHz -> 16 kHz PCM/WAV helpers, RMS metering, adaptive noise-floor
//! tracking, and energy VAD decisions shared by dictation and live voice.

pub const RATE: u32 = 48_000;
pub const FRAME: usize = 960;
pub type AudioFrame = [f32; FRAME];

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len() as f32).sqrt()
}

/// Downsample a 48 kHz mono frame (960 samples) to 16 kHz mono signed 16-bit LE PCM.
pub fn append_pcm_16k(pcm: &mut Vec<u8>, frame: &[f32]) {
    for samples in frame.as_chunks::<3>().0 {
        let mono = (samples[0] + samples[1] + samples[2]) / 3.0;
        let clamped = if mono.is_finite() {
            mono.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        pcm.extend_from_slice(&((clamped * 32767.0) as i16).to_le_bytes());
    }
}

pub fn wav_from_pcm_16k(pcm: &[u8]) -> Vec<u8> {
    let len = pcm.len() as u32;
    let mut bytes = Vec::with_capacity(44 + pcm.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    for value in [16u32, 0x00010001, 16_000, 32_000] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(pcm);
    bytes
}

/// What the room sounds like when nobody is talking.
///
/// Room noise is steady while speech swings between vowels and word gaps. The
/// floor rises slowly only while the recent history looks flat and falls fast
/// whenever a frame is quieter, bounded so quiet speech still clears the gate.
pub struct NoiseFloorTracker {
    estimate: f32,
    history: Vec<f32>,
}

const HISTORY_FRAMES: usize = 50;
const FALL_RATE: f32 = 0.3;
const RISE_RATE: f32 = 0.02;
const MODULATION_LIMIT: f32 = 3.0;
const MINIMUM: f32 = 0.0005;
const MAXIMUM: f32 = 0.05;
const GATE_FACTOR: f32 = 3.0;

impl Default for NoiseFloorTracker {
    fn default() -> Self {
        Self {
            estimate: MINIMUM,
            history: Vec::with_capacity(HISTORY_FRAMES),
        }
    }
}

impl NoiseFloorTracker {
    pub fn level(&self) -> f32 {
        self.estimate
    }

    pub fn push(&mut self, level: f32) {
        self.history.push(level);
        if self.history.len() > HISTORY_FRAMES {
            self.history.remove(0);
        }
        if level < self.estimate {
            self.estimate += (level - self.estimate) * FALL_RATE;
        } else if self.is_steady() {
            self.estimate += (level - self.estimate) * RISE_RATE;
        }
        self.estimate = self.estimate.clamp(MINIMUM, MAXIMUM);
    }

    pub fn gate(&self, floor: f32) -> f32 {
        floor.max(self.estimate * GATE_FACTOR)
    }

    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.estimate = MINIMUM;
        self.history.clear();
    }

    fn is_steady(&self) -> bool {
        if self.history.len() < HISTORY_FRAMES {
            return false;
        }
        let mut sorted = self.history.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let low = sorted[sorted.len() / 10].max(1e-6);
        let high = sorted[sorted.len() * 9 / 10];
        high / low < MODULATION_LIMIT
    }
}

/// Tunables for dictation and live energy VAD. Defaults mirror Electron's
/// `UtteranceSegmenter`: 20 ms frames, 60 ms to open, 500 ms of silence to close.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct VadOptions {
    pub threshold: f32,
    pub adaptive: bool,
    pub frames_to_open: u32,
    pub frames_to_close: u32,
    pub minimum_frames: u32,
    pub minimum_speech_to_noise: f32,
    pub maximum_frames: u32,
}

impl Default for VadOptions {
    fn default() -> Self {
        Self {
            threshold: 0.006,
            adaptive: true,
            frames_to_open: 3,
            frames_to_close: 25,
            minimum_frames: 10,
            minimum_speech_to_noise: 2.0,
            maximum_frames: 1500,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VadSignal {
    Idle,
    Started,
    Speaking,
    /// An utterance closed; `valid` is false for clicks/steady noise.
    Ended { valid: bool },
}

/// Stateful energy VAD for utterance segmentation.
#[allow(dead_code)]
pub struct VadState {
    options: VadOptions,
    noise_floor: NoiseFloorTracker,
    open: bool,
    speech_run: u32,
    silence_run: u32,
    voiced_frames: u32,
    voiced_level_sum: f32,
    total_frames: u32,
    first_loud_at: Option<std::time::Instant>,
}

#[allow(dead_code)]
impl VadState {
    pub fn new(options: VadOptions) -> Self {
        Self {
            options,
            noise_floor: NoiseFloorTracker::default(),
            open: false,
            speech_run: 0,
            silence_run: 0,
            voiced_frames: 0,
            voiced_level_sum: 0.0,
            total_frames: 0,
            first_loud_at: None,
        }
    }

    #[allow(dead_code)]
    pub fn is_speaking(&self) -> bool {
        self.open
    }

    #[allow(dead_code)]
    pub fn voiced_frames(&self) -> u32 {
        self.voiced_frames
    }

    #[allow(dead_code)]
    pub fn noise_floor(&self) -> f32 {
        self.noise_floor.level()
    }

    pub fn gate(&self) -> f32 {
        if self.options.adaptive {
            self.noise_floor.gate(self.options.threshold)
        } else {
            self.options.threshold
        }
    }

    pub fn first_loud_at(&self) -> Option<std::time::Instant> {
        self.first_loud_at
    }

    pub fn push(&mut self, level: f32) -> VadSignal {
        self.push_at(level, std::time::Instant::now())
    }

    pub fn push_at(&mut self, level: f32, now: std::time::Instant) -> VadSignal {
        if self.options.adaptive {
            self.noise_floor.push(level);
        }
        let gate = self.gate();
        let loud = level >= gate;
        if !self.open {
            self.speech_run = if loud {
                if self.speech_run == 0 {
                    self.first_loud_at = Some(now);
                }
                self.speech_run + 1
            } else {
                self.first_loud_at = None;
                0
            };
            if self.speech_run >= self.options.frames_to_open.max(1) {
                self.open = true;
                self.silence_run = 0;
                self.total_frames = 0;
                self.voiced_frames = self.speech_run;
                self.voiced_level_sum = level * self.speech_run as f32;
                return VadSignal::Started;
            }
            return VadSignal::Idle;
        }
        self.total_frames += 1;
        if loud {
            self.voiced_frames += 1;
            self.voiced_level_sum += level;
            self.silence_run = 0;
        } else {
            self.silence_run += 1;
        }
        if self.silence_run >= self.options.frames_to_close.max(1)
            || self.total_frames >= self.options.maximum_frames.max(1)
        {
            let valid = self.voiced_frames >= self.options.minimum_frames;
            let speech_ratio_ok = if self.options.adaptive && self.voiced_frames > 0 {
                let mean = self.voiced_level_sum / self.voiced_frames as f32;
                mean >= self.noise_floor.level() * self.options.minimum_speech_to_noise
            } else {
                true
            };
            self.open = false;
            self.silence_run = 0;
            self.voiced_frames = 0;
            self.voiced_level_sum = 0.0;
            self.total_frames = 0;
            self.speech_run = 0;
            self.first_loud_at = None;
            return VadSignal::Ended {
                valid: valid && speech_ratio_ok,
            };
        }
        VadSignal::Speaking
    }

    /// Force the current utterance closed, returning its validity.
    pub fn finish(&mut self) -> bool {
        let valid = self.open && self.voiced_frames >= self.options.minimum_frames;
        self.open = false;
        self.speech_run = 0;
        self.silence_run = 0;
        self.voiced_frames = 0;
        self.voiced_level_sum = 0.0;
        self.total_frames = 0;
        self.first_loud_at = None;
        valid
    }

    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.open = false;
        self.speech_run = 0;
        self.silence_run = 0;
        self.voiced_frames = 0;
        self.voiced_level_sum = 0.0;
        self.total_frames = 0;
        self.first_loud_at = None;
        self.noise_floor.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_opens_on_speech_and_ends_after_silence_window() {
        let mut vad = VadState::new(VadOptions::default());
        assert_eq!(vad.push(0.0), VadSignal::Idle);
        assert_eq!(vad.push(0.0), VadSignal::Idle);
        assert_eq!(vad.push(0.05), VadSignal::Idle);
        assert_eq!(vad.push(0.05), VadSignal::Idle);
        assert_eq!(vad.push(0.05), VadSignal::Started);
        assert!(vad.is_speaking());
        for _ in 0..10 {
            assert_eq!(vad.push(0.05), VadSignal::Speaking);
        }
        let mut ended = None;
        for _ in 0..25 {
            match vad.push(0.0) {
                VadSignal::Ended { valid } => {
                    ended = Some(valid);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(ended, Some(true));
        assert!(!vad.is_speaking());
    }

    #[test]
    fn vad_discards_short_clicks() {
        let mut vad = VadState::new(VadOptions {
            adaptive: false,
            ..Default::default()
        });
        for i in 0..3 {
            let signal = vad.push(0.05);
            if i < 2 {
                assert_eq!(signal, VadSignal::Idle);
            } else {
                assert_eq!(signal, VadSignal::Started);
            }
        }
        // Only three voiced frames, below minimum_frames.
        for _ in 0..25 {
            if let VadSignal::Ended { valid } = vad.push(0.0) {
                assert!(!valid);
                return;
            }
        }
        panic!("click did not close");
    }

    #[test]
    fn noise_floor_rises_on_steady_room_noise_and_gates_it_out() {
        let mut floor = NoiseFloorTracker::default();
        for _ in 0..150 {
            floor.push(0.01);
        }
        assert!(floor.level() > 0.002, "steady noise should raise floor");
        assert!(floor.gate(0.006) > 0.006);
        // A steady room below the fixed floor raises the adaptive gate so a
        // slightly louder steady source does not open an utterance.
        let mut vad = VadState::new(VadOptions::default());
        for _ in 0..200 {
            assert_eq!(vad.push(0.005), VadSignal::Idle);
        }
        assert!(vad.gate() > 0.006);
        assert_eq!(vad.push(0.008), VadSignal::Idle);
        assert_eq!(vad.push(0.008), VadSignal::Idle);
        assert_eq!(vad.push(0.008), VadSignal::Idle);
    }

    #[test]
    fn vad_maximum_duration_closes_stuck_utterance() {
        let mut vad = VadState::new(VadOptions {
            adaptive: false,
            frames_to_close: 1000,
            maximum_frames: 20,
            ..Default::default()
        });
        for i in 0..3 {
            let expected = if i == 2 {
                VadSignal::Started
            } else {
                VadSignal::Idle
            };
            assert_eq!(vad.push(0.05), expected);
        }
        let mut ended = None;
        for _ in 0..25 {
            if let VadSignal::Ended { valid } = vad.push(0.05) {
                ended = Some(valid);
                break;
            }
        }
        assert_eq!(ended, Some(true));
    }
}
