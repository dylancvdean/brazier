#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod background;
mod chat_extras;
mod configure;
mod connections;
mod daemon;
mod ember;
mod hosts;
#[cfg(all(test, not(sparkle)))]
mod interactions;
mod manage_extras;
mod onboarding;
mod pairing;
mod panels;
#[cfg(mac_bundle)]
mod scanner;
mod session;
mod settings;
mod shell;
mod smoke;
#[cfg_attr(sparkle, path = "sparkle.rs")]
mod updates;
mod voice;
mod workspace;
mod zots;

use ember::*;
use futures::{FutureExt, StreamExt};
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
use serde_json::Value;
use session::{Event, Job, TranscriptTarget, branch, text};
use shell::Picker;
use tokio::sync::mpsc::UnboundedSender;
use workspace::{Action as Command, Page};

enum AfterDiscard {
    New(bool),
    Start(Box<Job>),
}

struct Desktop {
    tray: Option<background::TrayIcon>,
    updater: updates::Updater,
    runtime: tokio::runtime::Handle,
    hosts: hosts::Hosts,
    connections: connections::Connections,
    welcome: onboarding::Welcome,
    zots: zots::ZotsState,
    manage: manage_extras::ManageState,
    manage_page: Page,
    modes: Value,
    tools_request: bool,
    underlying_connections: Option<connections::Connections>,
    sidebar_visible: bool,
    picker: Option<Picker>,
    picker_return: Option<FocusHandle>,
    composer_bounds:
        std::rc::Rc<std::cell::RefCell<std::collections::HashMap<Picker, Bounds<Pixels>>>>,
    overlay_focus: FocusHandle,
    filter: Entity<InputState>,
    picker_scroll: ScrollHandle,
    selected_index: usize,
    agent_sessions: Vec<Value>,
    jobs: UnboundedSender<Job>,
    chats: Vec<Value>,
    models: Vec<Value>,
    downloads: Vec<Value>,
    download_action: bool,
    download_error: Option<String>,
    pending_browser: std::collections::HashMap<String, (Value, Value)>,
    followups: std::collections::HashMap<String, std::collections::VecDeque<(uuid::Uuid, String)>>,
    queue_client: Option<Box<session::QueueClient>>,
    matches: Option<(String, Vec<Value>)>,
    watching: bool,
    after_discard: Option<AfterDiscard>,
    sync_error: Option<String>,
    paused_queues: std::collections::HashSet<String>,
    reasoning: String,
    stats: String,
    chat: String,
    model: String,
    messages: Vec<Value>,
    leaf: Option<String>,
    details: std::collections::HashSet<String>,
    preference_scope: String,
    host: String,
    page: Page,
    loading_page: Option<Page>,
    panel: Value,
    notice: String,
    appearance: Value,
    new_title: Option<String>,
    fast_model: bool,
    naming: std::collections::HashMap<String, tokio::task::AbortHandle>,
    settings: settings::Form,
    editor: configure::Editor,
    build: configure::Build,
    fields: Fields,
    confirm_delete: bool,
    options: session::Options,
    decision: Option<tokio::sync::oneshot::Sender<bool>>,
    voice_live: bool,
    muted: bool,
    voice_text: String,
    voice_model: String,
    dictating: bool,
    media_cancel: Option<&'static str>,
    media_model: String,
    preview: Option<(String, std::sync::Arc<Image>)>,
    image_cache: std::collections::HashMap<String, std::sync::Arc<Image>>,
    image_loading: std::collections::HashSet<String>,
    residency: Value,
    dream_status: Value,
    dream_dismissed: bool,
    copied_id: Option<(String, std::time::Instant)>,
    chat_revision: u64,
    queued_in_flight: std::collections::HashMap<String, (uuid::Uuid, tokio::task::AbortHandle)>,
    polling: bool,
    busy: bool,
    streaming: bool,
    streaming_chat: String,
    status: String,
    reply: String,
    search: Entity<InputState>,
    repo: Entity<InputState>,
    file: Entity<InputState>,
    draft: Entity<TextareaState>,
    scroll: ScrollHandle,
}

impl Desktop {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        runtime: tokio::runtime::Handle,
        jobs: UnboundedSender<Job>,
        mut events: futures::channel::mpsc::UnboundedReceiver<Event>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search conversations"));
        cx.subscribe(&search, |v, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let q = input.read(cx).value().to_string();
                if q.is_empty() {
                    v.matches = None;
                } else {
                    v.start(Job::Search(q));
                }
            }
            cx.notify()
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
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .submit_on_enter(true)
                .placeholder("Message Brazier…")
        });
        cx.subscribe(&draft, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        draft.read(cx).focus_handle(cx).focus(window, cx);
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
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                if this
                    .update(cx, |view, cx| {
                        tick = tick.wrapping_add(1);
                        view.advance_queues();
                        let invites = view.showing_invitations();
                        if view.connections.invite.is_some()
                            || invites && view.connections.pending()
                        {
                            view.connections.expire();
                            cx.notify();
                        }
                        if view.busy || view.polling {
                            return;
                        }
                        use session::Poll;
                        let poll = match &view.page {
                            _ if invites && view.connections.pending() => Poll::Devices,
                            _ if view.picker == Some(Picker::Downloads) => Poll::Downloads,
                            Page::Chat
                                if !view.options.private
                                    && !view.chat.is_empty()
                                    && (view.watching || tick.is_multiple_of(5)) =>
                            {
                                Poll::Chat(view.chat.clone())
                            }
                            Page::Agent(id)
                                if tick.is_multiple_of(5)
                                    || view.panel["runs"].as_array().is_some_and(|runs| {
                                        runs.iter().any(session::active_run)
                                    }) =>
                            {
                                Poll::Agent(id.clone())
                            }
                            Page::Models | Page::Downloads
                                if tick.is_multiple_of(5)
                                    || view.downloads.iter().any(session::downloading) =>
                            {
                                Poll::Models
                            }
                            _ if view.downloads.iter().any(session::downloading) => Poll::Downloads,
                            _ => return,
                        };
                        view.polling = view.jobs.send(Job::Poll(poll)).is_ok();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let appearance = settings::appearance::load();
        let sidebar_visible = appearance["sidebar_visible"].as_bool().unwrap_or(true);
        let mut view = Self {
            tray: None,
            updater: updates::Updater::new(runtime.clone(), cx),
            runtime,
            hosts: hosts::Hosts::default(),
            connections: connections::Connections::new(window, cx),
            welcome: onboarding::Welcome::new(window, cx),
            zots: zots::ZotsState::new(window, cx),
            manage: manage_extras::ManageState::new(window, cx),
            manage_page: Page::Models,
            modes: Value::Null,
            tools_request: false,
            underlying_connections: None,
            jobs,
            chats: vec![],
            models: vec![],
            downloads: vec![],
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
            stats: String::new(),
            chat: String::new(),
            model: String::new(),
            messages: vec![],
            leaf: None,
            details: Default::default(),
            preference_scope: String::new(),
            host: "This computer".into(),
            page: Page::Chat,
            loading_page: None,
            panel: Value::Null,
            notice: String::new(),
            confirm_delete: false,
            options: Default::default(),
            decision: None,
            voice_live: false,
            muted: false,
            voice_text: String::new(),
            voice_model: String::new(),
            dictating: false,
            media_cancel: None,
            media_model: String::new(),
            preview: None,
            image_cache: Default::default(),
            image_loading: Default::default(),
            residency: Value::Null,
            dream_status: Value::Null,
            dream_dismissed: false,
            copied_id: None,
            appearance,
            new_title: None,
            fast_model: false,
            naming: Default::default(),
            settings: Default::default(),
            editor: Default::default(),
            build: configure::Build::new(window, cx),
            fields: Fields::new(window, cx),
            chat_revision: 0,
            queued_in_flight: Default::default(),
            queue_client: None,
            polling: false,
            busy: false,
            streaming: false,
            streaming_chat: String::new(),
            status: String::new(),
            reply: String::new(),
            search,
            repo: cx.new(|cx| InputState::new(window, cx).placeholder("Hugging Face owner/repo")),
            file: cx.new(|cx| InputState::new(window, cx).placeholder("Filename.gguf")),
            sidebar_visible,
            picker: None,
            picker_return: None,
            composer_bounds: Default::default(),
            overlay_focus: cx.focus_handle(),
            filter,
            selected_index: 0,
            picker_scroll: ScrollHandle::new(),
            agent_sessions: vec![],
            draft,
            scroll: ScrollHandle::new(),
        };
        view.start(Job::Refresh);
        view
    }

    fn preferences(&self) -> std::path::PathBuf {
        brazier_protocol::desktop::default_data_dir()
            .join(format!("gpui-{}.json", self.preference_scope))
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
                &serde_json::json!({"model":self.model,"tools":self.options.tools}),
            )?;
            file.persist(&path)?;
            Ok(())
        };
        if let Err(e) = save() {
            self.status = format!("Could not save preferences · {e}");
        }
    }
    fn reset_chat(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.picker_return = None;
        self.chat_revision = self.chat_revision.wrapping_add(1);
        self.chat.clear();
        self.messages.clear();
        self.reply.clear();
        self.details.clear();
        self.leaf = None;
        self.reasoning.clear();
        self.stats.clear();
        self.watching = false;
        self.preview = None;
        self.status.clear();
        self.notice.clear();
        self.after_discard = None;
        self.sync_error = None;
        self.options.private = private;
        self.options.files.clear();
        self.options.restored.clear();
        self.draft.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder("Message Brazier…", window, cx)
        });
        self.fields.clear_title(window, cx);
        self.page = Page::Chat;
    }
    fn streaming_here(&self) -> bool {
        self.streaming && self.page == Page::Chat && self.chat == self.streaming_chat
    }

    fn start(&mut self, job: Job) {
        if matches!(&job,Job::Work(Command::Visit(page)) if !page.available_in_build())
            || (!cfg!(voice_enabled) && matches!(job, Job::Work(Command::Live(..))))
        {
            return;
        }
        if self.busy {
            return;
        }
        if matches!(job, Job::Send { .. } | Job::Regenerate { .. }) {
            if self.streaming {
                return;
            }
            let chat_id = match &job {
                Job::Send { chat, .. } | Job::Regenerate { chat, .. } => chat.clone(),
                _ => String::new(),
            };
            self.picker = None;
            self.confirm_delete = false;
            self.sync_error = None;
            self.notice.clear();
            self.stats.clear();
            self.reasoning.clear();
            self.reply.clear();
            self.status = "Sending…".into();
            self.streaming = self.jobs.send(job).is_ok();
            if self.streaming {
                self.streaming_chat = chat_id;
            } else {
                self.status = "Session ended. Restart Brazier.".into();
            }
            return;
        }
        if self.picker == Some(Picker::Downloads)
            && matches!(
                job,
                Job::Work(Command::Download(..) | Command::Transfer(..) | Command::CancelBuild(_))
            )
        {
            self.download_error = None;
            self.busy = self.jobs.send(job).is_ok();
            self.download_action = self.busy;
            if !self.busy {
                self.download_error = Some("Session ended. Restart Brazier.".into());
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
        if !sheet || (switching && self.options.private) {
            self.picker = None;
        }
        if (!sheet || switching)
            && self.options.private
            && !matches!(
                job,
                Job::Send { .. }
                    | Job::Regenerate { .. }
                    | Job::Refresh
                    | Job::Work(Command::Dictate(_))
            )
        {
            self.after_discard = Some(AfterDiscard::Start(Box::new(job)));
            return;
        }
        if matches!(
            job,
            Job::Send { .. } | Job::Regenerate { .. } | Job::Open(_)
        ) {
            self.stats.clear();
            self.reasoning.clear();
            self.reply.clear();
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
            self.busy = self.jobs.send(job).is_ok();
            if !self.busy {
                self.hosts.switching = false;
                self.status.clear();
                self.connections.error = Some("Session ended. Restart Brazier.".into());
            }
            return;
        }
        self.confirm_delete = false;
        self.sync_error = None;
        self.notice.clear();
        self.preview = None;
        if matches!(job, Job::Work(Command::Visit(Page::Customization))) {
            self.status.clear();
            self.page = Page::Customization;
            self.panel = Value::Null;
            self.settings = Default::default();
            return;
        }
        if matches!(job, Job::Work(Command::Visit(Page::Updates))) {
            if self.page == Page::Updates {
                self.updater.check();
            }
            #[cfg(not(sparkle))]
            self.updater.check_if_idle();
            self.page = Page::Updates;
            self.sidebar_visible = true;
            self.status.clear();
            self.panel = Value::Null;
            return;
        }
        if matches!(job, Job::Work(Command::Visit(Page::Host))) {
            self.status.clear();
            self.page = Page::Host;
            self.panel = Value::Null;
            return;
        }
        // Keep the loaded page and its form together until the new panel arrives.
        if let Job::Work(Command::Visit(page)) = &job
            && *page != self.page
        {
            self.loading_page = Some(page.clone());
        }
        self.status = match job {
            Job::Connect(_) | Job::Work(Command::Reconnect(_) | Command::Claim(..)) => {
                "Connecting…"
            }
            Job::Send { .. } | Job::Regenerate { .. } => "Sending…",
            Job::Work(Command::Desktop(..)) => {
                self.page = Page::Control;
                self.panel = Value::Null;
                "Starting safety indicator and Escape shortcut…"
            }
            Job::Work(Command::Live(..)) => {
                self.voice_live = true;
                self.muted = false;
                self.voice_text.clear();
                "Starting voice…"
            }
            Job::Work(Command::Dictate(_)) => {
                self.dictating = true;
                "Opening microphone…"
            }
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
        self.busy = self.jobs.send(job).is_ok();
        if !self.busy {
            self.loading_page = None;
            self.status = "Session ended. Restart Brazier.".into()
        }
    }

    fn receive(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Downloads(downloads) => self.downloads = downloads,
            Event::Devices(data) => {
                if self.showing_invitations() {
                    self.connections.update_devices(data);
                }
            }
            Event::Invitation(invite, qr) => {
                self.connections.copied = false;
                self.connections.invite = Some((invite, qr));
            }
            Event::Forgotten(id) => {
                self.connections.clear_edit(&id, window, cx);
                self.hosts.saved.retain(|p| p.id != id);
                self.connections.confirm = None;
            }
            Event::Polled(error) => {
                self.polling = false;
                if !self.busy {
                    self.sync_error = error;
                }
            }
            Event::Removed(id) => {
                self.chats.retain(|c| c["id"] != id);
                self.matches = None;
                if self.chat == id {
                    self.reset_chat(false, window, cx);
                    self.notice = "This conversation was deleted on the host.".into()
                }
            }
            Event::ApiKey(client, key) => {
                if self.page == Page::Preferences(settings::Section::Server) {
                    if let Some(clients) = self.panel["clients"].as_array_mut() {
                        clients.push(client);
                    }
                    self.settings.issued_key = Some(key);
                }
            }
            Event::Created(id, title) => {
                self.new_title = Some(title);
                self.fast_model = false;
                if self.streaming && self.streaming_chat.is_empty() {
                    self.streaming_chat = id.clone();
                }
                if self.page == Page::Chat && self.chat.is_empty() {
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
            Event::Watching(active) => {
                self.watching = active;
                if active {
                    self.leaf = None;
                }
            }
            Event::BrowserResolved(id) => {
                self.pending_browser.remove(&id);
            }
            Event::AgentSnapshot(id, data) => {
                if !self.busy && self.page == Page::Agent(id) {
                    self.panel = data;
                }
            }
            Event::Snapshot(id, messages, active) => {
                if id == self.chat && !self.options.private {
                    if self.messages != messages {
                        self.messages = messages;
                        if self.leaf.as_ref().is_some_and(|id| {
                            !id.is_empty() && !self.messages.iter().any(|m| m["id"] == *id)
                        }) {
                            self.leaf = None
                        }
                        self.reply.clear();
                        self.reasoning.clear();
                        if self.watching && !active {
                            self.status.clear();
                            self.scroll.scroll_to_bottom();
                        }
                    }
                    self.watching = active;
                }
            }
            Event::Matches(q, items) => self.matches = Some((q, items)),
            Event::Reasoning(t) => self.reasoning.push_str(&t),
            Event::Stats(v) => {
                self.fast_model = session::fast_model(&v);
                self.stats = format!(
                    "{} prompt tokens · {} generated · {} ms",
                    v["prompt_tokens"], v["completion_tokens"], v["decode_duration_ms"]
                )
            }
            Event::AgentCreated(id) => {
                self.page = Page::Agent(id);
                self.panel = serde_json::json!({"data":[],"runs":[]});
            }
            Event::AgentSent(prompt, run) => {
                if let Some(runs) = self.panel["runs"].as_array_mut() {
                    runs.push(run);
                }
                self.fields.agent.update(cx, |s, cx| {
                    if s.value().trim() == prompt {
                        s.set_value("", window, cx)
                    }
                });
            }
            Event::DesktopReview(data, image, decision) => {
                self.status = "Review the exact desktop input. Escape stops the session.".into();
                self.decision = Some(decision);
                self.panel = data;
                self.preview = Some(("desktop".into(), image));
            }
            Event::VoiceText(t) => {
                self.voice_text.push_str(&t);
                if self.voice_text.len() > 20000 {
                    let cut = self.voice_text.ceil_char_boundary(4000);
                    self.voice_text.drain(..cut);
                }
            }
            Event::Preview(hash, image) => self.preview = Some((hash, image)),
            Event::Transcript(t, TranscriptTarget::Agent) => {
                self.fields.agent.update(cx, |s, cx| {
                    s.set_value(format!("{} {}", s.value(), t).trim().to_owned(), window, cx)
                });
            }
            Event::Transcript(t, target) => {
                self.draft.update(cx, |s, cx| {
                    s.set_value(format!("{} {}", s.value(), t).trim().to_owned(), window, cx)
                });
                if let TranscriptTarget::Attachment(file) = target {
                    self.options.files.retain(|p| p != &file);
                }
            }
            Event::Host(host, profile) => {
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
                self.streaming_chat.clear();
                self.reset_chat(false, window, cx);
                self.host = host;
                self.hosts.current = profile;
                self.underlying_connections = None;
                self.hosts.error = None;
                self.connections = connections::Connections::new(window, cx);
                self.draft.read(cx).focus_handle(cx).focus(window, cx);
                self.agent_sessions.clear();
                let tools = std::mem::take(&mut self.options.tools);
                self.options = session::Options {
                    tools,
                    ..Default::default()
                };
                self.settings = Default::default();
                self.editor = Default::default();
                self.build = configure::Build::new(window, cx);
                self.fields = Fields::new(window, cx);
                self.media_model.clear();
                self.voice_model.clear();
                self.voice_text.clear();
                self.draft.update(cx, |s, cx| s.set_value("", window, cx));
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
                self.repo.update(cx, |s, cx| s.set_value("", window, cx));
                self.file.update(cx, |s, cx| s.set_value("", window, cx));
                self.panel = Value::Null;
                self.receive(Event::Thread(String::new(), vec![]), window, cx);
            }
            Event::Panel(page, mut data, notice) => {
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
                if page == Page::Modes {
                    self.set_modes(data.clone(), cx);
                }
                if page == Page::Tools && self.tools_request {
                    if self.picker == Some(Picker::Tools) {
                        self.panel = data;
                    }
                    return;
                }
                if let Page::Steps(id) = &page {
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
                }
                if page == Page::Memories {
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
                    self.editor = configure::Editor::open(id, &data, window, cx);
                }
                if matches!(page, Page::Agents | Page::Agent(_)) && self.page != page {
                    self.fields
                        .agent
                        .update(cx, |s, cx| s.set_value("", window, cx));
                }
                if let Page::Preferences(section) = page {
                    let tab = if self.page == page {
                        self.settings.tab
                    } else {
                        0
                    };
                    self.settings = settings::Form::open(section, &data, window, cx);
                    self.settings.tab = tab;
                    if section == settings::Section::Chat && !notice.is_empty() {
                        self.model = text(&data["default_chat_model"]);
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
                    if data["default_runtime_id"].is_string() {
                        self.fields.agent_settings.powerful =
                            data["default_runtime_id"] == "powerful";
                    }
                    self.agent_sessions = data
                        .get_mut("data")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .unwrap_or_default();
                }
                self.loading_page = None;
                let auto_select_zot = if page == Page::Zots {
                    let existing = self.zots.selected_id.as_deref();
                    let still_valid = existing.is_some_and(|id| {
                        data["agents"]
                            .as_array()
                            .is_some_and(|list| list.iter().any(|a| a["id"] == id))
                    });
                    if still_valid {
                        None
                    } else {
                        data["agents"]
                            .as_array()
                            .and_then(|list| list.iter().find(|a| a["status"] != "retired"))
                            .and_then(|a| a["id"].as_str())
                            .map(str::to_owned)
                    }
                } else {
                    None
                };
                self.page = page;
                if self.page == Page::Generate
                    && let Some(items) = data["data"].as_array()
                {
                    for item in items.iter().take(12) {
                        let blob = &item["blob"];
                        if matches!(
                            blob["mime_type"].as_str(),
                            Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")
                        ) {
                            self.ensure_inline_image(blob, cx);
                        }
                    }
                }
                self.panel = data;
                self.notice = notice;
                if let Some(id) = auto_select_zot {
                    self.select_zot(id, window, cx);
                }
            }
            Event::Library(chats, models, downloads, modes, scope, client) => {
                if modes.is_object() || scope != self.preference_scope {
                    self.set_modes(modes, cx);
                }
                let default_chat = client.default_chat.clone();
                self.queue_client = Some(client);
                if self.preference_scope != scope {
                    self.preference_scope = scope;
                    let prefs: Value = std::fs::File::open(self.preferences())
                        .ok()
                        .and_then(|f| serde_json::from_reader(f).ok())
                        .unwrap_or_default();
                    self.model = text(&prefs["model"]);
                    self.options.tools =
                        serde_json::from_value(prefs["tools"].clone()).unwrap_or_default();
                }
                self.matches = None;
                self.chats = chats
                    .into_iter()
                    .filter(|c| c["agent_session_id"].is_null())
                    .collect();
                if !self.chat.is_empty()
                    && !self.chats.iter().any(|c| c["id"] == self.chat)
                    && !self.options.private
                {
                    self.reset_chat(false, window, cx);
                }
                self.models = models;
                self.downloads = downloads;
                if !self.welcome.initialized {
                    self.welcome.initialized = true;
                    if onboarding::Welcome::should_auto_open(&self.appearance, &self.models) {
                        self.open_welcome(window, cx);
                    }
                }
                self.refresh_residency(cx);
                self.load_library_extras(cx);
                if !self
                    .models
                    .iter()
                    .any(|m| m["id"] == self.model && chat_model(m))
                {
                    self.model = self
                        .models
                        .iter()
                        .filter(|m| chat_model(m))
                        .min_by_key(|m| m["id"] != default_chat)
                        .map(|m| text(&m["id"]))
                        .unwrap_or_default();
                }
            }
            Event::Thread(id, messages) => {
                if self.streaming
                    && id == self.streaming_chat
                    && (self.page != Page::Chat || (!self.chat.is_empty() && self.chat != id))
                {
                    return;
                }
                if self.chat != id {
                    self.search.update(cx, |s, cx| s.set_value("", window, cx));
                    self.matches = None;
                    self.reset_chat(false, window, cx);
                }
                if self.options.private {
                    for msg in messages {
                        if !self.messages.iter().any(|m| m["id"] == msg["id"]) {
                            self.messages.push(msg);
                        }
                    }
                } else {
                    self.messages = messages;
                }
                let blobs: Vec<Value> = self
                    .messages
                    .iter()
                    .filter_map(|m| m["content"].as_array())
                    .flatten()
                    .filter_map(|p| {
                        let b = &p["brazier_blob"];
                        matches!(
                            b["mime_type"].as_str(),
                            Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")
                        )
                        .then(|| b.clone())
                    })
                    .collect();
                for blob in blobs {
                    self.ensure_inline_image(&blob, cx);
                }
                self.reasoning.clear();
                self.chat = id;
                self.draft.update(cx, |s, cx| {
                    s.set_placeholder(
                        if self.messages.is_empty() {
                            "Message Brazier…"
                        } else {
                            "Continue this branch…"
                        },
                        window,
                        cx,
                    )
                });
                self.reply.clear();
                self.leaf = None;
                self.page = Page::Chat;
                self.scroll.scroll_to_bottom();
            }
            Event::Saved(prompt) => {
                self.options.files.clear();
                self.options.restored.clear();
                if self.draft.read(cx).value().trim() == prompt {
                    self.draft
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
            }
            Event::Status(msg) => self.status = msg,
            Event::Delta(delta) => {
                let stick = self.is_near_bottom();
                self.reply.push_str(&delta);
                self.status.clear();
                if stick {
                    self.scroll.scroll_to_bottom();
                }
            }
            Event::Ready => {
                self.streaming = true;
                self.status = "Generating…".into()
            }
            Event::StreamFinished(chat_id, result) => {
                if let Some(expected) = self.new_title.take()
                    && result.is_ok()
                    && self.streaming
                    && !self.options.private
                    && self.appearance["titles"] != "never"
                    && (self.appearance["titles"] != "fast" || self.fast_model)
                    && let Some(client) = &self.queue_client
                    && self.chat == chat_id
                    && let [user, answer] = self.messages.as_slice()
                    && user["role"] == "user"
                    && answer["role"] == "assistant"
                    && !text(&answer["content"]).trim().is_empty()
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
                self.streaming_chat.clear();
                self.reply.clear();
                self.reasoning.clear();
                self.status = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
            }
            Event::Finished(result) => {
                self.loading_page = None;
                self.busy = false;
                if std::mem::take(&mut self.tools_request)
                    && result.is_err()
                    && self.picker == Some(Picker::Tools)
                {
                    self.dismiss_picker(window, cx);
                }
                if std::mem::take(&mut self.download_action) {
                    self.download_error = result.err().map(|e| format!("{e:#}"));
                    if self.picker != Some(Picker::Downloads)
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
                self.dictating = false;
                self.media_cancel = None;
                self.status = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
                let switching = std::mem::take(&mut self.hosts.switching);
                if self.picker == Some(Picker::Connections) && !self.status.is_empty() {
                    self.connections.error = Some(std::mem::take(&mut self.status));
                } else if switching && self.picker == Some(Picker::Hosts) && !self.status.is_empty()
                {
                    self.hosts.error = Some(std::mem::take(&mut self.status));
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
                        if let Some(queue) = self.followups.get_mut(&id) {
                            queue.retain(|(token, _)| *token != run);
                        }
                        if self.page == Page::Agent(id.clone())
                            && let Some(runs) = self.panel["runs"].as_array_mut()
                            && !runs.iter().any(|r| r["id"] == record["id"])
                        {
                            runs.push(record);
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
        let Some(client) = &self.queue_client else {
            return;
        };
        for (session, queue) in &self.followups {
            if self.queued_in_flight.contains_key(session) || self.paused_queues.contains(session) {
                continue;
            }
            if let Some((id, prompt)) = queue.front() {
                let task = client.advance(session.clone(), *id, prompt.clone());
                self.queued_in_flight.insert(session.clone(), (*id, task));
            }
        }
    }

    fn stop_response(&mut self) {
        if self.streaming {
            let _ = self.jobs.send(Job::Stop);
            self.streaming = false;
            self.status = "Stopping…".into();
        } else if self.watching && self.page == Page::Chat {
            self.start(Job::Cancel(self.chat.clone()));
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.watching || self.page != Page::Chat || self.after_discard.is_some() {
            return;
        }
        if self.model.is_empty() {
            self.show_picker(Picker::Models, window, cx);
            return;
        }
        let prompt = self.draft.read(cx).value().trim().to_owned();
        if self.try_run_slash_command(&prompt, window, cx) {
            return;
        }
        if prompt.is_empty() && self.options.files.is_empty() && self.options.restored.is_empty() {
            return;
        }
        self.start(Job::Send {
            chat: self.chat.clone(),
            model: self.model.clone(),
            prompt,
            options: self.options.clone(),
            branching: self.leaf.is_some(),
            history: branch(&self.messages, self.leaf.as_deref()),
        });
        cx.notify();
    }

    fn models(&self, cx: &Context<Self>) -> impl IntoElement {
        let downloads = self.page == Page::Downloads;
        let mut panel = column()
            .max_w(px(820.))
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .child(
                row()
                    .justify_between()
                    .child(panel_title(self.page.panel_icon(), self.page.label(), cx))
                    .child(
                        icon_button("refresh", Glyph::RefreshCw, "Refresh").on_click(cx.listener(
                            |v, _, _, cx| {
                                v.start(Job::Refresh);
                                cx.notify()
                            },
                        )),
                    ),
            );
        if !downloads {
            let filter_q = self.manage.model_filter.read(cx).value().to_lowercase();
            let loaded_id = text(&self.residency["model_id"]);
            let total_bytes: u64 = self
                .models
                .iter()
                .filter_map(|m| m["size_bytes"].as_u64().or_else(|| m["bytes"].as_u64()))
                .sum();
            let total_gb = total_bytes as f64 / 1e9;
            let mut filtered: Vec<(usize, &Value)> = self
                .models
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    filter_q.is_empty()
                        || text(&m["id"]).to_lowercase().contains(&filter_q)
                        || model_name(&text(&m["id"]))
                            .to_lowercase()
                            .contains(&filter_q)
                })
                .collect();
            match self.manage.model_sort {
                manage_extras::ModelSort::Name => filtered.sort_by(|(_, a), (_, b)| {
                    model_name(&text(&a["id"]))
                        .to_lowercase()
                        .cmp(&model_name(&text(&b["id"])).to_lowercase())
                }),
                manage_extras::ModelSort::Largest => filtered.sort_by(|(_, a), (_, b)| {
                    let sa = a["size_bytes"]
                        .as_u64()
                        .or_else(|| a["bytes"].as_u64())
                        .unwrap_or(0);
                    let sb = b["size_bytes"]
                        .as_u64()
                        .or_else(|| b["bytes"].as_u64())
                        .unwrap_or(0);
                    sb.cmp(&sa)
                }),
                manage_extras::ModelSort::Smallest => filtered.sort_by(|(_, a), (_, b)| {
                    let sa = a["size_bytes"]
                        .as_u64()
                        .or_else(|| a["bytes"].as_u64())
                        .unwrap_or(0);
                    let sb = b["size_bytes"]
                        .as_u64()
                        .or_else(|| b["bytes"].as_u64())
                        .unwrap_or(0);
                    sa.cmp(&sb)
                }),
            }
            let mut library = section_card(cx)
                .child(
                    row()
                        .gap_2()
                        .child(
                            column()
                                .flex_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("Installed models ({})", self.models.len())),
                                )
                                .when(total_bytes > 0, |d| {
                                    d.child(caption(format!("{total_gb:.1} GB on disk"), cx))
                                }),
                        )
                        .when(!self.model.is_empty(), |d| {
                            d.child(task(
                                "load",
                                "Load selected",
                                Command::Load(self.model.clone()),
                                cx,
                            ))
                        })
                        .child(task("unload", "Unload", Command::Unload, cx)),
                )
                .child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.manage.model_filter).small()),
                        )
                        .child(
                            control(
                                "sort-name",
                                "Name",
                                self.manage.model_sort == manage_extras::ModelSort::Name,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.model_sort = manage_extras::ModelSort::Name;
                                cx.notify();
                            })),
                        )
                        .child(
                            control(
                                "sort-largest",
                                "Largest",
                                self.manage.model_sort == manage_extras::ModelSort::Largest,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.model_sort = manage_extras::ModelSort::Largest;
                                cx.notify();
                            })),
                        )
                        .child(
                            control(
                                "sort-smallest",
                                "Smallest",
                                self.manage.model_sort == manage_extras::ModelSort::Smallest,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.model_sort = manage_extras::ModelSort::Smallest;
                                cx.notify();
                            })),
                        ),
                );
            if let Some(err) = &self.manage.error {
                library = library.child(notice(err, cx));
            }
            if self.models.is_empty() {
                library = library
                    .child("No installed models. Discover a model or connect to a host.")
                    .child(task(
                        "discover",
                        "Discover models",
                        Command::Visit(Page::Discover),
                        cx,
                    ));
            }
            for (i, m) in filtered {
                let id = text(&m["id"]);
                let active = id == self.model;
                let is_loaded = !loaded_id.is_empty() && loaded_id == id;
                let name = model_name(&id);
                let size_bytes = m["size_bytes"].as_u64().or_else(|| m["bytes"].as_u64());
                let sub = match size_bytes {
                    Some(b) if b > 0 => format!("{} · {:.1} GB", id, b as f64 / 1e9),
                    _ => id.clone(),
                };
                let label = column()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if active {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().foreground
                                    })
                                    .child(name),
                            )
                            .when(is_loaded, |r| {
                                r.child(
                                    caption("Loaded", cx)
                                        .rounded(px(4.))
                                        .bg(rgb(0x4ade80).opacity(0.18))
                                        .text_color(rgb(0x4ade80))
                                        .px_2()
                                        .py(px(1.)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .text_size(px(11.))
                            .child(sub),
                    );
                let mut line = row()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Icon::new(if active {
                            Glyph::CircleCheck
                        } else {
                            Glyph::Box
                        })
                        .small()
                        .text_color(if active {
                            cx.theme().primary
                        } else {
                            cx.theme().muted_foreground
                        }),
                    );
                let click_id = id.clone();
                line = if chat_model(m) {
                    line.child(
                        Button::new(("model", i))
                            .ghost()
                            .cursor_pointer()
                            .px_1()
                            .h(px(42.))
                            .flex_1()
                            .min_w_0()
                            .accessibility_label(id.clone())
                            .tooltip(id.clone())
                            .child(label)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if !v.busy {
                                    v.model = click_id.clone();
                                    v.remember();
                                    v.page = Page::Chat;
                                    cx.notify()
                                }
                            })),
                    )
                } else {
                    line.child(label)
                };
                let deleting = self.manage.deleting_model.as_deref() == Some(id.as_str());
                let del_id = id.clone();
                let del_btn = if deleting {
                    control(("confirm-del-model", i), "Confirm delete", true, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.delete_model_from_disk(del_id.clone(), cx);
                        }),
                    )
                } else {
                    icon_button(("del-model", i), Glyph::Trash, "Delete model from disk")
                        .ghost()
                        .size(px(26.))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.manage.deleting_model = Some(del_id.clone());
                            cx.notify();
                        }))
                };
                library = library.child(
                    line.child(task(
                        ("configure", i),
                        "Configure",
                        Command::Visit(Page::Profile(id)),
                        cx,
                    ))
                    .child(del_btn),
                );
            }
            panel = panel.child(library).child(self.adapters_card(cx));
        } else {
            panel = panel.child(self.download_content(cx));
        }
        column()
            .id(self.page.label())
            .items_center()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_6()
            .child(panel)
    }

    fn download_content(&self, cx: &Context<Self>) -> Div {
        let mut queue = section_card(cx).child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Download Queue"),
        );
        if self.downloads.is_empty() {
            queue = queue.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("No downloads"),
            );
        }
        for (i, job) in self.downloads.iter().enumerate() {
            let dl_bytes = job["bytes_downloaded"].as_u64().unwrap_or_default();
            let total_bytes = job["total_bytes"]
                .as_u64()
                .or_else(|| job["bytes_total"].as_u64())
                .unwrap_or_default();
            let mb = dl_bytes / 1_000_000;
            let total_mb = total_bytes / 1_000_000;
            let frac = if total_bytes > 0 {
                (dl_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let status_str = text(&job["status"]);
            let completed = status_str == "completed";
            let model_id = text(&job["model_id"]);
            let detail = job["error"]
                .as_str()
                .or(job["message"].as_str())
                .unwrap_or_default();
            let progress_text = if total_bytes > 0 {
                format!(
                    "{status_str} · {mb} / {total_mb} MB ({:.0}%)  {detail}",
                    frac * 100.0
                )
            } else {
                format!("{status_str} · {mb} MB  {detail}")
            };
            queue = queue.child(
                column()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_2()
                            .child(
                                column()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div().truncate().child(text(
                                            job.get("label")
                                                .filter(|v| v.is_string())
                                                .unwrap_or(&job["filename"]),
                                        )),
                                    )
                                    .child(caption(progress_text, cx)),
                            )
                            .when(completed && !model_id.is_empty(), |r| {
                                let use_id = model_id.clone();
                                r.child(control(("use-dl", i), "Use model", true, cx).on_click(
                                    cx.listener(move |v, _, _, cx| {
                                        v.model = use_id.clone();
                                        v.remember();
                                        v.picker = None;
                                        v.page = Page::Chat;
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(self.transfer(i, job, cx)),
                    )
                    .when(total_bytes > 0 && !completed, |d| {
                        d.child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(cx.theme().secondary)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(cx.theme().primary),
                                ),
                        )
                    }),
            );
        }
        column()
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .child(queue)
            .child(
                section_card(cx)
                    .child(heading("Download from Hugging Face"))
                    .child(Input::new(&self.repo))
                    .child(Input::new(&self.file))
                    .child(
                        row().child(control("download", "Queue download", true, cx).on_click(
                            cx.listener(|view, _, _, cx| {
                                if view.busy {
                                    return;
                                }
                                let repo = view.repo.read(cx).value().trim().to_owned();
                                let file = view.file.read(cx).value().trim().to_owned();
                                if repo.contains('/') && file.to_lowercase().ends_with(".gguf") {
                                    view.start(Job::Work(Command::Download(repo, file)))
                                } else {
                                    let error =
                                        "Enter an owner/repo and a .gguf filename.".to_owned();
                                    if view.picker == Some(Picker::Downloads) {
                                        view.download_error = Some(error);
                                    } else {
                                        view.status = error;
                                    }
                                }
                                cx.notify()
                            }),
                        )),
                    ),
            )
    }

    fn conversation(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let mut thread = column()
            .id("thread")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .items_center()
            .gap(px(26.))
            .px(px(28.))
            .py(px(22.));
        if self.messages.is_empty() && !self.busy && self.reply.is_empty() {
            let private = self.options.private;
            thread = thread.child(
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(14.))
                    .child(tile(private, cx))
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(29.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if private {
                                "Incognito chat"
                            } else {
                                "What’s on your mind?"
                            }),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().secondary_foreground.opacity(0.8))
                            .child(if private {
                                "This conversation won’t appear in your history."
                            } else if cfg!(target_os = "macos") {
                                "Chat with your models on this Mac or a connected host."
                            } else {
                                "Chat with your models on this computer or a connected host."
                            }),
                    )
                    .when(self.model.is_empty(), |d| {
                        d.child(
                            task(
                                "setup",
                                "Set Up a Model…",
                                Command::Visit(Page::Recommendations),
                                cx,
                            )
                            .primary()
                            .self_center()
                            .mt_1()
                            .text_color(cx.theme().primary_foreground)
                            .bg(cx.theme().primary),
                        )
                    }),
            );
        }
        let rows = chat_extras::structured_display(branch(&self.messages, self.leaf.as_deref()));
        for (i, (m, trace)) in rows.into_iter().enumerate() {
            let body = text(&m["content"]);
            let mut media = column().gap_1();
            if let Some(parts) = m["content"].as_array() {
                for (j, part) in parts.iter().enumerate() {
                    let blob = &part["brazier_blob"];
                    let mime = blob["mime_type"].as_str();
                    if !matches!(
                        mime,
                        Some(
                            "image/png"
                                | "image/jpeg"
                                | "image/webp"
                                | "image/gif"
                                | "video/mp4"
                                | "video/webm"
                        )
                    ) {
                        continue;
                    }
                    let index = (i as u64) << 32 | j as u64;
                    let hash = text(&blob["sha256"]);
                    if let Some(image) = self.image_cache.get(&hash) {
                        media = media.child(
                            img(image.clone())
                                .id(("inline-media", index))
                                .max_w(px(440.))
                                .max_h(px(320.))
                                .rounded(px(8.))
                                .object_fit(ObjectFit::Contain),
                        );
                    } else {
                        media = media.child(task(
                            ("show-media", index),
                            format!("Preview {}", blob["name"].as_str().unwrap_or("media")),
                            Command::Preview(blob.clone()),
                            cx,
                        ));
                        if let Some((phash, image)) = &self.preview
                            && blob["sha256"] == *phash
                        {
                            media = media.child(
                                img(image.clone())
                                    .id(("media", index))
                                    .w_full()
                                    .h(px(320.))
                                    .object_fit(ObjectFit::Contain),
                            );
                        }
                    }
                }
            }
            let user = m["role"] == "user";
            let id = text(&m["id"]);
            let label = if user { "You" } else { "Brazier" };
            let copy = body.clone();
            let copy_id = id.clone();
            let copied = self.copied_id.as_ref().is_some_and(|(cid, at)| {
                cid == &id && at.elapsed() < std::time::Duration::from_millis(1500)
            });
            let show = self.details.contains(&id);
            let details_id = id.clone();
            let mut header = row()
                .gap_1()
                .h(px(26.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.))
                        .child(label),
                )
                .child(
                    div()
                        .ml_1()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .when(!user, |d| d.child(text(&m["model"]))),
                )
                .when(!trace.is_empty(), |d| {
                    d.child(control(("details", i), trace.summary(), show, cx).on_click(
                        cx.listener(move |view, _, _, cx| {
                            if !view.details.remove(&details_id) {
                                view.details.insert(details_id.clone());
                            }
                            cx.notify()
                        }),
                    ))
                })
                .child(
                    icon_button(("fork", i), Glyph::GitBranch, "Branch here")
                        .ghost()
                        .size(px(22.))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view.busy {
                                view.leaf = Some(id.clone());
                                cx.notify()
                            }
                        })),
                )
                .child(
                    icon_button(
                        ("copy", i),
                        if copied { Glyph::Check } else { Glyph::Copy },
                        if copied { "Copied" } else { "Copy" },
                    )
                    .ghost()
                    .size(px(22.))
                    .text_color(if copied {
                        cx.theme().primary
                    } else {
                        cx.theme().muted_foreground
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        v.copied_id = Some((copy_id.clone(), std::time::Instant::now()));
                        cx.notify();
                    })),
                );
            if !user && !self.busy && !self.watching && !self.streaming && !self.model.is_empty() {
                let parent_turn = text(&m["parent_id"]);
                if !parent_turn.is_empty() {
                    header = header.child(
                        icon_button(("retry-asst", i), Glyph::RotateCw, "Regenerate")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.leaf = Some(parent_turn.clone());
                                v.start(Job::Regenerate {
                                    chat: v.chat.clone(),
                                    model: v.model.clone(),
                                    history: branch(&v.messages, Some(&parent_turn)),
                                    options: v.options.clone(),
                                });
                                cx.notify()
                            })),
                    );
                }
            }
            if user && !self.busy && !self.watching {
                let turn = text(&m["id"]);
                {
                    let (original, restored) = session::edit_content(&m["content"]);
                    let parent = text(&m["parent_id"]);
                    header = header.child(
                        icon_button(("edit", i), Glyph::Pencil, "Edit")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                if !v.draft.read(cx).value().is_empty()
                                    || !v.options.files.is_empty()
                                    || !v.options.restored.is_empty()
                                {
                                    v.status =
                                        "Clear your draft and attachments before editing.".into();
                                } else {
                                    // An empty parent selects a new root in the same conversation.
                                    v.options.restored = restored.clone();
                                    v.leaf = Some(parent.clone());
                                    v.draft.update(cx, |s, cx| {
                                        s.set_value(original.clone(), window, cx)
                                    });
                                    v.draft.read(cx).focus_handle(cx).focus(window, cx);
                                    v.status.clear();
                                }
                                cx.notify()
                            })),
                    );
                }
                if !self.model.is_empty() {
                    header = header.child(
                        icon_button(("retry", i), Glyph::RotateCw, "Regenerate")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.leaf = Some(turn.clone());
                                v.start(Job::Regenerate {
                                    chat: v.chat.clone(),
                                    model: v.model.clone(),
                                    history: branch(&v.messages, Some(&turn)),
                                    options: v.options.clone(),
                                });
                                cx.notify()
                            })),
                    );
                }
            }
            let siblings: Vec<_> = self
                .messages
                .iter()
                .filter(|other| {
                    other["parent_id"] == m["parent_id"]
                        && other["role"] == m["role"]
                        && other["status"] != "superseded"
                })
                .collect();
            if siblings.len() > 1
                && let Some(idx) = siblings.iter().position(|other| other["id"] == m["id"])
            {
                let step = |id: &'static str, glyph, label, target: Option<usize>| {
                    let next = target.and_then(|n| siblings.get(n)).map(|m| text(&m["id"]));
                    icon_button((id, i), glyph, label)
                        .ghost()
                        .size(px(22.))
                        .disabled(self.busy || self.watching || next.is_none())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(next) = &next {
                                v.leaf = Some(session::descendant(&v.messages, next));
                                cx.notify()
                            }
                        }))
                };
                header = header
                    .child(step(
                        "previous",
                        Glyph::ChevronLeft,
                        "Previous branch",
                        idx.checked_sub(1),
                    ))
                    .child(caption(format!("{} / {}", idx + 1, siblings.len()), cx))
                    .child(step(
                        "next",
                        Glyph::ChevronRight,
                        "Next branch",
                        Some(idx + 1),
                    ));
            }
            thread = thread.child(
                row()
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .items_start()
                    .gap_3()
                    .child(avatar(user, cx))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(header)
                            .child(media)
                            .when(show, |d| d.child(chat_extras::render_trace(&trace, cx)))
                            .when_else(
                                user,
                                |d| d.child(markdown(("user-msg", i), &body)),
                                |d| d.child(markdown(("message", i), &body)),
                            ),
                    ),
            );
        }
        if self.streaming_here() && (!self.reasoning.is_empty() || !self.reply.is_empty()) {
            thread = thread.child(
                row()
                    .items_start()
                    .gap_3()
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .child(avatar(false, cx))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .gap_2()
                            .child(
                                row()
                                    .h(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Brazier"),
                            )
                            .when(!self.reasoning.is_empty(), |d| {
                                d.child(
                                    card(cx, 9.)
                                        .p_3()
                                        .text_color(cx.theme().secondary_foreground)
                                        .child(self.reasoning.clone()),
                                )
                            })
                            .when(!self.reply.is_empty(), |d| {
                                d.child(markdown("reply", &self.reply))
                            }),
                    ),
            );
        }
        if !self.stats.is_empty() {
            thread = thread.child(div().text_xs().child(self.stats.clone()));
        }
        if self.watching {
            thread = thread.child("Waiting for the host to finish…");
        }
        column()
            .id("chat-drop")
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                if !v.busy {
                    v.options
                        .files
                        .extend(paths.paths().iter().filter(|p| p.is_file()).cloned());
                    cx.notify()
                }
            }))
            .flex_1()
            .min_h_0()
            .child(thread)
            .when(!self.is_near_bottom() && !self.messages.is_empty(), |d| {
                d.child(
                    row().justify_center().pb_1().child(
                        control("jump-bottom", "Jump to latest", false, cx)
                            .icon(Glyph::ArrowDown)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.scroll.scroll_to_bottom();
                                cx.notify();
                            })),
                    ),
                )
            })
            .when_some(self.slash_popup(cx), |d, popup| d.child(popup))
            .child(self.composer(window, cx))
    }

    fn composer_trigger(&self, picker: Picker, button: Button) -> Div {
        let bounds = self.composer_bounds.clone();
        div()
            .max_w_full()
            .min_w_0()
            .child(button)
            .on_children_prepainted(move |children, _, _| {
                if let Some(child) = children.first() {
                    bounds.borrow_mut().insert(picker, *child);
                }
            })
    }

    fn composer(&self, window: &Window, cx: &Context<Self>) -> Div {
        let private = self.options.private;
        let attached = !self.options.files.is_empty() || !self.options.restored.is_empty();
        let focused = self.draft.read(cx).focus_handle(cx).is_focused(window);
        let stopping = self.streaming_here() || self.watching;
        let disabled = !stopping
            && (self.busy
                || self.streaming
                || self.model.is_empty()
                || (!attached && self.draft.read(cx).value().trim().is_empty()));
        let tools = self.options.tools.len();
        let bar = row()
            .gap(px(12.))
            .w_full()
            .child(
                icon_button("file", Glyph::Paperclip, "Attach files")
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| v.pick_file(false, cx))),
            )
            .child(
                icon_button("paste-img", Glyph::Image, "Paste image from clipboard")
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| v.paste_clipboard_image(cx))),
            )
            .when(!private, |d| {
                d.child(
                    self.composer_trigger(
                        Picker::Tools,
                        icon_button("tools", Glyph::Wrench, "Tools and memory")
                            .disabled(self.busy)
                            .w_auto()
                            .label(if tools > 0 {
                                tools.to_string()
                            } else {
                                "Tools".to_owned()
                            })
                            .when(tools > 0 || self.options.memory, |b| {
                                b.bg(cx.theme().accent).text_color(cx.theme().primary)
                            })
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.start(Job::Work(Command::Visit(Page::Tools)));
                                if v.busy {
                                    v.loading_page = None;
                                    v.tools_request = true;
                                    v.picker = Some(Picker::Tools);
                                    v.overlay_focus.focus(w, cx);
                                }
                                cx.notify()
                            })),
                    ),
                )
            })
            .child(
                div()
                    .w(relative(0.37))
                    .min_w_0()
                    .max_w(px(280.))
                    .flex()
                    .justify_center()
                    .child(self.composer_trigger(Picker::Models, self.model_button(cx))),
            )
            .when(!private, |d| {
                d.child(
                    self.composer_trigger(
                        Picker::Settings,
                        icon_button("settings", Glyph::SlidersHorizontal, "Chat settings")
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.refresh_residency(cx);
                                v.picker = Some(Picker::Settings);
                                v.overlay_focus.focus(w, cx);
                                cx.notify()
                            })),
                    ),
                )
            })
            .child(div().flex_grow(1.))
            .child(
                icon_button("dictate", Glyph::Mic, "Dictate")
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(Command::Dictate(TranscriptTarget::Chat)));
                        cx.notify()
                    })),
            )
            .child(
                icon_button(
                    "private",
                    Glyph::EyeOff,
                    if private {
                        "Exit incognito"
                    } else {
                        "New incognito chat"
                    },
                )
                .when(private, |b| {
                    b.bg(cx.theme().accent).text_color(cx.theme().primary)
                })
                .disabled(self.busy)
                .on_click(cx.listener(|v, _, w, cx| v.new_chat(!v.options.private, w, cx))),
            )
            .child(
                icon_button(
                    "send",
                    if stopping {
                        Glyph::Square
                    } else {
                        Glyph::ArrowUp
                    },
                    if stopping { "Stop" } else { "Send" },
                )
                .primary()
                .when(!stopping, |b| {
                    b.tooltip("Send (Return) · Shift+Return for a new line")
                })
                .disabled(disabled)
                .when(disabled, |b| {
                    b.bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                })
                .on_click(cx.listener(|v, _, w, cx| {
                    if v.watching || v.streaming {
                        v.stop_response();
                    } else {
                        v.send(w, cx);
                    }
                    cx.notify()
                })),
            );
        let hint = if self.leaf.is_some() {
            "Next message starts a new branch"
        } else if private {
            "Incognito: this chat is not saved to history. Tools and memory are off."
        } else {
            "Local models can be inaccurate. Verify important information."
        };
        column()
            .w_full()
            .items_center()
            .px(px(22.))
            .pt_2()
            .flex_shrink_0()
            .child(
                card(cx, 14.)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .max_w(px(780.))
                    .px(px(14.))
                    .py(px(12.))
                    .border_color(if focused {
                        cx.theme().primary.opacity(0.45)
                    } else {
                        cx.theme().input
                    })
                    .when(attached, |d| {
                        d.child(
                            column()
                                .id("attachments")
                                .overflow_y_scroll()
                                .max_h(px(90.))
                                .child(self.composer_tools(cx)),
                        )
                    })
                    .child(
                        Textarea::new(&self.draft)
                            .appearance(false)
                            .p_0()
                            .bordered(false)
                            .h(px(98.))
                            .text_size(px(14.)),
                    )
                    .child(bar),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .pt(px(3.))
                    .h(px(26.))
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
    }

    fn model_button(&self, cx: &Context<Self>) -> Button {
        let name = model_name(&self.model);
        Button::new("picker")
            .disabled(self.busy)
            .max_w_full()
            .min_w_0()
            .cursor_pointer()
            .h(px(30.))
            .rounded(px(8.))
            .accessibility_label("Choose Model")
            .tooltip(if self.model.is_empty() {
                "Choose Model".to_owned()
            } else {
                self.model.clone()
            })
            .child(
                Icon::new(Glyph::Box)
                    .with_size(px(15.))
                    .text_color(cx.theme().primary),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(if name.is_empty() {
                        "No Model Selected".to_owned()
                    } else {
                        name
                    }),
            )
            .child(
                Icon::new(Glyph::ChevronsUpDown)
                    .with_size(px(11.))
                    .text_color(cx.theme().muted_foreground),
            )
            .on_click(cx.listener(|v, _, w, cx| v.show_picker(Picker::Models, w, cx)))
    }
}

fn markdown(id: impl Into<ElementId>, body: &str) -> impl IntoElement {
    // Untrusted messages cannot fetch arbitrary images or launch custom URL schemes.
    gpui_kit::component::text::TextView::markdown(id, body.to_owned())
        .selectable(true)
        .image_source(|_| ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
        .on_link_click(|link, _, _, cx| {
            if let Ok(url) = reqwest::Url::parse(link)
                && matches!(url.scheme(), "https" | "http")
            {
                cx.open_url(url.as_str())
            }
        })
}
fn row() -> Div {
    div().flex().items_center()
}
fn column() -> Div {
    div().flex().flex_col()
}
fn heading(label: impl Into<SharedString>) -> Div {
    div()
        .mt_3()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}
impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut pane = column().flex_1().min_w_0().h_full();
        if self.options.private && self.after_discard.is_some() {
            pane = pane.child(
                row()
                    .bg(cx.theme().accent)
                    .px_5()
                    .py_2()
                    .gap_3()
                    .child("Discard private chat?")
                    .child(
                        control("discard", "Discard", false, cx).on_click(cx.listener(
                            |v, _, w, cx| {
                                if !v.busy {
                                    match v.after_discard.take() {
                                        Some(AfterDiscard::Start(job)) => {
                                            v.reset_chat(false, w, cx);
                                            v.start(*job);
                                        }
                                        Some(AfterDiscard::New(private)) => {
                                            v.reset_chat(private, w, cx);
                                            v.draft.read(cx).focus_handle(cx).focus(w, cx);
                                        }
                                        None => {}
                                    }
                                    cx.notify()
                                }
                            },
                        )),
                    )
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
        if let Some(error) = &self.sync_error {
            pane = pane.child(
                notice(error, cx).child(
                    icon_button("dismiss-sync", Glyph::X, "Dismiss")
                        .ghost()
                        .size(px(20.))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.sync_error = None;
                            cx.notify();
                        })),
                ),
            );
        }
        if self.loading_page.is_none() && !self.status.is_empty() {
            pane = pane.child(
                notice(&self.status, cx).child(
                    icon_button("dismiss-status", Glyph::X, "Dismiss")
                        .ghost()
                        .size(px(20.))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.status.clear();
                            cx.notify();
                        })),
                ),
            )
        }
        if !self.notice.is_empty() {
            pane = pane.child(
                notice(&self.notice, cx).child(
                    icon_button("dismiss-notice", Glyph::X, "Dismiss")
                        .ghost()
                        .size(px(20.))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.notice.clear();
                            cx.notify();
                        })),
                ),
            )
        }
        if self.dictating {
            pane =
                pane.child(
                    row()
                        .px_5()
                        .gap_2()
                        .child(control("discard-audio", "Discard", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                let _ = v.jobs.send(Job::Stop);
                                v.dictating = false;
                                cx.notify();
                            }),
                        ))
                        .child(
                            control(
                                "send-audio",
                                format!("Transcribe on {}", self.host),
                                true,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                let _ = v.jobs.send(Job::UseRecording);
                                v.dictating = false;
                                cx.notify();
                            })),
                        ),
                );
        }
        if let Some(label) = self.media_cancel {
            pane = pane.child(
                control("cancel-media", label, false, cx).on_click(cx.listener(
                    |view, _, _, cx| {
                        let _ = view.jobs.send(Job::Stop);
                        cx.notify()
                    },
                )),
            )
        }
        pane = if let Some(page) = &self.loading_page {
            pane.child(
                column()
                    .p_6()
                    .gap_4()
                    .child(heading(page.label()))
                    .child(caption(self.status.clone(), cx)),
            )
        } else {
            match self.page {
                Page::Models | Page::Downloads => pane.child(self.models(cx)),
                Page::Chat => pane.child(self.conversation(window, cx)),
                Page::Agent(ref id) => pane
                    .child(self.workspace(cx))
                    .child(self.agent_composer(id, cx)),
                Page::Preferences(section) => pane
                    .child(self.workspace(cx))
                    .children(self.settings_footer(section, cx)),
                _ => pane.child(self.workspace(cx)),
            }
        };
        column()
            .size_full()
            .relative()
            .overflow_hidden()
            .text_size(px(13.))
            .line_height(relative(1.35))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .capture_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::execute))
            .child(
                div()
                    .absolute()
                    .left(relative(0.77))
                    .top(relative(-0.22))
                    .size(px(1.))
                    .shadow(vec![BoxShadow {
                        inset: false,
                        color: cx.theme().primary.opacity(0.09),
                        offset: Point::default(),
                        blur_radius: px(480.),
                        spread_radius: px(220.),
                    }]),
            )
            .child(self.toolbar(window, cx))
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .when(self.sidebar_visible, |d| d.child(self.sidebar(cx)))
                    .child(pane),
            )
            .when(self.picker.is_some(), |d| d.child(self.picker_overlay(cx)))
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
        #[cfg(target_os = "macos")]
        shell::menus(cx);
        // On macOS an updater relaunch may terminate AppKit without returning
        // from run(). Wait for the session to release any daemon it owns.
        cx.on_app_quit(move |_| shutdown.clone()).detach();
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Brazier".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: cfg!(target_os = "macos").then(|| point(px(19.), px(19.))),
            }),
            app_owns_titlebar_drag: cfg!(target_os = "macos"),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(780.)),
                cx,
            ))),
            window_min_size: Some(size(px(760.), px(540.))),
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
            let view = cx.new(|cx| Desktop::new(window, cx, handle, jobs, events));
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
