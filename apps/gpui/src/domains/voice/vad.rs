//! 48 kHz -> 16 kHz PCM/WAV helpers and RMS metering for realtime voice & dictation.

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
