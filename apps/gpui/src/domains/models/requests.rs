use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{PROFILES, get, post, segment};
use crate::daemon::checked;
use reqwest::Method;
use serde_json::json;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Profile(id) => get(api, PROFILES).await?["models"][id].take(),
        Page::Recommendations => get(api, "/api/v1/recommendations").await?,
        Page::Archives(source) => get(api, &format!("/api/v1/knowledge/{source}")).await?,
        Page::Knowledge => get(api, "/api/v1/knowledge/sources").await?,
        Page::Runtimes => {
            let list = api.list("/api/v1/runtimes?include_system=true").await?;
            let hw = get(api, "/api/v1/hardware").await?;
            json!({"data":list,"hardware":hw})
        }
        Page::Files(repo) => {
            let (owner, name) = repo.split_once('/').context("Expected owner/repo")?;
            get(
                api,
                &format!(
                    "/api/v1/huggingface/models/{}/{}/files",
                    segment(owner)?,
                    segment(name)?
                ),
            )
            .await?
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
        Profile(id, profile, original) => {
            let current = get(api, PROFILES).await?["models"][&id].take();
            ensure!(
                current == original
                    || (current.is_null()
                        && original
                            .as_object()
                            .is_some_and(|p| p.len() == 1 && p.contains_key("kind"))),
                "Settings changed on the host. Refresh before saving."
            );
            if profile.is_null() {
                post(api, &format!("{PROFILES}/reset"), json!({"model_id":id})).await?;
                *notice = "Profile reset".into();
            } else {
                checked(
                    api.request(Method::PUT, PROFILES)
                        .json(&json!({"model_id":id,"profile":profile})),
                )
                .await?;
                *notice = "Model settings saved".into();
            }
            Page::Profile(id)
        }
        Build(plan) => {
            // Streaming requests create durable queue entries before returning
            // headers. The daemon continues the build after this client detaches.
            checked(
                api.request(Method::POST, "/api/v1/runtimes/build?stream=true")
                    .json(&plan),
            )
            .await?;
            *notice = "Build queued".into();
            Page::Downloads
        }
        CancelBuild(id) => {
            post(
                api,
                "/api/v1/runtimes/build/cancel-job",
                json!({"job_id":id}),
            )
            .await?;
            Page::Downloads
        }
        Bundle(id) => {
            post(api, "/api/v1/models/sdcpp/install/queue", json!({"id":id})).await?;
            Page::Downloads
        }
        #[cfg(voice_enabled)]
        Snapshot(kind, repo) => {
            ensure!(
                matches!(kind.as_str(), "mlx" | "streaming-asr" | "personaplex"),
                "Unknown snapshot"
            );
            post(
                api,
                &format!("/api/v1/models/download/queue/snapshot/{kind}"),
                json!({"repo_id":repo,"revision":"main"}),
            )
            .await?;
            Page::Downloads
        }
        Recommended(category, entry) => {
            post(
                api,
                "/api/v1/recommendations/setups",
                setup(category, &entry)?,
            )
            .await?;
            Page::Downloads
        }
        FindKnowledge(q) => {
            let found = checked(
                api.request(Method::POST, "/api/v1/knowledge/search")
                    .json(&json!({"query":q})),
            )
            .await?
            .json::<Value>()
            .await?;
            events.unbounded_send(Event::Panel(Page::Knowledge, found, String::new()))?;
            return Ok(None);
        }
        InstallArchive(source, id) => {
            post(
                api,
                &format!("/api/v1/knowledge/{source}/install"),
                json!({"id":id}),
            )
            .await?;
            Page::Archives(source)
        }
        Search(q, engine) => {
            ensure!(!q.trim().is_empty(), "Enter a model name");
            let hits = checked(
                api.request(Method::GET, "/api/v1/huggingface/models")
                    .query(&[("q", q.as_str()), ("engine", engine), ("limit", "40")]),
            )
            .await?
            .json()
            .await?;
            events.unbounded_send(Event::Panel(Page::Discover, hits, String::new()))?;
            return Ok(None);
        }
        Download(repo, file) => {
            post(
                api,
                "/api/v1/models/download/queue",
                json!({"repo_id":repo,"filename":file,"revision":"main","engine":"llama.cpp"}),
            )
            .await?;
            Page::Downloads
        }
        Transfer(id, op) => {
            ensure!(
                matches!(op.as_str(), "pause" | "resume" | "cancel" | "dismiss"),
                "Invalid action"
            );
            post(
                api,
                &format!("/api/v1/models/download/{op}"),
                json!({"job_id":id}),
            )
            .await?;
            Page::Downloads
        }
        Load(id) => {
            post(
                api,
                "/api/v1/models/prepare",
                json!({"model_id":id,"mode":"chat"}),
            )
            .await?;
            *notice = "Model prepared".into();
            Page::Models
        }
        Unload => {
            checked(api.request(Method::DELETE, "/api/v1/models/loaded")).await?;
            *notice = "Models unloaded".into();
            Page::Models
        }
        Runtime(id, active) => {
            let op = if active { "deactivate" } else { "activate" };
            post(api, &format!("/api/v1/runtimes/{op}"), json!({"id":id})).await?;
            Page::Runtimes
        }
        Install(engine) => {
            post(
                api,
                &format!("/api/v1/engines/{}/ensure", segment(&engine)?),
                json!({}),
            )
            .await?;
            Page::Runtimes
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}

pub(crate) fn setup(category: &str, entry: &Value) -> Result<Value> {
    let files = entry["files"]
        .as_array()
        .filter(|a| !a.is_empty())
        .context("No compatible files")?;
    let works:Vec<_>=files.iter().chain(entry["companion_files"].as_array().into_iter().flatten())
        .map(|file|json!({"kind":"gguf","repo_id":entry["repo_id"],"filename":file,"revision":"main","engine":"llama.cpp"})).collect();
    let mut build = entry["runtime_build"].clone();
    if build.is_object() {
        build["jobs"] = json!(0);
    }
    Ok(
        json!({"recommendation_id":entry["id"],"categories":[category],"works":works,"build":build,"required_bytes":entry["bytes"].as_u64().unwrap_or_default()}),
    )
}
