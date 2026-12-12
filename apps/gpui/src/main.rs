#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod configure;
mod daemon;
mod ember;
mod pairing;
mod panels;
mod session;
mod shell;
mod smoke;
mod updates;
mod voice;
mod workspace;

use ember::*;
use futures::StreamExt;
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

struct Desktop {
    sidebar_visible: bool,
    picker: Option<Picker>,
    overlay_focus: FocusHandle,
    filter: Entity<InputState>,
    picker_scroll: ScrollHandle,
    selected_index: usize,
    agent_sessions: Vec<Value>,
    jobs: UnboundedSender<Job>,
    chats: Vec<Value>,
    models: Vec<Value>,
    downloads: Vec<Value>,
    pending_browser: std::collections::HashMap<String, (Value, Value)>,
    followups: std::collections::HashMap<String, std::collections::VecDeque<(uuid::Uuid, String)>>,
    queue_client: Option<Box<session::QueueClient>>,
    matches: Option<(String, Vec<Value>)>,
    watching: bool,
    discard: bool,
    after_discard: Option<Job>,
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
    panel: Value,
    notice: String,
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
    chat_revision: u64,
    queued_in_flight: std::collections::HashMap<String, (uuid::Uuid, tokio::task::AbortHandle)>,
    polling: bool,
    busy: bool,
    streaming: bool,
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
                v.selected_index = 0;
                v.picker_scroll.set_offset(Point::default());
                cx.notify();
            }
        })
        .detach();
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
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
                    .update(cx, |view, _| {
                        tick = tick.wrapping_add(1);
                        view.advance_queues();
                        if view.busy || view.polling {
                            return;
                        }
                        use session::Poll;
                        let poll = match &view.page {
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
                                    || view.downloads.iter().any(|d| {
                                        matches!(
                                            d["status"].as_str(),
                                            Some("downloading" | "queued" | "pending" | "running")
                                        )
                                    }) =>
                            {
                                Poll::Models
                            }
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
        let mut view = Self {
            jobs,
            chats: vec![],
            models: vec![],
            downloads: vec![],
            pending_browser: Default::default(),
            followups: Default::default(),
            matches: None,
            watching: false,
            discard: false,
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
            editor: Default::default(),
            build: configure::Build::new(window, cx),
            fields: Fields::new(window, cx),
            chat_revision: 0,
            queued_in_flight: Default::default(),
            queue_client: None,
            polling: false,
            busy: false,
            streaming: false,
            status: String::new(),
            reply: String::new(),
            search,
            repo: cx.new(|cx| InputState::new(window, cx).placeholder("Hugging Face owner/repo")),
            file: cx.new(|cx| InputState::new(window, cx).placeholder("Filename.gguf")),
            sidebar_visible: true,
            picker: None,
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
        self.discard = false;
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
    fn start(&mut self, job: Job) {
        if self.busy {
            return;
        }
        self.picker = None;
        if self.options.private
            && !matches!(
                job,
                Job::Send { .. }
                    | Job::Regenerate { .. }
                    | Job::Refresh
                    | Job::Work(Command::Dictate(_))
            )
        {
            self.after_discard = Some(job);
            self.discard = true;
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
        self.confirm_delete = false;
        self.sync_error = None;
        self.notice.clear();
        self.preview = None;
        if matches!(job, Job::Work(Command::Visit(Page::Host))) {
            self.status.clear();
            self.page = Page::Host;
            self.panel = Value::Null;
            return;
        }
        self.status = match job {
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
            self.status = "Session ended. Restart Brazier.".into()
        }
    }

    fn receive(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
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
            Event::Created(id) => self.chat = id,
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
            Event::Host(host) => {
                for (_, (_, task)) in self.queued_in_flight.drain() {
                    task.abort();
                }
                self.pending_browser.clear();
                self.followups.clear();
                self.paused_queues.clear();
                self.matches = None;
                self.reset_chat(false, window, cx);
                self.host = host;
                self.agent_sessions.clear();
                let tools = std::mem::take(&mut self.options.tools);
                self.options = session::Options {
                    tools,
                    ..Default::default()
                };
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
                if self.page == Page::Chat
                    && matches!(page, Page::Tools | Page::Settings)
                    && notice.is_empty()
                {
                    self.panel = data;
                    self.picker = Some(if page == Page::Tools {
                        Picker::Tools
                    } else {
                        Picker::Settings
                    });
                    self.overlay_focus.focus(window, cx);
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
                if page == Page::Agents {
                    self.agent_sessions = data
                        .get_mut("data")
                        .and_then(Value::as_array_mut)
                        .map(std::mem::take)
                        .unwrap_or_default();
                }
                self.page = page;
                self.panel = data;
                self.notice = notice;
            }
            Event::Library(chats, models, downloads, scope, client) => {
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
                if !self
                    .models
                    .iter()
                    .any(|m| m["id"] == self.model && chat_model(m))
                {
                    self.model = self
                        .models
                        .iter()
                        .find(|m| chat_model(m))
                        .map(|m| text(&m["id"]))
                        .unwrap_or_default();
                }
            }
            Event::Thread(id, messages) => {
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
                self.reply.push_str(&delta);
                self.status.clear();
                self.scroll.scroll_to_bottom();
            }
            Event::Ready => {
                self.streaming = true;
                self.status = "Generating…".into()
            }
            Event::Finished(result) => {
                self.busy = false;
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
                self.streaming = false;
                self.status = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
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

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.watching || self.page != Page::Chat {
            return;
        }
        if self.model.is_empty() {
            self.show_picker(Picker::Models, window, cx);
            return;
        }
        let prompt = self.draft.read(cx).value().trim().to_owned();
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
            .max_w(px(740.))
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .child(
                row()
                    .justify_between()
                    .child(page_title(self.page.label()))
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
            let mut library = section_card(cx).child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Installed models"),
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
            );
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
            for (i, m) in self.models.iter().enumerate() {
                let id = text(&m["id"]);
                let active = id == self.model;
                let name = model_name(&id);
                let label = column()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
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
                    .child(
                        div()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .text_size(px(11.))
                            .child(id.clone()),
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
                                    v.model = id.clone();
                                    v.remember();
                                    v.page = Page::Chat;
                                    cx.notify()
                                }
                            })),
                    )
                } else {
                    line.child(label)
                };
                library = library.child(line.child(task(
                    ("configure", i),
                    "Configure",
                    Command::Visit(Page::Profile(text(&m["id"]))),
                    cx,
                )));
            }
            panel = panel.child(library);
        } else {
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
                let mb = job["bytes_downloaded"].as_u64().unwrap_or_default() / 1_000_000;
                let detail = job["error"]
                    .as_str()
                    .or(job["message"].as_str())
                    .unwrap_or_default();
                queue = queue.child(
                    row()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            column()
                                .min_w_0()
                                .flex_1()
                                .child(div().truncate().child(text(&job["filename"])))
                                .child(caption(
                                    format!("{} · {mb} MB  {detail}", text(&job["status"])),
                                    cx,
                                )),
                        )
                        .child(self.transfer(i, job, cx)),
                );
            }
            panel = panel.child(queue).child(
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
                                    view.status = "Enter an owner/repo and a .gguf filename.".into()
                                }
                                cx.notify()
                            }),
                        )),
                    ),
            );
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
        let rows = session::display(branch(&self.messages, self.leaf.as_deref()));
        for (i, (m, extra)) in rows.into_iter().enumerate() {
            let body = text(&m["content"]);
            let mut media = column().gap_1();
            if let Some(parts) = m["content"].as_array() {
                for (j, part) in parts.iter().enumerate() {
                    let blob = &part["brazier_blob"];
                    if !matches!(
                        blob["mime_type"].as_str(),
                        Some(
                            "image/png" | "image/jpeg" | "image/webp" | "video/mp4" | "video/webm"
                        )
                    ) {
                        continue;
                    }
                    let index = (i as u64) << 32 | j as u64;
                    media = media.child(task(
                        ("show-media", index),
                        format!("Preview {}", blob["name"].as_str().unwrap_or("media")),
                        Command::Preview(blob.clone()),
                        cx,
                    ));
                    if let Some((hash, image)) = &self.preview
                        && blob["sha256"] == *hash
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
            let user = m["role"] == "user";
            let id = text(&m["id"]);
            let label = if user { "You" } else { "Brazier" };
            let copy = body.clone();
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
                .when(!extra.is_empty(), |d| {
                    d.child(
                        control(("details", i), "Details", show, cx).on_click(cx.listener(
                            move |view, _, _, cx| {
                                if !view.details.remove(&details_id) {
                                    view.details.insert(details_id.clone());
                                }
                                cx.notify()
                            },
                        )),
                    )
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
                    icon_button(("copy", i), Glyph::Copy, "Copy")
                        .ghost()
                        .size(px(22.))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                );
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
                let next = text(&siblings[(idx + 1) % siblings.len()]["id"]);
                header = header.child(
                    control(
                        ("sibling", i),
                        format!("{} / {} →", idx + 1, siblings.len()),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.busy {
                            v.leaf = Some(session::descendant(&v.messages, &next));
                            cx.notify()
                        }
                    })),
                );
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
                            .when(show, |d| {
                                d.child(
                                    card(cx, 9.)
                                        .p_3()
                                        .text_color(cx.theme().secondary_foreground)
                                        .child(extra),
                                )
                            })
                            .when_else(
                                user,
                                |d| d.child(div().text_sm().child(body.clone())),
                                |d| d.child(markdown(("message", i), &body)),
                            ),
                    ),
            );
        }
        if !self.reasoning.is_empty() || !self.reply.is_empty() {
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
            .child(self.composer(window, cx))
    }

    fn composer(&self, window: &Window, cx: &Context<Self>) -> Div {
        let private = self.options.private;
        let attached = !self.options.files.is_empty() || !self.options.restored.is_empty();
        let focused = self.draft.read(cx).focus_handle(cx).is_focused(window);
        let stopping = self.streaming || self.watching;
        let disabled = !stopping
            && (self.busy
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
            .when(!private, |d| {
                d.child(
                    icon_button("tools", Glyph::Wrench, "Tools and memory")
                        .w_auto()
                        .label(if tools > 0 {
                            tools.to_string()
                        } else {
                            "Tools".to_owned()
                        })
                        .when(tools > 0 || self.options.memory, |b| {
                            b.bg(cx.theme().accent).text_color(cx.theme().primary)
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.start(Job::Work(Command::Visit(Page::Tools)));
                            cx.notify()
                        })),
                )
            })
            .child(
                div()
                    .w(relative(0.37))
                    .min_w_0()
                    .max_w(px(280.))
                    .flex()
                    .justify_center()
                    .child(self.model_button(cx)),
            )
            .when(!private, |d| {
                d.child(
                    icon_button("settings", Glyph::SlidersHorizontal, "Chat settings").on_click(
                        cx.listener(|v, _, _, cx| {
                            v.start(Job::Work(Command::Visit(Page::Settings)));
                            cx.notify()
                        }),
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
                    b.tooltip(if cfg!(target_os = "macos") {
                        "Send (⌘ Return)"
                    } else {
                        "Send (Ctrl Enter)"
                    })
                })
                .disabled(disabled)
                .when(disabled, |b| {
                    b.bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                })
                .on_click(cx.listener(|v, _, w, cx| {
                    if v.watching {
                        v.start(Job::Cancel(v.chat.clone()));
                    } else if v.streaming {
                        let _ = v.jobs.send(Job::Stop);
                        v.streaming = false;
                        v.status = "Stopping…".into();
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
fn heading(label: &'static str) -> Div {
    div()
        .mt_3()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}
impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut pane = column().flex_1().min_w_0().h_full();
        if self.options.private && self.discard {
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
                                    let next = v.after_discard.take();
                                    v.reset_chat(false, w, cx);
                                    if let Some(job) = next {
                                        v.start(job)
                                    }
                                    cx.notify()
                                }
                            },
                        )),
                    )
                    .child(control("keep", "Keep", true, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.after_discard = None;
                            v.discard = false;
                            cx.notify()
                        },
                    ))),
            );
        }
        if let Some(error) = &self.sync_error {
            pane = pane.child(notice(error, cx));
        }
        if !self.status.is_empty() {
            pane = pane.child(notice(&self.status, cx))
        }
        if !self.notice.is_empty() {
            pane = pane.child(notice(&self.notice, cx))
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
        pane = match self.page {
            Page::Models | Page::Downloads => pane.child(self.models(cx)),
            Page::Chat => pane.child(self.conversation(window, cx)),
            _ => pane.child(self.workspace(cx)),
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
    let (jobs, rx) = tokio::sync::mpsc::unbounded_channel();
    let (tx, events) = futures::channel::mpsc::unbounded();
    let worker = runtime.spawn(session::run(rx, tx));
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Brazier".into()),
                    appears_transparent: cfg!(target_os = "macos"),
                    traffic_light_position: cfg!(target_os = "macos")
                        .then(|| point(px(19.), px(19.))),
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
                cx.new(|cx| Desktop::new(window, cx, jobs, events))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    runtime.block_on(async {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(8), worker).await;
    });
}
