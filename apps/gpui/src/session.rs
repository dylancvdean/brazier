use crate::daemon::{Daemon, checked};
use anyhow::{Context, Result, bail};
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use tokio::sync::mpsc::UnboundedReceiver;

const CHATS: &str = "/api/v1/conversations";

pub enum Job {
    Refresh,
    Open(String),
    Send {
        chat: String,
        model: String,
        prompt: String,
        history: Vec<Value>,
    },
    Download(String, String),
    Stop,
}

pub enum Event {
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

async fn refresh(api: &Daemon, events: &Events) -> Result<()> {
    let (chats, models, jobs) = tokio::try_join!(
        api.list(CHATS),
        api.list("/v1/models"),
        api.list("/api/v1/models/downloads")
    )?;
    events.unbounded_send(Event::Library(chats, models, jobs))?;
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
            .json(&json!({"model":model,"stream":true,"messages":completion(history)})),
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
        Job::Download(repo, file) => {
            checked(api.request(Method::POST,"/api/v1/models/download/queue").json(&json!({"repo_id":repo,"filename":file,"revision":"main","engine":"llama.cpp"}))).await?;
        }
        Job::Send {
            mut chat,
            model,
            prompt,
            mut history,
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
            let body =
                json!({"role":"user","content":prompt,"parent_id":history.last().map(|m|&m["id"])});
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
            let result = stream(api, events, &chat, &model, &history, jobs).await;
            open(api, events, &chat).await?;
            refresh(api, events).await?;
            return result;
        }
        Job::Stop => return Ok(()),
        Job::Refresh => {}
    }
    refresh(api, events).await
}

pub async fn run(mut jobs: UnboundedReceiver<Job>, events: Events) {
    let mut api = None;
    while let Some(job) = jobs.recv().await {
        if matches!(job, Job::Stop) {
            continue;
        }
        let result = async {
            if api.is_none() {
                let binary = std::env::current_exe()?
                    .with_file_name(format!("brazierd{}", std::env::consts::EXE_SUFFIX));
                api = Some(
                    Daemon::connect(&brazier_protocol::desktop::default_data_dir(), &binary)
                        .await?,
                );
            }
            execute(api.as_ref().unwrap(), job, &events, &mut jobs).await
        }
        .await;
        if result.as_ref().is_err_and(|e| {
            e.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect())
        }) {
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
        drop(api);
        assert!(!dir.path().join("desktop-ready.json").exists());
        Ok(())
    }
}
