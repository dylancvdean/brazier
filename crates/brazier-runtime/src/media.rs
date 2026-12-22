//! Media preparation for vision, speech recognition, and video.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::Context;
use base64::Engine as _;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{
    blob_store,
    types::{ModelCapabilities, OpenAiMessage},
    wav,
    whisper::{self, TranscribeContext, TranscribeRequest},
    whisperkit,
};

const MAX_VIDEO_FRAMES: usize = 8;
const FRAME_MAX_EDGE: u32 = 1024;

#[derive(Debug, Clone, Copy)]
pub struct PipelineFeatures {
    pub asr: bool,
    pub video_preprocess: bool,
}

pub fn detect_pipeline_features(
    data_dir: &Path,
    whisper_binary: Option<&str>,
    whisper_model: Option<&str>,
) -> PipelineFeatures {
    let binary = whisper::resolve_binary(data_dir, whisper_binary);
    let model = whisper::resolve_model_path(data_dir, whisper_model);
    let asr = match binary.as_deref() {
        // WhisperKit downloads CoreML models on demand — no local ggml required.
        Some(path) if whisperkit::is_whisperkit_binary(path) => true,
        Some(_) => model.is_some(),
        None => false,
    };
    PipelineFeatures {
        asr,
        video_preprocess: ffmpeg_available(),
    }
}

pub fn ffmpeg_available() -> bool {
    ffmpeg_binary().is_some() && ffprobe_binary().is_some()
}

/// ffmpeg, wherever it actually is.
///
/// Not `ffmpeg_command()`: a desktop application does not inherit the
/// shell's `PATH`, so a Homebrew or user-scoped install is invisible to the
/// process even though the user installed it exactly as told. The resolver
/// searches `PATH` first and the usual user-scoped locations after, and what it
/// finds is what gets run — detecting a binary the invocation cannot reach is
/// worse than not detecting it.
fn ffmpeg_binary() -> Option<PathBuf> {
    crate::toolchain_hints::resolve_command("ffmpeg")
}

fn ffprobe_binary() -> Option<PathBuf> {
    crate::toolchain_hints::resolve_command("ffprobe")
}

fn ffmpeg_command() -> Command {
    crate::runtime_process::command(ffmpeg_binary().unwrap_or_else(|| PathBuf::from("ffmpeg")))
}

fn ffprobe_command() -> Command {
    crate::runtime_process::command(ffprobe_binary().unwrap_or_else(|| PathBuf::from("ffprobe")))
}

pub fn ffmpeg_missing_message() -> &'static str {
    "`ffmpeg` and `ffprobe` are required for audio conversion and video frame sampling. Install ffmpeg (for example `brew install ffmpeg`) and restart Brazier."
}

pub fn asr_missing_message() -> &'static str {
    "Audio transcription requires an ASR runtime. On Apple Silicon build WhisperKit (Argmax) under Runtimes (or `brew install whisperkit-cli`); on other platforms build whisper.cpp and download a Whisper GGUF/ggml model from Discover."
}

#[derive(Clone)]
pub struct MediaContext<'a> {
    /// The model the messages are for, so a refusal can say what to change.
    pub model_id: &'a str,
    pub data_dir: &'a Path,
    pub model_caps: &'a ModelCapabilities,
    pub features: PipelineFeatures,
    pub whisper_binary: Option<PathBuf>,
    pub whisper_model: Option<PathBuf>,
    /// Preferred model id / WhisperKit variant (`base`, `whisperkit:tiny`, …).
    pub whisper_model_pref: Option<&'a str>,
    /// Decoding options configured for the ASR model in use.
    pub whisper_profile: Option<crate::model_settings::TranscriptionProfile>,
}

pub type ProgressFn = Box<dyn Fn(String, String) + Send + Sync>;

/// What stands in for earlier media the selected model cannot be given.
fn left_out_notice(kind: &str, name: &str) -> Value {
    json!({
        "type": "text",
        "text": format!("[Attached {kind} {name} is not shown: the selected model cannot read it.]")
    })
}

/// Why this model was not given a picture, and what would change that.
///
/// A local model lacks the files that let it see. A remote one may see
/// perfectly well: its server does not say, so the user has to.
fn vision_missing_message(model_id: &str, what: &str) -> String {
    if crate::remote::is_remote_model(model_id) {
        format!(
            "{what} need a model that can see, and Vision is off for this remote model. If its server accepts images, turn on Vision under Capabilities in this model's settings."
        )
    } else {
        format!(
            "Selected model does not support vision. {what} need a model with an mmproj projector (llama.cpp) or an mlx-vlm snapshot."
        )
    }
}

/// Rewrite `brazier_blob` parts into engine-ready OpenAI content parts.
///
/// Media in the message being answered must be readable by the selected model,
/// or the turn fails with the reason. Media in earlier messages that it cannot
/// read is left out with a note instead: the conversation keeps it, so a model
/// that can read it gets it again.
pub async fn prepare_messages(
    ctx: &MediaContext<'_>,
    messages: &mut [OpenAiMessage],
    progress: Option<ProgressFn>,
) -> anyhow::Result<()> {
    let emit = |phase: &str, message: &str| {
        if let Some(progress) = &progress {
            progress(phase.to_owned(), message.to_owned());
        }
    };

    let vision = ctx
        .model_caps
        .input_modalities
        .iter()
        .any(|modality| modality == "image");
    let latest_user = messages.iter().rposition(|message| message.role == "user");
    for (index, message) in messages.iter_mut().enumerate() {
        let earlier = latest_user.is_some_and(|latest| index < latest);
        let Value::Array(parts) = &message.content else {
            continue;
        };
        let mut next_parts = Vec::with_capacity(parts.len());
        for part in parts {
            let kind = part.get("type").and_then(Value::as_str);
            if kind == Some("image_url") && earlier && !vision {
                next_parts.push(left_out_notice("image", "from earlier"));
                continue;
            }
            if kind != Some("brazier_blob") {
                next_parts.push(part.clone());
                continue;
            }
            let blob = part
                .get("brazier_blob")
                .ok_or_else(|| anyhow::anyhow!("malformed brazier_blob part"))?;
            let sha256 = blob
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("brazier_blob missing sha256"))?;
            let mime = blob
                .get("mime_type")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream");
            let name = blob
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("attachment");

            if mime.starts_with("image/") {
                if earlier && !vision {
                    next_parts.push(left_out_notice("image", name));
                    continue;
                }
                anyhow::ensure!(vision, "{}", vision_missing_message(ctx.model_id, "Images"));
                emit("hydrate", &format!("Preparing image {name}…"));
                next_parts.push(image_part_from_blob(ctx.data_dir, sha256, mime).await?);
            } else if mime.starts_with("audio/") {
                let native = ctx
                    .model_caps
                    .audio_input
                    .as_deref()
                    .is_some_and(|mode| mode == "native");
                if native {
                    emit("hydrate", &format!("Preparing native audio for {name}…"));
                    next_parts
                        .push(native_audio_part_from_blob(ctx.data_dir, sha256, mime, name).await?);
                } else if ctx.features.asr {
                    emit("transcribe", &format!("Transcribing {name} via batch ASR…"));
                    let transcript = transcribe_blob(ctx, sha256, mime, name).await?;
                    next_parts.push(json!({
                        "type": "text",
                        "text": format!("[Transcript of {name}]\n{transcript}")
                    }));
                } else if earlier {
                    next_parts.push(left_out_notice("audio", name));
                } else {
                    anyhow::bail!(
                        "No audio-attachment path is available. Either select a native-audio chat model (audio_input=native), or enable batch ASR by building whisper.cpp and downloading a Whisper model. Realtime Voice is separate: it uses a vLLM-Omni or Fish MLX voice runtime and model."
                    );
                }
            } else if mime.starts_with("video/") {
                if earlier && !(ctx.features.video_preprocess && vision) {
                    next_parts.push(left_out_notice("video", name));
                    continue;
                }
                anyhow::ensure!(
                    ctx.features.video_preprocess,
                    "{}",
                    ffmpeg_missing_message()
                );
                anyhow::ensure!(
                    vision,
                    "{}",
                    vision_missing_message(ctx.model_id, "Video attachments")
                );
                emit("extract_frames", &format!("Sampling frames from {name}…"));
                let prepared = prepare_video(ctx, sha256, mime, name, progress.as_ref()).await?;
                next_parts.extend(prepared);
            } else if crate::documents::is_supported_document(mime, name) {
                // PDF / Office: tell the model the document exists and how long
                // it is, then let doc_read pull ranges on demand.
                emit("prepare_document", &format!("Preparing document {name}…"));
                let path = blob_store::blob_path(ctx.data_dir, sha256)?;
                let kind = crate::documents::kind_for_mime(mime, name);
                let pages = if kind == Some(crate::documents::DocumentKind::Pdf) {
                    crate::documents::ensure_poppler_available()?;
                    crate::documents::page_count(&path).await.unwrap_or(None)
                } else {
                    None
                };
                next_parts.push(crate::documents::attachment_notice(
                    name, mime, sha256, pages,
                ));
            } else if blob_store::is_document_mime(mime) {
                emit("read_document", &format!("Reading document {name}…"));
                next_parts.push(inline_text_document(ctx.data_dir, sha256, name).await?);
            } else {
                anyhow::bail!("unsupported attachment type `{mime}`");
            }
        }
        message.content = Value::Array(next_parts);
    }
    Ok(())
}

/// Inline a plain-text attachment, naming its length so the model knows how
/// much it is holding and whether the content was cut to the budget.
async fn inline_text_document(data_dir: &Path, sha256: &str, name: &str) -> anyhow::Result<Value> {
    let (bytes, _) = blob_store::read_blob(data_dir, sha256).await?;
    let text =
        String::from_utf8(bytes).with_context(|| format!("document `{name}` is not UTF-8 text"))?;
    let total_chars = text.chars().count();
    let total_lines = text.lines().count();
    let (body, truncated) = if text.len() <= crate::documents::MAX_INLINE_CHARS {
        (text, false)
    } else {
        let mut cut = crate::documents::MAX_INLINE_CHARS;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        (text[..cut].trim_end().to_owned(), true)
    };
    let mut header =
        format!("[Contents of {name} — {total_lines} lines, {total_chars} characters]");
    if truncated {
        header.push_str(" [truncated to fit the attachment budget]");
    }
    Ok(json!({
        "type": "text",
        "text": format!("{header}\n{body}")
    }))
}

/// Model-ready content parts for media a tool just produced.
///
/// Used to hand a generated picture back to a vision model so it can judge or
/// iterate on its own output. Video is sampled into frames, which is why it is
/// opt-in: one clip becomes several images.
pub async fn generated_media_parts(
    data_dir: &Path,
    sha256: &str,
    mime: &str,
) -> anyhow::Result<Vec<Value>> {
    if mime.starts_with("image/") {
        return Ok(vec![image_part_from_blob(data_dir, sha256, mime).await?]);
    }
    anyhow::ensure!(mime.starts_with("video/"), "unsupported generated media");
    anyhow::ensure!(ffmpeg_available(), "{}", ffmpeg_missing_message());
    let input = blob_to_temp_file(data_dir, sha256, extension_for_mime(mime)).await?;
    let duration = probe_duration_seconds(&input).await.unwrap_or(1.0).max(0.1);
    let frame_count = MAX_VIDEO_FRAMES.min(((duration / 2.0).ceil() as usize).max(1));
    let frame_dir = data_dir
        .join("tmp")
        .join("media")
        .join(format!("{sha256}-generated-frames"));
    let frames = sample_frames(&input, &frame_dir, frame_count, duration).await?;
    let mut parts = vec![json!({
        "type": "text",
        "text": format!(
            "[Generated video: {frame_count} sampled frames from a {duration:.1}s clip.]"
        )
    })];
    for path in frames {
        let bytes = tokio::fs::read(&path).await.context("read frame")?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        parts.push(json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/jpeg;base64,{encoded}") }
        }));
    }
    let _ = tokio::fs::remove_dir_all(&frame_dir).await;
    Ok(parts)
}

/// Run ffmpeg to sample evenly spaced frames, returning them in order.
async fn sample_frames(
    input: &Path,
    frame_dir: &Path,
    frame_count: usize,
    duration: f64,
) -> anyhow::Result<Vec<std::path::PathBuf>> {
    tokio::fs::create_dir_all(frame_dir)
        .await
        .context("create frame directory")?;
    let fps = frame_count as f64 / duration;
    let pattern = frame_dir.join("frame-%03d.jpg");
    let status = ffmpeg_command()
        .args([
            "-y",
            "-i",
            &input.display().to_string(),
            "-vf",
            &format!("fps={fps:.6},scale='min({FRAME_MAX_EDGE},iw)':-2"),
            "-frames:v",
            &frame_count.to_string(),
            "-q:v",
            "3",
            &pattern.display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .context("run ffmpeg for frame sampling")?;
    anyhow::ensure!(status.success(), "ffmpeg failed to sample video frames");
    let mut entries = tokio::fs::read_dir(frame_dir)
        .await
        .context("read sampled frames")?;
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// Extract every frame of a reference video into `frame_dir` at 24 fps.
///
/// MiniMax-H3's Ref2VA conditioning reads a reference video as a directory of
/// image frames sorted lexicographically and treats them as 24 fps, so the
/// source is resampled to that rate and written one frame per file. Returns
/// the number of frames written.
pub async fn extract_reference_video_frames(
    input: &Path,
    frame_dir: &Path,
) -> anyhow::Result<usize> {
    anyhow::ensure!(ffmpeg_available(), "{}", ffmpeg_missing_message());
    tokio::fs::create_dir_all(frame_dir)
        .await
        .context("create reference frame directory")?;
    let pattern = frame_dir.join("frame-%04d.jpg");
    let status = ffmpeg_command()
        .kill_on_drop(true)
        .args([
            "-y",
            "-i",
            &input.display().to_string(),
            "-vf",
            "fps=24",
            "-q:v",
            "3",
            &pattern.display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .context("run ffmpeg for reference video frame extraction")?;
    anyhow::ensure!(
        status.success(),
        "ffmpeg failed to extract reference video frames"
    );
    let mut entries = tokio::fs::read_dir(frame_dir)
        .await
        .context("read reference frame directory")?;
    let mut count = 0;
    while let Some(entry) = entries.next_entry().await? {
        if entry
            .path()
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
        {
            count += 1;
        }
    }
    Ok(count)
}

async fn image_part_from_blob(data_dir: &Path, sha256: &str, mime: &str) -> anyhow::Result<Value> {
    let (bytes, stored_mime) = blob_store::read_blob(data_dir, sha256).await?;
    let mime = if stored_mime.starts_with("image/") {
        stored_mime
    } else {
        mime.to_owned()
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({
        "type": "image_url",
        "image_url": {
            "url": format!("data:{mime};base64,{encoded}")
        }
    }))
}

/// OpenAI-style `input_audio` part for models with `audio_input: native`.
/// Keeps `brazier_sha256` so chat can fall back to batch ASR without re-uploading.
async fn native_audio_part_from_blob(
    data_dir: &Path,
    sha256: &str,
    mime: &str,
    name: &str,
) -> anyhow::Result<Value> {
    let input = blob_to_temp_file(data_dir, sha256, extension_for_mime(mime)).await?;
    let wav = ensure_wav(&input).await?;
    let bytes = tokio::fs::read(&wav)
        .await
        .context("read converted wav for native audio")?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let _ = tokio::fs::remove_file(&input).await;
    if wav != input {
        let _ = tokio::fs::remove_file(&wav).await;
    }
    Ok(json!({
        "type": "input_audio",
        "input_audio": {
            "data": encoded,
            "format": "wav"
        },
        "brazier_sha256": sha256,
        "brazier_name": name,
        "brazier_mime_type": mime
    }))
}

pub fn messages_contain_input_audio(messages: &[OpenAiMessage]) -> bool {
    messages.iter().any(|message| match &message.content {
        Value::Array(parts) => parts
            .iter()
            .any(|part| part.get("type").and_then(Value::as_str) == Some("input_audio")),
        _ => false,
    })
}

pub fn looks_like_audio_rejection(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("input_audio")
        || lower.contains("audio content")
        || lower.contains("unsupported content")
        || lower.contains("unknown content type")
        || lower.contains("modality")
        || lower.contains("multimodal")
        || (lower.contains("audio")
            && (lower.contains("not support")
                || lower.contains("unsupported")
                || lower.contains("invalid")
                || lower.contains("400")))
}

/// Replace native `input_audio` parts with Whisper transcripts when the chat
/// engine rejected audio. Requires batch ASR to be available.
pub async fn fallback_native_audio_to_asr(
    ctx: &MediaContext<'_>,
    messages: &mut [OpenAiMessage],
    progress: Option<&ProgressFn>,
) -> anyhow::Result<usize> {
    anyhow::ensure!(ctx.features.asr, "{}", asr_missing_message());
    let emit = |phase: &str, message: &str| {
        if let Some(progress) = progress {
            progress(phase.to_owned(), message.to_owned());
        }
    };
    let mut converted = 0_usize;
    for message in messages.iter_mut() {
        let Value::Array(parts) = &message.content else {
            continue;
        };
        let mut next_parts = Vec::with_capacity(parts.len());
        for part in parts {
            if part.get("type").and_then(Value::as_str) != Some("input_audio") {
                next_parts.push(part.clone());
                continue;
            }
            let sha256 = part
                .get("brazier_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "native audio part is missing brazier_sha256; cannot fall back to ASR"
                    )
                })?;
            let name = part
                .get("brazier_name")
                .and_then(Value::as_str)
                .unwrap_or("audio");
            let mime = part
                .get("brazier_mime_type")
                .and_then(Value::as_str)
                .unwrap_or("audio/wav");
            emit(
                "transcribe",
                &format!("Engine rejected native audio; transcribing {name}…"),
            );
            let transcript = transcribe_blob(ctx, sha256, mime, name).await?;
            next_parts.push(json!({
                "type": "text",
                "text": format!("[Transcript of {name} — native audio unsupported by engine]\n{transcript}")
            }));
            converted += 1;
        }
        message.content = Value::Array(next_parts);
    }
    Ok(converted)
}

/// Materialize a blob as a 16 kHz WAV temp file for ASR workers.
pub async fn materialize_wav_from_blob(
    data_dir: &Path,
    sha256: &str,
    mime: &str,
) -> anyhow::Result<PathBuf> {
    let input = blob_to_temp_file(data_dir, sha256, extension_for_mime(mime)).await?;
    ensure_wav(&input).await
}

async fn blob_to_temp_file(
    data_dir: &Path,
    sha256: &str,
    extension: &str,
) -> anyhow::Result<PathBuf> {
    let (bytes, _) = blob_store::read_blob(data_dir, sha256).await?;
    let dir = data_dir.join("tmp").join("media");
    tokio::fs::create_dir_all(&dir)
        .await
        .context("create media temp directory")?;
    let path = dir.join(format!("{sha256}.{extension}"));
    tokio::fs::write(&path, &bytes)
        .await
        .context("write media temp file")?;
    Ok(path)
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/wave" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        "audio/ogg" => "ogg",
        "audio/webm" => "webm",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        _ if mime.starts_with("audio/") => "audio",
        _ if mime.starts_with("video/") => "video",
        _ => "bin",
    }
}

/// Produce a file the ASR workers can read: 16 kHz mono 16-bit PCM.
///
/// A `.wav` extension used to be taken as proof the audio was already in that
/// shape. It is not — the voice capture graph runs at 24 kHz, and whisper.cpp
/// refuses anything but 16 kHz rather than resampling — so every spoken turn
/// sent to batch whisper failed while the same audio transcribed fine through
/// streaming ASR, whose Python worker resamples on load. WAVs are now inspected
/// and converted in process, which also means the microphone path needs no
/// system ffmpeg; ffmpeg still handles the containers this cannot read.
async fn ensure_wav(input: &Path) -> anyhow::Result<PathBuf> {
    if input
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        let bytes = tokio::fs::read(input)
            .await
            .with_context(|| format!("read {}", input.display()))?;
        match wav::to_whisper_wav(&bytes) {
            Ok(None) => return Ok(input.to_path_buf()),
            Ok(Some(converted)) => {
                let output = input.with_extension("16k.wav");
                tokio::fs::write(&output, &converted)
                    .await
                    .with_context(|| format!("write {}", output.display()))?;
                return Ok(output);
            }
            // A file named .wav that is not one, or an encoding this cannot
            // decode. ffmpeg is better at both, so fall through to it.
            Err(error) => {
                tracing::debug!("in-process WAV conversion declined ({error}); using ffmpeg");
            }
        }
    }
    anyhow::ensure!(ffmpeg_available(), "{}", ffmpeg_missing_message());
    let output = input.with_extension("16k.wav");
    let status = ffmpeg_command()
        .args([
            "-y",
            "-i",
            &input.display().to_string(),
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            &output.display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .context("run ffmpeg for audio conversion")?;
    anyhow::ensure!(status.success(), "ffmpeg failed to convert audio to WAV");
    Ok(output)
}

async fn transcribe_blob(
    ctx: &MediaContext<'_>,
    sha256: &str,
    mime: &str,
    name: &str,
) -> anyhow::Result<String> {
    let binary = ctx
        .whisper_binary
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("{}", asr_missing_message()))?;
    let input = blob_to_temp_file(ctx.data_dir, sha256, extension_for_mime(mime)).await?;
    // WhisperKit accepts mp3/m4a/flac/wav directly; only force WAV for whisper.cpp.
    let audio = if whisperkit::is_whisperkit_binary(binary) {
        input.clone()
    } else {
        ensure_wav(&input).await?
    };
    let dummy_model = PathBuf::from(".");
    let model = ctx
        .whisper_model
        .as_deref()
        .unwrap_or(dummy_model.as_path());
    if !whisperkit::is_whisperkit_binary(binary) {
        anyhow::ensure!(
            ctx.whisper_model
                .as_ref()
                .is_some_and(|path| path.is_file()),
            "{}",
            asr_missing_message()
        );
    }
    let text = whisper::transcribe_with_context(
        TranscribeRequest {
            binary,
            model,
            audio: &audio,
            profile: ctx.whisper_profile.as_ref(),
        },
        Some(TranscribeContext {
            data_dir: ctx.data_dir,
            model_pref: ctx.whisper_model_pref,
        }),
    )
    .await
    .with_context(|| format!("transcribe {name}"))?;
    let _ = tokio::fs::remove_file(&input).await;
    if audio != input {
        let _ = tokio::fs::remove_file(&audio).await;
    }
    Ok(text)
}

async fn prepare_video(
    ctx: &MediaContext<'_>,
    sha256: &str,
    mime: &str,
    name: &str,
    progress: Option<&ProgressFn>,
) -> anyhow::Result<Vec<Value>> {
    let emit = |phase: &str, message: &str| {
        if let Some(progress) = progress {
            progress(phase.to_owned(), message.to_owned());
        }
    };
    let input = blob_to_temp_file(ctx.data_dir, sha256, extension_for_mime(mime)).await?;
    let duration = probe_duration_seconds(&input).await.unwrap_or(1.0).max(0.1);
    let frame_count = MAX_VIDEO_FRAMES.min(((duration / 2.0).ceil() as usize).max(1));
    let frame_dir = ctx
        .data_dir
        .join("tmp")
        .join("media")
        .join(format!("{sha256}-frames"));
    tokio::fs::create_dir_all(&frame_dir)
        .await
        .context("create frame directory")?;

    let fps = frame_count as f64 / duration;
    let pattern = frame_dir.join("frame-%03d.jpg");
    let status = ffmpeg_command()
        .args([
            "-y",
            "-i",
            &input.display().to_string(),
            "-vf",
            &format!("fps={fps:.6},scale='min({FRAME_MAX_EDGE},iw)':-2"),
            "-frames:v",
            &frame_count.to_string(),
            "-q:v",
            "3",
            &pattern.display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .context("run ffmpeg for frame sampling")?;
    anyhow::ensure!(status.success(), "ffmpeg failed to sample video frames");

    let mut parts = Vec::new();
    parts.push(json!({
        "type": "text",
        "text": format!(
            "[Video attachment: {name}. Showing {frame_count} sampled frames from a {duration:.1}s clip.]"
        )
    }));

    let can_asr = ctx.features.asr
        && ctx.whisper_binary.is_some()
        && (ctx.whisper_model.is_some()
            || ctx
                .whisper_binary
                .as_deref()
                .is_some_and(whisperkit::is_whisperkit_binary));
    if can_asr {
        emit("transcribe", &format!("Transcribing audio from {name}…"));
        match extract_and_transcribe_audio(ctx, &input, name).await {
            Ok(transcript) if !transcript.trim().is_empty() => {
                parts.push(json!({
                    "type": "text",
                    "text": format!("[Audio transcript of {name}]\n{transcript}")
                }));
            }
            Ok(_) => {
                parts.push(json!({
                    "type": "text",
                    "text": format!("[No speech detected in audio track of {name}.]")
                }));
            }
            Err(error) => {
                parts.push(json!({
                    "type": "text",
                    "text": format!("[Could not transcribe audio from {name}: {error}]")
                }));
            }
        }
    } else {
        parts.push(json!({
            "type": "text",
            "text": "[Audio transcription skipped — no ASR runtime/model available.]"
        }));
    }

    let mut frames = tokio::fs::read_dir(&frame_dir)
        .await
        .context("read sampled frames")?;
    let mut frame_paths = Vec::new();
    while let Some(entry) = frames.next_entry().await? {
        let path = entry.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
        {
            frame_paths.push(path);
        }
    }
    frame_paths.sort();
    for path in frame_paths {
        let bytes = tokio::fs::read(&path).await.context("read frame")?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        parts.push(json!({
            "type": "image_url",
            "image_url": {
                "url": format!("data:image/jpeg;base64,{encoded}")
            }
        }));
        let _ = tokio::fs::remove_file(&path).await;
    }

    let _ = tokio::fs::remove_dir_all(&frame_dir).await;
    let _ = tokio::fs::remove_file(&input).await;
    Ok(parts)
}

async fn extract_and_transcribe_audio(
    ctx: &MediaContext<'_>,
    video: &Path,
    name: &str,
) -> anyhow::Result<String> {
    let audio = video.with_extension("track.wav");
    let status = ffmpeg_command()
        .args([
            "-y",
            "-i",
            &video.display().to_string(),
            "-vn",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            &audio.display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .context("extract audio track")?;
    if !status.success() || !audio.is_file() {
        anyhow::bail!("no audio track");
    }
    let binary = ctx
        .whisper_binary
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("{}", asr_missing_message()))?;
    let dummy_model = PathBuf::from(".");
    let model = ctx
        .whisper_model
        .as_deref()
        .unwrap_or(dummy_model.as_path());
    if !whisperkit::is_whisperkit_binary(binary) {
        anyhow::ensure!(
            ctx.whisper_model
                .as_ref()
                .is_some_and(|path| path.is_file()),
            "{}",
            asr_missing_message()
        );
    }
    let text = whisper::transcribe_with_context(
        TranscribeRequest {
            binary,
            model,
            audio: &audio,
            profile: ctx.whisper_profile.as_ref(),
        },
        Some(TranscribeContext {
            data_dir: ctx.data_dir,
            model_pref: ctx.whisper_model_pref,
        }),
    )
    .await
    .with_context(|| format!("transcribe audio from {name}"))?;
    let _ = tokio::fs::remove_file(&audio).await;
    Ok(text)
}

async fn probe_duration_seconds(path: &Path) -> anyhow::Result<f64> {
    let output = ffprobe_command()
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            &path.display().to_string(),
        ])
        .output()
        .await
        .context("run ffprobe")?;
    anyhow::ensure!(output.status.success(), "ffprobe failed");
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim().parse::<f64>().context("parse ffprobe duration")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ModelCapabilities;

    #[test]
    fn detects_audio_rejection_and_input_audio_parts() {
        assert!(looks_like_audio_rejection(
            "unsupported content type input_audio"
        ));
        assert!(looks_like_audio_rejection(
            "Model does not support audio modality"
        ));
        assert!(!looks_like_audio_rejection("context length exceeded"));
        let messages = vec![OpenAiMessage {
            role: "user".into(),
            content: json!([{
                "type": "input_audio",
                "input_audio": {"data": "AA", "format": "wav"},
                "brazier_sha256": "abc"
            }]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }];
        assert!(messages_contain_input_audio(&messages));
    }

    /// The microphone captures at 24 kHz and whisper.cpp reads only 16 kHz, so
    /// a spoken turn has to be converted on the way through — without ffmpeg,
    /// which the voice path should not depend on.
    #[tokio::test]
    async fn resamples_a_captured_utterance_for_batch_asr() {
        let dir = tempfile::tempdir().unwrap();
        let samples: Vec<f32> = (0..24_000)
            .map(|index| (index as f32 * 0.05).sin() * 0.4)
            .collect();
        let captured = wav::encode_mono_pcm16(&samples, 24_000);
        let stored = blob_store::store_bytes(dir.path(), &captured, "audio/wav", Some("turn.wav"))
            .await
            .unwrap();
        let path = materialize_wav_from_blob(dir.path(), &stored.sha256, "audio/wav")
            .await
            .unwrap();
        let converted = tokio::fs::read(&path).await.unwrap();
        let info = wav::inspect(&converted).expect("the converted file must be a WAV");
        assert!(
            info.is_whisper_ready(),
            "whisper.cpp refuses anything but 16 kHz mono PCM: {info:?}"
        );
        assert!((info.duration_seconds() - 1.0).abs() < 0.01);
    }

    #[tokio::test]
    async fn earlier_media_the_model_cannot_read_is_left_out_and_current_media_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let stored =
            blob_store::store_bytes(dir.path(), b"\x89PNG\r\n\x1a\nfake", "image/png", None)
                .await
                .unwrap();
        let caps = ModelCapabilities::default();
        let ctx = MediaContext {
            model_id: "gguf:acme/demo.gguf",
            data_dir: dir.path(),
            model_caps: &caps,
            features: PipelineFeatures {
                asr: false,
                video_preprocess: false,
            },
            whisper_binary: None,
            whisper_model: None,
            whisper_model_pref: None,
            whisper_profile: None,
        };
        let media = |mime: &str, name: &str| {
            json!({"type": "brazier_blob", "brazier_blob": {
                "sha256": stored.sha256, "mime_type": mime, "name": name
            }})
        };
        let message = |role: &str, content: Value| OpenAiMessage {
            role: role.into(),
            content,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        };
        let mut messages = vec![
            message(
                "user",
                json!([
                    {"type": "text", "text": "what is this?"},
                    media("image/png", "x.png"),
                    media("audio/wav", "a.wav"),
                    media("video/mp4", "v.mp4")
                ]),
            ),
            message("assistant", json!("a picture")),
            message("user", json!("and in one word?")),
        ];
        prepare_messages(&ctx, &mut messages, None).await.unwrap();
        let texts: Vec<&str> = messages[0]
            .content
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                assert_eq!(part["type"], "text");
                part["text"].as_str().unwrap()
            })
            .collect();
        assert_eq!(
            texts,
            [
                "what is this?",
                "[Attached image x.png is not shown: the selected model cannot read it.]",
                "[Attached audio a.wav is not shown: the selected model cannot read it.]",
                "[Attached video v.mp4 is not shown: the selected model cannot read it.]",
            ]
        );

        let mut current = vec![message("user", json!([media("image/png", "x.png")]))];
        let error = prepare_messages(&ctx, &mut current, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("does not support vision"));
    }

    #[tokio::test]
    async fn hydrates_image_blobs_to_data_urls() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"\x89PNG\r\n\x1a\nfake";
        let stored = blob_store::store_bytes(dir.path(), bytes, "image/png", Some("x.png"))
            .await
            .unwrap();
        let caps = ModelCapabilities {
            input_modalities: vec!["text".into(), "image".into()],
            output_modalities: vec!["text".into()],
            streaming: true,
            tools: false,
            reasoning: false,
            max_context_length: None,
            reasoning_modes: Vec::new(),
            harmony: false,
            audio_input: None,
            computer_use: false,
        };
        let ctx = MediaContext {
            model_id: "gguf:acme/demo.gguf",
            data_dir: dir.path(),
            model_caps: &caps,
            features: PipelineFeatures {
                asr: false,
                video_preprocess: false,
            },
            whisper_binary: None,
            whisper_model: None,
            whisper_model_pref: None,
            whisper_profile: None,
        };
        let mut messages = vec![OpenAiMessage {
            role: "user".into(),
            content: json!([
                {"type": "text", "text": "describe"},
                {"type": "brazier_blob", "brazier_blob": {
                    "sha256": stored.sha256,
                    "mime_type": "image/png",
                    "name": "x.png"
                }}
            ]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }];
        prepare_messages(&ctx, &mut messages, None).await.unwrap();
        let parts = messages[0].content.as_array().unwrap();
        assert_eq!(parts[1]["type"], "image_url");
        let url = parts[1]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
    }

    #[tokio::test]
    async fn earlier_inline_images_are_left_out_for_a_model_without_vision() {
        let dir = tempfile::tempdir().unwrap();
        for (modalities, expected) in [(vec!["text"], "text"), (vec!["text", "image"], "image_url")]
        {
            let caps = ModelCapabilities {
                input_modalities: modalities.into_iter().map(str::to_owned).collect(),
                output_modalities: vec!["text".into()],
                streaming: true,
                tools: true,
                reasoning: false,
                max_context_length: None,
                reasoning_modes: Vec::new(),
                harmony: false,
                audio_input: None,
                computer_use: false,
            };
            let ctx = MediaContext {
                model_id: "gguf:acme/demo.gguf",
                data_dir: dir.path(),
                model_caps: &caps,
                features: PipelineFeatures {
                    asr: false,
                    video_preprocess: false,
                },
                whisper_binary: None,
                whisper_model: None,
                whisper_model_pref: None,
                whisper_profile: None,
            };
            let message = |content: Value| OpenAiMessage {
                role: "user".into(),
                content,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            };
            let mut messages = vec![
                message(json!([
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}
                ])),
                message(json!("and now?")),
            ];
            prepare_messages(&ctx, &mut messages, None).await.unwrap();
            assert_eq!(messages[0].content[0]["type"], expected);
        }
    }

    #[tokio::test]
    async fn pdf_attachments_become_notices_with_length_hint() {
        let dir = tempfile::tempdir().unwrap();
        let stored =
            blob_store::store_bytes(dir.path(), b"%PDF-1.7", "application/pdf", Some("a.pdf"))
                .await
                .unwrap();
        let caps = ModelCapabilities {
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            streaming: true,
            tools: true,
            reasoning: false,
            max_context_length: None,
            reasoning_modes: Vec::new(),
            harmony: false,
            audio_input: None,
            computer_use: false,
        };
        let ctx = MediaContext {
            model_id: "gguf:acme/demo.gguf",
            data_dir: dir.path(),
            model_caps: &caps,
            features: PipelineFeatures {
                asr: false,
                video_preprocess: false,
            },
            whisper_binary: None,
            whisper_model: None,
            whisper_model_pref: None,
            whisper_profile: None,
        };
        let mut messages = vec![OpenAiMessage {
            role: "user".into(),
            content: json!([{
                "type": "brazier_blob",
                "brazier_blob": {
                    "sha256": stored.sha256,
                    "mime_type": "application/pdf",
                    "name": "a.pdf"
                }
            }]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }];
        match prepare_messages(&ctx, &mut messages, None).await {
            Ok(()) => {
                let text = messages[0].content[0]["text"].as_str().unwrap();
                assert!(text.contains("Attached PDF document"), "{text}");
                assert!(
                    text.contains(crate::documents::short_document_id(&stored.sha256)),
                    "{text}"
                );
                assert!(
                    !text.contains(&stored.sha256),
                    "full digest should not be shown: {text}"
                );
                assert!(text.contains("doc_read"), "{text}");
                assert!(!text.contains("[Contents of"), "{text}");
            }
            Err(error) => {
                let message = error.to_string();
                assert!(
                    crate::documents::poppler_missing_message().is_some(),
                    "unexpected PDF prepare failure: {message}"
                );
                assert!(message.contains("Poppler"), "{message}");
            }
        }
    }

    #[tokio::test]
    async fn plain_text_attachments_are_inlined_with_length() {
        let dir = tempfile::tempdir().unwrap();
        let body = "alpha\nbeta\ngamma\n";
        let stored =
            blob_store::store_bytes(dir.path(), body.as_bytes(), "text/plain", Some("n.txt"))
                .await
                .unwrap();
        let caps = ModelCapabilities {
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            streaming: true,
            tools: false,
            reasoning: false,
            max_context_length: None,
            reasoning_modes: Vec::new(),
            harmony: false,
            audio_input: None,
            computer_use: false,
        };
        let ctx = MediaContext {
            model_id: "gguf:acme/demo.gguf",
            data_dir: dir.path(),
            model_caps: &caps,
            features: PipelineFeatures {
                asr: false,
                video_preprocess: false,
            },
            whisper_binary: None,
            whisper_model: None,
            whisper_model_pref: None,
            whisper_profile: None,
        };
        let mut messages = vec![OpenAiMessage {
            role: "user".into(),
            content: json!([{
                "type": "brazier_blob",
                "brazier_blob": {
                    "sha256": stored.sha256,
                    "mime_type": "text/plain",
                    "name": "n.txt"
                }
            }]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }];
        prepare_messages(&ctx, &mut messages, None).await.unwrap();
        let text = messages[0].content[0]["text"].as_str().unwrap();
        assert!(text.contains("3 lines"), "{text}");
        assert!(text.contains("alpha"), "{text}");
    }

    #[tokio::test]
    async fn rejects_images_without_vision_capability() {
        let dir = tempfile::tempdir().unwrap();
        let stored = blob_store::store_bytes(dir.path(), b"img", "image/png", None)
            .await
            .unwrap();
        let caps = ModelCapabilities {
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            streaming: true,
            tools: false,
            reasoning: false,
            max_context_length: None,
            reasoning_modes: Vec::new(),
            harmony: false,
            audio_input: None,
            computer_use: false,
        };
        let ctx = MediaContext {
            model_id: "gguf:acme/demo.gguf",
            data_dir: dir.path(),
            model_caps: &caps,
            features: PipelineFeatures {
                asr: false,
                video_preprocess: false,
            },
            whisper_binary: None,
            whisper_model: None,
            whisper_model_pref: None,
            whisper_profile: None,
        };
        let mut messages = vec![OpenAiMessage {
            role: "user".into(),
            content: json!([{
                "type": "brazier_blob",
                "brazier_blob": {
                    "sha256": stored.sha256,
                    "mime_type": "image/png",
                    "name": "x.png"
                }
            }]),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }];
        let err = prepare_messages(&ctx, &mut messages, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("vision"));
    }
}
