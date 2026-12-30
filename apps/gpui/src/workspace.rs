pub(crate) mod browser;
pub(crate) mod control;
pub mod preferences;
pub(crate) mod video;
use crate::session::{Job, TranscriptTarget};
use crate::settings::Section;
use crate::{
    daemon::{Daemon, checked},
    session::{Event, text},
};
use anyhow::{Context, Result, ensure};
use brazier_protocol::computer_types::ComputerPermissionMode;
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

#[derive(Clone, Debug, Default, PartialEq)]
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
            Self::Computer => "Computer Use",
            Self::Steps(_) => "Computer steps",
            Self::Tools => "Chat Tools",
            Self::Memories => "Memory",
            Self::Knowledge => "Knowledge",
            Self::Runtimes => "Runtimes",
            Self::Recommendations => "Recommended",
            Self::Updates => "Desktop updates",
            Self::Modes => "Workspace Modes",
            Self::Support => "Support",
            Self::Discover => "Download Models",
            Self::Files(_) => "Model files",
            Self::Settings => "Sampling & history",
        }
    }
}

#[derive(Clone)]
pub struct AgentSettings {
    pub heavy: bool,
    pub permission_mode: &'static str,
    pub worktree: Option<bool>,
    pub enabled_tools: Option<Vec<String>>,
    pub computer_use_enabled: Option<bool>,
    pub computer_use_targets: Option<Vec<String>>,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            heavy: false,
            permission_mode: "ask",
            worktree: None,
            enabled_tools: None,
            computer_use_enabled: None,
            computer_use_targets: None,
        }
    }
}

#[derive(Clone)]
pub enum Action {
    Visit(Page),
    Configure(preferences::Change),
    ModelManage(crate::domains::models::requests::Edit),
    SetModes(Value),
    SupportBundle(Option<std::path::PathBuf>),
    Recommended(&'static str, Value),
    Bundle(String),
    #[allow(dead_code)]
    Build(Value),
    CancelBuild(String),
    Profile(String, Value, Value),
    Voice(crate::domains::voice::types::VoiceAction),
    CheckInvite(String),
    /// A short typed code, and the origins its host may be at.
    CheckCode(String, Vec<String>),
    Claim(Value, bool),
    Reconnect(String),
    Access(bool),
    RepairDevices,
    Invite(crate::pairing::Invitation),
    Revoke(&'static str, String, Page),
    Forget(String),
    AddUser(String),
    IssueKey(String),
    EditUser(String, Value),
    SetMemberWorkspace {
        user: String,
        path: String,
        share: bool,
    },
    RenameUser(String, String),
    RevokeUserDevices(String),
    RenameHost(String),
    ResetHostName,
    MemoryQuery(Value),
    #[allow(dead_code)]
    Search(String, &'static str),
    FindKnowledge(String),
    InstallArchive(&'static str, String),
    Dictate(TranscriptTarget),
    Transcribe(std::path::PathBuf),
    CreateAgent(String, String, String, AgentSettings, Vec<String>),
    SetAgentModel(String, String),
    ApplyAgentWorktree(String, Option<Value>),
    AgentPermission(String, &'static str),
    EditMemory(String, String),
    DeleteMemory(String),
    #[allow(dead_code)]
    FindMemory(String),
    MemoryPreference(Value),
    Decide(String, String, Value, bool, &'static str, Option<String>),
    CompactAgent(String),
    ForkAgent(String),
    /// Undo (or redo, when false) the file changes of the last turn.
    UndoAgent(String, bool),
    DeleteAgent(String, bool, Option<String>),
    Resume(String, String),
    NewZot(Value),
    EnableZot(String),
    Run(String, String, Vec<String>),
    CancelRun(String, String),
    /// Session, run, question and the answer to it.
    AnswerQuestion(String, String, String, String),
    ManageSubagent {
        parent_session: String,
        parent_run: String,
        child_session: String,
        child_run: Option<String>,
        message: Option<String>,
    },
    Generate(String, String, Value, crate::domains::generate::References),
    CancelGenerate,
    DeleteGeneration(String),
    PlayVideo(Value),
    OpenExternalVideo(Value),
    Preview(Value),
    Save(Value, Option<std::path::PathBuf>),
    Download(String, String),
    Transfer(String, String),
    Runtime(String, bool),
    #[allow(dead_code)]
    Install(String),
    ConfirmModel(Option<String>),
    Load(String),
    /// Load with the slots Agent mode needs. True once interrupting is agreed.
    LoadAgent(String, bool),
    /// Stop loading this model. The host keeps loading it otherwise.
    CancelLoad(String),
    Unload,
    Memory(String),
    Pin(String, bool),
    StartBrowser(String, String, ComputerPermissionMode),
    StartComputerTarget {
        goal: String,
        model: String,
        target: String,
        mode: ComputerPermissionMode,
        device_id: Option<String>,
    },
    Desktop(String, String, browser::Adapter, ComputerPermissionMode),
    ResumeDesktop(String, browser::Adapter, Option<String>),
    SetComputerPermission(String, ComputerPermissionMode, Option<Value>),
    SetupInputGuard,
    Permissions,
    RequestComputerOsPermissions,
    /// Install a vision model, then show the page it was asked from.
    ComputerSetupInstall(Value, Page),
    ComputerSetupCancel(String),
    ComputerTransfer(String, String),
    RevokeDesktop,
    BrowserTask(String, String),
    Suggest(String, browser::Adapter),
    RefreshPreview(String, Option<Value>),
    Submit(String, Value),
    DirectInput(String, Value),
    SaveComputerMemory(String, String),
    ClearComputerMemories(String),
    Review(String, Value, bool),
    StopComputer(String),
    DeleteComputer(String),
    Rename(String, String),
    Remove(String),
    Export(String),
    Import(String),
}

pub(crate) const AGENTS: &str = "/api/v1/agent/sessions";
pub(crate) const AGENT_HISTORY: &str = "/api/v1/agent/sessions?summary=true";
pub(crate) const COMPUTER: &str = "/api/v1/computer/sessions";
pub(crate) const PROFILES: &str = "/api/v1/models/settings";
pub(crate) const MODES: &str = "/api/v1/preferences/workspace";
pub(crate) const CHATS: &str = "/api/v1/conversations";

pub(crate) async fn get(api: &Daemon, path: &str) -> Result<Value> {
    Ok(checked(
        api.request(Method::GET, path)
            .timeout(Duration::from_secs(45)),
    )
    .await?
    .json()
    .await?)
}
pub(crate) async fn post(api: &Daemon, path: &str, body: Value) -> Result<()> {
    checked(api.request(Method::POST, path).json(&body)).await?;
    Ok(())
}
pub(crate) async fn put(api: &Daemon, path: &str, body: Value) -> Result<()> {
    checked(api.request(Method::PUT, path).json(&body)).await?;
    Ok(())
}
pub(crate) fn segment(s: &str) -> Result<&str> {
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
    crate::domains::visit(api, page).await
}

fn write_new(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)?;
    Ok(())
}

pub(crate) fn save_file(name: &str, bytes: &[u8]) -> Result<std::path::PathBuf> {
    let dir = std::env::home_dir()
        .context("Missing home directory")?
        .join("Downloads");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("Brazier-{}-{name}", uuid::Uuid::new_v4()));
    write_new(&path, bytes)?;
    Ok(path)
}

pub(crate) fn save(name: &str, bytes: &[u8]) -> Result<String> {
    let path = save_file(name, bytes)?;
    Ok(format!("Saved {}", path.display()))
}

/// Write a user-chosen save destination, replacing the file if the native
/// dialog confirmed overwriting it.
pub(crate) fn save_to(path: &std::path::Path, bytes: &[u8]) -> Result<String> {
    use std::io::Write;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)?;
    Ok(format!("Saved {}", path.display()))
}

/// Save to the user's Downloads folder with a readable original-style name.
/// Suffix a numeric collision marker instead of an opaque UUID.
pub(crate) fn save_download(name: &str, bytes: &[u8]) -> Result<String> {
    let dir = std::env::home_dir()
        .context("Missing home directory")?
        .join("Downloads");
    std::fs::create_dir_all(&dir)?;
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("generated");
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 0..10_000 {
        let candidate_name = match (index, extension) {
            (0, Some(ext)) => format!("{stem}.{ext}"),
            (0, None) => stem.to_owned(),
            (n, Some(ext)) => format!("{stem}-{n}.{ext}"),
            (n, None) => format!("{stem}-{n}"),
        };
        let candidate = dir.join(candidate_name);
        match write_new(&candidate, bytes) {
            Ok(()) => return Ok(format!("Saved {}", candidate.display())),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::AlreadyExists) => {}
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!("Could not choose an unused filename in Downloads")
}

pub async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
) -> Result<()> {
    let agent_submission = matches!(&action, Action::CreateAgent(..) | Action::Run(..));
    let computer_task = match &action {
        Action::StartBrowser(goal, ..) | Action::StartComputerTarget { goal, .. } => {
            Some((goal.clone(), true))
        }
        Action::BrowserTask(_, goal) => Some((goal.clone(), false)),
        _ => None,
    };
    let mut notice = String::new();
    let Some(page) = crate::domains::execute(api, action, events, jobs, &mut notice).await? else {
        return Ok(());
    };
    let data = visit(api, &page).await?;
    if matches!(page, Page::Chat | Page::Models | Page::Downloads) {
        crate::session::refresh(api, events).await?;
    }
    let event = match page {
        Page::Agent(id) if agent_submission => Event::AgentRunPanel(id, data, notice),
        Page::Steps(id) => match computer_task {
            Some((goal, created)) => Event::ComputerTaskPanel {
                id,
                goal,
                created,
                data,
            },
            None => Event::Panel(Page::Steps(id), data, notice),
        },
        _ => Event::Panel(page, data, notice),
    };
    events.unbounded_send(event)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::domains::models::requests::setup;
    use serde_json::json;
    #[test]
    fn setup_keeps_companions_and_build_together() {
        let entry = json!({"id":"test","files":["a","b"],"repo_id":"a/b","companion_files":["projector"],"draft_files":["draft"],"runtime_build":{"engine":"llama.cpp"},"bytes":23});
        let body = setup("agent", &entry).unwrap();
        assert_eq!(body["categories"], json!(["agent"]));
        assert_eq!(body["build"]["jobs"], 0);
        assert_eq!(
            body["works"]
                .as_array()
                .unwrap()
                .iter()
                .map(|work| work["filename"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["a", "b", "projector", "draft"]
        );
        assert_eq!(body["required_bytes"], 23);
    }

    #[test]
    fn split_bundle_setup_sends_bundles_with_variant_fallback() {
        let entry = json!({
            "id": "video-split",
            "label": "Video pair",
            "variant": "Q4_K_S",
            "parts": [
                {"bundle_id": "wan-t2v", "role": "text-to-video", "label": "Wan T2V"},
                {"bundle_id": "wan-i2v", "role": "image-to-video", "label": "Wan I2V", "variant": "Q8_0"}
            ],
            "bytes": 42
        });
        let body = setup("video", &entry).unwrap();
        assert_eq!(
            body["bundles"],
            json!([
                {"bundle_id":"wan-t2v","variant":"Q4_K_S","role":"text-to-video","label":"Wan T2V"},
                {"bundle_id":"wan-i2v","variant":"Q8_0","role":"image-to-video","label":"Wan I2V"}
            ])
        );
        assert_eq!(body["works"], json!([]));
        let single = json!({
            "id": "image-one",
            "label": "Image",
            "bundle_id": "flux",
            "variant": "Q8_0"
        });
        let body = setup("image", &single).unwrap();
        assert_eq!(
            body["bundles"],
            json!([{"bundle_id":"flux","variant":"Q8_0","label":"Image","role":"model"}])
        );
        assert!(setup("image", &json!({"id": "empty"})).is_err());
    }
}
