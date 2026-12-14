//! Full duplex Moshi transport with adaptive energy VAD, live mic/playback RMS
//! metering, separate playback silence/interrupt, and spoken Chat/Agent routing.
//! Keep device streams on their owning thread and bound both audio queues so a
//! slow host can't accumulate seconds of lag.
use crate::{
    daemon::{Daemon, checked},
    domains::voice::{
        requests::{
            TranscriptionMetric, decide_agent_approval, run_spoken_agent_turn,
            run_spoken_chat_turn, transcribe_wav,
        },
        routing::{self, VoiceTarget},
        types::{HearingState, LiveSessionConfig, VoiceEvent, VoiceJob, VoicePhase},
        vad::{
            AudioFrame, FRAME, LEADING_SILENCE_BYTES, RATE, TRAILING_SILENCE_BYTES, VadEvent,
            VoiceActivityDetector, append_pcm_16k, rms, wav_from_pcm_16k,
        },
    },
    session::{Event, Job, text},
};
use anyhow::{Context, Result, bail, ensure};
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
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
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

#[derive(Clone)]
struct PlaybackState {
    muted: Arc<AtomicBool>,
    interrupt: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
}

impl PlaybackState {
    fn new() -> Self {
        Self {
            muted: Arc::new(AtomicBool::new(false)),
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
            let silenced = state.muted.load(Ordering::Relaxed);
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
) -> Result<WebSocketStream<reqwest::Upgraded>> {
    ensure!(session["ws_url"] == path, "Unexpected voice stream path");
    let ticket = session["ws_protocol"]
        .as_str()
        .context("Missing session ticket")?;
    let key = generate_key();
    let response = api
        .request(Method::GET, path)
        .version(reqwest::Version::HTTP_11)
        .query(&[
            (
                "text_prompt",
                session["persona_text"].as_str().unwrap_or(prompt),
            ),
            (
                "voice_prompt",
                session["voice_prompt"].as_str().unwrap_or("NATF2.pt"),
            ),
        ])
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", &key)
        .header("sec-websocket-protocol", ticket)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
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

enum InternalEvent {
    Transcribed {
        result: Result<(String, TranscriptionMetric)>,
        heard_approval_id: Option<String>,
    },
    ChatFinished {
        conversation_id: String,
        messages: Vec<Value>,
        result: Result<()>,
    },
    AgentApproval(Option<Value>),
    ApprovalSubmitted {
        id: String,
        approve: bool,
        spoken: bool,
        result: Result<()>,
    },
    AgentFinished(Result<()>),
}

struct ActiveTask {
    cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
    abort: tokio::task::AbortHandle,
    chat_conversation: Option<String>,
    agent_run: Option<(String, String)>,
}

#[derive(Default)]
struct ApprovalSubmission(Option<String>);

impl ApprovalSubmission {
    fn begin(&mut self, id: &str) -> bool {
        if self.0.is_some() {
            return false;
        }
        self.0 = Some(id.to_owned());
        true
    }

    fn finish(&mut self, id: &str) -> bool {
        if self.0.as_deref() != Some(id) {
            return false;
        }
        self.0 = None;
        true
    }
}

#[cfg(test)]
#[test]
fn decision_submission_waits_for_its_matching_acknowledgement() {
    let mut submission = ApprovalSubmission::default();
    assert!(submission.begin("first"));
    assert!(!submission.begin("first"));
    assert!(!submission.begin("second"));
    assert!(!submission.finish("second"));
    assert!(!submission.begin("first"));
    assert!(submission.finish("first"));
    assert!(submission.begin("first"));
}

impl ActiveTask {
    fn cancel(mut self, api: &Daemon) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(chat_id) = self.chat_conversation.take() {
            let bg = api.background_client();
            tokio::spawn(async move {
                let _ = checked(bg.request(
                    Method::POST,
                    &format!("/api/v1/conversations/{chat_id}/turn/cancel"),
                ))
                .await;
            });
        }
        if let Some((session, run)) = self.agent_run.take() {
            let bg = api.background_client();
            tokio::spawn(async move {
                let _ = checked(bg.request(
                    Method::POST,
                    &format!("/api/v1/agent/sessions/{session}/runs/{run}/cancel"),
                ))
                .await;
            });
        }
        self.abort.abort();
    }
}

async fn talk(
    api: &Daemon,
    session: &Value,
    prompt: &str,
    path: &str,
    config: &mut LiveSessionConfig,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    let mut ws = tokio::time::timeout(Duration::from_secs(60), connect(api, session, prompt, path))
        .await??;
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

    let mute = Arc::new(AtomicBool::new(false));
    let playback_state = PlaybackState::new();
    let (mic, mut frames) = mpsc::channel(5);
    let (speaker, rx) = mpsc::channel(24);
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
    let _shutdown = shutdown;
    started.await??;

    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Live)));
    let _ = events.unbounded_send(Event::Status("Listening".into()));

    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel::<InternalEvent>();
    let mut vad = VoiceActivityDetector::new();
    let mut utterance_pcm: Option<Vec<u8>> = None;
    let mut utterance_approval_id: Option<String> = None;
    let mut pending_approval: Option<Value> = None;
    let mut submission = ApprovalSubmission::default();
    let submit_approval = |submission: &mut ApprovalSubmission,
                           approval: &Value,
                           (session_id, run_id): (String, String),
                           id: String,
                           approve: bool,
                           spoken: bool| {
        if !submission.begin(&id) {
            return false;
        }
        let bg = api.background_client();
        let location = approval["execution_location"].clone();
        let tx = internal_tx.clone();
        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalSubmitting(id.clone())));
        tokio::spawn(async move {
            let result =
                decide_agent_approval(&bg, &session_id, &run_id, &id, location, approve).await;
            let _ = tx.send(InternalEvent::ApprovalSubmitted {
                id,
                approve,
                spoken,
                result,
            });
        });
        true
    };
    let mut model_text = String::new();
    let mut asr_in_flight: Option<tokio::task::AbortHandle> = None;
    let mut active_task: Option<ActiveTask> = None;
    let mut last_level_emit = Instant::now();
    let mut last_output_active = Instant::now() - Duration::from_secs(10);

    let finish_utterance =
        |valid: bool,
         utterance_pcm: &mut Option<Vec<u8>>,
         utterance_approval_id: &mut Option<String>,
         asr_in_flight: &mut Option<tokio::task::AbortHandle>,
         config: &LiveSessionConfig,
         api: &Daemon,
         events: &UnboundedSender<Event>,
         internal_tx: &mpsc::UnboundedSender<InternalEvent>| {
            let Some(mut captured) = utterance_pcm.take() else {
                return;
            };
            let heard_approval_id = utterance_approval_id.take();
            if !valid || captured.len() <= LEADING_SILENCE_BYTES {
                let _ = events
                    .unbounded_send(Event::Voice(VoiceEvent::Hearing(HearingState::Listening)));
                return;
            }
            if asr_in_flight.is_some() {
                return;
            }
            captured.extend(std::iter::repeat_n(0u8, TRAILING_SILENCE_BYTES));
            let wav = wav_from_pcm_16k(&captured);
            let audio_ms = ((captured.len() / 2) * 1000 / 16_000) as u64;
            let bg = api.background_client();
            let pref = config.asr_preference;
            let avail = config.asr_available;
            let ev = events.clone();
            let tx = internal_tx.clone();
            let _ = events.unbounded_send(Event::Voice(VoiceEvent::Hearing(
                HearingState::Transcribing,
            )));
            let handle = tokio::spawn(async move {
                let result = transcribe_wav(&bg, wav, audio_ms, pref, avail, Some(&ev)).await;
                let _ = tx.send(InternalEvent::Transcribed {
                    result,
                    heard_approval_id,
                });
            });
            *asr_in_flight = Some(handle.abort_handle());
        };

    let result = loop {
        tokio::select! {
            biased;
            cmd = jobs.recv() => match cmd {
                Some(Job::Mute(m)) => {
                    mute.store(m, Ordering::Relaxed);
                    if m {
                        if let VadEvent::End { valid } = vad.finish() {
                            finish_utterance(
                                valid,
                                &mut utterance_pcm,
                                &mut utterance_approval_id,
                                &mut asr_in_flight,
                                config,
                                api,
                                events,
                                &internal_tx,
                            );
                        }
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Levels {
                            input: 0.0,
                            output: playback_state.level(),
                            noise_floor: vad.noise_floor(),
                            speaking: false,
                            playback_muted: playback_state.muted.load(Ordering::Relaxed),
                        }));
                    }
                }
                Some(Job::Voice(VoiceJob::StopSpeaking(stop))) => {
                    playback_state.muted.store(stop, Ordering::Relaxed);
                    if stop {
                        playback_state.interrupt_now();
                    }
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Levels {
                        input: 0.0,
                        output: playback_state.level(),
                        noise_floor: vad.noise_floor(),
                        speaking: vad.is_speaking(),
                        playback_muted: stop,
                    }));
                }
                Some(Job::Voice(VoiceJob::CancelTask)) => {
                    if let Some(task) = active_task.take() {
                        task.cancel(api);
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ChatWorking(false)));
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::AgentWorking(false)));
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalCancelled));
                        pending_approval = None;
                        submission = ApprovalSubmission::default();
                    }
                }
                Some(Job::Voice(VoiceJob::DecideApproval { id, approve })) => {
                    if let Some(approval) = pending_approval.as_ref()
                        && approval["id"].as_str() == Some(id.as_str())
                        && let Some(run) = active_task
                            .as_ref()
                            .and_then(|t| t.agent_run.clone())
                    {
                        submit_approval(&mut submission, approval, run, id, approve, false);
                    }
                }
                _ => break Ok(()),
            },
            internal = internal_rx.recv() => match internal {
                Some(InternalEvent::Transcribed { result, heard_approval_id }) => {
                    asr_in_flight = None;
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Hearing(HearingState::Listening)));
                    match result {
                        Ok((raw, metric)) => {
                            let _ = events.unbounded_send(Event::Voice(VoiceEvent::AsrMetric {
                                engine: metric.engine,
                                duration_ms: metric.duration_ms,
                                audio_ms: metric.audio_ms,
                                wait_ms: metric.wait_ms,
                            }));
                            let transcript = raw.trim().to_owned();
                            if transcript.is_empty() {
                                let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                    text: String::new(),
                                    route_status: "No speech recognized".into(),
                                }));
                                continue;
                            }
                            if routing::is_echo(&transcript, &model_text) {
                                let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                    text: transcript,
                                    route_status: "Playback echo ignored".into(),
                                }));
                                continue;
                            }
                            if config.target == VoiceTarget::Agent
                                && (heard_approval_id.is_some() || pending_approval.is_some())
                            {
                                if let Some(expected) = heard_approval_id.as_deref()
                                    && let Some(approval) = pending_approval.as_ref()
                                    && approval["id"].as_str() == Some(expected)
                                    && let Some(decision) = routing::approval_decision(&transcript)
                                    && let Some(run) = active_task.as_ref().and_then(|t| t.agent_run.clone())
                                {
                                    let submitted = submit_approval(&mut submission, approval, run, expected.to_owned(), decision, true);
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                        text: transcript,
                                        route_status: if submitted { "Submitting approval decision…" } else { "A decision is already being submitted" }.into(),
                                    }));
                                } else {
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                        text: transcript,
                                        route_status: "Approval still pending — say yes or no".into(),
                                    }));
                                }
                                continue;
                            }
                            if !config.routing.should_route(&transcript, active_task.is_some()) {
                                let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                    text: transcript,
                                    route_status: "Kept with PersonaPlex".into(),
                                }));
                                continue;
                            }
                            match config.target {
                                VoiceTarget::Neither => {}
                                VoiceTarget::Chat => {
                                    if active_task.is_some() {
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                            text: transcript,
                                            route_status: "Chat is already responding".into(),
                                        }));
                                    } else if config.chat_model.is_empty() {
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                            text: transcript,
                                            route_status: "Choose a chat model first".into(),
                                        }));
                                    } else {
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                            text: transcript.clone(),
                                            route_status: "Sent to Chat".into(),
                                        }));
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ChatWorking(true)));
                                        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
                                        let bg = api.background_client();
                                        let chat_id = config.conversation_id.clone();
                                        let model = config.chat_model.clone();
                                        let history = config.recent_messages.clone();
                                        let options = config.chat_options.clone();
                                        let ev = events.clone();
                                        let tx = internal_tx.clone();
                                        let handle = tokio::spawn(async move {
                                            let res = run_spoken_chat_turn(
                                                &bg, &ev, chat_id, model, transcript, history, options, cancel_rx,
                                            )
                                            .await;
                                            let (cid, msgs, outcome) = match res {
                                                Ok((cid, msgs)) => (cid, msgs, Ok(())),
                                                Err(err) => (String::new(), Vec::new(), Err(err)),
                                            };
                                            let _ = tx.send(InternalEvent::ChatFinished {
                                                conversation_id: cid,
                                                messages: msgs,
                                                result: outcome,
                                            });
                                        });
                                        let cancel_chat = (!config.conversation_id.is_empty()
                                            && !config.chat_options.private)
                                            .then(|| config.conversation_id.clone());
                                        active_task = Some(ActiveTask {
                                            cancel_tx: Some(cancel_tx),
                                            abort: handle.abort_handle(),
                                            chat_conversation: cancel_chat,
                                            agent_run: None,
                                        });
                                    }
                                }
                                VoiceTarget::Agent => {
                                    if active_task.is_some() {
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                            text: transcript,
                                            route_status: "Agent is already working".into(),
                                        }));
                                    } else if let Some(session_id) = config.agent_session_id.clone() {
                                        let run_id = uuid::Uuid::new_v4().to_string();
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                            text: transcript.clone(),
                                            route_status: "Sent to Agent".into(),
                                        }));
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::AgentWorking(true)));
                                        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
                                        let bg = api.background_client();
                                        let ev = events.clone();
                                        let tx = internal_tx.clone();
                                        let sid = session_id.clone();
                                        let rid = run_id.clone();
                                        let handle = tokio::spawn(async move {
                                            let res = run_spoken_agent_turn(
                                                &bg, &ev, &sid, &rid, &transcript, cancel_rx,
                                                |approval| {
                                                    let _ = tx.send(InternalEvent::AgentApproval(approval));
                                                },
                                            )
                                            .await;
                                            let _ = tx.send(InternalEvent::AgentFinished(res));
                                        });
                                        active_task = Some(ActiveTask {
                                            cancel_tx: Some(cancel_tx),
                                            abort: handle.abort_handle(),
                                            chat_conversation: None,
                                            agent_run: Some((session_id, run_id)),
                                        });
                                    } else {
                                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptFinal {
                                            text: transcript,
                                            route_status: "Bind an agent workspace before routing to Agent".into(),
                                        }));
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(format!(
                                "Transcription failed: {err:#}"
                            ))));
                        }
                    }
                }
                Some(InternalEvent::ChatFinished { conversation_id, messages, result }) => {
                    active_task = None;
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::ChatWorking(false)));
                    if !conversation_id.is_empty() {
                        config.conversation_id = conversation_id;
                    }
                    if !messages.is_empty() {
                        config.recent_messages = messages;
                    }
                    if let Err(err) = result {
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(format!("{err:#}"))));
                    }
                }
                Some(InternalEvent::AgentApproval(approval)) => {
                    match &approval {
                        Some(approval) => {
                            let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalRequired(approval.clone())));
                        }
                        None => {
                            let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalResolved));
                        }
                    }
                    pending_approval = approval;
                }
                Some(InternalEvent::ApprovalSubmitted { id, approve, spoken, result }) => {
                    if submission.finish(&id) {
                        if result.is_ok() && pending_approval.as_ref().is_some_and(|a| a["id"] == id) {
                            pending_approval = None;
                        }
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalSubmitted {
                            id, approve, spoken, error: result.err().map(|error| format!("{error:#}")),
                        }));
                    }
                }
                Some(InternalEvent::AgentFinished(result)) => {
                    active_task = None;
                    pending_approval = None;
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::AgentWorking(false)));
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalResolved));
                    if let Err(err) = result {
                        let _ = events.unbounded_send(Event::Voice(VoiceEvent::Notice(format!("{err:#}"))));
                    }
                }
                None => {}
            },
            input = frames.recv() => {
                let frame = input.context("Microphone disconnected")?;
                let is_muted = mute.load(Ordering::Relaxed);
                let msg = outgoing.encode(if is_muted { &[0.; FRAME] } else { &frame })?;
                ws.send(msg).await?;

                let out_level = playback_state.level();
                if out_level > 0.01 {
                    last_output_active = Instant::now();
                }
                let input_level = if is_muted { 0.0 } else { rms(&frame) };

                if !is_muted && config.routes_to_background() {
                    let playback_active = out_level > 0.01 || last_output_active.elapsed() < Duration::from_millis(180);
                    for ev in vad.push(frame, playback_active) {
                        match ev {
                            VadEvent::Start(preroll) => {
                                playback_state.interrupt_now();
                                if config.interrupt_cancels_agent
                                    && pending_approval.is_none()
                                    && let Some(task) = active_task.take()
                                {
                                    task.cancel(api);
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::ChatWorking(false)));
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::AgentWorking(false)));
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::ApprovalCancelled));
                                    pending_approval = None;
                                    submission = ApprovalSubmission::default();
                                }
                                if asr_in_flight.is_none() {
                                    let mut buf = vec![0u8; LEADING_SILENCE_BYTES];
                                    for pre in &preroll {
                                        append_pcm_16k(&mut buf, pre);
                                    }
                                    utterance_pcm = Some(buf);
                                    utterance_approval_id = pending_approval
                                        .as_ref()
                                        .and_then(|a| a["id"].as_str())
                                        .map(str::to_owned);
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Hearing(
                                        HearingState::Speaking,
                                    )));
                                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::TranscriptPartial(
                                        String::new(),
                                    )));
                                }
                            }
                            VadEvent::Frame(f) => {
                                if let Some(buf) = utterance_pcm.as_mut() {
                                    append_pcm_16k(buf, f.as_slice());
                                }
                            }
                            VadEvent::End { valid } => {
                                finish_utterance(
                                    valid,
                                    &mut utterance_pcm,
                                    &mut utterance_approval_id,
                                    &mut asr_in_flight,
                                    config,
                                    api,
                                    events,
                                    &internal_tx,
                                );
                            }
                        }
                    }
                }

                if last_level_emit.elapsed() >= Duration::from_millis(60) {
                    last_level_emit = Instant::now();
                    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Levels {
                        input: input_level,
                        output: out_level,
                        noise_floor: vad.noise_floor(),
                        speaking: vad.is_speaking(),
                        playback_muted: playback_state.muted.load(Ordering::Relaxed),
                    }));
                }
            }
            msg = ws.next() => match msg.context("Voice disconnected")?? {
                Message::Binary(b) => match b.first() {
                    Some(1) => {
                        let play = !playback_state.muted.load(Ordering::Relaxed)
                            && !vad.is_speaking()
                            && active_task.is_none();
                        incoming.push(&b[1..], play.then_some(&speaker))?;
                    }
                    Some(2) => {
                        let chunk = String::from_utf8_lossy(&b[1..]).into_owned();
                        model_text.push_str(&chunk);
                        if model_text.len() > 2_000 {
                            let cut = model_text.ceil_char_boundary(model_text.len() - 1_500);
                            model_text.drain(..cut);
                        }
                        events.unbounded_send(Event::VoiceText(chunk))?;
                    }
                    _ => {}
                },
                Message::Close(_) => break Ok(()),
                _ => {}
            }
        }
    };

    if let Some(handle) = asr_in_flight.take() {
        handle.abort();
    }
    if let Some(task) = active_task.take() {
        task.cancel(api);
    }
    result
}

pub async fn run(
    api: &Daemon,
    mut config: LiveSessionConfig,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Starting)));
    let prompt = routing::build_prompt(
        &config.persona,
        config.conversation_summary.as_deref(),
        &config.recent_messages,
        config.routes_to_background(),
    );
    let mut body = json!({});
    if !config.voice_model.is_empty() {
        body["model_id"] = json!(config.voice_model);
    }
    if !prompt.is_empty() {
        body["persona_text"] = json!(prompt);
    }
    if !config.speaker.is_empty() {
        body["voice_prompt_path"] = json!(config.speaker);
    }
    let base_path = "/api/v1/voice/sessions";
    let session = checked(api.request(Method::POST, base_path).json(&body))
        .await?
        .json::<Value>()
        .await?;
    let id = text(&session["id"]);
    uuid::Uuid::parse_str(&id)?;
    let path = format!("{base_path}/{id}");
    let stream_path = format!("{path}/stream");

    let result = talk(
        api,
        &session,
        &prompt,
        &stream_path,
        &mut config,
        events,
        jobs,
    )
    .await;
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Ending)));
    let cleanup = checked(
        api.request(Method::DELETE, &path)
            .timeout(Duration::from_secs(10)),
    )
    .await;
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::Phase(VoicePhase::Idle)));
    result?;
    cleanup?;
    Ok(())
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
    let mut pcm = Vec::new();
    let limit = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(limit);
    let mut seconds = 0;
    let mut approved = false;
    while pcm.len() < 60 * 32000 {
        if pcm.len() >= seconds * 32000 {
            events.unbounded_send(Event::Status(format!("Recording · {seconds} / 60 s")))?;
            seconds += 1;
        }
        tokio::select! {
            _ = &mut limit => break,
            job = jobs.recv() => match job {
                Some(Job::UseRecording) => {approved = true; break},
                _ => return Ok(None),
            },
            frame = frames.recv() => append_pcm_16k(&mut pcm, &frame.context("Microphone disconnected")?),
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
}
