//! Full duplex Moshi transport. Keep device streams on their owning thread
//! and bound both audio queues so a slow host can't accumulate seconds of lag.
use crate::{
    daemon::{Daemon, checked},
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
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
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

const RATE: u32 = 48000;
const FRAME: usize = 960;
type Audio = [f32; FRAME];
type Mic = Sender<Audio>;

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
) -> Result<Stream> {
    let channels = conf.channels() as usize;
    let rate = conf.sample_rate().0;
    let mut phase = 0;
    let mut current = Vec::new().into_iter();
    let mut sample = 0f32;
    Ok(dev.build_output_stream(
        &conf.into(),
        move |out: &mut [T], _| {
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
                frame.fill(T::from_sample(sample));
            }
        },
        |err| eprintln!("Speaker: {err}"),
        None,
    )?)
}

fn devices(tx: Mic, rx: Receiver<Vec<f32>>, mute: Arc<AtomicBool>) -> Result<(Stream, Stream)> {
    let host = cpal::default_host();
    let mic = host
        .default_input_device()
        .context("No microphone available")?;
    let speaker = host
        .default_output_device()
        .context("No speaker available")?;
    let input = mic.default_input_config()?;
    let output = speaker.default_output_config()?;
    macro_rules! stream {($func:ident,$dev:expr,$conf:expr,$($a:expr),+) => {
 match $conf.sample_format(){
 SampleFormat::F32=>$func::<f32>($dev,$conf,$($a),+),
 SampleFormat::I16=>$func::<i16>($dev,$conf,$($a),+),
 SampleFormat::U16=>$func::<u16>($dev,$conf,$($a),+),
 SampleFormat::I32=>$func::<i32>($dev,$conf,$($a),+),
 _=>bail!("Unsupported audio device format")
 }
 }}
    let input = stream!(capture, mic, input, tx, mute)?;
    let output = stream!(playback, speaker, output, rx)?;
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
    fn encode(&mut self, input: &Audio) -> Result<Message> {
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
    fn push(&mut self, bytes: &[u8], output: &Sender<Vec<f32>>) -> Result<()> {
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
                let _ = output.try_send(pcm);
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

async fn talk(
    api: &Daemon,
    session: &Value,
    prompt: &str,
    path: &str,
    events: &UnboundedSender<Event>,
    mute: Arc<AtomicBool>,
) -> Result<()> {
    let mut ws = tokio::time::timeout(Duration::from_secs(60), connect(api, session, prompt, path))
        .await??;
    let hello = tokio::time::timeout(Duration::from_secs(60), ws.next())
        .await?
        .context("Voice disconnected")??;
    ensure!(
        matches!(hello,Message::Binary(b) if b.first()==Some(&0)),
        "Expected Moshi handshake"
    );
    let mut outgoing = Outgoing::new()?;
    let mut incoming = Incoming::new()?;
    ws.send(outgoing.take()).await?;
    let (mic, mut frames) = mpsc::channel(5);
    let (speaker, rx) = mpsc::channel(24);
    let (shutdown, stop) = std::sync::mpsc::channel::<()>();
    let (ready, started) = tokio::sync::oneshot::channel();
    let muted = mute.clone();
    std::thread::Builder::new()
        .name("Brazier audio".into())
        .spawn(move || match devices(mic, rx, muted) {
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
    events.unbounded_send(Event::Status("Voice connected".into()))?;
    loop {
        tokio::select! {
        input=frames.recv()=>{
        let frame=input.context("Microphone disconnected")?;
        let msg=outgoing.encode(if mute.load(Ordering::Relaxed){&[0.;FRAME]}else{&frame})?;
        ws.send(msg).await?;
        }
        msg=ws.next()=>match msg.context("Voice disconnected")??{
        Message::Binary(b)=>match b.first(){
        Some(1)=>incoming.push(&b[1..],&speaker)?,
        Some(2)=>events.unbounded_send(Event::VoiceText(String::from_utf8_lossy(&b[1..]).into_owned()))?,
        _=>{}
        },
        Message::Close(_)=>return Ok(()),
        _=>{}
        }
        }
    }
}

pub async fn run(
    api: &Daemon,
    model: String,
    prompt: String,
    speaker: String,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    let mut body = json!({});
    if !model.is_empty() {
        body["model_id"] = json!(model)
    }
    if !prompt.is_empty() {
        body["persona_text"] = json!(prompt)
    }
    if !speaker.is_empty() {
        body["voice_prompt_path"] = json!(speaker)
    }
    let path = "/api/v1/voice/sessions";
    let session = checked(api.request(Method::POST, path).json(&body))
        .await?
        .json::<Value>()
        .await?;
    let id = text(&session["id"]);
    uuid::Uuid::parse_str(&id)?;
    let path = format!("{path}/{id}");
    let mute = Arc::new(AtomicBool::new(false));
    let result = {
        let stream_path = format!("{path}/stream");
        let live = talk(api, &session, &prompt, &stream_path, events, mute.clone());
        tokio::pin!(live);
        loop {
            tokio::select! {
            biased;
            cmd=jobs.recv()=>match cmd{
            Some(Job::Mute(b))=>mute.store(b,Ordering::Relaxed),
            _=>break Ok(())
            },
            r=&mut live=>break r,
            }
        }
    };
    let cleanup = checked(
        api.request(Method::DELETE, &path)
            .timeout(Duration::from_secs(10)),
    )
    .await;
    result?;
    cleanup?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
                decoder.push(chunk, &tx)?;
            }
        }
        assert_eq!(rx.try_recv()?.len(), FRAME);
        assert_eq!(rx.try_recv()?.len(), FRAME);
        assert!(rx.try_recv().is_err());
        Ok(())
    }
}
