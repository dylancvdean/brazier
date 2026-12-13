//! Adaptive energy voice activity detector and 48 kHz -> 16 kHz PCM/WAV helpers.

pub const RATE: u32 = 48_000;
pub const FRAME: usize = 960;
pub type AudioFrame = [f32; FRAME];

/// Leading (100 ms) and trailing (400 ms) silence padding at 16 kHz mono 16-bit PCM.
pub const LEADING_SILENCE_BYTES: usize = 3_200;
pub const TRAILING_SILENCE_BYTES: usize = 12_800;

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

#[derive(Debug, PartialEq)]
pub enum VadEvent {
    Start(Vec<AudioFrame>),
    Frame(Box<AudioFrame>),
    End { valid: bool },
}

pub struct VoiceActivityDetector {
    preroll: Vec<AudioFrame>,
    consecutive: usize,
    speech: usize,
    silence: usize,
    total: usize,
    noise_floor: f32,
    speaking: bool,
}

impl Default for VoiceActivityDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceActivityDetector {
    pub fn new() -> Self {
        Self {
            preroll: Vec::with_capacity(10),
            consecutive: 0,
            speech: 0,
            silence: 0,
            total: 0,
            noise_floor: 0.002,
            speaking: false,
        }
    }

    pub fn noise_floor(&self) -> f32 {
        self.noise_floor
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    pub fn push(&mut self, frame: AudioFrame, playback: bool) -> Vec<VadEvent> {
        let level = rms(&frame);
        let threshold = if playback {
            (self.noise_floor * 5.0).max(0.025)
        } else {
            (self.noise_floor * 3.0).max(0.007)
        };
        let voiced = level > threshold;
        if !voiced && !self.speaking && !playback {
            self.noise_floor += (level - self.noise_floor) * 0.04;
        }
        if !self.speaking {
            self.preroll.push(frame);
            if self.preroll.len() > 10 {
                self.preroll.remove(0);
            }
            self.consecutive = if voiced { self.consecutive + 1 } else { 0 };
            if self.consecutive < 3 {
                return Vec::new();
            }
            self.speaking = true;
            self.speech = self.consecutive;
            self.total = self.preroll.len();
            self.silence = 0;
            let preroll = std::mem::take(&mut self.preroll);
            return vec![VadEvent::Start(preroll)];
        }
        if voiced {
            self.speech += 1;
            self.silence = 0;
        } else {
            self.silence += 1;
        }
        self.total += 1;
        if self.silence >= 25 || self.total >= 1_000 {
            vec![VadEvent::Frame(Box::new(frame)), self.finish()]
        } else {
            vec![VadEvent::Frame(Box::new(frame))]
        }
    }

    pub fn finish(&mut self) -> VadEvent {
        let valid = self.speaking && self.speech >= 5;
        self.speaking = false;
        self.preroll.clear();
        self.consecutive = 0;
        self.speech = 0;
        self.silence = 0;
        self.total = 0;
        VadEvent::End { valid }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_detects_speech_and_ends_after_silence() {
        let mut vad = VoiceActivityDetector::new();
        let quiet = [0.001; FRAME];
        let loud = [0.08; FRAME];
        assert!(vad.push(quiet, false).is_empty());
        assert!(vad.push(loud, false).is_empty());
        assert!(vad.push(loud, false).is_empty());
        let start = vad.push(loud, false);
        assert!(matches!(start.as_slice(), [VadEvent::Start(pre)] if pre.len() == 4));
        assert!(vad.is_speaking());
        for _ in 0..3 {
            assert!(matches!(
                vad.push(loud, false).as_slice(),
                [VadEvent::Frame(_)]
            ));
        }
        let mut ended = None;
        for _ in 0..30 {
            for ev in vad.push(quiet, false) {
                if let VadEvent::End { valid } = ev {
                    ended = Some(valid);
                }
            }
        }
        assert_eq!(ended, Some(true));
        assert!(!vad.is_speaking());
    }

    #[test]
    fn vad_raises_threshold_during_playback() {
        let mut vad = VoiceActivityDetector::new();
        let mild = [0.015; FRAME];
        for _ in 0..6 {
            assert!(vad.push(mild, true).is_empty());
        }
        assert!(!vad.is_speaking());
    }

    #[test]
    fn pcm_and_wav_round_trip() {
        let mut pcm = Vec::new();
        append_pcm_16k(&mut pcm, &[1.0; FRAME]);
        let bytes = wav_from_pcm_16k(&pcm);
        assert_eq!(bytes.len(), 44 + 640);
        assert_eq!(&bytes[24..28], &16_000u32.to_le_bytes());
        assert_eq!(&bytes[40..44], &640u32.to_le_bytes());
        assert_eq!(&bytes[44..46], &i16::MAX.to_le_bytes());
    }
}
