//! Voice domain daemon requests: capabilities/runtimes/settings loading,
//! realtime voice sessions, and dictation/WAV transcription.
use super::types::VoiceAction;
use crate::{
    daemon::{Daemon, checked},
    session::{Event, Job, TranscriptTarget, text},
    workspace::{Action, Page, get},
};
use anyhow::{Result, ensure};
use base64::Engine;
use futures::channel::mpsc::UnboundedSender;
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
                let transcript = transcribe_batch_wav(api, &bytes).await?;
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
            let transcript = transcribe_batch_wav(api, &bytes).await?;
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

async fn transcribe_batch_wav(api: &Daemon, wav: &[u8]) -> Result<String> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(wav);
    let request = |engine: Option<&str>| {
        let encoded = encoded.clone();
        let mut body = json!({
            "file_base64": encoded,
            "mime_type": "audio/wav",
            "stream": false
        });
        if let Some(engine) = engine {
            body["engine"] = json!(engine);
        }
        async move {
            let transcript = checked(
                api.request(Method::POST, "/v1/audio/transcriptions")
                    .timeout(Duration::from_secs(120))
                    .json(&body),
            )
            .await?
            .json::<Value>()
            .await?;
            Ok::<String, anyhow::Error>(text(&transcript["text"]))
        }
    };
    match request(None).await {
        Ok(transcript) => Ok(transcript),
        Err(primary) => {
            let settings = get(api, "/api/v1/runtime/settings").await.unwrap_or(Value::Null);
            let streaming_configured = settings["streaming_asr_model"].is_string()
                || settings["streaming_asr_python"].is_string();
            if !streaming_configured {
                return Err(primary);
            }
            request(Some("streaming-asr")).await.or(Err(primary))
        }
    }
}
