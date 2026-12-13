use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{CHATS, get, post, save, segment};
use crate::daemon::checked;
use reqwest::Method;
use serde_json::json;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Tools => get(api, "/api/v1/tools").await?,
        Page::Memories => {
            let mut data = get(api, "/api/v1/memories").await?;
            if let Ok(pref) = get(api, "/api/v1/memories/settings").await {
                data["preferences"] = pref;
            }
            data
        }
        _ => Value::Null,
    })
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    _jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    let page = match action {
        FindMemory(q) => {
            let data = checked(
                api.request(Method::GET, "/api/v1/memories")
                    .query(&[("q", q)]),
            )
            .await?
            .json()
            .await?;
            events.unbounded_send(Event::Panel(Page::Memories, data, "Search results".into()))?;
            return Ok(None);
        }
        EditMemory(id, body) => {
            checked(
                api.request(
                    Method::PATCH,
                    &format!("/api/v1/memories/{}", segment(&id)?),
                )
                .json(&json!({"text":body})),
            )
            .await?;
            Page::Memories
        }
        DeleteMemory(id) => {
            checked(api.request(
                Method::DELETE,
                &format!("/api/v1/memories/{}", segment(&id)?),
            ))
            .await?;
            Page::Memories
        }
        MemoryPreference(patch) => {
            checked(
                api.request(Method::PUT, "/api/v1/memories/settings")
                    .json(&patch),
            )
            .await?;
            Page::Memories
        }
        Memory(body) => {
            post(api, "/api/v1/memories", json!({"text":body})).await?;
            Page::Memories
        }
        Pin(id, pinned) => {
            checked(
                api.request(
                    Method::PATCH,
                    &format!("/api/v1/memories/{}", segment(&id)?),
                )
                .json(&json!({"pinned":pinned})),
            )
            .await?;
            Page::Memories
        }
        Rename(id, title) => {
            checked(
                api.request(Method::PATCH, &format!("{CHATS}/{}", segment(&id)?))
                    .json(&json!({"title":title})),
            )
            .await?;
            Page::Chat
        }
        Remove(id) => {
            checked(api.request(Method::DELETE, &format!("{CHATS}/{}", segment(&id)?))).await?;
            events.unbounded_send(Event::Thread(String::new(), vec![]))?;
            Page::Chat
        }
        Export(id) => {
            let bundle = get(api, &format!("{CHATS}/{}/export", segment(&id)?)).await?;
            *notice = save("conversation.json", &serde_json::to_vec_pretty(&bundle)?)?;
            Page::Settings
        }
        Import(path) => {
            let file = std::fs::File::open(path)?;
            ensure!(
                file.metadata()?.is_file() && file.metadata()?.len() <= 64 * 1024 * 1024,
                "Expected a JSON file up to 64 MB"
            );
            let bundle: Value = serde_json::from_reader(file)?;
            let created = checked(
                api.request(Method::POST, &format!("{CHATS}/import"))
                    .json(&bundle),
            )
            .await?
            .json::<Value>()
            .await?;
            crate::session::open(
                api,
                events,
                created["id"]
                    .as_str()
                    .context("Missing imported conversation")?,
            )
            .await?;
            Page::Chat
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}
