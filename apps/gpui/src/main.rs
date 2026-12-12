#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod configure;
mod pairing;
mod panels;
mod smoke;
mod updates;
mod voice;
mod workspace;
use panels::{Fields, chat_model, task};
use workspace::{Action as Command, Page};
mod daemon;
mod session;

use futures::StreamExt;
use gpui_kit::{
    component::{
        ActiveTheme, Theme,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    prelude::*,
    *,
};
use serde_json::Value;
use session::{Event, Job, TranscriptTarget, branch, text};
use tokio::sync::mpsc::UnboundedSender;

struct Desktop {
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter conversations"));
        cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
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
                            Page::Models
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
            draft: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 8)
                    .placeholder("Message the selected model…")
            }),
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
        self.draft.update(cx, |s, cx| s.set_value("", window, cx));
        self.fields.clear_title(window, cx);
        self.page = Page::Chat;
    }
    fn start(&mut self, job: Job) {
        if self.busy {
            return;
        }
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

    fn send(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.watching || self.page != Page::Chat {
            return;
        }
        if self.model.is_empty() {
            self.page = Page::Models;
            cx.notify();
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

    fn sidebar(&self, cx: &Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().to_lowercase();
        let mut list = column().id("history").flex_1().overflow_y_scroll().gap_1();
        let results = self
            .matches
            .as_ref()
            .filter(|(q, _)| q.to_lowercase() == query && !q.is_empty());
        for (i, c) in results
            .map(|(_, rows)| rows)
            .unwrap_or(&self.chats)
            .iter()
            .enumerate()
        {
            let title = text(&c["title"]);
            if !c["agent_session_id"].is_null()
                || (results.is_none() && !title.to_lowercase().contains(&query))
            {
                continue;
            }
            let id = text(&c["id"]);
            list = list.child(
                control(
                    ("chat", i),
                    title,
                    self.page == Page::Chat && self.chat == id,
                    cx,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.start(Job::Open(id.clone()));
                    cx.notify()
                })),
            );
        }
        column()
            .w(px(248.))
            .h_full()
            .flex_shrink_0()
            .bg(cx.theme().tokens.sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .p_3()
            .gap_3()
            .child(
                row()
                    .px_2()
                    .gap_2()
                    .child(div().text_color(rgb(0xe36c36)).text_xl().child("◆"))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Brazier"),
                    ),
            )
            .child(
                control("new", "+   New chat", false, cx).on_click(cx.listener(
                    |view, _, w, cx| {
                        if !view.busy {
                            if view.options.private {
                                view.after_discard = None;
                                view.discard = true;
                            } else {
                                view.reset_chat(false, w, cx);
                            }
                            cx.notify()
                        }
                    },
                )),
            )
            .child(
                control("private", "Private chat", self.options.private, cx).on_click(cx.listener(
                    |v, _, w, cx| {
                        if !v.busy && !v.options.private {
                            v.reset_chat(true, w, cx);
                            cx.notify()
                        }
                    },
                )),
            )
            .child(
                row()
                    .child(div().flex_1().child(Input::new(&self.search)))
                    .child(control("find", "Find", false, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            let q = v.search.read(cx).value().to_string();
                            if q.is_empty() {
                                v.matches = None
                            } else {
                                v.start(Job::Search(q))
                            }
                            cx.notify()
                        },
                    ))),
            )
            .child(list)
            .child(self.navigation(cx))
    }

    fn models(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut panel = column()
            .id("models")
            .overflow_y_scroll()
            .flex_1()
            .p_6()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .child(task(
                        "recommendations",
                        "Recommendations",
                        Command::Visit(Page::Recommendations),
                        cx,
                    ))
                    .child(task(
                        "updates",
                        "Check for updates",
                        Command::Visit(Page::Updates),
                        cx,
                    )),
            )
            .child(heading("Installed models"))
            .child(
                row()
                    .gap_2()
                    .child(task(
                        "discover",
                        "Discover",
                        Command::Visit(Page::Discover),
                        cx,
                    ))
                    .child(task(
                        "runtimes",
                        "Runtimes",
                        Command::Visit(Page::Runtimes),
                        cx,
                    ))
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
            panel = panel.child("No installed models. Discover a model or connect to a host.")
        }
        for (i, m) in self.models.iter().enumerate() {
            let id = text(&m["id"]);
            let configure = task(
                ("configure", i),
                "Configure",
                Command::Visit(Page::Profile(id.clone())),
                cx,
            );
            let mut line = row().gap_2();
            if !chat_model(m) {
                line = line.child(div().flex_1().child(id));
            } else {
                line = line.child(
                    div().flex_1().min_w_0().child(
                        control(
                            ("model", i),
                            format!("{}   ·   {}", id, text(&m["engine"])),
                            id == self.model,
                            cx,
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view.busy {
                                view.model = id.clone();
                                view.remember();
                                view.page = Page::Chat;
                                cx.notify()
                            }
                        })),
                    ),
                );
            }
            panel = panel.child(line.child(configure));
        }
        panel =
            panel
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
                );
        for (i, job) in self.downloads.iter().enumerate() {
            panel = panel.child(self.transfer(i, job, cx));
            let mb = job["bytes_downloaded"].as_u64().unwrap_or_default() / 1_000_000;
            panel = panel.child(format!(
                "{}   ·   {}   ·   {mb} MB   {}",
                text(&job["filename"]),
                text(&job["status"]),
                job["error"]
                    .as_str()
                    .or(job["message"].as_str())
                    .unwrap_or_default()
            ));
        }
        panel
    }

    fn conversation(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut thread = column()
            .id("thread")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .gap_5()
            .p_6();
        if self.messages.is_empty() && !self.busy {
            thread = thread.child(
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child(
                        if self.model.is_empty() {
                            "Welcome to Brazier"
                        } else {
                            "Start a conversation"
                        },
                    ))
                    .when(self.model.is_empty(), |d| {
                        d.child("Run a model here or connect to an existing Brazier host.")
                            .child(
                                row()
                                    .gap_2()
                                    .child(task(
                                        "start-local",
                                        "Find a model for this computer",
                                        Command::Visit(Page::Recommendations),
                                        cx,
                                    ))
                                    .child(task(
                                        "start-remote",
                                        "Connect to a host",
                                        Command::Visit(Page::Host),
                                        cx,
                                    )),
                            )
                            .child(task(
                                "setup-engine",
                                "Set up a runtime",
                                Command::Visit(Page::Runtimes),
                                cx,
                            ))
                    })
                    .child(div().text_color(cx.theme().muted_foreground).child(
                        if self.model.is_empty() {
                            "Recommendations look up compatible model files on Hugging Face."
                        } else {
                            "Enter a message below to begin."
                        },
                    )),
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
            let label = if user {
                "You".to_owned()
            } else {
                m["model"]
                    .as_str()
                    .unwrap_or_else(|| m["role"].as_str().unwrap_or("Assistant"))
                    .to_owned()
            };
            let copy = body.clone();
            let show = self.details.contains(&id);
            let details_id = id.clone();
            let mut header = row()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().truncate().child(label))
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
                    control(("fork", i), "Branch here", false, cx).on_click(cx.listener(
                        move |view, _, _, cx| {
                            if !view.busy {
                                view.leaf = Some(id.clone());
                                cx.notify()
                            }
                        },
                    )),
                )
                .child(
                    control(("copy", i), "Copy", false, cx).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                    }),
                );
            if user && !self.busy && !self.watching {
                let turn = text(&m["id"]);
                {
                    let (original, restored) = session::edit_content(&m["content"]);
                    let parent = text(&m["parent_id"]);
                    header = header.child(control(("edit", i), "Edit", false, cx).on_click(
                        cx.listener(move |v, _, window, cx| {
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
                                v.draft
                                    .update(cx, |s, cx| s.set_value(original.clone(), window, cx));
                                v.status.clear();
                            }
                            cx.notify()
                        }),
                    ));
                }
                if !self.model.is_empty() {
                    header = header.child(control(("retry", i), "Regenerate", false, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.leaf = Some(turn.clone());
                            v.start(Job::Regenerate {
                                chat: v.chat.clone(),
                                model: v.model.clone(),
                                history: branch(&v.messages, Some(&turn)),
                                options: v.options.clone(),
                            });
                            cx.notify()
                        }),
                    ));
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
                column()
                    .flex_shrink_0()
                    .rounded_lg()
                    .px_4()
                    .py_2()
                    .gap_1()
                    .when(user, |d| d.bg(cx.theme().tokens.accent))
                    .child(header)
                    .child(media)
                    .when(show, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(extra),
                        )
                    })
                    .when_else(
                        user,
                        |d| d.child(body.clone()),
                        |d| d.child(markdown(("message", i), &body)),
                    ),
            );
        }
        if !self.reasoning.is_empty() {
            thread = thread.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.reasoning.clone()),
            );
        }
        if !self.reply.is_empty() {
            thread = thread.child(
                div()
                    .px_4()
                    .flex_shrink_0()
                    .child(markdown("reply", &self.reply)),
            )
        }
        if !self.stats.is_empty() {
            thread = thread.child(div().text_xs().child(self.stats.clone()));
        }
        if self.watching {
            thread = thread.child("Waiting for the host to finish…");
        }
        let button = if self.streaming || self.watching {
            "Stop"
        } else if self.model.is_empty() {
            "Choose model"
        } else {
            "Send"
        };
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
            .child(
                column()
                    .p_4()
                    .gap_2()
                    .child(self.composer_tools(cx))
                    .child(Textarea::new(&self.draft))
                    .child(
                        row()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if self.leaf.is_some() {
                                        "Next message starts a new branch"
                                    } else if cfg!(target_os = "macos") {
                                        "⌘ Return to send"
                                    } else {
                                        "Ctrl Enter to send"
                                    }),
                            )
                            .child(task(
                                "dictate",
                                "Dictate",
                                Command::Dictate(TranscriptTarget::Chat),
                                cx,
                            ))
                            .child(control("send", button, true, cx).on_click(cx.listener(
                                |view, _, window, cx| {
                                    if view.watching {
                                        view.start(Job::Cancel(view.chat.clone()));
                                        cx.notify()
                                    } else if view.streaming {
                                        let _ = view.jobs.send(Job::Stop);
                                        view.streaming = false;
                                        view.status = "Stopping…".into();
                                        cx.notify()
                                    } else {
                                        view.send(window, cx)
                                    }
                                },
                            ))),
                    ),
            )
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
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}
fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    _cx: &App,
) -> Button {
    let button = Button::new(id).label(label).min_w_0().max_w_full();
    if active {
        button.primary()
    } else {
        button.ghost()
    }
}

impl Render for Desktop {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.page != Page::Chat {
            self.page.label().to_owned()
        } else if self.model.is_empty() {
            "Select a model".into()
        } else {
            self.model.clone()
        };
        let header = row()
            .p_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().min_w_0().overflow_hidden().child(
                control("picker", title, false, cx).on_click(cx.listener(|view, _, _, cx| {
                    if !view.busy {
                        view.page = if view.page == Page::Chat {
                            Page::Models
                        } else {
                            Page::Chat
                        };
                        cx.notify()
                    }
                })),
            ))
            .child(task(
                "host",
                self.host.clone(),
                Command::Visit(Page::Host),
                cx,
            ))
            .child(
                control("refresh", "Refresh", false, cx).on_click(cx.listener(|view, _, _, cx| {
                    view.start(match &view.page {
                        Page::Chat if !view.chat.is_empty() => Job::Sync(view.chat.clone()),
                        Page::Chat | Page::Models => Job::Refresh,
                        p => Job::Work(Command::Visit(p.clone())),
                    });
                    cx.notify()
                })),
            );
        let mut pane = column().flex_1().min_w_0().h_full().child(header);
        if self.options.private {
            pane = pane.child("Private chat · No saved history, tools or memory");
            if self.discard {
                pane = pane.child(
                    row()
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
        }
        if let Some(error) = &self.sync_error {
            pane = pane.child(error.clone());
        }
        if !self.status.is_empty() {
            pane = pane.child(div().px_5().py_2().text_sm().child(self.status.clone()))
        }
        if !self.notice.is_empty() {
            pane = pane.child(div().px_5().child(self.notice.clone()))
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
        pane = if self.page == Page::Models {
            pane.child(self.models(cx))
        } else {
            if self.page == Page::Chat {
                pane.child(self.conversation(cx))
            } else {
                pane.child(self.workspace(cx))
            }
        };
        row()
            .size_full()
            .text_sm()
            .bg(cx.theme().tokens.background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "enter" && (key.modifiers.platform || key.modifiers.control) {
                    view.send(window, cx)
                }
            }))
            .child(self.sidebar(cx))
            .child(pane)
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
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Brazier".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(760.), px(540.))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
                window
                    .observe_window_appearance(|window, cx| {
                        Theme::sync_system_appearance(Some(window), cx);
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
