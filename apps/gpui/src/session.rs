use crate::daemon::{Daemon, checked};
use anyhow::{Context, Result, bail};
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use tokio::sync::mpsc::UnboundedReceiver;

const CHATS: &str = "/api/v1/conversations";

#[derive(Clone, Default)]
pub struct Options {
    pub tools: std::collections::BTreeSet<String>,
    pub memory: bool,
    pub reasoning: Option<bool>,
    pub temperature: Option<f32>,
    pub tokens: Option<u32>,
    pub attachment: Option<std::path::PathBuf>,
}
impl Options {
    fn body(&self, model: &str, history: &[Value], id: &str, parent: &str) -> Value {
        let mut body = json!({"model":model,"stream":true,"messages":completion(history)});
        if !self.tools.is_empty() {
            body["builtin_tools"] = json!(true);
            body["builtin_tool_names"] = json!(self.tools);
        }
        if self.memory {
            body["brazier_memory"] =
                json!({"source_conversation_id":id,"source_message_id":parent});
        }
        if self.memory || !self.tools.is_empty() {
            body["tool_choice"] = json!("auto");
        }
        if let Some(on) = self.reasoning {
            body["enable_reasoning"] = json!(on)
        }
        if let Some(temp) = self.temperature {
            body["temperature"] = json!(temp)
        }
        if let Some(tokens) = self.tokens {
            body["max_tokens"] = json!(tokens)
        }
        body
    }
}
pub enum Job {
    Refresh,
    Connect(Option<(String, String)>),
    Open(String),
    Regenerate {
        chat: String,
        model: String,
        history: Vec<Value>,
        options: Options,
    },
    Send {
        chat: String,
        model: String,
        prompt: String,
        history: Vec<Value>,
        options: Options,
    },
    Work(crate::workspace::Action),
    UseRecording,
    Mute(bool),
    Stop,
}

#[derive(Clone, Copy)]
pub enum TranscriptTarget {
    Chat,
    Agent,
    Attachment,
}

pub enum Event {
    Host(String),
    DesktopReview(
        Value,
        std::sync::Arc<gpui_kit::Image>,
        tokio::sync::oneshot::Sender<bool>,
    ),
    VoiceText(String),
    Transcript(String, TranscriptTarget),
    Preview(String, std::sync::Arc<gpui_kit::Image>),
    Panel(crate::workspace::Page, Value, String),
    Library(Vec<Value>, Vec<Value>, Vec<Value>),
    Thread(String, Vec<Value>),
    Delta(String),
    Status(String),
    Ready,
    Saved(String),
    Finished(Result<()>),
}

type Events = UnboundedSender<Event>;

pub fn text(v: &Value) -> String {
    if let Some(parts) = v.as_array() {
        parts
            .iter()
            .map(|p| p["text"].as_str().unwrap_or("[Attachment]"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        v.as_str().unwrap_or_default().into()
    }
}

pub fn descendant(items: &[Value], id: &str) -> String {
    let children: HashMap<_, _> = items
        .iter()
        .filter(|m| m["status"] != "superseded")
        .filter_map(|m| Some((m["parent_id"].as_str()?, m["id"].as_str()?)))
        .collect();
    let mut seen = HashSet::new();
    let mut current = id;
    while seen.insert(current)
        && let Some(&next) = children.get(current)
    {
        current = next;
    }
    current.to_owned()
}

// Follow one leaf back to the root so sibling replies never leak into the prompt.
pub fn branch(items: &[Value], leaf: Option<&str>) -> Vec<Value> {
    let index: HashMap<_, _> = items
        .iter()
        .filter_map(|m| Some((m["id"].as_str()?, m)))
        .collect();
    let mut next =
        leaf.or_else(|| items.iter().rev().find(|m| m["status"] != "superseded")?["id"].as_str());
    let mut path = Vec::new();
    let mut seen = HashSet::new();
    while let Some(id) = next
        && seen.insert(id)
        && let Some(&m) = index.get(id)
    {
        path.push(m.clone());
        next = m["parent_id"].as_str();
    }
    path.reverse();
    path
}

fn completion(history: &[Value]) -> Vec<Value> {
    history
        .iter()
        .filter(|m| m["status"] != "superseded" && m["metadata"]["generated_media_display"] != true)
        .map(|m| {
            let mut item = json!({"role":m["role"],"content":m["content"]});
            for key in ["tool_calls", "tool_call_id"] {
                if !m[key].is_null() {
                    item[key] = m[key].clone()
                }
            }
            if let Some(reason) = m["metadata"]["reasoning_content"].as_str() {
                item["reasoning_content"] = json!(reason)
            }
            item
        })
        .collect()
}

pub async fn refresh(api: &Daemon, events: &Events) -> Result<()> {
    let (chats, models, jobs) = tokio::join!(
        api.list(CHATS),
        api.list("/v1/models"),
        api.list("/api/v1/models/downloads")
    );
    let downloads = match jobs {
        Err(e)
            if e.downcast_ref::<reqwest::Error>().is_none()
                && api.origin().starts_with("https:") =>
        {
            vec![]
        }
        other => other?,
    };
    events.unbounded_send(Event::Library(chats?, models?, downloads))?;
    Ok(())
}

async fn open(api: &Daemon, events: &Events, id: &str) -> Result<()> {
    let messages = api.list(&format!("{CHATS}/{id}/messages")).await?;
    events.unbounded_send(Event::Thread(id.to_owned(), messages))?;
    Ok(())
}

fn frame(line: &[u8], events: &Events) -> Result<bool> {
    let Some(data) = std::str::from_utf8(line)?
        .strip_prefix("data:")
        .map(str::trim)
    else {
        return Ok(false);
    };
    if data == "[DONE]" {
        return Ok(true);
    }
    if data.is_empty() {
        return Ok(false);
    }
    let v: Value = serde_json::from_str(data)?;
    if let Some(msg) = v["error"]["message"].as_str() {
        bail!("{msg}")
    }
    if let Some(msg) = v["brazier"]["load"]["message"].as_str() {
        events.unbounded_send(Event::Status(msg.into()))?
    }
    if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
        events.unbounded_send(Event::Delta(delta.into()))?
    }
    Ok(false)
}

async fn stream(
    api: &Daemon,
    events: &Events,
    id: &str,
    model: &str,
    history: &[Value],
    options: &Options,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    let parent = history.last().context("Empty turn")?["id"]
        .as_str()
        .context("Missing message ID")?;
    let mut response = checked(
        api.request(Method::POST, "/v1/chat/completions")
            .header("accept", "text/event-stream")
            .header("x-brazier-mode", "chat")
            .header("x-brazier-conversation", id)
            .header("x-brazier-parent-message", parent)
            .json(&options.body(model, history, id, parent)),
    )
    .await?;
    events.unbounded_send(Event::Ready)?;
    let mut pending = Vec::new();
    loop {
        tokio::select! {
            job=jobs.recv()=>match job{
                Some(Job::Stop)=>{checked(api.request(Method::POST,&format!("{CHATS}/{id}/turn/cancel"))).await?;}
                None=>return Ok(()),
                _=>{}
            },
            chunk=response.chunk()=>{
                let Some(bytes)=chunk? else{bail!("Reply stream interrupted. Reopen the conversation to check for saved messages.")};
                for part in bytes.split_inclusive(|b|*b==b'\n'){
                    pending.extend_from_slice(part);
                    if part.ends_with(b"\n"){
                        if frame(&pending,events)?{return Ok(())}
                        pending.clear();
                    }
                }
            }
        }
    }
}

async fn execute(
    api: &Daemon,
    job: Job,
    events: &Events,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    match job {
        Job::Open(id) => return open(api, events, &id).await,
        Job::Work(action) => return crate::workspace::execute(api, action, events, jobs).await,
        Job::Regenerate {
            chat,
            model,
            history,
            options,
        } => {
            anyhow::ensure!(
                history.last().is_some_and(|m| m["role"] == "user"),
                "Choose a user message"
            );
            let result = stream(api, events, &chat, &model, &history, &options, jobs).await;
            open(api, events, &chat).await?;
            result?;
        }
        Job::Send {
            mut chat,
            model,
            prompt,
            mut history,
            options,
        } => {
            if chat.is_empty() {
                let title: String = prompt.chars().take(60).collect();
                let created = checked(
                    api.request(Method::POST, CHATS)
                        .json(&json!({"title":title})),
                )
                .await?
                .json::<Value>()
                .await?;
                chat = created["id"]
                    .as_str()
                    .context("Missing conversation ID")?
                    .to_owned();
                events.unbounded_send(Event::Thread(chat.clone(), vec![]))?;
            }
            let content = if let Some(path) = options.attachment.as_ref() {
                use base64::Engine;
                let meta = tokio::fs::metadata(path).await?;
                anyhow::ensure!(
                    meta.is_file() && meta.len() <= 32 * 1024 * 1024,
                    "Select a file up to 32 MB"
                );
                let bytes = tokio::fs::read(path).await?;
                let name = path
                    .file_name()
                    .context("Missing file name")?
                    .to_string_lossy();
                let mime = mime_guess::from_path(path)
                    .first_or_octet_stream()
                    .to_string();
                let blob=checked(api.request(Method::POST,"/api/v1/blobs").json(&json!({"filename":name,"mime_type":mime,"data_base64":base64::engine::general_purpose::STANDARD.encode(bytes)}))).await?.json::<Value>().await?;
                json!([{"type":"text","text":prompt},{"type":"brazier_blob","brazier_blob":{"sha256":blob["sha256"],"mime_type":blob["mime_type"],"name":name}}])
            } else {
                json!(prompt)
            };
            let body = json!({"role":"user","content":content,"parent_id":history.last().map(|m|&m["id"])});
            let saved = checked(
                api.request(Method::POST, &format!("{CHATS}/{chat}/messages"))
                    .json(&body),
            )
            .await?
            .json::<Value>()
            .await?;
            history.push(saved);
            events.unbounded_send(Event::Saved(prompt))?;
            events.unbounded_send(Event::Thread(chat.clone(), history.clone()))?;
            let result = stream(api, events, &chat, &model, &history, &options, jobs).await;
            open(api, events, &chat).await?;
            refresh(api, events).await?;
            return result;
        }
        Job::UseRecording | Job::Mute(_) | Job::Stop | Job::Connect(_) => return Ok(()),
        Job::Refresh => {}
    }
    refresh(api, events).await
}

pub async fn run(mut jobs: UnboundedReceiver<Job>, events: Events) {
    let mut api = None;
    let mut remote: Option<Daemon> = None;
    while let Some(job) = jobs.recv().await {
        if matches!(job, Job::UseRecording | Job::Stop | Job::Mute(_)) {
            continue;
        }
        let result = async {
            use crate::workspace::{Action, Page};
            let candidate = match &job {
                Job::Work(Action::Visit(Page::Updates))=>{
                   let data=crate::updates::check().await?;
                   events.unbounded_send(Event::Panel(Page::Updates,data,String::new()))?;
                   return Ok(())
                }
                Job::Work(Action::Update(version))=>{
                   let download=crate::updates::download(version);
                   tokio::select!{
                      result=download=>{
                         let path=result?;
                         events.unbounded_send(Event::Panel(Page::Updates,json!({"path":path}),"SHA-512 checksum verified".into()))?;
                      }
                      _=jobs.recv()=>{}
                   }
                   return Ok(())
                }
                Job::Connect(Some((origin, key))) => {
                    Some(Daemon::remote(origin, key.clone()).await?)
                }
                Job::Work(Action::CheckInvite(raw)) => {
                    let data = crate::pairing::preview(raw).await?;
                    events.unbounded_send(Event::Panel(Page::Host, data, String::new()))?;
                    return Ok(());
                }
                Job::Work(Action::Claim(data, save)) => {
                    Some(crate::pairing::claim(data.clone(), *save).await?)
                }
                Job::Work(Action::Saved) => {
                    events.unbounded_send(Event::Panel(
                        Page::Host,
                        crate::pairing::saved().await?,
                        String::new(),
                    ))?;
                    return Ok(());
                }
                Job::Work(Action::Reconnect(id)) => Some(crate::pairing::reconnect(id).await?),
                _ => None,
            };
            if let Some(candidate) = candidate {
                refresh(&candidate, &events).await?;
                events.unbounded_send(Event::Host(candidate.origin().to_owned()))?;
                remote = Some(candidate);
                return Ok(());
            }
            if let Some(host) = remote.as_ref()
                && !matches!(job, Job::Connect(None))
            {
                return execute(host, job, &events, &mut jobs).await;
            }
            if api.is_none() {
                let binary = std::env::current_exe()?
                    .with_file_name(format!("brazierd{}", std::env::consts::EXE_SUFFIX));
                api = Some(
                    Daemon::connect(&brazier_protocol::desktop::default_data_dir(), &binary)
                        .await?,
                );
            }
            if matches!(job, Job::Connect(None)) {
                refresh(api.as_ref().unwrap(), &events).await?;
                remote = None;
                events.unbounded_send(Event::Host("This computer".into()))?;
                return Ok(());
            }
            execute(api.as_ref().unwrap(), job, &events, &mut jobs).await
        }
        .await;
        if remote.is_none()
            && result.as_ref().is_err_and(|e| {
                e.downcast_ref::<reqwest::Error>()
                    .is_some_and(|e| e.is_connect())
            })
        {
            api = None
        }
        if events.unbounded_send(Event::Finished(result)).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_branches() {
        let rows = json!([{"id":"1"},{"id":"2","parent_id":"1"},{"id":"3","parent_id":"1"},{"id":"4","status":"superseded"}]);
        let items = rows.as_array().unwrap();
        assert_eq!(descendant(items, "1"), "3");
        assert_eq!(branch(items, None), [items[0].clone(), items[2].clone()]);
        assert_eq!(branch(items, Some("2")), items[..2]);
    }
    #[test]
    fn reads_daemon_events() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        assert!(!frame(br#"data: {"choices":[{"delta":{"content":"hello"}}]}"#, &tx).unwrap());
        assert!(matches!(rx.try_recv(),Ok(Event::Delta(s)) if s=="hello"));
        assert!(frame(b"data: [DONE]\r\n", &tx).unwrap());
        assert!(frame(br#"data: {"error":{"message":"failed"}}"#, &tx).is_err());
    }
    #[test]
    fn options_are_opt_in_and_carry_turn_context() {
        let mut options = Options::default();
        let initial = options.body("m", &[], "c", "p");
        assert!(initial.get("builtin_tools").is_none() && initial.get("brazier_memory").is_none());
        options.tools.insert("knowledge_search".into());
        options.memory = true;
        options.tokens = Some(512);
        let body = options.body("m", &[], "c", "p");
        assert_eq!(body["builtin_tool_names"], json!(["knowledge_search"]));
        assert_eq!(body["brazier_memory"]["source_message_id"], "p");
        assert_eq!(body["max_tokens"], 512);
    }
    #[tokio::test]
    #[ignore = "requires adjacent built brazierd"]
    async fn desktop_round_trip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = std::env::current_exe()?
            .ancestors()
            .map(|dir| dir.join(format!("brazierd{}", std::env::consts::EXE_SUFFIX)))
            .find(|path| path.is_file())
            .context("Build brazierd first")?;
        let api = Daemon::connect(dir.path(), &bin).await?;
        let second = Daemon::connect(dir.path(), &bin).await?;
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        refresh(&second, &tx).await?;
        drop(second);
        use crate::workspace::{Action, Page};
        let (_send, mut jobs) = tokio::sync::mpsc::unbounded_channel();
        for page in [
            Page::Agents,
            Page::Zots,
            Page::Devices,
            Page::Voice,
            Page::Profile("test".into()),
            Page::Computer,
            Page::Tools,
            Page::Memories,
            Page::Knowledge,
            Page::Generate,
            Page::Runtimes,
        ] {
            let name = page.label();
            crate::workspace::execute(&api, Action::Visit(page), &tx, &mut jobs)
                .await
                .context(name)?;
        }
        let initial = json!({"kind":"text"});
        let update = Action::Profile(
            "test".into(),
            json!({"kind":"text","temperature":0.7,"context_size":4096}),
            initial,
        );
        crate::workspace::execute(&api, update.clone(), &tx, &mut jobs).await?;
        assert!(
            crate::workspace::execute(&api, update, &tx, &mut jobs)
                .await
                .is_err()
        );
        let profile = checked(api.request(Method::GET, "/api/v1/models/settings"))
            .await?
            .json::<Value>()
            .await?["models"]["test"]
            .take();
        assert_eq!(profile["context_size"], 4096);
        crate::workspace::execute(
            &api,
            Action::Profile("test".into(), Value::Null, profile),
            &tx,
            &mut jobs,
        )
        .await?;
        if !cfg!(windows) && std::env::var_os("BRAZIER_CHROMIUM_PATH").is_some() {
            crate::workspace::execute(
                &api,
                Action::StartBrowser("Read a page".into(), "test-vision".into()),
                &tx,
                &mut jobs,
            )
            .await?;
            let sessions = checked(api.request(Method::GET, "/api/v1/computer/sessions"))
                .await?
                .json::<Value>()
                .await?;
            let session = &sessions["sessions"][0];
            assert_eq!(session["permission_mode"], "ask");
            assert_eq!(session["target"], "browser");
            let id = text(&session["id"]);
            let preview = checked(api.request(
                Method::POST,
                &format!("/api/v1/computer/sessions/{id}/preview"),
            ))
            .await?
            .json::<Value>()
            .await?;
            assert!(
                preview["screenshot_base64"].is_string(),
                "{:?}",
                preview["message"]
            );
            let (actions, mut feedback) = futures::channel::mpsc::unbounded();
            crate::workspace::execute(
                &api,
                Action::Submit(id.clone(), json!({"type":"left_click","x":10,"y":10})),
                &actions,
                &mut jobs,
            )
            .await?;
            let Event::Panel(_, data, _) = feedback.try_recv()? else {
                panic!("Expected approval")
            };
            assert_eq!(data["pending"]["needs_approval"], true);
            crate::workspace::execute(
                &api,
                Action::Review(id, data["pending"].clone(), false),
                &actions,
                &mut jobs,
            )
            .await?;
            crate::workspace::execute(
                &api,
                Action::StopComputer(text(&session["id"])),
                &tx,
                &mut jobs,
            )
            .await?;
            let id = text(&session["id"]);
            let path = format!("/api/v1/computer/sessions/{id}/preview");
            assert!(checked(api.request(Method::POST, &path)).await.is_err());
            crate::workspace::execute(
                &api,
                Action::BrowserTask(id, "Resume".into()),
                &tx,
                &mut jobs,
            )
            .await?;
            checked(api.request(Method::POST, &path)).await?;
            // Leave Chromium open to exercise daemon shutdown.
        }
        crate::workspace::execute(&api, Action::Memory("Test memory".into()), &tx, &mut jobs)
            .await?;
        assert_eq!(
            api.list("/api/v1/memories").await?[0]["text"],
            "Test memory"
        );
        crate::workspace::execute(&api, Action::FindKnowledge("test".into()), &tx, &mut jobs)
            .await?;
        let chat = checked(
            api.request(Method::POST, CHATS)
                .json(&json!({"title":"Test"})),
        )
        .await?
        .json::<Value>()
        .await?;
        let id = chat["id"].as_str().unwrap();
        let path = format!("{CHATS}/{id}/messages");
        checked(
            api.request(Method::POST, &path)
                .json(&json!({"role":"user","content":"Hello","parent_id":null})),
        )
        .await?;
        assert_eq!(api.list(&path).await?[0]["content"], "Hello");
        crate::workspace::execute(
            &api,
            Action::Rename(id.into(), "Changed".into()),
            &tx,
            &mut jobs,
        )
        .await?;
        assert_eq!(api.list(CHATS).await?[0]["title"], "Changed");
        crate::workspace::execute(&api, Action::Remove(id.into()), &tx, &mut jobs).await?;
        assert!(api.list(CHATS).await?.is_empty());
        drop(api);
        assert!(!dir.path().join("desktop-ready.json").exists());
        Ok(())
    }
}
