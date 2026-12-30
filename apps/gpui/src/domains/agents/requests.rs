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
            let (history, capabilities) = tokio::join!(
                get(api, crate::workspace::AGENT_HISTORY),
                get(api, "/api/v1/agent/capabilities")
            );
            let mut data = history?;
            if let Ok(caps) = capabilities {
                data["sandbox"] = caps["sandbox"].clone();
                data["default_runtime_id"] = caps["default_runtime_id"].clone();
                data["computer_use_targets"] = caps["computer_use_targets"].clone();
                data["can_use_computer"] = caps["can_use_computer"].clone();
                if caps["workspace_listing"] == true && !api.has_local_control() {
                    match api.list("/api/v1/agent/workspace").await {
                        Ok(folders) => data["workspaces"] = Value::Array(folders),
                        Err(error) => data["workspace_error"] = format!("Could not load shared folders · {error:#}").into(),
                    }
                }
            }
            if !data["default_runtime_id"].is_string()
                && let Ok(pref) = get(api, preferences::AGENT).await
            {
                data["default_runtime_id"] = pref["default_runtime_id"].clone();
            }
            data
        }
        Page::Agent(id) => {
            let path = format!("{AGENTS}/{}", segment(id)?);
            // A terminal run guarantees its final message has been committed.
            let runs = api.list(&format!("{path}/runs")).await?;
            let detail = get(api, &path).await?;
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
            let mut panel = json!({
                "replay":detail["replay"], "data":detail["messages"], "session":detail["session"], "sandbox":detail["sandbox"],
                "tool_executions":detail["tool_executions"], "runs":runs, "approvals":approvals,
                "delegations":detail.get("team").filter(|team| team.is_array()).unwrap_or(&detail["delegations"]),
                "pending_approvals":detail["pending_approvals"], "pending_question":detail["pending_question"], "grants":detail["grants"]
            });
            if let Some(report) = detail.get("last_run_completion") {
                panel["last_run_completion"] = report.clone();
            }
            panel
        }
        Page::Zots => zot_overview(api).await?,
        _ => Value::Null,
    })
}

pub(crate) async fn zot_overview(api: &Daemon) -> Result<Value> {
    let (overview, tools) = tokio::join!(
        get(api, "/api/v1/automations/overview"),
        api.list("/api/v1/tools")
    );
    let mut data = overview?;
    if let Ok(catalog) = tools {
        data["tool_catalog"] = json!(catalog);
    }
    Ok(data)
}

#[derive(serde::Deserialize, Default, Debug)]
pub(crate) struct ZotPage {
    #[serde(alias = "messages")]
    pub data: Vec<Value>,
    #[serde(default)]
    pub total: Option<i64>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug)]
pub(crate) struct ZotDetail {
    pub messages: ZotPage,
    pub activity: Result<ZotPage>,
}

pub(crate) async fn zot_page(api: &Daemon, id: Option<&str>, offset: usize) -> Result<ZotPage> {
    let path = match id {
        Some(id) => format!(
            "/api/v1/automations/agents/{}/messages?limit=120&offset={offset}",
            segment(id)?
        ),
        None => format!("/api/v1/automations/activity?limit=50&offset={offset}"),
    };
    Ok(checked(
        api.request(Method::GET, &path)
            .timeout(Duration::from_secs(30)),
    )
    .await?
    .json()
    .await?)
}

pub(crate) async fn zot_detail(api: &Daemon, id: &str) -> Result<ZotDetail> {
    let (messages, activity) = tokio::join!(zot_page(api, Some(id), 0), zot_page(api, None, 0));
    Ok(ZotDetail {
        messages: messages?,
        activity,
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
        Decide(id, run, approval, allow, scope, note) => {
            let approval_id = segment(approval["id"].as_str().context("Missing approval")?)?;
            let path = format!(
                "{AGENTS}/{}/runs/{}/approvals/{approval_id}",
                segment(&id)?,
                segment(&run)?
            );
            let mut body = json!({
                "decision": if allow { "approve" } else { "deny" },
                "scope": scope,
                "expected_execution_location": approval["execution_location"]
            });
            if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
                body["note"] = json!(note.trim());
            }
            post(api, &path, body).await?;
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
        ForkAgent(id) => {
            let path = format!("{AGENTS}/{}/fork", segment(&id)?);
            let fork = checked(api.request(Method::POST, &path).json(&json!({})))
                .await?
                .json::<Value>()
                .await?;
            Page::Agent(text(&fork["id"]))
        }
        UndoAgent(id, undo) => {
            let step = if undo { "undo" } else { "redo" };
            let path = format!("{AGENTS}/{}/{step}", segment(&id)?);
            let result = checked(api.request(Method::POST, &path))
                .await?
                .json::<Value>()
                .await?;
            let count = crate::panels::entries(&result["changed_paths"]).len();
            *notice = format!(
                "{} changes to {count} file{}.",
                if undo { "Undid" } else { "Restored" },
                if count == 1 { "" } else { "s" }
            )
            ;
            Page::Agent(id)
        }
        DeleteAgent(id, discard_unapplied, reviewed) => {
            let mut request =
                api.request(Method::DELETE, &format!("{AGENTS}/{}", segment(&id)?));
            if discard_unapplied {
                request = request.query(&[("discard_unapplied", "true")]);
            }
            if let Some(revision) = reviewed {
                request = request.query(&[("expected_cleanup_revision", revision)]);
            }
            checked(request).await?;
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
        ManageSubagent {
            parent_session,
            parent_run,
            child_session,
            child_run,
            message,
        } => {
            let path = format!(
                "{AGENTS}/{}/runs/{}/delegations/{}",
                segment(&parent_session)?,
                segment(&parent_run)?,
                segment(&child_session)?
            );
            let body = if let Some(message) = message {
                let mut payload = json!({ "action": "message", "message": message });
                if let Some(run_id) = child_run {
                    payload["childRunId"] = json!(run_id);
                }
                *notice = "Queued guidance for this subagent.".into();
                payload
            } else {
                let mut payload = json!({ "action": "stop" });
                if let Some(run_id) = child_run {
                    payload["childRunId"] = json!(run_id);
                }
                *notice = "Stop requested for this subagent.".into();
                payload
            };
            post(api, &path, body).await?;
            Page::Agent(child_session)
        }
        NewZot(body) => {
            let created: Value = checked(api.request(Method::POST, "/api/v1/automations/agents").json(&body)).await?.json().await?;
            events.unbounded_send(Event::ZotCreated(text(&created["id"])))?;
            Page::Zots
        }
        EnableZot(name) => {
            let (fallback_timezone, fallback_offset) = crate::zots::local_timezone();
            let system = get(api, "/api/v1/automations/overview").await.ok();
            let timezone = system
                .as_ref()
                .and_then(|data| data["system_timezone"].as_str())
                .filter(|zone| !zone.is_empty())
                .map(str::to_owned)
                .unwrap_or(fallback_timezone);
            let offset = system
                .as_ref()
                .and_then(|data| data["system_utc_offset_minutes"].as_i64())
                .unwrap_or(fallback_offset);
            checked(
                api.request(Method::PUT, "/api/v1/automations/settings")
                    .json(&json!({
                        "enabled": true,
                        "paused": false,
                        "persistent_agent_enabled": true,
                        "onboarding_completed": true,
                        "timezone": timezone,
                        "utc_offset_minutes": offset
                    })),
            )
            .await?;
            let overwritten = !name.trim().is_empty();
            let data = get(api, "/api/v1/automations/overview").await?;
            if overwritten
                && let Some(primary) = data["agents"]
                    .as_array()
                    .and_then(|agents| agents.iter().find(|agent| agent["is_primary"] == true))
                    .and_then(|agent| agent["id"].as_str())
            {
                checked(
                    api.request(
                        Method::PATCH,
                        &format!("/api/v1/automations/agents/{}", segment(primary)?),
                    )
                    .json(&json!({"name": name.trim()})),
                )
                .await?;
            }
            *notice = "Zot is enabled on this host.".into();
            Page::Zots
        }
        CreateAgent(model, prompt, folder, settings, images) => {
            ensure!(!model.is_empty(), "Select a chat model first");
            let git_path = match probe_git_workspace(api, &folder).await {
                Ok(WorkspaceProbe::Git(path)) => Some(path),
                Ok(WorkspaceProbe::Member) if settings.worktree.is_none() => {
                    *notice = "Worktree Auto is unavailable to paired members. This task is running in the source checkout; choose Isolated for an isolated worktree.".into();
                    None
                }
                Err(error) if settings.worktree.is_none() => return Err(error),
                _ => None,
            };
            let preferences = brazier_protocol::desktop::default_data_dir()
                .join(format!("gpui-worktrees-{}.json", api.preference_scope()));
            let worktree = worktree_default(settings.worktree, git_path.is_some(), git_path.as_deref().and_then(|path| read_worktree_preference(&preferences, path)));
            let title: String = if prompt.trim().is_empty() {
                "Image task".into()
            } else {
                crate::foundation::short_title(&prompt, 64)
            };
            let mut body = json!({"title":title,"workspace_path":(!folder.is_empty()).then_some(folder),"model":model,"runtime_id":if settings.heavy{"heavy"}else{"light"},"permission_mode":settings.permission_mode,"confine_to_worktree":worktree,"enabled_tools":settings.enabled_tools});
            if let Some(targets) = &settings.computer_use_targets {
                body["computer_use_targets"] = json!(targets);
            }
            let created = checked(super::editor::permission_request(api, Method::POST, AGENTS, body)?)
                .await?
                .json::<Value>()
                .await?;
            let id = text(&created["id"]);
            ensure!(!worktree || created["runtime_metadata"]["worktree"].is_object(), "Worktree isolation could not be verified; no run was started.");
            // Apply remembered per-mode computer_use preference when no explicit
            // full tool list was sent.
            if settings.enabled_tools.is_none()
                && let Some(want_cu) = settings.computer_use_enabled
                && let Some(mut tools) = created["enabled_tools"]
                    .as_array()
                    .map(|items| items.iter().map(text).collect::<Vec<_>>())
            {
                let has_cu = tools.iter().any(|t| t == "computer_use");
                if want_cu != has_cu {
                    if want_cu {
                        tools.push("computer_use".to_owned());
                    } else {
                        tools.retain(|t| t != "computer_use");
                    }
                    let updated = checked(super::editor::session_patch(
                        &id,
                        json!({"enabled_tools": tools}),
                        api,
                    )?).await.context("Could not apply Computer Use settings. The task was not started")?
                        .json::<Value>().await?;
                    ensure!(updated["enabled_tools"].as_array().is_some_and(|tools|
                        tools.iter().any(|name| name == "computer_use") == want_cu),
                        "The host did not apply Computer Use settings. The task was not started.");
                }
            }
            if let Some(path) = git_path.as_deref() {
                let _ = remember_worktree_preference(&preferences, path, worktree);
            }
            events.unbounded_send(Event::AgentCreated(id.clone()))?;
            if let Err(error) = run_agent(api, &id, prompt, images, events).await {
                *notice = format!("Session created, but the first run failed to start: {error:#}");
            }
            Page::Agent(id)
        }
        SetAgentModel(id, model) => {
            checked(super::editor::session_patch(&id, json!({"model":model}), api)?).await?;
            Page::Agent(id)
        }
        Run(id, prompt, images) => {
            run_agent(api, &id, prompt, images, events).await?;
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
        AnswerQuestion(id, run, question, answer) => {
            let path = format!(
                "{AGENTS}/{}/runs/{}/questions/{}",
                segment(&id)?, segment(&run)?, segment(&question)?
            );
            post(api, &path, json!({"answer": answer})).await?;
            Page::Agent(id)
        }
        ApplyAgentWorktree(id, revision) => {
            let path = format!("{AGENTS}/{}", segment(&id)?);
            let result: Value = checked(
                api.request(Method::POST, &format!("{path}/apply-worktree"))
                    .timeout(std::time::Duration::from_secs(60))
                    .json(&json!({ "expected_revision": revision })),
            )
            .await?
            .json()
            .await?;
            let already_up_to_date = result["already_up_to_date"] == true
                || result["applied"]["already_up_to_date"] == true;
            let files = result["changed_paths"]
                .as_array()
                .map(|a| a.len() as u64)
                .or_else(|| result["changed_files"].as_u64())
                .or_else(|| result["applied"]["changed_files"].as_u64())
                .or_else(|| result["applied"]["files"].as_u64())
                .or_else(|| result["applied"]["changed_paths"].as_array().map(|a| a.len() as u64));
            *notice = match files {
                _ if already_up_to_date => "Source checkout is already up to date".into(),
                Some(0) => "Source checkout is already up to date".into(),
                Some(count) => format!(
                    "Applied {count} {} to source checkout",
                    if count == 1 { "file" } else { "files" }
                ),
                None => "Applied worktree changes to source checkout".into(),
            };
            Page::Agent(id)
        }
        AgentPermission(id, mode) => {
            checked(super::editor::session_patch(&id, json!({"permission_mode":mode}), api)?).await?;
            Page::Agent(id)
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}

enum WorkspaceProbe {
    Git(String),
    Member,
    Other,
}

async fn probe_git_workspace(api: &Daemon, folder: &str) -> Result<WorkspaceProbe> {
    if folder.is_empty() {
        return Ok(WorkspaceProbe::Other);
    }
    let response = api.request(Method::POST, "/api/v1/agent/workspace")
        .json(&json!({"path":folder})).send().await
        .context("Could not verify Worktree Auto; choose Isolated or Source explicitly")?;
    let status = response.status();
    let result: Value = response.json().await.unwrap_or_default();
    if status == reqwest::StatusCode::FORBIDDEN
        && result["error"]["message"] == "only the owner may probe arbitrary workspace paths"
    {
        return Ok(WorkspaceProbe::Member);
    }
    ensure!(status.is_success(), "Could not verify Worktree Auto ({status}); choose Isolated or Source explicitly");
    let git = result["git_repository"].as_bool()
        .context("Worktree Auto could not determine whether the folder is a Git repository; choose Isolated or Source explicitly")?;
    Ok(if git {
        WorkspaceProbe::Git(result["path"].as_str().unwrap_or(folder).to_owned())
    } else {
        WorkspaceProbe::Other
    })
}

fn worktree_default(choice: Option<bool>, git: bool, remembered: Option<bool>) -> bool {
    choice.unwrap_or(git && remembered.unwrap_or(true))
}

fn worktree_preferences(path: &std::path::Path) -> std::collections::BTreeMap<String, bool> {
    std::fs::File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader(file).ok())
        .unwrap_or_default()
}

fn read_worktree_preference(path: &std::path::Path, workspace: &str) -> Option<bool> {
    worktree_preferences(path).get(workspace).copied()
}

fn remember_worktree_preference(path: &std::path::Path, workspace: &str, worktree: bool) -> Result<()> {
    let mut preferences = worktree_preferences(path);
    preferences.insert(workspace.to_owned(), worktree);
    let dir = path.parent().context("Missing worktree preferences directory")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &preferences)?;
    file.persist(path)?;
    Ok(())
}

async fn start_run(
    api: &Daemon,
    id: &str,
    run: uuid::Uuid,
    prompt: &str,
    images: &[String],
) -> Result<Value> {
    ensure!(
        images.len() <= crate::domains::agents::AGENT_IMAGE_LIMIT,
        "Attach at most {} images.",
        crate::domains::agents::AGENT_IMAGE_LIMIT
    );
    let path = format!("{AGENTS}/{}/runs", segment(id)?);
    Ok(checked(
        api.request(Method::POST, &path)
            .timeout(Duration::from_secs(if images.is_empty() { 30 } else { 60 }))
            .json(&json!({"text":prompt,"runId":run,"images":images})),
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
    images: &[String],
) -> Result<Option<Value>> {
    let runs = api.list(&format!("{AGENTS}/{}/runs", segment(id)?)).await?;
    if let Some(existing) = runs.iter().find(|r| r["id"] == run.to_string()) {
        return Ok(Some(existing.clone()));
    }
    if runs.iter().any(crate::session::occupied_run) {
        return Ok(None);
    }
    start_run(api, id, run, prompt, images).await.map(Some)
}

async fn run_agent(
    api: &Daemon,
    id: &str,
    prompt: String,
    images: Vec<String>,
    events: &UnboundedSender<Event>,
) -> Result<()> {
    let run = start_run(api, id, uuid::Uuid::new_v4(), &prompt, &images).await?;
    // Keep polling even if the subsequent session read is interrupted.
    events.unbounded_send(Event::AgentSent(id.to_owned(), prompt, run))?;
    Ok(())
}

/// Answer an agent tool approval from a coordinator/UI decision.
pub async fn decide_approval(
    api: &Daemon,
    session: &str,
    run: &str,
    approval: &Value,
    allow: bool,
) -> Result<()> {
    let approval_id = segment(approval["id"].as_str().context("Missing approval")?)?;
    let path = format!(
        "{}/{}/runs/{}/approvals/{approval_id}",
        AGENTS,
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

fn steer_path(session: &str, run: &str) -> Result<String> {
    Ok(format!("{AGENTS}/{}/runs/{}/steer", segment(session)?, segment(run)?))
}

pub async fn steer(
    api: &Daemon,
    session: &str,
    run: &str,
    item: &super::Followup,
) -> Result<()> {
    let path = steer_path(session, run)?;
    let mut body = json!({"id":item.id,"text":item.text});
    if !item.images.is_empty() {
        body["images"] = json!(item.images);
    }
    checked(api.request(Method::POST, &path)
        .timeout(Duration::from_secs(if item.images.is_empty() { 30 } else { 60 }))
        .json(&body)).await?;
    Ok(())
}

pub async fn retract(api: &Daemon, session: &str, run: &str, id: uuid::Uuid) -> Result<()> {
    let path = format!("{}/{id}", steer_path(session, run)?);
    checked(api.request(Method::DELETE, &path)).await?;
    Ok(())
}

pub async fn cancel_run(api: &Daemon, session: &str, run: &str) -> Result<()> {
    post(
        api,
        &format!(
            "{}/{}/runs/{}/cancel",
            AGENTS,
            segment(session)?,
            segment(run)?
        ),
        json!({}),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn automatic_worktree_is_only_for_git_unless_overridden() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let prefs = dir.path().join("worktrees.json");
        remember_worktree_preference(&prefs, "/src/a", false)?;
        assert!(!worktree_default(None, true, read_worktree_preference(&prefs, "/src/a")));
        assert!(worktree_default(None, true, read_worktree_preference(&prefs, "/src/b")));
        assert!(!worktree_default(None, false, None));
        assert!(!worktree_default(Some(false), true, None));
        assert!(worktree_default(Some(true), false, None));
        Ok(())
    }

    #[tokio::test]
    async fn approval_unblocks_the_queue_and_retries_do_not_duplicate_runs() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let token = uuid::Uuid::new_v4();
        const PHOTO: &str = "data:image/png;base64,YWJj";
        let photos = vec![PHOTO.to_owned()];
        let server = tokio::spawn(async move {
            let mut pending = true;
            let mut interrupted = false;
            let mut accepted = false;
            for _ in 0..15 {
                let (stream, _) = listener.accept().await?;
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await?;
                let mut words = line.split_whitespace();
                let request = (words.next().unwrap().to_owned(), words.next().unwrap().to_owned());
                let mut length = 0;
                loop {
                    line.clear();
                    stream.read_line(&mut line).await?;
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse()?;
                    }
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await?;
                if request.0 == "POST" && request.1 == "/api/v1/agent/workspace" {
                    let body = r#"{"error":{"message":"only the owner may probe arbitrary workspace paths"}}"#;
                    stream.write_all(format!(
                        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
                    ).as_bytes()).await?;
                    continue;
                }
                let response = match (request.0.as_str(), request.1.as_str()) {
                    ("POST", "/api/v1/agent/sessions") => {
                        let body: Value = serde_json::from_slice(&body)?;
                        assert_eq!(body["workspace_path"], "/allowed/repo");
                        assert_eq!(body["confine_to_worktree"], false);
                        json!({"id":"member-task"})
                    }
                    ("POST", "/api/v1/agent/sessions/member-task/runs") => {
                        json!({"id":"member-run","status":"running"})
                    }
                    ("GET", "/api/v1/daemon/info") => json!({"product":"brazier", "management_api":{"major":1}}),
                    ("GET", "/api/v1/agent/sessions/task") => json!({"session":{"id":"task"},"messages":[]}),
                    ("GET", "/api/v1/agent/approvals/review") => {
                        json!({"id":"review","session_id":"task","status":"pending","execution_location":{"kind":"daemon"}})
                    }
                    ("GET", "/api/v1/agent/sessions/task/runs") => {
                        if accepted {
                            json!({"data":[{"id":token,"status":"running"}]})
                        } else if pending {
                            json!({"data":[{"id":"first","status":"awaiting-approval","approvalId":"review"}]})
                        } else if interrupted {
                            json!({"data":[{"id":"first","status":"interrupted","canResume":false}]})
                        } else {
                            json!({"data":[{"id":"first","status":"completed"}]})
                        }
                    }
                    ("POST", "/api/v1/agent/sessions/task/runs/first/approvals/review") => {
                        assert_eq!(serde_json::from_slice::<Value>(&body)?, json!({
                            "decision":"approve","scope":"once","expected_execution_location":{"kind":"daemon"}
                        }));
                        pending = false;
                        interrupted = true;
                        json!({})
                    }
                    ("POST", "/api/v1/agent/sessions/task/runs/first/cancel") => {
                        assert!(interrupted);
                        interrupted = false;
                        json!({})
                    }
                    ("POST", "/api/v1/agent/sessions/task/runs") => {
                        assert!(!pending && !interrupted && !accepted);
                        assert_eq!(serde_json::from_slice::<Value>(&body)?, json!({
                            "runId":token, "text":"next", "images":[PHOTO]
                        }));
                        accepted = true;
                        json!({"id":token,"status":"running"})
                    }
                    ("PATCH", "/api/v1/agent/sessions/task") => {
                        assert_eq!(serde_json::from_slice::<Value>(&body)?, json!({"permission_mode":"ask"}));
                        json!({"id":"task","permission_mode":"ask"})
                    }
                    _ => panic!("Unexpected fake-daemon request: {request:?}"),
                }.to_string();
                stream.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                ).as_bytes()).await?;
            }
            anyhow::Ok(())
        });
        let (api, _) = Daemon::verified(reqwest::Client::new(), origin, "fixture".into(), None).await?;
        let page = Page::Agent("task".into());
        let snapshot = visit(&api, &page).await?;
        assert!(try_followup(&api, "task", token, "next", &photos).await?.is_none());
        let (events, _feedback) = futures::channel::mpsc::unbounded();
        let (_, mut jobs) = tokio::sync::mpsc::unbounded_channel();
        let mut notice = String::new();
        let created = execute(
            &api,
            Action::CreateAgent("model".into(), "Review".into(), "/allowed/repo".into(), Default::default(), vec![]),
            &events,
            &mut jobs,
            &mut notice,
        ).await?;
        assert!(matches!(created, Some(Page::Agent(id)) if id == "member-task"));
        assert!(notice.contains("running in the source checkout"));
        execute(
            &api,
            Action::Decide("task".into(), "first".into(), snapshot["approvals"]["review"].clone(), true, "once", None),
            &events,
            &mut jobs,
            &mut String::new(),
        ).await?;
        assert!(try_followup(&api, "task", token, "next", &photos).await?.is_none());
        execute(
            &api,
            Action::CancelRun("task".into(), "first".into()),
            &events,
            &mut jobs,
            &mut String::new(),
        ).await?;
        let first = try_followup(&api, "task", token, "next", &photos).await?.unwrap();
        assert_eq!(first, try_followup(&api, "task", token, "next", &photos).await?.unwrap());
        checked(super::super::editor::session_patch("task", json!({"permission_mode":"ask"}), &api)?).await?;
        server.await??;
        Ok(())
    }
}
