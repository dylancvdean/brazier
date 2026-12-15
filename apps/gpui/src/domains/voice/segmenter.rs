//! Utterance segmentation over microphone frames, mirroring Electron's
//! `UtteranceSegmenter`: Silero speech probability when available, adaptive RMS
//! energy as fallback and echo guard, pre-roll, opening/sustain/hangover
//! windows, and short-noise rejection.

use super::vad::{NoiseFloorTracker, VadOptions};

pub const SPEECH_THRESHOLD: f32 = 0.006;
/// 300 ms of voiced speech at 20 ms per frame before interrupting playback.
pub const FRAMES_TO_SUSTAIN_DEFAULT: u32 = 15;
const TRAILING_SILENCE_FRAMES: usize = 5;

#[derive(Clone, Copy, Debug)]
pub struct SegmenterOptions {
    pub threshold: f32,
    pub adaptive: bool,
    pub neural_speech_threshold: f32,
    pub frames_to_open: u32,
    pub frames_to_sustain: u32,
    pub guarded_factor: f32,
    pub frames_to_close: u32,
    pub minimum_frames: u32,
    pub minimum_neural_frames: u32,
    pub minimum_speech_to_noise: f32,
    pub maximum_frames: u32,
}

impl Default for SegmenterOptions {
    fn default() -> Self {
        let energy = VadOptions::default();
        Self {
            threshold: SPEECH_THRESHOLD,
            adaptive: true,
            neural_speech_threshold: 0.5,
            frames_to_open: energy.frames_to_open,
            frames_to_sustain: FRAMES_TO_SUSTAIN_DEFAULT,
            guarded_factor: 4.0,
            frames_to_close: energy.frames_to_close,
            minimum_frames: energy.minimum_frames,
            minimum_neural_frames: 5,
            minimum_speech_to_noise: energy.minimum_speech_to_noise,
            maximum_frames: energy.maximum_frames,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CapturedUtterance {
    #[allow(dead_code)]
    pub id: u64,
    pub frames: Vec<Vec<f32>>,
    pub sample_rate: u32,
    #[allow(dead_code)]
    pub voiced_frames: u32,
    pub closed_at: std::time::Instant,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum SegmentEvent {
    SpeechStarted {
        id: u64,
        started_at: std::time::Instant,
    },
    SustainedSpeech {
        id: u64,
    },
    Utterance(CapturedUtterance),
    Discarded {
        id: u64,
        reason: String,
    },
}

pub struct UtteranceSegmenter {
    options: SegmenterOptions,
    noise_floor: NoiseFloorTracker,
    frames: Vec<Vec<f32>>,
    sample_rate: u32,
    speech_run: u32,
    silence_run: u32,
    voiced_frames: u32,
    voiced_level_sum: f32,
    open: bool,
    sustained: bool,
    guarded: bool,
    neural_frames: u32,
    current_id: Option<u64>,
    counter: u64,
    speech_started_at: Option<std::time::Instant>,
}

impl Default for UtteranceSegmenter {
    fn default() -> Self {
        Self::new(SegmenterOptions::default())
    }
}

impl UtteranceSegmenter {
    pub fn new(options: SegmenterOptions) -> Self {
        Self {
            options,
            noise_floor: NoiseFloorTracker::default(),
            frames: Vec::new(),
            sample_rate: 48_000,
            speech_run: 0,
            silence_run: 0,
            voiced_frames: 0,
            voiced_level_sum: 0.0,
            open: false,
            sustained: false,
            guarded: false,
            neural_frames: 0,
            current_id: None,
            counter: 0,
            speech_started_at: None,
        }
    }

    pub fn set_guarded(&mut self, guarded: bool) {
        self.guarded = guarded;
    }

    #[allow(dead_code)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn current_gate(&self) -> f32 {
        let base = if self.options.adaptive {
            self.noise_floor.gate(self.options.threshold)
        } else {
            self.options.threshold
        };
        if self.guarded {
            base * self.options.guarded_factor
        } else {
            base
        }
    }

    #[allow(dead_code)]
    pub fn noise_level(&self) -> f32 {
        if self.options.adaptive {
            self.noise_floor.level()
        } else {
            0.0
        }
    }

    #[allow(dead_code)]
    pub fn push(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        speech_probability: Option<f32>,
    ) -> Vec<SegmentEvent> {
        self.push_at(
            samples,
            sample_rate,
            speech_probability,
            std::time::Instant::now(),
        )
    }

    pub fn push_at(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        speech_probability: Option<f32>,
        now: std::time::Instant,
    ) -> Vec<SegmentEvent> {
        self.sample_rate = sample_rate;
        let level = super::vad::rms(samples);
        // The assistant's own voice through the speakers is not the room, so it
        // must not teach the tracker what the room sounds like.
        if self.options.adaptive && !self.guarded {
            self.noise_floor.push(level);
        }
        let gate = self.current_gate();
        let neural = speech_probability.is_some();
        if neural {
            self.neural_frames += 1;
        }
        let loud = match speech_probability {
            Some(probability) => {
                probability >= self.options.neural_speech_threshold
                    && (!self.guarded || level >= gate)
            }
            None => level >= gate,
        };
        let mut events = Vec::new();
        if self.open && loud {
            self.voiced_level_sum += level;
        }
        if !self.open {
            self.speech_run = if loud { self.speech_run + 1 } else { 0 };
            if self.speech_run == 1 {
                self.speech_started_at = Some(now);
            } else if self.speech_run == 0 {
                self.speech_started_at = None;
            }
            self.frames.push(samples.to_vec());
            let keep = (self.options.frames_to_open.max(1) as usize) * 2;
            if self.frames.len() > keep {
                self.frames.remove(0);
            }
            if self.speech_run >= self.options.frames_to_open.max(1) {
                self.open = true;
                self.silence_run = 0;
                self.voiced_frames = self.speech_run;
                self.voiced_level_sum = level * self.speech_run as f32;
                self.counter += 1;
                let id = self.counter;
                self.current_id = Some(id);
                events.push(SegmentEvent::SpeechStarted {
                    id,
                    started_at: self.speech_started_at.unwrap_or(now),
                });
            }
            return events;
        }

        self.frames.push(samples.to_vec());
        if loud {
            self.voiced_frames += 1;
        }
        if !self.sustained && self.voiced_frames >= self.options.frames_to_sustain.max(1) {
            self.sustained = true;
            if let Some(id) = self.current_id {
                events.push(SegmentEvent::SustainedSpeech { id });
            }
        }
        self.silence_run = if loud { 0 } else { self.silence_run + 1 };
        if self.silence_run >= self.options.frames_to_close.max(1)
            || self.frames.len() >= self.options.maximum_frames.max(1) as usize
        {
            if let Some(event) = self.close(now) {
                events.push(event);
            }
            return events;
        }
        events
    }

    #[allow(dead_code)]
    /// Force the current utterance closed, e.g. when the microphone is muted or
    /// recording stops at the time limit.
    pub fn flush(&mut self, now: std::time::Instant) -> Vec<SegmentEvent> {
        let mut events = Vec::new();
        if self.open && let Some(event) = self.close(now) {
            events.push(event);
        } else {
            self.reset_utterance();
        }
        events
    }

    fn kept_frames(&self) -> Vec<Vec<f32>> {
        let trailing = self
            .silence_run
            .saturating_sub(TRAILING_SILENCE_FRAMES as u32) as usize;
        let keep = self.frames.len().saturating_sub(trailing);
        self.frames[..keep].to_vec()
    }

    fn close(&mut self, now: std::time::Instant) -> Option<SegmentEvent> {
        let id = self.current_id?;
        let voiced = self.voiced_frames;
        let voiced_level = self.voiced_level_sum;
        let neural = self.neural_frames > 0;
        let frames = self.kept_frames();
        self.speech_started_at = None;
        let sample_rate = self.sample_rate;
        self.reset_utterance();
        let minimum = if neural {
            self.options.minimum_neural_frames
        } else {
            self.options.minimum_frames
        };
        if voiced < minimum {
            return Some(SegmentEvent::Discarded {
                id,
                reason: format!("only {voiced} voiced frames, needs {minimum}"),
            });
        }
        if !neural && self.options.adaptive && voiced > 0 {
            let mean = voiced_level / voiced as f32;
            let floor = self.noise_floor.level();
            if mean < floor * self.options.minimum_speech_to_noise {
                return Some(SegmentEvent::Discarded {
                    id,
                    reason: format!(
                        "averaged {mean:.4} against a room at {floor:.4}"
                    ),
                });
            }
        }
        Some(SegmentEvent::Utterance(CapturedUtterance {
            id,
            frames,
            sample_rate,
            voiced_frames: voiced,
            closed_at: now,
        }))
    }

    pub fn reset_utterance(&mut self) {
        self.frames.clear();
        self.speech_run = 0;
        self.silence_run = 0;
        self.voiced_frames = 0;
        self.voiced_level_sum = 0.0;
        self.neural_frames = 0;
        self.open = false;
        self.sustained = false;
        self.current_id = None;
        self.speech_started_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn frame(level: f32) -> Vec<f32> {
        vec![level; 960]
    }

    #[test]
    fn neural_speech_opens_with_pre_roll_and_closes_after_hangover() {
        let mut segmenter = UtteranceSegmenter::default();
        let now = Instant::now();
        // Two quiet frames build the pre-roll, then three speech frames open.
        let mut events = Vec::new();
        for index in 0..2 {
            events.extend(segmenter.push_at(
                &frame(0.0),
                48_000,
                Some(0.01),
                now + Duration::from_millis(index * 20),
            ));
        }
        assert!(events.is_empty());
        for index in 2..5 {
            events.extend(segmenter.push_at(
                &frame(0.02),
                48_000,
                Some(0.9),
                now + Duration::from_millis(index * 20),
            ));
        }
        assert!(matches!(events[0], SegmentEvent::SpeechStarted { .. }));
        assert!(segmenter.is_open());
        let started_at = match &events[0] {
            SegmentEvent::SpeechStarted { started_at, .. } => *started_at,
            _ => unreachable!(),
        };
        assert_eq!(started_at, now + Duration::from_millis(40));

        let mut sustained_at = None;
        let mut utterance = None;
        for index in 5..5 + 40 {
            let result = segmenter.push_at(
                &frame(if index < 17 { 0.02 } else { 0.0 }),
                48_000,
                Some(if index < 17 { 0.9 } else { 0.05 }),
                now + Duration::from_millis(index * 20),
            );
            for event in result {
                match event {
                    SegmentEvent::SustainedSpeech { .. } => sustained_at = Some(index),
                    SegmentEvent::Utterance(utterance_value) => utterance = Some(utterance_value),
                    _ => {}
                }
            }
            if utterance.is_some() {
                break;
            }
        }
        assert_eq!(sustained_at, Some(16));
        let utterance = utterance.expect("utterance closed after hangover");
        assert!(utterance.voiced_frames >= 15);
        assert_eq!(utterance.sample_rate, 48_000);
        // Pre-roll (2 quiet frames) plus speech were retained; trailing silence
        // is trimmed to five release frames.
        assert!(utterance.frames.len() >= 20);
        assert_eq!(utterance.frames.len(), 2 + 15 + 5);
        assert!(!segmenter.is_open());
    }

    #[test]
    fn neural_short_burst_is_discarded_after_hangover() {
        let mut segmenter = UtteranceSegmenter::default();
        let now = Instant::now();
        let mut events = Vec::new();
        for index in 0..3 {
            events.extend(segmenter.push_at(
                &frame(0.02),
                48_000,
                Some(0.9),
                now + Duration::from_millis(index * 20),
            ));
        }
        assert!(matches!(events[0], SegmentEvent::SpeechStarted { .. }));
        let mut discarded = None;
        for index in 3..3 + 30 {
            for event in segmenter.push_at(
                &frame(0.0),
                48_000,
                Some(0.01),
                now + Duration::from_millis(index * 20),
            ) {
                if let SegmentEvent::Discarded { reason, .. } = event {
                    discarded = Some(reason);
                }
            }
        }
        assert!(discarded.unwrap().contains("voiced frames"));
    }

    #[test]
    fn energy_fallback_segments_without_probabilities() {
        let options = SegmenterOptions {
            adaptive: false,
            ..Default::default()
        };
        let mut segmenter = UtteranceSegmenter::new(options);
        let now = Instant::now();
        let mut events = Vec::new();
        for index in 0..20 {
            events.extend(segmenter.push_at(
                &frame(if index < 12 { 0.05 } else { 0.0 }),
                48_000,
                None,
                now + Duration::from_millis(index * 20),
            ));
        }
        assert!(events.iter().any(|e| matches!(e, SegmentEvent::SpeechStarted { .. })));
        let mut utterance = None;
        for index in 20..55 {
            for event in segmenter.push_at(
                &frame(0.0),
                48_000,
                None,
                now + Duration::from_millis(index * 20),
            ) {
                if let SegmentEvent::Utterance(value) = event {
                    utterance = Some(value);
                }
            }
            if utterance.is_some() {
                break;
            }
        }
        assert!(utterance.is_some());
    }

    #[test]
    fn guarded_echo_must_clear_both_neural_and_raised_energy_gate() {
        let mut segmenter = UtteranceSegmenter::default();
        segmenter.set_guarded(true);
        let now = Instant::now();
        let gate = segmenter.current_gate();
        let mut events = Vec::new();
        for index in 0..5 {
            events.extend(segmenter.push_at(
                &frame(gate * 0.5),
                48_000,
                Some(0.99),
                now + Duration::from_millis(index * 20),
            ));
        }
        assert!(events.is_empty(), "quiet model echo must not open a turn");
        for index in 5..8 {
            events.extend(segmenter.push_at(
                &frame(gate * 2.0),
                48_000,
                Some(0.99),
                now + Duration::from_millis(index * 20),
            ));
        }
        assert!(events.iter().any(|e| matches!(e, SegmentEvent::SpeechStarted { .. })));
    }

    #[test]
    fn flush_closes_open_utterance() {
        let mut segmenter = UtteranceSegmenter::default();
        let now = Instant::now();
        for index in 0..8 {
            segmenter.push_at(
                &frame(0.05),
                48_000,
                Some(0.9),
                now + Duration::from_millis(index * 20),
            );
        }
        assert!(segmenter.is_open());
        let events = segmenter.flush(now + Duration::from_millis(200));
        assert!(events.iter().any(|e| matches!(e, SegmentEvent::Utterance(_))));
        assert!(!segmenter.is_open());
    }
}
