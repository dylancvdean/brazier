//! Voice domain daemon requests: capabilities/runtimes/settings loading,
//! realtime voice sessions, and dictation/WAV transcription.
use super::{
    config::{
        AsrAvailability, AsrPreference, VoiceConfig, load_persisted, resolve_asr_engine,
        resolve_asr_fallback,
    },
    types::VoiceAction,
};
use crate::{
    daemon::{Daemon, checked},
    session::{Event, Job, TranscriptTarget, text},
    workspace::{Action, Page, get},
};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use futures::{StreamExt, channel::mpsc::UnboundedSender};
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    if !matches!(page, Page::Voice) {
        return Ok(Value::Null);
    }
    let (caps, runtimes, settings) = tokio::join!(
        get(api, "/api/v1/capabilities"),
        get(api, "/api/v1/runtimes"),
        get(api, "/api/v1/runtime/settings"),
    );
    let mut payload = caps?;
    if let Value::Object(map) = &mut payload {
        if let Ok(v) = runtimes {
            map.insert("_voice_runtimes".into(), v);
        }
        if let Ok(v) = settings {
            map.insert("_voice_settings".into(), v);
        }
    }
    Ok(payload)
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    match action {
        Action::Voice(voice_action) => match voice_action {
            VoiceAction::Start(config) => crate::voice::run(api, *config, events, jobs)
                .await
                .map(|()| None),
            VoiceAction::ActivateRuntime(runtime_id) => {
                checked(
                    api.request(Method::POST, "/api/v1/runtimes/activate")
                        .json(&json!({"id": runtime_id})),
                )
                .await?;
                *notice = format!("Activated runtime {runtime_id}");
                Ok(Some(Page::Voice))
            }
            VoiceAction::SetHostVoiceSetting { key, value } => {
                ensure!(
                    matches!(key.as_str(), "whisper_model" | "streaming_asr_model"),
                    "That voice setting cannot be changed here."
                );
                let mut settings = get(api, "/api/v1/runtime/settings").await?;
                let Some(map) = settings.as_object_mut() else {
                    anyhow::bail!("The host returned invalid runtime settings.");
                };
                map.insert(key.clone(), value);
                checked(
                    api.request(Method::PUT, "/api/v1/runtime/settings")
                        .json(&settings),
                )
                .await?;
                *notice = match key.as_str() {
                    "whisper_model" => "Updated the Whisper transcription model.".into(),
                    "streaming_asr_model" => "Updated the streaming ASR model.".into(),
                    _ => "Updated voice setting.".into(),
                };
                Ok(Some(Page::Voice))
            }
        },
        Action::Dictate(target) => {
            if let Some(bytes) = crate::voice::dictate(events, jobs).await? {
                events.unbounded_send(Event::Status("Transcribing…".into()))?;
                let config = load_persisted(&api.preference_scope());
                let transcript = tokio::select! {
                    result = transcribe_wav(api, &bytes, &config, events) => result?,
                    _ = jobs.recv() => return Ok(None),
                };
                ensure!(!transcript.trim().is_empty(), "No speech was detected in that recording. Try again closer to the microphone.");
                events.unbounded_send(Event::Transcript(transcript, target))?;
            }
            Ok(None)
        }
        Action::Transcribe(file) => {
            events.unbounded_send(Event::Status("Transcribing…".into()))?;
            let meta = tokio::fs::metadata(&file)
                .await
                .with_context(|| format!("Could not read {}", file.display()))?;
            ensure!(
                meta.is_file() && meta.len() <= 32 * 1024 * 1024,
                "Choose a WAV recording under 32 MB."
            );
            let bytes = tokio::fs::read(&file)
                .await
                .with_context(|| format!("Could not read {}", file.display()))?;
            ensure!(
                bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
                "That attachment is not a WAV recording. Attach a PCM/WAV file and try again."
            );
            let config = load_persisted(&api.preference_scope());
            let transcript = transcribe_wav(api, &bytes, &config, events).await?;
            ensure!(!transcript.trim().is_empty(), "No speech was detected in that recording. Try again closer to the microphone.");
            events.unbounded_send(Event::Transcript(
                transcript,
                TranscriptTarget::Attachment(file),
            ))?;
            Ok(None)
        }
        _ => unreachable!(),
    }
}

async fn transcribe_wav(
    api: &Daemon,
    wav: &[u8],
    config: &VoiceConfig,
    events: &UnboundedSender<Event>,
) -> Result<String> {
    let caps = get(api, "/api/v1/capabilities").await.unwrap_or(Value::Null);
    let available = AsrAvailability::from_capabilities(&caps);
    ensure!(
        available.any(),
        "No transcription engine is installed. Install Whisper or Nemotron streaming in Runtimes / Recommended and try again."
    );
    transcribe_wav_with(api, wav, config.asr_preference, available, events).await
}

async fn transcribe_wav_with(
    api: &Daemon,
    wav: &[u8],
    preference: AsrPreference,
    available: AsrAvailability,
    events: &UnboundedSender<Event>,
) -> Result<String> {
    let primary = resolve_asr_engine(preference, available);
    if primary == Some("streaming-asr") && available.streaming {
        match transcribe_streaming_wav(api, wav, events).await {
            Ok(text) if !text.trim().is_empty() => return Ok(text),
            Ok(empty) => {
                let fallback = resolve_asr_fallback(preference, available, primary);
                if let Some(engine) = fallback
                    && let Ok(text) = request_transcription(api, wav, engine).await
                    && !text.trim().is_empty()
                {
                    return Ok(text);
                }
                return Ok(empty);
            }
            Err(primary_error) => {
                let fallback = resolve_asr_fallback(preference, available, primary);
                return match fallback {
                    Some(engine) => request_transcription(api, wav, engine).await,
                    None => Err(primary_error),
                };
            }
        }
    }

    let first = request_transcription(api, wav, primary).await;
    match first {
        Ok(text) if !text.trim().is_empty() => Ok(text),
        Ok(empty) => {
            let fallback = resolve_asr_fallback(preference, available, primary);
            if let Some(engine) = fallback {
                request_transcription(api, wav, engine)
                    .await
                    .or(Ok(empty))
            } else {
                Ok(empty)
            }
        }
        Err(primary_error) => {
            let fallback = resolve_asr_fallback(preference, available, primary);
            match fallback {
                Some(engine) => request_transcription(api, wav, engine)
                    .await
                    .or(Err(primary_error)),
                None => Err(primary_error),
            }
        }
    }
}

async fn request_transcription(
    api: &Daemon,
    wav: &[u8],
    engine: Option<&str>,
) -> Result<String> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(wav);
    let mut body = json!({
        "file_base64": encoded,
        "mime_type": "audio/wav",
        "stream": false
    });
    if let Some(engine) = engine {
        body["engine"] = json!(engine);
    }
    let transcript = checked(
        api.request(Method::POST, "/v1/audio/transcriptions")
            .timeout(Duration::from_secs(120))
            .json(&body),
    )
    .await?
    .json::<Value>()
    .await?;
    Ok(text(&transcript["text"]))
}

/// Events emitted by the daemon's streaming transcription SSE response.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum TranscriptionStreamEvent {
    Delta(String),
    Status(String),
    Done {
        text: String,
        engine: Option<String>,
        duration_ms: Option<u64>,
    },
}

/// POST a completed WAV to `/v1/audio/transcriptions` with `stream: true` and
/// forward `transcription.delta/status/done` events before returning the final
/// text. Dropping the returned future cancels the HTTP stream and its worker
/// request.
pub(crate) async fn stream_wav_transcription<F>(
    api: &Daemon,
    wav: &[u8],
    engine: Option<&str>,
    mut on_event: F,
) -> Result<String>
where
    F: FnMut(TranscriptionStreamEvent),
{
    let encoded = base64::engine::general_purpose::STANDARD.encode(wav);
    let response = checked(
        api.request(Method::POST, "/v1/audio/transcriptions")
            .timeout(Duration::from_secs(120))
            .header("accept", "text/event-stream")
            .json(&json!({
                "file_base64": encoded,
                "mime_type": "audio/wav",
                "stream": true,
                "engine": engine.unwrap_or("streaming-asr")
            })),
    )
    .await?;
    read_transcription_stream(response, &mut on_event).await
}

/// Read a streaming transcription response until its `transcription.done`
/// event. A stream that closes before it is an error, not a transcript: the
/// daemon ends the stream without an event when its worker fails, and the
/// partial text it sent so far is not what the person said.
async fn read_transcription_stream<F>(
    response: reqwest::Response,
    on_event: &mut F,
) -> Result<String>
where
    F: FnMut(TranscriptionStreamEvent),
{
    let mut stream = response.bytes_stream();
    // Decoded a whole line at a time: a chunk can end inside a character.
    let mut buffer = crate::session::StreamLines::default();
    let mut done_text: Option<String> = None;
    let mut current_event: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("Streaming transcription interrupted")?;
        buffer.push(&chunk);
        while let Some(line) = buffer.next_line() {
            if line.is_empty() {
                current_event = None;
                continue;
            }
            if let Some(event_name) = line.strip_prefix("event:") {
                current_event = Some(event_name.trim().to_owned());
                continue;
            }
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let Ok(payload) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if current_event.as_deref() == Some("error")
                || payload["type"].as_str() == Some("error")
                || payload.get("error").is_some_and(|e| !e.is_null())
            {
                let message = payload["error"]["message"]
                    .as_str()
                    .or_else(|| payload["error"].as_str())
                    .or_else(|| payload["message"].as_str())
                    .unwrap_or("Streaming transcription failed");
                anyhow::bail!("{message}");
            }
            match payload["type"].as_str() {
                Some("transcription.delta") => {
                    if let Some(delta) = payload["text"].as_str()
                        && !delta.is_empty()
                    {
                        on_event(TranscriptionStreamEvent::Delta(delta.to_owned()));
                    }
                }
                Some("transcription.status") => {
                    if let Some(message) = payload["message"].as_str()
                        && !message.is_empty()
                    {
                        on_event(TranscriptionStreamEvent::Status(message.to_owned()));
                    }
                }
                Some("transcription.done") => {
                    let done = text(&payload["text"]);
                    on_event(TranscriptionStreamEvent::Done {
                        text: done.clone(),
                        engine: payload["engine"].as_str().map(str::to_owned),
                        duration_ms: payload["duration_ms"].as_u64(),
                    });
                    done_text = Some(done);
                }
                _ => {}
            }
        }
    }
    done_text.context("The transcription stopped before it finished. Try again.")
}

/// Stream a finalized dictation clip through the resident Nemotron worker and
/// surface decoder deltas as transient status text until the final transcript
/// arrives.
async fn transcribe_streaming_wav(
    api: &Daemon,
    wav: &[u8],
    events: &UnboundedSender<Event>,
) -> Result<String> {
    let mut partial = String::new();
    stream_wav_transcription(api, wav, Some("streaming-asr"), |event| match event {
        TranscriptionStreamEvent::Delta(delta) => {
            partial.push_str(&delta);
            let preview: String = partial.chars().rev().take(160).collect::<String>();
            let preview: String = preview.chars().rev().collect();
            let _ = events.unbounded_send(Event::Status(format!(
                "Transcribing… {}",
                preview.trim()
            )));
        }
        TranscriptionStreamEvent::Status(message) => {
            let _ = events.unbounded_send(Event::Status(message));
        }
        TranscriptionStreamEvent::Done { .. } => {}
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// Serve one SSE response, written in the given pieces with a pause
    /// between them so each arrives as its own chunk.
    async fn serve(parts: Vec<Vec<u8>>) -> anyhow::Result<reqwest::Response> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await?;
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            while socket.read_line(&mut line).await? != 0 && line != "\r\n" {
                line.clear();
            }
            let socket = socket.get_mut();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                .await?;
            for part in parts {
                socket.write_all(&part).await?;
                socket.flush().await?;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            anyhow::Ok(())
        });
        Ok(reqwest::get(url).await?)
    }

    #[tokio::test]
    async fn a_stream_that_ends_before_done_is_an_error() -> anyhow::Result<()> {
        let response = serve(vec![
            b"event: transcription.delta\ndata: {\"type\":\"transcription.delta\",\"text\":\"hel\"}\n\n"
                .to_vec(),
        ])
        .await?;
        let mut deltas = Vec::new();
        let result = read_transcription_stream(response, &mut |event| {
            if let TranscriptionStreamEvent::Delta(text) = event {
                deltas.push(text);
            }
        })
        .await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(deltas, ["hel"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_character_split_between_chunks_is_kept() -> anyhow::Result<()> {
        let response = serve(vec![
            b"event: transcription.done\ndata: {\"type\":\"transcription.done\",\"text\":\"caf\xC3".to_vec(),
            b"\xA9\"}\n\n".to_vec(),
        ])
        .await?;
        let text = read_transcription_stream(response, &mut |_| {}).await?;
        assert_eq!(text, "caf\u{e9}");
        Ok(())
    }
}
