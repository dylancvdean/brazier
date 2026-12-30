#![cfg_attr(windows, windows_subsystem = "windows")]
mod background;
mod chat_extras;
mod configure;
mod connections;
mod coordinator;
mod daemon;
mod domains;
mod ember;
mod follow_focus;
mod foundation;
mod hosts;
mod inference;
#[cfg(all(test, not(sparkle)))]
mod interactions;
mod manage_extras;
mod onboarding;
mod pairing;
mod panels;
mod session;
mod settings;
mod shell;
mod smoke;
#[cfg_attr(sparkle, path = "sparkle.rs")]
mod updates;
mod voice;
mod workspace;
mod zots;

use domains::chat::rich_text::markdown;
use ember::*;
use futures::{FutureExt, StreamExt};
use gpui_kit::component::FocusTrapElement;
use gpui_kit::{
    assets::IconName as Glyph,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, Theme,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    prelude::*,
    *,
};
use panels::{Fields, chat_model, task};
use serde_json::{Value, json};
use session::{Event, Job, TranscriptTarget, branch, text};
use shell::Picker;
use tokio::sync::mpsc::UnboundedSender;
use workspace::{Action as Command, Page};

enum AfterDiscard {
    New(bool),
    Start(Box<Job>),
    Quit,
}

enum PendingNav {
    Page(Page),
    Entry(shell::Entry),
    Quit,
    #[allow(dead_code)]
    Job(Box<Job>),
    DismissInference,
    HostJob(Box<Job>),
}

enum ConfirmAction {
    ChangeModel(Option<String>),
    DeleteRuntime(String),
    DeleteModel {
        id: String,
        external: bool,
    },
    RemoveTorrent(String),
    Unsaved(PendingNav),
    ServerSave {
        payload: Value,
    },
    RemoveIntegration {
        section: settings::Section,
        id: String,
        name: String,
    },
    RemoveKnowledge {
        kind: String,
        id: String,
    },
    ClearHostKey {
        id: String,
    },
}

#[derive(Clone)]
struct EditSnapshot {
    tip: Option<String>,
    draft: DraftSnapshot,
}

#[derive(Clone, Default)]
struct DraftSnapshot {
    text: String,
    files: Vec<std::path::PathBuf>,
    file_sizes: std::collections::HashMap<std::path::PathBuf, u64>,
    clipboard_images: Vec<std::sync::Arc<gpui_kit::Image>>,
    restored: Vec<Value>,
}

impl DraftSnapshot {
    fn append(&mut self, other: Self) {
        if !other.text.is_empty() {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(&other.text);
        }
        self.files.extend(other.files);
        self.file_sizes.extend(other.file_sizes);
        self.clipboard_images.extend(other.clipboard_images);
        self.restored.extend(other.restored);
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.files.is_empty()
            && self.clipboard_images.is_empty()
            && self.restored.is_empty()
    }
}

#[derive(Clone)]
struct PendingSend {
    chat: String,
    saved_id: Option<String>,
    previous_leaf: Option<String>,
    // An edit of the first message has no parent, unlike an ordinary send.
    edit_parent: Option<Option<String>>,
    draft: DraftSnapshot,
    optimistic_id: String,
}

#[derive(Clone)]
enum ChatJobPayload {
    Send {
        chat: String,
        model: String,
        prompt: String,
        history: Vec<Value>,
        branching: bool,
        options: session::Options,
    },
    Regenerate {
        chat: String,
        model: String,
        history: Vec<Value>,
        options: session::Options,
    },
}

impl ChatJobPayload {
    fn chat(&self) -> &str {
        match self {
            Self::Send { chat, .. } | Self::Regenerate { chat, .. } => chat,
        }
    }

    fn into_job(self) -> Job {
        match self {
            Self::Send {
                chat,
                model,
                prompt,
                history,
                branching,
                options,
            } => Job::Send {
                chat,
                model,
                prompt,
                history,
                branching,
                options,
            },
            Self::Regenerate {
                chat,
                model,
                history,
                options,
            } => Job::Regenerate {
                chat,
                model,
                history,
                options,
            },
        }
    }
}

enum LiveSegment {
    Text(String),
    Tool(usize),
}

struct PendingChatJob {
    coordinator_key: String,
    revision: u64,
    payload: ChatJobPayload,
    pending_send: Option<PendingSend>,
}

fn coordinator_messages(id: &str, values: &[Value]) -> Vec<coordinator::ConversationMessage> {
    use coordinator::{ConversationMessage, ConversationRole, MessageSource, MessageStatus};
    values
        .iter()
        .filter_map(|value| {
            let message_id = text(&value["id"]);
            if message_id.is_empty() {
                return None;
            }
            let role = match value["role"].as_str() {
                Some("assistant") => ConversationRole::Assistant,
                Some("tool") => ConversationRole::Tool,
                Some("system") => ConversationRole::System,
                _ => ConversationRole::User,
            };
            let source = match value["source"].as_str() {
                Some("user_voice") => MessageSource::UserVoice,
                Some("assistant_agent") => MessageSource::AssistantAgent,
                Some("assistant_voice") => MessageSource::AssistantVoice,
                Some("assistant_chat") => MessageSource::AssistantChat,
                Some("tool") => MessageSource::Tool,
                Some("system") => MessageSource::System,
                _ if role == ConversationRole::Assistant => MessageSource::AssistantChat,
                _ if role == ConversationRole::Tool => MessageSource::Tool,
                _ if role == ConversationRole::System => MessageSource::System,
                _ => MessageSource::UserText,
            };
            let status = match value["status"].as_str() {
                Some("partial") => MessageStatus::Partial,
                Some("cancelled") => MessageStatus::Cancelled,
                Some("superseded") => MessageStatus::Superseded,
                Some("failed") => MessageStatus::Failed,
                _ => MessageStatus::Final,
            };
            let content = if value["content"].is_array() {
                session::message_text(&value["content"])
            } else {
                text(&value["content"])
            };
            Some(ConversationMessage {
                id: message_id,
                conversation_id: id.to_owned(),
                role,
                source,
                content,
                created_at: 0,
                correlation_id: value["correlation_id"].as_str().map(str::to_owned),
                status,
                metadata: value["metadata"].clone(),
            })
        })
        .collect()
}

/// The model load in progress, beyond which model it is.
#[derive(Default)]
pub(crate) struct ModelLoad {
    /// The host's own words for what it is doing.
    message: Option<String>,
    stopping: bool,
    /// Chosen while this one was loading, and where.
    next: Option<(String, Page)>,
}

struct Desktop {
    tray: Option<background::TrayIcon>,
    window_active: bool,
    updater: updates::Updater,
    runtime: tokio::runtime::Handle,
    hosts: hosts::Hosts,
    connections: connections::Connections,
    session: Value,
    support_bundle: Option<std::path::PathBuf>,
    welcome: onboarding::Welcome,
    zots: zots::ZotsState,
    agent_editor: domains::agents::Editor,
    events_tx: futures::channel::mpsc::UnboundedSender<Event>,
    agent_stream: Option<(u64, String, String, tokio::task::AbortHandle)>,
    agent_stream_cursor: i64,
    agent_live_text: String,
    agent_live_reasoning: String,
    agent_thinking_timer: brazier_protocol::thinking::ThinkingTimer,
    agent_progress: Option<String>,
    agent_outcome: Option<String>,
    agent_scroll: ScrollHandle,
    agent_window: domains::agents::TranscriptWindow,
    agent_live_blocks: Vec<Value>,
    agent_team_open: bool,
    agent_subagents: Vec<Value>,
    agent_approval_reviews: std::collections::HashMap<String, Value>,
    agent_expanded_reasoning: std::collections::HashSet<String>,
    agent_expanded_subagents: std::collections::HashSet<String>,
    agent_summary_collapsed: bool,
    agent_run_summary: Option<Value>,
    agent_drafts: domains::agents::AgentDrafts,
    agent_images: Vec<domains::agents::AgentImage>,
    agent_audio: Vec<std::path::PathBuf>,
    agent_rename_id: Option<String>,
    agent_collapsed_folders: std::collections::HashSet<String>,
    agent_search_collapsed: std::collections::HashSet<String>,
    last_agent_session: Option<String>,
    agent_background_outcome: Option<String>,
    agent_outcomes: std::collections::HashMap<String, String>,
    automation_activity_loading: bool,
    computer_stream: Option<(u64, String, tokio::task::AbortHandle)>,
    manage: manage_extras::ManageState,
    sdcpp: domains::models::sdcpp::State,
    manage_page: Page,
    modes: Value,
    tools_request: bool,
    underlying_connections: Option<connections::Connections>,
    sidebar_visible: bool,
    sidebar_overlay_open: bool,
    sidebar_width: Pixels,
    picker: Option<Picker>,
    picker_return: Option<FocusHandle>,
    composer_bounds:
        std::rc::Rc<std::cell::RefCell<std::collections::HashMap<Picker, Bounds<Pixels>>>>,
    overlay_focus: FocusHandle,
    filter: Entity<InputState>,
    manage_filter: Entity<InputState>,
    manage_selected: usize,
    palette_recents: Vec<String>,
    picker_scroll: ScrollHandle,
    selected_index: usize,
    last_palette_pointer: Option<Point<Pixels>>,
    agent_sessions: Vec<Value>,
    jobs: UnboundedSender<Job>,
    chats: Vec<Value>,
    history_scroll: ListState,
    models: Vec<Value>,
    coordinators: std::collections::HashMap<String, coordinator::SessionCoordinator>,
    pending_chat_jobs: std::collections::HashMap<String, PendingChatJob>,
    turn_coordinator_key: Option<String>,
    agent_correlations: std::collections::HashMap<(String, String), String>,
    /// How to stop each running job, with its operation key.
    controls: std::collections::HashMap<session::JobKind, Vec<(String, UnboundedSender<Job>)>>,
    download_in_flight: usize,
    downloads: Vec<Value>,
    download_tracker: domains::models::downloads::DownloadTracker,
    pending_model_refresh: bool,
    download_action: bool,
    download_error: Option<String>,
    pending_browser: std::collections::HashMap<String, (Value, Value)>,
    followups: std::collections::HashMap<
        String,
        std::collections::VecDeque<std::sync::Arc<domains::agents::Followup>>,
    >,
    queue_client: Option<Box<session::QueueClient>>,
    connection_generation: u64,
    matches: Option<(String, Vec<Value>)>,
    watching: bool,
    after_discard: Option<AfterDiscard>,
    sync_error: Option<String>,
    paused_queues: std::collections::HashSet<String>,
    reasoning: String,
    thinking_timer: brazier_protocol::thinking::ThinkingTimer,
    chat_tools: Vec<chat_extras::ToolTrace>,
    live_segments: Vec<LiveSegment>,
    stats: String,
    chat: String,
    model: String,
    model_is_explicit: bool,
    messages: chat_extras::ChatHistory,
    leaf: Option<String>,
    edit_parent: Option<Option<String>>,
    edit_snapshot: Option<EditSnapshot>,
    regenerate_prev_leaf: Option<Option<String>>,
    active_regenerate: Option<ChatJobPayload>,
    failed_regenerate: Option<ChatJobPayload>,
    attached_file_sizes: std::collections::HashMap<std::path::PathBuf, u64>,
    delete_confirm: ember::InlineConfirm,
    details: std::collections::HashSet<String>,
    preference_scope: String,
    host: String,
    page: Page,
    loading_page: Option<Page>,
    page_cache: Vec<(Page, Value)>,
    panel: Value,
    notice: String,
    appearance: Value,
    new_title: Option<(String, String)>,
    fast_model: bool,
    naming: std::collections::HashMap<String, tokio::task::AbortHandle>,
    settings: settings::Form,
    after_configure: Option<settings::PendingLeave>,
    memory_pinned_only: bool,
    memory_loading: bool,
    memory_has_more: bool,
    memory_total: Option<u64>,
    memory_search_generation: u64,
    editor: configure::Editor,
    inference: Option<inference::State>,
    build: configure::Build,
    fields: Fields,
    computer: domains::computer::Controls,
    chat_computer: domains::computer::chat_hook::ChatComputerConfig,
    chat_computer_proposal: Option<(
        domains::computer::chat_hook::ChatComputerProposal,
        tokio::sync::oneshot::Sender<domains::computer::chat_hook::ChatComputerDecision>,
    )>,
    chat_computer_grants: domains::computer::chat_hook::ChatComputerGrants,
    chat_computer_active: bool,
    confirm_delete: bool,
    options: session::Options,
    drafts: std::collections::HashMap<String, DraftSnapshot>,
    attachment_error: Option<String>,
    pending_send: Option<PendingSend>,
    failed_send: Option<PendingSend>,
    send_error: Option<String>,
    slash_index: usize,
    slash_dismissed: bool,
    chat_settings: inference::ChatSettingsState,
    model_error: Option<domains::chat::ModelFailure>,
    models_loaded: bool,
    hardware: Value,
    rename_chat: Entity<InputState>,
    rename_chat_id: Option<String>,
    searching: bool,
    search_error: Option<String>,
    desktop_in_flight: usize,
    agent_in_flight: usize,
    search_request: u64,
    last_search_query: String,
    selected_search_chat: Option<String>,
    opening_chat: Option<String>,
    draft_nonempty: bool,
    slash_draft: String,
    decision: Option<tokio::sync::oneshot::Sender<bool>>,
    voice_live: bool,
    start_voice_from_chat: bool,
    muted: bool,
    voice_text: String,
    voice_model: String,
    voice_config: domains::voice::config::VoiceConfig,
    voice: domains::voice::VoiceState,
    voice_scroll: ScrollHandle,
    dictating: bool,
    dictation_finish_requested: bool,
    dictation_level: f32,
    dictation_elapsed_ms: u64,
    dictation_limit_secs: u64,
    dictation_speaking: bool,
    dictation_at_limit: bool,
    media_cancel: Option<&'static str>,
    foreground_controls: Option<UnboundedSender<Job>>,
    generation: domains::generate::State,
    preview: Option<(String, std::sync::Arc<Image>)>,
    video_player: Option<(String, Entity<workspace::video::VideoPlayer>)>,
    chat_media: domains::chat::media::ChatMedia,
    residency: Value,
    chat_load: Option<String>,
    chat_prefill: Option<String>,
    model_operation: Option<Command>,
    model_load_page: Option<Page>,
    /// What the host says about the load, and what to do once it ends.
    model_load: ModelLoad,
    model_picker_profiles: Value,
    model_picker_profiles_request: u64,
    placement: Value,
    dream_status: Value,
    residency_request: u64,
    adapters_request: u64,
    dream_dismissed: bool,
    copy_feedback: ember::CopyFeedback,
    fatal: Option<String>,
    notice_auto_dismiss: Option<String>,
    delete_confirm_focus: FocusHandle,
    _delete_confirm_blur: Subscription,
    confirm_focus: ember::ConfirmFocus,
    confirm_tertiary_focus: FocusHandle,
    pending_confirm: Option<ConfirmAction>,
    after_save_nav: Option<PendingNav>,
    sidebar_resize_focus: FocusHandle,
    workspace_root: FocusHandle,
    workspace_focus: FocusHandle,
    window_save_generation: u64,
    window_title_applied: String,
    menu_capabilities: shell::MenuCapabilities,
    status_details_open: bool,
    notice_details_open: bool,
    status_timestamp: i64,
    notice_timestamp: i64,
    last_status_seen: String,
    last_notice_seen: String,
    menu_bar: Option<Entity<gpui_kit::component::menu::AppMenuBar>>,
    chat_revision: u64,
    queued_in_flight: std::collections::HashMap<String, (uuid::Uuid, tokio::task::AbortHandle)>,
    polling: bool,
    busy: bool,
    streaming: bool,
    stopping: bool,
    turn_id: Option<uuid::Uuid>,
    interrupt_draft: Option<String>,
    stream_ready: bool,
    streaming_chat: String,
    streaming_revision: u64,
    status: String,
    reply: String,
    search: Entity<InputState>,
    repo: Entity<InputState>,
    file: Entity<InputState>,
    draft: Entity<TextareaState>,
    _command_keys: Subscription,
    scroll: ListState,
}

impl Desktop {
    fn clear_thinking(&mut self) {
        self.reasoning.clear();
        self.thinking_timer = Default::default();
        self.details.remove("reasoning-open-live");
    }

    fn clear_stream_output(&mut self) {
        self.reply.clear();
        self.clear_thinking();
        self.chat_tools.clear();
        self.live_segments.clear();
    }

    // There is only one locally owned stream. Its output belongs to that
    // turn even while another chat is open. Incognito has no saved chat ID
    // and its output must be discarded as soon as we leave it.
    fn streaming_saved_chat(&self) -> bool {
        self.streaming && !self.streaming_chat.is_empty()
    }

    pub fn access_json(&self) -> Value {
        if self.session["access"].is_object() {
            return self.session["access"].clone();
        }
        if self.panel["session"]["access"].is_object() {
            return self.panel["session"]["access"].clone();
        }
        if self.connections.devices["session"]["access"].is_object() {
            return self.connections.devices["session"]["access"].clone();
        }
        self.hosts.access.clone()
    }

    pub fn can_manage(&self) -> bool {
        self.access_json()["can_manage"].as_bool().unwrap_or(true)
    }

    pub fn can_administer_users(&self) -> bool {
        self.can_manage()
            && self.access_json()["can_administer_users"]
                .as_bool()
                .unwrap_or(true)
    }

    pub(crate) fn memory_query_params(&self, offset: usize, cx: &App) -> Value {
        let mut params = json!({
            "q": self.fields.memory_search.read(cx).value().trim(),
            "kind": self.fields.memory_kind.read(cx).value().trim(),
            "source": self.fields.memory_source.read(cx).value().trim(),
            "limit": 50,
            "offset": offset,
        });
        if self.memory_pinned_only {
            params["pinned"] = json!(true);
        }
        for key in ["q", "kind", "source"] {
            if params[key].as_str().is_some_and(str::is_empty)
                && let Some(object) = params.as_object_mut()
            {
                object.remove(key);
            }
        }
        params
    }

    pub(crate) fn schedule_memory_search(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Memories {
            return;
        }
        self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
        let generation = self.memory_search_generation;
        let host = self.connection_generation;
        self.memory_loading = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host
                    || v.page != Page::Memories
                    || v.memory_search_generation != generation
                {
                    return;
                }
                if v.busy {
                    v.memory_loading = false;
                    cx.notify();
                    return;
                }
                let params = v.memory_query_params(0, cx);
                v.start(Job::Work(Command::MemoryQuery(params)));
                cx.notify();
            });
        })
        .detach();
    }

    fn chat_coordinator_key(&self) -> String {
        if self.options.private {
            "private".into()
        } else if self.chat.is_empty() {
            "new-chat".into()
        } else {
            self.chat.clone()
        }
    }

    pub(crate) fn agent_coordinator_key(session: &str) -> String {
        format!("agent:{session}")
    }

    fn coordinator_mut(&mut self, key: &str) -> &mut coordinator::SessionCoordinator {
        self.coordinators
            .entry(key.to_owned())
            .or_insert_with(coordinator::SessionCoordinator::new)
    }

    fn prepare_chat_coordinator(&mut self) -> String {
        let key = self.chat_coordinator_key();
        let messages = coordinator_messages(&key, &self.messages);
        let coordinator = self.coordinator_mut(&key);
        if !coordinator.has_conversation() {
            coordinator.attach(&key, messages, None, None);
        } else {
            coordinator.retarget_conversation(&key);
            coordinator.sync_messages(&key, messages, None);
        }
        key
    }

    fn sync_chat_coordinator_messages(&mut self) {
        let key = self.chat_coordinator_key();
        if let Some(coordinator) = self.coordinators.get_mut(&key) {
            coordinator.retarget_conversation(&key);
            coordinator.sync_messages(&key, coordinator_messages(&key, &self.messages), None);
        }
    }

    fn apply_coordinator_effects(&mut self, effects: Vec<coordinator::CoordinatorEffect>) {
        use coordinator::CoordinatorEffect as Effect;
        for effect in effects {
            match effect {
                Effect::ShowStatus(Some(status)) => {
                    self.notice = status;
                }
                Effect::ShowStatus(None) => {
                    self.notice.clear();
                }
                Effect::ChatResponseStarted { correlation_id, .. } => {
                    if let Some(mut pending) = self.pending_chat_jobs.remove(&correlation_id) {
                        if pending.revision != self.chat_revision {
                            continue;
                        }
                        if let Some(mut send) = pending.pending_send.take()
                            && let ChatJobPayload::Send {
                                chat,
                                history,
                                prompt,
                                ..
                            } = &mut pending.payload
                        {
                            // The parent and even the conversation ID may not
                            // have existed when the follow-up was queued.
                            pending.coordinator_key = self.chat_coordinator_key();
                            *chat = self.chat.clone();
                            send.chat = chat.clone();
                            *history = branch(&self.messages, None);
                            let parent = history.last().and_then(|m| m["id"].as_str());
                            self.messages.edit().push(json!({
                                "id": send.optimistic_id, "role": "user",
                                "content": prompt, "parent_id": parent, "status": "queued"
                            }));
                            self.pending_send = Some(send);
                        }
                        let id = uuid::Uuid::parse_str(&correlation_id)
                            .unwrap_or_else(|_| uuid::Uuid::new_v4());
                        let chat = pending.payload.chat().to_owned();
                        self.start_turn_with_id(
                            id,
                            pending.payload.into_job(),
                            chat,
                            Some(pending.coordinator_key),
                            pending.revision,
                        );
                    }
                }
                Effect::ChatResponseCancelled { .. } => {}
                Effect::AgentSubmit {
                    correlation_id,
                    text,
                    ..
                } => {
                    self.submit_agent_effect(&correlation_id, &text);
                }
                Effect::AgentCancel { correlation_id, .. } => {
                    if let Some((session, run)) =
                        self.find_agent_run_for_correlation(&correlation_id)
                        && let Some(client) = self.queue_client.as_ref().map(|q| q.api())
                    {
                        let events = self.events_tx.clone();
                        let generation = self.connection_generation;
                        self.runtime.spawn(async move {
                            let result =
                                domains::agents::requests::cancel_run(&client, &session, &run)
                                    .await;
                            let event = Event::Status(match result {
                                Ok(()) => "Agent task cancellation requested".into(),
                                Err(error) => format!("Could not cancel the agent task: {error:#}"),
                            });
                            let _ = events.unbounded_send(Event::Scoped(
                                generation,
                                0,
                                Box::new(event),
                            ));
                        });
                    }
                }
                Effect::AgentDecideApproval {
                    approval, decision, ..
                } => {
                    let allow = decision == "approve";
                    let correlation = approval.correlation_id.clone();
                    let approval_id = approval.approval_id.clone();
                    let location = approval.execution_location.clone();
                    let Some((session, run)) =
                        self.find_agent_run_for_correlation(&approval.correlation_id)
                    else {
                        self.fail_coordinator_response(
                            &correlation,
                            "No host connection is available to answer the approval.",
                        );
                        continue;
                    };
                    let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
                        self.fail_coordinator_response(
                            &correlation,
                            "No host connection is available to answer the approval.",
                        );
                        continue;
                    };
                    let approval_value = json!({
                        "id": approval_id,
                        "execution_location": location,
                    });
                    let events = self.events_tx.clone();
                    let generation = self.connection_generation;
                    self.runtime.spawn(async move {
                        let result = domains::agents::requests::decide_approval(
                            &client,
                            &session,
                            &run,
                            &approval_value,
                            allow,
                        )
                        .await;
                        let _ = events.unbounded_send(Event::Scoped(
                            generation,
                            0,
                            Box::new(Event::AgentApprovalDecided(
                                correlation,
                                approval_id,
                                result,
                            )),
                        ));
                    });
                }
                Effect::AppendMessage { .. }
                | Effect::PatchMessage { .. }
                | Effect::MarkMessageCancelled { .. }
                | Effect::PersistSummary { .. }
                | Effect::ChatResponsePartial { .. } => {}
            }
        }
    }

    fn submit_chat_job(&mut self, job: Job, staged_send: Option<PendingSend>) {
        let (prompt, payload) = match job {
            Job::Send {
                chat,
                model,
                prompt,
                history,
                branching,
                options,
            } => {
                let coordinator_prompt = if prompt.trim().is_empty() {
                    "[Attachment]".to_owned()
                } else {
                    prompt.clone()
                };
                (
                    coordinator_prompt,
                    ChatJobPayload::Send {
                        chat,
                        model,
                        prompt,
                        history,
                        branching,
                        options,
                    },
                )
            }
            Job::Regenerate {
                chat,
                model,
                history,
                options,
            } => {
                let prompt = history
                    .iter()
                    .rev()
                    .find(|message| message["role"] == "user")
                    .map(|message| session::message_text(&message["content"]))
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| "Regenerate response".into());
                (
                    prompt,
                    ChatJobPayload::Regenerate {
                        chat,
                        model,
                        history,
                        options,
                    },
                )
            }
            other => {
                self.start_turn(other);
                return;
            }
        };
        let key = self.prepare_chat_coordinator();
        let correlation = uuid::Uuid::new_v4().to_string();
        self.pending_chat_jobs.insert(
            correlation.clone(),
            PendingChatJob {
                coordinator_key: key.clone(),
                revision: self.chat_revision,
                payload,
                pending_send: staged_send,
            },
        );
        let effects = {
            let coordinator = self.coordinators.get_mut(&key).expect("prepared");
            coordinator.submit_text_with_id(&correlation, &prompt, false);
            coordinator.drain_effects()
        };
        self.apply_coordinator_effects(effects);
    }

    fn start_turn_with_id(
        &mut self,
        id: uuid::Uuid,
        job: Job,
        chat_id: String,
        coordinator_key: Option<String>,
        revision: u64,
    ) {
        self.chat_load = None;
        self.chat_prefill = None;
        self.streaming = self.jobs.send(Job::Turn(id, Box::new(job))).is_ok();
        self.turn_id = self.streaming.then_some(id);
        self.stopping = false;
        self.stream_ready = false;
        self.turn_coordinator_key = coordinator_key;
        if self.streaming {
            self.streaming_chat = chat_id;
            self.streaming_revision = revision;
            self.clear_stream_output();
            self.details
                .retain(|key| key != "live-trace" && !key.starts_with("tool-collapsed-live-"));
            self.status = "Sending…".into();
        } else {
            self.turn_coordinator_key = None;
            self.fail_session("Session ended. Restart Brazier.");
        }
    }

    fn finish_turn_coordinator(&mut self, correlation: &str, result: Result<()>) {
        let key = self
            .turn_coordinator_key
            .take()
            .or_else(|| self.coordinator_key_with_correlation(correlation));
        let Some(key) = key else { return };
        let failed = result.is_err();
        let effects = if let Some(coordinator) = self.coordinators.get_mut(&key) {
            coordinator.finish_external_response(correlation, result.map(|_| None));
            let mut effects = coordinator.drain_effects();
            // StreamFinished already put the failure beside the retry action
            // or in the chat status. Avoid repeating it as a second banner.
            if failed {
                effects.retain(|effect| {
                    !matches!(effect, coordinator::CoordinatorEffect::ShowStatus(_))
                });
            }
            effects
        } else {
            Vec::new()
        };
        self.apply_coordinator_effects(effects);
    }

    fn coordinator_key_with_correlation(&self, correlation: &str) -> Option<String> {
        self.coordinators
            .iter()
            .find(|(_, coordinator)| coordinator.has_response(correlation))
            .map(|(key, _)| key.clone())
    }

    fn find_agent_run_for_correlation(&self, correlation: &str) -> Option<(String, String)> {
        self.agent_correlations
            .iter()
            .find(|(_, value)| value.as_str() == correlation)
            .map(|((session, run), _)| (session.clone(), run.clone()))
    }

    fn fail_coordinator_response(&mut self, correlation: &str, error: &str) {
        let Some(key) = self.coordinator_key_with_correlation(correlation) else {
            return;
        };
        let effects = if let Some(coordinator) = self.coordinators.get_mut(&key) {
            coordinator.fail_response(correlation, error);
            coordinator.drain_effects()
        } else {
            Vec::new()
        };
        self.apply_coordinator_effects(effects);
    }

    fn submit_agent_effect(&mut self, correlation_id: &str, text: &str) {
        let Some(key) = self.coordinator_key_with_correlation(correlation_id) else {
            return;
        };
        let session = self
            .coordinators
            .get(&key)
            .and_then(|coordinator| coordinator.attached_agent_session_id().map(str::to_owned));
        let Some(session) = session else {
            self.fail_coordinator_response(
                correlation_id,
                "No agent session is bound to this conversation.",
            );
            return;
        };
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            self.fail_coordinator_response(
                correlation_id,
                "No host connection is available to submit this agent turn.",
            );
            return;
        };
        let events = self.events_tx.clone();
        let prompt = text.to_owned();
        let correlation = correlation_id.to_owned();
        let generation = self.connection_generation;
        self.runtime.spawn(async move {
            let result = domains::agents::requests::try_followup(
                &client,
                &session,
                uuid::Uuid::new_v4(),
                &prompt,
                &[],
            )
            .await
            .map(|value| value.unwrap_or(Value::Null));
            match result {
                Ok(run) => {
                    let _ = events.unbounded_send(Event::Scoped(
                        generation,
                        0,
                        Box::new(Event::AgentSent(session, prompt, run)),
                    ));
                }
                Err(error) => {
                    let _ = events.unbounded_send(Event::Scoped(
                        generation,
                        0,
                        Box::new(Event::AgentSubmitFailed(correlation, format!("{error:#}"))),
                    ));
                }
            }
        });
    }

    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        runtime: tokio::runtime::Handle,
        jobs: UnboundedSender<Job>,
        events_tx: futures::channel::mpsc::UnboundedSender<Event>,
        mut events: futures::channel::mpsc::UnboundedReceiver<Event>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search conversations"));
        cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        cx.subscribe(&filter, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                v.reset_highlight(cx);
                cx.notify();
            }
        })
        .detach();
        let manage_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter Manage…"));
        cx.subscribe(&manage_filter, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                v.manage_selected = 0;
                cx.notify();
            }
        })
        .detach();
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 7)
                .submit_on_enter(true)
                .placeholder("Message Brazier…")
        });
        cx.subscribe(&draft, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                v.slash_index = 0;
                v.slash_dismissed = false;
            }
            cx.notify()
        })
        .detach();
        draft.read(cx).focus_handle(cx).focus(window, cx);
        let window_id = window.window_handle().window_id();
        let view = cx.weak_entity();
        let command_keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id
                && let Some(view) = view.upgrade()
            {
                view.update(cx, |view, cx| {
                    // Tab is bound to focus traversal before key-down dispatch.
                    if event.keystroke.key == "tab"
                        && !event.keystroke.modifiers.modified()
                        && view.agent_key_down(&event.keystroke, window, cx)
                    {
                        return;
                    }
                    view.complete_chat_command(&event.keystroke, window, cx)
                });
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                if this
                    .update_in(cx, |view, window, cx| {
                        view.receive(event, window, cx);
                        cx.notify()
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut tick = 0u64;
            let mut fast_downloads = false;
            let mut fast_countdown = false;
            loop {
                let wait = if fast_countdown {
                    std::time::Duration::from_secs(1)
                } else if fast_downloads {
                    std::time::Duration::from_millis(1200)
                } else {
                    std::time::Duration::from_secs(3)
                };
                cx.background_executor().timer(wait).await;
                let mut next_fast = false;
                let mut next_countdown = false;
                if this
                    .update(cx, |view, cx| {
                        tick = tick.wrapping_add(1);
                        view.advance_queues();
                        view.load_next_model();
                        view.watch_nearby_hosts(cx);
                        view.watch_voice_setup(cx);
                        if (view.page == Page::Downloads
                            || view.page == Page::Recommendations
                            || (view.page == Page::Computer && view.needs_computer_model())
                            || view.download_tracker.expanded
                            || view
                                .manage
                                .setups
                                .iter()
                                .any(|setup| setup["can_cancel"] == true))
                            && !view.manage.setups_in_flight
                            && view
                                .manage
                                .last_setup_poll
                                .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(2))
                        {
                            view.load_setups(cx);
                        }
                        if view.page == Page::Discover
                            && tick.is_multiple_of(10)
                            && view.manage.discover_source
                                == manage_extras::DiscoverSource::HuggingFace
                            && !view.manage.access_loading
                        {
                            view.load_access_requests(cx);
                        }
                        let invites = view.showing_invitations();
                        let reviewing = view.connections.review.is_object();
                        next_countdown = reviewing
                            || view.connections.invite.is_some()
                            || (invites && view.connections.pending());
                        if view.connections.invite.is_some()
                            || reviewing
                            || (invites && view.connections.pending())
                        {
                            view.connections.expire();
                            cx.notify();
                        }
                        let active_downloads = view.downloads.iter().any(session::downloading);
                        let tray_visible = !view
                            .download_tracker
                            .visible_tray_jobs(&view.downloads, std::time::Instant::now())
                            .is_empty();
                        next_fast = active_downloads
                            || view.download_tracker.expanded
                            || (view.page == Page::Generate
                                && (view.generation.active.is_object()
                                    || view.generation.waiting_for_other_user));
                        if !active_downloads && tray_visible {
                            cx.notify();
                        }
                        if view.busy || view.polling {
                            return;
                        }
                        if view.page == Page::Discover
                            && matches!(
                                view.manage.discover_source,
                                manage_extras::DiscoverSource::PirateFace
                            )
                            && view.panel["pirate"].is_object()
                            && !view.manage.loading
                            && tick > 0
                        {
                            view.load_pirate(cx);
                        }
                        use session::Poll;
                        let poll = match &view.page {
                            _ if invites && view.connections.pending() => Poll::Devices,
                            _ if view.download_tracker.expanded => Poll::Downloads,
                            _ if active_downloads
                                && (view.page != Page::Chat || tick.is_multiple_of(2)) =>
                            {
                                Poll::Downloads
                            }
                            Page::Chat
                                if !view.options.private
                                    && !view.streaming_here()
                                    && !view.chat.is_empty()
                                    && (view.watching || tick.is_multiple_of(5)) =>
                            {
                                Poll::Chat(view.chat.clone())
                            }
                            Page::Agents if tick.is_multiple_of(3) => Poll::Agents,
                            Page::Agent(id)
                                if tick.is_multiple_of(5)
                                    || (!view.agent_running_live(id) && view.panel["runs"].as_array().is_some_and(|runs| {
                                        runs.iter().any(session::active_run)
                                    }))
                                    || (tick.is_multiple_of(2)
                                        && view.panel["session"]["runtime_metadata"]
                                            ["parent_session_id"]
                                            .as_str()
                                            .is_some_and(|parent_id| {
                                                view.agent_sessions.iter().any(|s| {
                                                    s["id"] == parent_id && panels::agent_session_running(s)
                                                }) || view.agent_subagents.iter().any(|c| {
                                                    matches!(
                                                        text(&c["status"]).as_str(),
                                                        "queued" | "running" | "awaiting-approval"
                                                    )
                                                })
                                            })) =>
                            {
                                Poll::Agent(id.clone())
                            }
                            Page::Zots
                                if !view.zots.loading
                                    && !view.zots.creating
                                    && !view.zots.turn_in_progress()
                                    && view.panel["settings"]["persistent_agent_enabled"]
                                        == true
                                    && tick.is_multiple_of(3) =>
                            {
                                Poll::Zots(view.zots.selected_id.clone().unwrap_or_default(), view.zots.detail_request)
                            }
                            Page::Models | Page::Downloads if tick.is_multiple_of(5) => {
                                Poll::Models
                            }
                            Page::Generate => Poll::Generation,
                            Page::Computer | Page::Steps(_) | Page::Control => Poll::Computer,
                            _ if tick.is_multiple_of(3)
                                && (view.agent_stream.is_some()
                                    || view.agent_sessions.iter().any(panels::agent_session_running)) =>
                            {
                                Poll::Agents
                            }
                            _ if active_downloads => Poll::Downloads,
                            _ => return,
                        };
                        view.polling = view.jobs.send(Job::Poll(poll)).is_ok();
                    })
                    .is_err()
                {
                    break;
                }
                fast_downloads = next_fast;
                fast_countdown = next_countdown;
            }
        })
        .detach();
        let appearance = settings::appearance::load();
        let sidebar_visible = appearance["sidebar_visible"].as_bool().unwrap_or(true);
        let sidebar_width = appearance["sidebar_width"]
            .as_f64()
            .map(|width| px(width as f32).clamp(shell::SIDEBAR_MIN, shell::SIDEBAR_MAX))
            .unwrap_or(shell::SIDEBAR_IDEAL);
        let manage_page = shell::remembered_manage_page(&appearance);
        // A navigation or refresh can remove the focused input. Keep keyboard
        // shortcuts reachable even on pages that have no default editor.
        cx.on_focus_lost(window, |view, window, cx| {
            if view.picker.is_none()
                && !view.has_blocking_modal()
                && window.focus_lost_restore_target(cx).is_some()
            {
                view.workspace_focus.focus(window, cx);
                window.defer(cx, |window, _| window.refresh());
            }
        })
        .detach();
        let delete_confirm_focus = cx.focus_handle();
        let _delete_confirm_blur = cx.on_blur(&delete_confirm_focus, window, |view, _, cx| {
            if view.delete_confirm.disarm() {
                cx.notify();
            }
        });
        let confirm_focus = ember::ConfirmFocus::new(cx);
        let confirm_tertiary_focus = cx.focus_handle();
        let menu_bar = if cfg!(target_os = "macos") {
            None
        } else {
            Some(gpui_kit::component::menu::AppMenuBar::new(cx))
        };
        cx.observe_window_activation(window, |view, window, cx| {
            view.window_active = window.is_window_active();
            if view.window_active
                && !view.zots.loading
                && !view.zots.messages_loading_more
                && let Some(id) = view.zots.selected_id.clone()
                && view.zot_chat_visible(&id)
            {
                view.zot_load_detail(&id, cx);
            }
        })
        .detach();
        let mut view = Self {
            tray: None,
            window_active: window.is_window_active(),
            updater: updates::Updater::new(runtime.clone(), cx),
            runtime,
            hosts: hosts::Hosts::default(),
            connections: connections::Connections::new(window, cx),
            session: Value::Null,
            support_bundle: None,
            welcome: onboarding::Welcome::new(window, cx),
            zots: zots::ZotsState::new(window, cx),
            agent_editor: Default::default(),
            events_tx,
            agent_stream: None,
            agent_stream_cursor: 0,
            agent_live_text: String::new(),
            agent_live_reasoning: String::new(),
            agent_thinking_timer: Default::default(),
            agent_progress: None,
            agent_outcome: None,
            agent_scroll: ScrollHandle::new(),
            agent_window: Default::default(),
            agent_live_blocks: Vec::new(),
            agent_team_open: false,
            agent_subagents: Vec::new(),
            agent_approval_reviews: Default::default(),
            agent_expanded_reasoning: Default::default(),
            agent_expanded_subagents: Default::default(),
            agent_summary_collapsed: true,
            agent_run_summary: None,
            agent_drafts: Default::default(),
            agent_images: Vec::new(),
            agent_audio: Vec::new(),
            agent_rename_id: None,
            agent_collapsed_folders: Default::default(),
            agent_search_collapsed: Default::default(),
            last_agent_session: None,
            agent_background_outcome: None,
            agent_outcomes: Default::default(),
            automation_activity_loading: false,
            computer_stream: None,
            manage: manage_extras::ManageState::new(window, cx),
            sdcpp: domains::models::sdcpp::State::new(window, cx),
            manage_page,
            modes: Value::Null,
            tools_request: false,
            chat_computer: Default::default(),
            chat_computer_proposal: None,
            chat_computer_grants: Default::default(),
            chat_computer_active: false,
            underlying_connections: None,
            jobs,
            chats: vec![],
            history_scroll: ListState::new(0, ListAlignment::Top, px(96.)),
            models: vec![],
            coordinators: Default::default(),
            pending_chat_jobs: Default::default(),
            turn_coordinator_key: None,
            agent_correlations: Default::default(),
            controls: Default::default(),
            download_in_flight: 0,
            downloads: vec![],
            download_tracker: Default::default(),
            pending_model_refresh: false,
            download_action: false,
            download_error: None,
            pending_browser: Default::default(),
            followups: Default::default(),
            matches: None,
            watching: false,
            after_discard: None,
            sync_error: None,
            paused_queues: Default::default(),
            reasoning: String::new(),
            thinking_timer: Default::default(),
            chat_tools: Vec::new(),
            live_segments: Vec::new(),
            stats: String::new(),
            chat: String::new(),
            model: String::new(),
            model_is_explicit: false,
            messages: Default::default(),
            leaf: None,
            edit_parent: None,
            edit_snapshot: None,
            regenerate_prev_leaf: None,
            active_regenerate: None,
            failed_regenerate: None,
            attached_file_sizes: Default::default(),
            delete_confirm: Default::default(),
            details: Default::default(),
            preference_scope: String::new(),
            host: "This computer".into(),
            page: Page::Chat,
            loading_page: None,
            page_cache: Vec::new(),
            panel: Value::Null,
            notice: String::new(),
            confirm_delete: false,
            options: session::Options {
                memory: true,
                ..Default::default()
            },
            drafts: Default::default(),
            attachment_error: None,
            pending_send: None,
            failed_send: None,
            send_error: None,
            slash_index: 0,
            slash_dismissed: false,
            chat_settings: Default::default(),
            model_error: None,
            models_loaded: false,
            hardware: Value::Null,
            rename_chat: cx.new(|cx| InputState::new(window, cx).placeholder("Conversation title")),
            rename_chat_id: None,
            searching: false,
            search_error: None,
            search_request: 0,
            last_search_query: String::new(),
            selected_search_chat: None,
            opening_chat: None,
            draft_nonempty: false,
            slash_draft: String::new(),
            decision: None,
            voice_live: false,
            start_voice_from_chat: false,
            muted: false,
            voice_text: String::new(),
            voice_model: String::new(),
            voice_config: Default::default(),
            voice: Default::default(),
            voice_scroll: ScrollHandle::new(),
            dictating: false,
            dictation_finish_requested: false,
            dictation_level: 0.0,
            dictation_elapsed_ms: 0,
            dictation_limit_secs: 60,
            dictation_speaking: false,
            dictation_at_limit: false,
            media_cancel: None,
            foreground_controls: None,
            generation: domains::generate::State::new(window, cx),
            preview: None,
            video_player: None,
            chat_media: Default::default(),
            residency: Value::Null,
            chat_load: None,
            chat_prefill: None,
            model_operation: None,
            model_load_page: None,
            model_load: ModelLoad::default(),
            model_picker_profiles: Value::Null,
            model_picker_profiles_request: 0,
            placement: Value::Null,
            dream_status: Value::Null,
            residency_request: 0,
            adapters_request: 0,
            dream_dismissed: false,
            copy_feedback: Default::default(),
            fatal: None,
            notice_auto_dismiss: None,
            delete_confirm_focus,
            _delete_confirm_blur,
            confirm_focus,
            confirm_tertiary_focus,
            pending_confirm: None,
            after_save_nav: None,
            sidebar_resize_focus: cx.focus_handle(),
            workspace_root: cx.focus_handle(),
            workspace_focus: cx.focus_handle(),
            window_save_generation: 0,
            window_title_applied: String::new(),
            menu_capabilities: shell::MenuCapabilities::default(),
            status_details_open: false,
            notice_details_open: false,
            status_timestamp: 0,
            notice_timestamp: 0,
            last_status_seen: String::new(),
            last_notice_seen: String::new(),
            desktop_in_flight: 0,
            agent_in_flight: 0,
            menu_bar,
            appearance,
            new_title: None,
            fast_model: false,
            naming: Default::default(),
            settings: Default::default(),
            after_configure: None,
            memory_pinned_only: false,
            memory_loading: false,
            memory_has_more: false,
            memory_total: None,
            memory_search_generation: 0,
            editor: Default::default(),
            inference: None,
            build: configure::Build::new(window, cx),
            fields: Fields::new(window, cx),
            computer: domains::computer::Controls::new(window, cx),
            chat_revision: 0,
            queued_in_flight: Default::default(),
            queue_client: None,
            connection_generation: 0,
            polling: false,
            busy: false,
            streaming: false,
            stopping: false,
            turn_id: None,
            interrupt_draft: None,
            stream_ready: false,
            streaming_chat: String::new(),
            streaming_revision: 0,
            status: String::new(),
            reply: String::new(),
            search,
            repo: cx.new(|cx| InputState::new(window, cx).placeholder("Hugging Face owner/repo")),
            file: cx.new(|cx| InputState::new(window, cx).placeholder("Filename.gguf")),
            sidebar_visible,
            sidebar_overlay_open: false,
            sidebar_width,
            picker: None,
            picker_return: None,
            composer_bounds: Default::default(),
            overlay_focus: cx.focus_handle(),
            filter,
            manage_filter,
            manage_selected: 0,
            palette_recents: Vec::new(),
            selected_index: 0,
            last_palette_pointer: None,
            picker_scroll: ScrollHandle::new(),
            agent_sessions: vec![],
            draft,
            _command_keys: command_keys,
            scroll: {
                let state = ListState::new(0, ListAlignment::Top, px(320.));
                state.set_follow_mode(FollowMode::Tail);
                state
            },
        };
        if let Some(width) = view.appearance["live_sidebar_width"].as_f64() {
            view.computer.live.width =
                domains::computer::sidebar::LiveSidebar::clamp_width(px(width as f32));
        }
        if let Some(side) = view.appearance["live_sidebar_side"].as_str() {
            view.computer.live.side = domains::computer::sidebar::LiveSidebarSide::parse(side);
        }
        cx.observe_window_bounds(window, |view, window, cx| {
            if cfg!(test) {
                return;
            }
            view.window_save_generation = view.window_save_generation.wrapping_add(1);
            let generation = view.window_save_generation;
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(450))
                    .await;
                let _ = this.update_in(cx, |view, window, _| {
                    if view.window_save_generation == generation {
                        view.save_window_bounds(window);
                    }
                });
            })
            .detach();
        })
        .detach();
        view.start(Job::Refresh);
        view
    }

    fn save_window_bounds(&mut self, window: &Window) {
        if cfg!(test) {
            return;
        }
        let window_bounds = window.window_bounds();
        if matches!(window_bounds, WindowBounds::Fullscreen(_)) {
            return;
        }
        let maximized =
            matches!(window_bounds, WindowBounds::Maximized(_)) || window.is_maximized();
        let bounds = window_bounds.get_bounds();
        let mut prefs = self.appearance.clone();
        if !prefs.is_object() {
            prefs = serde_json::json!({});
        }
        prefs["window_width"] = serde_json::json!(bounds.size.width.as_f32());
        prefs["window_height"] = serde_json::json!(bounds.size.height.as_f32());
        prefs["window_x"] = serde_json::json!(bounds.origin.x.as_f32());
        prefs["window_y"] = serde_json::json!(bounds.origin.y.as_f32());
        prefs["window_maximized"] = serde_json::json!(maximized);
        if settings::appearance::save(&prefs).is_ok() {
            self.appearance = prefs;
        }
    }

    pub(crate) fn fail_session(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.fatal = Some(message.clone());
        self.status = message;
    }

    pub(crate) fn recover_session(
        &mut self,
        reset_ui: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (jobs, rx) = tokio::sync::mpsc::unbounded_channel();
        self.runtime.spawn(session::run(rx, self.events_tx.clone()));
        self.jobs = jobs;
        self.fatal = None;
        self.status.clear();
        self.notice.clear();
        self.notice_auto_dismiss = None;
        self.busy = false;
        self.polling = false;
        self.streaming = false;
        self.stopping = false;
        self.turn_id = None;
        self.loading_page = None;
        self.picker = None;
        self.picker_return = None;
        self.after_discard = None;
        self.delete_confirm.disarm();
        self.download_action = false;
        self.download_in_flight = 0;
        self.manage.pirate.opening.clear();
        self.tools_request = false;
        self.hosts.switching = false;
        self.connections.error = None;
        self.download_error = None;
        self.sync_error = None;
        if reset_ui {
            self.page = Page::Chat;
            self.model_operation = None;
            self.model_load_page = None;
            self.model_load = ModelLoad::default();
            self.edit_parent = None;
            self.edit_snapshot = None;
            self.clear_stream_output();
            self.preview = None;
            self.chat_media = Default::default();
            self.foreground_controls = None;
            self.controls.clear();
        }
        self.start(Job::Refresh);
        if reset_ui && self.page == Page::Chat {
            self.draft.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn error_details_box(
        &self,
        id: &'static str,
        text_id: &'static str,
        raw: &str,
        cx: &App,
    ) -> AnyElement {
        let escaped = raw
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let details = div()
            .id(id)
            .mx(px(space::MD))
            .mb(px(space::SM))
            .max_h(px(144.))
            .overflow_y_scroll()
            .rounded(px(radius::CONTROL))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .p(px(space::SM))
            .child(
                gpui_kit::component::text::TextView::html(text_id, format!("<pre>{escaped}</pre>"))
                    .selectable(true)
                    .text_size(px(12.)),
            );
        #[cfg(test)]
        let details = {
            use gpui_kit::TestSupportExt as _;
            details.test_support()
        };
        details.into_any_element()
    }

    fn error_banner(&self, key: &'static str, raw: &str, cx: &Context<Self>) -> Div {
        let (summary, details) = error_summary_and_details(raw);
        let kind = notice_kind_for_text(raw);
        let (toggle_id, copy_id, details_id, details_text_id, copy_key, dismiss_id) = match key {
            "notice" => (
                "notice-details-toggle",
                "copy-notice-details",
                "notice-details",
                "notice-details-text",
                "copy-notice-details",
                "dismiss-notice",
            ),
            _ => (
                "status-details-toggle",
                "copy-status-details",
                "status-details",
                "status-details-text",
                "copy-status-details",
                "dismiss-status",
            ),
        };
        let open = match key {
            "notice" => self.notice_details_open,
            _ => self.status_details_open,
        };
        let stamp = match key {
            "notice" => self.notice_timestamp,
            _ => self.status_timestamp,
        };
        let copied = self.copy_feedback_is_copied(copy_key);
        let mut controls = row().gap(px(2.)).items_center().flex_shrink_0();
        if stamp > 0 {
            controls = controls.child(
                div()
                    .pr(px(space::XS))
                    .text_size(px(type_scale::CAPTION))
                    .text_color(cx.theme().muted_foreground)
                    .child(format_clock_local_secs(stamp)),
            );
        }
        if details.is_some() {
            let toggle_label = if open { "Hide details" } else { "Details" };
            controls = controls
                .child(
                    control(toggle_id, toggle_label, false, cx)
                        .small()
                        .tooltip(if open {
                            "Hide the raw error"
                        } else {
                            "Show the raw error"
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if key == "notice" {
                                v.notice_details_open = !v.notice_details_open;
                            } else {
                                v.status_details_open = !v.status_details_open;
                            }
                            cx.notify();
                        })),
                )
                .child(
                    icon_button(
                        copy_id,
                        if copied { Glyph::Check } else { Glyph::Copy },
                        if copied {
                            "Copied".to_owned()
                        } else {
                            "Copy error details".to_owned()
                        },
                    )
                    .ghost()
                    .size(px(ember::size::ICON_TARGET))
                    .on_click(cx.listener({
                        let raw = raw.to_owned();
                        move |v, _, _, cx| {
                            v.copy_to_clipboard(copy_key, raw.clone(), cx);
                        }
                    })),
                );
        }
        controls = controls.child(
            icon_button(dismiss_id, Glyph::X, "Dismiss")
                .ghost()
                .size(px(ember::size::ICON_TARGET))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if key == "notice" {
                        v.notice.clear();
                        v.notice_details_open = false;
                    } else {
                        v.status.clear();
                        v.status_details_open = false;
                    }
                    cx.notify();
                })),
        );
        let mut stack = column()
            .w_full()
            .child(notice_kind(summary, kind, cx).mx_5().my_1().child(controls));
        if open && let Some(details) = details {
            stack = stack.child(self.error_details_box(details_id, details_text_id, &details, cx));
        }
        stack
    }

    pub(crate) fn window_title_text(&self) -> String {
        let page = self.loading_page.as_ref().unwrap_or(&self.page);
        if *page == Page::Chat {
            if self.options.private {
                return "Incognito — Brazier".into();
            }
            if self.chat.is_empty() {
                return "New Chat — Brazier".into();
            }
            let title = self
                .chats
                .iter()
                .find(|chat| chat["id"] == self.chat)
                .map(|chat| text(&chat["title"]))
                .filter(|title| !title.trim().is_empty())
                .or_else(|| {
                    self.new_title
                        .as_ref()
                        .filter(|(id, title)| id == &self.chat && !title.trim().is_empty())
                        .map(|(_, title)| title.clone())
                })
                .unwrap_or_else(|| "Untitled chat".into());
            let title = title.replace(['\n', '\r'], " ");
            return format!("{} — Brazier", title.trim());
        }
        let label = match page {
            Page::Agent(id) => self
                .agent_sessions
                .iter()
                .find(|session| session["id"] == id.as_str())
                .map(|session| text(&session["title"]))
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Agent session".into()),
            Page::Steps(_) => {
                let title = text(&self.panel["session"]["title"]).trim().to_owned();
                if title.is_empty() {
                    "Computer steps".into()
                } else {
                    title
                }
            }
            other => other.label().to_owned(),
        };
        if label.is_empty() || label.eq_ignore_ascii_case("Brazier") {
            "Brazier".into()
        } else {
            format!("{} — Brazier", label)
        }
    }

    fn sync_chrome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = now_unix_secs();
        if self.status != self.last_status_seen {
            self.last_status_seen = self.status.clone();
            self.status_timestamp = if self.status.is_empty() { 0 } else { now };
        }
        if self.notice != self.last_notice_seen {
            self.last_notice_seen = self.notice.clone();
            self.notice_timestamp = if self.notice.is_empty() { 0 } else { now };
        }
        let title = self.window_title_text();
        if self.window_title_applied != title {
            window.set_window_title(&title);
            self.window_title_applied = title;
        }
        self.sync_menu_capabilities(cx);
    }

    fn fatal_panel(&self, error: &str, cx: &Context<Self>) -> AnyElement {
        let card = ember::section_card(cx)
            .id("fatal-panel")
            .role(Role::Alert)
            .aria_label("Brazier session ended")
            .max_w(px(560.))
            .child(
                row()
                    .gap_3()
                    .child(
                        Icon::new(Glyph::CircleAlert)
                            .with_size(px(22.))
                            .text_color(cx.theme().danger),
                    )
                    .child(heading("Brazier session ended")),
            )
            .child(
                div()
                    .text_size(px(type_scale::BODY))
                    .text_color(cx.theme().secondary_foreground)
                    .child(error.to_owned()),
            )
            .child(ember::hint(
                "Your saved conversations and draft are still here. Retry reconnects the background session, Restart UI returns to Chat, or Restart App relaunches Brazier.",
                cx,
            ))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        control("session-retry", "Retry", true, cx).on_click(cx.listener(
                            |v, _, window, cx| {
                                v.recover_session(false, window, cx);
                            },
                        )),
                    )
                    .child(
                        control("session-restart-ui", "Restart UI", false, cx).on_click(
                            cx.listener(|v, _, window, cx| {
                                v.recover_session(true, window, cx);
                            }),
                        ),
                    )
                    .child(
                        control("session-restart-app", "Restart App", false, cx)
                            .on_click(|_, _, cx| cx.restart()),
                    ),
            );
        column()
            .flex_1()
            .min_h_0()
            .id("fatal-scroll")
            .overflow_y_scroll()
            .items_center()
            .p_6()
            .child(card)
            .into_any_element()
    }

    fn schedule_notice_auto_dismiss(&mut self, cx: &mut Context<Self>) {
        if self.notice.is_empty() {
            self.notice_auto_dismiss = None;
            return;
        }
        if notice_kind_for_text(&self.notice) != NoticeKind::Success {
            self.notice_auto_dismiss = None;
            return;
        }
        if self.notice_auto_dismiss.as_deref() == Some(self.notice.as_str()) {
            return;
        }
        let text = self.notice.clone();
        self.notice_auto_dismiss = Some(text.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.notice == text {
                    view.notice.clear();
                    view.notice_auto_dismiss = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn preferences(&self) -> std::path::PathBuf {
        brazier_protocol::desktop::default_data_dir()
            .join(format!("gpui-{}.json", self.preference_scope))
    }
    // Searching the sidebar must not close a picker, clear a notice, or
    // trigger the incognito discard guard used by navigation jobs.
    fn search_messages(&mut self, query: &str) {
        self.search_error = None;
        self.searching = false;
        if query.is_empty() {
            self.matches = None;
        } else if self.busy {
            self.search_error = Some("Host busy. Press Enter to retry.".into());
        } else if self
            .jobs
            .send(Job::Search(self.search_request, query.to_owned()))
            .is_ok()
        {
            self.searching = true;
        } else {
            self.fail_session("Session ended. Restart Brazier.");
        }
    }

    fn schedule_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_request = self.search_request.wrapping_add(1);
        let request = self.search_request;
        self.search_error = None;
        let q = query.trim().to_owned();
        if q.is_empty() {
            self.matches = None;
            self.searching = false;
            return;
        }
        self.searching = true;
        let search = self.search.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(220))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.search_request != request {
                    return;
                }
                let current = search.read(cx).value().trim().to_owned();
                if current != q || current.is_empty() {
                    v.searching = false;
                    cx.notify();
                    return;
                }
                v.search_messages(&current);
                cx.notify();
            });
        })
        .detach();
    }

    fn remember(&mut self) {
        if self.preference_scope.is_empty() || self.options.private {
            return;
        }
        let path = self.preferences();
        let save = || -> anyhow::Result<()> {
            let dir = path.parent().unwrap();
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(
                &mut file,
                &serde_json::json!({
                    "model": if self.model_is_explicit { &self.model } else { "" },
                    "tools": self.options.tools,
                    "computer_model": self.computer.model,
                    "memory": self.options.memory,
                    "voice": self.voice_config.to_preferences()
                }),
            )?;
            file.persist(&path)?;
            Ok(())
        };
        if let Err(e) = save() {
            self.status = format!("Could not save preferences · {e}");
        }
    }
    fn current_draft_snapshot(&self, cx: &App) -> DraftSnapshot {
        DraftSnapshot {
            text: self.draft.read(cx).value().to_string(),
            files: self.options.files.clone(),
            file_sizes: self.attached_file_sizes.clone(),
            clipboard_images: self.options.clipboard_images.clone(),
            restored: self.options.restored.clone(),
        }
    }

    fn store_current_draft(&mut self, cx: &App) {
        // Private drafts are discarded with their conversation. The empty
        // chat ID is the unsent public draft, never an incognito session.
        if self.options.private {
            return;
        }
        let snapshot = self
            .edit_snapshot
            .take()
            .map(|edit| edit.draft)
            .unwrap_or_else(|| self.current_draft_snapshot(cx));
        if snapshot.is_empty() {
            self.drafts.remove(&self.chat);
        } else {
            self.drafts.insert(self.chat.clone(), snapshot);
        }
    }

    fn restore_current_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.options.private
            && let Some(snapshot) = self.drafts.remove(&self.chat)
        {
            self.apply_draft(snapshot, window, cx);
        }
    }

    fn apply_draft(
        &mut self,
        snapshot: DraftSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft_nonempty = !snapshot.text.trim().is_empty();
        self.draft
            .update(cx, |state, cx| state.set_value(snapshot.text, window, cx));
        self.options.files = snapshot.files;
        self.attached_file_sizes = snapshot.file_sizes;
        self.options.clipboard_images = snapshot.clipboard_images;
        self.options.restored = snapshot.restored;
    }

    fn begin_new_chat(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_chat(private, window, cx);
        self.restore_current_draft(window, cx);
        self.sidebar_overlay_open = false;
        self.draft.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn incognito_has_content(&self, cx: &App) -> bool {
        !self.messages.is_empty()
            || (self.streaming_this_chat() && !self.reply.is_empty())
            || !self.draft.read(cx).value().trim().is_empty()
            || self.options.has_attachments()
    }

    fn incognito_has_content_basic(&self) -> bool {
        !self.messages.is_empty()
            || (self.streaming_this_chat() && !self.reply.is_empty())
            || self.draft_nonempty
            || self.options.has_attachments()
    }

    fn search_hit_row(&mut self, cx: &App) -> Option<usize> {
        let (query, results) = self.matches.as_ref()?;
        if query.is_empty() || *query != self.search.read(cx).value().trim().to_lowercase() {
            return None;
        }
        let hit = results.iter().find(|row| row["id"] == self.chat)?["matches"]
            .as_array()?
            .iter()
            .find(|hit| hit["snippet"].is_string())?;
        let target = hit["message_id"].as_str()?;
        if let Some(index) = self.messages.displayed(None).row_index(target) {
            return Some(index);
        }
        // A hit can belong to an older branch. Keep the entire branch
        // visible so replying uses the selected conversation path.
        let leaf = session::descendant(&self.messages, target);
        let index = self.messages.displayed(Some(&leaf)).row_index(target)?;
        self.leaf = Some(leaf);
        Some(index)
    }

    fn chat_title(&self, id: &str) -> String {
        self.chats
            .iter()
            .find(|chat| chat["id"] == id)
            .map(|chat| {
                let title = text(&chat["title"]);
                if title.trim().is_empty() {
                    "New conversation".into()
                } else {
                    title
                }
            })
            .unwrap_or_else(|| "New conversation".into())
    }

    fn reset_chat(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.opening_chat = None;
        self.picker = None;
        self.picker_return = None;
        self.status.clear();
        self.notice.clear();
        self.clear_chat_state(private, window, cx);
        self.page = Page::Chat;
    }

    // A background deletion is not a navigation request. It can arrive
    // while a different workspace or another pending chat is in use.
    fn forget_current_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let removed = self.chat.clone();
        if self.opening_chat.as_ref() == Some(&removed) {
            self.opening_chat = None;
        }
        self.clear_chat_state(false, window, cx);
        self.drafts.remove(&removed);
        self.restore_current_draft(window, cx);
        if self.page == Page::Chat {
            self.notice = "This conversation was deleted on the host.".into();
        }
    }

    fn clear_chat_state(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.unqueue_follow_up(window, cx);
        self.store_current_draft(cx);
        self.attachment_error = None;
        self.send_error = None;
        self.failed_send = None;
        self.failed_regenerate = None;
        self.active_regenerate = None;
        self.regenerate_prev_leaf = None;
        // A public send can fail after the user has navigated away. Keep
        // its draft until the host confirms the save or the turn finishes.
        if !self.streaming || (self.options.private && self.streaming_this_chat()) {
            self.pending_send = None;
        }
        self.scroll.reset(0);
        self.scroll.set_follow_mode(FollowMode::Tail);
        self.slash_index = 0;
        self.slash_dismissed = false;
        // Discard private state when leaving incognito as well as when
        // starting another incognito chat.
        for key in ["private", "new-chat"] {
            self.coordinators.remove(key);
            if self.turn_coordinator_key.as_deref() == Some(key) {
                self.turn_coordinator_key = None;
            }
        }
        self.interrupt_draft = None;
        if self.chat_computer_active || self.interrupted_chat_computer(&self.chat) {
            self.close_chat_computer();
        }
        if self.computer.live.chat_api.is_some() {
            self.computer.live.detach();
            self.sync_computer_stream_quiet();
        }
        self.chat_revision = self.chat_revision.wrapping_add(1);
        self.chat.clear();
        self.messages.edit().clear();
        if !self.streaming_saved_chat() {
            self.clear_stream_output();
        }
        self.details.clear();
        self.leaf = None;
        self.edit_parent = None;
        self.edit_snapshot = None;
        self.delete_confirm.disarm();
        self.confirm_delete = false;
        self.chat_computer_proposal = None;
        self.computer.live.dismissed_auto = false;
        self.stats.clear();
        self.watching = false;
        self.preview = None;
        self.chat_media = Default::default();
        self.after_discard = None;
        self.sync_error = None;
        self.options.private = private;
        self.options.reasoning = None;
        self.options.reasoning_budget = None;
        self.options.reasoning_effort = None;
        self.options.clear_attachments();
        self.attached_file_sizes.clear();
        self.draft.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder("Message Brazier…", window, cx)
        });
        self.draft_nonempty = false;
        self.fields.clear_title(window, cx);
        self.rename_chat_id = None;
    }
    pub(crate) fn abort_agent_stream(&mut self) {
        if let Some((_, _, _, abort)) = self.agent_stream.take() {
            abort.abort();
        }
    }

    pub(crate) fn follow_agent_run(&mut self, session: &str, run: &str, cx: &mut Context<Self>) {
        if self
            .agent_stream
            .as_ref()
            .is_some_and(|(_, s, r, task)| s == session && r == run && !task.is_finished())
        {
            return;
        }
        self.abort_agent_stream();
        let Some(client) = self.queue_client.as_ref() else {
            return;
        };
        let host = self.connection_generation;
        let replay = &self.panel["replay"];
        let (after, through) = if replay["run"] == run {
            (
                replay["after"].as_i64().unwrap_or_default(),
                replay["through"].as_i64().unwrap_or_default(),
            )
        } else {
            (0, 0)
        };
        self.agent_stream_cursor = after;
        self.agent_live_text.clear();
        self.agent_live_reasoning.clear();
        self.agent_progress = None;
        self.agent_outcome = None;
        self.agent_live_blocks.clear();
        self.agent_approval_reviews.clear();
        self.agent_expanded_subagents.clear();
        self.agent_run_summary = None;
        self.agent_summary_collapsed = true;
        let abort = session::follow_agent_stream(
            client,
            after,
            through,
            host,
            session.to_owned(),
            run.to_owned(),
            self.events_tx.clone(),
        );
        self.agent_stream = Some((host, session.to_owned(), run.to_owned(), abort));
        cx.notify();
    }

    fn push_agent_live_text(&mut self, channel: &str, delta: &str) {
        if let Some(last) = self.agent_live_blocks.last_mut()
            && last["kind"] == "text"
            && last["channel"] == channel
            && let Value::String(content) = &mut last["content"]
        {
            content.push_str(delta);
        } else {
            self.agent_live_blocks.push(json!({
                "kind": "text",
                "channel": channel,
                "content": delta,
            }));
        }
    }

    fn restore_agent_summary(&mut self, session: &str, data: &mut Value) {
        // Older hosts only send a report on the live stream. Keep it on refresh.
        let Some(report) = data.get_mut("last_run_completion").map(Value::take) else {
            return;
        };
        if self
            .agent_stream
            .as_ref()
            .is_some_and(|(_, id, run, _)| id == session && report["runId"] != *run)
        {
            return;
        }
        let latest = &data["runs"][0];
        let summary = (report["type"] == "run-completed"
            && report["sessionId"] == session
            && data["session"]["last_run_status"] == "completed"
            && latest["status"] == "completed"
            && report["runId"].is_string()
            && report["runId"] == latest["id"])
            .then_some(report);
        if self.agent_run_summary.as_ref().map(|s| &s["runId"])
            != summary.as_ref().map(|s| &s["runId"])
        {
            self.agent_summary_collapsed = true;
            self.agent_outcome = None;
        }
        self.agent_run_summary = summary;
    }

    fn restore_agent_delegations(&mut self, data: &Value) {
        for child in panels::entries(&data["delegations"]) {
            // Preserve live activity when a slower refresh arrives.
            if self.agent_stream.as_ref().is_some_and(|(_, _, run, _)| {
                child["parentRunId"] == *run
                    && panels::entries(&data["runs"])
                        .iter()
                        .any(|r| r["id"] == *run && session::active_run(r))
            }) {
                continue;
            }
            self.upsert_agent_subagent(child, "snapshot");
        }
    }

    fn upsert_agent_subagent(&mut self, event: &Value, kind: &str) {
        let key = event["childSessionId"]
            .as_str()
            .or_else(|| event["toolCallId"].as_str())
            .unwrap_or_default()
            .to_owned();
        if key.is_empty() {
            return;
        }
        if matches!(kind, "subagent-queued" | "subagent-started")
            && !self
                .agent_subagents
                .iter()
                .any(|child| child["parentRunId"] == event["parentRunId"])
        {
            self.agent_team_open = true;
        }
        let child = if let Some(existing) = self.agent_subagents.iter_mut().find(|entry| {
            entry["childSessionId"]
                .as_str()
                .or_else(|| entry["toolCallId"].as_str())
                == Some(key.as_str())
        }) {
            if kind == "subagent-started" && event["childRunId"] != existing["childRunId"] {
                for key in [
                    "report",
                    "summary",
                    "error",
                    "approvals",
                    "toolActivity",
                    "usage",
                    "recoveryState",
                ] {
                    existing[key] = Value::Null;
                }
            }
            if let (Some(existing), Some(update)) = (existing.as_object_mut(), event.as_object()) {
                for (field, value) in update {
                    if !value.is_null() || field == "error" || field == "summary" {
                        existing.insert(field.clone(), value.clone());
                    }
                }
            }
            existing
        } else {
            self.agent_subagents.push(event.clone());
            self.agent_subagents.last_mut().unwrap()
        };
        if kind == "subagent-completed" || child["status"] != "awaiting-approval" {
            child["approvals"] = json!([]);
            child["approvalId"] = Value::Null;
        }
    }

    fn set_agent_session_status(&mut self, id: &str, status: &str) {
        if let Some(session) = self
            .agent_sessions
            .iter_mut()
            .find(|session| session["id"] == id)
        {
            session["last_run_status"] = json!(status);
        } else {
            let is_subagent = (matches!(&self.page, Page::Agent(current) if current == id)
                && (self.panel["session"]["runtime_metadata"]["kind"] == "subagent"
                    || self.panel["session"]["runtime_metadata"]["parent_session_id"]
                        .as_str()
                        .is_some()))
                || self
                    .agent_subagents
                    .iter()
                    .any(|child| child["childSessionId"] == id);
            if !is_subagent {
                self.agent_sessions.push(json!({
                    "id": id,
                    "title": "Agent task",
                    "last_run_status": status,
                }));
            }
        }
        if matches!(&self.page, Page::Agent(current) if current == id) {
            self.panel["session"]["last_run_status"] = json!(status);
        }
    }

    fn observe_agent_event(
        &mut self,
        session: &str,
        run: &str,
        event: &Value,
        cx: &mut Context<Self>,
    ) {
        let kind = text(&event["type"]);
        match kind.as_str() {
            "run-started" | "run-resumed" => {
                self.set_agent_session_status(session, "running");
            }
            "approval-required" => {
                self.set_agent_session_status(session, "awaiting-approval");
                // Foreground approvals are handled by apply_agent_event once the card is
                // installed. Only a background task needs a direct, location-bound decision.
                if self.page == Page::Agent(session.to_owned()) {
                    return;
                }
                if self.computer.agent_without_asking
                    && event["approval"]["tool"] == "computer_use"
                    && event["approval"]["execution_location"]["kind"].is_string()
                    && let Some(approval_id) = event["approval"]["id"].as_str()
                    && let Some(client) = &self.queue_client
                {
                    if !self.computer.auto_approved.insert(approval_id.to_owned()) {
                        return;
                    }
                    let api = client.api();
                    let session = session.to_owned();
                    let run = run.to_owned();
                    let approval = event["approval"].clone();
                    let events = self.events_tx.clone();
                    let host = self.connection_generation;
                    self.runtime.spawn(async move {
                        if let Err(error) = domains::agents::requests::decide_approval(
                            &api, &session, &run, &approval, true,
                        )
                        .await
                        {
                            let _ = events.unbounded_send(Event::BackgroundApprovalFailed(
                                host,
                                session,
                                format!("{error:#}"),
                            ));
                        }
                    });
                } else {
                    let summary = event["approval"]["summary"]
                        .as_str()
                        .filter(|summary| !summary.is_empty())
                        .unwrap_or("Approval needed");
                    self.agent_background_outcome =
                        Some(format!("Background task needs approval: {summary}"));
                }
            }
            "approval-resolved" => {
                self.set_agent_session_status(session, "running");
            }
            "question-asked" => {
                self.set_agent_session_status(session, "awaiting-input");
                if self.page != Page::Agent(session.to_owned()) {
                    self.agent_background_outcome = Some(format!(
                        "Background task is asking: {}",
                        text(&event["question"])
                    ));
                }
            }
            "question-answered" => {
                self.set_agent_session_status(session, "running");
            }
            "tool-completed" => {
                if event["tool"] == "computer_use" && self.page == Page::Agent(session.to_owned()) {
                    self.check_agent_live_computer(session, true, cx);
                }
            }
            // The run read a queued message, so it is no longer waiting.
            "message-committed" => {
                if let Some(id) = event["message"]["steerId"].as_str()
                    && let Some(queue) = self.followups.get_mut(session)
                {
                    queue.retain(|item| item.id.to_string() != id);
                }
            }
            "run-completed" | "run-failed" | "run-cancelled" | "run-interrupted" => {
                let status = match kind.as_str() {
                    "run-completed" => "completed",
                    "run-failed" => "failed",
                    "run-cancelled" => "cancelled",
                    _ => "interrupted",
                };
                self.set_agent_session_status(session, status);
                let detail = if kind == "run-completed" {
                    let summary = text(&event["summary"]);
                    if summary.is_empty() {
                        "Completed".to_owned()
                    } else {
                        summary
                    }
                } else if let Some(error) = event["error"].as_str().filter(|e| !e.is_empty()) {
                    error.to_owned()
                } else {
                    crate::panels::agent_status_label(status)
                };
                self.agent_outcomes
                    .insert(session.to_owned(), detail.clone());
                if self.page != Page::Agent(session.to_owned()) {
                    let title = self
                        .agent_sessions
                        .iter()
                        .find(|entry| entry["id"] == session)
                        .map(|entry| text(&entry["title"]))
                        .filter(|title| !title.is_empty())
                        .unwrap_or_else(|| "Agent task".into());
                    let capped: String = detail.chars().take(320).collect();
                    self.agent_background_outcome = Some(format!(
                        "Background task “{title}” {}: {capped}",
                        crate::panels::agent_status_label(status).to_lowercase()
                    ));
                    if self
                        .agent_stream
                        .as_ref()
                        .is_some_and(|(_, current, run_id, _)| current == session && run_id == run)
                    {
                        self.abort_agent_stream();
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn apply_agent_event(
        &mut self,
        session: &str,
        run: &str,
        event: Value,
        cx: &mut Context<Self>,
    ) {
        if self.page != Page::Agent(session.to_owned()) {
            return;
        }
        let sequence = event["sequence"].as_i64().unwrap_or_default();
        if sequence <= self.agent_stream_cursor && sequence != 0 {
            return;
        }
        if sequence > self.agent_stream_cursor {
            self.agent_stream_cursor = sequence;
        }
        let follow = self.agent_is_near_bottom();
        let kind = text(&event["type"]);
        match kind.as_str() {
            "run-started" | "run-resumed" => {
                self.agent_live_text.clear();
                self.agent_live_reasoning.clear();
                self.agent_progress = None;
                self.agent_outcome = None;
                self.agent_live_blocks.clear();
                self.agent_approval_reviews.clear();
                self.agent_expanded_subagents.clear();
                self.agent_run_summary = None;
            }
            "text-delta" => {
                let delta = text(&event["delta"]);
                if event["channel"] == "reasoning" {
                    self.agent_thinking_timer.start();
                    self.agent_live_reasoning.push_str(&delta);
                    self.push_agent_live_text("reasoning", &delta);
                } else {
                    self.agent_thinking_timer.pause();
                    self.agent_live_text.push_str(&delta);
                    self.push_agent_live_text("text", &delta);
                }
                self.agent_progress = None;
            }
            "model-loading" => {
                let message = text(&event["message"]);
                if !message.is_empty() {
                    self.agent_progress = Some(message);
                }
            }
            "prefill-progress" => {
                if let Some(label) = session::prefill_label(&event) {
                    self.agent_progress = Some(label);
                }
            }
            "message-committed" => {
                if let Some(msg) = event.get("message").filter(|m| m.is_object()) {
                    if let Some(list) = self.panel["data"].as_array_mut() {
                        let role = msg["role"].as_str().unwrap_or_default();
                        if role == "user"
                            && list.last().is_some_and(|last| {
                                last["id"]
                                    .as_str()
                                    .is_some_and(|id| id.starts_with("pending-"))
                                    && last["payload"]["content"] == msg["text"]
                            })
                        {
                            list.pop();
                        }
                        let duplicate = list.last().is_some_and(|last| {
                            last["role"] == role
                                && last["payload"]["text"] == msg["text"]
                                && last["payload"]["toolCalls"] == msg["toolCalls"]
                                && last["payload"]["toolCallId"] == msg["toolCallId"]
                        });
                        if !duplicate {
                            list.push(json!({ "role": role, "payload": msg }));
                        }
                    }
                    if msg["role"] == "assistant" {
                        self.agent_live_text.clear();
                        self.agent_live_reasoning.clear();
                        self.agent_live_blocks.clear();
                        self.agent_thinking_timer = Default::default();
                    }
                }
            }
            "compacted" => {
                if let Some(kept) = event["keptMessages"].as_array() {
                    self.panel["data"] = Value::Array(
                        kept.iter()
                            .map(|payload| json!({"role":payload["role"], "payload":payload}))
                            .collect(),
                    );
                }
                self.agent_live_text.clear();
                self.agent_live_reasoning.clear();
                self.agent_live_blocks.clear();
                self.agent_progress = Some("Context compacted".into());
            }
            "approval-required" => {
                let approval = event["approval"].clone();
                if approval.is_object() {
                    let approval_id = text(&approval["id"]);
                    if let Some(approvals) = self.panel["approvals"].as_object_mut() {
                        approvals.insert(approval_id.clone(), approval.clone());
                    }
                    if let Some(runs) = self.panel["runs"].as_array_mut() {
                        if let Some(existing) = runs.iter_mut().find(|r| r["id"] == run) {
                            existing["status"] = json!("awaiting-approval");
                            existing["approvalId"] = json!(approval_id);
                        } else {
                            runs.push(json!({
                                "id": run,
                                "status": "awaiting-approval",
                                "approvalId": approval_id
                            }));
                        }
                    }
                    self.agent_progress = None;
                    if approval["tool"] == "computer_use" && self.computer.agent_without_asking {
                        self.auto_approve_agent_computer(cx);
                    }
                }
            }
            "question-asked" => {
                self.panel["pending_question"] = event.clone();
                self.agent_progress = None;
            }
            "question-answered" => self.panel["pending_question"] = Value::Null,
            "approval-reviewed" => {
                let approval_id = text(&event["approvalId"]);
                if !approval_id.is_empty() {
                    let phase = text(&event["phase"]);
                    let event_tool = text(&event["tool"]);
                    let tool = if event_tool.is_empty() {
                        self.panel["approvals"][&approval_id]["tool"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned()
                    } else {
                        event_tool
                    };
                    let reason = event["reason"]
                        .as_str()
                        .or_else(|| event["auto_approval_reason"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    self.agent_approval_reviews
                        .insert(approval_id.clone(), event.clone());
                    let block = json!({
                        "kind": "approval",
                        "approval_id": approval_id,
                        "tool": tool,
                        "phase": phase,
                        "decision": event["decision"],
                        "auto_approved": event["autoApproved"],
                        "reason": reason,
                    });
                    if let Some(existing) = self.agent_live_blocks.iter_mut().find(|block| {
                        block["kind"] == "approval" && block["approval_id"] == approval_id
                    }) {
                        *existing = block;
                    } else {
                        self.agent_live_blocks.push(block);
                    }
                }
            }
            "approval-resolved" => {
                let approval_id = text(&event["approvalId"]);
                if let Some(approvals) = self.panel["approvals"].as_object_mut() {
                    approvals.remove(&approval_id);
                }
                if let Some(runs) = self.panel["runs"].as_array_mut() {
                    for entry in runs {
                        if entry["id"] == run {
                            entry["status"] = json!("running");
                            entry["approvalId"] = Value::Null;
                        }
                    }
                }
                let decided_by = event["decidedBy"]
                    .as_str()
                    .or_else(|| event["decidedByClientId"].as_str())
                    .or_else(|| event["decided_by_client_id"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                let status = text(&event["status"]);
                let note = event["note"].as_str().unwrap_or_default().to_owned();
                if !approval_id.is_empty() {
                    if let Some(existing) = self.agent_live_blocks.iter_mut().find(|block| {
                        block["kind"] == "approval" && block["approval_id"] == approval_id
                    }) {
                        existing["status"] = json!(status);
                        if !decided_by.is_empty() {
                            existing["decided_by"] = json!(decided_by.clone());
                        }
                        if !note.is_empty() {
                            existing["note"] = json!(note.clone());
                        }
                    } else {
                        let tool = text(&event["tool"]);
                        self.agent_live_blocks.push(json!({
                            "kind": "approval",
                            "approval_id": approval_id,
                            "tool": tool,
                            "phase": status,
                            "status": status,
                            "decided_by": decided_by,
                            "note": note,
                        }));
                    }
                }
            }
            "subagent-queued" | "subagent-started" | "subagent-progress" | "subagent-completed"
            | "subagent-recovery" => {
                self.upsert_agent_subagent(&event, &kind);
            }
            "tool-started" => {
                self.agent_thinking_timer.pause();
                self.agent_progress = None;
                let call_id = text(&event["toolCallId"]);
                if !call_id.is_empty() {
                    if let Some(outputs) = self.panel["tool_executions"].as_array_mut() {
                        let entry = outputs.iter_mut().find(|output| {
                            output["tool_call_id"] == call_id && output["run_id"] == run
                        });
                        let value = json!({
                            "id": format!("live-{run}-{call_id}"),
                            "run_id": run,
                            "tool_call_id": call_id,
                            "tool": event["tool"],
                            "arguments": event["args"],
                            "environment": event["environment"],
                            "status": "running",
                            "sandbox": event["sandbox"],
                            "output_preview": ""
                        });
                        if let Some(entry) = entry {
                            *entry = value;
                        } else {
                            outputs.push(value);
                        }
                    }
                    self.agent_live_blocks.push(json!({
                        "kind": "tool",
                        "tool_call_id": call_id,
                        "tool": event["tool"],
                    }));
                }
            }
            "tool-output" => {
                let call_id = text(&event["toolCallId"]);
                let chunk = text(&event["chunk"]);
                if let Some(outputs) = self.panel["tool_executions"].as_array_mut()
                    && let Some(output) = outputs
                        .iter_mut()
                        .find(|output| output["tool_call_id"] == call_id && output["run_id"] == run)
                {
                    if let Value::String(preview) = &mut output["output_preview"] {
                        preview.push_str(&chunk);
                    } else {
                        output["output_preview"] = Value::String(chunk);
                    }
                }
            }
            "tool-completed" => {
                let call_id = text(&event["toolCallId"]);
                if let Some(outputs) = self.panel["tool_executions"].as_array_mut()
                    && let Some(output) = outputs
                        .iter_mut()
                        .find(|output| output["tool_call_id"] == call_id && output["run_id"] == run)
                {
                    output["status"] = json!("completed");
                    output["output_preview"] = event["output"].clone();
                    output["environment"] = event["environment"].clone();
                    output["sandbox"] = event["sandbox"].clone();
                    output["exit_code"] = event["exitCode"].clone();
                    output["changed_paths"] = event["changedPaths"].clone();
                    output["truncated"] = event["truncated"].clone();
                    output["artifact_id"] = event["artifactId"].clone();
                    output["duration_ms"] = event["durationMs"].clone();
                    output["error"] = Value::Null;
                }
            }
            "tool-failed" => {
                let call_id = text(&event["toolCallId"]);
                if let Some(outputs) = self.panel["tool_executions"].as_array_mut()
                    && let Some(output) = outputs
                        .iter_mut()
                        .find(|output| output["tool_call_id"] == call_id && output["run_id"] == run)
                {
                    output["status"] = if event["denied"] == true {
                        json!("denied")
                    } else {
                        json!("failed")
                    };
                    output["error"] = event["error"].clone();
                    output["environment"] = event["environment"].clone();
                    output["sandbox"] = event["sandbox"].clone();
                    output["duration_ms"] = event["durationMs"].clone();
                }
            }
            "run-completed" | "run-failed" | "run-cancelled" | "run-interrupted" => {
                self.agent_live_text.clear();
                self.agent_live_reasoning.clear();
                self.agent_thinking_timer = Default::default();
                self.agent_progress = None;
                self.agent_live_blocks.clear();
                let summary = text(&event["summary"]);
                self.agent_outcome = Some(if kind == "run-completed" {
                    if summary.is_empty() {
                        "Run completed".to_owned()
                    } else {
                        format!("Run completed · {summary}")
                    }
                } else if let Some(error) = event["error"].as_str().filter(|e| !e.is_empty()) {
                    error.to_owned()
                } else {
                    match kind.as_str() {
                        "run-failed" => "Run failed".to_owned(),
                        "run-cancelled" => "Run cancelled".to_owned(),
                        _ => "Run interrupted".to_owned(),
                    }
                });
                if kind == "run-completed" {
                    let mut summary_value = event.clone();
                    if let Some(object) = summary_value.as_object_mut() {
                        object.remove("type");
                    }
                    self.agent_run_summary = Some(summary_value);
                }
                if self
                    .agent_stream
                    .as_ref()
                    .is_some_and(|(_, s, r, _)| s == session && r == run)
                {
                    self.abort_agent_stream();
                }
                if !self.busy {
                    self.start(Job::Work(Command::Visit(Page::Agent(session.to_owned()))));
                }
            }
            _ => {}
        }
        if follow {
            self.agent_scroll_to_bottom();
        }
        cx.notify();
    }

    pub(crate) fn abort_computer_stream(&mut self) {
        if let Some((_, _, abort)) = self.computer_stream.take() {
            abort.abort();
        }
        self.computer.live_thought = None;
        self.computer.live.stream_error = None;
    }

    pub(crate) fn follow_computer_preview_quiet(&mut self, id: &str) {
        if self
            .computer_stream
            .as_ref()
            .is_some_and(|(host, current, abort)| {
                *host == self.connection_generation && current == id && !abort.is_finished()
            })
        {
            return;
        }
        self.abort_computer_stream();
        let Some(client) = self.queue_client.as_ref() else {
            return;
        };
        let host = self.connection_generation;
        let api = if self.page == Page::Chat {
            self.computer
                .live
                .chat_api
                .clone()
                .unwrap_or_else(|| client.api())
        } else {
            client.api()
        };
        let abort = session::follow_computer_stream(
            client,
            api,
            host,
            id.to_owned(),
            self.events_tx.clone(),
        );
        self.computer_stream = Some((host, id.to_owned(), abort));
    }

    /// Keep the live SSE screencast aligned with whichever interactive computer
    /// session is visible (either `Page::Steps(id)` or the Live Device &
    /// Browser Sidebar on Chat / Agent), and stop it otherwise.
    pub(crate) fn sync_computer_stream(&mut self, cx: &mut Context<Self>) {
        self.sync_computer_stream_quiet();
        cx.notify();
    }

    pub(crate) fn sync_computer_stream_quiet(&mut self) {
        self.computer.live.sync_workspace(&self.page);
        if let Page::Steps(id) = self.page.clone() {
            if matches!(
                self.panel["session"]["target"].as_str(),
                Some("browser" | "android" | "ios_simulator" | "isolated")
            ) {
                self.follow_computer_preview_quiet(&id);
                return;
            }
            self.abort_computer_stream();
            return;
        }
        if self.supports_live_sidebar()
            && self.computer.live.open
            && let Some(id) = self.computer.live.session_id.clone()
        {
            self.follow_computer_preview_quiet(&id);
            return;
        }
        self.abort_computer_stream();
    }

    fn streaming_here(&self) -> bool {
        self.page == Page::Chat && self.streaming_this_chat()
    }

    fn streaming_this_chat(&self) -> bool {
        self.streaming
            && self.streaming_revision == self.chat_revision
            && self.chat == self.streaming_chat
    }

    fn auto_approve_agent_computer(&mut self, cx: &mut Context<Self>) {
        if !self.computer.agent_without_asking || self.busy {
            return;
        }
        let Page::Agent(session) = self.page.clone() else {
            return;
        };
        for run in panels::entries(&self.panel["runs"]) {
            if run["status"] != "awaiting-approval" {
                continue;
            }
            let Some(approval_id) = run["approvalId"].as_str() else {
                continue;
            };
            let approval = self.panel["approvals"].get(approval_id);
            let Some(approval) = approval.filter(|approval| approval["tool"] == "computer_use")
            else {
                continue;
            };
            if !self.computer.auto_approved.insert(approval_id.to_owned()) {
                continue;
            }
            self.start(Job::Work(Command::Decide(
                session.clone(),
                text(&run["id"]),
                approval.clone(),
                true,
                "once",
                None,
            )));
            cx.notify();
            return;
        }
    }

    pub(crate) fn desktop_busy(&self) -> bool {
        self.busy || self.desktop_in_flight > 0
    }

    pub(crate) fn agent_busy(&self) -> bool {
        self.busy || self.agent_in_flight > 0
    }

    fn has_unsaved_edits(&self, cx: &App) -> bool {
        self.has_unsaved_editor_edits(cx)
            || matches!(self.page, Page::Preferences(section) if self.settings.dirty(section, cx))
    }

    fn has_unsaved_editor_edits(&self, cx: &App) -> bool {
        (matches!(self.page, Page::Profile(_)) && self.editor.dirty(cx))
            || (self.picker == Some(Picker::Inference)
                && self.inference.as_ref().is_some_and(|state| state.dirty(cx)))
    }

    fn open_confirm(&mut self, action: ConfirmAction, window: &mut Window, cx: &mut Context<Self>) {
        let destructive = matches!(
            action,
            ConfirmAction::DeleteRuntime(_)
                | ConfirmAction::DeleteModel { .. }
                | ConfirmAction::RemoveTorrent(_)
        );
        if matches!(action, ConfirmAction::Unsaved(_)) {
            self.confirm_focus.cancel.focus(window, cx);
        } else {
            self.confirm_focus.open(destructive, window, cx);
        }
        self.pending_confirm = Some(action);
        cx.notify();
    }

    fn close_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_confirm = None;
        self.confirm_focus.close(window, cx);
        cx.notify();
    }

    pub(crate) fn confirm_delete_model(
        &mut self,
        id: String,
        external: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.open_confirm(ConfirmAction::DeleteModel { id, external }, window, cx);
    }

    pub(crate) fn confirm_remove_torrent(
        &mut self,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.open_confirm(ConfirmAction::RemoveTorrent(hash), window, cx);
    }

    pub(crate) fn has_blocking_modal(&self) -> bool {
        self.pending_confirm.is_some()
            || self.settings.pending.is_some()
            || self.after_discard.is_some()
            || self.updater.is_confirming_install()
    }

    fn guard_route_entry(
        &mut self,
        entry: &shell::Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(entry, shell::Entry::Visit(page) if *page == self.page) {
            return false;
        }
        let leaves = matches!(
            entry,
            shell::Entry::Quit
                | shell::Entry::Refresh
                | shell::Entry::Visit(_)
                | shell::Entry::Mode(_)
                | shell::Entry::ChooseModel
                | shell::Entry::Search
                | shell::Entry::Manage
                | shell::Entry::OpenSettings
                | shell::Entry::Connections
                | shell::Entry::Welcome
                | shell::Entry::New
                | shell::Entry::Incognito
                | shell::Entry::Privacy
                | shell::Entry::CheckUpdates
                | shell::Entry::About
                | shell::Entry::Model(_)
                | shell::Entry::Chat(_)
                | shell::Entry::OpenInference
        );
        if !leaves || !self.has_unsaved_editor_edits(cx) {
            return false;
        }
        self.open_confirm(
            ConfirmAction::Unsaved(PendingNav::Entry(entry.clone())),
            window,
            cx,
        );
        true
    }

    pub(crate) fn guard_page_visit(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if page == self.page || !self.has_unsaved_editor_edits(cx) {
            return false;
        }
        self.open_confirm(ConfirmAction::Unsaved(PendingNav::Page(page)), window, cx);
        true
    }

    pub(crate) fn guard_picker_dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_confirm.is_none()
            && self.picker == Some(Picker::Inference)
            && self.inference.as_ref().is_some_and(|state| state.dirty(cx))
        {
            self.open_confirm(
                ConfirmAction::Unsaved(PendingNav::DismissInference),
                window,
                cx,
            );
            return true;
        }
        false
    }

    pub(crate) fn guard_host_job(
        &mut self,
        job: Job,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.has_unsaved_editor_edits(cx) {
            self.open_confirm(
                ConfirmAction::Unsaved(PendingNav::HostJob(Box::new(job))),
                window,
                cx,
            );
        } else if let Page::Preferences(section) = self.page
            && self.settings.dirty(section, cx)
        {
            self.confirm_focus.open(true, window, cx);
            self.settings.pending = Some(settings::PendingLeave::Job(Box::new(job)));
            cx.notify();
        } else {
            return false;
        }
        true
    }

    pub(crate) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_editor_edits(cx) {
            self.open_confirm(ConfirmAction::Unsaved(PendingNav::Quit), window, cx);
            cx.stop_propagation();
            return;
        }
        if let Page::Preferences(section) = self.page
            && self.settings.dirty(section, cx)
        {
            self.confirm_focus.open(true, window, cx);
            self.settings.pending = Some(crate::settings::PendingLeave::Entry(shell::Entry::Quit));
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.options.private && self.incognito_has_content(cx) {
            self.after_discard = Some(AfterDiscard::Quit);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        cx.quit();
    }

    fn execute_pending_nav(
        &mut self,
        nav: PendingNav,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match nav {
            PendingNav::Page(page) => self.navigate(page),
            PendingNav::Entry(entry) => self.execute(&entry, window, cx),
            PendingNav::Quit => cx.quit(),
            PendingNav::Job(job) | PendingNav::HostJob(job) => self.start(*job),
            PendingNav::DismissInference => {
                self.inference = None;
                self.picker = None;
                if let Some(focus) = self.picker_return.take() {
                    focus.focus(window, cx);
                }
                cx.notify();
            }
        }
    }

    fn discard_current_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.page, Page::Profile(_)) {
            self.editor.reset_fields(window, cx);
            self.editor.error = None;
        }
        if self.picker == Some(Picker::Inference) {
            self.inference = None;
        }
        cx.notify();
    }

    fn confirm_unsaved_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ConfirmAction::Unsaved(nav)) = self.pending_confirm.take() else {
            return;
        };
        self.confirm_focus.close(window, cx);
        self.discard_current_edits(window, cx);
        self.execute_pending_nav(nav, window, cx);
        cx.notify();
    }

    fn confirm_unsaved_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ConfirmAction::Unsaved(nav)) = self.pending_confirm.take() else {
            return;
        };
        self.confirm_focus.close(window, cx);
        if let Page::Profile(id) = self.page.clone() {
            match self.editor.collect(cx) {
                Ok(profile) => {
                    let original = self.editor.original.clone();
                    self.after_save_nav = Some(nav);
                    self.start(Job::Work(Command::Profile(id, profile, original)));
                    cx.notify();
                    return;
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    self.editor.error = Some(message.clone());
                    self.status = message;
                    self.pending_confirm = Some(ConfirmAction::Unsaved(nav));
                    cx.notify();
                    return;
                }
            }
        }
        if self.picker == Some(Picker::Inference) {
            self.after_save_nav = Some(nav);
            self.save_inference(window, cx);
            cx.notify();
            return;
        }
        self.execute_pending_nav(nav, window, cx);
    }

    fn confirm_modal(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let action = self.pending_confirm.as_ref()?;
        match action {
            ConfirmAction::ChangeModel(target) => {
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let target = target.clone();
                Some(ember::confirm_dialog(
                    "change-model-confirm",
                    "Interrupt running tasks?",
                    "Changing the model will interrupt tasks running on this host, including tasks from other clients.",
                    "Continue",
                    true,
                    false,
                    &self.confirm_focus,
                    move |window, cx| {
                        let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                    },
                    move |window, cx| {
                        let _ = confirm.update(cx, |v, cx| {
                            v.close_confirm(window, cx);
                            v.start(Job::Work(Command::ConfirmModel(target.clone())));
                        });
                    },
                    cx,
                ))
            }
            ConfirmAction::DeleteRuntime(id) => {
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let id = id.clone();
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let id = id.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        v.manage.runtime_installs.clear();
                        v.delete_runtime_id(id.clone(), cx);
                    });
                };
                Some(ember::confirm_dialog(
                    "delete-runtime-confirm",
                    "Delete runtime?",
                    "Remove this runtime from Brazier? Engine files managed by Brazier are removed. Downloaded models and other runtimes are kept. This cannot be undone.",
                    "Delete runtime",
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::DeleteModel { id, external } => {
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let id = id.clone();
                let external = *external;
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let id = id.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        v.delete_model_from_disk(id.clone(), cx);
                    });
                };
                Some(ember::confirm_dialog(
                    "delete-model-confirm",
                    "Delete model from disk?",
                    if external {
                        "Brazier did not download this model. Deleting removes the file from its external folder. This cannot be undone."
                    } else {
                        "Deleting removes this model's files from the host, including its vision projector if attached. This cannot be undone."
                    },
                    if external {
                        "Delete external file"
                    } else {
                        "Delete model"
                    },
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::RemoveTorrent(hash) => {
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let hash = hash.clone();
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let hash = hash.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        v.pirate(
                            domains::models::pirate::Operation::Torrent(hash.clone(), "remove"),
                            cx,
                        );
                    });
                };
                Some(ember::confirm_dialog(
                    "remove-torrent-confirm",
                    "Remove torrent?",
                    "Removing this torrent stops sharing and removes it from the list. Downloaded and installed files stay on disk.",
                    "Remove torrent",
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::ServerSave { payload } => {
                let payload = payload.clone();
                let uptime = self.panel["uptime_ms"]
                    .as_u64()
                    .map(|ms| crate::ember::format_elapsed(std::time::Duration::from_millis(ms)));
                let message = match uptime {
                    Some(uptime) => format!(
                        "Applying server settings restarts the local server. The daemon has been running for {uptime}; active replies, downloads, and agent tasks may be interrupted."
                    ),
                    None => "Applying server settings restarts the local server. Active replies, downloads, and agent tasks may be interrupted.".to_owned(),
                };
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let payload = payload.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        if v.settings.pending.is_some() {
                            v.after_configure = v.settings.pending.take();
                        }
                        v.start(Job::Work(Command::Configure(
                            workspace::preferences::Change::OpenAiServer(payload),
                        )));
                        cx.notify();
                    });
                };
                Some(ember::confirm_dialog(
                    "settings-confirm",
                    "Apply server settings?",
                    &message,
                    "Apply and Restart",
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::RemoveIntegration { section, id, name } => {
                let section = *section;
                let id = id.clone();
                let name = name.clone();
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let id = id.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        v.start(Job::Work(Command::Configure(
                            workspace::preferences::Change::Remove(section, id),
                        )));
                        cx.notify();
                    });
                };
                Some(ember::confirm_dialog(
                    "settings-confirm",
                    if section == settings::Section::Skills {
                        "Remove skill?"
                    } else {
                        "Remove server?"
                    },
                    if section == settings::Section::Skills {
                        format!(
                            "Remove {name}? Its folder and every file in it are deleted from this host."
                        )
                    } else {
                        format!(
                            "Remove {name}? Saved credentials and its cached tools or models are removed from this host."
                        )
                    },
                    "Remove Server",
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::RemoveKnowledge { kind, id } => {
                let kind = kind.clone();
                let id = id.clone();
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let kind = kind.clone();
                    let id = id.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        v.remove_knowledge_source(kind, id, cx);
                        cx.notify();
                    });
                };
                Some(ember::confirm_dialog(
                    "settings-confirm",
                    "Remove knowledge source?",
                    "Remove this offline knowledge source? Its indexed data will be removed from the host.",
                    "Remove source",
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::ClearHostKey { id } => {
                let id = id.clone();
                let name = self
                    .hosts
                    .saved
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "this host".to_owned());
                let cancel = cx.weak_entity();
                let confirm = cx.weak_entity();
                let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let id = id.clone();
                    let _ = confirm.update(cx, |v, cx| {
                        v.close_confirm(window, cx);
                        v.clear_saved_key(id, cx);
                        cx.notify();
                    });
                };
                Some(ember::confirm_dialog(
                    "settings-confirm",
                    "Clear saved API key?",
                    format!(
                        "Remove the saved API key for {name} from the OS credential store? The host profile and address stay saved, but connecting again requires a new key."
                    ),
                    "Clear API Key",
                    true,
                    false,
                    &self.confirm_focus,
                    on_cancel,
                    on_confirm,
                    cx,
                ))
            }
            ConfirmAction::Unsaved(_) => {
                let cancel = cx.weak_entity();
                let discard = cx.weak_entity();
                let save = cx.weak_entity();
                let cancel_click = move |window: &mut Window, cx: &mut gpui_kit::App| {
                    let _ = cancel.update(cx, |v, cx| v.close_confirm(window, cx));
                };
                let _ = (&discard, &save);
                let cancel_key = cancel_click.clone();
                let backdrop = div()
                    .id("unsaved-backdrop")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .occlude()
                    .bg(gpui_kit::rgb(0x000000).opacity(0.42))
                    .on_click(move |_, window, cx| cancel_key(window, cx));
                let cancel_button = control("unsaved-cancel", "Cancel", false, cx)
                    .track_focus(&self.confirm_focus.cancel)
                    .on_click(cx.listener(|v, _, window, cx| v.close_confirm(window, cx)));
                let discard_button = control("unsaved-discard", "Discard", false, cx)
                    .danger()
                    .track_focus(&self.confirm_tertiary_focus)
                    .on_click(
                        cx.listener(|v, _, window, cx| v.confirm_unsaved_discard(window, cx)),
                    );
                let save_button = control("unsaved-save", "Save", true, cx)
                    .track_focus(&self.confirm_focus.confirm)
                    .on_click(cx.listener(|v, _, window, cx| v.confirm_unsaved_save(window, cx)));
                let dialog = column()
                    .id("unsaved-dialog")
                    .role(Role::AlertDialog)
                    .aria_label("Unsaved changes")
                    .aria_description(
                        "You have unsaved changes. Save them before leaving, discard them, or cancel to keep editing.",
                    )
                    .track_focus(&self.confirm_focus.dialog)
                    .focus_trap("unsaved-focus-trap", &self.confirm_focus.dialog)
                    .w(px(440.))
                    .max_w(relative(0.92))
                    .p(px(ember::space::LG + ember::space::XS))
                    .gap(px(ember::space::MD))
                    .rounded(px(ember::radius::CARD))
                    .bg(cx.theme().popover)
                    .text_color(cx.theme().popover_foreground)
                    .border_1()
                    .border_color(cx.theme().border)
                    .shadow_xl()
                    .occlude()
                    .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            window.prevent_default();
                            cx.stop_propagation();
                            cancel_click(window, cx);
                        }
                    })
                    .child(
                        div()
                            .text_size(px(type_scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Unsaved changes"),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::BODY))
                            .line_height(relative(1.45))
                            .text_color(cx.theme().secondary_foreground)
                            .child(
                                "You have unsaved changes. Save them before leaving, discard them, or cancel to keep editing.",
                            ),
                    )
                    .child(
                        row()
                            .justify_end()
                            .gap(px(ember::space::SM))
                            .child(cancel_button)
                            .child(discard_button)
                            .child(save_button),
                    );
                Some(backdrop.child(dialog).into_any_element())
            }
        }
    }

    fn start(&mut self, job: Job) {
        let job = match &job {
            Job::Refresh if self.page == Page::Models && !self.options.private => {
                Job::Work(Command::Visit(Page::Models))
            }
            Job::Work(Command::Visit(page)) => {
                self.refresh_model_files(page).map_or(job, Job::Work)
            }
            _ => job,
        };
        if matches!(&job,Job::Work(Command::Visit(page)) if !page.available_in_build())
            || (!cfg!(voice_enabled)
                && matches!(
                    job,
                    Job::Work(Command::Voice(domains::voice::types::VoiceAction::Start(_)))
                ))
        {
            return;
        }
        if self.busy {
            return;
        }
        let requested_kind = job.kind();
        if requested_kind == session::JobKind::Navigate {
            self.start_voice_from_chat = false;
        }
        if requested_kind == session::JobKind::Model && !self.can_manage() {
            self.notice = "Changing models requires management permission on this host.".into();
            return;
        }
        if requested_kind == session::JobKind::Model && self.model_operation.is_some() {
            return;
        }
        if matches!(
            requested_kind,
            session::JobKind::Voice
                | session::JobKind::Generate
                | session::JobKind::Desktop
                | session::JobKind::Dictate
        ) && self.controls.contains_key(&requested_kind)
        {
            return;
        }
        if matches!(job, Job::Send { .. } | Job::Regenerate { .. }) {
            if self.model_operation.is_some() {
                return;
            }
            if let Job::Send { options, .. } | Job::Regenerate { options, .. } = &job {
                self.chat_computer_active |= !options.chat_computer.is_empty();
            }
            if let Job::Regenerate {
                chat,
                model,
                history,
                options,
            } = &job
            {
                self.active_regenerate = Some(ChatJobPayload::Regenerate {
                    chat: chat.clone(),
                    model: model.clone(),
                    history: history.clone(),
                    options: options.clone(),
                });
                self.failed_regenerate = None;
            } else {
                self.active_regenerate = None;
                self.regenerate_prev_leaf = None;
            }
            self.picker = None;
            self.confirm_delete = false;
            self.edit_snapshot = None;
            self.sync_error = None;
            if self.streaming {
                // Only queue behind an active turn in the SAME conversation.
                if self.stopping || !self.streaming_here() {
                    return;
                }
                self.submit_chat_job(job, None);
                return;
            }
            self.notice.clear();
            self.stats.clear();
            self.clear_stream_output();
            self.chat_computer_proposal = None;
            self.status = "Sending…".into();
            self.submit_chat_job(job, None);
            return;
        }
        let is_download_cmd = matches!(
            job,
            Job::Work(
                Command::Download(..)
                    | Command::Transfer(..)
                    | Command::CancelBuild(_)
                    | Command::ModelManage(domains::models::requests::Edit::HubDownload(..))
                    | Command::ModelManage(domains::models::requests::Edit::ClearFinished)
            )
        );
        if is_download_cmd && self.picker.is_none() {
            self.download_error = None;
            if self.jobs.send(job).is_ok() {
                self.download_action = true;
                self.download_in_flight += 1;
            } else {
                self.download_error = Some("Session ended. Restart Brazier.".into());
                self.fail_session("Session ended. Restart Brazier.");
            }
            return;
        }
        let switching = matches!(
            job,
            Job::Connect(_) | Job::Work(Command::Reconnect(_) | Command::Claim(..))
        );
        let sheet = self.picker == Some(Picker::Connections);
        if sheet && switching && self.options.private {
            self.restore_connections();
        }
        let keep_chat_settings_picker = self.picker == Some(Picker::Settings)
            && matches!(job, Job::Work(Command::Configure(_)));
        if (!sheet || (switching && self.options.private)) && !keep_chat_settings_picker {
            self.picker = None;
        }
        if (!sheet || switching)
            && self.options.private
            && !matches!(
                job,
                Job::Send { .. }
                    | Job::Regenerate { .. }
                    | Job::Refresh
                    | Job::RescanModels { .. }
                    | Job::Work(Command::Load(_))
                    | Job::Work(Command::Dictate(_))
                    | Job::Work(Command::Visit(Page::Tools))
                    | Job::Work(Command::Configure(_))
            )
        {
            if self.incognito_has_content_basic() {
                self.after_discard = Some(AfterDiscard::Start(Box::new(job)));
                return;
            }
            self.after_discard = None;
            // Leaving an empty incognito chat resets private mode so it does
            // not leak into Manage, Export, or other workspaces.
            self.options.private = false;
        }
        let submitting_task = matches!(
            job,
            Job::Work(
                Command::StartBrowser(..)
                    | Command::StartComputerTarget { .. }
                    | Command::BrowserTask(..)
            )
        );
        if submitting_task && self.desktop_busy() {
            return;
        }
        if switching
            || submitting_task
            || matches!(
                &job,
                Job::Work(
                    Command::Visit(_) | Command::StopComputer(_) | Command::DeleteComputer(_)
                ) | Job::Open(_)
            )
        {
            self.computer.leave_task();
        }
        if let Job::Open(id) = &job {
            self.opening_chat = Some(id.clone());
            self.loading_page = None;
        } else if matches!(job, Job::Work(Command::Visit(_))) {
            self.opening_chat = None;
        }
        if let Job::Work(Command::Rename(id, _) | Command::Remove(id)) = &job
            && let Some(task) = self.naming.remove(id)
        {
            task.abort();
        }
        self.hosts.switching = switching;
        if sheet {
            self.connections.error = None;
            self.status = if switching {
                "Connecting…"
            } else {
                "Working…"
            }
            .into();
            let exclusive = job.is_exclusive();
            let sent = self.jobs.send(job).is_ok();
            if exclusive {
                self.busy = sent;
            }
            if !sent {
                self.hosts.switching = false;
                self.status.clear();
                self.connections.error = Some("Session ended. Restart Brazier.".into());
                self.fail_session("Session ended. Restart Brazier.");
            }
            return;
        }
        self.confirm_delete = false;
        self.sync_error = None;
        self.notice.clear();
        // A browser session keeps showing its last page between steps.
        if !matches!(
            (&self.page, &self.preview),
            (Page::Steps(id), Some((shown, _))) if id == shown
        ) {
            self.preview = None;
        }
        if matches!(
            job,
            Job::Work(Command::Visit(Page::Customization | Page::Updates))
        ) {
            if matches!(job, Job::Work(Command::Visit(Page::Updates))) {
                self.updater.check();
            }
            self.status.clear();
            self.page = Page::Customization;
            self.manage_page = Page::Customization;
            self.panel = Value::Null;
            self.settings = Default::default();
            self.persist_manage_page();
            return;
        }
        if matches!(job, Job::Work(Command::Visit(Page::Host))) {
            self.status.clear();
            self.page = Page::Host;
            self.panel = Value::Null;
            return;
        }
        if matches!(job, Job::Work(Command::Visit(Page::Support))) {
            self.page = Page::Support;
            self.panel = Value::Null;
        }
        // Keep the loaded page and its form together until the new panel arrives.
        match &job {
            Job::Work(Command::Visit(Page::Models)) | Job::Refresh | Job::RescanModels { .. }
                if self.page == Page::Models =>
            {
                self.manage.models_loading = true;
            }
            _ => {}
        }
        if let Job::Work(Command::Visit(page)) = &job
            && *page != self.page
        {
            self.loading_page = Some(page.clone());
        }
        self.status = match job {
            Job::Connect(_) | Job::Work(Command::Reconnect(_) | Command::Claim(..)) => {
                "Connecting…"
            }
            Job::RecoverLocal => "Reconnecting to the Brazier service…",
            Job::Send { .. } | Job::Regenerate { .. } => "Sending…",
            Job::Work(Command::Desktop(..) | Command::ResumeDesktop(..)) => {
                self.page = Page::Control;
                self.panel = Value::Null;
                "Starting safety indicator and Escape shortcut…"
            }
            Job::Work(Command::Voice(domains::voice::types::VoiceAction::Start(ref config))) => {
                self.voice_live = true;
                self.muted = false;
                self.voice_text.clear();
                self.voice.on_start(config);
                "Starting voice…"
            }
            Job::Work(Command::Dictate(_)) => {
                self.dictating = true;
                self.dictation_finish_requested = false;
                self.dictation_level = 0.0;
                self.dictation_elapsed_ms = 0;
                self.dictation_limit_secs = 60;
                self.dictation_speaking = false;
                self.dictation_at_limit = false;
                "Opening microphone…"
            }
            Job::Work(Command::PlayVideo(_)) => {
                self.media_cancel = Some("Cancel download");
                "Preparing video playback…"
            }
            Job::Work(Command::OpenExternalVideo(_)) => "Opening video externally…",
            Job::Work(Command::CancelGenerate) => "Stopping generation…",
            Job::Work(Command::Preview(ref blob))
                if matches!(blob["mime_type"].as_str(), Some("video/mp4" | "video/webm")) =>
            {
                self.media_cancel = Some("Cancel preview");
                "Preparing video preview…"
            }
            Job::Work(Command::Generate(..)) => {
                self.media_cancel = Some("Cancel generation");
                "Generating media…"
            }
            _ => "Loading…",
        }
        .into();
        let kind = job.kind();
        let key = job.operation_key();
        let exclusive = job.is_exclusive();
        let starts_generation = matches!(&job, Job::Work(Command::Generate(..)));
        let model_operation = match &job {
            Job::Work(Command::Load(id) | Command::ConfirmModel(Some(id))) => {
                Some(Command::Load(id.clone()))
            }
            Job::Work(Command::Unload | Command::ConfirmModel(None)) => Some(Command::Unload),
            _ => None,
        };
        let agent_page = matches!(self.page, Page::Agent(_));
        let job = match job {
            // Subagents need their slots reserved when the model loads.
            Job::Work(Command::Load(id)) if agent_page => Job::Work(Command::LoadAgent(id, false)),
            Job::Work(Command::ConfirmModel(Some(id))) if agent_page => {
                Job::Work(Command::LoadAgent(id, true))
            }
            Job::Work(
                action @ (Command::Desktop(..)
                | Command::ResumeDesktop(..)
                | Command::Generate(..)
                | Command::Preview(_)
                | Command::PlayVideo(_)
                | Command::Dictate(_)
                | Command::Voice(domains::voice::types::VoiceAction::Start(_))),
            ) => {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                self.controls
                    .entry(kind)
                    .or_default()
                    .push((key.clone(), tx.clone()));
                self.foreground_controls = Some(tx);
                Job::Controlled(action, rx)
            }
            other => other,
        };
        let sent = self.jobs.send(job).is_ok();
        if sent && submitting_task {
            self.computer.pending_task_auto = Some(self.computer.auto_loop);
        }
        if sent && model_operation.is_some() {
            self.model_load_page =
                matches!(model_operation, Some(Command::Load(_))).then(|| self.page.clone());
            self.model_operation = model_operation;
            self.model_load = ModelLoad::default();
            self.model_error = None;
            self.residency_request = self.residency_request.wrapping_add(1);
        }
        if exclusive {
            self.busy = sent;
        }
        if sent {
            match kind {
                session::JobKind::Desktop => self.desktop_in_flight += 1,
                session::JobKind::Agent => self.agent_in_flight += 1,
                _ => {}
            }
        }
        if starts_generation {
            self.generation.running = sent;
            self.generation.stopping = false;
            if sent {
                self.generation.error = None;
            }
        }
        if !sent {
            self.release_control(kind, &key);
            self.voice_live = false;
            self.voice.on_done();
            self.dictating = false;
            self.media_cancel = None;
            self.loading_page = None;
            self.fail_session("Session ended. Restart Brazier.");
        }
    }

    fn start_turn(&mut self, job: Job) {
        let id = uuid::Uuid::new_v4();
        let chat = match &job {
            Job::Send { chat, .. }
            | Job::Regenerate { chat, .. }
            | Job::ResumeComputer(chat, _) => chat.clone(),
            _ => String::new(),
        };
        self.start_turn_with_id(id, job, chat, None, self.chat_revision);
    }

    /// Forget how to stop a job that ended. Dropping a control stops its job, so
    /// those of other jobs of the same kind must stay.
    fn release_control(&mut self, kind: session::JobKind, key: &str) {
        if let Some(targets) = self.controls.get_mut(&kind) {
            targets.retain(|(running, _)| running != key);
            if targets.is_empty() {
                self.controls.remove(&kind);
            }
        }
        self.foreground_controls = self.any_control();
    }

    fn any_control(&self) -> Option<UnboundedSender<Job>> {
        self.controls
            .values()
            .flatten()
            .next()
            .map(|(_, target)| target.clone())
    }

    fn foreground_control(&self, job: Job) {
        fn copy(job: &Job) -> Option<Job> {
            match job {
                Job::Stop => Some(Job::Stop),
                Job::Mute(muted) => Some(Job::Mute(*muted)),
                Job::UseRecording => Some(Job::UseRecording),
                Job::Voice(voice_job) => Some(Job::Voice(voice_job.clone())),
                _ => None,
            }
        }
        let target_kinds: Vec<session::JobKind> = match &job {
            Job::Stop => vec![
                session::JobKind::Voice,
                session::JobKind::Dictate,
                session::JobKind::Desktop,
            ],
            Job::Mute(_) | Job::Voice(_) => vec![session::JobKind::Voice],
            Job::UseRecording => vec![session::JobKind::Dictate],
            _ => Vec::new(),
        };
        let simple = copy(&job);
        let mut sent = false;
        if simple.is_some() {
            for kind in &target_kinds {
                if let Some(targets) = self.controls.get(kind) {
                    for (_, target) in targets {
                        if let Some(copy) = copy(&job) {
                            let _ = target.send(copy);
                            sent = true;
                        }
                    }
                }
            }
        }
        if !sent
            && self.controls.is_empty()
            && let Some(controls) = &self.foreground_controls
        {
            let _ = controls.send(job);
        }
    }

    fn cancel_control(&mut self, kind: session::JobKind) {
        let mut sent = false;
        if let Some(targets) = self.controls.remove(&kind) {
            for (_, target) in targets {
                let _ = target.send(Job::Stop);
                sent = true;
            }
        }
        if !self.controls.is_empty() {
            self.foreground_controls = self.any_control();
            return;
        }
        if sent {
            self.foreground_controls = None;
            return;
        }
        if let Some(controls) = self.foreground_controls.take() {
            let _ = controls.send(Job::Stop);
        }
    }

    fn cancel_voice_control(&mut self) {
        self.cancel_control(session::JobKind::Voice);
    }

    fn cancel_desktop_control(&mut self) {
        self.cancel_control(session::JobKind::Desktop);
    }

    fn cancel_dictate_control(&mut self) {
        self.cancel_control(session::JobKind::Dictate);
    }

    fn cancel_media_control(&mut self) {
        self.cancel_control(session::JobKind::Media);
        self.cancel_control(session::JobKind::Generate);
    }

    #[allow(dead_code)]
    fn cancel_foreground(&mut self) {
        for targets in self.controls.values() {
            for (_, target) in targets {
                let _ = target.send(Job::Stop);
            }
        }
        self.controls.clear();
        if let Some(controls) = self.foreground_controls.take() {
            let _ = controls.send(Job::Stop);
        }
    }

    fn handle_operation_finished(
        &mut self,
        kind: session::JobKind,
        key: String,
        result: Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use session::JobKind;
        let error_text = result.as_ref().err().map(|error| format!("{error:#}"));
        let failed = result.is_err();
        if kind == JobKind::Navigate
            && let Some(id) = key.strip_prefix("open:")
        {
            if self.opening_chat.as_deref() != Some(id) {
                return;
            }
            self.opening_chat = None;
        }
        if kind == JobKind::Search {
            if key == self.search_request.to_string() {
                self.searching = false;
                self.search_error =
                    error_text.map(|_| "Message search failed. Press Enter to retry.".into());
            }
            return;
        }
        if key == "cancel-load" {
            // The load itself reports that it ended. Without that it goes on.
            if let Some(error) = error_text
                && matches!(self.model_operation, Some(Command::Load(_)))
            {
                self.model_load.stopping = false;
                self.notice = error;
            }
            return;
        }
        if kind == JobKind::Exclusive
            && self.chat_settings.saving
            && let Some(error) = error_text.clone()
        {
            self.chat_settings.saving = false;
            self.chat_settings.pending_patch = None;
            self.chat_settings.feedback = None;
            self.chat_settings.error = Some(error);
        }
        if matches!(
            kind,
            JobKind::Voice
                | JobKind::Generate
                | JobKind::Dictate
                | JobKind::Media
                | JobKind::Desktop
        ) {
            self.release_control(kind, &key);
        }
        if kind == JobKind::Download {
            self.download_in_flight = self.download_in_flight.saturating_sub(1);
            if self.download_in_flight == 0 {
                self.download_action = false;
            }
            if let Err(error) = result {
                self.download_error = Some(format!("{error:#}"));
            }
            if !self.download_tracker.expanded
                && let Some(error) = self.download_error.take()
            {
                self.status = error;
            }
            return;
        }
        match kind {
            JobKind::Exclusive => {
                self.busy = false;
                self.hosts.switching = false;
                self.decision = None;
                self.memory_loading = false;
                if self.page == Page::Control {
                    self.page = Page::Computer;
                    self.panel = Value::Null;
                }
                if self
                    .preview
                    .as_ref()
                    .is_some_and(|(key, _)| key == "desktop")
                {
                    self.preview = None;
                }
            }
            JobKind::Voice => {
                let was_active =
                    self.voice_live || self.voice.phase != domains::voice::types::VoicePhase::Idle;
                self.voice_live = false;
                if was_active {
                    self.voice.on_done();
                }
                if let Some(error) = &error_text {
                    let message = domains::voice::friendly_voice_error(error);
                    self.voice.set_error(message, error.clone());
                }
            }
            JobKind::Dictate => {
                self.dictating = false;
                self.dictation_finish_requested = false;
                self.dictation_level = 0.0;
                self.dictation_elapsed_ms = 0;
                self.dictation_speaking = false;
                self.dictation_at_limit = false;
            }
            JobKind::Generate | JobKind::Media => {
                self.media_cancel = None;
                if kind == JobKind::Generate {
                    if result.is_ok() {
                        self.generation.last_request = None;
                    }
                    self.generation.running = false;
                    self.generation.awaiting_result = false;
                    self.generation.stopping = false;
                }
                if kind == JobKind::Media && result.is_err() {
                    if let Some(hash) = self.generation.pending_save.take() {
                        self.generation.saving.remove(&hash);
                    } else if matches!(key.as_str(), "preview" | "video") {
                        self.generation.preview_error =
                            result.as_ref().err().map(|error| format!("{error:#}"));
                    }
                }
            }
            JobKind::Model
                if self.model_load.stopping
                    && error_text
                        .as_deref()
                        .is_some_and(|e| e.contains("Model loading was cancelled")) =>
            {
                self.model_operation = None;
                self.model_load_page = None;
                self.model_load.stopping = false;
                self.model_load.message = None;
                self.status.clear();
                self.refresh_residency(cx);
                self.load_next_model();
                return;
            }
            JobKind::Model => {
                let destination = self
                    .model_load_page
                    .take()
                    .unwrap_or_else(|| self.page.clone());
                if error_text
                    .as_deref()
                    .is_some_and(|e| e.contains("Changing models will interrupt running tasks."))
                {
                    let target = match self.model_operation.take() {
                        Some(Command::Load(id)) => Some(id),
                        Some(Command::Unload) => None,
                        _ => return,
                    };
                    if self.model_load.next.is_none() {
                        self.open_confirm(ConfirmAction::ChangeModel(target), window, cx);
                    }
                    return;
                }
                if let Some(Command::Load(id)) = self.model_operation.take() {
                    if result.is_ok() {
                        self.model_error = None;
                        self.apply_loaded_model(&destination, id);
                    } else {
                        self.model_error = result
                            .as_ref()
                            .err()
                            .map(|error| domains::chat::ModelFailure::new(id, error));
                        self.refresh_residency(cx);
                    }
                } else if result.is_ok() {
                    self.model_error = None;
                }
            }
            JobKind::Desktop => {
                self.desktop_in_flight = self.desktop_in_flight.saturating_sub(1);
                // Work on a browser session can end while the desktop is in use.
                if key == "computer-task" {
                    self.computer.pending_task_auto = None;
                }
                let desktop_ended = key == "desktop";
                let was_control = desktop_ended && self.page == Page::Control;
                if desktop_ended {
                    self.decision = None;
                    if was_control {
                        self.page = Page::Computer;
                        self.panel = Value::Null;
                    }
                    if self
                        .preview
                        .as_ref()
                        .is_some_and(|(key, _)| key == "desktop")
                    {
                        self.preview = None;
                    }
                }
                if failed || was_control {
                    self.computer.auto_session = None;
                    self.computer.auto_armed = false;
                }
            }
            JobKind::Agent => {
                self.agent_in_flight = self.agent_in_flight.saturating_sub(1);
                if key == "agent-create" || key.starts_with("agent-run:") {
                    self.recover_agent_submission(window, cx);
                }
                if !failed && let Some(id) = key.strip_prefix("agent-delete:") {
                    self.agent_drafts.forget(id);
                }
            }
            JobKind::Navigate => {
                if let Some(page) = &self.loading_page
                    && key == format!("visit:{page:?}")
                {
                    self.loading_page = None;
                }
                if std::mem::take(&mut self.tools_request)
                    && failed
                    && self.picker == Some(Picker::Tools)
                {
                    self.dismiss_picker(window, cx);
                }
            }
            JobKind::Search => unreachable!("handled before foreground operations"),
            JobKind::Other => {
                self.memory_loading = false;
                if key == "work" {
                    self.manage.pirate.opening.clear();
                }
            }
            _ => {}
        }
        if let Some(error) = error_text {
            if kind == JobKind::Voice {
                // Voice errors stay visible inline in the Voice workspace.
                self.status.clear();
            } else if kind == JobKind::Dictate {
                self.status = domains::voice::friendly_dictation_error(&error);
            } else if kind == JobKind::Generate {
                self.generation.running = false;
                self.generation.stopping = false;
                let lower = error.to_lowercase();
                if lower.contains("cancel")
                    || lower.contains("stopped by the user")
                    || lower.contains("stopped by user")
                {
                    self.generation.last_request = None;
                    self.status.clear();
                } else {
                    self.generation.error = Some(error.clone());
                    if self.page == Page::Generate {
                        self.status.clear();
                    } else {
                        self.status = error;
                    }
                }
            } else if kind == JobKind::Exclusive {
                if self.picker == Some(Picker::Connections) {
                    self.connections.error = Some(error);
                } else if self.picker == Some(Picker::Hosts) {
                    self.hosts.error = Some(error);
                } else {
                    self.status = error;
                }
            } else {
                self.status = error;
            }
        } else if !self.streaming
            && (matches!(
                self.status.as_str(),
                "Loading…"
                    | "Working…"
                    | "Connecting…"
                    | "Sending…"
                    | "Generating media…"
                    | "Preparing video playback…"
                    | "Preparing video preview…"
                    | "Opening video externally…"
                    | "Stopping generation…"
                    | "Opening microphone…"
                    | "Starting voice…"
                    | "Starting safety indicator and Escape shortcut…"
                    | "Reconnecting to the Brazier service…"
            ) || (kind == JobKind::Dictate
                && (self.status.starts_with("Recording")
                    || self.status.starts_with("Transcribing")
                    || self.status.starts_with("Listening"))))
        {
            self.status.clear();
        }
        if kind == JobKind::Exclusive {
            if let Page::Preferences(section) = self.page
                && self.settings.pending_save
            {
                self.settings.pending_save = false;
                if !failed {
                    self.settings.mark_saved(section, cx);
                }
            }
            if failed {
                self.after_configure = None;
                self.after_save_nav = None;
            } else {
                if let Some(pending) = self.after_configure.take()
                    && matches!(self.page, Page::Preferences(_))
                    && !self.notice.is_empty()
                {
                    self.run_pending_leave(pending, window, cx);
                }
                if let Some(nav) = self.after_save_nav.take() {
                    self.execute_pending_nav(nav, window, cx);
                }
            }
        }
        if matches!(kind, JobKind::Desktop | JobKind::Exclusive) {
            self.advance_computer_auto(cx);
        }
    }

    fn coordinate_agent_started(&mut self, session: &str, run: &str, prompt: &str) {
        let key = Self::agent_coordinator_key(session);
        if !self.coordinators.contains_key(&key) {
            let mut coordinator = coordinator::SessionCoordinator::new();
            coordinator.attach(
                &format!("agent:{session}"),
                Vec::new(),
                None,
                Some(session.to_owned()),
            );
            self.coordinators.insert(key.clone(), coordinator);
        }
        let correlation = uuid::Uuid::new_v4().to_string();
        let coordinator = self.coordinators.get_mut(&key).expect("inserted");
        coordinator.set_agent_session(Some(session.to_owned()));
        coordinator.track_external_agent_started(
            &correlation,
            prompt,
            coordinator::MessageSource::UserText,
        );
        self.agent_correlations
            .insert((session.to_owned(), run.to_owned()), correlation);
    }

    fn coordinate_agent_event(&mut self, session: &str, run: &str, event: &Value) {
        if !self
            .agent_correlations
            .contains_key(&(session.to_owned(), run.to_owned()))
        {
            self.coordinate_agent_started(session, run, "");
        }
        let Some(correlation) = self
            .agent_correlations
            .get(&(session.to_owned(), run.to_owned()))
            .cloned()
        else {
            return;
        };
        let key = Self::agent_coordinator_key(session);
        let kind = text(&event["type"]);
        let agent_event = match kind.as_str() {
            "run-started" | "run-resumed" => Some(coordinator::AgentCoordinatorEvent::RunStarted {
                correlation_id: correlation.clone(),
            }),
            "text-delta" if event["channel"] != "reasoning" => {
                Some(coordinator::AgentCoordinatorEvent::ResponsePartial {
                    correlation_id: correlation.clone(),
                    delta: text(&event["delta"]),
                })
            }
            "approval-required" => {
                let approval = &event["approval"];
                let approval_id = text(&approval["id"]);
                if approval_id.is_empty() {
                    None
                } else {
                    let execution_location =
                        serde_json::from_value::<
                            brazier_protocol::execution_location::ExecutionLocation,
                        >(approval["execution_location"].clone())
                        .unwrap_or_else(|_| {
                            brazier_protocol::execution_location::ExecutionLocation::daemon(
                                "unknown", "Host",
                            )
                        });
                    Some(coordinator::AgentCoordinatorEvent::ApprovalRequired {
                        correlation_id: correlation.clone(),
                        approval_id,
                        tool: text(&approval["tool"]),
                        summary: approval["summary"]
                            .as_str()
                            .or_else(|| approval["intent"].as_str())
                            .unwrap_or("Review the requested action.")
                            .to_owned(),
                        risk: approval["risk"].as_str().unwrap_or("unknown").to_owned(),
                        environment: approval["environment"]
                            .as_str()
                            .unwrap_or("sandbox")
                            .to_owned(),
                        execution_location,
                    })
                }
            }
            "approval-resolved" => {
                let approval_id = text(&event["approvalId"]);
                if approval_id.is_empty() {
                    None
                } else {
                    Some(coordinator::AgentCoordinatorEvent::ApprovalResolved {
                        correlation_id: correlation.clone(),
                        approval_id,
                    })
                }
            }
            "tool-started" => Some(coordinator::AgentCoordinatorEvent::ToolStarted {
                correlation_id: correlation.clone(),
                tool_call_id: text(&event["toolCallId"]),
                tool: text(&event["tool"]),
            }),
            "tool-completed" => {
                let outcome: String = text(&event["output"]).chars().take(160).collect();
                Some(coordinator::AgentCoordinatorEvent::ToolCompleted {
                    correlation_id: correlation.clone(),
                    tool_call_id: text(&event["toolCallId"]),
                    tool: text(&event["tool"]),
                    outcome,
                })
            }
            "tool-failed" => Some(coordinator::AgentCoordinatorEvent::ToolFailed {
                correlation_id: correlation.clone(),
                tool_call_id: text(&event["toolCallId"]),
                tool: text(&event["tool"]),
                error: text(&event["error"]),
            }),
            "run-completed" => {
                let summary = event["summary"]["text"]
                    .as_str()
                    .or_else(|| event["text"].as_str())
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| match &self.page {
                        Page::Agent(id) if id == session => self.agent_live_text.as_str(),
                        _ => "",
                    })
                    .to_owned();
                Some(coordinator::AgentCoordinatorEvent::ResponseFinal {
                    correlation_id: correlation.clone(),
                    text: summary,
                })
            }
            "run-failed" => Some(coordinator::AgentCoordinatorEvent::RunFailed {
                correlation_id: correlation.clone(),
                error: event["error"]
                    .as_str()
                    .filter(|error| !error.is_empty())
                    .unwrap_or("Agent run failed")
                    .to_owned(),
            }),
            "run-cancelled" | "run-interrupted" => {
                Some(coordinator::AgentCoordinatorEvent::RunCancelled {
                    correlation_id: correlation.clone(),
                })
            }
            _ => None,
        };
        if let Some(agent_event) = agent_event
            && let Some(coordinator) = self.coordinators.get_mut(&key)
        {
            coordinator.on_agent_event(agent_event);
            let effects = coordinator.drain_effects();
            self.apply_coordinator_effects(effects);
        }
        if matches!(
            kind.as_str(),
            "run-completed" | "run-failed" | "run-cancelled" | "run-interrupted"
        ) {
            self.agent_correlations
                .remove(&(session.to_owned(), run.to_owned()));
        }
    }

    fn receive(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let opened_thread = matches!(&event, Event::Thread(..));
        match event {
            Event::Turn(generation, turn, event) => {
                if generation == self.connection_generation && self.turn_id == Some(turn) {
                    self.receive(*event, window, cx);
                }
            }
            Event::Scoped(generation, _op, event) => {
                if generation == self.connection_generation {
                    self.receive(*event, window, cx);
                }
            }
            Event::OperationFinished(generation, _id, kind, key, result) => {
                if generation == self.connection_generation {
                    self.handle_operation_finished(kind, key, result, window, cx);
                }
            }
            Event::ModelResidency(residency) => {
                self.residency_request = self.residency_request.wrapping_add(1);
                self.residency = residency;
            }
            Event::ModelProgress(message) => {
                if matches!(self.model_operation, Some(Command::Load(_))) {
                    self.model_load.message = Some(message);
                }
            }
            Event::Downloads(downloads) => {
                let completed = self.download_tracker.observe(
                    &self.downloads,
                    &downloads,
                    std::time::Instant::now(),
                );
                self.downloads = downloads;
                self.manage.downloads_stale = false;
                if completed {
                    if !self.busy && !self.polling {
                        self.polling = self.jobs.send(Job::Poll(session::Poll::Models)).is_ok();
                    } else {
                        self.pending_model_refresh = true;
                    }
                }
            }
            Event::Devices(data) => {
                if self.showing_invitations() {
                    self.connections.update_devices(data);
                }
            }
            Event::SupportBundleSaved(path) => {
                self.support_bundle = Some(path);
            }
            Event::Invitation(invite, qr) => {
                self.connections.invite = Some((invite, qr));
            }
            Event::Forgotten(id) => {
                self.connections.clear_edit(&id, window, cx);
                self.hosts.saved.retain(|p| p.id != id);
                self.hosts.health.remove(&hosts::profile_health_key(&id));
                self.connections.confirm = None;
                self.notice = "Forgot saved host.".into();
            }
            Event::Polled(error) => {
                self.polling = false;
                if !self.busy {
                    if error.is_some()
                        && (self.page == Page::Downloads || self.download_tracker.expanded)
                    {
                        self.manage.downloads_stale = true;
                    }
                    if error.is_none() {
                        self.manage.downloads_stale = false;
                    }
                    self.sync_error = error;
                    if std::mem::take(&mut self.pending_model_refresh) {
                        self.polling = self.jobs.send(Job::Poll(session::Poll::Models)).is_ok();
                    }
                }
            }
            Event::Removed(id) => {
                self.delete_confirm.cancel_if(&id);
                self.chat_computer_grants.forget(&id);
                self.chats.retain(|c| c["id"] != id);
                if let Some((_, rows)) = self.matches.as_mut() {
                    rows.retain(|row| row["id"] != id);
                }
                if !self.last_search_query.trim().is_empty() {
                    self.schedule_search(self.last_search_query.clone(), cx);
                }
                if self.opening_chat.as_ref() == Some(&id) {
                    self.opening_chat = None;
                }
                if self.streaming && self.streaming_chat == id {
                    self.request_turn_stop();
                    self.pending_send = None;
                    self.interrupt_draft = None;
                }
                self.pending_chat_jobs
                    .retain(|_, job| job.coordinator_key != id && job.payload.chat() != id);
                if let Some(mut coordinator) = self.coordinators.remove(&id) {
                    coordinator.clear_queued_turns();
                    coordinator.cancel_current_response(None);
                    let effects = coordinator.drain_effects();
                    self.apply_coordinator_effects(effects);
                }
                if self.chat == id {
                    self.forget_current_chat(window, cx);
                } else {
                    self.drafts.remove(&id);
                }
            }
            Event::ApiKey(client, key) => {
                if self.page == Page::Preferences(settings::Section::Server) {
                    if let Some(clients) = self.panel["clients"].as_array_mut() {
                        clients.push(client);
                    }
                    let issued = key.clone();
                    self.settings.issued_key = Some(key);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(30))
                            .await;
                        let _ = this.update(cx, |v, cx| {
                            if v.settings.issued_key.as_deref() == Some(issued.as_str()) {
                                v.settings.issued_key = None;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            Event::Created(id, title) => {
                // A saved chat can already be reopened while its first reply
                // streams. The next library refresh supplies the full record.
                if !id.is_empty() && !self.chats.iter().any(|chat| chat["id"] == id) {
                    self.chats.insert(
                        0,
                        json!({
                            "id":id, "title":title, "updated_at":chrono::Utc::now().to_rfc3339(),
                        }),
                    );
                    if self.streaming_revision == self.chat_revision
                        && self.last_search_query.trim().is_empty()
                    {
                        self.history_scroll.scroll_to(ListOffset::default());
                    }
                }
                if self.streaming && self.streaming_chat.is_empty() {
                    self.streaming_chat = id.clone();
                    if let Some(send) = &mut self.pending_send {
                        send.chat = id.clone();
                    }
                    for job in self.pending_chat_jobs.values_mut() {
                        if job.coordinator_key == "new-chat" {
                            job.coordinator_key = id.clone();
                        }
                    }
                }
                if let Some(mut coordinator) = self.coordinators.remove("new-chat") {
                    coordinator.retarget_conversation(&id);
                    self.coordinators.insert(id.clone(), coordinator);
                    if self.turn_coordinator_key.as_deref() == Some("new-chat") {
                        self.turn_coordinator_key = Some(id.clone());
                    }
                }
                if self.streaming_revision != self.chat_revision {
                    self.new_title = Some((id, title));
                    return;
                }
                self.new_title = Some((id.clone(), title));
                self.fast_model = false;
                if !self.options.private && self.chat.is_empty() {
                    self.chat = id;
                }
            }
            Event::Title(scope, id, expected, suggestion) => {
                if scope == self.preference_scope {
                    self.naming.remove(&id);
                    if let Some(title) = suggestion
                        && let Some(chat) = self
                            .chats
                            .iter_mut()
                            .find(|chat| chat["id"] == id && chat["title"] == expected)
                    {
                        chat["title"] = Value::String(title);
                    }
                }
            }
            Event::Watching(id, active) => {
                if id == self.chat && !self.options.private {
                    self.watching = active;
                    self.send_interrupted_draft(window, cx);
                }
            }
            Event::BrowserResolved(id, approval) => {
                let matches = |pending: &Value| {
                    approval
                        .as_deref()
                        .is_none_or(|approval| pending["approval_id"] == approval)
                };
                if approval.is_none() && self.computer.auto_session.as_deref() == Some(id.as_str())
                {
                    self.computer.auto_session = None;
                    self.computer.auto_armed = false;
                }
                if self
                    .pending_browser
                    .get(&id)
                    .is_some_and(|(_, pending)| matches(pending))
                {
                    self.pending_browser.remove(&id);
                }
                if self.page == Page::Steps(id) && matches(&self.panel["pending"]) {
                    self.panel["pending"] = Value::Null;
                    self.panel["proposal"] = Value::Null;
                    self.panel["pending_browser_approval"] = Value::Null;
                }
            }
            Event::MemoryMatches(mut data) => {
                if self.page == Page::Memories {
                    let append = data["append"] == true;
                    let rows = data["data"].take();
                    if append {
                        if !self.panel["data"].is_array() {
                            self.panel["data"] = json!([]);
                        }
                        if let (Some(existing), Some(more)) =
                            (self.panel["data"].as_array_mut(), rows.as_array())
                        {
                            existing.extend(more.iter().cloned());
                        }
                    } else {
                        self.panel["data"] = rows;
                    }
                    self.memory_has_more = data["has_more"] == true;
                    self.memory_total = data["total"].as_u64();
                    self.memory_loading = false;
                    self.notice.clear();
                }
            }
            Event::AgentSnapshot(id, mut data) => {
                // The event stream owns the partial reply. A slow snapshot can
                // otherwise replace newer text or show a reply twice at commit.
                if self.page == Page::Agent(id.clone())
                    && let Some((_, s, run, task)) = &self.agent_stream
                    && s == &id
                    && !task.is_finished()
                {
                    // A snapshot requested before the replacement was accepted
                    // cannot terminate its stream or restore the cancelled run.
                    let runs = panels::entries(&data["runs"]);
                    let Some(current) = runs.iter().find(|r| r["id"] == *run) else {
                        return;
                    };
                    if session::active_run(current) {
                        self.restore_agent_delegations(&data);
                        return;
                    }
                }
                if let Some(mut session) = data.get("session").cloned()
                    && session.is_object()
                {
                    if let Some(active) = panels::entries(&data["runs"])
                        .iter()
                        .find(|run| session::occupied_run(run))
                    {
                        session["last_run_status"] = active["status"].clone();
                    }
                    if let Some(existing) = self
                        .agent_sessions
                        .iter_mut()
                        .find(|entry| entry["id"] == id)
                    {
                        *existing = session;
                    } else {
                        self.agent_sessions.push(session);
                    }
                }
                if self.page == Page::Agent(id.clone()) {
                    self.last_agent_session = Some(id.clone());
                    if !self.busy {
                        let follow = self.agent_is_near_bottom();
                        let messages_changed = self.panel["data"] != data["data"];
                        self.restore_agent_summary(&id, &mut data);
                        self.restore_agent_delegations(&data);
                        self.panel = data;
                        if messages_changed && follow {
                            self.agent_scroll_to_bottom();
                        }
                        self.auto_approve_agent_computer(cx);
                    }
                    let live = self.panel["runs"]
                        .as_array()
                        .and_then(|runs| {
                            runs.iter()
                                .find(|run| session::active_run(run))
                                .and_then(|run| run["id"].as_str())
                        })
                        .map(str::to_owned);
                    if let Some(run) = live {
                        self.follow_agent_run(&id, &run, cx);
                    } else if self
                        .agent_stream
                        .as_ref()
                        .is_some_and(|(_, s, _, _)| *s == id)
                    {
                        self.abort_agent_stream();
                        self.agent_live_text.clear();
                        self.agent_live_reasoning.clear();
                        self.agent_live_blocks.clear();
                        self.agent_progress = None;
                    }
                }
                cx.notify();
            }
            Event::AgentList(sessions) => {
                if sessions == self.agent_sessions {
                    return;
                }
                let previously_active: std::collections::HashSet<_> = self
                    .agent_sessions
                    .iter()
                    .filter(|s| panels::agent_session_running(s))
                    .filter_map(|s| s["id"].as_str())
                    .collect();
                for session in &sessions {
                    let Some(id) = session["id"].as_str() else {
                        continue;
                    };
                    if previously_active.contains(id)
                        && let Some(
                            new_status @ ("completed" | "failed" | "cancelled" | "interrupted"),
                        ) = session["last_run_status"].as_str()
                    {
                        let title = text(&session["title"]);
                        let title = if title.trim().is_empty() {
                            "Agent task".to_owned()
                        } else {
                            title
                        };
                        let detail = self
                            .agent_outcomes
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| crate::panels::agent_status_label(new_status));
                        self.agent_outcomes.insert(id.to_owned(), detail.clone());
                        if !matches!(&self.page, Page::Agent(current) if current == id) {
                            let capped: String = detail.chars().take(320).collect();
                            self.agent_background_outcome = Some(format!(
                                "Background task “{title}” {}: {capped}",
                                crate::panels::agent_status_label(new_status).to_lowercase()
                            ));
                        }
                    }
                }
                self.agent_sessions = sessions;
                cx.notify();
            }
            Event::BackgroundApprovalFailed(host, session, error) => {
                if host == self.connection_generation {
                    let title = self
                        .agent_sessions
                        .iter()
                        .find(|s| s["id"] == session)
                        .and_then(|s| s["title"].as_str())
                        .unwrap_or("Background task");
                    self.agent_background_outcome =
                        Some(format!("{title} needs approval · {error}"));
                    cx.notify();
                }
            }
            Event::AgentEvent(host, session, run, event) => {
                if host == self.connection_generation
                    && !self
                        .agent_stream
                        .as_ref()
                        .is_some_and(|(_, s, r, _)| s == &session && r != &run)
                {
                    self.observe_agent_event(&session, &run, &event, cx);
                    self.coordinate_agent_event(&session, &run, &event);
                    self.apply_agent_event(&session, &run, event, cx);
                }
            }
            Event::ComputerStreamStatus(host, id, message) => {
                if host == self.connection_generation
                    && self
                        .computer_stream
                        .as_ref()
                        .is_some_and(|(h, current, _)| *h == host && current == &id)
                {
                    if message.is_some() && self.preview.as_ref().is_some_and(|(key, _)| key == &id)
                    {
                        self.preview = None;
                    }
                    self.computer.live.stream_error = message;
                    cx.notify();
                }
            }
            Event::ComputerFrame(host, session, image, dimensions) => {
                if host != self.connection_generation {
                    return;
                }
                let on_steps = self.page == Page::Steps(session.clone());
                let in_live_sidebar = self.supports_live_sidebar()
                    && self.computer.live.open
                    && self.computer.live.session_id.as_deref() == Some(session.as_str());
                if !on_steps && !in_live_sidebar {
                    return;
                }
                if let Some((width, height)) = dimensions {
                    let viewport = if on_steps {
                        &mut self.panel["viewport"]
                    } else {
                        &mut self.computer.live.session_meta["viewport"]
                    };
                    if viewport["width"] != width || viewport["height"] != height {
                        *viewport = json!({"width":width, "height":height});
                        self.computer.live.drag_start = None;
                    }
                }
                self.computer.live.stream_error = None;
                self.preview = Some((session, image));
                cx.notify();
            }
            Event::ComputerThought(session, thought) => {
                let current = match &self.page {
                    Page::Steps(id) => Some(id.as_str()),
                    Page::Control => self.panel["session"]["id"].as_str(),
                    _ => None,
                };
                if current != Some(session.as_str()) {
                    return;
                }
                self.computer.live_thought = thought.map(|text| (session, text));
                cx.notify();
            }
            Event::ComputerSessions(sessions) => {
                if !matches!(self.page, Page::Computer | Page::Steps(_) | Page::Control) {
                    return;
                }
                if self.panel["sessions"].as_array() == Some(&sessions) {
                    return;
                }
                if self.panel.is_null() || self.panel.is_object() {
                    self.panel["sessions"] = Value::Array(sessions);
                    cx.notify();
                }
            }
            Event::GenerationActivity(data) => {
                let waiting = data["waiting_for_other_user"] == true;
                if self.generation.active == data["active"]
                    && self.generation.waiting_for_other_user == waiting
                    && !self.generation.stopping
                {
                    return;
                }
                let was_active = self.generation.active.is_object();
                self.generation.active = data["active"].clone();
                self.generation.waiting_for_other_user = waiting;
                if self.generation.active.is_null() {
                    self.generation.stopping = false;
                }
                if self.page == Page::Generate {
                    self.load_generation_inputs(cx);
                }
                if was_active && self.generation.active.is_null() && self.page == Page::Generate {
                    self.generation.active = Value::Null;
                    if !self.busy {
                        self.start(Job::Work(Command::Visit(Page::Generate)));
                    }
                }
                cx.notify();
            }
            Event::ZotPoll(overview, id, request, detail) => {
                if self.page != Page::Zots
                    || self.zots.creating
                    || self.zots.loading
                    || self.zots.detail_request != request
                    || self.zots.turn_in_progress()
                    || self.zots.selected_id.as_deref().unwrap_or_default() != id
                {
                    return;
                }
                let select = self.zot_to_select(&overview);
                let changed = self.panel != overview;
                if changed {
                    self.panel = overview;
                }
                if let Some(next) = select {
                    self.select_zot(next, window, cx);
                    return;
                }
                let updated = detail.is_some_and(|detail| self.zot_apply_result(&id, detail));
                if changed || updated {
                    cx.notify();
                }
            }
            Event::Snapshot(id, messages, active) => {
                if id == self.chat && !self.options.private && !self.streaming_this_chat() {
                    if *self.messages != messages {
                        *self.messages.edit() = messages;
                        self.sync_chat_coordinator_messages();
                        self.load_chat_images(cx);
                        if self.leaf.as_ref().is_some_and(|id| {
                            !id.is_empty() && !self.messages.iter().any(|m| m["id"] == *id)
                        }) {
                            self.leaf = None
                        }
                        if !self.streaming_saved_chat() {
                            self.clear_stream_output();
                        }
                    }
                    if self.watching && !active {
                        self.status.clear();
                    }
                    self.watching = active;
                    self.send_interrupted_draft(window, cx);
                }
            }
            Event::Matches(request, q, items) => {
                if request == self.search_request && self.search.read(cx).value().trim() == q {
                    self.searching = false;
                    self.search_error = None;
                    self.matches = Some((q.to_lowercase(), items));
                }
            }
            Event::Reasoning(t) => {
                self.chat_prefill = None;
                if (self.streaming_revision == self.chat_revision || self.streaming_saved_chat())
                    && !t.is_empty()
                {
                    self.thinking_timer.start();
                    self.reasoning.push_str(&t);
                }
            }
            Event::ChatTool(mut tool) => {
                self.chat_prefill = None;
                if self.streaming_saved_chat() {
                    tool.is_error |= chat_extras::looks_like_error(&tool.result);
                    let index = self.chat_tools.len();
                    self.thinking_timer.pause();
                    self.chat_tools.push(tool);
                    self.live_segments.push(LiveSegment::Tool(index));
                }
            }
            Event::ChatComputer(chat, proposal, answer) => {
                if self.streaming_here() && !self.options.private && chat == self.chat {
                    self.chat_computer_proposal = Some((proposal, answer));
                    self.scroll.set_follow_mode(FollowMode::Tail);
                }
            }
            Event::ChatComputerResolved(chat) => {
                if chat == self.chat {
                    self.chat_computer_proposal = None;
                }
            }
            Event::ChatComputerActive(chat, active) => {
                if chat == self.chat {
                    self.chat_computer_active = active;
                    if !active && self.computer.live.chat_api.is_some() {
                        self.computer.live.detach();
                        self.sync_computer_stream(cx);
                    }
                }
            }
            Event::ChatComputerSession(chat, session_id, api) => {
                if chat == self.chat && self.page == Page::Chat {
                    self.attach_live_session_id(session_id, Some(api), cx);
                }
            }
            Event::LiveDevices(host, discovery, result) => {
                self.apply_live_devices(host, discovery, result, cx);
            }
            Event::LiveSessionAttached(host, result) => {
                self.apply_live_session_attached(host, result, window, cx);
            }
            Event::LiveAgentSessions(request, auto_open, sessions) => {
                self.apply_live_agent_sessions(request, auto_open, sessions, window, cx);
            }
            Event::LiveActionDone(host, session_id, result) => {
                self.apply_live_action_done(host, session_id, result, window, cx);
            }
            Event::LiveDeviceOp(host, result) => {
                self.apply_live_device_op(host, result, cx);
            }
            Event::Stats(v) => {
                self.chat_prefill = None;
                if self.streaming_revision != self.chat_revision {
                    return;
                }
                self.fast_model = session::fast_model(&v);
                let prompt = v["prompt_tokens"]
                    .as_u64()
                    .map(
                        |count| match v["cached_tokens"].as_u64().filter(|&n| n <= count) {
                            Some(cached) => format!(
                                "{count} prompt tokens ({cached} cached, {} new) · ",
                                count - cached
                            ),
                            None => format!("{count} prompt tokens · "),
                        },
                    )
                    .unwrap_or_default();
                let completion = v["completion_tokens"].as_u64().unwrap_or(0);
                let ms = v["decode_duration_ms"].as_f64().unwrap_or(0.);
                // Remote servers do not report how long they took.
                let timing = if ms > 0. {
                    format!(
                        " · {ms:.0} ms · {:.1} tok/s",
                        completion as f64 * 1000.0 / ms
                    )
                } else {
                    String::new()
                };
                self.stats = format!("{prompt}{completion} generated{timing}")
            }
            Event::AgentCreated(id) => {
                let selected = self.page == Page::Agents
                    && self.opening_chat.is_none()
                    && self.loading_page.is_none();
                self.bind_new_agent_draft(&id, selected);
                self.agent_outcomes.remove(&id);
                if !self
                    .agent_sessions
                    .iter()
                    .any(|session| session["id"] == id)
                {
                    self.agent_sessions.push(serde_json::json!({
                        "id": id,
                        "title": "New task",
                        "last_run_status": "starting",
                        "workspace_path": self.fields.folder.read(cx).value().trim(),
                        "model": self.model,
                    }));
                }
                if !selected {
                    cx.notify();
                    return;
                }
                self.abort_agent_stream();
                self.sync_computer_stream(cx);
                self.agent_live_text.clear();
                self.agent_live_reasoning.clear();
                self.agent_progress = None;
                self.agent_outcome = None;
                self.agent_live_blocks.clear();
                self.agent_subagents.clear();
                self.agent_approval_reviews.clear();
                self.agent_expanded_subagents.clear();
                self.agent_run_summary = None;
                self.last_agent_session = Some(id.clone());
                self.fields.agent_settings.enabled_tools = None;
                self.fields.agent_settings.computer_use_enabled = None;
                self.fields.agent_settings.computer_use_targets = None;
                self.fields.agent_settings.worktree = None;
                self.page = Page::Agent(id);
                self.sync_computer_stream(cx);
                self.panel =
                    serde_json::json!({"data":[],"runs":[],"approvals":{},"tool_executions":[]});
                cx.notify();
            }
            Event::ZotCreated(id) => self.zot_created(id, window, cx),
            Event::ComputerTaskPanel {
                id,
                goal,
                created,
                data,
            } => {
                // A delayed acknowledgement must not take the user away from
                // another session or resume a task they have since left.
                let Some(auto) = self.computer.pending_task_auto.take() else {
                    return;
                };
                let expected = if created {
                    Page::Computer
                } else {
                    Page::Steps(id.clone())
                };
                if self.page != expected
                    || self.loading_page.is_some()
                    || self.opening_chat.is_some()
                    || data["session"]["id"].as_str() != Some(id.as_str())
                {
                    return;
                }
                if self.fields.browser.read(cx).value().trim() == goal.trim() {
                    self.fields
                        .browser
                        .update(cx, |field, cx| field.set_value("", window, cx));
                }
                let accepted = panels::entries(&data["steps"]).last().is_some_and(|step| {
                    step["role"] == "user" && text(&step["content"]).trim() == goal.trim()
                });
                self.computer.auto_session =
                    (auto && self.computer.auto_loop && accepted && !goal.trim().is_empty())
                        .then(|| id.clone());
                let page = Page::Steps(id);
                self.loading_page = Some(page.clone());
                self.receive(Event::Panel(page, data, String::new()), window, cx);
            }
            Event::AgentRunPanel(id, data, notice) => {
                let page = Page::Agent(id);
                // The user may have moved to another task while the host
                // accepted the run and fetched the updated panel.
                if self.page == page && self.loading_page.is_none() && self.opening_chat.is_none() {
                    self.receive(Event::Panel(page, data, notice), window, cx);
                }
            }
            Event::AgentSent(session_id, prompt, run) => {
                self.agent_run_accepted(&session_id);
                self.set_agent_session_status(&session_id, "running");
                if let Some(session) = self
                    .agent_sessions
                    .iter_mut()
                    .find(|s| s["id"] == session_id)
                {
                    let title = text(&session["title"]);
                    if (title.is_empty() || title == "New task" || title == "Agent task")
                        && !prompt.trim().is_empty()
                    {
                        session["title"] = json!(crate::foundation::short_title(&prompt, 64));
                    }
                }
                let selected = matches!(&self.page, Page::Agent(id) if *id == session_id);
                if let Some(run_id) = run["id"].as_str() {
                    self.coordinate_agent_started(&session_id, run_id, &prompt);
                    if selected {
                        self.last_agent_session = Some(session_id.clone());
                        self.follow_agent_run(&session_id, run_id, cx);
                    }
                }
                if selected {
                    if let Some(runs) = self.panel["runs"].as_array_mut()
                        && !runs.iter().any(|existing| existing["id"] == run["id"])
                    {
                        runs.push(run);
                    }
                    if let Some(messages) = self.panel["data"].as_array_mut()
                        && !messages.last().is_some_and(|message| {
                            message["role"] == "user"
                                && session::message_text(&message["payload"]["content"]) == prompt
                        })
                    {
                        let id = format!("pending-{}", uuid::Uuid::new_v4());
                        messages.push(json!({
                            "id": id,
                            "role": "user",
                            "payload": {"content": prompt}
                        }));
                    }
                    self.agent_scroll_to_bottom();
                }
                cx.notify();
            }
            Event::DesktopReview(data, image, decision) => {
                self.status = "Review the exact desktop input. Escape stops the session.".into();
                self.decision = Some(decision);
                self.panel = data;
                self.preview = Some(("desktop".into(), image));
            }
            Event::VoiceText(t) => {
                let follow = self.voice_is_near_bottom();
                self.voice_text.push_str(&t);
                if self.voice_text.len() > 20000 {
                    let cut = self.voice_text.ceil_char_boundary(4000);
                    self.voice_text.drain(..cut);
                }
                self.voice.record_model_delta(&t);
                if follow {
                    self.voice_scroll.scroll_to_bottom();
                }
            }
            Event::Voice(ev) => {
                self.handle_voice_event(ev);
            }
            Event::AgentSubmitFailed(correlation_id, error) => {
                let Some(key) = self.coordinator_key_with_correlation(&correlation_id) else {
                    return;
                };
                let effects = if let Some(coordinator) = self.coordinators.get_mut(&key) {
                    coordinator.agent_submit_failed(&correlation_id, &error);
                    coordinator.drain_effects()
                } else {
                    Vec::new()
                };
                self.notice = error;
                self.apply_coordinator_effects(effects);
            }
            Event::AgentApprovalDecided(correlation_id, approval_id, result) => {
                let Some(key) = self.coordinator_key_with_correlation(&correlation_id) else {
                    return;
                };
                let failed = result.is_err();
                let error_text = result.as_ref().err().map(|e| format!("{e:#}"));
                let effects = if let Some(coordinator) = self.coordinators.get_mut(&key) {
                    coordinator.complete_approval_decision(&approval_id, result);
                    coordinator.drain_effects()
                } else {
                    Vec::new()
                };
                if failed && let Some(error) = error_text {
                    self.notice = format!("Could not answer the approval: {error}");
                }
                self.apply_coordinator_effects(effects);
            }
            Event::Preview(id, image) => {
                self.preview = Some((id, image));
            }
            Event::GenerationPreview(hash, image) => {
                self.generation.preview_error = None;
                self.generation.previews.full.insert(hash, image);
            }
            Event::Video(hash, source) if self.page == Page::Generate => {
                let selected = self.generation.history_id.as_deref().and_then(|id| {
                    panels::entries(&self.panel["data"])
                        .iter()
                        .find(|item| item["id"] == id)
                });
                if !selected.is_some_and(|item| {
                    item["blob"]["sha256"] == hash
                        || item["media_id"] == hash
                        || item["sha256"] == hash
                }) {
                    return;
                }
                let player = cx.new(|cx| workspace::video::VideoPlayer::new(source, window, cx));
                cx.subscribe(
                    &player,
                    |_, _, _: &workspace::video::FullscreenChanged, cx| cx.notify(),
                )
                .detach();
                if self.generation.fullscreen_image {
                    self.generation.fullscreen_image = false;
                    player.update(cx, |player, cx| player.toggle_fullscreen(window, cx));
                }
                self.video_player = Some((hash, player));
            }
            Event::Video(..) => (),
            Event::Transcript(t, TranscriptTarget::Agent) => {
                self.fields.agent.update(cx, |s, cx| {
                    s.set_value(format!("{} {}", s.value(), t).trim().to_owned(), window, cx)
                });
            }
            Event::Transcript(t, target) => {
                if matches!(self.page, Page::Agents | Page::Agent(_))
                    && let TranscriptTarget::Attachment(file) = &target
                {
                    self.fields.agent.update(cx, |s, cx| {
                        s.set_value(format!("{} {}", s.value(), t).trim().to_owned(), window, cx)
                    });
                    self.agent_audio.retain(|path| path != file);
                    cx.notify();
                    return;
                }
                self.draft.update(cx, |s, cx| {
                    s.set_value(format!("{} {}", s.value(), t).trim().to_owned(), window, cx)
                });
                if let TranscriptTarget::Attachment(file) = target {
                    self.options.files.retain(|p| p != &file);
                }
            }
            Event::Host(generation, host, profile, warning) => {
                let agent_draft = (self.page == Page::Agents)
                    .then(|| self.fields.agent.read(cx).value().to_string());
                self.page_cache.clear();
                self.connection_generation = generation;
                self.queue_client = None;
                self.hosts.health.clear();
                self.hosts.access = Value::Null;
                self.hosts.probe_generation = self.hosts.probe_generation.wrapping_add(1);
                self.session = Value::Null;
                self.support_bundle = None;
                self.pending_confirm = None;
                self.residency = Value::Null;
                self.model_operation = None;
                self.model_load_page = None;
                self.model_load = ModelLoad::default();
                self.model_picker_profiles = Value::Null;
                self.placement = Value::Null;
                self.dream_status = Value::Null;
                self.manage.adapters.clear();
                self.manage.hub_acknowledged.clear();
                self.manage.hub_skip_projector.clear();
                self.manage.hub_skip_draft.clear();
                self.manage.recommended_skip_companions.clear();
                self.manage.recommended_skip_drafts.clear();
                self.manage.vllm_editor = None;
                self.manage.archive_remove = None;
                self.manage.projector_search = None;
                self.manage.deleting_model = None;
                self.manage.hf_token_source = "none".into();
                self.manage.reset_extensions(window, cx);
                self.manage.runtime_updates = None;
                self.manage.runtime_update_data = Value::Null;
                self.manage.runtime_checking = false;
                self.manage.runtime_installs.clear();
                self.manage.toolchain = Value::Null;
                self.manage.toolchain_error = None;
                self.manage.hardware = Value::Null;
                self.manage.loading = false;
                self.manage.error = None;
                self.manage.models_loading = false;
                self.manage.discover_results = Value::Null;
                self.manage.discover_for_engine.clear();
                self.manage.discover_query.clear();
                self.manage.discover_scroll.reset(0);
                self.manage.discover_loading = false;
                self.manage.discover_error = None;
                self.manage.discover_request = self.manage.discover_request.wrapping_add(1);
                self.fields
                    .search
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.manage.hub_files.clear();
                self.manage.hub_expanded = None;
                self.manage.hub_files_loading = None;
                self.manage.hub_files_error = None;
                self.manage.descriptions.clear();
                self.manage.description_open = None;
                self.manage.description_loading = None;
                self.manage.access_requests.clear();
                self.manage.hf_token_expanded = false;
                self.manage.hf_token_error = None;
                self.manage.hf_token_busy = false;
                self.manage.access_loaded = false;
                self.manage.access_loading = false;
                self.manage.access_error = None;
                self.manage.access_request = self.manage.access_request.wrapping_add(1);
                self.manage.setups.clear();
                self.manage.setups_loaded = false;
                self.manage.setups_error = None;
                self.manage.setups_stale = false;
                self.manage.downloads_stale = false;
                self.manage.setup_error = None;
                self.manage.setups_in_flight = false;
                self.manage.last_setup_poll = None;
                self.manage.voice_setup = Default::default();
                self.manage.build_logs.clear();
                self.manage.build_progress = Value::Null;
                self.manage.build_running = false;
                self.manage.build_error = None;
                self.manage.build_hints.clear();
                self.manage.build_id = None;
                self.manage.build_trusted = false;
                self.manage.build_model = None;
                self.manage.build_error_plan = None;
                self.tools_request = false;
                self.desktop_in_flight = 0;
                self.agent_in_flight = 0;
                for note in &self.fields.agent_notes {
                    note.update(cx, |input, cx| input.set_value("", window, cx));
                }
                self.manage.integration_status.clear();
                self.manage.pirate = crate::domains::models::pirate::Form::new(window, cx);
                self.sdcpp = domains::models::sdcpp::State::new(window, cx);
                self.pending_confirm = None;
                self.after_save_nav = None;
                self.manage
                    .archive_filter
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.manage
                    .model_filter
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.manage
                    .library_path
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.manage
                    .hf_token_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.manage.knowledge_import_open = false;
                self.manage.knowledge_importing = false;
                for input in [
                    self.manage.knowledge_name.clone(),
                    self.manage.knowledge_path.clone(),
                    self.manage.knowledge_license.clone(),
                ] {
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                }
                self.manage.discover_source = manage_extras::DiscoverSource::HuggingFace;
                self.manage.discover_engine = "llama.cpp";
                self.drafts.clear();
                self.attachment_error = None;
                self.pending_send = None;
                self.failed_send = None;
                self.send_error = None;
                self.scroll.reset(0);
                self.scroll.set_follow_mode(FollowMode::Tail);
                self.slash_index = 0;
                self.slash_dismissed = false;
                self.chat_settings = Default::default();
                self.model_error = None;
                self.models_loaded = false;
                self.hardware = Value::Null;
                self.rename_chat_id = None;
                self.searching = false;
                self.computer.reset_permissions();
                self.fields.agent_settings = Default::default();
                self.computer.live.address =
                    cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com"));
                self.chat_computer_proposal = None;
                self.chat_computer_grants = Default::default();
                self.chat_computer_active = false;
                for (_, (_, task)) in self.queued_in_flight.drain() {
                    task.abort();
                }
                for (_, task) in self.naming.drain() {
                    task.abort();
                }
                self.new_title = None;
                self.pending_browser.clear();
                self.followups.clear();
                self.paused_queues.clear();
                self.matches = None;
                self.streaming = false;
                self.stopping = false;
                self.turn_id = None;
                self.stream_ready = false;
                self.streaming_chat.clear();
                self.coordinators.clear();
                self.pending_chat_jobs.clear();
                self.turn_coordinator_key = None;
                self.agent_correlations.clear();
                self.controls.clear();
                self.foreground_controls = None;
                self.download_in_flight = 0;
                self.download_action = false;
                self.reset_chat(false, window, cx);
                self.drafts.clear();
                self.draft_nonempty = false;
                self.host = host;
                // The host may have been found at a new address.
                if let Some(profile) = &profile
                    && let Some(saved) = self.hosts.saved.iter_mut().find(|p| p.id == profile.id)
                {
                    saved.origin.clone_from(&profile.origin);
                }
                self.hosts.current = profile;
                self.underlying_connections = None;
                self.hosts.error = None;
                self.connections = connections::Connections::new(window, cx);
                self.draft.read(cx).focus_handle(cx).focus(window, cx);
                self.agent_sessions.clear();
                let tools = std::mem::take(&mut self.options.tools);
                self.options = session::Options {
                    tools,
                    memory: true,
                    ..Default::default()
                };
                self.settings = Default::default();
                self.editor = Default::default();
                self.agent_editor = Default::default();
                self.abort_agent_stream();
                self.abort_computer_stream();
                self.agent_live_text.clear();
                self.agent_live_reasoning.clear();
                self.agent_progress = None;
                self.agent_outcome = None;
                self.agent_scroll = ScrollHandle::new();
                self.agent_window = Default::default();
                self.agent_live_blocks.clear();
                self.agent_subagents.clear();
                self.agent_approval_reviews.clear();
                self.agent_expanded_reasoning.clear();
                self.agent_expanded_subagents.clear();
                self.agent_summary_collapsed = true;
                self.agent_run_summary = None;
                self.agent_drafts = Default::default();
                self.agent_images.clear();
                self.agent_audio.clear();
                self.agent_rename_id = None;
                self.agent_collapsed_folders.clear();
                self.reset_agent_search();
                self.last_agent_session = None;
                self.agent_background_outcome = None;
                self.agent_outcomes.clear();
                self.automation_activity_loading = false;
                self.agent_stream_cursor = 0;
                self.zots = zots::ZotsState::new(window, cx);
                self.inference = None;
                self.build = configure::Build::new(window, cx);
                self.fields = Fields::new(window, cx);
                let removed_references = self.generation.references.clear();
                self.release_attachments(removed_references);
                self.generation = domains::generate::State::new(window, cx);
                self.voice_model.clear();
                self.voice_text.clear();
                self.voice.on_done();
                self.voice.clear_error();
                self.dictating = false;
                self.dictation_finish_requested = false;
                self.dictation_level = 0.0;
                self.dictation_elapsed_ms = 0;
                self.dictation_speaking = false;
                self.dictation_at_limit = false;
                self.draft.update(cx, |s, cx| s.set_value("", window, cx));
                self.search_request = self.search_request.wrapping_add(1);
                self.search_error = None;
                self.last_search_query.clear();
                self.selected_search_chat = None;
                self.history_scroll.reset(0);
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
                self.repo.update(cx, |s, cx| s.set_value("", window, cx));
                self.file.update(cx, |s, cx| s.set_value("", window, cx));
                self.panel = Value::Null;
                self.receive(Event::Thread(String::new(), vec![]), window, cx);
                if let Some(draft) = agent_draft {
                    self.fields
                        .agent
                        .update(cx, |field, cx| field.set_value(draft, window, cx));
                    self.page = Page::Agents;
                    let _ = self.jobs.send(Job::Work(Command::Visit(Page::Agents)));
                }
                if let Some(warning) = warning {
                    self.notice = warning;
                }
            }
            Event::Panel(page, mut data, notice) => {
                let previous_page = self.page.clone();
                if self.picker == Some(Picker::Welcome) && page == Page::Recommendations {
                    self.notice = notice;
                    self.welcome.recommendations = Value::Null;
                    self.welcome_load_recommendations(cx);
                    cx.notify();
                    return;
                }
                if page == Page::Discover
                    && let Some(event) = data.get("sdcpp").cloned()
                {
                    self.sdcpp.apply(&event, window, cx);
                    if !notice.is_empty() {
                        self.notice = notice;
                    }
                    cx.notify();
                    return;
                }
                if page == Page::Host {
                    self.connections.review = data;
                    return;
                }
                if page == Page::Devices {
                    self.connections.update_devices(data.take());
                    if self.picker == Some(Picker::Connections) {
                        return;
                    }
                }
                if page == Page::Users {
                    self.connections.update_users(&data, window, cx);
                }
                if self.download_action && page == Page::Downloads {
                    return;
                }
                if data.get("hardware").is_some_and(Value::is_object) {
                    self.hardware = data["hardware"].clone();
                }
                if page == Page::Preferences(settings::Section::Engine)
                    && (self.picker == Some(Picker::Settings) || self.page == Page::Settings)
                    && (self.chat_settings.saving || self.chat_settings.pending_patch.is_some())
                {
                    let saved = self.chat_settings.pending_patch.take();
                    if let (Some(form), Some(Value::Object(saved))) =
                        (self.chat_settings.form.as_mut(), saved)
                    {
                        form.acknowledge(&saved);
                    }
                    self.chat_settings.source = inference::inference_source(&data);
                    self.chat_settings.saving = false;
                    self.chat_settings.error = None;
                    self.chat_settings.feedback = Some(if notice.is_empty() {
                        "Host defaults saved".into()
                    } else {
                        notice
                    });
                    cx.notify();
                    return;
                }
                if page == Page::Settings {
                    self.load_conversation_settings(&data, window, cx);
                    data = Value::Null;
                }
                if page == Page::Generate {
                    self.record_generation_save(&notice);
                }
                if instant_page(&page) {
                    self.page_cache.retain(|(cached, _)| cached != &page);
                    let mut snapshot = data.clone();
                    for key in ["runtime", "_voice_settings"] {
                        if let Some(settings) = snapshot[key].as_object_mut() {
                            settings.remove("brave_api_key");
                        }
                    }
                    self.page_cache.push((page.clone(), snapshot));
                    // A late refresh may warm the cache, but only the latest destination
                    // can replace the visible panel or clear a pending navigation.
                    if self.loading_page.as_ref().unwrap_or(&self.page) != &page {
                        return;
                    }
                }
                if page == Page::Modes {
                    self.set_modes(data.clone(), cx);
                }
                if page == Page::Tools && self.tools_request {
                    self.tools_request = false;
                    if self.picker == Some(Picker::Tools) {
                        self.panel = data;
                    }
                    return;
                }
                if let Page::Steps(id) = &page {
                    // Responses from a previous session can outlive its window.
                    // Only a requested visit or a completed desktop run may
                    // switch to another session.
                    if self.opening_chat.is_some()
                        || (self.loading_page.as_ref().unwrap_or(&self.page) != &page
                            && !(self.page == Page::Control
                                && self.loading_page.is_none()
                                && data["session"]["target"] == "desktop"))
                    {
                        return;
                    }
                    if data.get("pending_browser_approval").is_some() {
                        self.pending_browser.remove(id);
                    } else if data["pending"].is_object() {
                        self.pending_browser.insert(
                            id.clone(),
                            (data["proposal"].clone(), data["pending"].clone()),
                        );
                    } else if let Some((proposal, pending)) = self.pending_browser.get(id) {
                        data["proposal"] = proposal.clone();
                        data["pending"] = pending.clone();
                    }
                    // Desktop sessions have no browser screencast; restore the
                    // newest recorded capture so reopened history still has a
                    // live-looking viewport.
                    if data["session"]["target"] == "desktop" {
                        let latest =
                            panels::entries(&data["steps"])
                                .iter()
                                .rev()
                                .find_map(|step| {
                                    let encoded =
                                        step["result"]["screenshot_base64"].as_str()?.to_owned();
                                    let mime = step["result"]["mime_type"]
                                        .as_str()
                                        .unwrap_or("image/png")
                                        .to_owned();
                                    Some((encoded, mime))
                                });
                        if let Some((encoded, mime)) = latest {
                            use base64::Engine as _;
                            if let Ok(bytes) =
                                base64::engine::general_purpose::STANDARD.decode(encoded)
                            {
                                let format = if mime == "image/jpeg" {
                                    ImageFormat::Jpeg
                                } else {
                                    ImageFormat::Png
                                };
                                self.preview = Some((
                                    id.clone(),
                                    std::sync::Arc::new(Image::from_bytes(format, bytes)),
                                ));
                            }
                        }
                    }
                }
                if page == Page::Memories {
                    self.memory_loading = false;
                    self.memory_has_more = data["has_more"] == true;
                    self.memory_total = data["total"].as_u64();
                    self.fields.deleting_memory = None;
                    if self.fields.editing_memory.take().is_some() {
                        self.fields
                            .memory
                            .update(cx, |s, cx| s.set_value("", window, cx));
                    }
                    if data["preferences"]["enabled"] == false {
                        self.options.memory = false;
                    }
                }
                if let Page::Profile(id) = &page {
                    self.placement = data["placement"].take();
                    let runtime_settings = data["runtime_settings"].take();
                    let hardware = data["hardware"].take();
                    let from_daemon = data["capabilities"].take();
                    let capabilities = if from_daemon.is_object() {
                        from_daemon
                    } else {
                        self.models
                            .iter()
                            .find(|model| model["id"] == id.as_str())
                            .map(|model| model["capabilities"].clone())
                            .unwrap_or(Value::Null)
                    };
                    data["profile"] =
                        configure::merged_profile(&self.preference_scope, id, &data["profile"]);
                    let keep_editor = self.page == page && self.editor.original == data["profile"];
                    if !keep_editor {
                        self.editor = configure::Editor::open_with(
                            id,
                            &data["profile"],
                            &runtime_settings,
                            &hardware,
                            &capabilities,
                            window,
                            cx,
                        );
                        self.editor.set_model_options(id, &self.models);
                        self.confirm_delete = false;
                        self.editor.set_bundled_chat_template(
                            data["chat_template"]["chat_template"].as_str(),
                            window,
                            cx,
                        );
                    } else {
                        self.editor.set_context(
                            &runtime_settings,
                            &hardware,
                            &capabilities,
                            window,
                            cx,
                        );
                    }
                }
                if self.page != page {
                    self.manage.projector_search = None;
                    self.manage.remove_projector = None;
                }
                if matches!(page, Page::Runtimes) || self.page != page {
                    self.manage.vllm_editor = None;
                }
                if matches!(page, Page::Archives(_)) {
                    self.manage
                        .open_archive(self.page != page, &data, window, cx);
                }
                if page == Page::Voice {
                    let settings = &data["_voice_settings"];
                    if self.fields.persona.read(cx).value().trim().is_empty()
                        && let Some(persona) = settings["default_voice_persona"].as_str()
                    {
                        self.fields.persona.update(cx, |input, cx| {
                            input.set_value(persona.to_owned(), window, cx)
                        });
                    }
                    if self.voice_model.is_empty()
                        && let Some(model) = settings["default_voice_model"].as_str()
                    {
                        self.voice_model = model.to_owned();
                    }
                }
                if let Some(pirate) = data.get_mut("pirate") {
                    self.manage
                        .pirate
                        .open(pirate, &self.panel["pirate"], window, cx);
                }
                match &page {
                    Page::Agents => self.select_agent_draft("", window, cx),
                    Page::Agent(id) => self.select_agent_draft(id, window, cx),
                    _ => {}
                }
                if matches!(page, Page::Agents | Page::Agent(_))
                    && self.loading_page.as_ref() == Some(&page)
                    && self.workspace_focus.is_focused(window)
                    && self.picker.is_none()
                    && !self.has_blocking_modal()
                {
                    self.fields
                        .agent
                        .read(cx)
                        .focus_handle(cx)
                        .focus(window, cx);
                }
                if let Page::Agent(id) = &page {
                    self.last_agent_session = Some(id.clone());
                    if previous_page != page {
                        // Events arriving off-page only update the session list.
                        // Replay the current run to rebuild its partial reply.
                        self.abort_agent_stream();
                        self.agent_live_text.clear();
                        self.agent_live_reasoning.clear();
                        self.agent_thinking_timer = Default::default();
                        self.agent_progress = None;
                        self.agent_outcome = None;
                        self.agent_live_blocks.clear();
                        self.agent_subagents.clear();
                        self.agent_approval_reviews.clear();
                        self.agent_expanded_subagents.clear();
                        self.agent_run_summary = None;
                        self.agent_stream_cursor = 0;
                        self.agent_scroll_to_bottom();
                    }
                    self.restore_agent_summary(id, &mut data);
                    self.restore_agent_delegations(&data);
                }
                if let Page::Preferences(section) = page {
                    let same_page = self.page == page;
                    let dirty =
                        same_page && self.settings.has_source() && self.settings.dirty(section, cx);
                    let prev_default_chat = self.settings.original_str("default_chat_model");
                    let saved =
                        self.settings.pending_save || notice.to_ascii_lowercase().contains("saved");
                    let keep_draft = same_page && dirty && !saved;
                    if keep_draft {
                        if !self.settings.source_matches(section, &data) {
                            self.settings.conflict = Some(
                                "The host settings changed while you were editing. Your draft was kept; saving will check for conflicts, or Revert to load the host version."
                                    .into(),
                            );
                        }
                    } else {
                        let tab = if same_page { self.settings.tab } else { 0 };
                        self.settings = settings::Form::open(section, &data, window, cx);
                        self.settings.tab = tab;
                    }
                    if section == settings::Section::Chat
                        && saved
                        && text(&data["default_chat_model"]) != prev_default_chat
                    {
                        self.model = text(&data["default_chat_model"]);
                        self.model_is_explicit = false;
                        if self.model.is_empty() {
                            self.model = self
                                .models
                                .iter()
                                .find(|m| chat_model(m))
                                .map(|m| text(&m["id"]))
                                .unwrap_or_default();
                        }
                        self.remember();
                    }
                } else {
                    self.settings = Default::default();
                }
                if page == Page::Agents {
                    if !self.computer.agent_config.targets_explicit
                        && let Some(targets) = data["computer_use_targets"]
                            .as_array()
                            .filter(|list| !list.is_empty())
                    {
                        self.computer.agent_config.targets = targets.iter().map(text).collect();
                    }
                    if self.page != Page::Agents
                        && let Some(runtime) = data["default_runtime_id"].as_str()
                    {
                        let heavy = matches!(runtime, "heavy" | "powerful");
                        if self.fields.agent_settings.heavy != heavy {
                            self.fields.agent_settings.enabled_tools = None;
                        }
                        self.fields.agent_settings.heavy = heavy;
                    }
                    self.agent_sessions = data
                        .get_mut("data")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .unwrap_or_default();
                    if self.last_agent_session.as_ref().is_some_and(|last| {
                        !self
                            .agent_sessions
                            .iter()
                            .any(|session| session["id"] == last.as_str())
                    }) {
                        self.last_agent_session = None;
                    }
                }
                if page == Page::Generate && self.page != Page::Generate {
                    self.enter_generate(window, cx);
                }
                let previous_generation_ids = if page == Page::Generate
                    && self.page == Page::Generate
                    && self.panel["data"].is_array()
                {
                    Some(
                        panels::entries(&self.panel["data"])
                            .iter()
                            .filter_map(|item| item["id"].as_str().map(str::to_owned))
                            .collect::<Vec<_>>(),
                    )
                } else {
                    None
                };
                let start_voice = page == Page::Voice
                    && std::mem::take(&mut self.start_voice_from_chat)
                    && self.loading_page == Some(Page::Voice);
                self.loading_page = None;
                let auto_select_zot = if page == Page::Zots {
                    self.zot_to_select(&data)
                } else {
                    None
                };
                let previous_computer_sessions =
                    if matches!(self.page, Page::Control | Page::Steps(_)) {
                        self.panel["sessions"].clone()
                    } else {
                        Value::Null
                    };
                let previous_computer_permissions =
                    if matches!(self.page, Page::Control | Page::Steps(_)) {
                        self.panel["permissions"].clone()
                    } else {
                        Value::Null
                    };
                let preserve_discover_panel =
                    page == Page::Discover && data.is_null() && self.panel["engine"].is_string();
                self.page = page;
                if matches!(self.page, Page::Runtimes | Page::Discover | Page::Downloads) {
                    self.load_extension_recipes(cx);
                }
                if self.page == Page::Generate
                    && self.generation.model.is_empty()
                    && self.generation.effective_model(&data).is_empty()
                {
                    let removed = self
                        .generation
                        .ensure_model(&data, &self.models, window, cx);
                    self.release_attachments(removed);
                }
                if !preserve_discover_panel {
                    let mut data = data;
                    if matches!(self.page, Page::Control | Page::Steps(_)) {
                        if data["sessions"].is_null() && !previous_computer_sessions.is_null() {
                            data["sessions"] = previous_computer_sessions;
                        }
                        if data["permissions"].is_null() && !previous_computer_permissions.is_null()
                        {
                            data["permissions"] = previous_computer_permissions;
                        }
                    }
                    self.panel = data;
                }
                if start_voice && self.page == Page::Voice {
                    self.start_ready_voice(cx);
                }
                if let Some((live_session, _)) = &self.computer.live_thought {
                    let current = match &self.page {
                        Page::Steps(id) => Some(id.as_str()),
                        Page::Control => self.panel["session"]["id"].as_str(),
                        _ => None,
                    };
                    if current == Some(live_session.as_str()) {
                        self.computer.live_thought = None;
                    }
                }
                if matches!(self.page, Page::Recommendations | Page::Discover)
                    && self.page != previous_page
                {
                    self.manage.setup_category = match previous_page {
                        Page::Generate => Some(self.generation.kind()),
                        Page::Voice => Some("voice"),
                        Page::Agent(_) | Page::Agents => Some("agent"),
                        Page::Computer | Page::Control | Page::Steps(_) => Some("computer_use"),
                        _ => None,
                    };
                }
                match &self.page {
                    Page::Models => {
                        self.manage.models_loading = false;
                    }
                    Page::Downloads => {
                        if let Some(setups) = self.panel["setups"].as_array() {
                            self.manage.setups = setups.clone();
                            self.manage.setups_loaded = true;
                            self.manage.setups_error = None;
                        }
                        self.load_setups(cx);
                    }
                    Page::Recommendations => {
                        if let Some(setups) = self.panel["setups"].as_array() {
                            self.manage.setups = setups.clone();
                            self.manage.setups_loaded = true;
                            self.manage.setups_error = None;
                        }
                        if self.manage.setups.is_empty() {
                            self.load_setups(cx);
                        }
                    }
                    Page::Runtimes => {
                        if self.manage.toolchain.is_null() {
                            self.load_toolchain(cx);
                        }
                    }
                    Page::Build => {
                        if self.manage.toolchain.is_null() {
                            self.load_toolchain(cx);
                        }
                    }
                    Page::Discover => {
                        if !domains::models::discover_engine_supported_for(
                            self.manage.discover_engine,
                            &self.manage.hardware,
                        ) {
                            self.manage.discover_engine = "llama.cpp";
                        }
                        if previous_page == Page::Generate {
                            self.manage.discover_source =
                                manage_extras::DiscoverSource::HuggingFace;
                            self.discover_set_engine("stable-diffusion.cpp", cx);
                        } else if matches!(
                            previous_page,
                            Page::Chat | Page::Agents | Page::Agent(_)
                        ) && self.model.is_empty()
                            && !self.models.iter().any(panels::chat_model)
                            && self.manage.discover_source
                                == manage_extras::DiscoverSource::HuggingFace
                            && matches!(
                                self.manage.discover_engine,
                                "stable-diffusion.cpp"
                                    | "whisper.cpp"
                                    | "streaming-asr"
                                    | "fish-mlx"
                            )
                        {
                            // The empty Chat and Agent setup buttons should not leave people
                            // browsing the last image, video or speech catalog.
                            self.discover_set_engine("llama.cpp", cx);
                        } else if self.manage.discover_source
                            == manage_extras::DiscoverSource::HuggingFace
                            && self.manage.discover_results.is_null()
                            && !self.manage.discover_loading
                        {
                            if self.manage.discover_engine == "stable-diffusion.cpp" {
                                self.sdcpp_refresh_catalog(cx);
                            } else {
                                self.discover_load(self.manage.discover_query.clone(), cx);
                            }
                        }
                        if !self.manage.access_loaded && !self.manage.access_loading {
                            self.load_access_requests(cx);
                        }
                    }
                    _ => {}
                }
                self.notice = notice;
                if self.page == Page::Generate {
                    self.generation_panel_synced(previous_generation_ids, cx);
                }
                if self.page == Page::Tools {
                    let known: std::collections::HashSet<String> =
                        panels::entries(&self.panel["data"])
                            .iter()
                            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                            .collect();
                    let before = self.options.tools.len();
                    self.options.tools.retain(|name| known.contains(name));
                    if self.options.tools.len() != before {
                        self.remember();
                    }
                }
                let agent_page = match &self.page {
                    Page::Agent(id) => Some(id.clone()),
                    _ => None,
                };
                let computer_page = match &self.page {
                    Page::Steps(id)
                        if matches!(
                            self.panel["session"]["target"].as_str(),
                            Some("browser" | "android" | "ios_simulator" | "isolated")
                        ) =>
                    {
                        Some(id.clone())
                    }
                    Page::Control | Page::Steps(_) => None,
                    _ => None,
                };
                if matches!(self.page, Page::Steps(_)) {
                    let typed_mem = self
                        .computer
                        .memory_input
                        .read(cx)
                        .value()
                        .trim()
                        .to_owned();
                    if !typed_mem.is_empty()
                        && crate::panels::entries(&self.panel["memories"])
                            .iter()
                            .any(|item| item.as_str().map(str::trim) == Some(typed_mem.as_str()))
                    {
                        self.computer
                            .memory_input
                            .update(cx, |field, cx| field.set_value("", window, cx));
                    }
                }
                self.sync_computer_stream(cx);
                if let Some(id) = computer_page {
                    // History may end in a pending prompt or proposal. Only
                    // continue a loop started here by ComputerTaskPanel.
                    if self.computer.auto_session.as_deref() != Some(&id) {
                        self.computer.auto_session = None;
                    }
                    self.computer.auto_armed = self.computer.auto_session.is_some();
                    if !self.busy {
                        self.advance_computer_auto(cx);
                    }
                } else {
                    self.computer.auto_session = None;
                    self.computer.auto_armed = false;
                }
                if let Some(id) = agent_page {
                    self.auto_approve_agent_computer(cx);
                    if self.computer.live.open {
                        self.check_agent_live_computer(&id, false, cx);
                    }
                    let live = self.panel["runs"]
                        .as_array()
                        .and_then(|runs| {
                            runs.iter()
                                .find(|run| session::active_run(run))
                                .and_then(|run| run["id"].as_str())
                        })
                        .map(str::to_owned);
                    if let Some(run) = live {
                        self.follow_agent_run(&id, &run, cx);
                    } else {
                        self.abort_agent_stream();
                    }
                } else if self.agent_stream.is_none() {
                    self.agent_live_text.clear();
                    self.agent_live_reasoning.clear();
                    self.agent_progress = None;
                    self.agent_outcome = None;
                }
                if let Some(id) = auto_select_zot {
                    self.select_zot(id, window, cx);
                } else if self.page == Page::Zots
                    && self.panel["settings"]["persistent_agent_enabled"] == true
                    && let Some(id) = self.zots.selected_id.clone()
                {
                    self.zot_load_detail(&id, cx);
                }
            }
            Event::Library(chats, models, downloads, modes, scope, mut client) => {
                if client.api().generation != self.connection_generation {
                    return;
                }
                // Background refreshes carry no desktop authority. Until the
                // connection changes, one of them does not take it away.
                client.local_control |= self
                    .queue_client
                    .as_ref()
                    .is_some_and(|current| current.local_control);
                if modes.is_object() || scope != self.preference_scope {
                    self.set_modes(modes, cx);
                }
                let default_chat = client.default_chat.clone();
                let host_welcome_completed = client.welcome_completed;
                let local_host = client.api().is_local();
                let welcome_client = client.api();
                self.session = client.session.clone();
                if self.preference_scope != scope || self.queue_client.is_none() {
                    self.computer.load_agent_host(&scope);
                }
                self.queue_client = Some(client);
                if self.page == Page::Generate {
                    self.load_generation_previews(cx);
                }
                if self.preference_scope != scope {
                    self.preference_scope = scope;
                    self.matches = None;
                    self.drafts.clear();
                    let prefs: Value = std::fs::File::open(self.preferences())
                        .ok()
                        .and_then(|f| serde_json::from_reader(f).ok())
                        .unwrap_or_default();
                    self.model = text(&prefs["model"]);
                    self.model_is_explicit = !self.model.is_empty();
                    self.computer.model = text(&prefs["computer_model"]);
                    self.options.tools =
                        serde_json::from_value(prefs["tools"].clone()).unwrap_or_default();
                    self.options.memory = prefs["memory"].as_bool().unwrap_or(true);
                    self.voice_config =
                        domains::voice::config::VoiceConfig::from_preferences(&prefs);
                }
                let mut chats = chats
                    .into_iter()
                    .filter(|c| c["agent_session_id"].is_null())
                    .collect::<Vec<_>>();
                // A refresh started before the first prompt was saved can
                // finish after Created. Keep that live thread reachable.
                if self.streaming_saved_chat()
                    && !chats.iter().any(|c| c["id"] == self.streaming_chat)
                    && let Some(live) = self.chats.iter().find(|c| c["id"] == self.streaming_chat)
                {
                    chats.insert(0, live.clone());
                }
                if !self.last_search_query.trim().is_empty() && self.chats != chats {
                    self.schedule_search(self.last_search_query.clone(), cx);
                }
                self.chats = chats;
                if !self.chat.is_empty()
                    && !self.chats.iter().any(|c| c["id"] == self.chat)
                    && !self.options.private
                    && !self.streaming_this_chat()
                {
                    self.forget_current_chat(window, cx);
                }
                if self.drafts.keys().any(|id| !id.is_empty()) {
                    let saved: std::collections::HashSet<_> = self
                        .chats
                        .iter()
                        .filter_map(|chat| chat["id"].as_str())
                        .collect();
                    self.drafts.retain(|id, _| {
                        id.is_empty() || id == &self.streaming_chat || saved.contains(id.as_str())
                    });
                }
                self.models = models;
                self.manage.models_loading = false;
                configure::apply_scope_capability_overrides(
                    &self.preference_scope,
                    &mut self.models,
                );
                self.download_tracker.observe(
                    &self.downloads,
                    &downloads,
                    std::time::Instant::now(),
                );
                self.downloads = downloads;
                if !self.welcome.initialized {
                    self.welcome.initialized = true;
                    let local_done = self.appearance["welcome_done"].as_bool().unwrap_or(false);
                    let migrate_local = onboarding::Welcome::local_fallback_completed(
                        local_host,
                        host_welcome_completed,
                        local_done,
                    );
                    if migrate_local {
                        let handle = self.runtime.spawn(async move {
                            crate::daemon::checked(
                                welcome_client
                                    .request(reqwest::Method::PUT, "/api/v1/preferences/welcome")
                                    .json(&json!({"completed": true})),
                            )
                            .await?;
                            anyhow::Ok(())
                        });
                        cx.spawn(async move |this, cx| {
                            let _ = handle.await;
                            let _ = this.update(cx, |_, cx| cx.notify());
                        })
                        .detach();
                    } else if host_welcome_completed && !local_done {
                        let mut settings = self.appearance.clone();
                        if !settings.is_object() {
                            settings = json!({});
                        }
                        settings["welcome_done"] = json!(true);
                        if settings::appearance::save(&settings).is_ok() {
                            self.appearance = settings;
                        }
                    }
                    if !self.welcome.dismissed_for_session
                        && onboarding::Welcome::should_auto_open(
                            host_welcome_completed,
                            migrate_local,
                            &self.models,
                        )
                    {
                        self.open_welcome(window, cx);
                    }
                    if self.chat.is_empty()
                        && let Some(id) = self
                            .chats
                            .iter()
                            .filter_map(|chat| chat["id"].as_str())
                            .find(|id| self.interrupted_chat_computer(id))
                            .map(str::to_owned)
                    {
                        self.opening_chat = Some(id.clone());
                        let _ = self.jobs.send(Job::Open(id));
                    }
                }
                self.probe_active_access(cx);
                self.models_loaded = true;
                self.load_library_extras(cx);
                if !self
                    .models
                    .iter()
                    .any(|m| m["id"] == self.model && chat_model(m))
                {
                    self.model_is_explicit = false;
                    self.model = self
                        .models
                        .iter()
                        .filter(|m| chat_model(m))
                        .min_by_key(|m| m["id"] != default_chat)
                        .map(|m| text(&m["id"]))
                        .unwrap_or_default();
                }
                self.refresh_residency(cx);
                if self.picker == Some(Picker::Welcome) {
                    self.welcome_load_background(cx);
                }
            }
            Event::SelectedThread(id, messages) => {
                if self.opening_chat.as_ref() == Some(&id) {
                    self.receive(Event::Thread(id.clone(), messages), window, cx);
                    self.opening_chat = None;
                    if self.status == "Loading…" {
                        self.status.clear();
                    }
                }
            }
            Event::StreamThread(id, _)
                if self.chat != id
                    || (id.is_empty() && self.streaming_revision != self.chat_revision) => {}
            Event::Thread(id, messages) | Event::StreamThread(id, messages) => {
                if self.options.private && !id.is_empty() {
                    return;
                }
                let changed = self.chat != id;
                if changed {
                    let keep_rename = self
                        .rename_chat_id
                        .as_deref()
                        .filter(|renaming| *renaming == id.as_str())
                        .map(str::to_owned);
                    self.reset_chat(false, window, cx);
                    self.rename_chat_id = keep_rename;
                }
                if self.options.private {
                    if let Some(pending) = &self.pending_send {
                        self.messages
                            .edit()
                            .retain(|message| message["id"] != pending.optimistic_id.as_str());
                    }
                    let mut known: std::collections::HashSet<_> = self
                        .messages
                        .iter()
                        .filter_map(|m| m["id"].as_str().map(str::to_owned))
                        .collect();
                    for mut msg in messages {
                        if msg["id"]
                            .as_str()
                            .is_none_or(|id| known.insert(id.to_owned()))
                        {
                            // Incognito replies have no daemon record. Keep the disclosure
                            // in memory without adding private thoughts to the next prompt.
                            if msg["role"] == "assistant" && !self.reasoning.is_empty() {
                                msg["reasoning"] = json!(self.reasoning);
                                msg["metadata"]["reasoning_ms"] =
                                    json!(self.thinking_timer.millis());
                            }
                            self.messages.edit().push(msg);
                        }
                    }
                } else {
                    *self.messages.edit() = messages;
                }
                self.load_chat_images(cx);
                if opened_thread && self.streaming_saved_chat() {
                    if id == self.streaming_chat {
                        self.streaming_revision = self.chat_revision;
                    }
                } else {
                    self.clear_stream_output();
                }
                self.chat = id.clone();
                if changed {
                    self.restore_current_draft(window, cx);
                }
                if !id.is_empty() {
                    let title = self.chat_title(&id);
                    self.fields.title.update(cx, |s, cx| {
                        s.set_value(title, window, cx);
                    });
                }
                self.draft.update(cx, |s, cx| {
                    s.set_placeholder(
                        if self.messages.is_empty() {
                            "Message Brazier…"
                        } else {
                            "Reply…"
                        },
                        window,
                        cx,
                    )
                });
                self.leaf = None;
                if opened_thread {
                    self.page = Page::Chat;
                }
                self.send_error = None;
                self.failed_send = None;
                if opened_thread && let Some(row) = self.search_hit_row(cx) {
                    // ListState clamps scroll requests to the current row count.
                    self.scroll
                        .reset(self.messages.displayed(self.leaf.as_deref()).rows.len());
                    self.scroll.scroll_to(ListOffset {
                        item_ix: row,
                        offset_in_item: px(0.),
                    });
                }
                self.sync_chat_coordinator_messages();
                if opened_thread {
                    self.resume_chat_computer();
                }
            }
            Event::Saved(id) => {
                // The composer was cleared synchronously on submission. Anything
                // there now belongs to the next turn, even an identical prompt.
                if let Some(pending) = self.pending_send.as_mut() {
                    pending.saved_id = Some(id);
                }
            }
            Event::ChatPrefill(label) => {
                if self.streaming_here() && !self.stopping {
                    self.chat_load = None;
                    self.chat_prefill = Some(label);
                }
            }
            Event::ChatLoad(message) => {
                self.chat_prefill = None;
                if !self.stopping && self.streaming_revision == self.chat_revision {
                    self.chat_load = message;
                    if self.status == "Sending…" {
                        self.status.clear();
                    }
                }
            }
            Event::Status(msg) => {
                if !self.stopping {
                    self.status = msg;
                }
            }
            Event::Delta(delta) => {
                self.chat_prefill = None;
                if self.streaming_revision != self.chat_revision && !self.streaming_saved_chat() {
                    return;
                }
                if !delta.is_empty() {
                    self.thinking_timer.pause();
                }
                self.reply.push_str(&delta);
                if let Some(LiveSegment::Text(existing)) = self.live_segments.last_mut() {
                    existing.push_str(&delta);
                } else {
                    self.live_segments.push(LiveSegment::Text(delta));
                }
                if !self.stopping && self.streaming_here() {
                    self.status.clear();
                }
            }
            Event::Ready => {
                self.stream_ready = !self.stopping;
                if !self.stopping && self.streaming_here() {
                    self.status = "Generating…".into();
                }
            }
            Event::StreamFinished(chat_id, result) => {
                self.refresh_residency(cx);
                let finished_correlation = self.turn_id.map(|id| id.to_string());
                let was_stopping = self.stopping;
                let error_text = result.as_ref().err().map(|error| format!("{error:#}"));
                if result.is_err() {
                    self.unqueue_follow_up(window, cx);
                    self.chat_computer_proposal = None;
                    self.interrupt_draft = None;
                }
                if let Some(error) = error_text.as_ref() {
                    self.status = format!("Chat stream failed: {error}");
                    // The banner then offers the fork, so the composer's own
                    // error only has to say what went wrong.
                    let failure = result
                        .as_ref()
                        .err()
                        .filter(|error| error.is::<daemon::NeedsFork>())
                        .map(|error| domains::chat::ModelFailure::new(self.model.clone(), error));
                    let summary = failure.as_ref().map(|failure| failure.summary());
                    let error = summary.as_ref().unwrap_or(error);
                    if let Some(failure) = failure {
                        self.status = failure.message.clone();
                        self.model_error = Some(failure);
                    }
                    if let Some(pending) = self.pending_send.take() {
                        self.messages
                            .edit()
                            .retain(|m| m["id"] != pending.optimistic_id.as_str());
                        let same_view = self.streaming_revision == self.chat_revision
                            && (self.chat == chat_id || chat_id.is_empty());
                        if same_view && !was_stopping {
                            if let Some(saved_id) = pending.saved_id {
                                // The user turn is already committed. Posting it again
                                // would duplicate the message (and its attachments).
                                let history = branch(&self.messages, Some(&saved_id));
                                if history.last().is_some_and(|m| m["role"] == "user") {
                                    let mut options = self.chat_turn_options();
                                    options.clear_attachments();
                                    self.failed_regenerate = Some(ChatJobPayload::Regenerate {
                                        chat: self.chat.clone(),
                                        model: self.model.clone(),
                                        history,
                                        options,
                                    });
                                }
                                self.send_error =
                                    Some(format!("Could not generate reply · {error}"));
                            } else if let Some(parent) = pending.edit_parent {
                                // Restore editing mode. The draft behind it may have
                                // changed while the host was trying to save the edit.
                                self.edit_snapshot = Some(EditSnapshot {
                                    tip: pending.previous_leaf,
                                    draft: self.current_draft_snapshot(cx),
                                });
                                self.leaf = Some(parent.clone().unwrap_or_default());
                                self.edit_parent = Some(parent);
                                self.apply_draft(pending.draft, window, cx);
                                self.send_error = Some(format!("Could not save edit · {error}"));
                            } else {
                                self.leaf = pending.previous_leaf.clone();
                                if self.draft.read(cx).value().trim().is_empty()
                                    && !self.options.has_attachments()
                                {
                                    self.apply_draft(pending.draft.clone(), window, cx);
                                }
                                self.send_error = Some(format!("Could not send message · {error}"));
                                self.failed_send = Some(pending);
                            }
                        } else if pending.saved_id.is_none()
                            && !was_stopping
                            && !pending.draft.is_empty()
                        {
                            let mut restored = pending.draft;
                            if self.chat == pending.chat && !self.options.private {
                                restored.append(self.current_draft_snapshot(cx));
                                self.apply_draft(restored, window, cx);
                            } else {
                                if let Some(newer) = self.drafts.remove(&pending.chat) {
                                    restored.append(newer);
                                }
                                self.drafts.insert(pending.chat, restored);
                            }
                        }
                    } else if self.streaming_revision == self.chat_revision && !was_stopping {
                        if let Some(prev_leaf) = self.regenerate_prev_leaf.take() {
                            self.leaf = prev_leaf;
                        }
                        if let Some(regen) = self.active_regenerate.take() {
                            self.failed_regenerate = Some(regen);
                        }
                        if self.failed_send.is_some() || self.failed_regenerate.is_some() {
                            self.send_error = Some(format!("Chat stream failed · {error}"));
                        }
                    }
                } else if self.pending_send.as_ref().is_some_and(|pending| {
                    pending.chat == chat_id
                        || pending.chat.is_empty()
                        || chat_id.is_empty()
                        || self.chat == chat_id
                }) {
                    self.pending_send = None;
                }
                if result.is_ok() {
                    self.failed_send = None;
                    self.failed_regenerate = None;
                    self.active_regenerate = None;
                    self.regenerate_prev_leaf = None;
                    self.send_error = None;
                }
                let matching_title = self
                    .new_title
                    .as_ref()
                    .is_some_and(|(id, _)| id == &chat_id);
                if matching_title
                    && let Some((_, expected)) = self.new_title.take()
                    && result.is_ok()
                    && self.streaming
                    && !self.options.private
                    // A one-off title request would replace a long SSD-backed prompt.
                    && self.residency["ssd_bytes"].as_u64().unwrap_or_default() == 0
                    && self.appearance["titles"] != "never"
                    && (self.appearance["titles"] != "fast" || self.fast_model)
                    && let Some(client) = &self.queue_client
                    && self.chat == chat_id
                    && let Some((user, answer)) = session::first_exchange(&self.messages)
                    && self
                        .chats
                        .iter()
                        .any(|chat| chat["id"] == self.chat && chat["title"] == expected)
                {
                    let task = client.suggest_title(
                        self.chat.clone(),
                        expected,
                        self.model.clone(),
                        text(&user["content"]),
                        text(&answer["content"]),
                    );
                    self.naming.insert(self.chat.clone(), task);
                }
                self.streaming = false;
                self.stopping = false;
                self.turn_id = None;
                self.stream_ready = false;
                self.streaming_chat.clear();
                if was_stopping || result.is_err() {
                    self.stats.clear();
                }
                self.clear_stream_output();
                if self.streaming_revision == self.chat_revision {
                    // Avoid duplicate top+bottom error banners when composer-send-error
                    // is already showing the failure (keep status for NeedsFork logs).
                    self.status = if self.send_error.is_some() && self.model_error.is_none() {
                        String::new()
                    } else {
                        error_text
                            .map(|error| format!("Chat stream failed: {error}"))
                            .unwrap_or_default()
                    };
                }
                if chat_id != self.chat {
                    self.resume_chat_computer();
                }
                if let Some(correlation) = finished_correlation {
                    self.finish_turn_coordinator(&correlation, result);
                }
                self.send_interrupted_draft(window, cx);
            }
            Event::Finished(result) => {
                let saved_ok = result.is_ok();
                let pending_nav = if saved_ok {
                    self.after_save_nav.take()
                } else {
                    self.after_save_nav = None;
                    None
                };
                self.loading_page = None;
                self.busy = false;
                self.desktop_in_flight = 0;
                self.agent_in_flight = 0;
                self.foreground_controls = None;
                self.controls.clear();
                let failed = result.is_err();
                if failed {
                    self.after_configure = None;
                } else if let Some(pending) = self.after_configure.take()
                    && matches!(self.page, Page::Preferences(_))
                    && !self.notice.is_empty()
                {
                    self.run_pending_leave(pending, window, cx);
                }
                if std::mem::take(&mut self.tools_request)
                    && result.is_err()
                    && self.picker == Some(Picker::Tools)
                {
                    self.dismiss_picker(window, cx);
                }
                if std::mem::take(&mut self.download_action) {
                    self.download_error = result.err().map(|e| format!("{e:#}"));
                    if !self.download_tracker.expanded
                        && let Some(error) = self.download_error.take()
                    {
                        self.status = error;
                    }
                    return;
                }
                self.decision = None;
                if self.page == Page::Control {
                    self.page = Page::Computer;
                    self.panel = Value::Null;
                }
                if self
                    .preview
                    .as_ref()
                    .is_some_and(|(key, _)| key == "desktop")
                {
                    self.preview = None
                }
                self.voice_live = false;
                self.voice.on_done();
                self.dictating = false;
                self.dictation_finish_requested = false;
                self.dictation_level = 0.0;
                self.dictation_elapsed_ms = 0;
                self.dictation_speaking = false;
                self.dictation_at_limit = false;
                self.media_cancel = None;
                self.status = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
                if let Page::Preferences(section) = self.page
                    && self.settings.pending_save
                {
                    self.settings.pending_save = false;
                    if saved_ok {
                        self.settings.mark_saved(section, cx);
                    }
                }
                if self.chat_settings.saving {
                    self.chat_settings.saving = false;
                    if self.status.is_empty() {
                        self.chat_settings.pending_patch = None;
                        self.chat_settings.feedback = Some("Host defaults saved".into());
                        self.chat_settings.error = None;
                    } else {
                        self.chat_settings.pending_patch = None;
                        self.chat_settings.feedback = None;
                        self.chat_settings.error = Some(self.status.clone());
                    }
                }
                let switching = std::mem::take(&mut self.hosts.switching);
                if self.picker == Some(Picker::Connections) && !self.status.is_empty() {
                    self.connections.error = Some(std::mem::take(&mut self.status));
                } else if switching && self.picker == Some(Picker::Hosts) && !self.status.is_empty()
                {
                    self.hosts.error = Some(std::mem::take(&mut self.status));
                }
                if self.page == Page::Control {
                    self.computer.leave_task();
                }
                self.advance_computer_auto(cx);
                if let Some(nav) = pending_nav {
                    self.execute_pending_nav(nav, window, cx);
                }
            }
            Event::Followup(id, run, result) => {
                if self
                    .queued_in_flight
                    .get(&id)
                    .is_none_or(|(active, _)| *active != run)
                {
                    return;
                }
                self.queued_in_flight.remove(&id);
                match result {
                    Ok(None) => {}
                    Ok(Some(record)) => {
                        let prompt = self.followups.get_mut(&id).and_then(|queue| {
                            let at = queue.iter().position(|item| item.id == run)?;
                            queue.remove(at)
                        });
                        if self.page == Page::Agent(id.clone())
                            && let Some(runs) = self.panel["runs"].as_array_mut()
                            && !runs.iter().any(|r| r["id"] == record["id"])
                        {
                            let live = session::active_run(&record);
                            let next = text(&record["id"]);
                            runs.insert(0, record);
                            if live {
                                self.agent_outcomes.remove(&id);
                                self.set_agent_session_status(&id, "running");
                                if let Some(prompt) = prompt {
                                    if let Some(messages) = self.panel["data"].as_array_mut() {
                                        messages.push(json!({"id":format!("pending-{run}"),
                                            "role":"user","payload":{"content":prompt.text,"images":prompt.images}}));
                                    }
                                    self.coordinate_agent_started(&id, &next, &prompt.text);
                                }
                                self.follow_agent_run(&id, &next, cx);
                                self.agent_scroll_to_bottom();
                            }
                        }
                    }
                    Err(err) => {
                        self.paused_queues.insert(id);
                        self.notice = format!("Agent queue paused · {err}");
                    }
                }
            }
        }
    }

    fn advance_queues(&mut self) {
        if self.busy || self.agent_options_pending() {
            return;
        }
        let Some(client) = &self.queue_client else {
            return;
        };
        for (session, queue) in &self.followups {
            if self.queued_in_flight.contains_key(session) || self.paused_queues.contains(session) {
                continue;
            }
            if matches!(&self.page, Page::Agent(id) if id == session)
                && panels::entries(&self.panel["runs"])
                    .iter()
                    .any(session::occupied_run)
            {
                continue;
            }
            if let Some(item) = queue.front() {
                let task = client.advance(session.clone(), item.clone());
                self.queued_in_flight
                    .insert(session.clone(), (item.id, task));
            }
        }
    }

    fn queued_follow_up(&self) -> Option<&str> {
        self.pending_chat_jobs.values().find_map(|job| {
            job.pending_send
                .as_ref()
                .map(|send| send.draft.text.as_str())
        })
    }

    /// A queued follow-up belongs to the active chat. Never let it run
    /// against another conversation, or after a failed or cancelled turn.
    fn unqueue_follow_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .pending_chat_jobs
            .iter()
            .find(|(_, job)| job.pending_send.is_some())
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        let Some(job) = self.pending_chat_jobs.remove(&id) else {
            return;
        };
        if let Some(key) = self.turn_coordinator_key.as_ref()
            && let Some(coordinator) = self.coordinators.get_mut(key)
        {
            coordinator.clear_queued_turns();
            let effects = coordinator.drain_effects();
            self.apply_coordinator_effects(effects);
        }
        if let Some(send) = job.pending_send {
            let mut restored = send.draft;
            restored.append(self.current_draft_snapshot(cx));
            self.apply_draft(restored, window, cx);
        }
    }

    fn stop_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.watching && self.page == Page::Chat && !self.streaming_this_chat() {
            // Stop the visible host turn, even if this desktop owns a
            // different turn in the background.
            self.start(Job::Cancel(self.chat.clone()));
        } else if self.streaming {
            if !self.request_turn_stop() {
                return;
            }
            self.unqueue_follow_up(window, cx);
            let stopping_turn = self.turn_id;
            if let Some(correlation) = self.turn_id.map(|id| id.to_string())
                && let Some(coordinator) = self
                    .turn_coordinator_key
                    .as_ref()
                    .and_then(|key| self.coordinators.get_mut(key))
            {
                coordinator.cancel_current_response(Some(&correlation));
                let effects = coordinator.drain_effects();
                self.apply_coordinator_effects(effects);
            }
            self.interrupt_draft = None;
            if self.chat_computer_active {
                self.close_chat_computer();
            }
            self.chat_computer_proposal = None;
            if self.turn_id == stopping_turn {
                self.status = "Stopping…".into();
            }
        }
    }

    fn request_turn_stop(&mut self) -> bool {
        if self.stopping
            || !self
                .turn_id
                .is_some_and(|id| self.jobs.send(Job::StopTurn(id)).is_ok())
        {
            return false;
        }
        self.stopping = true;
        self.stream_ready = false;
        true
    }

    fn can_interrupt_chat(&self, cx: &App) -> bool {
        self.stream_ready && self.can_submit_follow_up(cx)
    }

    fn can_submit_follow_up(&self, cx: &App) -> bool {
        if !self.streaming_here()
            || self.busy
            || self.stopping
            || self.opening_chat.is_some()
            || self.model_operation.is_some()
            || self.queued_follow_up().is_some()
            || self.interrupt_draft.is_some()
            || self.after_discard.is_some()
            || self.model.is_empty()
        {
            return false;
        }
        let value = self.draft.read(cx).value();
        let prompt = value.trim();
        (!prompt.is_empty() || self.options.has_attachments())
            && !chat_extras::SLASH_COMMANDS
                .iter()
                .any(|command| prompt.eq_ignore_ascii_case(command.name))
    }

    fn interrupt_and_send(&mut self, cx: &mut Context<Self>) {
        if self.can_interrupt_chat(cx) && self.request_turn_stop() {
            self.interrupt_draft = Some(self.draft.read(cx).value().trim().to_owned());
            self.status = "Interrupting…".into();
            cx.notify();
        }
    }

    fn send_interrupted_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.streaming
            && !self.watching
            && let Some(draft) = self.interrupt_draft.take()
            && self.draft.read(cx).value().trim() == draft
        {
            self.send(window, cx);
        }
    }

    fn retry_failed_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(failed) = self.failed_send.take() else {
            return;
        };
        let current = self.current_draft_snapshot(cx);
        let original = failed.draft;
        let preserve = !current.is_empty()
            && (current.text != original.text
                || current.files != original.files
                || current.restored != original.restored
                || current.clipboard_images.len() != original.clipboard_images.len()
                || current
                    .clipboard_images
                    .iter()
                    .zip(&original.clipboard_images)
                    .any(|(a, b)| !std::sync::Arc::ptr_eq(a, b)));
        self.apply_draft(original, window, cx);
        self.leaf = failed.previous_leaf;
        self.send_error = None;
        self.send(window, cx);
        if preserve {
            self.apply_draft(current, window, cx);
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.opening_chat.is_some()
            || (self.watching && !self.streaming_this_chat())
            || self.stopping
            || self.page != Page::Chat
            || self.after_discard.is_some()
        {
            return;
        }
        if self.streaming && !self.streaming_here() {
            // The composer shows the active turn and how to return to it.
            return;
        }
        let prompt = self.draft.read(cx).value().trim().to_owned();
        if self.try_run_slash_command(&prompt, window, cx) {
            return;
        }
        if self.streaming
            && (self.queued_follow_up().is_some() || self.turn_coordinator_key.is_none())
        {
            self.notice = "Wait for the current reply before sending another message.".into();
            cx.notify();
            return;
        }
        if self.model_operation.is_some() {
            return;
        }
        if self.model.is_empty() {
            self.show_picker(Picker::Models, window, cx);
            return;
        }
        if prompt.is_empty() && !self.options.has_attachments() {
            return;
        }
        let editing = self.edit_parent.take();
        let (branching, history, optimistic_parent) = match editing.clone() {
            _ if self.streaming => (false, Vec::new(), None),
            Some(None) => (true, Vec::new(), None),
            Some(Some(parent)) => {
                let h = branch(&self.messages, Some(&parent));
                (true, h, Some(parent))
            }
            None => {
                let leaf = self.leaf.clone();
                let h = branch(&self.messages, leaf.as_deref());
                let parent = leaf.clone().or_else(|| {
                    h.last()
                        .and_then(|message| message["id"].as_str())
                        .filter(|id| !id.starts_with("pending-"))
                        .map(str::to_owned)
                });
                (leaf.is_some(), h, parent)
            }
        };
        let draft = self.current_draft_snapshot(cx);
        let options = self.chat_turn_options();
        let optimistic_id = format!("pending-{}", uuid::Uuid::new_v4());
        if !self.streaming {
            let visible = if prompt.is_empty() {
                let names: Vec<String> = draft
                    .files
                    .iter()
                    .filter_map(|path| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    })
                    .collect();
                if names.is_empty() {
                    "[Attachment]".to_owned()
                } else {
                    names.join(", ")
                }
            } else {
                prompt.clone()
            };
            let optimistic = json!({
                "id": optimistic_id,
                "role": "user",
                "content": visible,
                "parent_id": optimistic_parent,
                "status": "queued"
            });
            self.messages.edit().push(optimistic);
        }
        let previous_leaf = if self.streaming {
            None
        } else {
            self.leaf.take()
        };
        let before_edit = self.edit_snapshot.take();
        let pending_send = PendingSend {
            chat: self.chat.clone(),
            saved_id: None,
            previous_leaf: before_edit
                .as_ref()
                .map_or(previous_leaf, |edit| edit.tip.clone()),
            edit_parent: editing,
            draft,
            optimistic_id,
        };
        self.draft
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.draft_nonempty = false;
        if !self.options.private {
            self.drafts.remove(&self.chat);
        }
        self.options.clear_attachments();
        self.attached_file_sizes.clear();
        self.attachment_error = None;
        self.send_error = None;
        self.failed_send = None;
        self.failed_regenerate = None;
        self.scroll.set_follow_mode(FollowMode::Tail);
        let job = Job::Send {
            chat: self.chat.clone(),
            model: self.model.clone(),
            prompt,
            options,
            branching,
            history,
        };
        if self.streaming {
            self.submit_chat_job(job, Some(pending_send));
        } else {
            self.pending_send = Some(pending_send);
            self.start(job);
        }
        if let Some(edit) = before_edit {
            self.apply_draft(edit.draft, window, cx);
        }
        cx.notify();
    }
}

fn format_count(value: u64) -> String {
    let raw = value.to_string();
    let mut out = String::new();
    for (i, ch) in raw.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn row() -> Div {
    div().flex().items_center()
}
fn column() -> Div {
    div().flex().flex_col()
}
fn heading(label: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(type_scale::HEADING))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}
fn instant_page(page: &Page) -> bool {
    matches!(
        page,
        Page::Generate | Page::Voice | Page::Preferences(settings::Section::Voice)
    )
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(page) = self
            .loading_page
            .as_ref()
            .filter(|p| instant_page(p) && **p != self.page)
            .cloned()
        {
            let cached = self
                .page_cache
                .iter()
                .find(|(key, _)| key == &page)
                .map(|(_, data)| data.clone());
            // Only open Preferences(Voice) early when a cached snapshot exists;
            // rendering with `{}` would flash "Not installed" and empty toggles.
            if matches!(page, Page::Preferences(_)) && cached.is_none() {
                // Wait for the fast cached capabilities response to land via Event::Panel.
            } else {
                self.panel = cached.unwrap_or_else(|| serde_json::json!({}));
                if page == Page::Generate {
                    self.enter_generate(window, cx);
                }
                if let Page::Preferences(section) = &page {
                    self.settings = settings::Form::open(*section, &self.panel, window, cx);
                }
                self.page = page.clone();
            }
        }
        if self.page != Page::Generate {
            self.stop_video_preview();
        }
        self.update_agent_window(window, cx);
        let draft_value = self.draft.read(cx).value();
        self.draft_nonempty = !draft_value.trim().is_empty();
        if self.slash_draft != draft_value.as_ref() {
            self.slash_draft = draft_value.to_string();
            self.slash_dismissed = false;
            self.slash_index = 0;
        }
        let search_value = self.search.read(cx).value();
        if self.last_search_query != search_value.as_ref() {
            self.last_search_query = search_value.to_string();
            self.selected_search_chat = None;
            self.history_scroll.reset(0);
            self.schedule_search(search_value.to_string(), cx);
        }
        self.delete_confirm.expire(std::time::Instant::now());
        self.schedule_notice_auto_dismiss(cx);
        self.sync_chrome(window, cx);
        if let Some((id, _)) = &self.computer.fullscreen
            && self.page != Page::Steps(id.clone())
        {
            self.exit_computer_fullscreen(window);
        }
        if self.page != Page::Generate
            || self
                .loading_page
                .as_ref()
                .is_some_and(|page| *page != Page::Generate)
        {
            self.video_player = None;
        }
        if let Some(player) = self.chat_fullscreen_video(cx) {
            return div().size_full().bg(cx.theme().background).child(player);
        }
        if let Some((_, player)) = &self.video_player
            && player.read(cx).is_fullscreen()
        {
            return div()
                .size_full()
                .bg(cx.theme().background)
                .child(player.clone());
        }
        if self.page == Page::Generate
            && let Some(preview) = self.fullscreen_generation(window, cx)
        {
            return div()
                .size_full()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .capture_key_down(cx.listener(|v, event, window, cx| v.key_down(event, window, cx)))
                .child(preview);
        }
        let mut pane = column().flex_1().min_w_0().h_full();
        if self.options.private && self.after_discard.is_some() {
            pane =
                pane.child(
                    row()
                        .bg(cx.theme().accent)
                        .px_5()
                        .py_2()
                        .gap_3()
                        .child("Discard private chat?")
                        .child(control("discard", "Discard", false, cx).danger().on_click(
                            cx.listener(|v, _, w, cx| {
                                if !v.busy {
                                    match v.after_discard.take() {
                                        Some(AfterDiscard::Start(job)) => {
                                            v.reset_chat(false, w, cx);
                                            v.start(*job);
                                        }
                                        Some(AfterDiscard::New(private)) => {
                                            v.begin_new_chat(private, w, cx);
                                        }
                                        Some(AfterDiscard::Quit) => {
                                            cx.quit();
                                        }
                                        None => {}
                                    }
                                    cx.notify()
                                }
                            }),
                        ))
                        .child(control("keep", "Keep", true, cx).on_click(cx.listener(
                            |v, _, _, cx| {
                                v.after_discard = None;
                                cx.notify()
                            },
                        ))),
                );
        }
        if let Some(banner) = self.dreaming_banner(cx) {
            pane = pane.child(banner);
        }
        if let Some(banner) = self.updater.banner(&self.page, cx) {
            pane = pane.child(banner);
        }
        if let Some(error) = &self.sync_error {
            let (summary, details) = error_summary_and_details(error);
            let mut banner = notice(&summary, cx).mx_5().my_1().child(
                icon_button("dismiss-sync", Glyph::X, "Dismiss")
                    .ghost()
                    .size(px(ember::size::ICON_TARGET))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.sync_error = None;
                        cx.notify();
                    })),
            );
            if let Some(details) = details {
                banner = banner.child(
                    icon_button("copy-sync-details", Glyph::Copy, "Copy error details")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.copy_to_clipboard("copy-sync-details", details.clone(), cx);
                        })),
                );
            }
            pane = pane.child(banner);
        }
        // Most waits last a moment. A banner in the page would push everything
        // down and back up, so this one floats over it instead.
        let brief_wait = self.status == "Loading…";
        let chat_progress = self.page == Page::Chat
            && ((self.model_operation.is_some() && self.status == "Loading…")
                || (self.streaming_here() && self.status == "Sending…"));
        if self.fatal.is_none()
            && self.loading_page.is_none()
            && !self.status.is_empty()
            && !chat_progress
            && !brief_wait
            && !(self.model_failure_in_page() && self.model_failure_is_status())
        {
            let raw = self.status.clone();
            let status_role = if notice_kind_for_text(&raw) == NoticeKind::Error {
                Role::Alert
            } else {
                Role::Status
            };
            let banner = if self.page == Page::Chat
                && (notice_kind_for_text(&raw) == NoticeKind::Error || raw.contains('\n'))
            {
                self.chat_status_notice(cx)
                    .when(self.status_timestamp > 0, |banner| {
                        banner.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(type_scale::CAPTION))
                                .text_color(cx.theme().muted_foreground)
                                .child(format_clock_local_secs(self.status_timestamp)),
                        )
                    })
                    .child(
                        icon_button("dismiss-status", Glyph::X, "Dismiss")
                            .ghost()
                            .size(px(ember::size::ICON_TARGET))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.status.clear();
                                v.status_details_open = false;
                                cx.notify();
                            })),
                    )
            } else {
                self.error_banner("status", &raw, cx)
            };
            pane = pane.child(
                div()
                    .id("status-notice")
                    .w_full()
                    .role(status_role)
                    .child(banner),
            )
        }
        if !self.notice.is_empty() {
            let raw = self.notice.clone();
            let kind = notice_kind_for_text(&raw);
            pane = pane.child(
                div()
                    .id("app-notice")
                    .w_full()
                    .role(if matches!(kind, NoticeKind::Error | NoticeKind::Warning) {
                        Role::Alert
                    } else {
                        Role::Status
                    })
                    .child(self.error_banner("notice", &raw, cx)),
            )
        }
        if let Some(activity) = self.generation_activity_banner(cx)
            && self.page != Page::Generate
        {
            pane = pane.child(activity);
        }
        if self.dictating {
            let theme = cx.theme();
            let limit_secs = self.dictation_limit_secs.max(1);
            let elapsed_secs = (self.dictation_elapsed_ms / 1000).min(limit_secs);
            let elapsed_label = if elapsed_secs == 0 {
                "0s".to_owned()
            } else {
                ember::format_elapsed_secs(elapsed_secs)
            };
            let limit_label = ember::format_elapsed_secs(limit_secs);
            let finish_requested = self.dictation_finish_requested;
            let level_pct = if finish_requested {
                0.0
            } else {
                domains::voice::meter_percent(self.dictation_level)
            };
            let title = if finish_requested {
                "Transcribing…"
            } else if self.dictation_at_limit {
                "Recording reached the time limit"
            } else if self.dictation_speaking {
                "Hearing speech…"
            } else {
                "Recording"
            };
            let status_text = if finish_requested {
                if self.status.trim().is_empty() {
                    "Transcribing the recording on the selected host…".to_owned()
                } else {
                    self.status.clone()
                }
            } else if self.dictation_at_limit {
                format!(
                    "Time limit reached ({}). Choose Transcribe or Discard.",
                    limit_label
                )
            } else {
                "Record continuously up to 60 s. Pause between sentences and finish when done."
                    .to_owned()
            };
            let mut banner = row()
                .px_5()
                .py_2()
                .gap_3()
                .items_center()
                .flex_wrap()
                .child(Icon::new(Glyph::Mic).small().text_color(theme.primary))
                .child(
                    column()
                        .gap(px(2.))
                        .min_w(px(180.))
                        .flex_1()
                        .child(
                            row()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(px(ember::type_scale::LABEL))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title),
                                )
                                .child(caption(format!("{elapsed_label} / {limit_label}"), cx))
                                .child(caption(
                                    if self.dictation_at_limit || finish_requested {
                                        "Time limit"
                                    } else {
                                        "Up to 60 s"
                                    },
                                    cx,
                                ))
                                .when(finish_requested, |r| r.child(ember::spinner(cx))),
                        )
                        .child(
                            div()
                                .h(px(6.))
                                .w_full()
                                .rounded(px(ember::radius::CONTROL))
                                .bg(theme.secondary)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(level_pct))
                                        .rounded(px(ember::radius::CONTROL))
                                        .bg(if finish_requested {
                                            theme.muted_foreground
                                        } else {
                                            theme.primary
                                        }),
                                ),
                        )
                        .child(caption(status_text, cx)),
                )
                .child(
                    control(
                        "discard-audio",
                        if finish_requested {
                            "Cancel"
                        } else {
                            "Discard"
                        },
                        false,
                        cx,
                    )
                    .danger()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.cancel_dictate_control();
                        v.dictating = false;
                        v.dictation_finish_requested = false;
                        v.dictation_level = 0.0;
                        v.dictation_elapsed_ms = 0;
                        v.dictation_speaking = false;
                        v.dictation_at_limit = false;
                        if v.status.starts_with("Recording")
                            || v.status.starts_with("Transcribing")
                            || v.status.starts_with("Opening microphone")
                        {
                            v.status.clear();
                        }
                        cx.notify();
                    })),
                )
                .child(
                    control(
                        "send-audio",
                        if finish_requested {
                            "Transcribing…".to_owned()
                        } else {
                            format!("Transcribe on {}", self.host)
                        },
                        !finish_requested,
                        cx,
                    )
                    .disabled(
                        finish_requested
                            || self.foreground_controls.is_none()
                            || self.status.starts_with("Opening microphone"),
                    )
                    .tooltip("Finish recording now and transcribe the full clip")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if v.dictation_finish_requested
                            || v.foreground_controls.is_none()
                            || v.status.starts_with("Opening microphone")
                        {
                            return;
                        }
                        v.dictation_finish_requested = true;
                        v.foreground_control(Job::UseRecording);
                        cx.notify();
                    })),
                );
            banner = banner.child(div());
            let banner = crate::ember::card(cx, ember::radius::GROUP)
                .id("dictation-banner")
                .role(Role::Status)
                .mx_5()
                .mb_1()
                .bg(theme.group_box)
                .border_color(theme.primary.opacity(0.35))
                .child(banner);
            #[cfg(test)]
            let banner = {
                use gpui_kit::TestSupportExt as _;
                banner.test_support()
            };
            pane = pane.child(banner);
        }
        if let Some(label) = self.media_cancel {
            pane = pane.child(
                control("cancel-media", label, false, cx)
                    .disabled(self.foreground_controls.is_none())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.cancel_media_control();
                        cx.notify()
                    })),
            )
        }
        pane = if let Some(error) = self.fatal.clone() {
            pane.child(self.fatal_panel(&error, cx))
        } else if let Some(page) = self
            .loading_page
            .as_ref()
            .filter(|page| !instant_page(page))
        {
            pane.child(
                column().w_full().items_center().child(
                    column()
                        .w_full()
                        .max_w(px(868.))
                        .p_6()
                        .gap_4()
                        .child(heading(page.label()))
                        .child(ember::loading(self.status.clone(), cx)),
                ),
            )
        } else {
            domains::render(self, pane, window, cx)
        };
        if brief_wait && !chat_progress && self.fatal.is_none() && self.loading_page.is_none() {
            pane = pane.relative().child(
                row()
                    .id("status-notice")
                    .role(Role::Status)
                    .absolute()
                    .top_2()
                    .right_4()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded_full()
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(ember::spinner(cx))
                    .child(caption("Loading…", cx)),
            );
        }
        let narrow = self.sidebar_overlays(window);
        if !narrow {
            self.sidebar_overlay_open = false;
        }
        let mut body_row = row().flex_1().min_h_0().relative();
        if self.sidebar_visible && !narrow {
            body_row = body_row.child(self.sidebar(window, cx));
        }
        body_row = body_row.child(pane);
        if self.sidebar_overlay_open {
            body_row = body_row
                .child(
                    div()
                        .id("sidebar-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(cx.theme().overlay)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.sidebar_overlay_open = false;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .bottom_0()
                        .occlude()
                        .shadow_xl()
                        .child(self.sidebar(window, cx)),
                );
        }
        let mut root = column()
            // Preserve an ancestor for focus_lost_restore_target when a
            // focused editor is removed by navigation.
            .track_focus(&self.workspace_root)
            .size_full()
            .relative()
            .overflow_hidden()
            .text_size(px(type_scale::BODY))
            .line_height(relative(1.35))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !view.agent_key_down(&event.keystroke, window, cx) {
                    view.key_down(event, window, cx);
                }
            }))
            .on_action(cx.listener(Self::execute))
            // Keep fallback keyboard focus on a leaf. Focusing the common
            // ancestor made every control request a scroll into view.
            .child(
                div()
                    .absolute()
                    .size(px(1.))
                    .track_focus(&self.workspace_focus),
            )
            .child(backdrop(cx));
        #[cfg(target_os = "macos")]
        {
            root = root.on_action(cx.listener(|view, _: &shell::Quit, window, cx| {
                view.request_quit(window, cx);
            }));
        }
        if !cfg!(target_os = "macos")
            && let Some(menu_bar) = self.menu_bar.clone()
        {
            root = root.child(
                div()
                    .h(px(26.))
                    .flex_shrink_0()
                    .px(px(space::XS))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(menu_bar),
            );
        }
        root = root.child(self.toolbar(window, cx)).child(body_row);
        if self.download_tracker.expanded {
            let menu_height = if !cfg!(target_os = "macos") && self.menu_bar.is_some() {
                26.
            } else {
                0.
            };
            root = root.child(
                column()
                    .id("download-tray")
                    .rounded(px(ember::radius::CARD))
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().border)
                    .absolute()
                    .top(px(menu_height + ember::size::TOOLBAR + 4.))
                    .right(px(8.))
                    .w(px(if self.download_tracker.show_details {
                        510.
                    } else {
                        348.
                    }))
                    .max_w(relative(0.95))
                    .max_h(relative(0.75))
                    .shadow_lg()
                    .occlude()
                    .overflow_y_scroll()
                    .child(self.download_content(!self.download_tracker.show_details, cx)),
            );
        }
        if self.picker.is_some() {
            root = root.child(self.picker_overlay(window, cx));
        }
        if let Some(preview) = self.chat_image_overlay(cx) {
            root = root.child(preview);
        }
        if let Some(modal) = self.updater.install_modal(cx) {
            root = root.child(modal);
        }
        if let Page::Preferences(section) = self.page
            && self.settings.pending.is_some()
            && self.pending_confirm.is_none()
        {
            root = root.child(self.settings_leave_dialog(section, cx));
        }
        if let Some(modal) = self.confirm_modal(cx) {
            root = root.child(modal);
        }
        if let Some(modal) = self.computer.delete_modal(cx) {
            root = root.child(modal);
        }
        root
    }
}

fn main() {
    let runtime = tokio::runtime::Runtime::new().expect("Start session runtime");
    if std::env::var("BRAZIER_PACKAGE_SMOKE").as_deref() == Ok("1") {
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(90), smoke::run())
                .await
                .expect("Smoke timeout")
                .expect("Package smoke failed")
        });
        return;
    }
    let (requests, inbox) = futures::channel::mpsc::unbounded();
    #[cfg(not(target_os = "macos"))]
    let _instance = match background::instance(
        &brazier_protocol::desktop::default_data_dir(),
        requests.clone(),
    ) {
        Ok(Some(owner)) => Some(owner),
        Ok(None) => return,
        Err(e) => {
            eprintln!("Cannot listen for Brazier relaunches: {e:#}");
            None
        }
    };
    let (jobs, rx) = tokio::sync::mpsc::unbounded_channel();
    let (tx, events) = futures::channel::mpsc::unbounded();
    let desktop_events = tx.clone();
    let worker = runtime.spawn(session::run(rx, tx)).map(|_| ()).shared();
    let shutdown = worker.clone();
    let handle = runtime.handle().clone();
    let application = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    #[cfg(target_os = "macos")]
    application.on_reopen({
        let requests = requests.clone();
        move |_| {
            let _ = requests.unbounded_send(background::Request::Show);
        }
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        shell::install_menus(cx);
        // On macOS an updater relaunch may terminate AppKit without returning
        // from run(). Wait for the session to release any daemon it owns.
        cx.on_app_quit(move |_| shutdown.clone()).detach();
        let saved = settings::appearance::load();
        let min_size = size(px(ember::breakpoint::MIN_WORKSPACE), px(540.));
        let saved_size = size(
            px(saved["window_width"].as_f64().unwrap_or(1280.) as f32).max(min_size.width),
            px(saved["window_height"].as_f64().unwrap_or(780.) as f32).max(min_size.height),
        );
        let restore = match (saved["window_x"].as_f64(), saved["window_y"].as_f64()) {
            (Some(x), Some(y)) => Bounds::new(point(px(x as f32), px(y as f32)), saved_size),
            _ => WindowBounds::centered(None, saved_size, cx).get_bounds(),
        };
        let center = point(
            restore.origin.x + restore.size.width / 2.,
            restore.origin.y + restore.size.height / 2.,
        );
        let display = cx
            .displays()
            .into_iter()
            .map(|display| display.visible_bounds())
            .find(|bounds| bounds.contains(&center) || bounds.contains(&restore.origin))
            .or_else(|| cx.primary_display().map(|display| display.visible_bounds()));
        let restore = shell::clamp_window_bounds(restore, display, min_size);
        let maximized = saved["window_maximized"].as_bool().unwrap_or(false);
        let window_bounds = if maximized {
            WindowBounds::Maximized(restore)
        } else {
            WindowBounds::Windowed(restore)
        };
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Brazier".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: cfg!(target_os = "macos").then(|| point(px(19.), px(19.))),
            }),
            app_owns_titlebar_drag: cfg!(target_os = "macos"),
            window_bounds: Some(window_bounds),
            window_min_size: Some(min_size),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            ember::sync(window, cx);
            window
                .observe_window_appearance(|window, cx| {
                    ember::sync(window, cx);
                    cx.refresh_windows();
                })
                .detach();
            #[cfg(target_os = "macos")]
            if std::env::var("BRAZIER_APPEARANCE_SMOKE").as_deref() == Ok("1") {
                smoke::appearance(window, cx);
            }
            #[cfg(target_os = "linux")]
            window.set_app_id("brazier");
            let view = cx.new(|cx| {
                let mut view = Desktop::new(window, cx, handle, jobs, desktop_events, events);
                view.load_chat_computer();
                view
            });
            background::attach(&view, window, cx, requests, inbox);
            view
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    runtime.block_on(async {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(8), worker).await;
    });
    #[cfg(target_os = "linux")]
    updates::restart_after_shutdown();
}

#[cfg(test)]
pub(crate) fn observed<E: gpui_kit::TestSupportExt + IntoElement>(element: E) -> impl IntoElement {
    element.test_support()
}

#[cfg(not(test))]
pub(crate) fn observed<E: IntoElement>(element: E) -> impl IntoElement {
    element
}
