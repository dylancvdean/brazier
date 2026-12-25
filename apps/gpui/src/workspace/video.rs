use crate::{
    Glyph, column,
    ember::{caption, control, icon_button, radius, slider, space},
    row,
};
use anyhow::{Context as _, Result, ensure};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use gpui_kit::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Render, RenderImage, StatefulInteractiveElement, Styled, StyledImage, Window,
    component::{
        Disableable,
        slider::{SliderEvent, SliderState, SliderValue},
    },
    div, img,
    prelude::FluentBuilder,
    px,
};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::{mpsc, watch},
};

const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;
const FPS: f64 = 24.;

/// A local video or downloaded media. Downloaded sources retain their temporary file.
#[derive(Clone)]
pub(crate) struct VideoSource {
    path: Arc<Path>,
    temporary: Option<Arc<tempfile::TempPath>>,
    demuxer: &'static str,
    audio_only: bool,
    allow_external: bool,
}

impl VideoSource {
    pub(crate) fn local(path: PathBuf) -> Result<Self> {
        let demuxer = demuxer(
            path.extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default(),
        )?;
        Ok(Self {
            path: path.into(),
            temporary: None,
            demuxer,
            audio_only: false,
            allow_external: true,
        })
    }

    pub(crate) fn downloaded(file: tempfile::TempPath) -> Result<Self> {
        let source = Self::local(file.to_path_buf())?;
        Ok(Self {
            temporary: Some(Arc::new(file)),
            ..source
        })
    }

    pub(crate) fn attachment(
        file: tempfile::TempPath,
        demuxer: &'static str,
        audio_only: bool,
    ) -> Self {
        Self {
            path: file.to_path_buf().into(),
            temporary: Some(Arc::new(file)),
            demuxer,
            audio_only,
            allow_external: false,
        }
    }

    fn path(&self) -> &Path {
        self.temporary.as_deref().map_or(&self.path, AsRef::as_ref)
    }
}

pub(crate) fn executable(name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let path = Path::new(dir).join(name);
        if path.is_file() {
            return path;
        }
    }
    name.into()
}

/// Availability of the external media binaries used for previews, probes and
/// playback. Generated video can always be saved, but playback needs these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VideoTools {
    pub ffmpeg: bool,
    pub ffprobe: bool,
    pub ffplay: bool,
}

impl VideoTools {
    pub(crate) fn preview_ready(self) -> bool {
        self.ffmpeg
    }

    pub(crate) fn external_ready(self) -> bool {
        self.ffplay
    }

    pub(crate) fn missing_message(self) -> Option<String> {
        let mut missing = Vec::new();
        if !self.ffmpeg {
            missing.push("FFmpeg");
        }
        if !self.ffprobe {
            missing.push("FFprobe");
        }
        if !self.ffplay {
            missing.push("FFplay");
        }
        if missing.is_empty() {
            return None;
        }
        let install = if cfg!(target_os = "macos") {
            "Install with Homebrew: brew install ffmpeg"
        } else if cfg!(target_os = "windows") {
            "Install FFmpeg from ffmpeg.org and add its bin folder to PATH"
        } else {
            "Install FFmpeg with your package manager, for example: sudo apt install ffmpeg"
        };
        Some(format!(
            "{} unavailable. {install}, then reopen or refresh Generate. You can still save the original video.",
            missing.join(", ")
        ))
    }

    pub(crate) fn preview_hint(self) -> Option<String> {
        if self.ffmpeg {
            None
        } else {
            Some(
                "Video previews need FFmpeg. Install it with Homebrew (brew install ffmpeg) or your package manager, then refresh Generate. You can still save or open the original externally."
                    .into(),
            )
        }
    }
}

fn path_has_binary(name: &str) -> bool {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return true;
            }
            #[cfg(target_os = "windows")]
            if dir.join(format!("{name}.exe")).is_file() {
                return true;
            }
        }
    }
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        if Path::new(dir).join(name).is_file() {
            return true;
        }
    }
    false
}

pub(crate) fn detect_tools() -> VideoTools {
    VideoTools {
        ffmpeg: path_has_binary("ffmpeg"),
        ffprobe: path_has_binary("ffprobe"),
        ffplay: path_has_binary("ffplay"),
    }
}

pub(crate) fn demuxer(ext: &str) -> Result<&'static str> {
    Ok(match ext {
        "mp4" => "mov",
        "webm" => "matroska",
        _ => anyhow::bail!("Unsupported video format"),
    })
}

fn command(name: &str) -> Command {
    let mut command = Command::new(executable(name));
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    command
}

async fn probe(source: &VideoSource) -> Result<(f64, bool)> {
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        command("ffprobe")
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-f",
                source.demuxer,
                "-show_entries",
                "format=duration:stream=codec_type",
                "-of",
                "json",
            ])
            .arg(source.path())
            .output(),
    )
    .await
    .context("Video probe timed out")?
    .context("Embedded playback requires FFmpeg and FFprobe")?;
    ensure!(output.status.success(), "Could not read the video");
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let duration = info["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.)
        .context("Video duration is unavailable")?;
    let streams = info["streams"].as_array().context("Video has no streams")?;
    let has_audio = streams.iter().any(|s| s["codec_type"] == "audio");
    if source.audio_only {
        ensure!(has_audio, "No audio track");
    } else {
        ensure!(
            streams.iter().any(|s| s["codec_type"] == "video"),
            "No video track"
        );
    }
    Ok((duration, has_audio))
}

fn decoder(source: &VideoSource, at: f64) -> Command {
    let mut cmd = command("ffmpeg");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        source.demuxer,
        "-threads",
        "2",
        "-max_pixels",
        "16777216",
        "-ss",
    ])
    .arg(format!("{at:.6}"))
    .arg("-i")
    .arg(source.path());
    cmd
}

/// The option that keeps source frames as they are. FFmpeg 5.1 renamed
/// `-vsync` to `-fps_mode`, and FFmpeg 9 no longer accepts the old name.
fn frame_timing_option() -> &'static str {
    static OPTION: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    OPTION.get_or_init(|| {
        let version = std::process::Command::new(executable("ffmpeg"))
            .arg("-version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        frame_timing_option_for(&version)
    })
}

fn frame_timing_option_for(version: &str) -> &'static str {
    let mut numbers = version
        .strip_prefix("ffmpeg version ")
        .unwrap_or_default()
        .trim_start_matches('n')
        .split(|c: char| !c.is_ascii_digit())
        .map(|part| part.parse::<u32>().ok());
    // Development builds have no release number and are newer than 5.1.
    match (numbers.next().flatten(), numbers.next().flatten()) {
        (Some(major), minor) if (major, minor.unwrap_or(0)) < (5, 1) => "-vsync",
        _ => "-fps_mode",
    }
}

fn frames(source: &VideoSource, at: f64, paced: bool) -> Result<tokio::process::Child> {
    let scale = "scale=960:540:force_original_aspect_ratio=decrease:force_divisible_by=2,pad=960:540:(ow-iw)/2:(oh-ih)/2";
    let filters = if paced {
        format!("fps={FPS},{scale}")
    } else {
        scale.to_owned()
    };
    Ok(decoder(source, at)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-filter_threads",
            "1",
            "-vf",
            &filters,
            frame_timing_option(),
            "passthrough",
            "-pix_fmt",
            "rgba",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .spawn()?)
}

pub(crate) fn ffplay(source: &VideoSource, at: f64) -> Command {
    let mut player = command("ffplay");
    player
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            source.demuxer,
            "-threads",
            "2",
            "-max_pixels",
            "16777216",
            "-seek_interval",
            "5",
            "-autoexit",
            "-ss",
        ])
        .arg(format!("{at:.6}"))
        .arg("-i")
        .arg(source.path())
        .stdout(Stdio::null());
    player
}

pub(crate) fn open_external(source: VideoSource) -> Result<()> {
    external(source, 0.)
}

fn external(source: VideoSource, at: f64) -> Result<()> {
    let mut child = ffplay(&source, at)
        .into_std()
        .spawn()
        .context("Install FFplay to open this video externally")?;
    std::thread::spawn(move || {
        let _ = child.wait();
        drop(source);
    });
    Ok(())
}

#[derive(Clone, Copy)]
struct Playback {
    at: f64,
    playing: bool,
    revision: u64,
}

#[derive(Clone, Copy)]
struct Volume {
    level: f32,
    muted: bool,
}

impl Volume {
    fn gain(self) -> f32 {
        if self.muted {
            0.
        } else {
            self.level.clamp(0., 1.)
        }
    }
}

enum Update {
    Ready(f64, bool),
    Frame(u64, f64, Vec<u8>),
    Position(u64, f64),
    End(u64),
    Error(String),
}

struct AudioClock {
    frames: AtomicU64,
    failed: AtomicBool,
    drained: AtomicBool,
    video_ready: AtomicBool,
    rate: u32,
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: &SupportedStreamConfig,
    channels: usize,
    gain: Arc<AtomicU32>,
    mut pcm: mpsc::Receiver<Vec<f32>>,
    clock: Arc<AudioClock>,
) -> Result<Stream> {
    let output_channels = usize::from(config.channels());
    let mut samples = Vec::new().into_iter();
    let mut started = false;
    let error_clock = clock.clone();
    Ok(device.build_output_stream(
        &config.config(),
        move |out: &mut [T], _| {
            if !clock.video_ready.load(Relaxed) {
                out.fill(T::from_sample(0.));
                return;
            }
            let gain = f32::from_bits(gain.load(Relaxed));
            for frame in out.chunks_exact_mut(output_channels) {
                let mut next = || {
                    samples.next().or_else(|| match pcm.try_recv() {
                        Ok(chunk) => {
                            samples = chunk.into_iter();
                            samples.next()
                        }
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            clock.drained.store(true, Relaxed);
                            None
                        }
                        Err(mpsc::error::TryRecvError::Empty) => None,
                    })
                };
                let left = next();
                let right = if channels == 2 { next() } else { left };
                started |= left.is_some();
                for (index, sample) in frame.iter_mut().enumerate() {
                    *sample = T::from_sample(match index {
                        0 => left.unwrap_or_default() * gain,
                        1 => right.unwrap_or_default() * gain,
                        _ => 0.,
                    });
                }
                if started {
                    clock.frames.fetch_add(1, Relaxed);
                }
            }
        },
        move |_| {
            error_clock.failed.store(true, Relaxed);
        },
        None,
    )?)
}

async fn audio(
    source: &VideoSource,
    at: f64,
    rate: u32,
    channels: usize,
    tx: mpsc::Sender<Vec<f32>>,
) -> Result<()> {
    let mut child = decoder(source, at)
        .args([
            "-vn",
            "-map",
            "0:a:0",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ar",
        ])
        .arg(rate.to_string())
        .arg("-ac")
        .arg(channels.to_string())
        .args(["-f", "f32le", "pipe:1"])
        .spawn()?;
    let mut pipe = child.stdout.take().context("Missing audio pipe")?;
    let mut bytes = vec![0; rate as usize / 100 * channels * 4];
    loop {
        let mut filled = 0;
        while filled < bytes.len() {
            let n = pipe.read(&mut bytes[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled > 0 {
            let samples = bytes[..filled]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect();
            if tx.send(samples).await.is_err() {
                return Ok(());
            }
        }
        if filled < bytes.len() {
            break;
        }
    }
    ensure!(child.wait().await?.success(), "Could not decode audio");
    Ok(())
}

async fn video(
    source: &VideoSource,
    request: Playback,
    duration: f64,
    updates: &mpsc::Sender<Update>,
    clock: Option<Arc<AudioClock>>,
) -> Result<()> {
    if request.at >= duration {
        return show_end_frame(source, request.revision, duration, updates).await;
    }
    let mut child = frames(source, request.at, true)?;
    let mut pipe = child.stdout.take().context("Missing video pipe")?;
    let mut frame = 0;
    let mut start = Instant::now();
    loop {
        let mut rgba = vec![0; (WIDTH * HEIGHT * 4) as usize];
        match tokio::time::timeout(Duration::from_secs(10), pipe.read_exact(&mut rgba))
            .await
            .context("Video decoder stalled")?
        {
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        }
        if frame == 0 {
            start = Instant::now();
            if let Some(clock) = &clock {
                clock.video_ready.store(true, Relaxed);
            }
        }
        let offset = f64::from(frame) / FPS;
        loop {
            let elapsed = if let Some(clock) = &clock {
                ensure!(!clock.failed.load(Relaxed), "Audio output stopped");
                let frames = clock.frames.load(Relaxed);
                if frames == 0 && start.elapsed() < Duration::from_secs(1) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    continue;
                }
                if frames > 0 {
                    frames as f64 / f64::from(clock.rate)
                } else {
                    start.elapsed().as_secs_f64()
                }
            } else {
                start.elapsed().as_secs_f64()
            };
            if elapsed + 0.005 >= offset {
                break;
            }
            tokio::time::sleep(Duration::from_secs_f64((offset - elapsed).min(0.01))).await;
        }
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        if updates
            .send(Update::Frame(
                request.revision,
                (request.at + offset).min(duration),
                rgba,
            ))
            .await
            .is_err()
            || !request.playing
        {
            return Ok(());
        }
        frame += 1;
    }
    ensure!(
        child.wait().await?.success(),
        "Could not decode video frames"
    );
    if frame == 0 {
        ensure!(request.at > 0., "Could not decode video frames");
        return show_end_frame(source, request.revision, duration, updates).await;
    }
    let _ = updates.send(Update::End(request.revision)).await;
    Ok(())
}

async fn show_end_frame(
    source: &VideoSource,
    revision: u64,
    duration: f64,
    updates: &mpsc::Sender<Update>,
) -> Result<()> {
    let mut lookback = 1.;
    loop {
        let start = (duration - lookback).max(0.);
        let mut child = frames(source, start, false)?;
        let mut pipe = child.stdout.take().context("Missing video pipe")?;
        let mut last = vec![0; (WIDTH * HEIGHT * 4) as usize];
        let mut next = last.clone();
        let mut found = false;
        loop {
            match tokio::time::timeout(Duration::from_secs(10), pipe.read_exact(&mut next))
                .await
                .context("Video decoder stalled")?
            {
                Ok(_) => {
                    std::mem::swap(&mut last, &mut next);
                    found = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.into()),
            }
        }
        ensure!(
            child.wait().await?.success(),
            "Could not decode video frames"
        );
        if found {
            for pixel in last.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            let _ = updates.send(Update::Frame(revision, duration, last)).await;
            let _ = updates.send(Update::End(revision)).await;
            return Ok(());
        }
        ensure!(start > 0., "Could not decode video frames");
        lookback *= 2.;
    }
}

async fn segment(
    source: &VideoSource,
    request: Playback,
    duration: f64,
    has_audio: bool,
    updates: &mpsc::Sender<Update>,
    gain: Arc<AtomicU32>,
) -> Result<()> {
    if !has_audio || !request.playing || request.at >= duration {
        if source.audio_only {
            if request.at >= duration {
                let _ = updates.send(Update::End(request.revision)).await;
            }
            return Ok(());
        }
        return video(source, request, duration, updates, None).await;
    }
    let Some(device) = cpal::default_host().default_output_device() else {
        if source.audio_only {
            anyhow::bail!("No audio output device");
        }
        return video(source, request, duration, updates, None).await;
    };
    let config = device.default_output_config()?;
    let rate = config.sample_rate().0;
    let channels = usize::from(config.channels()).min(2);
    let clock = Arc::new(AudioClock {
        frames: AtomicU64::new(0),
        failed: AtomicBool::new(false),
        drained: AtomicBool::new(false),
        video_ready: AtomicBool::new(source.audio_only),
        rate,
    });
    let (tx, rx) = mpsc::channel(12);
    let speaker = match config.sample_format() {
        SampleFormat::F32 => stream::<f32>(&device, &config, channels, gain, rx, clock.clone()),
        SampleFormat::I16 => stream::<i16>(&device, &config, channels, gain, rx, clock.clone()),
        SampleFormat::U16 => stream::<u16>(&device, &config, channels, gain, rx, clock.clone()),
        SampleFormat::I32 => stream::<i32>(&device, &config, channels, gain, rx, clock.clone()),
        _ => anyhow::bail!("Unsupported audio output format"),
    }?;
    speaker.play()?;
    let playback = audio(source, request.at, rate, channels, tx);
    if source.audio_only {
        tokio::pin!(playback);
        let mut decoded = false;
        loop {
            ensure!(!clock.failed.load(Relaxed), "Audio output stopped");
            let position = request.at + clock.frames.load(Relaxed) as f64 / f64::from(rate);
            if decoded && clock.drained.load(Relaxed) {
                let _ = updates.send(Update::End(request.revision)).await;
                return Ok(());
            }
            tokio::select! {
                result = &mut playback, if !decoded => {
                    result?;
                    decoded = true;
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    if updates.send(Update::Position(request.revision, position.min(duration))).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
    let video = video(source, request, duration, updates, Some(clock));
    tokio::pin!(video);
    tokio::select! {
        result = &mut video => result,
        result = playback => {
            result?;
            video.await
        }
    }
}

async fn playback(
    source: &VideoSource,
    mut requests: watch::Receiver<Playback>,
    updates: &mpsc::Sender<Update>,
    gain: Arc<AtomicU32>,
) -> Result<()> {
    let (duration, audio) = tokio::select! {
        result = probe(source) => result?,
        _ = updates.closed() => return Ok(()),
    };
    if updates.send(Update::Ready(duration, audio)).await.is_err() {
        return Ok(());
    }
    loop {
        let request = *requests.borrow_and_update();
        tokio::select! {
            result = segment(source, request, duration, audio, updates, gain.clone()) => {
                result?;
                if requests.changed().await.is_err() { return Ok(()); }
            }
            changed = requests.changed() => if changed.is_err() { return Ok(()); },
            _ = updates.closed() => return Ok(()),
        }
    }
}

/// A self-contained video view. Render the same entity in your fullscreen
/// surface when `is_fullscreen` is true, and drop it to stop playback.
pub(crate) struct VideoPlayer {
    source: VideoSource,
    request: watch::Sender<Playback>,
    position: f64,
    duration: f64,
    playing: bool,
    has_audio: bool,
    scrubbing: bool,
    fullscreen: bool,
    fullscreen_focus: gpui_kit::FocusHandle,
    owns_native_fullscreen: bool,
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
    external_error: Option<String>,
    seek: Entity<SliderState>,
    volume_slider: Entity<SliderState>,
    volume: Volume,
    gain: Arc<AtomicU32>,
    _listener: gpui_kit::Task<()>,
}

pub(crate) struct FullscreenChanged;

impl EventEmitter<FullscreenChanged> for VideoPlayer {}

impl VideoPlayer {
    pub(crate) fn new(source: VideoSource, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = Playback {
            at: 0.,
            playing: true,
            revision: 0,
        };
        let (request, requests) = watch::channel(initial);
        let (updates, mut incoming) = mpsc::channel(2);
        let gain = Arc::new(AtomicU32::new(1_f32.to_bits()));
        let (worker_source, worker_gain) = (source.clone(), gain.clone());
        std::thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|runtime| {
                    runtime.block_on(playback(&worker_source, requests, &updates, worker_gain))
                });
            if let Err(error) = result {
                let _ = updates.blocking_send(Update::Error(error.to_string()));
            }
        });

        let seek = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.1));
        let volume_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(1.)
                .step(0.05)
                .default_value(1.)
        });
        cx.subscribe_in(&seek, window, |player, _, event, _, cx| match event {
            SliderEvent::Change(_) => player.scrubbing = true,
            SliderEvent::Release(SliderValue::Single(at)) => {
                player.scrubbing = false;
                player.restart(f64::from(*at), player.playing);
                cx.notify();
            }
            _ => (),
        })
        .detach();
        cx.subscribe(&volume_slider, |player, _, event, cx| {
            if let SliderEvent::Change(SliderValue::Single(level))
            | SliderEvent::Release(SliderValue::Single(level)) = event
            {
                player.volume.level = *level;
                if *level > 0. {
                    player.volume.muted = false;
                }
                player.update_gain();
                cx.notify();
            }
        })
        .detach();
        cx.on_release_in(window, |player, window, _| {
            if let Some(frame) = player.frame.take() {
                let _ = window.drop_image(frame);
            }
            if player.owns_native_fullscreen && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        })
        .detach();
        let listener = cx.spawn_in(window, async move |player, cx| {
            while let Some(update) = incoming.recv().await {
                if cx
                    .update(|window, cx| {
                        player.update(cx, |player, cx| {
                            player.receive(update, window, cx);
                        })
                    })
                    .ok()
                    .and_then(Result::ok)
                    .is_none()
                {
                    break;
                }
            }
        });
        Self {
            source,
            request,
            position: 0.,
            duration: 0.,
            playing: true,
            has_audio: false,
            scrubbing: false,
            fullscreen: false,
            fullscreen_focus: cx.focus_handle(),
            owns_native_fullscreen: false,
            frame: None,
            error: None,
            external_error: None,
            seek,
            volume_slider,
            volume: Volume {
                level: 1.,
                muted: false,
            },
            gain,
            _listener: listener,
        }
    }

    pub(crate) fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub(crate) fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            self.fullscreen_focus.focus(window, cx);
        }
        if self.fullscreen && !window.is_fullscreen() {
            self.owns_native_fullscreen = true;
            window.toggle_fullscreen();
        } else if !self.fullscreen && self.owns_native_fullscreen {
            self.owns_native_fullscreen = false;
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        cx.emit(FullscreenChanged);
        cx.notify();
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if self.ready() {
            let at = if self.position >= self.duration {
                0.
            } else {
                self.position
            };
            self.restart(at, !self.playing);
            cx.notify();
        }
    }

    fn restart(&mut self, at: f64, playing: bool) {
        self.position = at.clamp(0., self.duration);
        self.playing = playing;
        self.request.send_modify(|request| {
            *request = Playback {
                at: self.position,
                playing,
                revision: request.revision.wrapping_add(1),
            };
        });
    }

    fn update_gain(&self) {
        self.gain.store(self.volume.gain().to_bits(), Relaxed);
    }

    fn external_result(&mut self, at: f64, result: Result<()>) {
        self.external_error = match result {
            Ok(()) => {
                if self.error.is_none() {
                    self.restart(at, false);
                }
                None
            }
            Err(error) => Some(error.to_string()),
        };
    }

    fn ready(&self) -> bool {
        self.duration > 0. && self.error.is_none()
    }

    fn receive(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::Ready(duration, has_audio) => {
                self.duration = duration;
                self.has_audio = has_audio;
                self.seek
                    .update(cx, |slider, cx| slider.set_max(duration as f32, window, cx));
            }
            Update::Frame(revision, at, pixels) if revision == self.request.borrow().revision => {
                let buffer = image::RgbaImage::from_raw(WIDTH, HEIGHT, pixels)
                    .expect("fixed-size video frame");
                let frame = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
                if let Some(old) = self.frame.replace(frame) {
                    let _ = window.drop_image(old);
                }
                self.update_position(at, window, cx);
            }
            Update::Position(revision, at) if revision == self.request.borrow().revision => {
                self.update_position(at, window, cx);
            }
            Update::End(revision) if revision == self.request.borrow().revision => {
                self.playing = false;
                self.position = self.duration;
                self.seek.update(cx, |slider, cx| {
                    slider.set_value(self.duration as f32, window, cx)
                });
            }
            Update::Error(error) => {
                self.playing = false;
                self.error = Some(error);
            }
            _ => return,
        }
        cx.notify();
    }

    fn update_position(&mut self, at: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.position = at;
        if !self.scrubbing {
            self.seek
                .update(cx, |slider, cx| slider.set_value(at as f32, window, cx));
        }
    }
}

fn timestamp(seconds: f64) -> String {
    let seconds = seconds as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl Render for VideoPlayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.ready();
        column()
            .w_full()
            .when(self.fullscreen, |layout| {
                layout
                    .size_full()
                    .min_h_0()
                    .p(px(space::MD))
                    .track_focus(&self.fullscreen_focus)
                    .on_key_down(cx.listener(
                        |player, event: &gpui_kit::KeyDownEvent, window, cx| {
                            match event.keystroke.key.as_str() {
                                "escape" => player.toggle_fullscreen(window, cx),
                                "space" => player.toggle_playback(cx),
                                _ => return,
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                        },
                    ))
            })
            .gap(px(space::SM))
            .when(!self.source.audio_only, |layout| {
                layout.child(
                    div()
                        .w_full()
                        .rounded(px(radius::GROUP))
                        .overflow_hidden()
                        .bg(gpui_kit::black())
                        .relative()
                        .id("video-surface")
                        .cursor_pointer()
                        .on_click(cx.listener(|player, _, _, cx| player.toggle_playback(cx)))
                        .when(self.fullscreen, |surface| surface.flex_1().min_h_0())
                        .when(!self.fullscreen, |surface| surface.h(px(300.)))
                        .when_some(self.frame.clone(), |surface, frame| {
                            surface.child(img(frame).size_full().object_fit(ObjectFit::Contain))
                        })
                        .child(
                            div().absolute().bottom_2().left_2().child(
                                icon_button(
                                    "video-play-pause",
                                    if self.playing {
                                        Glyph::Pause
                                    } else {
                                        Glyph::Play
                                    },
                                    if self.playing { "Pause" } else { "Play" },
                                )
                                .bg(gpui_kit::white())
                                .text_color(gpui_kit::black())
                                .rounded_full()
                                .disabled(!ready)
                                .on_click(cx.listener(
                                    |player, _, _, cx| {
                                        cx.stop_propagation();
                                        player.toggle_playback(cx);
                                    },
                                )),
                            ),
                        )
                        .child(
                            div().absolute().top_2().right_2().child(
                                icon_button(
                                    "video-fullscreen",
                                    if self.fullscreen {
                                        Glyph::Minimize
                                    } else {
                                        Glyph::Maximize
                                    },
                                    if self.fullscreen {
                                        "Exit fullscreen"
                                    } else {
                                        "Fullscreen"
                                    },
                                )
                                .bg(gpui_kit::white())
                                .text_color(gpui_kit::black())
                                .rounded_full()
                                .on_click(cx.listener(
                                    |player, _, window, cx| {
                                        cx.stop_propagation();
                                        player.toggle_fullscreen(window, cx);
                                    },
                                )),
                            ),
                        ),
                )
            })
            .when_some(self.error.as_ref(), |layout, error| {
                layout.child(caption(error.clone(), cx))
            })
            .when_some(self.external_error.as_ref(), |layout, error| {
                layout.child(caption(error.clone(), cx))
            })
            .when(self.duration == 0. && self.error.is_none(), |layout| {
                layout.child(caption("Preparing media…", cx))
            })
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .child(slider(&self.seek).disabled(!ready).w_full()),
            )
            .child(
                row()
                    .flex_none()
                    .flex_wrap()
                    .gap(px(space::SM))
                    .when(self.source.audio_only, |row| {
                        row.child(
                            control(
                                "video-play-pause",
                                if self.playing { "Pause" } else { "Play" },
                                true,
                                cx,
                            )
                            .disabled(!ready)
                            .on_click(cx.listener(|player, _, _, cx| player.toggle_playback(cx))),
                        )
                    })
                    .child(caption(
                        format!(
                            "{} / {}",
                            timestamp(self.position),
                            timestamp(self.duration)
                        ),
                        cx,
                    ))
                    .child(
                        control(
                            "video-mute",
                            if self.volume.muted { "Unmute" } else { "Mute" },
                            false,
                            cx,
                        )
                        .disabled(!self.has_audio || !ready)
                        .on_click(cx.listener(|player, _, _, cx| {
                            player.volume.muted = !player.volume.muted;
                            player.update_gain();
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(90.))
                            .child(slider(&self.volume_slider).disabled(!self.has_audio || !ready)),
                    )
                    .when(self.source.allow_external, |controls| {
                        controls.child(
                            control("video-external", "Open externally", false, cx).on_click(
                                cx.listener(|player, _, _, cx| {
                                    let at = if player.position >= player.duration {
                                        0.
                                    } else {
                                        player.position
                                    };
                                    player.external_result(at, external(player.source.clone(), at));
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_video_tools_report_actionable_guidance() {
        let none = VideoTools::default();
        assert!(none.missing_message().unwrap().contains("FFmpeg"));
        assert!(
            none.missing_message()
                .unwrap()
                .contains("brew install ffmpeg")
                || none.missing_message().unwrap().contains("package manager")
                || none.missing_message().unwrap().contains("ffmpeg.org")
        );
        let full = VideoTools {
            ffmpeg: true,
            ffprobe: true,
            ffplay: true,
        };
        assert!(full.missing_message().is_none());
        assert!(full.preview_hint().is_none());
        let no_probe = VideoTools {
            ffmpeg: true,
            ffprobe: false,
            ffplay: true,
        };
        assert!(no_probe.missing_message().unwrap().contains("FFprobe"));
    }

    #[gpui_kit::test]
    async fn failed_external_launch_keeps_embedded_controls_ready(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (_, player) = cx
            .update(|cx| {
                gpui_kit::init(cx);
                gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        VideoPlayer::new(VideoSource::local("test.mp4".into()).unwrap(), window, cx)
                    })
                })
            })
            .await
            .unwrap();
        cx.update(|cx| {
            player.update(cx, |player, _| {
                player.duration = 2.;
                player.external_result(1., Err(anyhow::anyhow!("FFplay is not installed")));
                assert!(player.ready());
                assert!(player.playing);
                assert_eq!(player.request.borrow().revision, 0);
                assert_eq!(
                    player.external_error.as_deref(),
                    Some("FFplay is not installed")
                );
            })
        });
    }

    #[test]
    fn mute_preserves_volume() {
        let mut volume = Volume {
            level: 0.4,
            muted: false,
        };
        assert_eq!(volume.gain(), 0.4);
        volume.muted = true;
        assert_eq!(volume.gain(), 0.);
        volume.muted = false;
        assert_eq!(volume.gain(), 0.4);
    }

    #[test]
    fn frame_timing_option_follows_the_ffmpeg_version() {
        for (version, option) in [
            ("ffmpeg version 4.4.2-0ubuntu0.22.04.1 Copyright", "-vsync"),
            ("ffmpeg version 5.0.1 Copyright", "-vsync"),
            ("ffmpeg version n5.1 Copyright", "-fps_mode"),
            ("ffmpeg version 9.1 Copyright", "-fps_mode"),
            ("ffmpeg version N-118000-gabcdef Copyright", "-fps_mode"),
            ("", "-fps_mode"),
        ] {
            assert_eq!(frame_timing_option_for(version), option, "{version}");
        }
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFprobe"]
    async fn chat_audio_does_not_require_a_video_track() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        let source = VideoSource::attachment(file, "wav", true);
        let status = command("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-f",
                "wav",
            ])
            .arg(source.path())
            .status()
            .await?;
        ensure!(status.success(), "Creating WAV sample");
        let (duration, has_audio) = probe(&source).await?;
        assert!((0.95..1.05).contains(&duration) && has_audio);
        assert!(!source.allow_external);
        let path = source.path().to_owned();
        drop(source);
        assert!(!path.exists());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg and FFprobe"]
    async fn probes_and_seeks_rgba_video_and_pcm_audio() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for ext in ["mp4", "webm"] {
            let path = dir.path().join(format!("sample.{ext}"));
            let status = command("ffmpeg")
                .args([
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
                ])
                .arg(&path)
                .status()
                .await?;
            ensure!(status.success(), "Creating {ext} sample");
            let source = VideoSource::local(path)?;
            let (duration, has_audio) = probe(&source).await?;
            assert!((1.95..2.1).contains(&duration));
            assert!(has_audio);
            let (tx, mut rx) = mpsc::channel(1);
            let request = Playback {
                at: 1.,
                playing: false,
                revision: 3,
            };
            video(&source, request, duration, &tx, None).await?;
            let Some(Update::Frame(3, at, rgba)) = rx.recv().await else {
                panic!("No sought frame");
            };
            assert_eq!(at, 1.);
            assert_eq!(rgba.len(), (WIDTH * HEIGHT * 4) as usize);
            assert!(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[0..3] != [0, 0, 0])
            );
            let (tx, mut rx) = mpsc::channel(1);
            let decode = audio(&source, 1., 48_000, 2, tx);
            tokio::pin!(decode);
            tokio::select! {
                samples = rx.recv() => assert!(samples.unwrap().iter().any(|sample| sample.abs() > 0.01)),
                result = &mut decode => panic!("No PCM samples: {result:?}"),
            }
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg"]
    async fn seek_past_last_frame_displays_the_last_source_frame() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("slow.mp4");
        ensure!(
            command("ffmpeg")
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=64x64:rate=16:duration=2"
                ])
                .arg(&path)
                .status()
                .await?
                .success(),
            "Creating 16 fps sample"
        );
        let source = VideoSource::local(path)?;
        let expected = decoder(&source, 0.)
            .args([
                "-vf",
                "select=eq(n\\,31),scale=540:540,pad=960:540:210:0",
                "-filter_threads",
                "1",
                "-pix_fmt",
                "bgra",
                "-threads",
                "1",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()
            .await?;
        ensure!(
            expected.status.success() && !expected.stdout.is_empty(),
            "Decoding reference frame"
        );
        let (tx, mut rx) = mpsc::channel(2);
        let request = Playback {
            at: 2. - 1. / FPS,
            playing: false,
            revision: 1,
        };
        video(&source, request, 2., &tx, None).await?;
        let Some(Update::Frame(1, 2., last)) = rx.recv().await else {
            panic!("Seeking to the tail did not display a frame");
        };
        assert_eq!(last, expected.stdout);
        assert!(matches!(rx.recv().await, Some(Update::End(1))));
        let request = Playback {
            at: 0.,
            revision: 2,
            ..request
        };
        video(&source, request, 2., &tx, None).await?;
        assert!(matches!(rx.recv().await, Some(Update::Frame(2, 0., _))));
        Ok(())
    }
}
