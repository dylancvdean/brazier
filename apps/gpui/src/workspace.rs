mod browser;
mod control;
pub mod preferences;
use crate::settings::Section;
mod video;
use crate::session::{Job, TranscriptTarget};
use crate::{
    daemon::{Daemon, checked},
    session::{Event, text},
};
use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

#[derive(Clone, Default, PartialEq)]
pub enum Page {
    #[default]
    Chat,
    Models,
    Downloads,
    Build,
    Profile(String),
    Host,
    Devices,
    Users,
    Voice,
    Archives(&'static str),
    Agents,
    Agent(String),
    Generate,
    Zots,
    Computer,
    Control,
    Steps(String),
    Tools,
    Memories,
    Knowledge,
    Runtimes,
    Discover,
    Recommendations,
    Updates,
    Modes,
    Support,
    Files(String),
    Preferences(Section),
    Customization,
    Settings,
}
impl Page {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Preferences(s) => s.label(),
            Self::Customization => "Customization",
            Self::Chat => "Chat",
            Self::Voice => "Voice",
            Self::Devices => "Pairing",
            Self::Users => "Users & Devices",
            Self::Host => "Connections",
            Self::Archives(_) => "Knowledge library",
            Self::Build => "Build from source",
            Self::Profile(_) => "Model settings",
            Self::Models => "Model Library",
            Self::Downloads => "Downloads",
            Self::Agents => "Agent",
            Self::Agent(_) => "Agent session",
            Self::Generate => "Generate",
            Self::Zots => "Zots",
            Self::Control => "Desktop control",
            Self::Computer => "Computer use",
            Self::Steps(_) => "Computer steps",
            Self::Tools => "Chat tools",
            Self::Memories => "Memory",
            Self::Knowledge => "Knowledge",
            Self::Runtimes => "Runtimes",
            Self::Recommendations => "Recommended models",
            Self::Updates => "Desktop updates",
            Self::Modes => "Workspace Modes",
            Self::Support => "Support",
            Self::Discover => "Discover",
            Self::Files(_) => "Model files",
            Self::Settings => "Chat settings",
        }
    }
}

#[derive(Clone)]
pub struct AgentSettings {
    pub powerful: bool,
    pub permission_mode: &'static str,
    pub worktree: bool,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            powerful: false,
            permission_mode: "ask",
            worktree: false,
        }
    }
}

#[derive(Clone)]
pub enum Action {
    Visit(Page),
    Configure(preferences::Change),
    SetModes(Value),
    SupportBundle,
    Recommended(&'static str, Value),
    #[cfg(voice_enabled)]
    Snapshot(String, String),
    Bundle(String),
    Build(Value),
    CancelBuild(String),
    Profile(String, Value, Value),
    Live(String, String, String),
    CheckInvite(String),
    Claim(Value, bool),
    Reconnect(String),
    Access(bool),
    Invite(crate::pairing::Invitation),
    Revoke(&'static str, String, Page),
    Forget(String),
    AddUser(String),
    IssueKey(String),
    EditUser(String, Value),
    RenameHost(String),
    Search(String, &'static str),
    FindKnowledge(String),
    InstallArchive(&'static str, String),
    Dictate(TranscriptTarget),
    Transcribe(std::path::PathBuf),
    CreateAgent(String, String, String, AgentSettings),
    Worktree(String, bool),
    EditMemory(String, String),
    DeleteMemory(String),
    FindMemory(String),
    MemoryPreference(Value),
    Decide(String, String, Value, bool, &'static str),
    CompactAgent(String),
    DeleteAgent(String),
    Resume(String, String),
    NewZot(String, String),
    NewTask(String, String),
    RunNow(&'static str, String),
    ToggleTask(String, bool),
    Run(String, String),
    CancelRun(String, String),
    Generate(String, String, Value, Option<std::path::PathBuf>),
    Preview(Value),
    Save(Value),
    Download(String, String),
    Transfer(String, String),
    Runtime(String, bool),
    Install(String),
    Load(String),
    Unload,
    Memory(String),
    Pin(String, bool),
    Schedule(bool),
    StartBrowser(String, String),
    Desktop(String, String),
    Permissions,
    BrowserTask(String, String),
    Suggest(String),
    Submit(String, Value),
    Review(String, Value, bool),
    StopComputer(String),
    Rename(String, String),
    Remove(String),
    Export(String),
    Import(String),
}

const AGENTS: &str = "/api/v1/agent/sessions";
const COMPUTER: &str = "/api/v1/computer/sessions";
const PROFILES: &str = "/api/v1/models/settings";
const MODES: &str = "/api/v1/preferences/workspace";
const CHATS: &str = "/api/v1/conversations";

fn setup(category: &str, entry: &Value) -> Result<Value> {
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

async fn get(api: &Daemon, path: &str) -> Result<Value> {
    Ok(checked(
        api.request(Method::GET, path)
            .timeout(Duration::from_secs(45)),
    )
    .await?
    .json()
    .await?)
}
async fn post(api: &Daemon, path: &str, body: Value) -> Result<()> {
    checked(api.request(Method::POST, path).json(&body)).await?;
    Ok(())
}
fn segment(s: &str) -> Result<&str> {
    ensure!(
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "Invalid identifier"
    );
    Ok(s)
}

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Preferences(s) => preferences::load(api, *s).await?,
        Page::Modes => get(api, MODES).await?["modes"].take(),
        Page::Support => get(api, "/api/v1/daemon/info").await?,
        Page::Voice => get(api, "/api/v1/capabilities").await?,
        Page::Devices => crate::pairing::devices(api).await?,
        Page::Users => {
            let info = get(api, "/api/v1/daemon/info").await?;
            let users = get(api, crate::pairing::USERS).await?;
            let clients = api.list("/api/v1/auth/clients").await?;
            json!({"daemon":info["daemon"], "users":users["data"], "warning":users["agent_access_warning"], "clients":clients})
        }
        Page::Profile(id) => get(api, PROFILES).await?["models"][id].take(),
        Page::Recommendations => get(api, "/api/v1/recommendations").await?,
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
        Page::Generate => get(api, "/api/v1/generate/history").await?,
        Page::Zots => get(api, "/api/v1/automations/overview").await?,
        Page::Computer => {
            let mut data = get(api, COMPUTER).await?;
            if !cfg!(windows) && api.origin().starts_with("http://") {
                data["permissions"] = get(api, "/api/v1/computer/permissions").await?;
            }
            data
        }
        Page::Steps(id) => browser::history(api, id).await?,
        Page::Tools => get(api, "/api/v1/tools").await?,
        Page::Memories => {
            let mut data = get(api, "/api/v1/memories").await?;
            if let Ok(pref) = get(api, "/api/v1/memories/settings").await {
                data["preferences"] = pref;
            }
            data
        }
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

fn save(name: &str, bytes: &[u8]) -> Result<String> {
    use std::io::Write;
    let dir = std::env::home_dir()
        .context("Missing home directory")?
        .join("Downloads");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("Brazier-{}-{name}", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&path)?.write_all(bytes)?;
    Ok(format!("Saved {}", path.display()))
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

pub async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    use Action::*;
    let mut notice = String::new();
    let page = match action {
        CheckInvite(_) | Claim(..) | Reconnect(_) | Forget(_) => {
            anyhow::bail!("Use the connection worker")
        }
        Configure(change) => {
            let (section, message) = preferences::save(api, change).await?;
            notice = message;
            if section == Section::Remote {
                crate::session::refresh(api, events).await?;
            }
            Page::Preferences(section)
        }
        SetModes(modes) => {
            checked(
                api.request(Method::PUT, MODES)
                    .json(&json!({"modes": modes})),
            )
            .await?;
            Page::Modes
        }
        SupportBundle => {
            let response = checked(
                api.request(Method::GET, "/api/v1/support/bundle")
                    .timeout(Duration::from_secs(60)),
            )
            .await?;
            notice = save("support.zip", &response.bytes().await?)?;
            Page::Support
        }
        Access(on) => {
            api.access(on).await?;
            Page::Devices
        }
        Invite(form) => {
            let invite = match crate::pairing::invite(api, form).await {
                Ok(invite) => invite,
                Err(error) => {
                    // The listener may already be open even if endpoint verification failed.
                    // Keep the control for closing it available in that case.
                    if let Ok(data) = crate::pairing::devices(api).await {
                        events.unbounded_send(Event::Devices(data))?;
                    }
                    return Err(error);
                }
            };
            let encoded = format!("brazier-pairing:{invite}");
            let qr = crate::pairing::qr(&encoded)?;
            events.unbounded_send(Event::Invitation(invite, qr))?;
            Page::Devices
        }
        Revoke(kind, id, page) => {
            checked(api.request(
                Method::DELETE,
                &format!("/api/v1/auth/{kind}/{}", segment(&id)?),
            ))
            .await?;
            page
        }
        EditUser(id, patch) => {
            checked(
                api.request(
                    Method::PATCH,
                    &format!("{}/{}", crate::pairing::USERS, segment(&id)?),
                )
                .json(&patch),
            )
            .await?;
            Page::Users
        }
        IssueKey(name) => {
            let (client, key) = preferences::issue_key(api, &name).await?;
            events.unbounded_send(Event::ApiKey(client, key))?;
            return Ok(());
        }
        AddUser(name) => {
            post(api, crate::pairing::USERS, json!({"name":name})).await?;
            Page::Users
        }
        RenameHost(name) => {
            checked(
                api.request(Method::PUT, "/api/v1/daemon/name")
                    .json(&json!({"name":name})),
            )
            .await?;
            Page::Users
        }
        Live(model, prompt, speaker) => {
            return crate::voice::run(api, model, prompt, speaker, events, jobs).await;
        }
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
                notice = "Profile reset".into();
            } else {
                checked(
                    api.request(Method::PUT, PROFILES)
                        .json(&json!({"model_id":id,"profile":profile})),
                )
                .await?;
                notice = "Model settings saved".into();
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
            notice = "Build queued".into();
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
        Visit(p) => p,
        Dictate(target) => {
            if let Some(bytes) = crate::voice::dictate(events, jobs).await? {
                events.unbounded_send(Event::Status("Transcribing…".into()))?;
                events.unbounded_send(Event::Transcript(transcribe(api, bytes).await?, target))?;
            }
            return Ok(());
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
            return Ok(());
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
            return Ok(());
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
            return Ok(());
        }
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
        NewTask(prompt, model) => {
            ensure!(!model.is_empty(), "Select a model first");
            post(api,"/api/v1/automations/jobs",json!({"name":prompt.chars().take(60).collect::<String>(),"prompt":prompt,"model":model,"schedule_kind":"interval","interval_minutes":1440,"allowed_tools":[],"enabled":false})).await?;
            Page::Zots
        }
        RunNow(kind, id) => {
            post(
                api,
                &format!("/api/v1/automations/{kind}/{}/run", segment(&id)?),
                json!({}),
            )
            .await?;
            Page::Zots
        }
        ToggleTask(id, enabled) => {
            checked(
                api.request(
                    Method::PATCH,
                    &format!("/api/v1/automations/jobs/{}", segment(&id)?),
                )
                .json(&json!({"enabled":enabled})),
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
        Generate(kind, model, mut body, reference) => {
            ensure!(
                matches!(kind.as_str(), "image" | "video"),
                "Invalid media type"
            );
            if let Some(file) = reference {
                ensure!(
                    mime_guess::from_path(&file)
                        .first()
                        .is_some_and(|m| m.type_() == "image"),
                    "Choose an image file"
                );
                let options = crate::session::Options {
                    files: vec![file],
                    ..Default::default()
                };
                let parts = crate::session::user_content(api, &options, "", &model).await?;
                body["init_image_blob"] = parts[0]["brazier_blob"]["sha256"].clone();
            }
            if !model.is_empty() {
                body["model_id"] = json!(model)
            }
            let path = format!("/api/v1/generate/{kind}");
            tokio::select! {
                result=post(api,&path,body)=>result?,
                stop=jobs.recv()=>if matches!(stop,Some(Job::Stop)){post(api,"/api/v1/generate/cancel",json!({})).await?;}
            }
            Page::Generate
        }
        Preview(ref blob) | Save(ref blob) => {
            let hash = text(&blob["sha256"]);
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid blob"
            );
            let ext = match blob["mime_type"].as_str() {
                Some("image/png") => "png",
                Some("image/jpeg") => "jpg",
                Some("image/webp") => "webp",
                Some("video/mp4") => "mp4",
                Some("video/webm") => "webm",
                _ => "bin",
            };
            let download = checked(api.request(Method::GET, &format!("/api/v1/blobs/{hash}")));
            let mut response = tokio::select! {
                result = download => result?,
                _ = jobs.recv() => return Ok(()),
            };
            if matches!(action, Preview(_)) {
                use gpui_kit::{Image, ImageFormat};
                if matches!(ext, "mp4" | "webm") {
                    let bytes = tokio::select! {
                        result = video::preview(response, ext) => result?,
                        _ = jobs.recv() => return Ok(()),
                    };
                    events.unbounded_send(Event::Preview(
                        hash,
                        std::sync::Arc::new(Image::from_bytes(ImageFormat::Gif, bytes)),
                    ))?;
                    return Ok(());
                }
                let format = match ext {
                    "png" => ImageFormat::Png,
                    "jpg" => ImageFormat::Jpeg,
                    "webp" => ImageFormat::Webp,
                    _ => anyhow::bail!("Unsupported image format"),
                };
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    ensure!(
                        bytes.len() + chunk.len() <= 32 * 1024 * 1024,
                        "Preview exceeds 32 MB"
                    );
                    bytes.extend_from_slice(&chunk);
                }
                events.unbounded_send(Event::Preview(
                    hash,
                    std::sync::Arc::new(Image::from_bytes(format, bytes)),
                ))?;
                return Ok(());
            }
            let bytes = response.bytes().await?;
            notice = save(&format!("output.{ext}"), &bytes)?;
            Page::Generate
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
            notice = "Model prepared".into();
            Page::Models
        }
        Unload => {
            checked(api.request(Method::DELETE, "/api/v1/models/loaded")).await?;
            notice = "Models unloaded".into();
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
        FindMemory(q) => {
            let data = checked(
                api.request(Method::GET, "/api/v1/memories")
                    .query(&[("q", q)]),
            )
            .await?
            .json()
            .await?;
            events.unbounded_send(Event::Panel(Page::Memories, data, "Search results".into()))?;
            return Ok(());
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
        Worktree(id, apply) => {
            let path = format!("{AGENTS}/{}", segment(&id)?);
            if apply {
                post(api, &format!("{path}/apply-worktree"), json!({})).await?;
                notice = "Applied to workspace".into();
            }
            let page = Page::Agent(id);
            let mut data = visit(api, &page).await?;
            data["tree"] = get(api, &format!("{path}/worktree")).await?["worktree"].take();
            events.unbounded_send(Event::Panel(page, data, notice))?;
            return Ok(());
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
        Schedule(paused) => {
            let op = if paused { "resume" } else { "pause" };
            post(api, &format!("/api/v1/automations/{op}"), json!({})).await?;
            Page::Zots
        }
        Permissions => {
            checked(api.local_request("/api/v1/computer/permissions")?).await?;
            Page::Computer
        }
        Desktop(goal, model) => {
            notice = control::run(api, goal, model, events, jobs).await?;
            Page::Computer
        }
        StartBrowser(goal, model) => {
            Page::Steps(browser::create(api, goal, model, "browser").await?)
        }
        BrowserTask(id, goal) => {
            post(
                api,
                &format!("{COMPUTER}/{}/steps", segment(&id)?),
                json!({"role":"user","content":goal}),
            )
            .await?;
            Page::Steps(id)
        }
        Suggest(id) => return browser::suggest(api, id, events).await,
        Submit(id, proposal) => return browser::submit(api, id, proposal, events).await,
        Review(id, pending, approve) => {
            let approval = segment(
                pending["approval_id"]
                    .as_str()
                    .context("Missing approval")?,
            )?;
            let body = json!({"approve":approve,"expected_execution_location":pending["execution_location"]});
            post(api, &format!("/api/v1/computer/approvals/{approval}"), body).await?;
            events.unbounded_send(Event::BrowserResolved(id.clone()))?;
            Page::Steps(id)
        }
        StopComputer(id) => {
            post(
                api,
                &format!("{COMPUTER}/{}/stop", segment(&id)?),
                json!({}),
            )
            .await?;
            events.unbounded_send(Event::BrowserResolved(id))?;
            Page::Computer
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
            notice = save("conversation.json", &serde_json::to_vec_pretty(&bundle)?)?;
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
    };
    let data = visit(api, &page).await?;
    if matches!(page, Page::Chat | Page::Models | Page::Downloads) {
        crate::session::refresh(api, events).await?;
    }
    events.unbounded_send(Event::Panel(page, data, notice))?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setup_keeps_companions_and_build_together() {
        let entry = json!({"id":"test","files":["a","b"],"repo_id":"a/b","companion_files":["projector"],"runtime_build":{"engine":"llama.cpp"},"bytes":23});
        let body = setup("agent", &entry).unwrap();
        assert_eq!(body["categories"], json!(["agent"]));
        assert_eq!(body["build"]["jobs"], 0);
        assert_eq!(body["works"][2]["filename"], "projector");
        assert_eq!(body["required_bytes"], 23);
    }
}
