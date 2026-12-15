//! Full-duplex realtime voice transport supporting vLLM-Omni (Fish Realtime1-Mini
//! over `/v1/realtime?duplex=1` with native tool calling) and PersonaPlex (Moshi
//! over Opus/Ogg). Keep device streams on their owning thread and bound both audio
//! queues so a slow host can't accumulate seconds of lag.
use crate::{
    daemon::{Daemon, checked},
    domains::voice::{
        asr::{
            AsrAttempt, TaskScope, TranscriptGate, TranscriptSource, TranscriptVerdict,
            live_asr_attempts,
        },
        capture::{SpeechCapture, append_frames_pcm_16k},
        config::{AsrAvailability, VoiceConfig, VoiceSessionTarget, load_persisted},
        requests::{TranscriptionStreamEvent, stream_wav_transcription, transcribe_wav_batch},
        routing::should_route_voice_to_background,
        segmenter::{CapturedUtterance, SegmentEvent},
        types::{LiveSessionConfig, VoiceEvent, VoiceJob, VoicePhase},
        vad::{AudioFrame, FRAME, RATE, append_pcm_16k, rms, wav_from_pcm_16k},
    },
    session::{Event, Job, text},
};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use futures::{SinkExt, StreamExt, channel::mpsc::UnboundedSender};
use ogg::{
    reading::{BasePacketReader, PageParser},
    writing::{PacketWriteEndInfo::EndPage, PacketWriter},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::Role,
    },
};

type Mic = Sender<AudioFrame>;

/// 80 ms of 16 kHz mono PCM16LE (1280 samples * 2 bytes) sent per realtime chunk.
const VLLM_OMNI_PCM_CHUNK_BYTES: usize = 2560;
const DEFAULT_VLLM_OMNI_OUTPUT_RATE: u32 = 44_100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TalkOutcome {
    Ended,
    Renew,
}

fn lock_gate(gate: &Arc<Mutex<TranscriptGate>>) -> MutexGuard<'_, TranscriptGate> {
    gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Local speech activity, barge-in and qualification timing for a live session.
struct CaptureVad {
    capture: SpeechCapture,
    samples: u64,
    last_capture_emit: Instant,
    last_utterance_closed: Option<Instant>,
    last_output_heard: Option<Instant>,
    fallback_reported: bool,
}

struct CaptureFrame {
    barge_in: Option<f64>,
    utterance: Option<CapturedUtterance>,
    fallback_error: Option<String>,
}

impl CaptureVad {
    fn new() -> Self {
        Self {
            capture: SpeechCapture::new(),
            samples: 0,
            last_capture_emit: Instant::now(),
            last_utterance_closed: None,
            last_output_heard: None,
            fallback_reported: false,
        }
    }

    fn frame(
        &mut self,
        samples: &AudioFrame,
        input: f32,
        output: f32,
        now: Instant,
    ) -> CaptureFrame {
        if output > 0.01 {
            self.last_output_heard = Some(now);
        }
        let guarded = self
            .last_output_heard
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(250));
        self.capture.set_guarded(guarded);
        let (events, mut fallback_error) = self.capture.push_frame(samples, RATE, now);
        self.samples += 1;
        if !self.capture.is_silero() && !self.fallback_reported {
            self.fallback_reported = true;
            fallback_error = Some(
                fallback_error
                    .or_else(|| self.capture.fallback_reason().map(str::to_owned))
                    .unwrap_or_else(|| "Silero VAD unavailable".into()),
            );
        }
        let mut barge_in = None;
        let mut utterance = None;
        for event in events {
            match event {
                SegmentEvent::SpeechStarted { started_at, .. } => {
                    let output_recent = self.last_output_heard.is_some_and(|at| {
                        now.saturating_duration_since(at) < Duration::from_millis(250)
                    });
                    if input >= 0.012 && output_recent {
                        barge_in =
                            Some(now.saturating_duration_since(started_at).as_secs_f64() * 1000.0);
                    }
                }
                SegmentEvent::SustainedSpeech { .. } => {}
                SegmentEvent::Utterance(value) => {
                    self.last_utterance_closed = Some(value.closed_at);
                    utterance = Some(value);
                }
                SegmentEvent::Discarded { .. } => {}
            }
        }
        CaptureFrame {
            barge_in,
            utterance,
            fallback_error,
        }
    }

    fn take_transcript_wait(&mut self, now: Instant) -> Option<f64> {
        let ended = self.last_utterance_closed.take()?;
        Some(now.saturating_duration_since(ended).as_secs_f64() * 1000.0)
    }

    fn emit_capture(&mut self, events: &UnboundedSender<Event>, now: Instant) {
        if now.duration_since(self.last_capture_emit) < Duration::from_millis(500) {
            return;
        }
        self.last_capture_emit = now;
        let diagnostics = self.capture.diagnostics();
        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Capture {
            vad_samples: self.samples,
            vad_window_p95_ms: diagnostics.p95_inference_ms,
            vad_queue_lag_p95_ms: diagnostics.p95_queue_lag_ms,
            capture_vad: self.capture.capture_vad(),
            processed_windows: diagnostics.processed_windows,
            last_inference_ms: diagnostics.last_inference_ms,
            average_inference_ms: diagnostics.average_inference_ms,
            current_queue_lag_ms: diagnostics.current_queue_lag_ms,
        }));
    }

    fn process_frame(
        &mut self,
        frame: &AudioFrame,
        input: f32,
        output: f32,
        now: Instant,
        events: &UnboundedSender<Event>,
        playback: &PlaybackState,
    ) -> Option<CapturedUtterance> {
        let captured = self.frame(frame, input, output, now);
        if let Some(error) = captured.fallback_error {
            let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(format!(
                "Speech detector unavailable; using the less selective energy fallback: {error}"
            ))));
        }
        if let Some(latency) = captured.barge_in {
            playback.interrupt_now();
            let _ = events.unbounded_send(Event::Voice(VoiceEvent::BargeIn));
            let _ = events.unbounded_send(Event::Voice(VoiceEvent::InterruptLatency(latency)));
        }
        self.emit_capture(events, now);
        captured.utterance
    }

    fn flush(&mut self, now: Instant) {
        let _ = self.capture.flush(now);
    }
}

fn wav_from_utterance(utterance: &CapturedUtterance, pad_for_asr: bool) -> Vec<u8> {
    let mut pcm = Vec::new();
    append_frames_pcm_16k(&mut pcm, &utterance.frames, utterance.sample_rate);
    if !pad_for_asr {
        return wav_from_pcm_16k(&pcm);
    }
    let audio_ms = (pcm.len() as f64 / 2.0 / 16_000.0) * 1_000.0;
    let leading_ms: f64 = if audio_ms <= 2_000.0 { 250.0 } else { 0.0 };
    let trailing_ms: f64 = 1_000.0;
    let leading_bytes = ((16_000.0_f64 * leading_ms / 1_000.0).round() as usize) * 2;
    let trailing_bytes = ((16_000.0_f64 * trailing_ms / 1_000.0).round() as usize) * 2;
    let mut padded = Vec::with_capacity(leading_bytes + pcm.len() + trailing_bytes);
    padded.resize(leading_bytes, 0);
    padded.extend_from_slice(&pcm);
    padded.resize(padded.len() + trailing_bytes, 0);
    wav_from_pcm_16k(&padded)
}

fn partial_should_route(config: &VoiceConfig, text: &str) -> bool {
    match config.voice_session_target {
        VoiceSessionTarget::Neither => false,
        VoiceSessionTarget::Agent => true,
        VoiceSessionTarget::Chat => {
            should_route_voice_to_background(text, config.voice_background_routing, false)
        }
    }
}

/// Per-utterance live transcription runner for both realtime voice engines.
struct LiveAsr {
    api: Daemon,
    events: UnboundedSender<Event>,
    playback: PlaybackState,
    gate: Arc<Mutex<TranscriptGate>>,
    config: VoiceConfig,
    availability: AsrAvailability,
    tasks: TaskScope,
    in_flight: Arc<AtomicUsize>,
}

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct SpeculativeMuteGuard(PlaybackState);

impl Drop for SpeculativeMuteGuard {
    fn drop(&mut self) {
        self.0.speculate_mute(false);
    }
}

impl LiveAsr {
    fn new(
        api: &Daemon,
        events: &UnboundedSender<Event>,
        playback: PlaybackState,
        gate: Arc<Mutex<TranscriptGate>>,
        config: VoiceConfig,
        availability: AsrAvailability,
    ) -> Self {
        Self {
            api: api.background_client(),
            events: events.clone(),
            playback,
            gate,
            config,
            availability,
            tasks: TaskScope::new(),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn enabled(&self) -> bool {
        self.availability.any()
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    fn reap_finished(&mut self) {
        self.tasks.reap_finished();
    }

    fn submit_utterance(&mut self, utterance: CapturedUtterance) {
        if !self.enabled() {
            return;
        }
        let wav = wav_from_utterance(&utterance, true);
        if wav.len() <= 44 {
            return;
        }
        let api = self.api.background_client();
        let events = self.events.clone();
        let playback = self.playback.clone();
        let gate = self.gate.clone();
        let config = self.config.clone();
        let availability = self.availability;
        let closed_at = utterance.closed_at;
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let guard = InFlightGuard(self.in_flight.clone());
        self.tasks.spawn(async move {
            let _guard = guard;
            run_live_utterance_asr(
                api,
                wav,
                closed_at,
                config,
                availability,
                events,
                playback,
                gate,
            )
            .await;
        });
    }

    async fn cancel_all(&mut self) {
        self.tasks.cancel_all().await;
        self.playback.speculate_mute(false);
    }

    async fn shutdown(&mut self) {
        self.tasks.shutdown().await;
        self.playback.speculate_mute(false);
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_live_utterance_asr(
    api: Daemon,
    wav: Vec<u8>,
    closed_at: Instant,
    config: VoiceConfig,
    availability: AsrAvailability,
    events: UnboundedSender<Event>,
    playback: PlaybackState,
    gate: Arc<Mutex<TranscriptGate>>,
) {
    let _speculative_guard = SpeculativeMuteGuard(playback.clone());
    let mut final_text: Option<String> = None;
    let mut last_error: Option<String> = None;
    let mut last_partial = String::new();
    let attempts = live_asr_attempts(config.asr_preference, availability);
    for attempt in attempts {
        match attempt {
            AsrAttempt::Streaming => {
                let mut partial = String::new();
                let result =
                    stream_wav_transcription(
                        &api,
                        &wav,
                        Some("streaming-asr"),
                        |event| match event {
                            TranscriptionStreamEvent::Delta(delta) => {
                                partial.push_str(&delta);
                                let trimmed = partial.trim();
                                if trimmed.is_empty() {
                                    return;
                                }
                                let echo = lock_gate(&gate).is_echo(trimmed);
                                if echo {
                                    return;
                                }
                                if partial_should_route(&config, trimmed) {
                                    playback.speculate_mute(true);
                                }
                                if partial != last_partial {
                                    last_partial = partial.clone();
                                    let _ = events.unbounded_send(Event::Voice(
                                        VoiceEvent::UserTranscriptPartial(trimmed.to_owned()),
                                    ));
                                }
                            }
                            TranscriptionStreamEvent::Status(message) => {
                                let _ = events.unbounded_send(Event::Status(message));
                            }
                            TranscriptionStreamEvent::Done { .. } => {}
                        },
                    )
                    .await;
                match result {
                    Ok(text) if !text.trim().is_empty() => {
                        final_text = Some(text);
                        break;
                    }
                    Ok(_) => {}
                    Err(error) => last_error = Some(error.to_string()),
                }
            }
            AsrAttempt::Whisper => {
                match transcribe_wav_batch(&api, &wav, Some("whisper.cpp")).await {
                    Ok(text) if !text.trim().is_empty() => {
                        final_text = Some(text);
                        break;
                    }
                    Ok(_) => {}
                    Err(error) => last_error = Some(error.to_string()),
                }
            }
        }
    }
    let now = Instant::now();
    let mut emitted = false;
    let had_final = final_text.is_some();
    if let Some(text) = final_text {
        let verdict = lock_gate(&gate).accept_user_transcript(&text, TranscriptSource::Local, now);
        if verdict == TranscriptVerdict::Accept {
            let wait = now.saturating_duration_since(closed_at).as_secs_f64() * 1_000.0;
            let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptWait(wait)));
            let _ = events.unbounded_send(Event::Voice(VoiceEvent::UserTranscript(
                text.trim().to_owned(),
            )));
            emitted = true;
        }
    }
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::UserTranscriptPartial(
        String::new(),
    )));
    if !emitted
        && !had_final
        && let Some(error) = last_error
    {
        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(format!(
            "Could not transcribe what you said: {error}"
        ))));
    }
}

#[derive(Clone)]
struct PlaybackState {
    muted: Arc<AtomicBool>,
    speculative_mute: Arc<AtomicBool>,
    interrupt: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
}

impl PlaybackState {
    fn new() -> Self {
        Self {
            muted: Arc::new(AtomicBool::new(false)),
            speculative_mute: Arc::new(AtomicBool::new(false)),
            interrupt: Arc::new(AtomicBool::new(false)),
            level_bits: Arc::new(AtomicU32::new(0)),
        }
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    fn set_level(&self, value: f32) {
        self.level_bits.store(value.to_bits(), Ordering::Relaxed);
    }

    fn silenced(&self) -> bool {
        self.muted.load(Ordering::Relaxed) || self.speculative_mute.load(Ordering::Relaxed)
    }

    fn speculate_mute(&self, mute: bool) {
        if mute {
            if !self.speculative_mute.swap(true, Ordering::Relaxed) {
                self.interrupt_now();
            }
        } else {
            self.speculative_mute.store(false, Ordering::Relaxed);
        }
    }

    fn interrupt_now(&self) {
        self.interrupt.store(true, Ordering::Relaxed);
        self.set_level(0.0);
    }
}

fn capture<T: SizedSample>(
    dev: Device,
    conf: SupportedStreamConfig,
    tx: Mic,
    mute: Arc<AtomicBool>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = conf.channels() as usize;
    let rate = conf.sample_rate().0;
    let mut phase = 0;
    let mut frame = [0.; FRAME];
    let mut n = 0;
    Ok(dev.build_input_stream(
        &conf.into(),
        move |samples: &[T], _| {
            for chunk in samples.chunks_exact(channels) {
                let mono =
                    chunk.iter().map(|v| v.to_sample::<f32>()).sum::<f32>() / channels as f32;
                phase += RATE;
                while phase >= rate {
                    phase -= rate;
                    frame[n] = if mute.load(Ordering::Relaxed) {
                        0.
                    } else {
                        mono
                    };
                    n += 1;
                    if n == FRAME {
                        let _ = tx.try_send(frame);
                        n = 0;
                    }
                }
            }
        },
        |err| eprintln!("Microphone: {err}"),
        None,
    )?)
}

fn playback<T: SizedSample + FromSample<f32>>(
    dev: Device,
    conf: SupportedStreamConfig,
    mut rx: Receiver<Vec<f32>>,
    state: PlaybackState,
) -> Result<Stream> {
    let channels = conf.channels() as usize;
    let rate = conf.sample_rate().0;
    let mut phase = 0;
    let mut current = Vec::new().into_iter();
    let mut sample = 0f32;
    Ok(dev.build_output_stream(
        &conf.into(),
        move |out: &mut [T], _| {
            if state.interrupt.swap(false, Ordering::Relaxed) {
                current = Vec::new().into_iter();
                while rx.try_recv().is_ok() {}
                state.set_level(0.0);
            }
            let silenced = state.silenced();
            let mut sum_sq = 0.0f32;
            let mut count = 0usize;
            for frame in out.chunks_exact_mut(channels) {
                phase += RATE;
                while phase >= rate {
                    phase -= rate;
                    sample = current
                        .next()
                        .or_else(|| {
                            current = rx.try_recv().ok()?.into_iter();
                            current.next()
                        })
                        .unwrap_or_default();
                }
                let out_sample = if silenced { 0.0 } else { sample };
                sum_sq += out_sample * out_sample;
                count += 1;
                frame.fill(T::from_sample(out_sample));
            }
            let level = if count > 0 {
                (sum_sq / count as f32).sqrt()
            } else {
                0.0
            };
            state.set_level(level);
        },
        |err| eprintln!("Speaker: {err}"),
        None,
    )?)
}

macro_rules! stream {
    ($func:ident, $dev:expr, $conf:expr, $($a:expr),+) => {
        match $conf.sample_format() {
            SampleFormat::F32 => $func::<f32>($dev, $conf, $($a),+),
            SampleFormat::I16 => $func::<i16>($dev, $conf, $($a),+),
            SampleFormat::U16 => $func::<u16>($dev, $conf, $($a),+),
            SampleFormat::I32 => $func::<i32>($dev, $conf, $($a),+),
            _ => bail!("Unsupported audio device format"),
        }
    }
}

fn microphone(tx: Mic, mute: Arc<AtomicBool>) -> Result<Stream> {
    let mic = cpal::default_host()
        .default_input_device()
        .context("No microphone available")?;
    let input = mic.default_input_config()?;
    stream!(capture, mic, input, tx, mute)
}

fn devices(
    tx: Mic,
    rx: Receiver<Vec<f32>>,
    mute: Arc<AtomicBool>,
    playback_state: PlaybackState,
) -> Result<(Stream, Stream)> {
    let host = cpal::default_host();
    let speaker = host
        .default_output_device()
        .context("No speaker available")?;
    let output = speaker.default_output_config()?;
    let input = microphone(tx, mute)?;
    let output = stream!(playback, speaker, output, rx, playback_state)?;
    output.play()?;
    input.play()?;
    Ok((input, output))
}

struct AudioEngine {
    mute: Arc<AtomicBool>,
    playback_state: PlaybackState,
    frames: Receiver<AudioFrame>,
    speaker: Sender<Vec<f32>>,
    _shutdown: std::sync::mpsc::Sender<()>,
}

async fn start_audio_engine() -> Result<AudioEngine> {
    let mute = Arc::new(AtomicBool::new(false));
    let playback_state = PlaybackState::new();
    let (mic, frames) = mpsc::channel(8);
    let (speaker, rx) = mpsc::channel(32);
    let (shutdown, stop) = std::sync::mpsc::channel::<()>();
    let (ready, started) = tokio::sync::oneshot::channel();
    let muted_clone = mute.clone();
    let pb_clone = playback_state.clone();
    std::thread::Builder::new()
        .name("Brazier audio".into())
        .spawn(move || match devices(mic, rx, muted_clone, pb_clone) {
            Ok(_streams) => {
                let _ = ready.send(Ok(()));
                let _ = stop.recv();
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        })?;
    started.await??;
    Ok(AudioEngine {
        mute,
        playback_state,
        frames,
        speaker,
        _shutdown: shutdown,
    })
}

struct Outgoing {
    writer: PacketWriter<'static, Vec<u8>>,
    encoder: opus::Encoder,
    time: u64,
}
impl Outgoing {
    fn new() -> Result<Self> {
        let mut writer = PacketWriter::new(vec![]);
        writer.write_packet(
            &b"OpusHead\x01\x01\0\0\x80\xbb\0\0\0\0\0"[..],
            1,
            EndPage,
            0,
        )?;
        writer.write_packet(&b"OpusTags\x07\0\0\0brazier\0\0\0\0"[..], 1, EndPage, 0)?;
        let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)?;
        encoder.set_bitrate(opus::Bitrate::Bits(32000))?;
        Ok(Self {
            writer,
            encoder,
            time: 0,
        })
    }
    fn take(&mut self) -> Message {
        let mut bytes = vec![1];
        bytes.append(self.writer.inner_mut());
        Message::Binary(bytes.into())
    }
    fn encode(&mut self, input: &AudioFrame) -> Result<Message> {
        let packet = self.encoder.encode_vec_float(input, 1275)?;
        self.time += FRAME as u64;
        self.writer.write_packet(packet, 1, EndPage, self.time)?;
        Ok(self.take())
    }
}

struct Incoming {
    pending: Vec<u8>,
    reader: BasePacketReader,
    decoder: opus::Decoder,
    partial: usize,
}
impl Incoming {
    fn new() -> Result<Self> {
        Ok(Self {
            pending: vec![],
            reader: BasePacketReader::new(),
            decoder: opus::Decoder::new(RATE, opus::Channels::Mono)?,
            partial: 0,
        })
    }
    fn push(&mut self, bytes: &[u8], output: Option<&Sender<Vec<f32>>>) -> Result<()> {
        ensure!(
            self.pending.len() + bytes.len() <= 1024 * 1024,
            "Voice frame too large"
        );
        self.pending.extend_from_slice(bytes);
        while self.pending.len() >= 27 {
            let (mut parser, n) = PageParser::new(self.pending[..27].try_into()?)?;
            let start = 27 + n;
            if self.pending.len() < start {
                break;
            }
            let end = start + parser.parse_segments(self.pending[27..start].to_vec());
            if self.pending.len() < end {
                break;
            }
            self.partial += end;
            ensure!(self.partial <= 1024 * 1024, "Oversize Ogg packet");
            self.reader
                .push_page(parser.parse_packet_data(self.pending[start..end].to_vec())?)?;
            self.pending.drain(..end);
            while let Some(packet) = self.reader.read_packet() {
                self.partial = 0;
                if packet.data.starts_with(b"OpusHead") || packet.data.starts_with(b"OpusTags") {
                    continue;
                }
                let mut pcm = vec![0.; 5760];
                let count = self.decoder.decode_float(&packet.data, &mut pcm, false)?;
                pcm.truncate(count);
                if let Some(tx) = output {
                    let _ = tx.try_send(pcm);
                }
            }
        }
        Ok(())
    }
}

async fn connect(
    api: &Daemon,
    session: &Value,
    prompt: &str,
    path: &str,
    include_moshi_prompts: bool,
) -> Result<WebSocketStream<reqwest::Upgraded>> {
    ensure!(session["ws_url"] == path, "Unexpected voice stream path");
    let ticket = session["ws_protocol"]
        .as_str()
        .context("Missing session ticket")?;
    let key = generate_key();
    let mut req = api
        .request(Method::GET, path)
        .version(reqwest::Version::HTTP_11)
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", &key)
        .header("sec-websocket-protocol", ticket);
    if include_moshi_prompts {
        req = req.query(&[
            (
                "text_prompt",
                session["persona_text"].as_str().unwrap_or(prompt),
            ),
            (
                "voice_prompt",
                session["voice_prompt"].as_str().unwrap_or("NATF2.pt"),
            ),
        ]);
    }
    let response = req.send().await.map_err(reqwest::Error::without_url)?;
    let headers = response.headers();
    ensure!(
        response.status() == 101
            && headers
                .get("sec-websocket-accept")
                .is_some_and(|v| v == derive_accept_key(key.as_bytes()).as_str())
            && headers
                .get("sec-websocket-protocol")
                .is_some_and(|v| v == ticket),
        "Voice handshake rejected"
    );
    Ok(WebSocketStream::from_raw_socket(response.upgrade().await?, Role::Client, None).await)
}

/// Decode base64-encoded mono PCM16LE audio at `source_rate` Hz and resample
/// linearly to `target_rate` Hz float samples in `[-1.0, 1.0]`.
fn decode_pcm16_to_rate(b64: &str, source_rate: u32, target_rate: u32) -> Result<Vec<f32>> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("Invalid realtime audio base64")?;
    if bytes.len() < 2 {
        return Ok(Vec::new());
    }
    let src: Vec<f32> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0)
        .collect();
    if source_rate == target_rate || source_rate == 0 || src.len() <= 1 {
        return Ok(src);
    }
    let ratio = source_rate as f64 / target_rate as f64;
    let out_len = ((src.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(src.len() - 1);
        let next = (idx + 1).min(src.len() - 1);
        let frac = (pos - idx as f64) as f32;
        out.push(src[idx] * (1.0 - frac) + src[next] * frac);
    }
    Ok(out)
}

fn build_vllm_omni_session_update(persona: &str, session: &Value) -> Value {
    let mut cfg = json!({
        "modalities": ["audio", "text"],
        "input_audio_format": "pcm16",
        "output_audio_format": "pcm16",
    });
    let instructions = persona.trim();
    if !instructions.is_empty() {
        cfg["instructions"] = json!(instructions);
    }
    if let Some(tools) = session["tools"].as_array()
        && !tools.is_empty()
    {
        cfg["tools"] = Value::Array(tools.clone());
        cfg["tool_choice"] = json!("auto");
    }
    json!({
        "type": "session.update",
        "session": cfg,
    })
}

struct FunctionCallEvent {
    call_id: String,
    name: String,
    arguments_raw: String,
    arguments_value: Value,
}

fn parse_function_call_done(payload: &Value) -> Option<FunctionCallEvent> {
    if payload["type"].as_str() != Some("response.function_call_arguments.done") {
        return None;
    }
    let call_id = payload["call_id"].as_str()?.trim();
    let name = payload["name"].as_str()?.trim();
    if call_id.is_empty() || name.is_empty() {
        return None;
    }
    let (arguments_raw, arguments_value) = match &payload["arguments"] {
        Value::String(s) => {
            let parsed = serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}));
            (s.clone(), parsed)
        }
        other @ Value::Object(_) => (other.to_string(), other.clone()),
        _ => ("{}".to_owned(), json!({})),
    };
    Some(FunctionCallEvent {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        arguments_raw,
        arguments_value,
    })
}

struct CompletedToolCall {
    call_id: String,
    name: String,
    output: String,
    ok: bool,
}

#[allow(clippy::too_many_arguments)]
async fn talk_vllm_omni(
    api: &Daemon,
    session_id: &str,
    session: &Value,
    persona: &str,
    path: &str,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
    deadline: Option<Instant>,
    voice_config: &VoiceConfig,
    availability: AsrAvailability,
) -> Result<TalkOutcome> {
    let connecting = tokio::time::timeout(
        Duration::from_secs(60),
        connect(api, session, persona, path, false),
    );
    tokio::pin!(connecting);
    let mut ws = loop {
        tokio::select! {
            result = &mut connecting => break result??,
            job = jobs.recv() => match job {
                Some(Job::Stop) | None => return Ok(TalkOutcome::Ended),
                Some(Job::Voice(VoiceJob::StopSpeaking(true))) => return Ok(TalkOutcome::Ended),
                _ => {}
            },
        }
    };

    let session_update = build_vllm_omni_session_update(persona, session);
    ws.send(Message::Text(session_update.to_string().into()))
        .await?;

    let mut audio = start_audio_engine().await?;
    let output_rate = session["audio"]["output_sample_rate"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(DEFAULT_VLLM_OMNI_OUTPUT_RATE);

    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Live)));

    let (tool_tx, mut tool_rx) = mpsc::unbounded_channel::<CompletedToolCall>();
    let gate = Arc::new(Mutex::new(TranscriptGate::new()));
    let mut live_asr = LiveAsr::new(
        api,
        events,
        audio.playback_state.clone(),
        gate.clone(),
        voice_config.clone(),
        availability,
    );
    let mut pcm_16k_buf = Vec::with_capacity(VLLM_OMNI_PCM_CHUNK_BYTES * 2);
    let mut last_level_emit = Instant::now();
    let mut capture = CaptureVad::new();
    let mut active_tools: usize = 0;
    let mut renew_requested = false;
    let renewal_deadline = deadline;

    let outcome: Result<TalkOutcome> = loop {
        tokio::select! {
            job = jobs.recv() => match job {
                Some(Job::Mute(muted)) => {
                    audio.mute.store(muted, Ordering::Relaxed);
                    if muted {
                        capture.flush(Instant::now());
                        live_asr.cancel_all().await;
                    }
                }
                Some(Job::Voice(VoiceJob::StopSpeaking(stop))) => {
                    audio.playback_state.muted.store(stop, Ordering::Relaxed);
                    if stop {
                        audio.playback_state.speculate_mute(false);
                        audio.playback_state.interrupt_now();
                    }
                }
                _ => break Ok(TalkOutcome::Ended),
            },
            _ = async {
                match renewal_deadline {
                    Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
                    None => std::future::pending::<()>().await,
                }
            }, if !renew_requested => {
                if active_tools == 0 {
                    break Ok(TalkOutcome::Renew);
                }
                renew_requested = true;
            }
            frame = audio.frames.recv() => {
                let frame = frame.context("Microphone disconnected")?;
                let now = Instant::now();
                let input_level = rms(&frame);
                if let Some(utterance) = capture.process_frame(
                    &frame,
                    input_level,
                    audio.playback_state.level(),
                    now,
                    events,
                    &audio.playback_state,
                ) {
                    live_asr.submit_utterance(utterance);
                }
                live_asr.reap_finished();
                append_pcm_16k(&mut pcm_16k_buf, &frame);
                while pcm_16k_buf.len() >= VLLM_OMNI_PCM_CHUNK_BYTES {
                    let chunk: Vec<u8> = pcm_16k_buf.drain(..VLLM_OMNI_PCM_CHUNK_BYTES).collect();
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&chunk);
                    let msg = json!({
                        "type": "input_audio_buffer.append",
                        "audio": encoded,
                    });
                    ws.send(Message::Text(msg.to_string().into())).await?;
                }
                if last_level_emit.elapsed() >= Duration::from_millis(60) {
                    last_level_emit = now;
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Levels {
                        input: input_level,
                        output: audio.playback_state.level(),
                        playback_muted: audio.playback_state.muted.load(Ordering::Relaxed),
                    }));
                }
            }
            Some(done) = tool_rx.recv() => {
                active_tools = active_tools.saturating_sub(1);
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::ToolResult {
                    call_id: done.call_id.clone(),
                    name: done.name.clone(),
                    output: done.output.clone(),
                    ok: done.ok,
                }));
                let item_event = json!({
                    "type": "conversation.item.create",
                    "item": {
                        "type": "function_call_output",
                        "call_id": done.call_id,
                        "output": done.output,
                    }
                });
                ws.send(Message::Text(item_event.to_string().into())).await?;
                // Fish Realtime1-Mini uses client_response_create continuation after tool output.
                let cont_event = json!({ "type": "response.create" });
                ws.send(Message::Text(cont_event.to_string().into())).await?;
                if renew_requested && active_tools == 0 {
                    break Ok(TalkOutcome::Renew);
                }
            }
            msg = ws.next() => match msg.context("Voice disconnected")?? {
                Message::Text(raw) => {
                    let Ok(payload) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    match payload["type"].as_str() {
                        Some("response.audio.delta" | "response.output_audio.delta") => {
                            if !audio.playback_state.silenced()
                                && let Some(delta) = payload["delta"].as_str()
                                && let Ok(samples) = decode_pcm16_to_rate(delta, output_rate, RATE)
                                && !samples.is_empty()
                            {
                                let _ = audio.speaker.try_send(samples);
                            }
                        }
                        Some(
                            "response.audio_transcript.delta"
                            | "response.output_audio_transcript.delta"
                            | "response.text.delta"
                            | "response.output_text.delta",
                        ) => {
                            if let Some(delta) = payload["delta"].as_str()
                                && !delta.is_empty()
                            {
                                lock_gate(&gate).push_model_text(delta);
                                let _ = events.unbounded_send(Event::VoiceText(delta.to_owned()));
                            }
                        }
                        Some("conversation.item.input_audio_transcription.completed") => {
                            if let Some(transcript) = payload["transcript"].as_str() {
                                let now = Instant::now();
                                let prefer_local = live_asr.enabled()
                                    && (live_asr.in_flight() > 0
                                        || lock_gate(&gate).has_recent_user_transcript(
                                            now,
                                            Duration::from_secs(10),
                                        ));
                                if !prefer_local {
                                    let verdict = lock_gate(&gate).accept_user_transcript(
                                        transcript,
                                        TranscriptSource::Backend,
                                        now,
                                    );
                                    if verdict == TranscriptVerdict::Accept {
                                        if let Some(wait) = capture.take_transcript_wait(now) {
                                            let _ = events.unbounded_send(Event::Voice(
                                                VoiceEvent::TranscriptWait(wait),
                                            ));
                                        }
                                        let _ = events.unbounded_send(Event::Voice(
                                            VoiceEvent::UserTranscript(transcript.to_owned()),
                                        ));
                                    }
                                }
                            }
                        }
                        Some("response.function_call_arguments.done") => {
                            if let Some(call) = parse_function_call_done(&payload) {
                                active_tools += 1;
                                let _ = events.unbounded_send(Event::Voice(VoiceEvent::ToolCall {
                                    call_id: call.call_id.clone(),
                                    name: call.name.clone(),
                                    arguments: call.arguments_raw.clone(),
                                }));
                                // The daemon has no interactive approval protocol for native
                                // voice tools: allowed tools execute directly and return a
                                // result (or an explicit failure output) here.
                                let bg = api.background_client();
                                let tool_path = format!(
                                    "/api/v1/voice/sessions/{session_id}/tools/execute"
                                );
                                let tx = tool_tx.clone();
                                tokio::spawn(async move {
                                    let resp = checked(
                                        bg.request(Method::POST, &tool_path)
                                            .timeout(Duration::from_secs(45))
                                            .json(&json!({
                                                "call_id": call.call_id,
                                                "name": call.name,
                                                "arguments": call.arguments_value,
                                            })),
                                    )
                                    .await;
                                    let completed = match resp {
                                        Ok(res) => match res.json::<Value>().await {
                                            Ok(body) => CompletedToolCall {
                                                call_id: call.call_id,
                                                name: call.name,
                                                output: text(&body["output"]),
                                                ok: body["ok"] == true,
                                            },
                                            Err(err) => CompletedToolCall {
                                                call_id: call.call_id,
                                                name: call.name,
                                                output: format!("Failed to parse tool response: {err}"),
                                                ok: false,
                                            },
                                        },
                                        Err(err) => CompletedToolCall {
                                            call_id: call.call_id,
                                            name: call.name,
                                            output: format!("Tool execution failed: {err:#}"),
                                            ok: false,
                                        },
                                    };
                                    let _ = tx.send(completed);
                                });
                            }
                        }
                        Some("sessionLimitApproaching") => {
                            if active_tools == 0 {
                                break Ok(TalkOutcome::Renew);
                            }
                            renew_requested = true;
                        }
                        Some("error") => {
                            let message = payload["error"]["message"]
                                .as_str()
                                .or_else(|| payload["message"].as_str())
                                .unwrap_or("Realtime voice server error");
                            let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(
                                message.to_owned(),
                            )));
                        }
                        _ => {}
                    }
                }
                Message::Close(_) => break Ok(TalkOutcome::Ended),
                _ => {}
            }
        }
    };
    live_asr.shutdown().await;
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn talk_moshi(
    api: &Daemon,
    session: &Value,
    prompt: &str,
    path: &str,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
    deadline: Option<Instant>,
    voice_config: &VoiceConfig,
    availability: AsrAvailability,
) -> Result<TalkOutcome> {
    let connecting = tokio::time::timeout(
        Duration::from_secs(60),
        connect(api, session, prompt, path, true),
    );
    tokio::pin!(connecting);
    let mut ws = loop {
        tokio::select! {
            result = &mut connecting => break result??,
            job = jobs.recv() => match job {
                Some(Job::Stop) | None => return Ok(TalkOutcome::Ended),
                Some(Job::Voice(VoiceJob::StopSpeaking(true))) => return Ok(TalkOutcome::Ended),
                _ => {}
            },
        }
    };
    let hello = tokio::time::timeout(Duration::from_secs(60), ws.next())
        .await?
        .context("Voice disconnected")??;
    ensure!(
        matches!(hello, Message::Binary(b) if b.first() == Some(&0)),
        "Expected Moshi handshake"
    );
    let mut outgoing = Outgoing::new()?;
    let mut incoming = Incoming::new()?;
    ws.send(outgoing.take()).await?;

    let mut audio = start_audio_engine().await?;
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Live)));

    let mut last_level_emit = Instant::now();
    let mut capture = CaptureVad::new();
    let gate = Arc::new(Mutex::new(TranscriptGate::new()));
    let mut live_asr = LiveAsr::new(
        api,
        events,
        audio.playback_state.clone(),
        gate.clone(),
        voice_config.clone(),
        availability,
    );
    let deadline = deadline;

    let outcome: Result<TalkOutcome> = loop {
        tokio::select! {
            job = jobs.recv() => match job {
                Some(Job::Mute(muted)) => {
                    audio.mute.store(muted, Ordering::Relaxed);
                    if muted {
                        capture.flush(Instant::now());
                        live_asr.cancel_all().await;
                    }
                }
                Some(Job::Voice(VoiceJob::StopSpeaking(stop))) => {
                    audio.playback_state.muted.store(stop, Ordering::Relaxed);
                    if stop {
                        audio.playback_state.speculate_mute(false);
                        audio.playback_state.interrupt_now();
                    }
                }
                _ => break Ok(TalkOutcome::Ended),
            },
            _ = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                break Ok(TalkOutcome::Renew);
            }
            frame = audio.frames.recv() => {
                let frame = frame.context("Microphone disconnected")?;
                let now = Instant::now();
                let input_level = rms(&frame);
                if let Some(utterance) = capture.process_frame(
                    &frame,
                    input_level,
                    audio.playback_state.level(),
                    now,
                    events,
                    &audio.playback_state,
                ) {
                    live_asr.submit_utterance(utterance);
                }
                live_asr.reap_finished();
                ws.send(outgoing.encode(&frame)?).await?;
                if last_level_emit.elapsed() >= Duration::from_millis(60) {
                    last_level_emit = now;
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Levels {
                        input: input_level,
                        output: audio.playback_state.level(),
                        playback_muted: audio.playback_state.muted.load(Ordering::Relaxed),
                    }));
                }
            }
            msg = ws.next() => match msg.context("Voice disconnected")?? {
                Message::Binary(b) => match b.first() {
                    Some(1) => {
                        let play = !audio.playback_state.silenced();
                        incoming.push(&b[1..], play.then_some(&audio.speaker))?;
                    }
                    Some(2) => {
                        let chunk = String::from_utf8_lossy(&b[1..]).into_owned();
                        lock_gate(&gate).push_model_text(&chunk);
                        events.unbounded_send(Event::VoiceText(chunk))?;
                    }
                    _ => {}
                },
                Message::Close(_) => break Ok(TalkOutcome::Ended),
                _ => {}
            }
        }
    };
    live_asr.shutdown().await;
    outcome
}

pub async fn run(
    api: &Daemon,
    config: LiveSessionConfig,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    let voice_config = load_persisted(&api.preference_scope());
    let capabilities = match checked(
        api.request(Method::GET, "/api/v1/capabilities")
            .timeout(Duration::from_secs(10)),
    )
    .await
    {
        Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let availability = AsrAvailability::from_capabilities(&capabilities);
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Starting)));
    let mut body = json!({
        "supported_protocols": ["openai-realtime-duplex", "moshi-binary"],
    });
    if !config.voice_model.is_empty() {
        body["model_id"] = json!(config.voice_model);
    }
    if !config.persona.is_empty() {
        body["persona_text"] = json!(config.persona);
    }
    if !config.speaker.is_empty() {
        body["voice_prompt_path"] = json!(config.speaker);
    }
    let base_path = "/api/v1/voice/sessions";
    let mut renewal_count = 0u32;
    loop {
        // The daemon allows one active voice session. End a stale session left by
        // a previous crashed or reloaded client before asking for a new one.
        if let Ok(response) = checked(api.request(Method::GET, base_path)).await
            && let Ok(existing) = response.json::<Value>().await
            && let Some(old_id) = existing["session"]["id"].as_str()
            && uuid::Uuid::parse_str(old_id).is_ok()
        {
            let _ = checked(
                api.request(Method::DELETE, &format!("{base_path}/{old_id}"))
                    .timeout(Duration::from_secs(5)),
            )
            .await;
        }
        let creating = checked(api.request(Method::POST, base_path).json(&body));
        tokio::pin!(creating);
        let response = loop {
            tokio::select! {
                result = &mut creating => break result?,
                job = jobs.recv() => match job {
                    Some(Job::Stop) | None => {
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Idle)));
                        return Ok(());
                    }
                    Some(Job::Voice(VoiceJob::StopSpeaking(true))) => {
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Idle)));
                        return Ok(());
                    }
                    _ => {}
                },
            }
        };
        let session = response.json::<Value>().await?;
        let id = text(&session["id"]);
        uuid::Uuid::parse_str(&id)?;
        let path = format!("{base_path}/{id}");
        let stream_path = format!("{path}/stream");

        let engine = text(&session["engine"]);
        let wire_protocol = text(&session["wire_protocol"]);
        let native_tools = session["native_tools"] == true;
        let _ = events.unbounded_send(Event::Voice(VoiceEvent::SessionInfo {
            engine,
            wire_protocol: wire_protocol.clone(),
            native_tools,
        }));

        let resolved_persona = if config.persona.trim().is_empty() {
            text(&session["persona_text"])
        } else {
            config.persona.clone()
        };
        let deadline = (config.max_duration_ms > 0)
            .then(|| Instant::now() + Duration::from_millis(config.max_duration_ms));
        let outcome = if wire_protocol == "openai-realtime-duplex" {
            talk_vllm_omni(
                api,
                &id,
                &session,
                &resolved_persona,
                &stream_path,
                events,
                jobs,
                deadline,
                &voice_config,
                availability,
            )
            .await
        } else {
            talk_moshi(
                api,
                &session,
                &resolved_persona,
                &stream_path,
                events,
                jobs,
                deadline,
                &voice_config,
                availability,
            )
            .await
        };
        let cleanup = checked(
            api.request(Method::DELETE, &path)
                .timeout(Duration::from_secs(10)),
        )
        .await;
        match outcome {
            Ok(TalkOutcome::Renew) => {
                renewal_count += 1;
                if let Err(error) = cleanup {
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(format!(
                        "Voice session cleanup failed: {error:#}"
                    ))));
                }
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::RouteStatus(format!(
                    "Renewing voice session (#{renewal_count})…"
                ))));
                let _ =
                    events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Starting)));
                continue;
            }
            Ok(TalkOutcome::Ended) => {
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Ending)));
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Idle)));
                cleanup?;
                return Ok(());
            }
            Err(error) => {
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Ending)));
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Idle)));
                let _ = cleanup;
                return Err(error);
            }
        }
    }
}

pub async fn dictate(
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<Option<Vec<u8>>> {
    let (tx, mut frames) = mpsc::channel(25);
    let (shutdown, stop) = std::sync::mpsc::channel::<()>();
    let (ready, started) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("Brazier dictation".into())
        .spawn(move || {
            let stream = microphone(tx, Arc::default()).and_then(|stream| {
                stream.play()?;
                Ok(stream)
            });
            match stream {
                Ok(_input) => {
                    let _ = ready.send(Ok(()));
                    let _ = stop.recv();
                }
                Err(err) => {
                    let _ = ready.send(Err(err));
                }
            }
        })?;
    tokio::select! {
        result = started => result??,
        _ = jobs.recv() => return Ok(None),
    }
    events.unbounded_send(Event::Status("Listening for speech…".into()))?;
    let mut capture = SpeechCapture::new();
    let mut pcm = Vec::new();
    let mut speaking = false;
    let limit = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(limit);
    let began = Instant::now();
    let mut next_second = 0u64;
    let mut approved = false;
    let mut fallback_notice_sent = false;
    'capture: loop {
        let elapsed = began.elapsed().as_secs();
        if elapsed >= next_second {
            let label = if speaking { "Listening" } else { "Recording" };
            events.unbounded_send(Event::Status(format!("{label} · {elapsed} / 60 s")))?;
            next_second = elapsed + 1;
        }
        tokio::select! {
            _ = &mut limit => {
                for event in capture.flush(Instant::now()) {
                    if let SegmentEvent::Utterance(value) = event {
                        append_frames_pcm_16k(&mut pcm, &value.frames, value.sample_rate);
                    }
                }
                break 'capture;
            }
            job = jobs.recv() => match job {
                Some(Job::UseRecording) => {
                    approved = true;
                    for event in capture.flush(Instant::now()) {
                        if let SegmentEvent::Utterance(value) = event {
                            append_frames_pcm_16k(&mut pcm, &value.frames, value.sample_rate);
                        }
                    }
                    break 'capture;
                }
                _ => return Ok(None),
            },
            frame = frames.recv() => {
                let frame = frame.context("Microphone disconnected")?;
                let (segment_events, fallback_error) =
                    capture.push_frame(&frame, RATE, Instant::now());
                if let Some(error) = fallback_error
                    && !fallback_notice_sent
                {
                    fallback_notice_sent = true;
                    let _ = events.unbounded_send(Event::Status(format!(
                        "Speech detector unavailable; using energy fallback: {error}"
                    )));
                }
                for event in segment_events {
                    match event {
                        SegmentEvent::SpeechStarted { .. }
                        | SegmentEvent::SustainedSpeech { .. } => speaking = true,
                        SegmentEvent::Utterance(value) => {
                            append_frames_pcm_16k(&mut pcm, &value.frames, value.sample_rate);
                            speaking = false;
                            if !pcm.is_empty() {
                                approved = true;
                                break 'capture;
                            }
                        }
                        SegmentEvent::Discarded { .. } => speaking = false,
                    }
                }
                if pcm.len() >= 60 * 32_000 {
                    approved = true;
                    break 'capture;
                }
            }
        }
    }
    drop(shutdown);
    ensure!(!pcm.is_empty(), "No audio captured");
    if !approved {
        events.unbounded_send(Event::Status("Recording stopped at 60 s".into()))?;
        if !matches!(jobs.recv().await, Some(Job::UseRecording)) {
            return Ok(None);
        }
    }
    Ok(Some(wav_from_pcm_16k(&pcm)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_wave_format() {
        let mut pcm = Vec::new();
        append_pcm_16k(&mut pcm, &[1.; FRAME]);
        let bytes = wav_from_pcm_16k(&pcm);
        assert_eq!(bytes.len(), 44 + 640);
        assert_eq!(&bytes[24..28], &16000u32.to_le_bytes());
        assert_eq!(&bytes[40..44], &640u32.to_le_bytes());
        assert_eq!(&bytes[44..46], &i16::MAX.to_le_bytes());
    }

    #[test]
    fn fragmented_ogg_round_trip() -> Result<()> {
        let mut encoder = Outgoing::new()?;
        let mut decoder = Incoming::new()?;
        let (tx, mut rx) = mpsc::channel(4);
        for msg in [
            encoder.take(),
            encoder.encode(&[0.05; FRAME])?,
            encoder.encode(&[0.0; FRAME])?,
        ] {
            let Message::Binary(b) = msg else {
                unreachable!()
            };
            assert_eq!(b[0], 1);
            for chunk in b[1..].chunks(17) {
                decoder.push(chunk, Some(&tx))?;
            }
        }
        assert_eq!(rx.try_recv()?.len(), FRAME);
        assert_eq!(rx.try_recv()?.len(), FRAME);
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn muted_playback_still_decodes_codec_state() -> Result<()> {
        let mut encoder = Outgoing::new()?;
        let mut decoder = Incoming::new()?;
        let (tx, mut rx) = mpsc::channel(4);
        let h = encoder.take();
        let f1 = encoder.encode(&[0.05; FRAME])?;
        let f2 = encoder.encode(&[0.02; FRAME])?;
        let Message::Binary(hb) = h else {
            unreachable!()
        };
        let Message::Binary(b1) = f1 else {
            unreachable!()
        };
        let Message::Binary(b2) = f2 else {
            unreachable!()
        };
        decoder.push(&hb[1..], None)?;
        decoder.push(&b1[1..], None)?;
        assert!(rx.try_recv().is_err());
        decoder.push(&b2[1..], Some(&tx))?;
        assert_eq!(rx.try_recv()?.len(), FRAME);
        Ok(())
    }

    #[test]
    fn decode_pcm16_resamples_44100_to_24000() -> Result<()> {
        let samples: Vec<i16> = (0..441).map(|_| 16384).collect();
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let resampled = decode_pcm16_to_rate(&encoded, 44_100, 24_000)?;
        assert_eq!(resampled.len(), 240);
        assert!((resampled[0] - 0.5).abs() < 0.01);
        Ok(())
    }

    #[test]
    fn build_vllm_omni_session_update_includes_tools_and_instructions() {
        let session = json!({
            "tools": [
                {"type": "function", "name": "calculator", "parameters": {"type": "object"}}
            ]
        });
        let update = build_vllm_omni_session_update("Be concise.", &session);
        assert_eq!(update["type"], "session.update");
        assert_eq!(update["session"]["instructions"], "Be concise.");
        assert_eq!(update["session"]["tool_choice"], "auto");
        assert_eq!(update["session"]["tools"][0]["name"], "calculator");
    }

    #[test]
    fn parse_function_call_done_extracts_call_id_and_json_arguments() {
        let payload = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call_123",
            "name": "current_time",
            "arguments": "{\"timezone\":\"UTC\"}"
        });
        let parsed = parse_function_call_done(&payload).expect("parsed function call");
        assert_eq!(parsed.call_id, "call_123");
        assert_eq!(parsed.name, "current_time");
        assert_eq!(parsed.arguments_value["timezone"], "UTC");
    }
}
