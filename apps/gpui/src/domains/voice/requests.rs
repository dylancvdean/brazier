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
    workspace::{Action, Page, get, post, segment},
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
    let (caps, runtimes, settings, agents) = tokio::join!(
        get(api, "/api/v1/capabilities"),
        get(api, "/api/v1/runtimes"),
        get(api, "/api/v1/runtime/settings"),
        api.list("/api/v1/agent/sessions"),
    );
    let mut payload = caps?;
    if let Value::Object(map) = &mut payload {
        if let Ok(v) = runtimes {
            map.insert("_voice_runtimes".into(), v);
        }
        if let Ok(v) = settings {
            map.insert("_voice_settings".into(), v);
        }
        if let Ok(v) = agents {
            map.insert("_voice_agent_sessions".into(), json!(v));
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
            VoiceAction::AcceptLicense {
                license_id,
                version,
            } => {
                checked(
                    api.request(Method::POST, "/api/v1/voice/license-consent")
                        .json(&json!({"license_id": license_id, "version": version})),
                )
                .await?;
                *notice = "Accepted Fish Audio model licenses".into();
                Ok(Some(Page::Recommendations))
            }
        },
        Action::Dictate(target) => {
            if let Some(bytes) = crate::voice::dictate(events, jobs).await? {
                events.unbounded_send(Event::Status("Transcribing…".into()))?;
                let config = load_persisted(&api.preference_scope());
                let transcript = transcribe_wav(api, &bytes, &config, events).await?;
                ensure!(!transcript.trim().is_empty(), "No speech detected");
                events.unbounded_send(Event::Transcript(transcript, target))?;
            }
            Ok(None)
        }
        Action::Transcribe(file) => {
            let meta = tokio::fs::metadata(&file).await?;
            ensure!(
                meta.is_file() && meta.len() <= 32 * 1024 * 1024,
                "Choose a WAV under 32 MB"
            );
            let bytes = tokio::fs::read(&file).await?;
            ensure!(
                bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
                "Expected WAV audio"
            );
            let config = load_persisted(&api.preference_scope());
            let transcript = transcribe_wav(api, &bytes, &config, events).await?;
            ensure!(!transcript.trim().is_empty(), "No speech detected");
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
                    && let Ok(text) = request_transcription(api, wav, Some(engine)).await
                    && !text.trim().is_empty()
                {
                    return Ok(text);
                }
                return Ok(empty);
            }
            Err(primary_error) => {
                let fallback = resolve_asr_fallback(preference, available, primary);
                return match fallback {
                    Some(engine) => request_transcription(api, wav, Some(engine)).await,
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
                request_transcription(api, wav, Some(engine))
                    .await
                    .or(Ok(empty))
            } else {
                Ok(empty)
            }
        }
        Err(primary_error) => {
            let fallback = resolve_asr_fallback(preference, available, primary);
            match fallback {
                Some(engine) => request_transcription(api, wav, Some(engine))
                    .await
                    .or(Err(primary_error)),
                None => Err(primary_error),
            }
        }
    }
}

pub(crate) async fn transcribe_wav_batch(
    api: &Daemon,
    wav: &[u8],
    engine: Option<&str>,
) -> Result<String> {
    request_transcription(api, wav, engine).await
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
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut partial = String::new();
    let mut done_text: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("Streaming transcription interrupted")?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buffer.find('\n') {
            let line = buffer[..pos].trim_end_matches('\r').to_owned();
            buffer.drain(..=pos);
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
            match payload["type"].as_str() {
                Some("transcription.delta") => {
                    if let Some(delta) = payload["text"].as_str()
                        && !delta.is_empty()
                    {
                        partial.push_str(delta);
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
                Some("error") => {
                    let message = payload["error"]["message"]
                        .as_str()
                        .unwrap_or("Streaming transcription failed");
                    anyhow::bail!("{message}");
                }
                _ => {}
            }
        }
    }
    Ok(done_text.unwrap_or(partial))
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

// --- Routed voice turns (live Agent destination) ---------------------------

/// Submit a spoken turn to a bound agent session through the real agent run
/// path. Refuses while another run occupies the session instead of queueing
/// silently.
pub async fn submit_agent_prompt(api: &Daemon, session: &str, prompt: &str) -> Result<Value> {
    let prompt = prompt.trim();
    ensure!(!prompt.is_empty(), "No speech to send");
    let run = uuid::Uuid::new_v4();
    crate::domains::agents::requests::try_followup(api, session, run, prompt)
        .await?
        .context("The agent is already working. Wait for it to finish before sending another voice turn.")
}

/// Answer an agent tool approval from the voice panel card.
pub async fn decide_agent_approval(
    api: &Daemon,
    session: &str,
    run: &str,
    approval: &Value,
    allow: bool,
) -> Result<()> {
    let approval_id = segment(approval["id"].as_str().context("Missing approval")?)?;
    let path = format!(
        "{}/{}/runs/{}/approvals/{approval_id}",
        crate::workspace::AGENTS,
        segment(session)?,
        segment(run)?
    );
    post(
        api,
        &path,
        json!({
            "decision": if allow { "approve" } else { "deny" },
            "scope": "once",
            "expected_execution_location": approval["execution_location"],
        }),
    )
    .await
}

pub async fn cancel_agent_run(api: &Daemon, session: &str, run: &str) -> Result<()> {
    post(
        api,
        &format!(
            "{}/{}/runs/{}/cancel",
            crate::workspace::AGENTS,
            segment(session)?,
            segment(run)?
        ),
        json!({}),
    )
    .await
}
