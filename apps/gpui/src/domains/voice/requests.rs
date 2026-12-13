//! Voice domain daemon requests: capabilities/runtimes/settings loading, batch and
//! streaming ASR transcription with automatic fallback, spoken Chat turns, spoken
//! Agent runs with approval handling, and dictation/WAV transcription.
use super::{
    routing::{self, AsrAvailability, AsrPreference},
    types::{VoiceAction, VoiceEvent},
};
use crate::{
    daemon::{Daemon, checked},
    session::{Event, Job, Options, TranscriptTarget, text},
    workspace::{Action, CHATS, Page, get},
};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

#[derive(Clone, Debug)]
pub struct TranscriptionMetric {
    pub engine: String,
    pub duration_ms: u64,
    pub audio_ms: u64,
    pub wait_ms: u64,
}

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    if !matches!(page, Page::Voice) {
        return Ok(Value::Null);
    }
    let (caps, runtimes, settings, tools, sessions, agent_tools, agent_preferences) = tokio::join!(
        get(api, "/api/v1/capabilities"),
        get(api, "/api/v1/runtimes"),
        get(api, "/api/v1/runtime/settings"),
        get(api, "/api/v1/tools"),
        get(api, "/api/v1/agent/sessions"),
        get(api, "/api/v1/agent/tools"),
        get(api, crate::workspace::preferences::AGENT),
    );
    let mut payload = caps?;
    if let Value::Object(map) = &mut payload {
        if let Ok(v) = runtimes {
            map.insert("_voice_runtimes".into(), v);
        }
        if let Ok(v) = settings {
            map.insert("_voice_settings".into(), v);
        }
        if let Ok(v) = tools {
            map.insert("_voice_tools".into(), v);
        }
        if let Ok(v) = sessions {
            map.insert("_voice_agent_sessions".into(), v);
        }
        if let Ok(v) = agent_tools {
            map.insert("_voice_agent_tools".into(), v);
        }
        if let Ok(v) = agent_preferences {
            map.insert("_voice_agent_preferences".into(), v);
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
                checked(api.request(Method::POST, "/api/v1/runtimes/activate")
                    .json(&json!({"id": runtime_id})))
                .await?;
                *notice = format!("Activated runtime {runtime_id}");
                Ok(Some(Page::Voice))
            }
            VoiceAction::SaveAsrModel { key, model } => {
                let mut current = get(api, "/api/v1/runtime/settings").await?;
                if let Value::Object(map) = &mut current {
                    map.insert(
                        key.into(),
                        match model {
                            Some(m) if !m.trim().is_empty() => json!(m.trim()),
                            _ => Value::Null,
                        },
                    );
                }
                let updated = checked(
                    api.request(Method::PUT, "/api/v1/runtime/settings")
                        .json(&current),
                )
                .await?
                .json::<Value>()
                .await?;
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::SettingsUpdated(updated)));
                *notice = "Saved ASR model".into();
                Ok(Some(Page::Voice))
            }
            VoiceAction::BindAgentSession {
                session_id,
                conversation_id,
                model,
                workspace_path,
                permission_mode,
                enabled_tools,
            } => {
                let mut body = json!({
                    "permission_mode": permission_mode,
                });
                if !model.is_empty() {
                    body["model"] = json!(model);
                }
                if let Some(ws) = workspace_path.filter(|w| !w.trim().is_empty()) {
                    body["workspace_path"] = json!(ws.trim());
                }
                if let Some(tools) = enabled_tools {
                    let catalog = api.list("/api/v1/agent/tools").await?;
                    body["enabled_tools"] = json!(available_agent_tools(&tools, &catalog));
                }
                let session = if let Some(id) = session_id.filter(|s| !s.is_empty()) {
                    checked(
                        api.request(Method::PATCH, &format!("/api/v1/agent/sessions/{id}"))
                            .json(&body),
                    )
                    .await?
                    .json::<Value>()
                    .await?
                } else {
                    checked(api.request(Method::POST, "/api/v1/agent/sessions").json(&body))
                        .await?
                        .json::<Value>()
                        .await?
                };
                let _ = events.unbounded_send(Event::Voice(VoiceEvent::AgentSessionBound(
                    conversation_id,
                    session,
                )));
                *notice = "Updated voice agent session".into();
                Ok(Some(Page::Voice))
            }
        },
        Action::Dictate(target) => {
            if let Some(bytes) = crate::voice::dictate(events, jobs).await? {
                events.unbounded_send(Event::Status("Transcribing…".into()))?;
                let (transcript, _) = transcribe_wav(
                    api,
                    bytes,
                    0,
                    AsrPreference::Whisper,
                    AsrAvailability {
                        batch: true,
                        streaming: false,
                    },
                    None,
                )
                .await?;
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
            let (transcript, _) = transcribe_wav(
                api,
                bytes,
                0,
                AsrPreference::Whisper,
                AsrAvailability {
                    batch: true,
                    streaming: false,
                },
                None,
            )
            .await?;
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

fn available_agent_tools(selected: &[String], catalog: &[Value]) -> Vec<String> {
    brazier_protocol::agent_types::canonical_tool_selection(selected)
        .into_iter()
        .filter(|name| catalog.iter().any(|tool| tool["name"] == *name))
        .collect()
}

pub(crate) async fn transcribe_wav(
    api: &Daemon,
    wav: Vec<u8>,
    audio_ms: u64,
    pref: AsrPreference,
    avail: AsrAvailability,
    events: Option<&UnboundedSender<Event>>,
) -> Result<(String, TranscriptionMetric)> {
    let engine = routing::resolve_asr_engine(pref, avail)
        .context("No speech recognition engine is enabled on this host")?;
    let started = Instant::now();
    if engine == "streaming-asr" {
        match transcribe_streaming_wav(api, &wav, events).await {
            Ok((transcript, wait_ms)) => {
                return Ok((
                    transcript,
                    TranscriptionMetric {
                        engine: engine.into(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        audio_ms,
                        wait_ms,
                    },
                ));
            }
            Err(err) if pref == AsrPreference::Auto && avail.batch => {
                if let Some(ev) = events {
                    let _ = ev.unbounded_send(Event::Voice(VoiceEvent::Notice(format!(
                        "Streaming ASR failed, falling back to Whisper: {err:#}"
                    ))));
                }
            }
            Err(err) => return Err(err),
        }
    }
    let transcript = transcribe_batch_wav(api, &wav).await?;
    let duration_ms = started.elapsed().as_millis() as u64;
    Ok((
        transcript,
        TranscriptionMetric {
            engine: "whisper.cpp".into(),
            duration_ms,
            audio_ms,
            wait_ms: duration_ms,
        },
    ))
}

async fn transcribe_batch_wav(api: &Daemon, wav: &[u8]) -> Result<String> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(wav);
    let transcript = checked(
        api.request(Method::POST, "/v1/audio/transcriptions")
            .timeout(Duration::from_secs(120))
            .json(&json!({
                "file_base64": encoded,
                "mime_type": "audio/wav",
                "engine": "whisper.cpp",
                "stream": false
            })),
    )
    .await?
    .json::<Value>()
    .await?;
    Ok(text(&transcript["text"]))
}

async fn transcribe_streaming_wav(
    api: &Daemon,
    wav: &[u8],
    events: Option<&UnboundedSender<Event>>,
) -> Result<(String, u64)> {
    let started = Instant::now();
    let encoded = base64::engine::general_purpose::STANDARD.encode(wav);
    let mut response = checked(
        api.request(Method::POST, "/v1/audio/transcriptions")
            .timeout(Duration::from_secs(120))
            .header("accept", "text/event-stream")
            .json(&json!({
                "file_base64": encoded,
                "mime_type": "audio/wav",
                "engine": "streaming-asr",
                "stream": true
            })),
    )
    .await?;

    let mut pending = Vec::new();
    let mut partial = String::new();
    let mut first_wait_ms: Option<u64> = None;

    while let Some(chunk) = response.chunk().await? {
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let line = String::from_utf8_lossy(&pending);
                let trimmed = line.trim();
                if let Some(data) = trimmed.strip_prefix("data:") {
                    let payload = data.trim();
                    if payload == "[DONE]" {
                        let wait = first_wait_ms.unwrap_or(started.elapsed().as_millis() as u64);
                        return Ok((partial, wait));
                    }
                    if let Ok(v) = serde_json::from_str::<Value>(payload) {
                        if let Some(err) = v["error"]["message"].as_str() {
                            bail!("{err}");
                        }
                        match v["type"].as_str() {
                            Some("transcription.delta") => {
                                if first_wait_ms.is_none() {
                                    first_wait_ms = Some(started.elapsed().as_millis() as u64);
                                }
                                let delta = text(&v["text"]);
                                partial.push_str(&delta);
                                if let Some(ev) = events {
                                    let _ = ev.unbounded_send(Event::Voice(
                                        VoiceEvent::TranscriptPartial(partial.clone()),
                                    ));
                                }
                            }
                            Some("transcription.done") => {
                                let final_text = v["text"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .unwrap_or(partial);
                                let wait = first_wait_ms
                                    .unwrap_or(started.elapsed().as_millis() as u64);
                                return Ok((final_text, wait));
                            }
                            _ => {}
                        }
                    }
                }
                pending.clear();
            }
        }
    }
    let wait = first_wait_ms.unwrap_or(started.elapsed().as_millis() as u64);
    Ok((partial, wait))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_spoken_chat_turn(
    api: &Daemon,
    events: &UnboundedSender<Event>,
    mut conversation_id: String,
    model: String,
    user_text: String,
    mut history: Vec<Value>,
    options: Options,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<(String, Vec<Value>)> {
    if conversation_id.is_empty() {
        let title: String = user_text.chars().take(48).collect();
        let created = checked(
            api.request(Method::POST, CHATS)
                .json(&json!({ "title": title, "model": model })),
        )
        .await?
        .json::<Value>()
        .await?;
        conversation_id = text(&created["id"]);
        ensure!(!conversation_id.is_empty(), "Missing conversation ID");
        let _ = events.unbounded_send(Event::Created(conversation_id.clone(), title));
    }

    let parent_id = history
        .last()
        .and_then(|m| m["id"].as_str())
        .map(str::to_owned);
    let mut msg_body = json!({
        "role": "user",
        "content": user_text,
    });
    if let Some(pid) = parent_id {
        msg_body["parent_id"] = json!(pid);
    }
    let saved_user = checked(
        api.request(Method::POST, &format!("{CHATS}/{conversation_id}/messages"))
            .json(&msg_body),
    )
    .await?
    .json::<Value>()
    .await?;
    let user_msg_id = text(&saved_user["id"]);
    history.push(saved_user);
    let _ = events.unbounded_send(Event::Voice(VoiceEvent::ConversationSynced {
        id: conversation_id.clone(),
        messages: history.clone(),
    }));

    let mut request = api
        .request(Method::POST, "/v1/chat/completions")
        .header("accept", "text/event-stream")
        .header("x-brazier-mode", "chat")
        .header("x-brazier-conversation", &conversation_id)
        .header("x-brazier-parent-message", &user_msg_id);
    if options.private {
        request = api
            .request(Method::POST, "/v1/chat/completions")
            .header("accept", "text/event-stream")
            .header("x-brazier-mode", "chat");
    }
    let mut response = checked(
        request.json(&options.body(&model, &history, &conversation_id, &user_msg_id)),
    )
    .await?;

    let mut pending = Vec::new();
    let mut answer = String::new();
    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                let _ = checked(api.request(
                    Method::POST,
                    &format!("{CHATS}/{conversation_id}/turn/cancel"),
                ))
                .await;
                break;
            }
            chunk = response.chunk() => {
                let Some(bytes) = chunk? else { break };
                for part in bytes.split_inclusive(|b| *b == b'\n') {
                    pending.extend_from_slice(part);
                    if part.ends_with(b"\n") {
                        let line = String::from_utf8_lossy(&pending);
                        if let Some(data) = line.trim().strip_prefix("data:") {
                            let payload = data.trim();
                            if payload == "[DONE]" {
                                pending.clear();
                                break;
                            }
                            if let Ok(v) = serde_json::from_str::<Value>(payload) {
                                if let Some(err) = v["error"]["message"].as_str() {
                                    bail!("{err}");
                                }
                                if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
                                    answer.push_str(delta);
                                    let _ = events.unbounded_send(Event::Voice(
                                        VoiceEvent::ChatDelta(delta.into()),
                                    ));
                                }
                            }
                        }
                        pending.clear();
                    }
                }
            }
        }
    }

    if let Ok(mut resp) = get(api, &format!("{CHATS}/{conversation_id}/messages")).await
        && let Ok(updated) = serde_json::from_value::<Vec<Value>>(resp["data"].take())
        && !updated.is_empty()
    {
        let mut reply_leaf = user_msg_id.as_str();
        for _ in 0..updated.len() {
            let Some(next_id) = updated
                .iter()
                .rev()
                .find(|m| m["parent_id"].as_str() == Some(reply_leaf))
                .and_then(|m| m["id"].as_str())
            else {
                break;
            };
            reply_leaf = next_id;
        }
        let active_branch = crate::session::branch(&updated, Some(reply_leaf));
        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ConversationSynced {
            id: conversation_id.clone(),
            messages: updated,
        }));
        return Ok((conversation_id, active_branch));
    }
    if !answer.is_empty() && options.private {
        history.push(json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "parent_id": user_msg_id,
            "role": "assistant",
            "content": answer,
            "model": model,
        }));
        let _ = events.unbounded_send(Event::Voice(VoiceEvent::ConversationSynced {
            id: conversation_id.clone(),
            messages: history.clone(),
        }));
    }
    Ok((conversation_id, history))
}

pub(crate) async fn run_spoken_agent_turn<F>(
    api: &Daemon,
    events: &UnboundedSender<Event>,
    session_id: &str,
    run_id: &str,
    transcript: &str,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
    mut on_approval: F,
) -> Result<()>
where
    F: FnMut(Option<Value>),
{
    checked(
        api.request(Method::POST, &format!("/api/v1/agent/sessions/{session_id}/runs"))
            .json(&json!({
                "text": transcript,
                "runId": run_id,
            })),
    )
    .await?;

    let mut response = checked(
        api.request(
            Method::GET,
            &format!("/api/v1/agent/sessions/{session_id}/runs/{run_id}/events"),
        )
        .header("accept", "text/event-stream"),
    )
    .await?;

    let mut pending = Vec::new();
    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                let _ = checked(api.request(
                    Method::POST,
                    &format!("/api/v1/agent/sessions/{session_id}/runs/{run_id}/cancel"),
                ))
                .await;
                return Ok(());
            }
            chunk = response.chunk() => {
                let Some(bytes) = chunk? else { return Ok(()) };
                for part in bytes.split_inclusive(|b| *b == b'\n') {
                    pending.extend_from_slice(part);
                    if part.ends_with(b"\n") {
                        let line = String::from_utf8_lossy(&pending);
                        if let Some(data) = line.trim().strip_prefix("data:") {
                            let payload = data.trim();
                            if let Ok(v) = serde_json::from_str::<Value>(payload) {
                                match v["type"].as_str() {
                                    Some("text-delta") if v["channel"].as_str() == Some("text") => {
                                        if let Some(delta) = v["delta"].as_str() {
                                            let _ = events.unbounded_send(Event::Voice(
                                                VoiceEvent::AgentDelta(delta.into()),
                                            ));
                                        }
                                    }
                                    Some("approval-required") => {
                                        let approval = v["approval"].clone();
                                        on_approval(Some(approval.clone()));
                                        let _ = events.unbounded_send(Event::Voice(
                                            VoiceEvent::ApprovalRequired(approval),
                                        ));
                                    }
                                    Some("approval-resolved") => {
                                        on_approval(None);
                                        let _ = events.unbounded_send(Event::Voice(
                                            VoiceEvent::ApprovalResolved,
                                        ));
                                    }
                                    Some("run-completed")
                                    | Some("run-cancelled")
                                    | Some("run-interrupted") => {
                                        return Ok(());
                                    }
                                    Some("run-failed") => {
                                        let msg = v["error"]
                                            .as_str()
                                            .or_else(|| v["message"].as_str())
                                            .unwrap_or("Agent run failed");
                                        bail!("{msg}");
                                    }
                                    _ => {}
                                }
                            }
                        }
                        pending.clear();
                    }
                }
            }
        }
    }
}

pub(crate) async fn decide_agent_approval(
    api: &Daemon,
    session_id: &str,
    run_id: &str,
    approval_id: &str,
    execution_location: Value,
    approve: bool,
) -> Result<()> {
    let mut body = json!({
        "decision": if approve { "approve" } else { "deny" },
        "scope": "once",
    });
    if !execution_location.is_null() {
        body["expected_execution_location"] = execution_location;
    }
    checked(
        api.request(
            Method::POST,
            &format!(
                "/api/v1/agent/sessions/{session_id}/runs/{run_id}/approvals/{approval_id}"
            ),
        )
        .json(&body),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_filters_tools_removed_from_the_live_agent_catalog() {
        let selected = ["fs_read".into(), "mcp/disabled/search".into(), "web_search".into()];
        let catalog = [json!({"name":"read"}), json!({"name":"web_search"})];
        assert_eq!(available_agent_tools(&selected, &catalog), ["read", "web_search"]);
        assert!(available_agent_tools(&selected[1..2], &catalog).is_empty());
    }
}
