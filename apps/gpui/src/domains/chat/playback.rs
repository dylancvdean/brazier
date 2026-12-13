use crate::{column, ember::*, row, workspace::video};
use anyhow::{Context as _, Result, bail, ensure};
use cpal::{
    FromSample, SampleFormat, SizedSample, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use gpui_kit::{
    component::slider::{Slider, SliderEvent, SliderState, SliderValue},
    prelude::*,
    *,
};
use std::{
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncReadExt as _,
    sync::{mpsc, oneshot},
};

const SIZE: (u32, u32) = (480, 270);
const FPS: u32 = 20;
const AUDIO_RATE: u32 = 48_000;

pub(super) struct Source {
    path: tempfile::TempPath,
    format: &'static str,
    duration: Option<f32>,
    video: Option<u32>,
    audio: bool,
    audio_offset: f32,
}

impl Source {
    pub(super) async fn probe(path: tempfile::TempPath, format: &'static str) -> Result<Self> {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::process::Command::new(video::executable("ffprobe"))
                .kill_on_drop(true)
                .args([
                    "-v",
                    "error",
                    "-max_streams",
                    "32",
                    "-protocol_whitelist",
                    "file",
                    "-f",
                    format,
                    "-show_entries",
                    "format=duration,start_time:stream=index,codec_type,start_time:stream_disposition=attached_pic,still_image",
                    "-of",
                    "json",
                    "-i",
                ])
                .arg(&path)
                .output(),
        )
        .await
        .context("Media inspection timed out")?
        .context(
            "Media playback requires FFmpeg and FFprobe. You can still save the attachment.",
        )?;
        ensure!(
            output.status.success(),
            "Could not open this media attachment."
        );
        let data: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let duration = data["format"]["duration"]
            .as_str()
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|value| value.is_finite() && *value > 0. && *value <= 86400.);
        let streams = data["streams"]
            .as_array()
            .context("Missing media streams")?;
        let video = streams.iter().find_map(|stream| {
            if stream["codec_type"] != "video"
                || stream["disposition"]["attached_pic"] == 1
                || stream["disposition"]["still_image"] == 1
            {
                return None;
            }
            u32::try_from(stream["index"].as_u64()?).ok()
        });
        let audio = streams.iter().find(|s| s["codec_type"] == "audio");
        let timestamp = |value: &serde_json::Value| {
            value
                .as_str()?
                .parse::<f32>()
                .ok()
                .filter(|time| time.is_finite())
        };
        let origin = timestamp(&data["format"]["start_time"]).unwrap_or_default();
        let audio_offset = audio
            .and_then(|stream| timestamp(&stream["start_time"]))
            .map_or(0., |time| (time - origin).clamp(0., 86400.));
        ensure!(
            video.is_some() || audio.is_some(),
            "No playable media streams"
        );
        Ok(Self {
            path,
            format,
            duration,
            video,
            audio: audio.is_some(),
            audio_offset,
        })
    }

    async fn video(
        &self,
        position: f32,
        start: Instant,
        still: bool,
        frames: mpsc::Sender<Arc<RenderImage>>,
    ) -> Result<()> {
        let (width, height) = SIZE;
        let filter = format!(
            "fps={FPS},scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1"
        );
        let mut decoder = video::decoder(&self.path, self.format, position);
        let stream = self.video.context("No playable video stream")?;
        decoder.args([
            "-map",
            &format!("0:{stream}"),
            "-an",
            "-vf",
            &filter,
            "-pix_fmt",
            "bgra",
        ]);
        if still {
            decoder.args(["-frames:v", "1"]);
        }
        let mut child = decoder
            .args(["-threads", "1", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Start video decoder")?;
        let mut pipe = child.stdout.take().context("Missing video output")?;
        let mut frame = 0;
        loop {
            let mut bytes = vec![0; (width * height * 4) as usize];
            match pipe.read_exact(&mut bytes).await {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.into()),
            }
            let pixels = image::RgbaImage::from_raw(width, height, bytes).unwrap();
            if !still {
                let offset = Duration::from_secs_f64(frame as f64 / f64::from(FPS));
                tokio::time::sleep_until((start + offset).into()).await;
            }
            let image = RenderImage::new([image::Frame::new(pixels)]);
            if frames.send(Arc::new(image)).await.is_err() {
                return Ok(());
            }
            frame += 1;
        }
        ensure!(
            child.wait().await?.success() && frame > 0,
            "Could not decode video."
        );
        Ok(())
    }

    fn audio_delay(&self, position: f32) -> Duration {
        Duration::from_secs_f32((self.audio_offset - position).max(0.))
    }

    async fn audio(&self, position: f32, start: Instant, volume: Arc<AtomicU32>) -> Result<()> {
        let start = start + self.audio_delay(position);
        let mut child = video::decoder(&self.path, self.format, position)
            .args([
                "-map", "0:a:0", "-vn", "-ac", "2", "-ar", "48000", "-f", "f32le", "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Start audio decoder")?;
        let mut pipe = child.stdout.take().context("Missing audio output")?;
        let (samples, receiver) = mpsc::channel(8);
        let (done, shutdown) = oneshot::channel::<()>();
        let (ready, opened) = oneshot::channel();
        std::thread::Builder::new()
            .name("chat-audio".into())
            .spawn(move || {
                let stream = audio_output(receiver, start, volume);
                match stream {
                    Ok(stream) => {
                        let _ = ready.send(Ok(()));
                        let _ = shutdown.blocking_recv();
                        drop(stream);
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })?;
        opened.await.context("Open speaker")??;
        let mut bytes = Vec::with_capacity(4096);
        let mut frames = 0;
        while pipe.read_buf(&mut bytes).await? != 0 {
            let aligned = bytes.len() - bytes.len() % 8;
            if aligned != 0 {
                frames += aligned / 8;
                let block: Vec<f32> = bytes[..aligned]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect();
                bytes.drain(..aligned);
                samples
                    .send(block)
                    .await
                    .context("Audio output disconnected")?;
            }
        }
        ensure!(child.wait().await?.success(), "Could not decode audio.");
        tokio::time::sleep_until(
            (start + Duration::from_secs_f64(frames as f64 / f64::from(AUDIO_RATE))).into(),
        )
        .await;
        drop(done);
        Ok(())
    }
}

fn audio_output(
    rx: mpsc::Receiver<Vec<f32>>,
    start: Instant,
    volume: Arc<AtomicU32>,
) -> Result<cpal::Stream> {
    let device = cpal::default_host()
        .default_output_device()
        .context("No speaker available")?;
    let config = device.default_output_config()?;
    let stream = match config.sample_format() {
        SampleFormat::F32 => output::<f32>(&device, config, rx, start, volume),
        SampleFormat::I16 => output::<i16>(&device, config, rx, start, volume),
        SampleFormat::U16 => output::<u16>(&device, config, rx, start, volume),
        SampleFormat::I32 => output::<i32>(&device, config, rx, start, volume),
        _ => bail!("Unsupported audio device format"),
    }?;
    stream.play()?;
    Ok(stream)
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    mut rx: mpsc::Receiver<Vec<f32>>,
    start: Instant,
    volume: Arc<AtomicU32>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels());
    let rate = config.sample_rate().0;
    let mut phase = rate;
    let mut block = Vec::<f32>::new().into_iter();
    let mut last = [0.; 2];
    Ok(device.build_output_stream(
        &config.into(),
        move |samples: &mut [T], _| {
            let volume = f32::from_bits(volume.load(Ordering::Relaxed));
            if Instant::now() < start {
                samples.fill(T::from_sample(0.));
                return;
            }
            for frame in samples.chunks_exact_mut(channels) {
                while phase >= rate {
                    phase -= rate;
                    let left = block.next().or_else(|| {
                        block = rx.try_recv().ok()?.into_iter();
                        block.next()
                    });
                    last = [left.unwrap_or_default(), block.next().unwrap_or_default()];
                }
                phase += AUDIO_RATE;
                let mono = (last[0] + last[1]) * 0.5 * volume;
                for (channel, sample) in frame.iter_mut().enumerate() {
                    *sample = T::from_sample(if channels >= 2 && channel < 2 {
                        last[channel] * volume
                    } else if channels == 1 {
                        mono
                    } else {
                        0.
                    });
                }
            }
        },
        |error| eprintln!("Chat audio output: {error}"),
        None,
    )?)
}

struct DecoderTask(tokio::task::JoinHandle<Result<()>>);

impl Drop for DecoderTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct Player {
    runtime: tokio::runtime::Handle,
    source: Arc<Source>,
    position: f32,
    playing_since: Option<Instant>,
    frame: Option<Arc<RenderImage>>,
    transport: Option<Task<()>>,
    seek: Entity<SliderState>,
    dragging: bool,
    finished: bool,
    volume: Entity<SliderState>,
    gain: Arc<AtomicU32>,
    error: Option<String>,
}

impl Player {
    pub(super) fn new(
        runtime: tokio::runtime::Handle,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let seek = cx.new(|_| {
            SliderState::new()
                .max(source.duration.unwrap_or(1.))
                .step(0.1)
        });
        let volume = cx.new(|_| SliderState::new().max(1.).step(0.05).default_value(1.));
        cx.subscribe_in(&seek, window, |player, _, event, window, cx| match event {
            SliderEvent::Change(_) => player.dragging = true,
            SliderEvent::Release(SliderValue::Single(position)) => {
                player.dragging = false;
                let Some(duration) = player.source.duration else {
                    return;
                };
                player.position = position.min(duration);
                player.run(player.playing_since.is_some(), window, cx);
            }
            _ => {}
        })
        .detach();
        cx.subscribe(&volume, |player, _, event, _| {
            if let SliderEvent::Change(SliderValue::Single(value)) = event {
                player.gain.store(value.to_bits(), Ordering::Relaxed);
            }
        })
        .detach();
        let mut player = Self {
            runtime,
            source: Arc::new(source),
            position: 0.,
            playing_since: None,
            frame: None,
            transport: None,
            seek,
            dragging: false,
            finished: false,
            volume,
            gain: Arc::new(AtomicU32::new(1f32.to_bits())),
            error: None,
        };
        player.run(true, window, cx);
        player
    }

    fn elapsed(&self) -> f32 {
        (self.position
            + self.playing_since.map_or(0., |start| {
                Instant::now()
                    .saturating_duration_since(start)
                    .as_secs_f32()
            }))
        .min(self.source.duration.unwrap_or(f32::INFINITY))
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.playing_since.is_some() {
            self.position = self.elapsed();
            self.playing_since = None;
            self.transport = None;
            self.update_seek(window, cx);
        } else {
            if self.finished
                || self
                    .source
                    .duration
                    .is_some_and(|duration| self.position >= duration)
            {
                self.position = 0.;
            }
            self.run(true, window, cx);
        }
    }

    fn update_seek(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dragging && self.source.duration.is_some() {
            self.seek
                .update(cx, |seek, cx| seek.set_value(self.elapsed(), window, cx));
        }
        cx.notify();
    }

    fn run(&mut self, play: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.transport = None;
        self.playing_since = None;
        self.finished = false;
        self.error = None;
        self.update_seek(window, cx);
        if (!play && self.source.video.is_none())
            || self
                .source
                .duration
                .is_some_and(|duration| self.position >= duration)
        {
            return;
        }
        let (frames, mut incoming) = mpsc::channel(1);
        let start = Instant::now() + Duration::from_millis(150);
        self.playing_since = play.then_some(start);
        let source = self.source.clone();
        let position = self.position;
        let volume = self.gain.clone();
        let mut task = DecoderTask(self.runtime.spawn(async move {
            tokio::try_join!(
                async {
                    if source.video.is_some() {
                        source.video(position, start, !play, frames).await?;
                    }
                    Ok::<_, anyhow::Error>(())
                },
                async {
                    if source.audio && play {
                        source.audio(position, start, volume).await?;
                    }
                    Ok(())
                },
            )?;
            Ok(())
        }));
        self.transport = Some(cx.spawn_in(window, async move |this, cx| {
            let mut interval = cx.background_executor().timer(Duration::from_millis(100));
            loop {
                use futures::FutureExt as _;
                let outcome = futures::select! {
                    outcome = (&mut task.0).fuse() => Some(outcome),
                    frame = async { match incoming.recv().await {
                        Some(frame) => frame,
                        None => std::future::pending().await,
                    } }.fuse() => {
                        show_frame(&this, cx, frame);
                        None
                    }
                    _ = (&mut interval).fuse() => {
                        let _ = this.update_in(cx, |player, window, cx| player.update_seek(window, cx));
                        interval = cx.background_executor().timer(Duration::from_millis(100));
                        None
                    }
                };
                if let Some(outcome) = outcome {
                    if let Ok(frame) = incoming.try_recv() {
                        show_frame(&this, cx, frame);
                    }
                    finish(&this, cx, play, outcome);
                    break;
                }
            }
        }));
    }
}

fn show_frame(player: &WeakEntity<Player>, cx: &mut AsyncWindowContext, frame: Arc<RenderImage>) {
    let _ = player.update_in(cx, |player, window, cx| {
        if let Some(old) = player.frame.replace(frame) {
            let _ = window.drop_image(old);
        }
        cx.notify();
    });
}

fn finish(
    player: &WeakEntity<Player>,
    cx: &mut AsyncWindowContext,
    play: bool,
    outcome: Result<Result<()>, tokio::task::JoinError>,
) {
    let _ = player.update_in(cx, |player, window, cx| {
        match outcome {
            Ok(Ok(())) if play => {
                player.finished = true;
                player.position = player.source.duration.unwrap_or_else(|| player.elapsed());
            }
            Ok(Ok(())) => {}
            error => {
                player.position = player.elapsed();
                player.error = error
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result)
                    .err()
                    .map(|error| format!("{error:#}"));
            }
        }
        player.playing_since = None;
        player.update_seek(window, cx);
    });
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.playing_since.is_some();
        column()
            .gap(px(space::SM))
            .when_some(self.frame.clone(), |body, frame| {
                body.child(
                    img(frame)
                        .w_full()
                        .max_h(px(SIZE.1 as f32))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .child(
                row()
                    .gap(px(space::SM))
                    .child(
                        control(
                            "media-toggle",
                            if playing { "Pause" } else { "Play" },
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|player, _, window, cx| player.toggle(window, cx))),
                    )
                    .when(self.source.duration.is_some(), |controls| {
                        controls.child(
                            Slider::new(&self.seek)
                                .accessibility_label("Playback position")
                                .flex_1(),
                        )
                    })
                    .child(caption(
                        self.source.duration.map_or_else(
                            || time_label(self.elapsed()),
                            |duration| {
                                format!("{} / {}", time_label(self.elapsed()), time_label(duration))
                            },
                        ),
                        cx,
                    )),
            )
            .when(self.source.audio, |body| {
                body.child(
                    row().gap(px(space::SM)).child(caption("Volume", cx)).child(
                        Slider::new(&self.volume)
                            .accessibility_label("Volume")
                            .w(px(space::LG * 5.)),
                    ),
                )
            })
            .when_some(self.error.clone(), |body, error| {
                body.child(caption(error, cx))
            })
    }
}

fn time_label(seconds: f32) -> String {
    let seconds = seconds as u32;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFprobe"]
    async fn audio_start_delay_is_relative_to_media_and_seek_position() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        let status = tokio::process::Command::new(video::executable("ffmpeg"))
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:duration=3",
                "-itsoffset",
                "1.5",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-c:v",
                "mpeg4",
                "-c:a",
                "alac",
                "-f",
                "mp4",
            ])
            .arg(&file)
            .status()
            .await?;
        ensure!(status.success(), "Creating delayed audio fixture");
        let source = Source::probe(file, "mov").await?;
        assert_eq!(source.audio_delay(0.), Duration::from_millis(1500));
        assert_eq!(source.audio_delay(1.), Duration::from_millis(500));
        assert_eq!(source.audio_delay(2.), Duration::ZERO);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFprobe"]
    async fn webm_without_container_duration_can_be_decoded() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new()?;
        let output = tokio::process::Command::new(video::executable("ffmpeg"))
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:duration=1",
                "-c:v",
                "libvpx",
                "-f",
                "webm",
                "pipe:1",
            ])
            .output()
            .await?;
        ensure!(output.status.success(), "Creating WebM fixture");
        std::io::Write::write_all(&mut file, &output.stdout)?;
        let source = Source::probe(file.into_temp_path(), "matroska").await?;
        assert!(source.duration.is_none());
        let (sender, mut receiver) = mpsc::channel(1);
        source.video(0., Instant::now(), true, sender).await?;
        assert!(receiver.recv().await.is_some());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFprobe"]
    async fn mp3_cover_art_is_not_a_video_stream() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        let status = tokio::process::Command::new(video::executable("ffmpeg"))
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32",
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:a",
                "libmp3lame",
                "-c:v",
                "mjpeg",
                "-threads:v",
                "1",
                "-frames:v",
                "1",
                "-disposition:v",
                "attached_pic",
                "-f",
                "mp3",
            ])
            .arg(&file)
            .status()
            .await?;
        ensure!(status.success(), "Creating MP3 cover art fixture");
        let source = Source::probe(file, "mp3").await?;
        assert!(source.audio && source.video.is_none());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFprobe"]
    async fn video_attachment_decodes_different_frames_after_seek() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        let status = tokio::process::Command::new(video::executable("ffmpeg"))
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:duration=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "mpeg4",
                "-f",
                "mp4",
            ])
            .arg(&file)
            .status()
            .await?;
        ensure!(status.success(), "Creating playback fixture");
        let source = Source::probe(file, "mov").await?;
        assert!(
            source.video.is_some()
                && source.audio
                && source.duration.is_some_and(|duration| duration >= 2.)
        );
        let frame_at = async |position| {
            let (sender, mut receiver) = mpsc::channel(1);
            source.video(position, Instant::now(), true, sender).await?;
            receiver.recv().await.context("Missing seek frame")
        };
        let first = frame_at(0.).await?;
        let later = frame_at(1.).await?;
        assert_ne!(first.as_bytes(0), later.as_bytes(0));

        let bad_file = tempfile::NamedTempFile::new()?.into_temp_path();
        assert!(Source::probe(bad_file, "mov").await.is_err());
        Ok(())
    }
}
