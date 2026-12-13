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
    pub context_length: Option<u32>,
    pub files: Vec<std::path::PathBuf>,
    pub restored: Vec<Value>,
    pub private: bool,
}
impl Options {
    fn body(&self, model: &str, history: &[Value], id: &str, parent: &str) -> Value {
        let mut body =
            json!({"model":model,"stream":true,"messages":completion(history,self.private)});
        if self.private {
            return body;
        }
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
        if let Some(ctx_len) = self.context_length {
            body["context_length"] = json!(ctx_len)
        }
        body
    }
}
pub enum Poll {
    Chat(String),
    Agent(String),
    Models,
    Downloads,
    Devices,
}

pub enum Job {
    Refresh,
    Connect(Option<crate::pairing::Connection>),
    RecoverLocal,
    Open(String),
    Sync(String),
    Poll(Poll),
    Cancel(String),
    Search(String),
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
        branching: bool,
        options: Options,
    },
    Work(crate::workspace::Action),
    UseRecording,
    Mute(bool),
    Stop,
}

#[derive(Clone)]
pub enum TranscriptTarget {
    Chat,
    Agent,
    Attachment(std::path::PathBuf),
}

pub enum Event {
    Downloads(Vec<Value>),
    Invitation(
        Value,
        std::sync::Arc<gpui_kit::Image>,
        crate::pairing::InvitationEndpoint,
    ),
    Devices(Value),
    CertificateReissued(Value),
    Forgotten(String),
    Host(String, Option<crate::pairing::Profile>, Option<String>),
    DesktopReview(
        Value,
        std::sync::Arc<gpui_kit::Image>,
        tokio::sync::oneshot::Sender<bool>,
    ),
    VoiceText(String),
    Transcript(String, TranscriptTarget),
    Preview(String, std::sync::Arc<gpui_kit::Image>),
    Panel(crate::workspace::Page, Value, String),
    Library(
        Vec<Value>,
        Vec<Value>,
        Vec<Value>,
        Value,
        String,
        Box<QueueClient>,
    ),
    Followup(String, uuid::Uuid, Result<Option<Value>>),
    Thread(String, Vec<Value>),
    ApiKey(Value, String),
    Created(String, String),
    Title(String, String, String, Option<String>),
    Watching(bool),
    BrowserResolved(String),
    Snapshot(String, Vec<Value>, bool),
    Matches(String, Vec<Value>),
    Reasoning(String),
    Stats(Value),
    AgentCreated(String),
    AgentSent(String, Value),
    AgentSnapshot(String, Value),
    Polled(Option<String>),
    Removed(String),
    Delta(String),
    Status(String),
    Ready,
    Saved(String),
    StreamFinished(String, Result<()>),
    Finished(Result<()>),
}

type Events = UnboundedSender<Event>;

/// Queue checks are independent of the foreground stream and its control channel.
pub struct QueueClient {
    pub default_chat: String,
    api: std::sync::Arc<Daemon>,
    runtime: tokio::runtime::Handle,
    events: Events,
}

impl QueueClient {
    pub fn api(&self) -> std::sync::Arc<Daemon> {
        self.api.clone()
    }
}

pub fn fast_model(stats: &Value) -> bool {
    let ms = stats["decode_duration_ms"].as_f64().unwrap_or_default();
    ms > 0. && stats["completion_tokens"].as_f64().unwrap_or_default() * 1000. >= 20. * ms
}

async fn generate_title(
    api: &Daemon,
    id: &str,
    expected: &str,
    model: &str,
    prompt: &str,
    reply: &str,
) -> Result<String> {
    let clip = |s: &str| s.chars().take(600).collect::<String>();
    let body = json!({
        "model":model,"tool_choice":"none","enable_reasoning":false,"max_tokens":32,"stream":false,
        "messages":[
            {"role":"system","content":"Write a title of 3 to 6 words. Return only the title without quotes, labels or punctuation."},
            {"role":"user","content":format!("User: {}\nAssistant: {}",clip(prompt),clip(reply))}
        ]
    });
    let request = api
        .request(Method::POST, "/v1/chat/completions")
        .json(&body)
        .timeout(std::time::Duration::from_secs(45));
    let response = checked(request).await?.json::<Value>().await?;
    let title = text(&response["choices"][0]["message"]["content"])
        .trim()
        .lines()
        .next()
        .unwrap_or_default()
        .trim_matches(['"', '\'', ' ', '.'])
        .chars()
        .take(72)
        .collect::<String>();
    anyhow::ensure!(!title.is_empty() && !title.starts_with('<'));
    // Another device could have renamed this conversation during generation.
    let path = format!("{CHATS}/{id}");
    let latest = checked(api.request(Method::GET, &path))
        .await?
        .json::<Value>()
        .await?;
    anyhow::ensure!(latest["title"] == expected);
    checked(
        api.request(Method::PATCH, &path)
            .json(&json!({"title":title})),
    )
    .await?;
    Ok(title)
}

impl QueueClient {
    pub fn suggest_title(
        &self,
        id: String,
        expected: String,
        model: String,
        prompt: String,
        reply: String,
    ) -> tokio::task::AbortHandle {
        let api = self.api.clone();
        let events = self.events.clone();
        self.runtime
            .spawn(async move {
                let title = generate_title(&api, &id, &expected, &model, &prompt, &reply)
                    .await
                    .ok();
                let _ = events.unbounded_send(Event::Title(
                    api.preference_scope(),
                    id,
                    expected,
                    title,
                ));
            })
            .abort_handle()
    }

    pub fn advance(
        &self,
        session: String,
        run: uuid::Uuid,
        prompt: String,
    ) -> tokio::task::AbortHandle {
        let api = self.api.clone();
        let events = self.events.clone();
        self.runtime
            .spawn(async move {
                let result =
                    crate::domains::agents::requests::try_followup(&api, &session, run, &prompt)
                        .await;
                let _ = events.unbounded_send(Event::Followup(session, run, result));
            })
            .abort_handle()
    }
}

pub fn active_run(run: &Value) -> bool {
    matches!(
        run["status"].as_str(),
        Some("running" | "awaiting-approval")
    )
}
pub fn downloading(job: &Value) -> bool {
    matches!(
        job["status"].as_str(),
        Some("pending" | "running" | "downloading" | "queued")
    )
}
pub fn edit_content(content: &Value) -> (String, Vec<Value>) {
    let Some(parts) = content.as_array() else {
        return (text(content), vec![]);
    };
    let files = parts
        .iter()
        .filter(|p| {
            matches!(
                p["type"].as_str(),
                Some("brazier_blob" | "image_url" | "private_attachment")
            )
        })
        .cloned()
        .collect();
    let prompt = parts
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (prompt, files)
}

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

fn completion(history: &[Value], private: bool) -> Vec<Value> {
    history
        .iter()
        .filter(|m| m["status"] != "superseded" && m["metadata"]["generated_media_display"] != true)
        .map(|m| {
            let mut item = json!({"role":m["role"],"content":m["content"]});
            if private && let Some(parts) = m["content"].as_array() {
                let mut content = vec![];
                for part in parts {
                    if part["type"] == "private_attachment"
                        && let Some(inline) = part["parts"].as_array()
                    {
                        content.extend_from_slice(inline)
                    } else {
                        content.push(part.clone())
                    }
                }
                item["content"] = Value::Array(content);
            }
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
    let (chats, models, jobs, modes, default_chat) = tokio::join!(
        api.list(CHATS),
        api.list("/v1/models"),
        api.list("/api/v1/models/downloads"),
        crate::workspace::visit(api, &crate::workspace::Page::Modes),
        crate::workspace::preferences::default_chat(api)
    );
    let downloads = download_list(api, jobs)?;
    events.unbounded_send(Event::Library(
        chats?,
        models?,
        downloads,
        modes.unwrap_or_default(),
        api.preference_scope(),
        Box::new(QueueClient {
            default_chat,
            api: std::sync::Arc::new(api.background_client()),
            runtime: tokio::runtime::Handle::current(),
            events: events.clone(),
        }),
    ))?;
    Ok(())
}

fn download_list(api: &Daemon, jobs: Result<Vec<Value>>) -> Result<Vec<Value>> {
    match jobs {
        Err(e) if e.downcast_ref::<reqwest::Error>().is_none() && !api.is_local() => Ok(vec![]),
        other => other,
    }
}

pub async fn open(api: &Daemon, events: &Events, id: &str) -> Result<()> {
    let active = active_turn(api, id).await?;
    let messages = api.list(&format!("{CHATS}/{id}/messages")).await?;

    events.unbounded_send(Event::Thread(id.to_owned(), messages))?;
    events.unbounded_send(Event::Watching(active))?;
    Ok(())
}

async fn active_turn(api: &Daemon, id: &str) -> Result<bool> {
    let state = checked(
        api.request(Method::GET, &format!("{CHATS}/{id}/turn"))
            .timeout(std::time::Duration::from_secs(10)),
    )
    .await?
    .json::<Value>()
    .await?;
    state["active"].as_bool().context("Missing turn state")
}

async fn sync(api: &Daemon, events: &Events, id: &str) -> Result<()> {
    // Read status first. Once inactive, all committed messages are visible.
    let active = active_turn(api, id).await?;
    let request = api
        .request(Method::GET, &format!("{CHATS}/{id}/messages"))
        .timeout(std::time::Duration::from_secs(30));
    let response = request.send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        events.unbounded_send(Event::Removed(id.into()))?;
        return Ok(());
    }
    let mut result = response.error_for_status()?.json::<Value>().await?;
    let messages = serde_json::from_value(result["data"].take())?;
    events.unbounded_send(Event::Snapshot(id.into(), messages, active))?;
    Ok(())
}

async fn cancel(api: &Daemon, id: &str) -> Result<()> {
    checked(api.request(Method::POST, &format!("{CHATS}/{id}/turn/cancel"))).await?;
    Ok(())
}

fn frame(line: &[u8], events: &Events, answer: &mut String) -> Result<bool> {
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
    if let Some(t) = v["choices"][0]["delta"]["reasoning_content"].as_str() {
        events.unbounded_send(Event::Reasoning(t.into()))?;
    }
    if v["brazier"]["generation"].is_object() {
        events.unbounded_send(Event::Stats(v["brazier"]["generation"].clone()))?;
    }
    if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
        answer.push_str(delta);
        events.unbounded_send(Event::Delta(delta.into()))?
    }
    Ok(false)
}

async fn stream_cancelable(
    api: &Daemon,
    events: &Events,
    id: &str,
    model: &str,
    history: &[Value],
    options: &Options,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    let parent = history.last().context("Empty turn")?["id"]
        .as_str()
        .context("Missing message ID")?;
    let mut request = api
        .request(Method::POST, "/v1/chat/completions")
        .header("accept", "text/event-stream")
        .header("x-brazier-mode", "chat");
    if !options.private {
        request = request
            .header("x-brazier-conversation", id)
            .header("x-brazier-parent-message", parent);
    }
    let mut response = checked(request.json(&options.body(model, history, id, parent))).await?;
    let mut answer = String::new();
    events.unbounded_send(Event::Ready)?;
    let mut pending = Vec::new();
    loop {
        tokio::select! {
            _ = &mut *cancel_rx => {
                if options.private {
                    return Ok(());
                }
                cancel(api, id).await?;
                return Ok(());
            },
            chunk=response.chunk()=>{
                let Some(bytes)=chunk? else{bail!("Reply stream interrupted.")};
                for part in bytes.split_inclusive(|b|*b==b'\n'){
                    pending.extend_from_slice(part);
                    if part.ends_with(b"\n"){
                        if frame(&pending,events,&mut answer)?{
                            if options.private{
                                let mut messages=history.to_vec();
                                messages.push(json!({"id":uuid::Uuid::new_v4(),"parent_id":parent,"role":"assistant","content":answer,"model":model}));
                                events.unbounded_send(Event::Thread(id.into(),messages))?;
                            }
                            return Ok(())
                        }
                        pending.clear();
                    }
                }
            }
        }
    }
}

async fn run_stream_job(
    api: Daemon,
    job: Job,
    events: Events,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) {
    let mut chat_id = String::new();
    let result: Result<()> = async {
        match job {
            Job::Regenerate {
                chat,
                model,
                history,
                options,
            } => {
                chat_id = chat.clone();
                anyhow::ensure!(
                    history.last().is_some_and(|m| m["role"] == "user"),
                    "Choose a user message"
                );
                if !options.private && active_turn(&api, &chat).await? {
                    sync(&api, &events, &chat).await?;
                    bail!("Wait for the current response before regenerating")
                }
                let result =
                    stream_cancelable(&api, &events, &chat, &model, &history, &options, &mut cancel_rx)
                        .await;
                if options.private {
                    return result;
                }
                events.unbounded_send(Event::Watching(true))?;
                open(&api, &events, &chat).await?;
                refresh(&api, &events).await?;
                result?;
            }
            Job::Send {
                mut chat,
                model,
                prompt,
                mut history,
                branching,
                options,
            } => {
                chat_id = chat.clone();
                if !options.private && !chat.is_empty() && active_turn(&api, &chat).await? {
                    sync(&api, &events, &chat).await?;
                    bail!("Wait for the current response before sending")
                }
                if !options.private && !chat.is_empty() && !branching {
                    let latest = api.list(&format!("{CHATS}/{chat}/messages")).await?;
                    if branch(&latest, None) != history {
                        events.unbounded_send(Event::Snapshot(chat, latest, false))?;
                        bail!("Conversation updated. Review the new messages before sending.");
                    }
                }
                let content = user_content(&api, &options, &prompt, &model).await?;
                if options.private {
                    let saved = json!({"id":uuid::Uuid::new_v4(),"role":"user","content":content,"parent_id":history.last().map(|m|&m["id"])});
                    history.push(saved);
                    events.unbounded_send(Event::Saved(prompt))?;
                    events.unbounded_send(Event::Thread(chat.clone(), history.clone()))?;
                    return stream_cancelable(
                        &api,
                        &events,
                        &chat,
                        &model,
                        &history,
                        &options,
                        &mut cancel_rx,
                    )
                    .await;
                }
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
                    chat_id = chat.clone();
                    events.unbounded_send(Event::Created(chat.clone(), title))?;
                }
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
                let result =
                    stream_cancelable(&api, &events, &chat, &model, &history, &options, &mut cancel_rx)
                        .await;
                events.unbounded_send(Event::Watching(true))?;
                open(&api, &events, &chat).await?;
                refresh(&api, &events).await?;
                return result;
            }
            _ => {}
        }
        Ok(())
    }
    .await;
    let _ = events.unbounded_send(Event::StreamFinished(chat_id, result));
}

pub(crate) async fn user_content(
    api: &Daemon,
    options: &Options,
    prompt: &str,
    model: &str,
) -> Result<Value> {
    anyhow::ensure!(
        !prompt.is_empty() || !options.files.is_empty() || !options.restored.is_empty(),
        "Enter a message or attach a file"
    );
    if options.files.is_empty() && options.restored.is_empty() {
        return Ok(json!(prompt));
    }
    let mut parts = vec![];
    if !prompt.is_empty() {
        parts.push(json!({"type":"text","text":prompt}));
    }
    parts.extend(options.restored.iter().cloned());
    for path in &options.files {
        use base64::Engine;
        let meta = tokio::fs::metadata(path).await?;
        anyhow::ensure!(
            meta.is_file() && meta.len() <= 32 * 1024 * 1024,
            "Select files up to 32 MB"
        );
        let name = path
            .file_name()
            .context("Missing file name")?
            .to_string_lossy();
        let mime = mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string();
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(tokio::fs::read(path).await?);
        if options.private && !mime.starts_with("image/") {
            let inline = checked(
                api.request(Method::POST, "/api/v1/blobs/prepare-private")
                    .query(&[("model", model)])
                    .json(&json!({"filename":name,"mime_type":mime,"data_base64":encoded})),
            )
            .await?
            .json::<Vec<Value>>()
            .await?;
            anyhow::ensure!(
                !inline.is_empty()
                    && inline.iter().all(|part| matches!(
                        part["type"].as_str(),
                        Some("text" | "input_audio" | "image_url")
                    )),
                "Invalid private attachment response"
            );
            parts.push(json!({"type":"private_attachment","name":name,"parts":inline}));
        } else if options.private {
            anyhow::ensure!(
                matches!(
                    mime.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                ),
                "Choose a PNG, JPEG, WebP or GIF image"
            );
            parts.push(json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{encoded}")}}));
        } else {
            let blob = checked(
                api.request(Method::POST, "/api/v1/blobs")
                    .json(&json!({"filename":name,"mime_type":mime,"data_base64":encoded})),
            )
            .await?
            .json::<Value>()
            .await?;
            parts.push(json!({"type":"brazier_blob","brazier_blob":{"sha256":blob["sha256"],"mime_type":blob["mime_type"],"name":name}}));
        }
    }
    Ok(json!(parts))
}

async fn execute(
    api: &Daemon,
    job: Job,
    events: &Events,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    match job {
        Job::Poll(_) => unreachable!(),
        Job::Cancel(id) => {
            cancel(api, &id).await?;
            return sync(api, events, &id).await;
        }
        Job::Sync(id) => {
            refresh(api, events).await?;
            return sync(api, events, &id).await;
        }
        Job::Search(q) => {
            let result = checked(api.request(Method::GET, CHATS).query(&[("q", &q)]))
                .await?
                .json::<Value>()
                .await?;
            events.unbounded_send(Event::Matches(
                q,
                serde_json::from_value(result["data"].clone())?,
            ))?;
            return Ok(());
        }
        Job::Open(id) => return open(api, events, &id).await,
        Job::Work(action) => return crate::workspace::execute(api, action, events, jobs).await,
        Job::Regenerate { .. }
        | Job::Send { .. }
        | Job::UseRecording
        | Job::Mute(_)
        | Job::Stop
        | Job::RecoverLocal
        | Job::Connect(_) => return Ok(()),
        Job::Refresh => {}
    }
    refresh(api, events).await
}

async fn local() -> Result<Daemon> {
    let binary = std::env::current_exe()?
        .with_file_name(format!("brazierd{}", std::env::consts::EXE_SUFFIX));
    Daemon::connect(&brazier_protocol::desktop::default_data_dir(), &binary).await
}

pub async fn run(mut jobs: UnboundedReceiver<Job>, events: Events) {
    let mut api: Option<Daemon> = None;
    let mut remote: Option<Daemon> = None;
    let mut active_stream: Option<(tokio::sync::oneshot::Sender<()>, tokio::task::AbortHandle)> =
        None;
    let mut next = jobs.recv().await;
    while let Some(job) = next {
        if let Job::Poll(poll) = job {
            if api.is_none()
                && remote.is_none()
                && let Ok(host) = local().await
            {
                api = Some(host);
            }
            let background = async {
                let host = remote
                    .as_ref()
                    .or(api.as_ref())
                    .context("Host unavailable")?;
                match poll {
                    Poll::Devices => {
                        events
                            .unbounded_send(Event::Devices(crate::pairing::devices(host).await?))?;
                        Ok(())
                    }
                    Poll::Downloads => {
                        let downloads =
                            download_list(host, host.list("/api/v1/models/downloads").await)?;
                        events.unbounded_send(Event::Downloads(downloads))?;
                        Ok(())
                    }
                    Poll::Chat(id) => sync(host, &events, &id).await,
                    Poll::Models => refresh(host, &events).await,
                    Poll::Agent(id) => {
                        let page = crate::workspace::Page::Agent(id.clone());
                        let data = crate::workspace::visit(host, &page).await?;
                        events.unbounded_send(Event::AgentSnapshot(id, data))?;
                        Ok(())
                    }
                }
            };
            // Reads may be abandoned. A foreground action always takes priority.
            let (incoming, error) = tokio::select! {
                queued=jobs.recv()=>(Some(queued),None),
                result=background=>(None,result.err()),
            };
            if remote.is_none()
                && error
                    .as_ref()
                    .and_then(|e| e.downcast_ref::<reqwest::Error>())
                    .is_some_and(|e| e.is_connect())
            {
                api = None;
            }
            if events
                .unbounded_send(Event::Polled(
                    error.map(|e| format!("Sync interrupted · {e} · Retrying…")),
                ))
                .is_err()
            {
                break;
            }
            next = match incoming {
                Some(queued) => queued,
                None => jobs.recv().await,
            };
            continue;
        }
        if matches!(job, Job::Stop) {
            if let Some((tx, _)) = active_stream.take() {
                let _ = tx.send(());
            }
            next = jobs.recv().await;
            continue;
        }
        if matches!(job, Job::Send { .. } | Job::Regenerate { .. }) {
            let bg = if let Some(host) = remote.as_ref() {
                host.background_client()
            } else {
                if api.is_none() {
                    match local().await {
                        Ok(host) => api = Some(host),
                        Err(err) => {
                            let chat_id = match &job {
                                Job::Send { chat, .. } | Job::Regenerate { chat, .. } => {
                                    chat.clone()
                                }
                                _ => String::new(),
                            };
                            let _ = events.unbounded_send(Event::StreamFinished(chat_id, Err(err)));
                            next = jobs.recv().await;
                            continue;
                        }
                    }
                }
                api.as_ref().unwrap().background_client()
            };
            if let Some((_, handle)) = active_stream.take() {
                handle.abort();
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            let handle = tokio::spawn(run_stream_job(bg, job, events.clone(), rx));
            active_stream = Some((tx, handle.abort_handle()));
            next = jobs.recv().await;
            continue;
        }
        if matches!(job, Job::UseRecording | Job::Mute(_)) {
            next = jobs.recv().await;
            continue;
        }
        if matches!(
            job,
            Job::Connect(_)
                | Job::RecoverLocal
                | Job::Work(
                    crate::workspace::Action::Claim(..) | crate::workspace::Action::Reconnect(_)
                )
        ) && let Some((_, handle)) = active_stream.take()
        {
            handle.abort();
        }
        // A rejected remote connection must not tear down the working local daemon.
        let connecting = matches!(
            job,
            Job::Connect(Some(_))
                | Job::Work(
                    crate::workspace::Action::Claim(..)
                        | crate::workspace::Action::Reconnect(_)
                        | crate::workspace::Action::CheckInvite(_)
                )
        );
        let result = async {
            use crate::workspace::{Action, Page};
            if matches!(job, Job::RecoverLocal) {
                anyhow::ensure!(
                    remote.is_none(),
                    "Switch to this computer before recovering its daemon"
                );
                let owned = api.as_ref().is_some_and(Daemon::owns_child);
                // Only dropping our own child can stop a daemon. A daemon
                // started by another app is reconnected, never terminated.
                drop(api.take());
                let candidate = api.insert(local().await?);
                refresh(candidate, &events).await?;
                let data = crate::workspace::visit(candidate, &Page::Support).await?;
                let message = if owned {
                    "Restarted the local daemon."
                } else {
                    "Reconnected to the local daemon."
                };
                events.unbounded_send(Event::Panel(Page::Support, data, message.into()))?;
                return Ok(());
            }
            let candidate = match &job {
                Job::Connect(Some(form)) => Some(crate::pairing::connect(form).await?),
                Job::Work(Action::Forget(id)) => {
                    crate::pairing::forget(id).await?;
                    events.unbounded_send(Event::Forgotten(id.clone()))?;
                    return Ok(());
                }
                Job::Work(Action::CheckInvite(raw)) => {
                    let data = crate::pairing::preview(raw).await?;
                    events.unbounded_send(Event::Panel(Page::Host, data, String::new()))?;
                    return Ok(());
                }
                Job::Work(Action::Claim(data, save)) => {
                    Some(crate::pairing::claim(data.clone(), *save).await?)
                }
                Job::Work(Action::Reconnect(id)) => Some(crate::pairing::reconnect(id).await?),
                _ => None,
            };
            if let Some(connected) = candidate {
                refresh(&connected.daemon, &events).await?;
                events.unbounded_send(Event::Host(
                    connected.daemon.origin().to_owned(),
                    connected.profile,
                    connected.warning,
                ))?;
                remote = Some(connected.daemon);
                return Ok(());
            }
            if let Some(host) = remote.as_ref()
                && !matches!(job, Job::Connect(None))
            {
                return execute(host, job, &events, &mut jobs).await;
            }
            if api.is_none() {
                api = Some(local().await?);
            }
            if matches!(job, Job::Connect(None)) {
                refresh(api.as_ref().unwrap(), &events).await?;
                remote = None;
                events.unbounded_send(Event::Host("This computer".into(), None, None))?;
                return Ok(());
            }
            execute(api.as_ref().unwrap(), job, &events, &mut jobs).await
        }
        .await;
        if !connecting
            && remote.is_none()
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
        next = jobs.recv().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waiting_for_a_decision_still_needs_polling() {
        for status in ["running", "awaiting-approval"] {
            assert!(active_run(&json!({"status":status})))
        }
        for status in ["completed", "failed", "cancelled"] {
            assert!(!active_run(&json!({"status":status})))
        }
    }
    #[test]
    fn editing_keeps_files_out_of_the_prompt() {
        let blob = json!({"type":"brazier_blob","brazier_blob":{"sha256":"a"}});
        let (text, files) = edit_content(&json!([blob,{"type":"text","text":"hello"},blob]));
        assert_eq!(text, "hello");
        assert_eq!(files, [blob.clone(), blob]);
    }
    #[test]
    fn private_turn_omits_memory_and_tools() {
        let options = Options {
            private: true,
            memory: true,
            tools: ["web".into()].into(),
            ..Default::default()
        };
        let body = options.body("model", &[], "chat", "parent");
        for key in [
            "builtin_tools",
            "builtin_tool_names",
            "tool_choice",
            "brazier_memory",
        ] {
            assert!(body.get(key).is_none())
        }
    }
    #[test]
    fn tool_results_group_only_for_display() {
        let path = vec![
            json!({"role":"assistant","tool_calls":[{"id":"x","function":{"name":"read"}}]}),
            json!({"role":"tool","tool_call_id":"x","content":"value"}),
            json!({"role":"assistant","content":"answer"}),
        ];
        let rows = crate::chat_extras::structured_display(path.clone());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1.tools[0].result, "value");
        assert_eq!(completion(&path, false).len(), 3);
    }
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
        let mut answer = String::new();
        assert!(
            !frame(
                br#"data: {"choices":[{"delta":{"content":"hello"}}]}"#,
                &tx,
                &mut answer
            )
            .unwrap()
        );
        assert!(matches!(rx.try_recv(),Ok(Event::Delta(s)) if s=="hello"));
        assert_eq!(answer, "hello");
        frame(br#"data: {"choices":[{"delta":{"reasoning_content":"thinking"}}],"brazier":{"generation":{"completion_tokens":42}}}"#,&tx,&mut answer).unwrap();
        assert!(matches!(rx.try_recv(),Ok(Event::Reasoning(s)) if s=="thinking"));
        assert!(matches!(rx.try_recv(),Ok(Event::Stats(v)) if v["completion_tokens"]==42));
        assert!(frame(b"data: [DONE]\r\n", &tx, &mut answer).unwrap());
        assert!(frame(br#"data: {"error":{"message":"failed"}}"#, &tx, &mut answer).is_err());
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
        let form = crate::pairing::Invitation {
            address: String::new(),
            pin: String::new(),
            route: crate::pairing::Route::Tailscale,
            name: "Unavailable route".into(),
            scopes: vec!["inference"],
            user: None,
        };
        let error = crate::pairing::invite_with_address(&api, form, |_| {
            anyhow::bail!("Tailscale route is unavailable")
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "Tailscale route is unavailable");
        assert_eq!(
            crate::pairing::access_status(&api).await?["listening"],
            false
        );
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
            Page::Users,
            Page::Modes,
            Page::Support,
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
            let browser = Page::Steps(id.clone());
            let reopened = crate::workspace::visit(&api, &browser).await?;
            assert_eq!(
                reopened["pending"]["approval_id"],
                data["pending"]["approval_id"]
            );
            assert_eq!(reopened["proposal"]["type"], "left_click");
            crate::workspace::execute(
                &api,
                Action::Review(id, reopened["pending"].clone(), false),
                &actions,
                &mut jobs,
            )
            .await?;
            assert!(crate::workspace::visit(&api, &browser).await?["pending"].is_null());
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
        // No hardware or installed model is needed to check session creation,
        // acceptance and the transition out of a failed inference attempt.
        let (agent_events, mut agent_results) = futures::channel::mpsc::unbounded();
        crate::workspace::execute(
            &api,
            Action::CreateAgent(
                "missing:test".into(),
                "hello".into(),
                String::new(),
                Default::default(),
            ),
            &agent_events,
            &mut jobs,
        )
        .await?;
        let Event::AgentCreated(agent_id) = agent_results.try_recv()? else {
            panic!("Missing agent session")
        };
        let Event::AgentSent(prompt, run) = agent_results.try_recv()? else {
            panic!("Missing accepted run")
        };
        assert_eq!(prompt, "hello");
        assert!(active_run(&run));
        let page = Page::Agent(agent_id.clone());
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let snapshot = crate::workspace::visit(&api, &page).await?;
                if !active_run(&snapshot["runs"][0]) {
                    assert_eq!(snapshot["data"][0]["payload"]["text"], "hello");
                    assert_eq!(snapshot["runs"][0]["status"], "failed");
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await??;
        let (queue_tx, mut queue_rx) = futures::channel::mpsc::unbounded();
        refresh(&api, &queue_tx).await?;
        let Event::Library(_, _, _, _, _, client) = queue_rx.try_recv()? else {
            panic!("Missing background client")
        };
        let token = uuid::Uuid::new_v4();
        // No active view and no foreground job. Redelivering the same request
        // must find the original run, even after it has reached a terminal state.
        for _ in 0..2 {
            client.advance(agent_id.clone(), token, "follow-up".into());
            use futures::StreamExt;
            let Some(Event::Followup(id, request, result)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), queue_rx.next()).await?
            else {
                panic!("Missing follow-up")
            };
            assert_eq!(id, agent_id);
            assert_eq!(request, token);
            assert_eq!(result?.unwrap()["id"], token.to_string());
        }
        assert_eq!(
            crate::workspace::visit(&api, &page).await?["runs"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let mid = text(&api.list("/api/v1/memories").await?[0]["id"]);
        for action in [
            Action::EditMemory(mid.clone(), "Changed fact".into()),
            Action::FindMemory("Changed".into()),
            Action::MemoryPreference(json!({"enabled":false})),
            Action::MemoryPreference(json!({"enabled":true})),
        ] {
            crate::workspace::execute(&api, action, &tx, &mut jobs).await?;
        }
        assert_eq!(
            api.list("/api/v1/memories").await?[0]["text"],
            "Changed fact"
        );
        crate::workspace::execute(&api, Action::DeleteMemory(mid), &tx, &mut jobs).await?;
        assert!(api.list("/api/v1/memories").await?.is_empty());
        let file = dir.path().join("hello.txt");
        std::fs::write(&file, "hello")?;
        let opts = Options {
            files: vec![file.clone(), file],
            ..Default::default()
        };
        let private = Options {
            private: true,
            ..opts.clone()
        };
        let content = user_content(&api, &private, "", "test").await?;
        let (draft, restored) = edit_content(&content);
        assert!(draft.is_empty());
        assert_eq!(restored.len(), 2);
        let request = private.body("test", &[json!({"role":"user","content":content})], "", "");
        assert_eq!(request["messages"][0]["content"][0]["type"], "text");
        assert!(
            request["messages"][0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("hello")
        );
        let parts = user_content(&api, &opts, "", "test").await?;
        assert_eq!(parts.as_array().unwrap().len(), 2);
        assert_eq!(parts[0]["brazier_blob"]["name"], "hello.txt");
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
        let (events, mut responses) = futures::channel::mpsc::unbounded();
        execute(&api, Job::Sync(id.into()), &events, &mut jobs).await?;
        assert!(matches!(responses.try_recv(), Ok(Event::Library(..))));
        assert!(
            matches!(responses.try_recv(),Ok(Event::Snapshot(chat,m,false)) if chat==id&&m[0]["content"]=="Hello")
        );
        execute(&api, Job::Search("Hello".into()), &events, &mut jobs).await?;
        assert!(matches!(responses.try_recv(),Ok(Event::Matches(_,m)) if m[0]["id"]==id));
        let stale = Job::Send {
            chat: id.into(),
            model: "test".into(),
            prompt: "stale".into(),
            history: vec![],
            options: Default::default(),
            branching: false,
        };
        let (_cancel, cancel_rx) = tokio::sync::oneshot::channel();
        run_stream_job(api.background_client(), stale, events.clone(), cancel_rx).await;
        assert!(matches!(
            responses.try_recv(),
            Ok(Event::Snapshot(chat, messages, false)) if chat == id && messages[0]["content"] == "Hello"
        ));
        assert!(matches!(
            responses.try_recv(),
            Ok(Event::StreamFinished(chat, Err(err))) if chat == id && err.to_string().contains("Conversation updated")
        ));
        assert_eq!(api.list(&path).await?.len(), 1);
        let bundle = checked(api.request(Method::GET, &format!("{CHATS}/{id}/export")))
            .await?
            .bytes()
            .await?;
        let file = dir.path().join("import.json");
        std::fs::write(&file, bundle)?;
        crate::workspace::execute(
            &api,
            Action::Import(file.display().to_string()),
            &events,
            &mut jobs,
        )
        .await?;
        let Event::Thread(imported, messages) = responses.try_recv()? else {
            panic!("Expected imported conversation")
        };
        assert_ne!(imported, id);
        assert_eq!(messages[0]["content"], "Hello");
        crate::workspace::execute(&api, Action::Remove(imported), &tx, &mut jobs).await?;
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
