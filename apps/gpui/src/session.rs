use crate::daemon::{Daemon, checked};
use crate::domains::computer::chat_hook::{
    self as computer, ApprovalJournal, ChatComputerDecision, ChatComputerGrants,
    ChatComputerProposal, InterruptedApproval, tool_for_targets,
};
use crate::workspace::{COMPUTER, control::SafetyOverlay};
use anyhow::{Context, Result, bail};
use brazier_protocol::computer_types::{ComputerAction, ComputerPermissionMode};
use futures::{StreamExt, channel::mpsc::UnboundedSender};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use tokio::sync::mpsc::UnboundedReceiver;

const CHATS: &str = "/api/v1/conversations";

#[derive(Clone, Default, Debug)]
pub struct Options {
    pub tools: std::collections::BTreeSet<String>,
    /// What Computer Use may control in this chat. Empty turns it off.
    pub chat_computer: Vec<&'static str>,
    pub(crate) chat_computer_grants: ChatComputerGrants,
    pub memory: bool,
    pub reasoning: Option<bool>,
    pub reasoning_effort: Option<String>,
    pub reasoning_budget: Option<u32>,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub tokens: Option<u32>,
    pub context_length: Option<u32>,
    pub files: Vec<std::path::PathBuf>,
    pub clipboard_images: Vec<std::sync::Arc<gpui_kit::Image>>,
    pub restored: Vec<Value>,
    pub private: bool,
}
impl Options {
    pub fn has_attachments(&self) -> bool {
        !self.files.is_empty() || !self.clipboard_images.is_empty() || !self.restored.is_empty()
    }

    pub fn clear_attachments(&mut self) {
        self.files.clear();
        self.clipboard_images.clear();
        self.restored.clear();
    }

    pub(crate) fn body(&self, model: &str, history: &[Value], id: &str, parent: &str) -> Value {
        let mut body =
            json!({"model":model,"stream":true,"messages":completion(history,self.private)});
        if let Some(on) = self.reasoning {
            body["enable_reasoning"] = json!(on);
            if on && let Some(tokens) = self.reasoning_budget {
                body["reasoning_budget_tokens"] = json!(tokens);
            }
        }
        if let Some(effort) = &self.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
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
        if !self.chat_computer.is_empty() {
            body["tools"] = json!([tool_for_targets(&self.chat_computer)]);
        }
        if self.memory || !self.tools.is_empty() || !self.chat_computer.is_empty() {
            body["tool_choice"] = json!("auto");
        }
        if let Some(temp) = self.temperature {
            body["temperature"] = json!(temp)
        }
        if let Some(top_p) = self.top_p {
            body["top_p"] = json!(top_p)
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
    Agents,
    Agent(String),
    Zots(String, u64),
    Models,
    Downloads,
    Devices,
    Generation,
    Computer,
}

/// Operation category used by the root event loop to track concurrent work
/// independently instead of serializing everything behind one foreground flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobKind {
    Exclusive,
    Navigate,
    Refresh,
    Download,
    Generate,
    Voice,
    Dictate,
    Media,
    Desktop,
    Agent,
    Chat,
    Model,
    Search,
    Other,
}

pub enum Job {
    Refresh,
    RescanModels {
        reload_panel: bool,
    },
    Connect(Option<crate::pairing::Connection>),
    RecoverLocal,
    Open(String),
    CloseComputer(String, Option<uuid::Uuid>),
    ResumeComputer(String, Options),
    Sync(String),
    Poll(Poll),
    Cancel(String),
    Search(u64, String),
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
    Controlled(crate::workspace::Action, UnboundedReceiver<Job>),
    Turn(uuid::Uuid, Box<Job>),
    StopTurn(uuid::Uuid),
    UseRecording,
    Mute(bool),
    Voice(crate::domains::voice::types::VoiceJob),
    Stop,
}

impl Job {
    pub fn is_exclusive(&self) -> bool {
        self.kind() == JobKind::Exclusive
    }

    pub fn kind(&self) -> JobKind {
        use crate::workspace::Action as A;
        match self {
            Job::Connect(_) | Job::RecoverLocal => JobKind::Exclusive,
            Job::RescanModels { reload_panel: true } => JobKind::Navigate,
            Job::Refresh | Job::RescanModels { .. } => JobKind::Refresh,
            Job::Search(..) => JobKind::Search,
            Job::Open(_) | Job::Sync(_) | Job::Cancel(_) => JobKind::Navigate,
            Job::Send { .. } | Job::Regenerate { .. } | Job::ResumeComputer(..) => JobKind::Chat,
            Job::Turn(_, job) => job.kind(),
            Job::Work(action) | Job::Controlled(action, _) => match action {
                A::Claim(..)
                | A::Reconnect(_)
                | A::CheckInvite(_)
                | A::CheckCode(..)
                | A::Forget(_)
                | A::Configure(_)
                | A::Profile(..) => JobKind::Exclusive,
                A::Visit(_) => JobKind::Navigate,
                A::Load(_) | A::LoadAgent(..) | A::Unload | A::ConfirmModel(_) => JobKind::Model,
                A::Download(..) | A::Transfer(..) | A::CancelBuild(_) => JobKind::Download,
                A::ModelManage(crate::domains::models::requests::Edit::HubDownload(..))
                | A::ModelManage(crate::domains::models::requests::Edit::ClearFinished) => {
                    JobKind::Download
                }
                A::Generate(..) | A::CancelGenerate => JobKind::Generate,
                A::Preview(_) | A::PlayVideo(_) | A::OpenExternalVideo(_) | A::Save(..) => {
                    JobKind::Media
                }
                A::Desktop(..)
                | A::ResumeDesktop(..)
                | A::StartBrowser(..)
                | A::StartComputerTarget { .. }
                | A::BrowserTask(..)
                | A::Suggest(..)
                | A::RefreshPreview(..)
                | A::Submit(..)
                | A::DirectInput(..)
                | A::SaveComputerMemory(..)
                | A::ClearComputerMemories(..)
                | A::Review(..)
                | A::StopComputer(_)
                | A::DeleteComputer(_)
                | A::Permissions
                | A::RevokeDesktop
                | A::SetupInputGuard
                | A::RequestComputerOsPermissions
                | A::ComputerSetupInstall(..)
                | A::ComputerSetupCancel(_)
                | A::ComputerTransfer(..)
                | A::SetComputerPermission(..) => JobKind::Desktop,
                A::Voice(crate::domains::voice::types::VoiceAction::Start(_)) => JobKind::Voice,
                A::Voice(_) => JobKind::Voice,
                A::Dictate(_) | A::Transcribe(_) => JobKind::Dictate,
                A::Run(..)
                | A::CancelRun(..)
                | A::AnswerQuestion(..)
                | A::ManageSubagent { .. }
                | A::CreateAgent(..)
                | A::Decide(..)
                | A::Resume(..)
                | A::DeleteAgent(..)
                | A::CompactAgent(_)
                | A::ForkAgent(_)
                | A::UndoAgent(..)
                | A::SetAgentModel(..)
                | A::AgentPermission(..)
                | A::ApplyAgentWorktree(_) => JobKind::Agent,
                _ => JobKind::Other,
            },
            Job::CloseComputer(..)
            | Job::StopTurn(_)
            | Job::Poll(_)
            | Job::Stop
            | Job::UseRecording
            | Job::Mute(_)
            | Job::Voice(_) => JobKind::Other,
        }
    }

    pub fn operation_key(&self) -> String {
        use crate::workspace::Action as A;
        match self {
            Job::Work(A::Visit(page)) => format!("visit:{page:?}"),
            Job::Work(A::Download(kind, id)) => format!("download:{kind}:{id}"),
            Job::Work(A::Transfer(src, dst)) => format!("transfer:{src}:{dst}"),
            Job::Work(A::Generate(kind, ..)) => format!("generate:{kind}"),
            Job::Work(A::Voice(_)) => "voice".into(),
            Job::Work(A::Dictate(_)) => "dictate".into(),
            Job::Work(A::Desktop(..)) => "desktop".into(),
            Job::Work(A::Preview(_)) => "preview".into(),
            Job::Work(A::PlayVideo(_)) => "video".into(),
            Job::Open(id) => format!("open:{id}"),
            Job::Sync(id) | Job::Cancel(id) => format!("chat-sync:{id}"),
            Job::RescanModels { reload_panel: true } => "visit:Models".into(),
            Job::Refresh | Job::RescanModels { .. } => "refresh".into(),
            Job::Search(request, _) => request.to_string(),
            Job::Controlled(action, _) => action_key(action),
            Job::Work(action) => action_key(action),
            Job::Send { chat, .. } | Job::Regenerate { chat, .. } => format!("chat-turn:{chat}"),
            _ => format!("{:?}", self.kind()),
        }
    }
}

/// The computer session a job works on.
fn computer_session(job: &Job) -> Option<&str> {
    use crate::workspace::Action as A;
    match job {
        Job::Work(
            A::BrowserTask(id, _)
            | A::Suggest(id, _)
            | A::RefreshPreview(id, _)
            | A::Submit(id, _)
            | A::Review(id, ..)
            | A::SetComputerPermission(id, ..),
        ) => Some(id),
        _ => None,
    }
}

fn action_key(action: &crate::workspace::Action) -> String {
    use crate::workspace::Action as A;
    match action {
        A::Visit(page) => format!("visit:{page:?}"),
        A::Generate(kind, ..) => format!("generate:{kind}"),
        A::Voice(_) => "voice".into(),
        A::Dictate(_) | A::Transcribe(_) => "dictate".into(),
        A::Desktop(..) | A::ResumeDesktop(..) => "desktop".into(),
        A::StartBrowser(..) | A::StartComputerTarget { .. } | A::BrowserTask(..) => {
            "computer-task".into()
        }
        A::ComputerSetupInstall(..) => "computer-setup-install".into(),
        A::ComputerSetupCancel(_) => "computer-setup-cancel".into(),
        A::ComputerTransfer(..) => "computer-setup-transfer".into(),
        A::RequestComputerOsPermissions => "computer-permissions".into(),
        A::Preview(_) => "preview".into(),
        A::PlayVideo(_) => "video".into(),
        A::OpenExternalVideo(_) => "video-external".into(),
        A::Run(id, ..) => format!("agent-run:{id}"),
        A::CreateAgent(..) => "agent-create".into(),
        A::DeleteAgent(id, _) => format!("agent-delete:{id}"),
        A::Decide(id, run, ..) => format!("agent-approval:{id}:{run}"),
        A::CancelRun(id, run) => format!("agent-cancel:{id}:{run}"),
        A::AnswerQuestion(id, run, ..) => format!("agent-answer:{id}:{run}"),
        A::Download(kind, id) => format!("download:{kind}:{id}"),
        A::Transfer(src, dst) => format!("transfer:{src}:{dst}"),
        A::Configure(_) => "configure".into(),
        A::CancelLoad(_) => "cancel-load".into(),
        _ => "work".into(),
    }
}

#[derive(Clone)]
pub enum TranscriptTarget {
    Chat,
    Agent,
    Attachment(std::path::PathBuf),
}

#[allow(clippy::enum_variant_names)]
pub enum Event {
    Downloads(Vec<Value>),
    ModelResidency(Value),
    /// What the host is doing for the model load in progress.
    ModelProgress(String),
    Invitation(Value, std::sync::Arc<gpui_kit::Image>),
    Devices(Value),
    SupportBundleSaved(std::path::PathBuf),
    Forgotten(String),
    Host(u64, String, Option<crate::pairing::Profile>, Option<String>),
    Turn(u64, uuid::Uuid, Box<Event>),
    /// Event produced by a concurrent background operation. The root drops it
    /// when its connection generation is stale or the operation finished.
    Scoped(u64, u64, Box<Event>),
    OperationFinished(u64, u64, JobKind, String, Result<()>),
    DesktopReview(
        Value,
        std::sync::Arc<gpui_kit::Image>,
        tokio::sync::oneshot::Sender<bool>,
    ),
    VoiceText(String),
    Voice(crate::domains::voice::types::VoiceEvent),
    Transcript(String, TranscriptTarget),
    Preview(String, std::sync::Arc<gpui_kit::Image>),
    GenerationPreview(String, std::sync::Arc<gpui_kit::Image>),
    /// Returned only after a user explicitly started a new interactive task.
    ComputerTaskPanel {
        id: String,
        goal: String,
        created: bool,
        data: Value,
    },
    Video(String, crate::workspace::video::VideoSource),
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
    SelectedThread(String, Vec<Value>),
    StreamThread(String, Vec<Value>),
    ApiKey(Value, String),
    Created(String, String),
    Title(String, String, String, Option<String>),
    Watching(String, bool),
    BrowserResolved(String, Option<String>),
    Snapshot(String, Vec<Value>, bool),
    Matches(u64, String, Vec<Value>),
    MemoryMatches(Value),
    Reasoning(String),
    ChatTool(crate::chat_extras::ToolTrace),
    ChatComputer(
        String,
        ChatComputerProposal,
        tokio::sync::oneshot::Sender<ChatComputerDecision>,
    ),
    ChatComputerResolved(String),
    ChatComputerActive(String, bool),
    ChatComputerSession(String, String, String),
    LiveDevices(u64, Result<Value>),
    LiveSessionAttached(u64, Result<Value>),
    LiveAgentSessions(u64, Vec<Value>),
    LiveActionDone(u64, String, Result<Value>),
    LiveDeviceOp(u64, Result<(String, Option<(String, String)>)>),
    Stats(Value),
    AgentCreated(String),
    AgentList(Vec<Value>),
    ZotCreated(String),
    ZotPoll(
        Value,
        String,
        u64,
        Option<Result<crate::domains::agents::requests::ZotDetail>>,
    ),
    GenerationActivity(Value),
    AgentSent(String, String, Value),
    AgentRunPanel(String, Value, String),
    AgentSnapshot(String, Value),
    AgentEvent(u64, String, String, Value),
    ComputerFrame(u64, String, String),
    ComputerThought(String, Option<String>),
    ComputerSessions(Vec<Value>),
    Polled(Option<String>),
    Removed(String),
    Delta(String),
    ChatLoad(Option<String>),
    ChatPrefill(String),
    Status(String),
    Ready,
    Saved(String),
    StreamFinished(String, Result<()>),
    AgentApprovalDecided(String, String, Result<()>),
    AgentSubmitFailed(String, String),
    #[allow(dead_code)]
    Finished(Result<()>),
}

type Events = UnboundedSender<Event>;

/// Queue checks are independent of the foreground stream and its control channel.
pub struct QueueClient {
    pub default_chat: String,
    pub local_control: bool,
    pub session: Value,
    pub welcome_completed: bool,
    api: std::sync::Arc<Daemon>,
    runtime: tokio::runtime::Handle,
    events: Events,
}

impl QueueClient {
    pub fn api(&self) -> std::sync::Arc<Daemon> {
        self.api.clone()
    }

    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Hand a queued message to the live run. A failure needs no handling: the
    /// message stays queued and is sent when the run ends.
    pub fn steer(&self, session: String, run: String, id: uuid::Uuid, prompt: String) {
        let api = self.api.clone();
        self.runtime.spawn(async move {
            crate::domains::agents::requests::steer(&api, &session, &run, id, &prompt).await
        });
    }

    /// Take back messages the run has not read yet.
    pub fn retract(&self, session: String, run: String, ids: Vec<uuid::Uuid>) {
        let api = self.api.clone();
        self.runtime.spawn(async move {
            for id in ids {
                let _ = crate::domains::agents::requests::retract(&api, &session, &run, id).await;
            }
        });
    }

    /// A turn refreshes the library over a client without desktop authority.
    /// Report what the host allows, or the first reply would end desktop control.
    fn adopt(&mut self, events: &Events, local_control: bool) {
        self.events = events.clone();
        self.local_control = local_control;
    }

    #[cfg(all(test, not(sparkle)))]
    pub(crate) fn fixture(generation: u64, runtime: tokio::runtime::Handle) -> Box<Self> {
        let mut api = Daemon::test_daemon(None);
        api.generation = generation;
        let (events, _) = futures::channel::mpsc::unbounded();
        Box::new(Self {
            default_chat: String::new(),
            local_control: false,
            session: Value::Null,
            welcome_completed: true,
            api: std::sync::Arc::new(api),
            runtime,
            events,
        })
    }
}

pub fn fast_model(stats: &Value) -> bool {
    let ms = stats["decode_duration_ms"].as_f64().unwrap_or_default();
    ms > 0. && stats["completion_tokens"].as_f64().unwrap_or_default() * 1000. >= 20. * ms
}

/// Some models think aloud even with reasoning off. Keep the prompt-based title
/// rather than showing "The user said…" in the sidebar.
fn clean_title(reply: &str) -> Option<String> {
    let reply = reply.rsplit("</think>").next().unwrap_or(reply).trim();
    let title = reply
        .lines()
        .next()?
        .trim_start_matches("Title:")
        .trim_matches(['"', '\'', '*', '#', ' ', '.']);
    let lower = title.to_lowercase();
    let thinking = [
        "the user ",
        "user says",
        "user said",
        "i need to ",
        "i should ",
        "i will ",
        "i'll ",
        "we need to ",
        "we should ",
        "let me ",
        "okay, ",
        "ok, ",
        "alright, ",
    ]
    .iter()
    .any(|opening| lower.starts_with(opening));
    let usable = !title.is_empty()
        && !title.starts_with('<')
        && !thinking
        && title.split_whitespace().count() <= 10
        && title.chars().count() <= 72;
    usable.then(|| title.to_owned())
}

#[test]
fn titles_reject_leaked_reasoning() {
    assert_eq!(
        clean_title("\"Casual Greeting Exchange.\"").as_deref(),
        Some("Casual Greeting Exchange")
    );
    assert_eq!(
        clean_title("<think>hm</think>\nTitle: iPod Data Recovery").as_deref(),
        Some("iPod Data Recovery")
    );
    assert_eq!(
        clean_title("I need to respond to the user. Should be"),
        None
    );
    assert_eq!(
        clean_title("The user said \"sup\" (a casual greeting)"),
        None
    );
    assert_eq!(clean_title("<think>unfinished"), None);
    assert_eq!(clean_title(""), None);
}

/// The question and final answer of a chat's first turn. Tool calls and their
/// results sit between the two, so the turn can be longer than two messages.
pub(crate) fn first_exchange(messages: &[Value]) -> Option<(&Value, &Value)> {
    let [user, rest @ ..] = messages else {
        return None;
    };
    let answer = rest.last()?;
    (user["role"] == "user"
        && rest.iter().all(|message| message["role"] != "user")
        && answer["role"] == "assistant"
        && !text(&answer["content"]).trim().is_empty())
    .then_some((user, answer))
}

#[test]
fn a_first_reply_that_used_tools_can_still_be_titled() {
    let user = json!({"role":"user","content":"What is 2 * 3?"});
    let call = json!({"role":"assistant","content":"","tool_calls":[{"id":"1"}]});
    let result = json!({"role":"tool","content":"6"});
    let answer = json!({"role":"assistant","content":"It is 6."});
    let plain = [user.clone(), answer.clone()];
    assert_eq!(first_exchange(&plain), Some((&user, &answer)));
    let tools = [user.clone(), call.clone(), result, answer.clone()];
    assert_eq!(first_exchange(&tools), Some((&user, &answer)));
    // Unfinished turns and later turns keep the title they have.
    assert_eq!(first_exchange(&[user.clone(), call]), None);
    assert_eq!(
        first_exchange(&[user.clone(), answer.clone(), user.clone(), answer]),
        None
    );
    assert_eq!(first_exchange(&[user]), None);
    assert_eq!(first_exchange(&[]), None);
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
    let title = clean_title(&text(&response["choices"][0]["message"]["content"]))
        .context("The model did not suggest a usable title")?;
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

// HTTP chunks can split a UTF-8 code point. Decode only complete SSE lines.
#[derive(Default)]
pub(crate) struct StreamLines(Vec<u8>);

impl StreamLines {
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        self.0.extend_from_slice(chunk);
    }

    /// What is left after the last complete line, such as a final event the
    /// host sent without a newline.
    pub(crate) fn remainder(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }

    pub(crate) fn next_line(&mut self) -> Option<String> {
        let end = self.0.iter().position(|byte| *byte == b'\n')?;
        let line = String::from_utf8_lossy(&self.0[..end])
            .trim_end_matches('\r')
            .to_owned();
        self.0.drain(..=end);
        Some(line)
    }
}

#[derive(Default)]
struct AgentReplay {
    after: i64,
    interruption: Option<Value>,
}

impl AgentReplay {
    fn line(&mut self, data: &mut String, line: &str) -> Option<Value> {
        if !line.is_empty() {
            if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.trim_start());
            }
            return None;
        }
        let parsed = serde_json::from_str::<Value>(data);
        data.clear();
        let event = parsed.ok()?;
        let sequence = event["sequence"].as_i64()?;
        if sequence <= self.after {
            return None;
        }
        self.after = sequence;
        // Resuming reuses the run id. Only surface an interruption if the
        // stream ends here and the host confirms it is still interrupted.
        if event["type"] == "run-interrupted" {
            self.interruption = Some(event);
            return None;
        }
        self.interruption = None;
        Some(event)
    }
}

// Deliver already-generated text together without crossing reasoning,
// approval or tool boundaries. Live deltas still go straight to the UI.
fn merge_agent_replay(events: &mut Vec<Value>, event: Value) {
    if event["type"] == "text-delta"
        && let Some(last) = events.last_mut()
        && last["type"] == "text-delta"
        && last["channel"] == event["channel"]
        && let Some(delta) = event["delta"].as_str()
        && let Value::String(content) = &mut last["delta"]
    {
        content.push_str(delta);
        last["sequence"] = event["sequence"].clone();
        return;
    }
    events.push(event);
}

fn agent_terminal(kind: &str) -> bool {
    matches!(kind, "run-completed" | "run-failed" | "run-cancelled")
}

pub fn follow_agent_stream(
    client: &QueueClient,
    after: i64,
    through: i64,
    host: u64,
    session: String,
    run: String,
    events: UnboundedSender<Event>,
) -> tokio::task::AbortHandle {
    let api = client.api.clone();
    client
        .runtime
        .spawn(async move {
            let mut replay = AgentReplay {
                after,
                interruption: None,
            };
            let mut catchup = Vec::new();
            let mut failures: u32 = 0;
            loop {
                if events.is_closed() {
                    return;
                }
                let path = match crate::workspace::segment(&session).and_then(|s| {
                    crate::workspace::segment(&run)
                        .map(|r| format!("{}/{s}/runs/{r}/events", crate::workspace::AGENTS))
                }) {
                    Ok(path) => path,
                    Err(_) => return,
                };
                let response = checked(
                    api.request(Method::GET, &path)
                        .query(&[("after", replay.after.to_string())])
                        .header("accept", "text/event-stream"),
                )
                .await;
                let mut response = match response {
                    Ok(response) => response,
                    Err(error) if run_gone(&error) => return,
                    Err(_) => {
                        failures = failures.saturating_add(1);
                        tokio::time::sleep(retry_delay(failures)).await;
                        continue;
                    }
                };
                let mut buffer = StreamLines::default();
                let mut data = String::new();
                let mut received = false;

                // Daemons send a heartbeat every ten seconds. Resume from the
                // last complete event when a remote connection silently stalls.
                while let Ok(Ok(Some(chunk))) =
                    tokio::time::timeout(std::time::Duration::from_secs(30), response.chunk()).await
                {
                    buffer.push(&chunk);
                    while let Some(line) = buffer.next_line() {
                        let Some(value) = replay.line(&mut data, &line) else {
                            continue;
                        };
                        received = true;
                        if replay.after <= through {
                            merge_agent_replay(&mut catchup, value);
                            if replay.after < through {
                                continue;
                            }
                        } else {
                            catchup.push(value);
                        }
                        for event in catchup.drain(..) {
                            let terminal = agent_terminal(&text(&event["type"]));
                            if events
                                .unbounded_send(Event::AgentEvent(
                                    host,
                                    session.clone(),
                                    run.clone(),
                                    event,
                                ))
                                .is_err()
                                || terminal
                            {
                                return;
                            }
                        }
                    }
                }

                let status_path = match (
                    crate::workspace::segment(&session),
                    crate::workspace::segment(&run),
                ) {
                    (Ok(s), Ok(r)) => format!("{}/{s}/runs/{r}", crate::workspace::AGENTS),
                    _ => return,
                };
                if let Some(event) = replay.interruption.as_ref()
                    && let Ok(status) = crate::workspace::get(&api, &status_path).await
                    && interrupted_run(&status)
                {
                    let _ =
                        events.unbounded_send(Event::AgentEvent(host, session, run, event.clone()));
                    return;
                }
                if received {
                    failures = 0;
                } else {
                    // Nothing new: a run that has finished, or is gone, has
                    // nothing more to send.
                    match crate::workspace::get(&api, &status_path).await {
                        Ok(status) if !occupied_run(&status) => return,
                        Ok(_) => failures = 0,
                        Err(error) if run_gone(&error) => return,
                        Err(_) => failures = failures.saturating_add(1),
                    }
                }
                // A dropped connection may have lost the final event. Replay from
                // the last complete sequence even when the host already finished.
                tokio::time::sleep(retry_delay(failures.max(1))).await;
            }
        })
        .abort_handle()
}

/// The run was deleted, or this app's key is no longer accepted: asking
/// again will not change the answer.
fn run_gone(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    ["401 ", "403 ", "404 "]
        .iter()
        .any(|status| message.starts_with(status))
}

/// One second, doubling with each failure in a row, up to thirty.
fn retry_delay(failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs((1u64 << failures.saturating_sub(1).min(5)).min(30))
}

pub fn follow_computer_stream(
    client: &QueueClient,
    host: u64,
    session: String,
    events: UnboundedSender<Event>,
) -> tokio::task::AbortHandle {
    let api = client.api.clone();
    client
        .runtime
        .spawn(async move {
            let path = match crate::workspace::segment(&session) {
                Ok(s) => format!("/api/v1/computer/sessions/{s}/stream"),
                Err(_) => return,
            };
            let mut failures: u32 = 0;
            loop {
                let response = checked(
                    api.request(Method::GET, &path)
                        .header("accept", "text/event-stream"),
                )
                .await;
                let mut response = match response {
                    Ok(response) => response,
                    Err(error) => {
                        let lower = format!("{error:#}").to_ascii_lowercase();
                        if lower.contains("does not exist")
                            || lower.contains("unknown computer session")
                            || lower.contains("session stopped")
                            || lower.contains("remote computer use is off")
                            || lower.contains("unauthorized")
                            || lower.contains("forbidden")
                        {
                            return;
                        }
                        failures = failures.saturating_add(1);
                        if failures > 12 {
                            return;
                        }
                        let delay = (1u64 << failures.min(3)).min(5);
                        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                        continue;
                    }
                };
                failures = 0;
                let mut buffer = StreamLines::default();
                while let Some(chunk) = response.chunk().await.ok().flatten() {
                    buffer.push(&chunk);
                    while let Some(line) = buffer.next_line() {
                        if let Some(data) = line.strip_prefix("data:") {
                            let data = data.trim();
                            if !data.is_empty()
                                && events
                                    .unbounded_send(Event::ComputerFrame(
                                        host,
                                        session.clone(),
                                        data.to_owned(),
                                    ))
                                    .is_err()
                            {
                                return;
                            }
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
        .abort_handle()
}

pub fn active_run(run: &Value) -> bool {
    matches!(
        run["status"].as_str(),
        Some("running" | "awaiting-approval")
    )
}

pub fn interrupted_run(run: &Value) -> bool {
    run["status"] == "interrupted"
}

pub fn occupied_run(run: &Value) -> bool {
    active_run(run) || interrupted_run(run)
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
    (message_text(content), files)
}

pub(crate) fn message_text(content: &Value) -> String {
    let Some(parts) = content.as_array() else {
        return text(content);
    };
    parts
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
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
    let mut screenshots = 0;
    let mut messages: Vec<_> = history
        .iter()
        .rev()
        .filter(|m| m["status"] != "superseded" && m["metadata"]["generated_media_display"] != true)
        .map(|m| {
            let mut item = json!({"role":m["role"],"content":m["content"]});
            if is_computer_screenshot(m) {
                screenshots += 1;
                if screenshots > 3 {
                    item["content"] = json!(format!(
                        "{COMPUTER_SCREENSHOT_NOTE} (An older screenshot, no longer shown.)"
                    ));
                }
            }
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
        .collect();
    messages.reverse();
    complete_interrupted_tool_calls(messages)
}

fn complete_interrupted_tool_calls(messages: Vec<Value>) -> Vec<Value> {
    let mut result = Vec::with_capacity(messages.len());
    let mut pending = Vec::new();
    for message in messages {
        if message["role"] == "tool" {
            pending.retain(|id| id != &message["tool_call_id"]);
        } else {
            result.extend(pending.drain(..).map(cancelled_computer_result));
        }
        if let Some(calls) = message["tool_calls"].as_array()
            && message["role"] == "assistant"
            && calls
                .iter()
                .any(|call| call["function"]["name"] == "computer_use")
        {
            pending.extend(
                calls
                    .iter()
                    .filter_map(|call| call["id"].as_str().map(|id| json!(id))),
            );
        }
        result.push(message);
    }
    result.extend(pending.into_iter().map(cancelled_computer_result));
    result
}

fn cancelled_computer_result(id: Value) -> Value {
    json!({"role":"tool","content":"Error: Computer Use was stopped.","tool_call_id":id})
}

pub async fn refresh(api: &Daemon, events: &Events) -> Result<()> {
    events.unbounded_send(library(api, events, false).await?)?;
    Ok(())
}

async fn library(api: &Daemon, events: &Events, rescan: bool) -> Result<Event> {
    crate::configure::hand_over_capability_overrides(api).await;
    let (chats, models, jobs, modes, default_chat, session, welcome) = tokio::join!(
        api.list(CHATS),
        api.list(if rescan {
            "/v1/models?refresh=true"
        } else {
            "/v1/models"
        }),
        api.list("/api/v1/models/downloads"),
        crate::workspace::visit(api, &crate::workspace::Page::Modes),
        crate::workspace::preferences::default_chat(api),
        crate::workspace::get(api, "/api/v1/auth/session"),
        crate::workspace::get(api, "/api/v1/preferences/welcome")
    );
    let downloads = download_list(api, jobs)?;
    Ok(Event::Library(
        chats?,
        models?,
        downloads,
        modes.unwrap_or_default(),
        api.preference_scope(),
        Box::new(QueueClient {
            default_chat,
            local_control: api.has_local_control(),
            session: session.unwrap_or(Value::Null),
            welcome_completed: welcome
                .ok()
                .and_then(|v| v["completed"].as_bool())
                .unwrap_or(false),
            api: std::sync::Arc::new(api.background_client()),
            runtime: tokio::runtime::Handle::current(),
            events: events.clone(),
        }),
    ))
}

fn download_list(api: &Daemon, jobs: Result<Vec<Value>>) -> Result<Vec<Value>> {
    match jobs {
        Err(e) if e.downcast_ref::<reqwest::Error>().is_none() && !api.is_local() => Ok(vec![]),
        other => other,
    }
}

pub async fn open(api: &Daemon, events: &Events, id: &str) -> Result<()> {
    load_thread(api, events, id, Event::Thread).await
}

async fn load_thread(
    api: &Daemon,
    events: &Events,
    id: &str,
    thread_event: fn(String, Vec<Value>) -> Event,
) -> Result<()> {
    let active = active_turn(api, id).await?;
    let messages = api.list(&format!("{CHATS}/{id}/messages")).await?;

    events.unbounded_send(thread_event(id.to_owned(), messages))?;
    events.unbounded_send(Event::Watching(id.into(), active))?;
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
    let messages = response
        .error_for_status()?
        .json::<crate::daemon::ListResponse>()
        .await?
        .data;
    events.unbounded_send(Event::Snapshot(id.into(), messages, active))?;
    Ok(())
}

async fn cancel(api: &Daemon, id: &str) -> Result<()> {
    checked(api.request(Method::POST, &format!("{CHATS}/{id}/turn/cancel"))).await?;
    Ok(())
}

#[derive(Default)]
struct Round {
    calls: Vec<Value>,
    saved: Vec<Value>,
}

#[cfg(test)]
fn frame(line: &[u8], events: &Events, answer: &mut String) -> Result<bool> {
    round_frame(line, events, answer, &mut Round::default())
}

pub(crate) fn prefill_label(progress: &Value) -> Option<String> {
    let total = progress["total"].as_u64().filter(|n| *n > 0)?;
    // llama.cpp includes reused tokens in processed.
    let done = progress["processed"].as_u64()?.min(total);
    let percent = u128::from(done) * 100 / u128::from(total);
    Some(format!(
        "Prefill {percent}% · {} / {}",
        crate::format_count(done),
        crate::format_count(total)
    ))
}

fn round_frame(
    line: &[u8],
    events: &Events,
    answer: &mut String,
    round: &mut Round,
) -> Result<bool> {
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
    let mut v: Value = serde_json::from_str(data)?;
    if let Some(msg) = v["error"]["message"].as_str() {
        return Err(crate::daemon::host_error(msg.to_owned(), &v));
    }
    if v["choices"][0]["finish_reason"] == "tool_calls"
        && let Value::Array(calls) = v["choices"][0]["delta"]["tool_calls"].take()
    {
        round.calls = calls;
    }
    if let Value::Array(saved) = v["brazier"]["saved_messages"].take() {
        round.saved = saved;
    }
    if let Some(label) = prefill_label(&v["brazier"]["prefill"]) {
        events.unbounded_send(Event::ChatPrefill(label))?;
    }
    let load = &v["brazier"]["load"];
    if load["phase"] == "ready" {
        events.unbounded_send(Event::ChatLoad(None))?;
    } else if let Some(msg) = load["message"].as_str() {
        events.unbounded_send(Event::ChatLoad(Some(msg.into())))?
    }
    if let Some(t) = v["choices"][0]["delta"]["reasoning_content"].as_str() {
        events.unbounded_send(Event::Reasoning(t.into()))?;
    }
    let tool = &v["brazier"]["tool_call"];
    if let Some(name) = tool["name"].as_str() {
        events.unbounded_send(Event::ChatTool(crate::chat_extras::ToolTrace {
            call_id: text(&tool["id"]),
            name: name.into(),
            args: text(&tool["arguments"]),
            result: text(&tool["output"]),
            is_error: tool["is_error"] == true,
            media: Vec::new(),
        }))?;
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

#[allow(clippy::too_many_arguments)]
async fn stream_cancelable(
    api: &Daemon,
    computer_api: Option<&Daemon>,
    sessions: &ChatComputerSession,
    events: &Events,
    id: &str,
    model: &str,
    history: &[Value],
    options: &Options,
    resume: Option<InterruptedApproval>,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    if let Some(computer_api) =
        computer_api.filter(|_| !options.private && !options.chat_computer.is_empty())
    {
        let mut slot = sessions.lock().await;
        let key = (
            api.preference_scope(),
            id.to_owned(),
            options.chat_computer.clone(),
        );
        let journal = approval_journal(&key.0, id)?;
        let mut computer = if resume.is_none() {
            slot.take_matching(&key).unwrap_or_default()
        } else {
            ComputerTurn::default()
        };
        if let Some((old_key, mut old)) = slot.0.take() {
            old.close(computer_api).await;
            let _ = events.unbounded_send(Event::ChatComputerActive(old_key.1, false));
        }
        if let Some(approval) = &resume {
            computer = ComputerTurn::resumed(approval)?;
            computer.close(computer_api).await;
        }
        let (result, interrupted) = tokio::select! {
            biased;
            outcome = &mut *cancel_rx => {
                (Ok(()), Some(outcome.is_ok()))
            }
            result = computer.run(api, computer_api, events, id, model, history, options, &journal, resume.as_ref()) => (result, None),
        };
        computer.release_desktop(computer_api).await;
        let safety_stopped = result
            .as_ref()
            .is_err_and(|error| error.is::<DesktopSafetyStopped>());
        let cancelled = interrupted == Some(true);
        if interrupted.is_some() || safety_stopped {
            computer.close(computer_api).await;
        }
        let live = !computer.sessions.is_empty();
        if live {
            slot.0 = Some((key, computer));
        }
        let _ = events.unbounded_send(Event::ChatComputerActive(id.into(), live));
        if cancelled || safety_stopped {
            options.chat_computer_grants.forget(id);
        }
        if cancelled {
            let _ = cancel(api, id).await;
        }
        let _ = events.unbounded_send(Event::ChatComputerResolved(id.into()));
        if cancelled || safety_stopped {
            discard_interrupted(api, id, &journal).await?;
        }
        return result;
    }
    tokio::select! {
        biased;
        _ = &mut *cancel_rx => {
            if !options.private { cancel(api, id).await?; }
            Ok(())
        }
        result = stream_round(api, events, id, model, history, options) => result.map(|_| ()),
    }
}

async fn stream_round(
    api: &Daemon,
    events: &Events,
    id: &str,
    model: &str,
    history: &[Value],
    options: &Options,
) -> Result<Round> {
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
    if !options.chat_computer.is_empty() && !options.private {
        request = request.header("x-brazier-persist-client-tool-calls", "1");
    }
    let body = options.body(model, history, id, parent);
    let mut response = checked(request.json(&body)).await?;
    let mut answer = String::new();
    events.unbounded_send(Event::Ready)?;
    let mut pending = Vec::new();
    let mut round = Round::default();
    loop {
        let Some(bytes) = response.chunk().await? else {
            bail!("Reply stream interrupted.")
        };
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let finished = round_frame(&pending, events, &mut answer, &mut round)?;
                if finished {
                    if options.private {
                        let mut messages = history.to_vec();
                        messages.push(json!({"id":uuid::Uuid::new_v4(),"parent_id":parent,"role":"assistant","content":answer,"model":model}));
                        events.unbounded_send(Event::StreamThread(id.into(), messages))?;
                    }
                    return Ok(round);
                }
                pending.clear();
            }
        }
    }
}

#[derive(Default)]
struct ComputerTurn {
    /// The session on each target used so far.
    sessions: HashMap<String, String>,
    overlay: Option<SafetyOverlay>,
}

type ChatComputerKey = (String, String, Vec<&'static str>);
type ChatComputerSession = std::sync::Arc<tokio::sync::Mutex<ChatComputerSlot>>;

#[derive(Default)]
struct ChatComputerSlot(Option<(ChatComputerKey, ComputerTurn)>);

impl ChatComputerSlot {
    fn take_matching(&mut self, key: &ChatComputerKey) -> Option<ComputerTurn> {
        if self.0.as_ref().is_some_and(|(existing, _)| existing == key) {
            self.0.take().map(|(_, computer)| computer)
        } else {
            None
        }
    }

    fn take_chat(&mut self, scope: &str, chat: &str) -> Option<ComputerTurn> {
        if self
            .0
            .as_ref()
            .is_some_and(|(key, _)| key.0 == scope && key.1 == chat)
        {
            self.0.take().map(|(_, computer)| computer)
        } else {
            None
        }
    }
}

pub(crate) fn approval_journal(scope: &str, chat: &str) -> Result<ApprovalJournal> {
    ApprovalJournal::new(&brazier_protocol::desktop::default_data_dir(), scope, chat)
}

impl ComputerTurn {
    /// The session an approval was waiting in when Brazier closed.
    fn resumed(approval: &InterruptedApproval) -> Result<Self> {
        let session = crate::workspace::segment(&approval.session)?;
        Ok(Self {
            sessions: [(approval.target.clone(), session.to_owned())].into(),
            overlay: None,
        })
    }

    async fn release_desktop(&mut self, api: &Daemon) {
        if self.overlay.take().is_some()
            && let Some(id) = self.sessions.get("desktop")
            && checked(
                api.request(Method::POST, &format!("{COMPUTER}/{id}/safety-authority"))
                    .timeout(std::time::Duration::from_secs(3))
                    .json(&json!({"active":false})),
            )
            .await
            .is_err()
        {
            self.close(api).await;
        }
    }

    async fn close(&mut self, api: &Daemon) {
        self.overlay = None;
        for (_, id) in self.sessions.drain() {
            let _ = checked(
                api.request(Method::POST, &format!("{COMPUTER}/{id}/stop"))
                    .timeout(std::time::Duration::from_secs(3)),
            )
            .await;
            let _ = checked(
                api.request(Method::DELETE, &format!("{COMPUTER}/{id}"))
                    .timeout(std::time::Duration::from_secs(5)),
            )
            .await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &mut self,
        api: &Daemon,
        computer_api: &Daemon,
        events: &Events,
        chat: &str,
        model: &str,
        history: &[Value],
        options: &Options,
        journal: &ApprovalJournal,
        resume: Option<&InterruptedApproval>,
    ) -> Result<()> {
        let settings = if api.is_local() {
            crate::workspace::get(api, "/api/v1/runtime/settings").await?
        } else {
            crate::workspace::get(api, "/api/v1/agent/capabilities")
                .await
                .unwrap_or_default()
        };
        let limit = settings["max_tool_rounds"].as_u64().unwrap_or(u64::MAX);
        let mut options = options.clone();
        let targets = options.chat_computer.clone();
        let mut history = history.to_vec();
        let mut interrupted = resume
            .map(|approval| pending_calls(&history, approval))
            .transpose()?;
        for index in 0..=limit {
            if index == limit && interrupted.is_none() {
                options.chat_computer.clear();
            }
            let restoring = interrupted.is_some();
            let round = if let Some(calls) = interrupted.take() {
                Round {
                    calls,
                    saved: vec![],
                }
            } else {
                until_overlay_stops(
                    &mut self.overlay,
                    stream_round(api, events, chat, model, &history, &options),
                )
                .await??
            };
            if round.calls.is_empty() || index == limit && !restoring {
                return Ok(());
            }
            anyhow::ensure!(
                restoring || !round.saved.is_empty(),
                "The host did not save the Computer Use proposal"
            );
            history.extend(round.saved);
            events.unbounded_send(Event::StreamThread(chat.into(), history.clone()))?;
            let assistant = if let Some(approval) = resume.filter(|_| restoring) {
                approval.assistant.clone()
            } else {
                history
                    .iter()
                    .rev()
                    .find(|message| {
                        message["role"] == "assistant" && message["tool_calls"].is_array()
                    })
                    .context("Missing saved assistant proposal")?["id"]
                    .as_str()
                    .context("Missing assistant message ID")?
                    .to_owned()
            };
            let mut screenshots = Vec::new();
            for (index, call) in round.calls.into_iter().enumerate() {
                let call_id = call["id"].as_str().context("Missing tool call ID")?;
                let local_config = computer::ChatComputerConfig::load(
                    &brazier_protocol::desktop::default_data_dir(),
                );
                // The proposal says where the interrupted action was to run.
                let interrupted_target = resume
                    .filter(|_| restoring && index == 0)
                    .map(|approval| approval.target.as_str());
                let target = match computer::call_target(&call, &targets, interrupted_target) {
                    Ok(target) => target,
                    Err(error) => {
                        append_tool_context(
                            api,
                            chat,
                            &mut history,
                            json!({"role":"tool","content":format!("Error: {error}"),"tool_call_id": call_id}),
                        )
                        .await?;
                        continue;
                    }
                };
                let trusted = !restoring
                    && computer_api.has_local_control()
                    && local_config.as_ref().is_ok_and(|config| {
                        config.allows(target)
                            && (config.without_asking
                                || options.chat_computer_grants.allows(target, chat))
                    });
                let restore_browser = restoring && target == "browser";
                let outcome = if restore_browser && index != 0 {
                    Err(anyhow::anyhow!(
                        "The browser restarted. This queued action was not run."
                    ))
                } else if local_config.is_ok_and(|config| config.allows(target)) {
                    self.action(
                        computer_api,
                        api,
                        events,
                        chat,
                        model,
                        target,
                        &call,
                        trusted,
                        &options.chat_computer_grants,
                        journal,
                        &assistant,
                        restore_browser,
                    )
                    .await
                } else {
                    Err(anyhow::anyhow!(
                        "Computer Use is no longer enabled for this target"
                    ))
                };
                let (output, screenshot) = match outcome {
                    Ok(outcome) => outcome,
                    Err(error) if error.is::<DesktopSafetyStopped>() => return Err(error),
                    Err(error) if error.is::<ApprovalInterrupted>() => return Err(error),
                    Err(error) => (format!("Error: {error}"), None),
                };
                append_tool_context(
                    api,
                    chat,
                    &mut history,
                    json!({"role":"tool","content":output,"tool_call_id": call_id}),
                )
                .await?;
                if let Some(mut screenshot) = screenshot {
                    screenshot["brazier_blob"]["call_id"] = json!(call_id);
                    screenshots.push(screenshot);
                }
            }
            for screenshot in screenshots {
                append_tool_context(
                    api,
                    chat,
                    &mut history,
                    json!({"role":"user","content":[
                        {"type":"text","text": COMPUTER_SCREENSHOT_NOTE}, screenshot
                    ]}),
                )
                .await?;
            }
            events.unbounded_send(Event::StreamThread(chat.into(), history.clone()))?;
            if index == limit {
                options.chat_computer.clear();
                return until_overlay_stops(
                    &mut self.overlay,
                    stream_round(api, events, chat, model, &history, &options),
                )
                .await?
                .map(|_| ());
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn action(
        &mut self,
        api: &Daemon,
        chat_api: &Daemon,
        events: &Events,
        chat: &str,
        model: &str,
        target: &'static str,
        call: &Value,
        trusted: bool,
        grants: &ChatComputerGrants,
        journal: &ApprovalJournal,
        assistant: &str,
        restore_browser: bool,
    ) -> Result<(String, Option<Value>)> {
        let action = chat_computer_action(call, target, restore_browser)?;
        // This runs a command as the person, so no standing permission covers it.
        let trusted = trusted && !matches!(action, ComputerAction::LaunchApp { .. });
        let action_json = serde_json::to_value(&action)?;
        if !self.sessions.contains_key(target) {
            let session = computer::create_session(api, model, target).await?;
            self.sessions.insert(target.to_owned(), session);
        }
        let id = self.sessions[target].as_str();
        if target != "desktop" {
            let _ = events.unbounded_send(Event::ChatComputerSession(
                chat.to_owned(),
                target.to_owned(),
                id.to_owned(),
            ));
        }
        let base = format!("{COMPUTER}/{id}");
        let pending = InterruptedApproval {
            target: target.into(),
            session: id.into(),
            assistant: assistant.into(),
            call: call["id"]
                .as_str()
                .context("Missing client action ID")?
                .into(),
        };
        let requires_approval = action.requires_approval(ComputerPermissionMode::Ask);
        if !requires_approval && !trusted {
            let location = json!({
                "kind": target,
            });
            let decision = ask_computer(
                events,
                chat,
                target,
                &action_json,
                &location,
                &mut self.overlay,
                journal,
                &pending,
                restore_browser,
            )
            .await?;
            check_computer_decision(decision, restore_browser)?;
            if decision == ChatComputerDecision::Session {
                grants.allow(target, chat);
            }
        }
        if target == "desktop" && self.overlay.is_none() {
            let overlay = SafetyOverlay::start().await?;
            checked(
                api.local_request(&format!("{base}/safety-authority"))?
                    .json(&json!({"active":true})),
            )
            .await?;
            self.overlay = Some(overlay);
        }
        let exec = computer::post(
            api,
            "/api/v1/computer/exec",
            json!({"session_id":id,"action":action}),
        );
        let mut result = until_overlay_stops(&mut self.overlay, exec).await??;
        let needs_approval = result["needs_approval"] == true;
        anyhow::ensure!(
            !requires_approval
                || needs_approval
                || !matches!(result["status"].as_str(), Some("ok" | "finished")),
            "Computer Use approval was not returned by the host"
        );
        if needs_approval {
            let decision = if trusted {
                ChatComputerDecision::Once
            } else {
                ask_computer(
                    events,
                    chat,
                    target,
                    &action_json,
                    &result["execution_location"],
                    &mut self.overlay,
                    journal,
                    &pending,
                    false,
                )
                .await?
            };
            let allowed = decision != ChatComputerDecision::Deny;
            if allowed && !trusted && target == "desktop" {
                events.unbounded_send(Event::Status(
                    "Switch back to the target window. Executing in 4 seconds…".into(),
                ))?;
                until_overlay_stops(
                    &mut self.overlay,
                    tokio::time::sleep(std::time::Duration::from_secs(4)),
                )
                .await?;
            }
            result =
                until_overlay_stops(&mut self.overlay, computer::review(api, &result, allowed))
                    .await??;
            if !allowed {
                bail!("The user declined this action. Do not retry it.");
            }
            if decision == ChatComputerDecision::Session {
                grants.allow(target, chat);
            }
        }
        anyhow::ensure!(
            matches!(result["status"].as_str(), Some("ok" | "finished")),
            "Action stopped: {}",
            text(&result["message"])
        );
        if !result["screenshot_base64"].is_string()
            && let Ok(shot) = until_overlay_stops(
                &mut self.overlay,
                computer::post(api, &format!("{base}/screenshot"), json!({})),
            )
            .await?
        {
            result["screenshot_base64"] = shot["screenshot_base64"].clone();
            result["mime_type"] = shot["mime_type"].clone();
        }
        let screenshot = if let (Some(encoded), Some(mime @ ("image/png" | "image/jpeg"))) = (
            result["screenshot_base64"].as_str(),
            result["mime_type"].as_str(),
        ) {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
            let name = if mime == "image/png" {
                "screenshot.png"
            } else {
                "screenshot.jpg"
            };
            Some(
                until_overlay_stops(
                    &mut self.overlay,
                    attachment_part(chat_api, false, model, name, mime, &bytes),
                )
                .await??,
            )
        } else {
            None
        };
        let mut output = if restore_browser {
            "The browser restarted. The original action was not run. Re-plan from the new browser state, not from earlier screenshots or coordinates.".to_owned()
        } else if action_json["type"] == "screenshot" {
            "Screenshot taken.".to_owned()
        } else {
            "Done.".to_owned()
        };
        let page = ["title", "url"]
            .into_iter()
            .filter_map(|key| result[key].as_str().filter(|value| !value.is_empty()))
            .collect::<Vec<_>>()
            .join(" · ");
        if !page.is_empty() {
            output.push_str(&format!(" Now showing: {page}."));
        }
        output.push_str(if screenshot.is_some() {
            " The screenshot follows."
        } else {
            " No screenshot could be taken."
        });
        Ok((output, screenshot))
    }
}

fn chat_computer_action(
    call: &Value,
    target: &str,
    restore_browser: bool,
) -> Result<ComputerAction> {
    if restore_browser {
        Ok(ComputerAction::Screenshot)
    } else {
        computer::parse_action(call, target)
    }
}

fn check_computer_decision(decision: ChatComputerDecision, restore_browser: bool) -> Result<()> {
    if decision == ChatComputerDecision::Deny {
        if restore_browser {
            bail!(
                "The user declined a fresh screenshot after the browser restarted. The original action was not run or reviewed. Do not retry the screenshot or replay the old action."
            );
        }
        bail!("The user declined this action. Do not retry it.");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn ask_computer(
    events: &Events,
    chat: &str,
    target: &'static str,
    action: &Value,
    location: &Value,
    overlay: &mut Option<SafetyOverlay>,
    journal: &ApprovalJournal,
    pending: &InterruptedApproval,
    restore_browser: bool,
) -> Result<ChatComputerDecision> {
    journal.save(pending)?;
    let (send, receive) = tokio::sync::oneshot::channel();
    events.unbounded_send(Event::ChatComputer(
        chat.into(),
        ChatComputerProposal {
            action: action.clone(),
            target,
            location: location.clone(),
            restore_browser,
        },
        send,
    ))?;
    let response = until_overlay_stops(overlay, receive).await;
    events.unbounded_send(Event::ChatComputerResolved(chat.into()))?;
    let response = response?.map_err(|_| ApprovalInterrupted)?;
    journal.clear()?;
    Ok(response)
}

#[derive(Debug)]
struct ApprovalInterrupted;

impl std::fmt::Display for ApprovalInterrupted {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("Computer Use approval was interrupted")
    }
}

impl std::error::Error for ApprovalInterrupted {}

fn pending_calls(history: &[Value], approval: &InterruptedApproval) -> Result<Vec<Value>> {
    let index = history
        .iter()
        .position(|message| message["id"] == approval.assistant && message["role"] == "assistant")
        .context("The interrupted proposal is no longer on the active branch")?;
    let tail = &history[index + 1..];
    anyhow::ensure!(
        tail.iter().all(|message| message["source"] == "tool"
            && (message["role"] == "tool" || is_computer_screenshot(message))),
        "The conversation has already continued past the interrupted proposal"
    );
    let calls = history[index]["tool_calls"]
        .as_array()
        .context("Missing saved client tool calls")?;
    let unanswered: Vec<_> = calls
        .iter()
        .filter(|call| {
            !tail
                .iter()
                .any(|message| message["role"] == "tool" && message["tool_call_id"] == call["id"])
        })
        .cloned()
        .collect();
    anyhow::ensure!(
        unanswered
            .first()
            .is_some_and(|call| call["id"] == approval.call),
        "The interrupted action is no longer pending"
    );
    Ok(unanswered)
}

async fn discard_interrupted(api: &Daemon, chat: &str, journal: &ApprovalJournal) -> Result<()> {
    let Some(approval) = journal.load()? else {
        return Ok(());
    };
    let mut history = branch(&api.list(&format!("{CHATS}/{chat}/messages")).await?, None);
    if let Ok(calls) = pending_calls(&history, &approval) {
        for call in calls {
            append_tool_context(
                api,
                chat,
                &mut history,
                cancelled_computer_result(call["id"].clone()),
            )
            .await?;
        }
    }
    journal.clear()?;
    Ok(())
}

async fn until_overlay_stops<T>(
    overlay: &mut Option<SafetyOverlay>,
    future: impl std::future::Future<Output = T>,
) -> Result<T> {
    if let Some(overlay) = overlay {
        tokio::select! {
            biased;
            _ = overlay.stopped() => Err(DesktopSafetyStopped.into()),
            value = future => Ok(value),
        }
    } else {
        Ok(future.await)
    }
}

#[derive(Debug)]
struct DesktopSafetyStopped;

impl std::fmt::Display for DesktopSafetyStopped {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("Desktop safety overlay stopped")
    }
}

impl std::error::Error for DesktopSafetyStopped {}

const COMPUTER_SCREENSHOT_NOTE: &str =
    "[Automatic note from Brazier, not written by the user] Screenshot after the computer action.";

pub(crate) fn is_computer_screenshot(message: &Value) -> bool {
    message["role"] == "user"
        && message["source"] == "tool"
        && message["content"][0]["text"] == COMPUTER_SCREENSHOT_NOTE
}

async fn append_tool_context(
    api: &Daemon,
    chat: &str,
    history: &mut Vec<Value>,
    mut body: Value,
) -> Result<()> {
    body["parent_id"] = history.last().context("Missing Computer Use parent")?["id"].clone();
    body["source"] = json!("tool");
    let saved = computer::post(api, &format!("{CHATS}/{chat}/messages"), body).await?;
    history.push(saved);
    Ok(())
}

async fn run_stream_job(
    api: Daemon,
    computer_api: Option<Daemon>,
    sessions: ChatComputerSession,
    job: Job,
    events: Events,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) {
    let mut chat_id = String::new();
    let result: Result<()> = async {
        match job {
            Job::ResumeComputer(chat, options) => {
                chat_id = chat.clone();
                let journal = approval_journal(&api.preference_scope(), &chat)?;
                let Some(approval) = journal.load()? else { return Ok(()); };
                let history = branch(&api.list(&format!("{CHATS}/{chat}/messages")).await?, None);
                if pending_calls(&history, &approval).is_err() {
                    journal.clear()?;
                    return Ok(());
                }
                anyhow::ensure!(options.chat_computer.contains(&approval.target.as_str()),
                    "Enable Computer Use for the original target to resume the interrupted approval");
                let model = history.iter().find(|message| message["id"] == approval.assistant)
                    .and_then(|message| message["model"].as_str())
                    .context("Missing model for interrupted Computer Use approval")?.to_owned();
                anyhow::ensure!(!active_turn(&api, &chat).await?, "Wait for the active host reply");
                let result = stream_cancelable(&api, computer_api.as_ref(), &sessions, &events,
                    &chat, &model, &history, &options, Some(approval), &mut cancel_rx).await;
                load_thread(&api, &events, &chat, Event::StreamThread).await?;
                refresh(&api, &events).await?;
                return result;
            }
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
                    stream_cancelable(&api, computer_api.as_ref(), &sessions, &events, &chat, &model, &history, &options, None, &mut cancel_rx)
                        .await;
                if options.private {
                    return result;
                }
                events.unbounded_send(Event::Watching(chat.clone(), true))?;
                load_thread(&api, &events, &chat, Event::StreamThread).await?;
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
                    events.unbounded_send(Event::Saved(text(&saved["id"])))?;
                    history.push(saved);
                    events.unbounded_send(Event::StreamThread(chat.clone(), history.clone()))?;
                    return stream_cancelable(
                        &api,
                        None,
                        &sessions,
                        &events,
                        &chat,
                        &model,
                        &history,
                        &options,
                        None,
                        &mut cancel_rx,
                    )
                    .await;
                }
                if chat.is_empty() {
                    let title = conversation_title(&prompt);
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
                events.unbounded_send(Event::Saved(text(&saved["id"])))?;
                history.push(saved);
                events.unbounded_send(Event::StreamThread(chat.clone(), history.clone()))?;
                let result =
                    stream_cancelable(&api, computer_api.as_ref(), &sessions, &events, &chat, &model, &history, &options, None, &mut cancel_rx)
                        .await;
                events.unbounded_send(Event::Watching(chat.clone(), true))?;
                load_thread(&api, &events, &chat, Event::StreamThread).await?;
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

fn conversation_title(prompt: &str) -> String {
    let title = crate::foundation::short_title(prompt, 60);
    if title.is_empty() {
        "New conversation".into()
    } else {
        title
    }
}

pub(crate) async fn user_content(
    api: &Daemon,
    options: &Options,
    prompt: &str,
    model: &str,
) -> Result<Value> {
    anyhow::ensure!(
        !prompt.is_empty() || options.has_attachments(),
        "Enter a message or attach a file"
    );
    if !options.has_attachments() {
        return Ok(json!(prompt));
    }
    let mut parts = vec![];
    if !prompt.is_empty() {
        parts.push(json!({"type":"text","text":prompt}));
    }
    parts.extend(
        options
            .restored
            .iter()
            .filter(|part| !options.private || part["type"] != "brazier_blob")
            .cloned(),
    );
    for path in &options.files {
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
        let bytes = tokio::fs::read(path).await?;
        parts.push(attachment_part(api, options.private, model, &name, &mime, &bytes).await?);
    }
    for image in &options.clipboard_images {
        let (mime, extension) = crate::domains::chat::clipboard_image_type(image.format())
            .context("Unsupported clipboard image")?;
        let name = format!("Clipboard image.{extension}");
        let bytes = clipboard_image_bytes(image)?;
        parts.push(attachment_part(api, options.private, model, &name, mime, &bytes).await?);
    }
    anyhow::ensure!(!parts.is_empty(), "Enter a message or attach a file");
    Ok(json!(parts))
}

pub(crate) const MAX_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;
const MAX_BLOB_IMAGE_BYTES: usize = 10 * 1024 * 1024;

pub(crate) fn validate_clipboard_image(image: &gpui_kit::Image) -> Result<()> {
    anyhow::ensure!(
        crate::domains::chat::clipboard_image_type(image.format()).is_some(),
        "Choose a PNG, JPEG, WebP, GIF or BMP image"
    );
    if image.format() == gpui_kit::ImageFormat::Bmp {
        anyhow::ensure!(
            image.bytes().len() <= MAX_ATTACHMENT_BYTES,
            "Select clipboard bitmaps up to 32 MB"
        );
        clipboard_bitmap_decoder(image.bytes())?;
    } else {
        anyhow::ensure!(
            image.bytes().len() <= MAX_BLOB_IMAGE_BYTES,
            "Choose a clipboard image up to 10 MiB"
        );
    }
    Ok(())
}

fn clipboard_bitmap_decoder(
    bytes: &[u8],
) -> Result<image::codecs::bmp::BmpDecoder<std::io::Cursor<&[u8]>>> {
    use image::ImageDecoder as _;
    let decoder = image::codecs::bmp::BmpDecoder::new(std::io::Cursor::new(bytes))
        .context("Invalid clipboard bitmap")?;
    anyhow::ensure!(
        decoder.total_bytes() <= 64 * 1024 * 1024,
        "Clipboard bitmap is too large to decode"
    );
    Ok(decoder)
}

pub(crate) fn clipboard_image_bytes(image: &gpui_kit::Image) -> Result<std::borrow::Cow<'_, [u8]>> {
    if image.format() != gpui_kit::ImageFormat::Bmp {
        return Ok(std::borrow::Cow::Borrowed(image.bytes()));
    }
    let bitmap = image::DynamicImage::from_decoder(clipboard_bitmap_decoder(image.bytes())?)
        .context("Decode clipboard bitmap")?;
    let mut png = std::io::Cursor::new(Vec::new());
    bitmap
        .write_to(&mut png, image::ImageFormat::Png)
        .context("Encode clipboard bitmap as PNG")?;
    if png.get_ref().len() > MAX_BLOB_IMAGE_BYTES {
        png = std::io::Cursor::new(Vec::new());
        bitmap
            .thumbnail(1536, 1536)
            .write_to(&mut png, image::ImageFormat::Png)
            .context("Encode resized clipboard bitmap as PNG")?;
        anyhow::ensure!(
            png.get_ref().len() <= MAX_BLOB_IMAGE_BYTES,
            "Could not fit the clipboard image within 10 MiB"
        );
    }
    Ok(std::borrow::Cow::Owned(png.into_inner()))
}

async fn attachment_part(
    api: &Daemon,
    private: bool,
    model: &str,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<Value> {
    use base64::Engine;
    anyhow::ensure!(
        bytes.len() <= MAX_ATTACHMENT_BYTES,
        "Select files up to 32 MB"
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let part = if private && !mime.starts_with("image/") {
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
        json!({"type":"private_attachment","name":name,"parts":inline})
    } else if private {
        anyhow::ensure!(
            matches!(
                mime,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            ),
            "Choose a PNG, JPEG, WebP or GIF image"
        );
        json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{encoded}")}})
    } else {
        let blob = checked(
            api.request(Method::POST, "/api/v1/blobs")
                .json(&json!({"filename":name,"mime_type":mime,"data_base64":encoded})),
        )
        .await?
        .json::<Value>()
        .await?;
        json!({"type":"brazier_blob","brazier_blob":{"sha256":blob["sha256"],"mime_type":blob["mime_type"],"name":name}})
    };
    Ok(part)
}

async fn search_conversations(
    api: &Daemon,
    events: &Events,
    request: u64,
    q: String,
) -> Result<()> {
    let result = checked(
        api.request(Method::GET, "/api/v1/conversations/search")
            .query(&[
                ("q", q.as_str()),
                ("message_previews", "true"),
                ("limit", "80"),
            ]),
    )
    .await?
    .json::<crate::daemon::ListResponse>()
    .await?;
    events.unbounded_send(Event::Matches(request, q, result.data))?;
    Ok(())
}

async fn execute(api: &Daemon, job: Job, events: &Events) -> Result<()> {
    match job {
        Job::Poll(_) => unreachable!(),
        Job::Cancel(id) => {
            cancel(api, &id).await?;
            return sync(api, events, &id).await;
        }
        Job::Sync(id) => {
            events.unbounded_send(library(api, events, true).await?)?;
            return sync(api, events, &id).await;
        }
        Job::RescanModels { reload_panel } => {
            events.unbounded_send(library(api, events, true).await?)?;
            if reload_panel {
                let page = crate::workspace::Page::Models;
                let data = crate::workspace::visit(api, &page).await?;
                events.unbounded_send(Event::Panel(page, data, String::new()))?;
            }
            return Ok(());
        }
        Job::Search(request, q) => {
            search_conversations(api, events, request, q).await?;
            return Ok(());
        }
        Job::Open(id) => return load_thread(api, events, &id, Event::SelectedThread).await,
        Job::Work(action) => {
            let (_controls, mut rx) = tokio::sync::mpsc::unbounded_channel();
            return crate::workspace::execute(api, action, events, &mut rx).await;
        }
        Job::Controlled(action, mut controls) => {
            return crate::workspace::execute(api, action, events, &mut controls).await;
        }
        Job::Regenerate { .. }
        | Job::Send { .. }
        | Job::ResumeComputer(..)
        | Job::CloseComputer(..)
        | Job::UseRecording
        | Job::Mute(_)
        | Job::Voice(_)
        | Job::Turn(..)
        | Job::StopTurn(_)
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

#[derive(Default)]
struct ActiveTurns {
    map: HashMap<uuid::Uuid, (bool, tokio::sync::oneshot::Sender<()>)>,
}

impl ActiveTurns {
    fn insert(
        &mut self,
        turn: uuid::Uuid,
        computer: bool,
        cancel: tokio::sync::oneshot::Sender<()>,
    ) {
        self.map.insert(turn, (computer, cancel));
    }

    fn cancel(&mut self, turn: uuid::Uuid) -> bool {
        if let Some((_, cancel)) = self.map.remove(&turn) {
            let _ = cancel.send(());
            true
        } else {
            false
        }
    }

    fn cancel_computer(&mut self, turn: Option<uuid::Uuid>) -> bool {
        let Some(turn) = turn else { return false };
        if self.map.get(&turn).is_some_and(|(computer, _)| *computer)
            && let Some((_, cancel)) = self.map.remove(&turn)
        {
            let _ = cancel.send(());
            return true;
        }
        false
    }

    fn cancel_all(&mut self) {
        for (_, (_, cancel)) in self.map.drain() {
            let _ = cancel.send(());
        }
    }
}

struct ActiveOp {
    task: tokio::task::AbortHandle,
    forwarder: tokio::task::AbortHandle,
    kind: JobKind,
    key: String,
    computer: Option<String>,
}

/// End the work on a computer session that was stopped or deleted. The model may
/// still be planning its next step. Left running, that would hold the model and
/// then fail.
fn stop_session_work(
    active: &mut HashMap<u64, ActiveOp>,
    finished: &HashSet<u64>,
    session: &str,
    generation: u64,
    events: &Events,
) {
    active.retain(|id, op| {
        if op.computer.as_deref() != Some(session) {
            return true;
        }
        op.task.abort();
        op.forwarder.abort();
        if !finished.contains(id) {
            let _ = events.unbounded_send(Event::OperationFinished(
                generation,
                *id,
                op.kind,
                op.key.clone(),
                Ok(()),
            ));
        }
        false
    });
}

async fn execute_concurrent(api: Daemon, job: Job, events: &Events) -> Result<()> {
    match job {
        Job::Poll(_) | Job::CloseComputer(..) | Job::Turn(..) | Job::StopTurn(_) => Ok(()),
        Job::Refresh => refresh(&api, events).await,
        Job::Search(request, q) => search_conversations(&api, events, request, q).await,
        Job::Open(id) => load_thread(&api, events, &id, Event::SelectedThread).await,
        Job::Cancel(id) => {
            cancel(&api, &id).await?;
            sync(&api, events, &id).await
        }
        Job::Work(action) => {
            let (_controls, mut rx) = tokio::sync::mpsc::unbounded_channel();
            crate::workspace::execute(&api, action, events, &mut rx).await
        }
        Job::Controlled(action, mut controls) => {
            crate::workspace::execute(&api, action, events, &mut controls).await
        }
        other => execute(&api, other, events).await,
    }
}

async fn close_host_turn(
    active: &mut ActiveTurns,
    sessions: &ChatComputerSession,
    local: Option<&Daemon>,
) -> Option<String> {
    active.cancel_all();
    if let Some(local) = local
        && let Some((key, mut computer)) = sessions.lock().await.0.take()
    {
        computer.close(local).await;
        return Some(key.1);
    }
    None
}

pub async fn run(mut jobs: UnboundedReceiver<Job>, events: Events) {
    let mut api: Option<Daemon> = None;
    let mut remote: Option<Daemon> = None;
    let sessions = ChatComputerSession::default();
    let mut generation = 0u64;
    let mut active_streams = ActiveTurns::default();
    let mut next_op_id = 1u64;
    let mut active_ops: HashMap<u64, ActiveOp> = HashMap::new();
    let finished_ops: std::sync::Arc<std::sync::Mutex<HashSet<u64>>> =
        std::sync::Arc::new(std::sync::Mutex::new(HashSet::new()));
    let mut next = jobs.recv().await;
    while let Some(job) = next {
        if let Job::Poll(poll) = job {
            if api.is_none()
                && remote.is_none()
                && let Ok(mut host) = local().await
            {
                host.generation = generation;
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
                    Poll::Computer => {
                        let mut data = crate::workspace::get(host, COMPUTER).await?;
                        let sessions = data
                            .get_mut("sessions")
                            .and_then(Value::as_array_mut)
                            .map(std::mem::take)
                            .context("Missing computer sessions")?;
                        events.unbounded_send(Event::ComputerSessions(sessions))?;
                        Ok(())
                    }
                    Poll::Models => refresh(host, &events).await,
                    Poll::Generation => {
                        let data = crate::workspace::get(host, "/api/v1/generate/active").await?;
                        events.unbounded_send(Event::GenerationActivity(data))?;
                        Ok(())
                    }
                    Poll::Agents => {
                        let sessions = host.list(crate::workspace::AGENT_HISTORY).await?;
                        events.unbounded_send(Event::AgentList(sessions))?;
                        Ok(())
                    }
                    Poll::Agent(id) => {
                        let page = crate::workspace::Page::Agent(id.clone());
                        let data = crate::workspace::visit(host, &page).await?;
                        events.unbounded_send(Event::AgentSnapshot(id, data))?;
                        Ok(())
                    }
                    Poll::Zots(id, request) => {
                        use crate::domains::agents::requests::{zot_detail, zot_overview};
                        let (overview, detail) = if id.is_empty() {
                            (zot_overview(host).await?, None)
                        } else {
                            let (overview, detail) =
                                tokio::join!(zot_overview(host), zot_detail(host, &id));
                            (overview?, Some(detail))
                        };
                        events.unbounded_send(Event::ZotPoll(overview, id, request, detail))?;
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
        if let Job::CloseComputer(chat, turn) = &job {
            active_streams.cancel_computer(*turn);
            if let Some(host) = remote.as_ref().or(api.as_ref()) {
                let scope = host.preference_scope();
                let mut slot = sessions.lock().await;
                if let Some(local) = &api
                    && let Some(mut computer) = slot.take_chat(&scope, chat)
                {
                    computer.close(local).await;
                }
                if !chat.is_empty()
                    && let Ok(journal) = approval_journal(&scope, chat)
                {
                    if let Ok(Some(approval)) = journal.load()
                        && let Some(local) = &api
                        && let Ok(mut computer) = ComputerTurn::resumed(&approval)
                    {
                        computer.close(local).await;
                    }
                    if let Err(error) = discard_interrupted(host, chat, &journal).await {
                        let _ = events.unbounded_send(Event::Status(format!(
                            "Could not clear Computer Use approval: {error:#}"
                        )));
                    }
                }
            }
            let _ = events.unbounded_send(Event::ChatComputerActive(chat.clone(), false));
            next = jobs.recv().await;
            continue;
        }
        if let Job::StopTurn(turn) = job {
            active_streams.cancel(turn);
            next = jobs.recv().await;
            continue;
        }
        if let Job::Turn(turn, job) = job {
            let computer = match job.as_ref() {
                Job::Send { options, .. } | Job::Regenerate { options, .. } => {
                    !options.chat_computer.is_empty()
                }
                Job::ResumeComputer(..) => true,
                _ => false,
            };
            if (remote.is_none() || computer) && api.is_none() {
                match local().await {
                    Ok(mut host) => {
                        host.generation = generation;
                        api = Some(host);
                    }
                    Err(err) => {
                        let chat_id = match job.as_ref() {
                            Job::Send { chat, .. } | Job::Regenerate { chat, .. } => chat.clone(),
                            Job::ResumeComputer(chat, _) => chat.clone(),
                            _ => String::new(),
                        };
                        let _ = events.unbounded_send(Event::Turn(
                            generation,
                            turn,
                            Box::new(Event::StreamFinished(chat_id, Err(err))),
                        ));
                        next = jobs.recv().await;
                        continue;
                    }
                }
            }
            let host = remote.as_ref().or(api.as_ref()).unwrap();
            let bg = host.background_client();
            let local_control = host.has_local_control();
            let computer_api = if computer {
                api.as_ref().map(Daemon::computer_client)
            } else {
                None
            };
            let (tx, rx) = tokio::sync::oneshot::channel();
            let (turn_events, mut turn_rx) = futures::channel::mpsc::unbounded();
            let output = events.clone();
            tokio::spawn(async move {
                while let Some(mut event) = turn_rx.next().await {
                    if let Event::Library(_, _, _, _, _, client) = &mut event {
                        client.adopt(&output, local_control);
                    }
                    if output
                        .unbounded_send(Event::Turn(generation, turn, Box::new(event)))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            tokio::spawn(run_stream_job(
                bg,
                computer_api,
                sessions.clone(),
                *job,
                turn_events,
                rx,
            ));
            active_streams.insert(turn, computer, tx);
            next = jobs.recv().await;
            continue;
        }
        if matches!(
            job,
            Job::Stop | Job::UseRecording | Job::Mute(_) | Job::Voice(_)
        ) {
            next = jobs.recv().await;
            continue;
        }
        if !job.is_exclusive() {
            {
                let mut finished = finished_ops.lock().unwrap();
                active_ops.retain(|id, _| !finished.contains(id));
                for id in finished.drain() {
                    active_ops.remove(&id);
                }
            }
            if remote.is_none() && api.is_none() {
                match local().await {
                    Ok(mut host) => {
                        host.generation = generation;
                        api = Some(host);
                    }
                    Err(error) => {
                        let op_id = next_op_id;
                        next_op_id = next_op_id.wrapping_add(1);
                        let _ = events.unbounded_send(Event::OperationFinished(
                            generation,
                            op_id,
                            job.kind(),
                            job.operation_key(),
                            Err(error),
                        ));
                        next = jobs.recv().await;
                        continue;
                    }
                }
            }
            let host_client = remote
                .as_ref()
                .or(api.as_ref())
                .expect("host available")
                .computer_client();
            let job_generation = generation;
            let op_id = next_op_id;
            next_op_id = next_op_id.wrapping_add(1);
            let kind = job.kind();
            let key = job.operation_key();
            let finish_key = key.clone();
            let computer = computer_session(&job).map(str::to_owned);
            if let Job::Work(
                crate::workspace::Action::StopComputer(session)
                | crate::workspace::Action::DeleteComputer(session),
            ) = &job
            {
                let finished = finished_ops.lock().unwrap().clone();
                stop_session_work(&mut active_ops, &finished, session, generation, &events);
            }
            let (op_tx, mut op_rx) = futures::channel::mpsc::unbounded::<Event>();
            let forward_direct = events.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(mut event) = op_rx.next().await {
                    if matches!(event, Event::OperationFinished(..)) {
                        let _ = forward_direct.unbounded_send(event);
                        break;
                    }
                    if let Event::Library(_, _, _, _, _, client) = &mut event {
                        client.events = forward_direct.clone();
                    }
                    if forward_direct
                        .unbounded_send(Event::Scoped(job_generation, op_id, Box::new(event)))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            let finished = finished_ops.clone();
            let task = tokio::spawn(async move {
                let result = execute_concurrent(host_client, job, &op_tx).await;
                finished.lock().unwrap().insert(op_id);
                let _ = op_tx.unbounded_send(Event::OperationFinished(
                    job_generation,
                    op_id,
                    kind,
                    finish_key,
                    result,
                ));
            });
            active_ops.insert(
                op_id,
                ActiveOp {
                    task: task.abort_handle(),
                    forwarder: forwarder.abort_handle(),
                    kind,
                    key,
                    computer,
                },
            );
            next = jobs.recv().await;
            continue;
        }
        // A rejected remote connection must not tear down the working local daemon.
        let connecting = matches!(
            job,
            Job::Connect(Some(_))
                | Job::Work(
                    crate::workspace::Action::Claim(..)
                        | crate::workspace::Action::Reconnect(_)
                        | crate::workspace::Action::CheckInvite(_)
                        | crate::workspace::Action::CheckCode(..)
                )
        );
        let exclusive_kind = job.kind();
        let exclusive_key = job.operation_key();
        let result = async {
            use crate::workspace::{Action, Page};
            if matches!(job, Job::RecoverLocal) {
                anyhow::ensure!(
                    remote.is_none(),
                    "Switch to this computer before recovering its daemon"
                );
                let owned = api.as_ref().is_some_and(Daemon::owns_child);
                if let Some(chat) =
                    close_host_turn(&mut active_streams, &sessions, api.as_ref()).await
                {
                    events.unbounded_send(Event::ChatComputerActive(chat, false))?;
                }
                let finished = finished_ops.lock().unwrap().clone();
                for (op_id, op) in active_ops.drain() {
                    op.task.abort();
                    op.forwarder.abort();
                    if !finished.contains(&op_id) {
                        let _ = events.unbounded_send(Event::OperationFinished(
                            generation,
                            op_id,
                            op.kind,
                            op.key,
                            Err(anyhow::anyhow!("Daemon restarted")),
                        ));
                    }
                }
                // Only dropping our own child can stop a daemon. A daemon
                // started by another app is reconnected, never terminated.
                drop(api.take());
                // The old daemon must be gone before a new one can start.
                tokio::task::spawn_blocking(crate::daemon::wait_for_shutdowns).await?;
                let mut candidate = local().await?;
                candidate.generation = generation;
                let candidate = api.insert(candidate);
                refresh(candidate, &events).await?;
                let data = crate::workspace::visit(candidate, &Page::Support).await?;
                let message = if owned {
                    "Restarted the Brazier service."
                } else {
                    "Reconnected to the Brazier service."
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
                Job::Work(Action::CheckCode(code, origins)) => {
                    let code = brazier_protocol::pairing_code::Code::parse(code)
                        .context("Enter the 9-digit code shown on the host")?;
                    let data = crate::pairing::preview_code(&code, origins).await?;
                    events.unbounded_send(Event::Panel(Page::Host, data, String::new()))?;
                    return Ok(());
                }
                Job::Work(Action::Claim(data, save)) => {
                    Some(crate::pairing::claim(data.clone(), *save).await?)
                }
                Job::Work(Action::Reconnect(id)) => Some(crate::pairing::reconnect(id).await?),
                _ => None,
            };
            if let Some(mut connected) = candidate {
                connected.daemon.generation = generation.wrapping_add(1);
                let data = library(&connected.daemon, &events, false).await?;
                close_host_turn(&mut active_streams, &sessions, api.as_ref()).await;
                let finished = finished_ops.lock().unwrap().clone();
                for (op_id, op) in active_ops.drain() {
                    op.task.abort();
                    op.forwarder.abort();
                    if !finished.contains(&op_id) {
                        let _ = events.unbounded_send(Event::OperationFinished(
                            generation,
                            op_id,
                            op.kind,
                            op.key,
                            Err(anyhow::anyhow!("Host changed")),
                        ));
                    }
                }
                generation = connected.daemon.generation;
                events.unbounded_send(Event::Host(
                    generation,
                    connected.daemon.origin().to_owned(),
                    connected.profile,
                    connected.warning,
                ))?;
                events.unbounded_send(data)?;
                remote = Some(connected.daemon);
                return Ok(());
            }
            if let Some(host) = remote.as_ref()
                && !matches!(job, Job::Connect(None))
            {
                return execute(host, job, &events).await;
            }
            if api.is_none() {
                let mut host = local().await?;
                host.generation = generation;
                api = Some(host);
            }
            if matches!(job, Job::Connect(None)) {
                let mut candidate = api.as_ref().unwrap().computer_client();
                candidate.generation = generation.wrapping_add(1);
                let data = library(&candidate, &events, false).await?;
                close_host_turn(&mut active_streams, &sessions, api.as_ref()).await;
                let finished = finished_ops.lock().unwrap().clone();
                for (op_id, op) in active_ops.drain() {
                    op.task.abort();
                    op.forwarder.abort();
                    if !finished.contains(&op_id) {
                        let _ = events.unbounded_send(Event::OperationFinished(
                            generation,
                            op_id,
                            op.kind,
                            op.key,
                            Err(anyhow::anyhow!("Host changed")),
                        ));
                    }
                }
                generation = candidate.generation;
                api.as_mut().unwrap().generation = generation;
                remote = None;
                events.unbounded_send(Event::Host(
                    generation,
                    "This computer".into(),
                    None,
                    None,
                ))?;
                events.unbounded_send(data)?;
                return Ok(());
            }
            execute(api.as_ref().unwrap(), job, &events).await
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
        let op_id = next_op_id;
        next_op_id = next_op_id.wrapping_add(1);
        if events
            .unbounded_send(Event::OperationFinished(
                generation,
                op_id,
                exclusive_kind,
                exclusive_key,
                result,
            ))
            .is_err()
        {
            break;
        }
        next = jobs.recv().await;
    }
    active_streams.cancel_all();
    for (_, op) in active_ops.drain() {
        op.task.abort();
        op.forwarder.abort();
    }
    if let Some((_, mut computer)) = sessions.lock().await.0.take()
        && let Some(local) = &api
    {
        computer.close(local).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A reused connection skips the deepest part of reqwest's call stack.
    // Exercise the same worker dispatch as the desktop, with fresh sockets.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn media_catalog_connects_on_a_standard_session_worker() -> Result<()> {
        use crate::domains::models::{requests::Edit, sdcpp};
        use crate::workspace::{Action, Page};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            for (path, response) in [
                (
                    "/api/v1/daemon/info",
                    r#"{"product":"brazier","management_api":{"major":1}}"#,
                ),
                (sdcpp::CATALOG, r#"{"data":[{"id":"sample"}]}"#),
                ("/api/v1/hardware", "{}"),
            ] {
                let (mut client, _) = listener.accept().await?;
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    anyhow::ensure!(client.read_buf(&mut request).await? > 0);
                }
                anyhow::ensure!(request.starts_with(format!("GET {path} ").as_bytes()));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                );
                client.write_all(reply.as_bytes()).await?;
            }
            anyhow::Ok(())
        });
        let client = reqwest::Client::builder().no_proxy().build()?;
        let (api, _) = Daemon::verified(client, origin, "test".into(), None).await?;
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let job = Job::Work(Action::ModelManage(Edit::Sdcpp(sdcpp::Operation::Catalog)));
        tokio::spawn(async move { execute_concurrent(api, job, &tx).await }).await??;
        let Some(Event::Panel(Page::Discover, data, _)) = rx.next().await else {
            bail!("Missing catalog response");
        };
        assert_eq!(data["sdcpp"]["bundles"][0]["id"], "sample");
        server.await??;
        Ok(())
    }

    #[cfg(not(sparkle))]
    #[test]
    fn event_streams_spawn_on_the_background_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = QueueClient::fixture(0, runtime.handle().clone());
        let (events, _) = futures::channel::mpsc::unbounded();
        let agent = follow_agent_stream(
            &client,
            0,
            0,
            0,
            "session".into(),
            "run".into(),
            events.clone(),
        );
        let computer = follow_computer_stream(&client, 0, "session".into(), events);
        agent.abort();
        computer.abort();
    }

    /// The status line and body a test host sends for a request line.
    type Reply = fn(&str) -> (&'static str, &'static str);

    /// A host that answers each request by its request line, counting them.
    async fn answering(
        reply: Reply,
    ) -> Result<(String, std::sync::Arc<std::sync::atomic::AtomicUsize>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    if client.read_buf(&mut request).await.unwrap_or(0) == 0 {
                        break;
                    }
                }
                let line = String::from_utf8_lossy(&request);
                let (status, body) = reply(line.lines().next().unwrap_or_default());
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = client.write_all(reply.as_bytes()).await;
            }
        });
        Ok((origin, requests))
    }

    fn client_at(origin: String) -> Box<QueueClient> {
        let mut client = QueueClient::fixture(0, tokio::runtime::Handle::current());
        client.api = std::sync::Arc::new(Daemon::test_daemon_at(origin));
        client
    }

    // A deleted run, or a key the host no longer accepts, is not retried.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn an_agent_stream_stops_when_its_run_is_gone() -> Result<()> {
        let refusals: [Reply; 3] = [
            |_| ("404 Not Found", r#"{"error":{"message":"no such run"}}"#),
            |_| ("401 Unauthorized", r#"{"error":{"message":"bad key"}}"#),
            |_| ("403 Forbidden", r#"{"error":{"message":"not yours"}}"#),
        ];
        for reply in refusals {
            let status = reply("").0;
            let (origin, requests) = answering(reply).await?;
            let (events, _rx) = futures::channel::mpsc::unbounded();
            let stream = follow_agent_stream(
                &client_at(origin),
                0,
                0,
                0,
                "session".into(),
                "run".into(),
                events,
            );
            tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
            let seen = requests.load(std::sync::atomic::Ordering::SeqCst);
            stream.abort();
            assert_eq!(seen, 1, "{status}");
            assert!(stream.is_finished(), "{status}");
        }
        Ok(())
    }

    // A finished run whose stream has nothing new to send is not polled again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn an_agent_stream_stops_when_a_finished_run_has_nothing_new() -> Result<()> {
        let (origin, requests) = answering(|line| {
            if line.contains("/events") {
                ("200 OK", "")
            } else {
                ("200 OK", r#"{"status":"completed"}"#)
            }
        })
        .await?;
        let (events, _rx) = futures::channel::mpsc::unbounded();
        let stream = follow_agent_stream(
            &client_at(origin),
            0,
            0,
            0,
            "session".into(),
            "run".into(),
            events,
        );
        tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
        let seen = requests.load(std::sync::atomic::Ordering::SeqCst);
        let finished = stream.is_finished();
        stream.abort();
        assert_eq!(seen, 2, "the events and then the run's status");
        assert!(finished);
        Ok(())
    }

    // Nobody is listening once the chat that opened the stream is gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn an_agent_stream_stops_when_nobody_listens() -> Result<()> {
        let (origin, requests) =
            answering(|_| ("503 Service Unavailable", r#"{"error":{"message":"busy"}}"#)).await?;
        let (events, rx) = futures::channel::mpsc::unbounded();
        drop(rx);
        let stream = follow_agent_stream(
            &client_at(origin),
            0,
            0,
            0,
            "session".into(),
            "run".into(),
            events,
        );
        tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
        let seen = requests.load(std::sync::atomic::Ordering::SeqCst);
        let finished = stream.is_finished();
        stream.abort();
        assert!(seen <= 1, "{seen} requests");
        assert!(finished);
        Ok(())
    }

    #[test]
    fn reconnect_combines_only_adjacent_deltas_from_the_same_channel() {
        let mut events = Vec::new();
        for (seq, channel, delta) in [
            (41, "reasoning", "one"),
            (42, "reasoning", " two"),
            (43, "text", "answer"),
        ] {
            merge_agent_replay(
                &mut events,
                json!({"type":"text-delta","sequence":seq,"channel":channel,"delta":delta}),
            );
        }
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["delta"], "one two");
        assert_eq!(events[0]["sequence"], 42);
        assert_eq!(events[1]["delta"], "answer");
    }

    #[test]
    fn resumed_stream_skips_prior_interruption_and_replayed_sequences() {
        let mut replay = AgentReplay::default();
        let mut data = String::new();
        let mut kinds = vec![];
        for (sequence, kind) in [
            (1, "run-interrupted"),
            (2, "run-resumed"),
            (2, "run-resumed"),
            (3, "text-delta"),
            (4, "run-completed"),
        ] {
            let line = format!("data: {}", json!({"sequence": sequence, "type": kind}));
            assert!(replay.line(&mut data, &line).is_none());
            if let Some(event) = replay.line(&mut data, "") {
                kinds.push(text(&event["type"]));
            }
            assert_eq!(replay.interruption.is_some(), sequence == 1);
        }
        assert_eq!(kinds, ["run-resumed", "text-delta", "run-completed"]);
        assert_eq!(replay.after, 4);
    }

    #[test]
    fn remote_events_preserve_split_unicode_and_resumes() {
        let mut lines = StreamLines::default();
        let mut observed = Vec::new();
        for byte in "data: café 🔥\r\n\r\ndata: next\n".bytes() {
            lines.push(&[byte]);
            if let Some(line) = lines.next_line() {
                observed.push(line);
            }
        }
        assert_eq!(observed, ["data: café 🔥", "", "data: next"]);
        assert!(!agent_terminal("run-interrupted"));
        assert!(!agent_terminal("run-resumed"));
        assert!(agent_terminal("run-completed"));
    }

    #[tokio::test]
    async fn deleting_a_computer_session_ends_only_its_own_work() {
        use crate::workspace::{Action, browser::Adapter};
        let session = |job: Job| computer_session(&job).map(str::to_owned);
        let suggest = |id: &str| Job::Work(Action::Suggest(id.into(), Adapter::Auto));
        let desktop = Action::ResumeDesktop("desktop".into(), Adapter::Auto, None);
        assert_eq!(action_key(&desktop), "desktop");
        let mut tasks = Vec::new();
        let mut active = HashMap::new();
        for (id, computer) in [
            (1, session(suggest("deleted"))),
            (2, session(suggest("other"))),
            (3, session(Job::Work(desktop))),
            (4, session(suggest("deleted"))),
        ] {
            let task = tokio::spawn(std::future::pending::<()>());
            active.insert(
                id,
                ActiveOp {
                    task: task.abort_handle(),
                    forwarder: tokio::spawn(async {}).abort_handle(),
                    kind: JobKind::Desktop,
                    key: "work".into(),
                    computer,
                },
            );
            tasks.push(task);
        }
        let (events, mut finished) = futures::channel::mpsc::unbounded();
        // Work that already ended has reported it.
        stop_session_work(&mut active, &[4].into(), "deleted", 7, &events);
        let mut left: Vec<_> = active.keys().copied().collect();
        left.sort();
        assert_eq!(left, [2, 3]);
        assert!(tasks.remove(0).await.unwrap_err().is_cancelled());
        assert!(matches!(
            finished.try_recv(),
            Ok(Event::OperationFinished(7, 1, JobKind::Desktop, _, Ok(())))
        ));
        assert!(finished.try_recv().is_err());
    }

    #[test]
    fn chat_computer_reuses_the_same_session_only_for_the_same_chat_host_and_target() {
        let key = ("host".into(), "chat".into(), vec!["browser"]);
        let mut slot = ChatComputerSlot(Some((
            key.clone(),
            ComputerTurn {
                sessions: [("browser".into(), "browser-session-id".into())].into(),
                overlay: None,
            },
        )));
        assert!(
            slot.take_matching(&("other".into(), "chat".into(), vec!["browser"]))
                .is_none()
        );
        assert!(
            slot.take_matching(&("host".into(), "new-chat".into(), vec!["browser"]))
                .is_none()
        );
        assert!(
            slot.take_matching(&("host".into(), "chat".into(), vec!["browser", "desktop"]))
                .is_none()
        );
        let computer = slot.take_matching(&key).unwrap();
        assert_eq!(computer.sessions["browser"], "browser-session-id");
        assert!(slot.0.is_none());
    }

    #[tokio::test]
    async fn interrupted_approval_is_reopened_and_fresh_decision_consumes_the_journal() -> Result<()>
    {
        use futures::StreamExt;
        let directory = tempfile::tempdir()?;
        let journal = ApprovalJournal::new(directory.path(), "local", "chat")?;
        let pending = InterruptedApproval {
            target: "browser".into(),
            session: "session".into(),
            assistant: "assistant".into(),
            call: "pending".into(),
        };
        for decision in [
            None,
            Some(ChatComputerDecision::Once),
            Some(ChatComputerDecision::Deny),
        ] {
            let journal = ApprovalJournal::new(directory.path(), "local", "chat")?;
            let (events, mut responses) = futures::channel::mpsc::unbounded();
            let mut overlay = None;
            let action = json!({"type":"screenshot"});
            let location = Value::Null;
            let request = ask_computer(
                &events,
                "chat",
                "browser",
                &action,
                &location,
                &mut overlay,
                &journal,
                &pending,
                true,
            );
            let handler = async {
                let Some(Event::ChatComputer(chat, proposal, answer)) = responses.next().await
                else {
                    panic!("missing restored proposal")
                };
                assert_eq!(chat, "chat");
                assert_eq!(proposal.action, action);
                assert!(proposal.restore_browser);
                assert_eq!(journal.load().unwrap().unwrap().call, "pending");
                if let Some(decision) = decision {
                    answer.send(decision).unwrap();
                }
            };
            let (result, ()) = tokio::join!(request, handler);
            if let Some(decision) = decision {
                assert_eq!(result?, decision);
                assert!(journal.load()?.is_none());
                if decision == ChatComputerDecision::Deny {
                    assert_eq!(
                        check_computer_decision(decision, true)
                            .unwrap_err()
                            .to_string(),
                        "The user declined a fresh screenshot after the browser restarted. The original action was not run or reviewed. Do not retry the screenshot or replay the old action."
                    );
                }
            } else {
                assert!(result.unwrap_err().is::<ApprovalInterrupted>());
                assert_eq!(journal.load()?.unwrap().assistant, "assistant");
            }
        }
        assert!(journal.load()?.is_none());
        Ok(())
    }

    #[test]
    fn restored_browser_actions_use_a_fresh_screenshot_not_the_old_input() {
        for (arguments, original_type) in [
            (
                r#"{"action":"left_click","coordinate":[120,240]}"#,
                "left_click",
            ),
            (r#"{"action":"key","keys":["Enter"]}"#, "keypress"),
        ] {
            let call = json!({"function":{"name":"computer_use","arguments":arguments}});
            assert_eq!(
                serde_json::to_value(chat_computer_action(&call, "browser", false).unwrap())
                    .unwrap()["type"],
                original_type
            );
            assert!(matches!(
                chat_computer_action(&call, "browser", true).unwrap(),
                ComputerAction::Screenshot
            ));
        }
    }

    #[test]
    fn restore_only_unanswered_calls_on_the_active_branch() {
        let pending = InterruptedApproval {
            target: "browser".into(),
            session: "session".into(),
            assistant: "assistant".into(),
            call: "pending".into(),
        };
        let mut history = vec![
            json!({"id":"assistant","role":"assistant","tool_calls":[{"id":"done"},{"id":"pending"},{"id":"next"}]}),
            json!({"role":"tool","source":"tool","tool_call_id":"done"}),
        ];
        assert_eq!(
            pending_calls(&history, &pending).unwrap(),
            vec![json!({"id":"pending"}), json!({"id":"next"})]
        );
        history.push(json!({"role":"tool","source":"tool","tool_call_id":"pending"}));
        assert!(pending_calls(&history, &pending).is_err());
        history.pop();
        history.push(json!({"role":"user","content":"Another turn"}));
        assert!(pending_calls(&history, &pending).is_err());
    }
    #[test]
    fn continuation_retains_three_screenshots_without_mutating_history() {
        let history = (0..5)
            .map(|id| {
                json!({
                    "role": "user", "source": "tool", "content": [
                        {"type":"text","text":COMPUTER_SCREENSHOT_NOTE},
                        {"type":"brazier_blob","brazier_blob":{"call_id":id}},
                    ],
                })
            })
            .collect::<Vec<_>>();
        let request = completion(&history, false);
        assert_eq!(
            request.iter().filter(|m| m["content"].is_array()).count(),
            3
        );
        assert_eq!(request[2]["content"][1]["brazier_blob"]["call_id"], 2);
        assert!(history[0]["content"].is_array());
    }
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
    fn attachment_only_turns_get_a_non_empty_default_title() {
        for prompt in ["", "   \n"] {
            assert!(!conversation_title(prompt).trim().is_empty());
        }
        assert_eq!(conversation_title("  Hello world  "), "Hello world");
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
            chat_computer: vec!["browser"],
            ..Default::default()
        };
        let body = options.body("model", &[], "chat", "parent");
        for key in [
            "builtin_tools",
            "tools",
            "builtin_tool_names",
            "tool_choice",
            "brazier_memory",
        ] {
            assert!(body.get(key).is_none())
        }
    }

    #[test]
    fn chat_computer_tool_uses_the_selected_target() {
        let options = Options {
            chat_computer: vec!["desktop"],
            ..Default::default()
        };
        let body = options.body("vision", &[], "chat", "parent");
        assert_eq!(body["tools"][0]["function"]["name"], "computer_use");
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["action"]["enum"][0],
            "screenshot"
        );
        assert!(
            !body["tools"][0]["function"]["parameters"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("visit_url"))
        );
        assert_eq!(body["tool_choice"], "auto");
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
    fn model_history_has_results_for_every_interrupted_computer_call() {
        let history = vec![
            json!({"role":"assistant","tool_calls":[
                {"id":"done","function":{"name":"computer_use"}},
                {"id":"stopped","function":{"name":"computer_use"}}
            ]}),
            json!({"role":"tool","tool_call_id":"done","content":"Done."}),
            json!({"role":"user","content":"Try something else."}),
        ];
        let request = completion(&history, false);
        assert_eq!(request.len(), 4);
        assert_eq!(request[1]["content"], "Done.");
        assert_eq!(request[2], cancelled_computer_result(json!("stopped")));
        assert_eq!(request[3], history[2]);
        assert_eq!(completion(&history[..2], false).last(), request.get(2));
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
        frame(br#"data: {"brazier":{"tool_call":{"name":"lookup","arguments":"{}","output":"found"}}}"#,&tx,&mut answer).unwrap();
        assert!(
            matches!(rx.try_recv(),Ok(Event::ChatTool(tool)) if tool.name=="lookup" && tool.result=="found")
        );
        frame(
            br#"data: {"brazier":{"load":{"phase":"loading","message":"Loading weights"}}}"#,
            &tx,
            &mut answer,
        )
        .unwrap();
        assert!(matches!(rx.try_recv(), Ok(Event::ChatLoad(Some(s))) if s == "Loading weights"));
        frame(
            br#"data: {"brazier":{"load":{"phase":"ready","message":"Ready"}}}"#,
            &tx,
            &mut answer,
        )
        .unwrap();
        assert!(matches!(rx.try_recv(), Ok(Event::ChatLoad(None))));
        frame(
            br#"data: {"brazier":{"prefill":{"processed":880,"cached":880,"total":1000}}}"#,
            &tx,
            &mut answer,
        )
        .unwrap();
        assert!(
            matches!(rx.try_recv(), Ok(Event::ChatPrefill(s)) if s == "Prefill 88% · 880 / 1,000")
        );
        assert!(prefill_label(&serde_json::json!({"processed":1,"total":0})).is_none());
        assert!(frame(b"data: [DONE]\r\n", &tx, &mut answer).unwrap());
        assert!(frame(br#"data: {"error":{"message":"failed"}}"#, &tx, &mut answer).is_err());
    }
    #[test]
    fn memory_is_requested_as_tools_without_injecting_messages() {
        let options = Options {
            memory: true,
            ..Default::default()
        };
        let body = options.body("model", &[], "chat", "parent");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["messages"], json!([]));
        assert_eq!(body["brazier_memory"]["source_conversation_id"], "chat");
    }

    #[test]
    fn wide_clipboard_screenshot_survives_paste_validation_and_png_conversion() -> Result<()> {
        let expected = image::RgbImage::from_pixel(5120, 1440, image::Rgb([0, 128, 255]));
        let mut bmp = std::io::Cursor::new(Vec::new());
        expected.write_to(&mut bmp, image::ImageFormat::Bmp)?;
        let clipboard = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Bmp, bmp.into_inner());
        validate_clipboard_image(&clipboard)?;
        let mime = crate::domains::chat::clipboard_image_type(clipboard.format()).unwrap();
        assert_eq!(mime, ("image/png", "png"));
        let bytes = clipboard_image_bytes(&clipboard)?;
        assert!(bytes.len() <= MAX_BLOB_IMAGE_BYTES);
        let png = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?;
        assert_eq!(png.to_rgb8(), expected);
        Ok(())
    }

    #[test]
    fn clipboard_bitmap_is_downscaled_to_fit_the_blob_store_limit() -> Result<()> {
        let mut random = 1u32;
        let pixels = (0..2048 * 2048 * 3)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random as u8
            })
            .collect();
        let image = image::RgbImage::from_raw(2048, 2048, pixels).unwrap();
        let mut bmp = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bmp, image::ImageFormat::Bmp)?;
        let clipboard = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Bmp, bmp.into_inner());
        validate_clipboard_image(&clipboard)?;

        let bytes = clipboard_image_bytes(&clipboard)?;
        assert!(bytes.len() <= MAX_BLOB_IMAGE_BYTES);
        let png = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?;
        assert_eq!((png.width(), png.height()), (1536, 1536));
        Ok(())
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
    async fn a_library_refresh_after_a_turn_keeps_desktop_control() {
        let host = Daemon::test_daemon(Some("proof"));
        assert!(!host.background_client().has_local_control());
        let mut client = QueueClient::fixture(0, tokio::runtime::Handle::current());
        assert!(!client.local_control);
        let (events, _) = futures::channel::mpsc::unbounded();
        client.adopt(&events, host.has_local_control());
        assert!(client.local_control);
        assert!(!client.api().has_local_control());
    }

    #[tokio::test]
    #[ignore = "requires adjacent built brazierd"]
    #[cfg(not(windows))]
    async fn chat_computer_close_deletes_the_broker_session_and_stop_saves_results() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = std::env::current_exe()?
            .ancestors()
            .map(|dir| dir.join("brazierd"))
            .find(|path| path.is_file())
            .context("Build brazierd first")?;
        let api = Daemon::connect(dir.path(), &bin).await?;
        let session = computer::create_session(&api, "test", "browser").await?;
        let chat = checked(
            api.request(Method::POST, CHATS)
                .json(&json!({"title":"Stop test"})),
        )
        .await?
        .json::<Value>()
        .await?;
        let chat = chat["id"].as_str().unwrap();
        let path = format!("{CHATS}/{chat}/messages");
        let assistant = checked(api.request(Method::POST, &path).json(&json!({
            "role":"assistant",
            "content":"",
            "tool_calls":[
                {"id":"one","function":{"name":"computer_use","arguments":"{}"}},
                {"id":"two","function":{"name":"computer_use","arguments":"{}"}}
            ]
        })))
        .await?
        .json::<Value>()
        .await?;
        let journal = ApprovalJournal::new(dir.path(), "local", chat)?;
        journal.save(&InterruptedApproval {
            target: "browser".into(),
            session: session.clone(),
            assistant: text(&assistant["id"]),
            call: "one".into(),
        })?;
        let mut slot = ChatComputerSlot(Some((
            ("local".into(), chat.into(), vec!["browser"]),
            ComputerTurn {
                sessions: [("browser".into(), session.clone())].into(),
                overlay: None,
            },
        )));
        assert!(slot.take_chat("other", chat).is_none());
        assert!(slot.take_chat("local", "other").is_none());
        slot.take_chat("local", chat).unwrap().close(&api).await;
        assert_eq!(
            api.request(Method::GET, &format!("{COMPUTER}/{session}"))
                .send()
                .await?
                .status(),
            reqwest::StatusCode::NOT_FOUND,
        );
        discard_interrupted(&api, chat, &journal).await?;
        assert!(journal.load()?.is_none());
        let history = branch(&api.list(&path).await?, None);
        assert_eq!(history.len(), 3);
        assert_eq!(history[1]["tool_call_id"], "one");
        assert_eq!(history[2]["tool_call_id"], "two");
        assert_eq!(history[2]["content"], "Error: Computer Use was stopped.");
        Ok(())
    }

    #[test]
    #[ignore = "requires adjacent built brazierd"]
    fn desktop_round_trip() -> Result<()> {
        std::thread::Builder::new()
            .name("desktop-round-trip".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| -> Result<()> {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(desktop_round_trip_inner())
            })
            .map_err(|error| anyhow::anyhow!("Spawn desktop round trip test: {error}"))?
            .join()
            .map_err(|_| anyhow::anyhow!("Desktop round trip test panicked"))?
    }

    async fn desktop_round_trip_inner() -> Result<()> {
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
            let (started, mut tasks) = futures::channel::mpsc::unbounded();
            crate::workspace::execute(
                &api,
                Action::StartBrowser(
                    "Read a page".into(),
                    "test-vision".into(),
                    Default::default(),
                ),
                &started,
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
            let Event::ComputerTaskPanel {
                id: created_id,
                goal,
                created: true,
                data,
            } = tasks.try_recv()?
            else {
                panic!("Expected new browser task")
            };
            assert_eq!(created_id, id);
            assert_eq!(goal, "Read a page");
            assert_eq!(data["steps"][0]["content"], goal);
            use brazier_protocol::computer_types::ComputerPermissionMode as Mode;
            for (mode, proposal) in [
                (
                    Mode::SkipPermissions,
                    Some(json!({"type":"left_click","x":10,"y":10})),
                ),
                (Mode::Ask, None),
            ] {
                let (changes, mut feedback) = futures::channel::mpsc::unbounded();
                crate::workspace::execute(
                    &api,
                    Action::SetComputerPermission(id.clone(), mode, proposal.clone()),
                    &changes,
                    &mut jobs,
                )
                .await?;
                let Event::Panel(Page::Steps(updated_id), data, _) = feedback.try_recv()? else {
                    panic!("Expected updated browser session");
                };
                assert_eq!(updated_id, id);
                assert_eq!(data["proposal"], proposal.unwrap_or(Value::Null));
                let session =
                    checked(api.request(Method::GET, &format!("/api/v1/computer/sessions/{id}")))
                        .await?
                        .json::<Value>()
                        .await?;
                assert_eq!(session["permission_mode"], mode.as_str());
            }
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
                Action::BrowserTask(id.clone(), "Resume".into()),
                &started,
                &mut jobs,
            )
            .await?;
            assert!(matches!(tasks.try_recv()?, Event::ComputerTaskPanel {
                id: updated_id, goal, created: false, ..
            } if updated_id == id && goal == "Resume"));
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
                vec![],
            ),
            &agent_events,
            &mut jobs,
        )
        .await?;
        let Event::AgentCreated(agent_id) = agent_results.try_recv()? else {
            panic!("Missing agent session")
        };
        let Event::AgentSent(session, prompt, run) = agent_results.try_recv()? else {
            panic!("Missing accepted run")
        };
        assert_eq!(session, agent_id);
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
        let clipboard = std::sync::Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a3ioAAAAASUVORK5CYII=",
            )?,
        ));
        let upload = Options {
            clipboard_images: vec![clipboard.clone()],
            ..opts.clone()
        };
        let incognito = Options {
            private: true,
            memory: true,
            ..upload.clone()
        };
        let incognito_parts = user_content(&api, &incognito, "Mixed", "test").await?;
        assert_eq!(incognito_parts[1]["type"], "private_attachment");
        assert!(
            incognito_parts[3]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );

        assert!(api.list(CHATS).await?.is_empty());
        let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(clipboard.bytes()));
        let route = format!("/api/v1/blobs/{hash}");
        assert_eq!(
            api.request(Method::GET, &route).send().await?.status(),
            reqwest::StatusCode::BAD_REQUEST
        );
        let upload_parts = user_content(&api, &upload, "Mixed", "test").await?;
        assert_eq!(upload_parts[3]["brazier_blob"]["sha256"], hash);
        assert_eq!(upload_parts[3]["brazier_blob"]["mime_type"], "image/png");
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
        execute(&api, Job::Sync(id.into()), &events).await?;
        assert!(matches!(responses.try_recv(), Ok(Event::Library(..))));
        assert!(
            matches!(responses.try_recv(),Ok(Event::Snapshot(chat,m,false)) if chat==id&&m[0]["content"]=="Hello")
        );
        execute(&api, Job::Search(1, "Hello".into()), &events).await?;
        assert!(matches!(responses.try_recv(),Ok(Event::Matches(1,_,m)) if m[0]["id"]==id));
        let stale = Job::Send {
            chat: id.into(),
            model: "test".into(),
            prompt: "stale".into(),
            history: vec![],
            options: Default::default(),
            branching: false,
        };
        let (_cancel, cancel_rx) = tokio::sync::oneshot::channel();
        run_stream_job(
            api.background_client(),
            None,
            ChatComputerSession::default(),
            stale,
            events.clone(),
            cancel_rx,
        )
        .await;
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
        // The daemon now finishes shutting down on a background thread.
        tokio::task::spawn_blocking(crate::daemon::wait_for_shutdowns).await?;
        assert!(!dir.path().join("desktop-ready.json").exists());
        Ok(())
    }
}
