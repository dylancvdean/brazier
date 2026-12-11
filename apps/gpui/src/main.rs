mod daemon;
mod session;

use futures::StreamExt;
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    prelude::*,
    *,
};
use serde_json::Value;
use session::{Event, Job, branch, text};
use tokio::sync::mpsc::UnboundedSender;

struct Desktop {
    jobs: UnboundedSender<Job>,
    chats: Vec<Value>,
    models: Vec<Value>,
    downloads: Vec<Value>,
    chat: String,
    model: String,
    messages: Vec<Value>,
    leaf: Option<String>,
    library: bool,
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
        let mut view = Self {
            jobs,
            chats: vec![],
            models: vec![],
            downloads: vec![],
            chat: String::new(),
            model: String::new(),
            messages: vec![],
            leaf: None,
            library: false,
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

    fn start(&mut self, job: Job) {
        if self.busy {
            return;
        }
        self.status = match job {
            Job::Send { .. } => "Sending…",
            Job::Download(..) => "Queuing…",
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
            Event::Library(chats, models, downloads) => {
                self.chats = chats
                    .into_iter()
                    .filter(|c| c["agent_session_id"].is_null())
                    .collect();
                self.models = models
                    .into_iter()
                    .filter(|m| {
                        m["operations"]
                            .as_array()
                            .is_none_or(|ops| ops.iter().any(|op| op == "chat"))
                    })
                    .collect();
                self.downloads = downloads;
                if !self.models.iter().any(|m| m["id"] == self.model) {
                    self.model = self
                        .models
                        .first()
                        .map(|m| text(&m["id"]))
                        .unwrap_or_default();
                }
            }
            Event::Thread(id, messages) => {
                self.chat = id;
                self.messages = messages;
                self.reply.clear();
                self.leaf = None;
                self.library = false;
                self.scroll.scroll_to_bottom();
            }
            Event::Saved(prompt) => {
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
                self.streaming = false;
                self.status = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
            }
        }
    }

    fn send(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.library {
            return;
        }
        if self.model.is_empty() {
            self.library = true;
            cx.notify();
            return;
        }
        let prompt = self.draft.read(cx).value().trim().to_owned();
        if prompt.is_empty() {
            return;
        }
        self.start(Job::Send {
            chat: self.chat.clone(),
            model: self.model.clone(),
            prompt,
            history: branch(&self.messages, self.leaf.as_deref()),
        });
        cx.notify();
    }

    fn sidebar(&self, cx: &Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().to_lowercase();
        let mut list = column().id("history").flex_1().overflow_y_scroll().gap_1();
        for (i, c) in self.chats.iter().enumerate() {
            let title = text(&c["title"]);
            if !title.to_lowercase().contains(&query) {
                continue;
            }
            let id = text(&c["id"]);
            list = list.child(
                control(("chat", i), title, !self.library && self.chat == id, cx).on_click(
                    cx.listener(move |view, _, _, cx| {
                        view.start(Job::Open(id.clone()));
                        cx.notify()
                    }),
                ),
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
                    |view, _, _, cx| {
                        if !view.busy {
                            view.chat.clear();
                            view.messages.clear();
                            view.reply.clear();
                            view.leaf = None;
                            view.library = false;
                            cx.notify()
                        }
                    },
                )),
            )
            .child(Input::new(&self.search))
            .child(list)
            .child(
                control("library", "Models & downloads", self.library, cx).on_click(cx.listener(
                    |view, _, _, cx| {
                        if !view.busy {
                            view.library = !view.library;
                            cx.notify()
                        }
                    },
                )),
            )
    }

    fn models(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut panel = column()
            .id("models")
            .overflow_y_scroll()
            .flex_1()
            .p_6()
            .gap_3()
            .child(heading("Chat models"));
        if self.models.is_empty() {
            panel=panel.child("No chat models found. Download a GGUF below or connect a model in the existing client.")
        }
        for (i, m) in self.models.iter().enumerate() {
            let id = text(&m["id"]);
            panel = panel.child(
                control(
                    ("model", i),
                    format!("{}   ·   {}", id, text(&m["engine"])),
                    id == self.model,
                    cx,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.busy {
                        view.model = id.clone();
                        view.library = false;
                        cx.notify()
                    }
                })),
            );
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
                                view.start(Job::Download(repo, file))
                            } else {
                                view.status = "Enter an owner/repo and a .gguf filename.".into()
                            }
                            cx.notify()
                        }),
                    )),
                );
        for job in &self.downloads {
            let mb = job["bytes_downloaded"].as_u64().unwrap_or_default() / 1_000_000;
            panel = panel.child(format!(
                "{}   ·   {}   ·   {mb} MB   {}",
                text(&job["filename"]),
                text(&job["status"]),
                text(&job["error"])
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
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Start a conversation"),
                    )
                    .child(div().text_color(cx.theme().muted_foreground).child(
                        if self.model.is_empty() {
                            "Choose a chat model in Models & downloads."
                        } else {
                            "Enter a message below to begin."
                        },
                    )),
            );
        }
        for (i, m) in branch(&self.messages, self.leaf.as_deref())
            .iter()
            .enumerate()
        {
            let body = text(&m["content"]);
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
            let header = row()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().truncate().child(label))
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
            thread = thread.child(
                column()
                    .flex_shrink_0()
                    .rounded_lg()
                    .px_4()
                    .py_2()
                    .gap_1()
                    .when(user, |d| d.bg(cx.theme().tokens.accent))
                    .child(header)
                    .child(body),
            );
        }
        if !self.reply.is_empty() {
            thread = thread.child(div().px_4().flex_shrink_0().child(self.reply.clone()))
        }
        let button = if self.streaming {
            "Stop"
        } else if self.model.is_empty() {
            "Choose model"
        } else {
            "Send"
        };
        column().flex_1().min_h_0().child(thread).child(
            column()
                .p_4()
                .gap_2()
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
                        .child(control("send", button, true, cx).on_click(cx.listener(
                            |view, _, window, cx| {
                                if view.streaming {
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
        let title = if self.library {
            "Models & downloads".into()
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
                        view.library = !view.library;
                        cx.notify()
                    }
                })),
            ))
            .child(
                control("refresh", "Refresh", false, cx).on_click(cx.listener(|view, _, _, cx| {
                    view.start(Job::Refresh);
                    cx.notify()
                })),
            );
        let mut pane = column().flex_1().min_w_0().h_full().child(header);
        if !self.status.is_empty() {
            pane = pane.child(div().px_5().py_2().text_sm().child(self.status.clone()))
        }
        pane = if self.library {
            pane.child(self.models(cx))
        } else {
            pane.child(self.conversation(cx))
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
    let (jobs, rx) = tokio::sync::mpsc::unbounded_channel();
    let (tx, events) = futures::channel::mpsc::unbounded();
    runtime.spawn(session::run(rx, tx));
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
                cx.new(|cx| Desktop::new(window, cx, jobs, events))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
