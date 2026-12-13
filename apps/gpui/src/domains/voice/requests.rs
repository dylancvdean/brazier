use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use anyhow::{Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::get;
use crate::daemon::checked;
use crate::session::{TranscriptTarget, text};
use reqwest::Method;
use serde_json::json;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Voice => get(api, "/api/v1/capabilities").await?,
        _ => Value::Null,
    })
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
    _notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    match action {
        Live(model, prompt, speaker) => {
            crate::voice::run(api, model, prompt, speaker, events, jobs).await.map(|()| None)
        }
        Dictate(target) => {
            if let Some(bytes) = crate::voice::dictate(events, jobs).await? {
                events.unbounded_send(Event::Status("Transcribing…".into()))?;
                events.unbounded_send(Event::Transcript(transcribe(api, bytes).await?, target))?;
            }
            Ok(None)
        }
        Transcribe(file) => {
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
            events.unbounded_send(Event::Transcript(
                transcribe(api, bytes).await?,
                TranscriptTarget::Attachment(file),
            ))?;
            Ok(None)
        }
        _ => unreachable!(),
    }
}

async fn transcribe(api: &Daemon, bytes: Vec<u8>) -> Result<String> {
    use base64::Engine;
    let transcript=checked(api.request(Method::POST,"/v1/audio/transcriptions")
        .timeout(std::time::Duration::from_secs(120))
        .json(&json!({"file_base64":base64::engine::general_purpose::STANDARD.encode(bytes),"mime_type":"audio/wav","engine":"whisper.cpp","stream":false}))).await?.json::<Value>().await?;
    let result = text(&transcript["text"]);
    ensure!(!result.trim().is_empty(), "No speech detected");
    Ok(result)
}
