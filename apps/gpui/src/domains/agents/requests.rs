use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{AGENTS, get, post, preferences, segment};
use crate::daemon::checked;
use crate::session::text;
use reqwest::Method;
use serde_json::json;
use std::time::Duration;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Agents => {
            let mut data = get(api, AGENTS).await?;
            if let Ok(pref) = get(api, preferences::AGENT).await {
                data["default_runtime_id"] = pref["default_runtime_id"].clone();
            }
            data
        }
        Page::Agent(id) => {
            let path = format!("{AGENTS}/{}", segment(id)?);
            // A terminal run guarantees its final message has been committed.
            let runs = api.list(&format!("{path}/runs")).await?;
            let messages = api.list(&format!("{path}/messages")).await?;
            let mut approvals = serde_json::Map::new();
            for run in &runs {
                if run["status"] == "awaiting-approval"
                    && let Some(a) = run["approvalId"].as_str()
                {
                    let request =
                        get(api, &format!("/api/v1/agent/approvals/{}", segment(a)?)).await?;
                    if request["session_id"] == *id
                        && request["status"] == "pending"
                        && request["execution_location"]["kind"].is_string()
                    {
                        approvals.insert(a.into(), request);
                    }
                }
            }
            json!({"data":messages,"runs":runs,"approvals":approvals})
        }
        Page::Zots => get(api, "/api/v1/automations/overview").await?,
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
        Decide(id, run, approval, allow, scope) => {
            let approval_id = segment(approval["id"].as_str().context("Missing approval")?)?;
            let path = format!(
                "{AGENTS}/{}/runs/{}/approvals/{approval_id}",
                segment(&id)?,
                segment(&run)?
            );
            post(
                api,
                &path,
                json!({
                    "decision": if allow { "approve" } else { "deny" },
                    "scope": scope,
                    "expected_execution_location": approval["execution_location"]
                }),
            )
            .await?;
            Page::Agent(id)
        }
        CompactAgent(id) => {
            post(
                api,
                &format!("{AGENTS}/{}/compact", segment(&id)?),
                json!({}),
            )
            .await?;
            Page::Agent(id)
        }
        DeleteAgent(id) => {
            checked(api.request(Method::DELETE, &format!("{AGENTS}/{}", segment(&id)?))).await?;
            Page::Agents
        }
        Resume(id, run) => {
            post(
                api,
                &format!("{AGENTS}/{}/runs/{}/resume", segment(&id)?, segment(&run)?),
                json!({}),
            )
            .await?;
            Page::Agent(id)
        }
        NewZot(name, model) => {
            ensure!(!model.is_empty(), "Select a model first");
            post(
                api,
                "/api/v1/automations/agents",
                json!({"name":name,"model":model,"use_shared_memory":false,"allowed_tools":[]}),
            )
            .await?;
            Page::Zots
        }
        CreateAgent(model, prompt, folder, settings) => {
            ensure!(!model.is_empty(), "Select a chat model first");
            let body = json!({"title":prompt.chars().take(64).collect::<String>(),"workspace_path":(!folder.is_empty()).then_some(folder),"model":model,"runtime_id":if settings.powerful{"powerful"}else{"simple"},"permission_mode":settings.permission_mode,"confine_to_worktree":settings.worktree});
            let created = checked(api.request(Method::POST, AGENTS).json(&body))
                .await?
                .json::<Value>()
                .await?;
            let id = text(&created["id"]);
            events.unbounded_send(Event::AgentCreated(id.clone()))?;
            run_agent(api, &id, prompt, events).await?;
            Page::Agent(id)
        }
        Run(id, prompt) => {
            run_agent(api, &id, prompt, events).await?;
            Page::Agent(id)
        }
        CancelRun(id, run) => {
            post(
                api,
                &format!("{AGENTS}/{}/runs/{}/cancel", segment(&id)?, segment(&run)?),
                json!({}),
            )
            .await?;
            Page::Agent(id)
        }
        Worktree(id, apply) => {
            let path = format!("{AGENTS}/{}", segment(&id)?);
            if apply {
                post(api, &format!("{path}/apply-worktree"), json!({})).await?;
                *notice = "Applied to workspace".into();
            }
            let page = Page::Agent(id);
            let mut data = visit(api, &page).await?;
            data["tree"] = get(api, &format!("{path}/worktree")).await?["worktree"].take();
            events.unbounded_send(Event::Panel(page, data, std::mem::take(notice)))?;
            return Ok(None);
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}

async fn start_run(api: &Daemon, id: &str, run: uuid::Uuid, prompt: &str) -> Result<Value> {
    let path = format!("{AGENTS}/{}/runs", segment(id)?);
    Ok(checked(
        api.request(Method::POST, &path)
            .timeout(Duration::from_secs(30))
            .json(&json!({"text":prompt,"runId":run,"images":[]})),
    )
    .await?
    .json()
    .await?)
}

/// Reuse the request ID across retries. A lost POST response cannot duplicate a task.
pub async fn try_followup(
    api: &Daemon,
    id: &str,
    run: uuid::Uuid,
    prompt: &str,
) -> Result<Option<Value>> {
    let runs = api.list(&format!("{AGENTS}/{}/runs", segment(id)?)).await?;
    if let Some(existing) = runs.iter().find(|r| r["id"] == run.to_string()) {
        return Ok(Some(existing.clone()));
    }
    if runs.iter().any(crate::session::active_run) {
        return Ok(None);
    }
    start_run(api, id, run, prompt).await.map(Some)
}

async fn run_agent(
    api: &Daemon,
    id: &str,
    prompt: String,
    events: &UnboundedSender<Event>,
) -> Result<()> {
    let run = start_run(api, id, uuid::Uuid::new_v4(), &prompt).await?;
    // Keep polling even if the subsequent session read is interrupted.
    events.unbounded_send(Event::AgentSent(prompt, run))?;
    Ok(())
}
