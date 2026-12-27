pub(crate) mod media;
pub(crate) mod requests;
pub(crate) mod rich_text;

use crate::panels::{entries, form};
use crate::domains::computer::chat_hook::{ChatComputerConfig, ChatComputerDecision, TARGETS, can_use_desktop_target};
use crate::shell::Picker;
use crate::workspace::Action as A;
use crate::*;

enum ThinkingChoices<'a> {
    Budget,
    Effort(Vec<&'a str>),
}

enum ChatFile {
    Import,
    Image,
    Attachment,
}

pub(crate) fn clipboard_image_type(format: ImageFormat) -> Option<(&'static str, &'static str)> {
    Some(match format {
        ImageFormat::Png => ("image/png", "png"),
        ImageFormat::Jpeg => ("image/jpeg", "jpg"),
        ImageFormat::Webp => ("image/webp", "webp"),
        ImageFormat::Gif => ("image/gif", "gif"),
        ImageFormat::Bmp => ("image/png", "png"),
        _ => return None,
    })
}

/// Why Computer Use is off for a model without image input.
pub(crate) const NEEDS_VISION: &str = "This model can't see images, so it can't use a computer. Choose a vision model, or add a vision projector in this model's settings.";

/// The heading over one group in a list of tools, in chat and in agent tasks.
pub(crate) fn tool_group_label(title: String, cx: &App) -> impl IntoElement + use<> {
    let mut slug = String::new();
    for ch in title.to_lowercase().chars() {
        let ch = if ch.is_ascii_alphanumeric() { ch } else { '-' };
        if ch != '-' || !slug.ends_with('-') {
            slug.push(ch);
        }
    }
    crate::observed(
        crate::ember::section_label(title.clone(), cx)
            .id(format!("tools-group-{}", slug.trim_matches('-')))
            .aria_label(title)
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border),
    )
}

/// One tool: its switch, a badge when it uses the network, and what it does.
pub(crate) fn tool_row(
    toggle: impl IntoElement,
    network: Option<usize>,
    description: String,
    cx: &App,
) -> Div {
    column()
        .pt_2()
        .gap_1()
        .child(row().gap_2().flex_wrap().child(toggle).when_some(network, |r, index| {
            r.child(crate::observed(
                div()
                    .id(("tool-network", index))
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_color(cx.theme().info)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(
                            "Network access · sends data off this computer",
                        )
                        .build(window, cx)
                    })
                    .child(Icon::new(Glyph::Globe).small())
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Network"),
                    ),
            ))
        }))
        .when(!description.is_empty(), |d| d.child(hint(description, cx)))
}

pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
    match view.page {
        Page::Chat => {
            if view.computer.live.open {
                let workspace_w = view.workspace_width(window);
                let Some(live_w) = view.computer.live.effective_width(workspace_w) else {
                    return pane.child(view.render_live_sidebar(window, None, cx));
                };
                let chat_pane = column()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(view.conversation(window, cx));
                let sidebar = view.render_live_sidebar(window, Some(live_w), cx);
                let container = row().size_full().min_h_0();
                let container = match view.computer.live.side {
                    crate::domains::computer::sidebar::LiveSidebarSide::Left => {
                        container.child(sidebar).child(chat_pane)
                    }
                    crate::domains::computer::sidebar::LiveSidebarSide::Right => {
                        container.child(chat_pane).child(sidebar)
                    }
                };
                pane.child(container)
            } else {
                pane.child(view.conversation(window, cx))
            }
        }
        _ => pane.child(view.workspace_panel(cx, |body| match view.page {
            Page::Tools => view.tools_panel(body, cx),
            Page::Memories => view.memories_panel(body, cx),
            Page::Settings => view.settings_panel(body, cx),
            _ => unreachable!(),
        })),
    }
}

/// A model that could not be loaded, and what might make it load.
#[derive(Clone)]
pub(crate) struct ModelFailure {
    /// Empty when it is not known which model failed.
    pub model: String,
    pub message: String,
    /// Runtime forks the model's README links.
    pub forks: Vec<Value>,
}

impl ModelFailure {
    pub fn new(model: String, error: &anyhow::Error) -> Self {
        Self {
            model,
            message: format!("{error:#}"),
            forks: error
                .downcast_ref::<crate::daemon::NeedsFork>()
                .map(|error| error.forks.clone())
                .unwrap_or_default(),
        }
    }

    fn has_log(&self) -> bool {
        self.message.trim().contains('\n')
    }

    /// One sentence on the cause, picked out of the engine's startup log.
    pub fn summary(&self) -> String {
        if let Some((_, rest)) = self.message.split_once("unknown model architecture: '")
            && let Some((architecture, _)) = rest.split_once('\'')
        {
            return format!(
                "The runtime it uses doesn’t support the “{architecture}” architecture."
            );
        }
        self.message
            .lines()
            .find_map(|line| line.split_once("error loading model: "))
            .map(|(_, cause)| cause)
            .or_else(|| self.message.lines().find(|line| !line.trim().is_empty()))
            .unwrap_or("The model could not be loaded.")
            .trim()
            .trim_end_matches(':')
            .to_owned()
    }
}

/// An engine log as preformatted, selectable text.
fn log_text(id: &'static str, log: &str) -> gpui_kit::component::text::TextView {
    let escaped = log.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    gpui_kit::component::text::TextView::html(id, format!("<pre>{escaped}</pre>"))
        .selectable(true)
        .text_size(px(12.))
}

impl Desktop {
    /// Whether the empty chat is showing the failed load itself.
    pub(crate) fn model_failure_in_page(&self) -> bool {
        self.page == Page::Chat
            && self.model_error.is_some()
            && self.messages.is_empty()
            && (!self.streaming_here() || self.reply.is_empty())
            && !self.busy
            && self.model_operation.is_none()
            && !self.options.private
            && self.sync_error.is_none()
            && (self.models_loaded || !self.models.is_empty())
    }

    /// Whether the status line only repeats the failed load.
    pub(crate) fn model_failure_is_status(&self) -> bool {
        self.model_error
            .as_ref()
            .is_some_and(|failure| failure.message == self.status)
    }

    fn fork_buttons(&self, failure: &ModelFailure, cx: &Context<Self>) -> Vec<AnyElement> {
        if failure.model.is_empty() {
            return Vec::new();
        }
        failure
            .forks
            .iter()
            .enumerate()
            .map(|(index, fork)| {
                let repository = text(&fork["repository"]);
                let name = repository
                    .trim_start_matches("https://github.com/")
                    .to_owned();
                let (model, fork) = (failure.model.clone(), fork.clone());
                control(("build-fork", index), format!("Build {name}…"), index == 0, cx)
                    .disabled(self.busy || self.manage.build_running)
                    .tooltip(format!("Build {repository} and use it for this model only"))
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.build_fork_for_model(&model, &fork, window, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    fn model_failure_log(&self, log: &str, cx: &Context<Self>) -> Div {
        let key = "copy-model-error";
        column()
            .w_full()
            .max_w(px(780.))
            .gap_1()
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .child(caption("Engine log", cx))
                    .child(crate::ember::copy_button(
                        key,
                        key,
                        "Copy log",
                        log.to_owned(),
                        self.copy_feedback_is_copied(key),
                        cx,
                    )),
            )
            .child(
                div()
                    .id("model-error-log")
                    .w_full()
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .child(log_text("model-error-text", log)),
            )
    }

    pub(crate) fn chat_status_notice(&self, cx: &Context<Self>) -> Div {
        let log = self.status.clone();
        let forks = self
            .model_error
            .as_ref()
            .filter(|_| self.model_failure_is_status())
            .map(|failure| self.fork_buttons(failure, cx))
            .unwrap_or_default();
        let details = div()
            .id("chat-status-details")
            .flex_1()
            .min_w_0()
            .max_h(px(144.))
            .overflow_y_scroll()
            .child(log_text("chat-status-text", &log));
        #[cfg(test)]
        let details = {
            use gpui_kit::TestSupportExt as _;
            details.test_support()
        };
        let copied = self.copy_feedback_is_copied("copy-chat-status");
        notice_body(details, notice_kind_for_text(&log), cx).mx_5().my_1()
            .flex_shrink_0()
            .items_start()
            .children(forks)
            .child(
                icon_button(
                    "copy-chat-status",
                    if copied { Glyph::Check } else { Glyph::Copy },
                    if copied { "Copied" } else { "Copy details" },
                )
                .ghost()
                .size(px(ember::size::ICON_TARGET))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.copy_to_clipboard("copy-chat-status", log.clone(), cx);
                })),
            )
    }

    pub(crate) fn chat_computer_available(&self) -> bool {
        !self.options.private
            && !cfg!(windows)
            && self.models.iter().any(|model| {
                let caps = &model["capabilities"];
                model["id"] == self.model
                    && caps["tools"] != false
                    && entries(&caps["input_modalities"]).iter().any(|mode| mode == "image")
            })
    }

    pub(crate) fn load_chat_computer(&mut self) {
        match ChatComputerConfig::load(&brazier_protocol::desktop::default_data_dir()) {
            Ok(config) => self.chat_computer = config,
            Err(error) => self.status = format!("{error:#}"),
        }
    }

    pub(crate) fn chat_turn_options(&self) -> session::Options {
        let mut options = self.options.clone();
        // Sampling and limits come from host defaults and per-model overrides on
        // the daemon; never from per-chat overrides persisted on this computer.
        let (thinking, budget) = self.thinking_support();
        if !budget {
            options.reasoning_budget = None;
        }
        let levels = self.effort_levels();
        options.reasoning_effort = options
            .reasoning_effort
            .filter(|e| levels.contains(&e.as_str()));
        if !thinking || !levels.is_empty() {
            options.reasoning = None;
        }
        options.temperature = None;
        options.top_p = None;
        options.tokens = None;
        options.context_length = None;
        if !self.supports_chat_tools() {
            options.memory = false;
        }
        options.chat_computer = self.chat_computer_targets();
        options.chat_computer_grants = self.chat_computer_grants.clone();
        options
    }

    fn chat_computer_targets(&self) -> Vec<&'static str> {
        if !self.chat_computer_available() {
            return Vec::new();
        }
        self.configured_chat_computer_targets()
    }

    pub(crate) fn configured_chat_computer_targets(&self) -> Vec<&'static str> {
        if cfg!(windows) {
            return Vec::new();
        }
        TARGETS
            .into_iter()
            .filter(|target| self.chat_computer.allows(target))
            .filter(|target| match *target {
                "desktop" => self.chat_desktop_available(),
                "isolated" => self.chat_isolated_available(),
                _ => true,
            })
            .collect()
    }

    pub(crate) fn chat_desktop_available(&self) -> bool {
        self.queue_client.as_ref().is_some_and(|client| {
            can_use_desktop_target(client.local_control && client.api().is_local(), cfg!(windows))
        })
    }

    /// Whether the isolated desktop is turned on and this computer can have one.
    pub(crate) fn chat_isolated_available(&self) -> bool {
        cfg!(target_os = "linux")
            && self.chat_computer.isolated_desktop
            && self.chat_desktop_available()
    }

    pub(crate) fn update_chat_computer(&mut self, config: ChatComputerConfig) {
        if !cfg!(test)
            && let Err(error) = config.save(&brazier_protocol::desktop::default_data_dir())
        {
            self.status = format!("{error:#}");
            return;
        }
        if !config.enabled || config.targets != self.chat_computer.targets {
            self.close_chat_computer();
        }
        self.chat_computer = config;
    }

    pub(crate) fn close_chat_computer(&mut self) {
        self.chat_computer_grants.forget(&self.chat);
        let turn = self.streaming_this_chat().then_some(self.turn_id).flatten();
        let _ = self.jobs.send(Job::CloseComputer(self.chat.clone(), turn));
        self.chat_computer_active = false;
        self.chat_computer_proposal = None;
    }

    pub(crate) fn interrupted_chat_computer(&self, chat: &str) -> bool {
        let targets = self.configured_chat_computer_targets();
        if targets.is_empty() { return false; }
        session::approval_journal(&self.preference_scope, chat)
            .and_then(|journal| journal.load())
            .is_ok_and(|approval| approval.is_some_and(|approval| targets.contains(&approval.target.as_str())))
    }

    pub(crate) fn resume_chat_computer(&mut self) {
        if self.streaming || self.options.private || self.page != Page::Chat
            || !self.interrupted_chat_computer(&self.chat)
        {
            return;
        }
        let mut options = self.chat_turn_options();
        options.chat_computer = self.configured_chat_computer_targets();
        self.start_turn(Job::ResumeComputer(self.chat.clone(), options));
        if self.streaming {
            self.streaming_chat = self.chat.clone();
            self.streaming_revision = self.chat_revision;
            self.chat_computer_active = true;
        }
    }

    fn conversation(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let mut thread = column()
            .id("thread")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .items_center()
            .gap(px(space::LG + space::SM))
            .px(px(space::LG + space::SM))
            .py(px(space::LG));
        let displayed = self.messages.displayed(self.leaf.as_deref());
        let has_tail = self.streaming_here() || self.watching || !self.stats.is_empty()
            || self.chat_computer_proposal.is_some();
        if displayed.rows.is_empty() && !has_tail && !self.busy && self.model_operation.is_none() {
            let private = self.options.private;
            let chat_models = self
                .models
                .iter()
                .filter(|model| chat_model(model))
                .count();
            let offline = self.sync_error.is_some();
            let loading = self.loading_page.as_ref().is_some_and(|page| *page == Page::Chat)
                || (!self.models_loaded
                    && self.models.is_empty()
                    && self.sync_error.is_none()
                    && (self.busy || self.status == "Loading…"));
            let selected_missing = !self.model.is_empty()
                && chat_models > 0
                && !self.models.iter().any(|model| model["id"] == self.model.as_str());
            let mut empty = column()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(space::MD))
                .py(px(space::LG * 2.))
                .px(px(space::LG));
            if private {
                empty = empty
                    .child(tile(true, cx))
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Incognito chat"),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().secondary_foreground.opacity(0.8))
                            .child("This conversation isn’t saved to history. It isn’t written to disk or memory."),
                    )
                    .when(self.model.is_empty(), |d| {
                        d.child(
                            control("setup", "Choose Model…", true, cx)
                                .on_click(cx.listener(|v, _, window, cx| {
                                    v.show_picker(Picker::Models, window, cx)
                                })),
                        )
                    });
            } else if offline {
                let detail = self
                    .sync_error
                    .clone()
                    .unwrap_or_else(|| "Check that the host is running, or switch to another connection.".into());
                empty = empty
                    .child(
                        Icon::new(Glyph::Cloud)
                            .with_size(px(28.))
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Can’t reach the host"),
                    )
                    .child(caption(detail, cx).max_w(px(460.)).text_center())
                    .child(
                        row().gap_2().flex_wrap().justify_center()
                            .child(
                                control("retry-chat", "Retry", true, cx).on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.start(Job::Refresh);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                control("open-connections", "Connections", false, cx).on_click(
                                    cx.listener(|v, _, window, cx| {
                                        v.execute(&crate::shell::Entry::Connections, window, cx);
                                    }),
                                ),
                            ),
                    );
            } else if loading {
                empty = empty.child(crate::ember::loading("Loading workspace…", cx));
            } else if let Some(error) = &self.model_error {
                let forks = self.fork_buttons(error, cx);
                empty = empty
                    .child(
                        Icon::new(Glyph::CircleAlert)
                            .with_size(px(28.))
                            .text_color(cx.theme().danger),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if error.model.is_empty() {
                                "Model failed to load".to_owned()
                            } else {
                                format!("{} failed to load", crate::ember::model_name(&error.model))
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(640.))
                            .text_center()
                            .text_color(cx.theme().secondary_foreground)
                            .child(error.summary()),
                    )
                    .when(!forks.is_empty(), |d| {
                        d.child(
                            caption("The model’s README links a runtime fork that may support it.", cx)
                                .text_center(),
                        )
                    })
                    .child(
                        row().gap_2().flex_wrap().justify_center()
                            .children(forks)
                            .child(
                                control("retry-model-load", "Retry", error.forks.is_empty(), cx).on_click(
                                    cx.listener(|v, _, window, cx| {
                                        let failed = v
                                            .model_error
                                            .as_ref()
                                            .map(|failure| failure.model.clone())
                                            .filter(|model| !model.is_empty())
                                            .unwrap_or_else(|| v.model.clone());
                                        if !failed.is_empty() {
                                            v.start(Job::Work(Command::Load(failed)));
                                        } else {
                                            v.show_picker(Picker::Models, window, cx);
                                        }
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                control("choose-model-error", "Choose Model", false, cx).on_click(
                                    cx.listener(|v, _, window, cx| {
                                        v.show_picker(Picker::Models, window, cx)
                                    }),
                                ),
                            ),
                    )
                    .when(error.has_log(), |d| d.child(self.model_failure_log(&error.message, cx)));
            } else if chat_models == 0 && self.model.is_empty() {
                empty = empty
                    .child(tile(false, cx))
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("No chat models yet"),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().secondary_foreground.opacity(0.8))
                            .text_center()
                            .child(if self.can_manage() {
                                "Choose a model to download or connect to another host."
                            } else {
                                "Ask the host administrator to install a chat model, or connect to another host."
                            }),
                    )
                    .child(
                        row().gap_2().flex_wrap().justify_center()
                            .when(self.can_manage(), |r| r
                                .child(
                                    control("setup", "Recommended Models", true, cx)
                                        .on_click(cx.listener(|v, _, window, cx| {
                                            v.execute(&shell::Entry::Visit(Page::Recommendations), window, cx);
                                        })),
                                )
                                .child(
                                    control("browse-models", "Browse Models", false, cx).on_click(
                                        cx.listener(|v, _, window, cx| {
                                            v.execute(&shell::Entry::Visit(Page::Discover), window, cx);
                                        }),
                                    ),
                                )
                            )
                            .child(
                                control("open-connections", "Connect to a Host…", !self.can_manage(), cx)
                                    .on_click(cx.listener(|v, _, window, cx| {
                                        v.execute(&shell::Entry::Connections, window, cx);
                                    })),
                            ),
                    );
            } else if self.model.is_empty() {
                empty = empty
                    .child(tile(false, cx))
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Choose a model"),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().secondary_foreground.opacity(0.8))
                            .child("Models are installed on this host, but none is selected for chat."),
                    )
                    .child(
                        row().gap_2().flex_wrap().justify_center().child(
                            control("choose-model-empty", "Choose Model…", true, cx).on_click(
                                cx.listener(|v, _, window, cx| {
                                    v.show_picker(Picker::Models, window, cx)
                                }),
                            ),
                        ),
                    );
            } else if selected_missing {
                empty = empty
                    .child(tile(false, cx))
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Selected model is unavailable"),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().secondary_foreground.opacity(0.8))
                            .child("The model chosen for this chat is not installed on this host."),
                    )
                    .child(
                        row().gap_2().flex_wrap().justify_center()
                            .child(
                                control("choose-model-missing", "Choose Model", true, cx)
                                    .on_click(cx.listener(|v, _, window, cx| {
                                        v.show_picker(Picker::Models, window, cx)
                                    })),
                            )
                            .child(
                                control("retry-models", "Retry", false, cx).on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.start(Job::Refresh);
                                        cx.notify();
                                    }),
                                ),
                            ),
                    );
            } else {
                empty = empty
                    .child(tile(false, cx))
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("What’s on your mind?"),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().secondary_foreground.opacity(0.8))
                            .child(if cfg!(target_os = "macos") {
                                "Chat with your models on this Mac or a connected host."
                            } else {
                                "Chat with your models on this computer or a connected host."
                            }),
                    )
                    .when(self.draft.read(cx).value().is_empty(), |d| {
                        d.child(row().gap_2().flex_wrap().justify_center().children(
                            [
                                "Explain a concept",
                                "Brainstorm ideas",
                                "Help me write",
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(index, prompt)| {
                                control(("chat-starter", index), prompt, false, cx).on_click(
                                    cx.listener(move |v, _, window, cx| {
                                        v.draft.update(cx, |draft, cx| {
                                            draft.set_value(prompt, window, cx);
                                        });
                                        v.draft.read(cx).focus_handle(cx).focus(window, cx);
                                        cx.notify();
                                    }),
                                )
                            }),
                        ))
                    });
            }
            thread = thread.child(empty);
        }
        // Only construct Markdown, media and action controls for visible rows.
        // The live reply shares the same scrolling surface as saved messages.
        let count = displayed.rows.len() + usize::from(has_tail);
        let old = self.scroll.item_count();
        if old != count {
            let common = old.min(count);
            self.scroll.splice(common..old, count - common);
        }
        let thread = if count == 0 {
            thread.into_any_element()
        } else {
            list(self.scroll.clone(), cx.processor(move |view, i, _, cx| {
                view.chat_list_item(i, &displayed, cx)
            }))
            .size_full()
            .into_any_element()
        };
        column()
            .id("chat-drop")
            .relative()
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                v.attach_paths(paths.paths().iter().cloned(), cx);
            }))
            .flex_1()
            .min_h_0()
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(thread)
                    .when(!self.scroll.is_following_tail() && !self.messages.is_empty(), |d| {
                        d.child(
                            div()
                                .absolute()
                                .bottom(px(space::SM))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(
                                    control("jump-bottom", "Go to bottom", false, cx)
                                        .icon(Glyph::ArrowDown)
                                        .rounded_full()
                                        .px(px(space::MD))
                                        .bg(cx.theme().popover)
                                        .border_1()
                                        .border_color(cx.theme().input)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.scroll.set_follow_mode(FollowMode::Tail);
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            .when_some(self.slash_popup(cx), |d, popup| d.child(popup))
            .when_some(self.chat_loading_label(), |pane, label| {
                pane.child(row().w_full().flex_shrink_0().justify_center().px_4().pb_2().child(
                    row().id("model-preparation-banner").role(Role::Status)
                        .w_full().max_w(px(780.)).gap(px(space::SM))
                        .px(px(space::MD)).py(px(space::SM)).rounded(px(radius::GROUP))
                        .bg(cx.theme().primary.opacity(0.08)).border_1()
                        .border_color(cx.theme().primary.opacity(0.25))
                        .child(crate::ember::spinner(cx))
                        .child(div().flex_1().min_w_0().text_size(px(12.5)).child(label))
                        .when(matches!(self.model_operation, Some(Command::Load(_))), |d| {
                            d.child(
                                control("cancel-model-load", "Cancel", false, cx)
                                    .disabled(self.model_load.stopping && self.model_load.next.is_none())
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.cancel_model_load();
                                        cx.notify();
                                    })),
                            )
                        })
                ))
            })
            .child(self.composer(window, cx))
    }

    fn chat_list_item(
        &self,
        i: usize,
        displayed: &std::rc::Rc<chat_extras::DisplayedBranch>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut thread = column()
            .w_full()
            .items_center()
            .gap(px(space::LG + space::SM))
            .px(px(space::LG + space::SM))
            .py(px((space::LG + space::SM) / 2.));
        if let Some(display_row) = displayed.rows.get(i) {
            let chat_extras::DisplayRow {
                message: m,
                trace,
                answer: body,
                branch_id,
                has_array_content,
                segments,
                status,
                model,
            } = display_row;
            let user = m["role"] == "user";
            let id = text(&m["id"]);
            let label = if user { "You" } else { "Brazier" };
            let copy = displayed.clone();
            let branch_id = branch_id.clone();
            let copy_key = format!("copy-message-{id}");
            let copied = self.copy_feedback_is_copied(&copy_key);
            let show = self.details.contains(&id);
            let details_id = id.clone();
            let trace_scope = format!("row-{i}-{id}");
            let mut header = row()
                .gap_1()
                .min_h(px(26.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.))
                        .child(label),
                )
                .child(
                    row()
                        .ml_1()
                        .min_w_0()
                        .gap_1()
                        .when(!user && !model.is_empty(), |r| {
                            let tip = model.clone();
                            r.child(
                                div()
                                    .id(("message-model", i))
                                    .min_w_0()
                                    .max_w(px(220.))
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(model_name(model))
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                            .build(window, cx)
                                    }),
                            )
                        })
                        .when_some(status.clone(), |r, status| {
                            r.child(crate::ember::badge(
                                message_status_label(&status),
                                crate::ember::Tone::from_status(&status),
                                cx,
                            ))
                        }),
                )
                .when(!trace.tools.is_empty(), |d| {
                    d.child(control(("details", i), trace.summary(), show, cx).on_click(
                        cx.listener(move |view, _, _, cx| {
                            if !view.details.remove(&details_id) {
                                view.details.insert(details_id.clone());
                            }
                            cx.notify()
                        }),
                    ))
                })
                .child(div().flex_1());
            let mut actions = row().gap_0();
            actions = actions.child(
                icon_button(("fork", i), Glyph::GitBranch, "Branch here")
                    .ghost()
                    .size(px(22.))
                    .text_color(cx.theme().muted_foreground)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.busy
                            && !view.streaming
                            && !view.watching
                            && view.edit_parent.is_none()
                        {
                            view.leaf = Some(branch_id.clone());
                            cx.notify()
                        }
                    })),
            );
            actions = actions.child(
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
                    v.copy_to_clipboard(copy_key.clone(), copy.rows[i].answer.clone(), cx);
                })),
            );
            if !user && !self.busy && !self.watching && !self.streaming
                && self.model_operation.is_none() && !self.model.is_empty()
            {
                let parent_turn = text(&m["parent_id"]);
                if !parent_turn.is_empty() {
                    actions = actions.child(
                        icon_button(("retry-asst", i), Glyph::RotateCw, "Regenerate")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.model_operation.is_some() {
                                    return;
                                }
                                v.regenerate_prev_leaf = Some(v.leaf.clone());
                                v.leaf = Some(parent_turn.clone());
                                v.start(Job::Regenerate {
                                    chat: v.chat.clone(),
                                    model: v.model.clone(),
                                    history: branch(&v.messages, Some(&parent_turn)),
                                    options: v.chat_turn_options(),
                                });
                                cx.notify()
                            })),
                    );
                }
            }
            if user && !self.busy && !self.watching && !self.streaming {
                let turn = text(&m["id"]);
                let editable = displayed.clone();
                let parent = m["parent_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                actions = actions.child(
                    icon_button(("edit", i), Glyph::Pencil, "Edit")
                        .ghost()
                        .size(px(22.))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            if v.streaming {
                                return;
                            }
                            let (original, restored) = session::edit_content(&editable.rows[i].message["content"]);
                            if v.edit_snapshot.is_none() {
                                v.edit_snapshot = Some(EditSnapshot {
                                    tip: v.leaf.clone(),
                                    draft: v.current_draft_snapshot(cx),
                                });
                            }
                            // Show only the context before the edited message.
                            // Empty string yields an empty branch when editing message #1.
                            v.leaf = Some(parent.clone().unwrap_or_default());
                            v.options.clear_attachments();
                            v.attached_file_sizes.clear();
                            v.options.restored = restored;
                            v.edit_parent = Some(parent.clone());
                            v.draft.update(cx, |s, cx| {
                                s.set_value(original.clone(), window, cx)
                            });
                            v.draft.read(cx).focus_handle(cx).focus(window, cx);
                            v.status.clear();
                            cx.notify()
                        })),
                );
                if self.model_operation.is_none() && !self.model.is_empty() {
                    actions = actions.child(
                        icon_button(("retry", i), Glyph::RotateCw, "Regenerate")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.streaming || v.model_operation.is_some() {
                                    return;
                                }
                                v.regenerate_prev_leaf = Some(v.leaf.clone());
                                v.leaf = Some(turn.clone());
                                v.start(Job::Regenerate {
                                    chat: v.chat.clone(),
                                    model: v.model.clone(),
                                    history: branch(&v.messages, Some(&turn)),
                                    options: v.chat_turn_options(),
                                });
                                cx.notify()
                            })),
                    );
                }
            }
            header = header.child(
                div()
                    .opacity(0.0)
                    .group_hover(format!("message-actions-{i}"), |style| style.opacity(1.))
                    .child(actions),
            );
            if let Some(siblings) = displayed.alternatives.get(&id) {
                let step = |id: &'static str, glyph, label, next: Option<String>| {
                    icon_button((id, i), glyph, label)
                        .ghost()
                        .size(px(22.))
                        .disabled(self.busy || self.streaming || self.watching || next.is_none())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(next) = &next {
                                v.leaf = Some(session::descendant(&v.messages, next));
                                if !v.scroll.is_following_tail() {
                                    v.scroll.scroll_to_reveal_item(i);
                                }
                                cx.notify()
                            }
                        }))
                };
                header = header
                    .child(step(
                        "previous",
                        Glyph::ChevronLeft,
                        "Previous branch",
                        siblings.previous.clone(),
                    ))
                    .child(
                        div()
                            .px(px(4.))
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}/{}", siblings.position, siblings.count)),
                    )
                    .child(step(
                        "next",
                        Glyph::ChevronRight,
                        "Next branch",
                        siblings.next.clone(),
                    ));
            }
            let mut content = column()
                .min_w_0()
                .flex_1()
                .gap(px(space::XS))
                .child(header);
            if !trace.reasoning.is_empty() {
                content = content.child(self.render_reasoning_card(
                    &trace.reasoning,
                    &trace_scope,
                    trace.reasoning_ms,
                    false,
                    cx,
                ));
            }
            for (segment_index, segment) in segments.iter().enumerate() {
                match segment {
                    chat_extras::TurnSegment::Text { text, .. } => {
                        content = content.child(markdown(
                            format!("message-{i}-segment-{segment_index}"),
                            text,
                        ));
                    }
                    chat_extras::TurnSegment::Reasoning { .. } => {}
                    chat_extras::TurnSegment::Tool { index } => {
                        if let Some(tool) = trace.tools.get(*index) {
                            if show {
                                content = content.child(self.render_tool_card(
                                    tool,
                                    &trace_scope,
                                    *index,
                                    cx,
                                ));
                            } else {
                                for (media_index, part) in tool.media.iter().enumerate() {
                                    if let Some(media) = self.chat_media_part(
                                        part,
                                        &format!("{trace_scope}-tool-{index}-media"),
                                        media_index,
                                        cx,
                                    ) {
                                        content = content.child(media);
                                    }
                                }
                            }
                        }
                    }
                    chat_extras::TurnSegment::Media { part, .. } => {
                        if let Some(media) = self.chat_media_part(
                            part,
                            &format!("{trace_scope}-media"),
                            segment_index,
                            cx,
                        ) {
                            content = content.child(media);
                        }
                    }
                }
            }
            if segments.is_empty() && !body.is_empty() {
                content = content.child(markdown(("message", i), body));
            }
            if user && *has_array_content {
                content = content.child(self.chat_attachments_at(m, i * 1000, cx));
            }
            thread = thread.child(
                row()
                    .id(("chat-row", i))
                    .group(format!("message-actions-{i}"))
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .items_start()
                    .gap_3()
                    .child(avatar(user, cx))
                    .child(content),
            );
            return thread.into_any_element();
        }
        if self.streaming_here() {
            let expanded = self.details.contains("live-trace");
            if self.reasoning.is_empty()
                && self.chat_tools.is_empty()
                && self.reply.is_empty()
                && self.live_segments.is_empty()
            {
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
                                        .h(px(space::LG + space::MD))
                                        .gap(px(space::SM))
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("Brazier"),
                                        )
                                        .child(caption(
                                            if self.model.is_empty() {
                                                String::new()
                                            } else {
                                                model_name(&self.model)
                                            },
                                            cx,
                                        ))
                                        .child(self.reply_spinner(cx)),
                                ),
                        ),
                );
            } else {
                let mut live_content = column().min_w_0().flex_1().gap(px(space::SM));
                if !self.reasoning.is_empty() {
                    live_content = live_content.child(self.render_reasoning_card(
                        &self.reasoning,
                        "live",
                        self.thinking_timer.millis(),
                        self.thinking_timer.active(),
                        cx,
                    ));
                }
                if !expanded {
                    for (index, tool) in self.chat_tools.iter().enumerate() {
                        for (part_index, part) in tool.media.iter().enumerate() {
                            if let Some(media) = self.chat_media_part(
                                part,
                                &format!("live-tool-{index}"),
                                part_index,
                                cx,
                            ) {
                                live_content = live_content.child(media);
                            }
                        }
                    }
                }
                if self.live_segments.is_empty() {
                    if expanded {
                        for (index, tool) in self.chat_tools.iter().enumerate() {
                            live_content =
                                live_content.child(self.render_tool_card(tool, "live", index, cx));
                        }
                    }
                    if !self.reply.is_empty() {
                        live_content = live_content.child(markdown("reply", &self.reply));
                    }
                } else {
                    for (segment_index, segment) in self.live_segments.iter().enumerate() {
                        match segment {
                            crate::LiveSegment::Text(text) => {
                                live_content = live_content.child(markdown(
                                    format!("live-text-{segment_index}"),
                                    text,
                                ));
                            }
                            crate::LiveSegment::Tool(index) if expanded => {
                                if let Some(tool) = self.chat_tools.get(*index) {
                                    live_content = live_content.child(self.render_tool_card(
                                        tool, "live", *index, cx,
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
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
                                        .h(px(space::LG + space::MD))
                                        .gap(px(space::SM))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Brazier")
                                        .child(caption(model_name(&self.model), cx))
                                        .child(self.reply_spinner(cx))
                                        .when(!self.chat_tools.is_empty(), |header| {
                                            header.child(
                                                control(
                                                    "live-details",
                                                    chat_extras::tool_summary(
                                                        self.chat_tools.len(),
                                                    ),
                                                    expanded,
                                                    cx,
                                                )
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    if !view.details.remove("live-trace") {
                                                        view.details.insert("live-trace".into());
                                                    }
                                                    cx.notify();
                                                })),
                                            )
                                        }),
                                )
                                .child(live_content),
                        ),
                );
            }
        }
        if !self.stats.is_empty() {
            thread = thread.child(
                div()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .child(self.stats.clone()),
            );
        }
        if let Some((proposal, _)) = &self.chat_computer_proposal {
            let host = self.host_name();
            let location_verified = proposal.location["kind"]
                .as_str()
                .is_some_and(|kind| !kind.trim().is_empty());
            thread = thread.child(
                card(cx, radius::GROUP)
                    .w_full()
                    .max_w(px(780.))
                    .flex_shrink_0()
                    .p(px(space::MD))
                    .border_color(cx.theme().warning.opacity(0.45))
                    .bg(cx.theme().warning.opacity(0.08))
                    .child(
                        column().gap(px(space::SM))
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        Icon::new(Glyph::TriangleAlert)
                                            .small()
                                            .text_color(cx.theme().warning),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Approval needed"),
                                    )
                                    .child(caption(
                                        match proposal.target {
                                            "desktop" => "Computer Use · This computer",
                                            "isolated" => "Computer Use · Isolated desktop",
                                            _ => "Computer Use · Browser",
                                        },
                                        cx,
                                    )),
                            )
                            .child(caption(
                                match proposal.target {
                                    "desktop" => "Brazier wants to control the desktop on this computer.",
                                    "isolated" => "Brazier wants to use its own desktop. Apps there can still read and change your files.",
                                    _ => "Brazier wants to operate the browser for this chat.",
                                },
                                cx,
                            ))
                            .when(location_verified, |card| {
                                card.child(super::computer::execution_location(&proposal.location, host, cx))
                            })
                            .when(!location_verified, |card| {
                                card.child(
                                    crate::ember::notice_kind(
                                        "This legacy approval has no verified execution location. Allow buttons are disabled; deny it and ask again in a new turn.",
                                        crate::ember::NoticeKind::Error,
                                        cx,
                                    )
                                    .mx_0(),
                                )
                            })
                            .child(super::computer::format_computer_action(&proposal.action, cx))
                            .when(proposal.restore_browser, |card| {
                                card.child(caption("The browser restarted. Allow a new screenshot so Brazier can re-plan without replaying the old action.", cx))
                            })
                            .child(
                                row().gap(px(space::SM)).flex_wrap().children([
                                    (ChatComputerDecision::Deny, "Deny"),
                                    (ChatComputerDecision::Once, "Allow once"),
                                    (ChatComputerDecision::Session, "Allow for this session"),
                                ].into_iter().map(move |(decision, label)| {
                                    control(label, label, decision == ChatComputerDecision::Once, cx)
                                        .disabled(!location_verified && decision != ChatComputerDecision::Deny)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if !location_verified && decision != ChatComputerDecision::Deny {
                                                return;
                                            }
                                            if let Some((_, answer)) = v.chat_computer_proposal.take() {
                                                let _ = answer.send(decision);
                                            }
                                            cx.notify();
                                        }))
                                })),
                            ),
                    ),
            );
        }
        if self.watching && !self.streaming_here() {
            thread = thread.child(crate::ember::spinner(cx));
        }
        thread.into_any_element()
    }

    fn reply_spinner(&self, cx: &Context<Self>) -> Div {
        row().gap(px(space::SM)).child(crate::ember::spinner(cx))
            .when_some(self.chat_prefill.as_ref().filter(|_| !self.stopping), |header, label| {
                header.child(caption(label.clone(), cx))
            })
    }

    fn chat_loading_label(&self) -> Option<String> {
        match &self.model_operation {
            Some(Command::Load(id)) => {
                let name = crate::domains::models::picker_name;
                Some(match (&self.model_load.next, &self.model_load.message) {
                    (Some((next, _)), _) => format!("Switching to {}…", name(next)),
                    _ if self.model_load.stopping => format!("Stopping {}…", name(id)),
                    (_, Some(message)) => format!("{} · {message}", name(id)),
                    _ => format!("Preparing {}…", name(id)),
                })
            }
            Some(Command::Unload) => Some("Unloading model…".into()),
            _ if self.streaming_here() && !self.stopping => self.chat_load.clone(),
            _ => None,
        }
    }

    pub(crate) fn composer_trigger(&self, picker: Picker, button: Button) -> Div {
        let bounds = self.composer_bounds.clone();
        div()
            .max_w_full()
            .min_w_0()
            .when(picker == Picker::Models, |d| d.w_full())
            .child(button)
            .on_children_prepainted(move |children, _, _| {
                if let Some(child) = children.first() {
                    bounds.borrow_mut().insert(picker, *child);
                }
            })
    }

    fn supports_chat_tools(&self) -> bool {
        self.models
            .iter()
            .find(|m| m["id"] == self.model)
            .is_none_or(|model| model["capabilities"]["tools"] != false)
    }

    fn effort_levels(&self) -> Vec<&str> {
        let mut levels = Vec::new();
        for level in self.models.iter()
            .find(|m| m["id"] == self.model)
            .and_then(|m| m["capabilities"]["reasoning_modes"].as_array())
            .into_iter().flatten()
            .filter_map(|mode| mode.as_str()?.strip_prefix("effort:"))
        {
            if !level.trim().is_empty() && !levels.contains(&level) {
                levels.push(level);
            }
        }
        levels
    }

    fn thinking_choices(&self) -> Option<ThinkingChoices<'_>> {
        if self.model.is_empty() || self.residency["model_id"] != self.model {
            return None;
        }
        let levels = self.effort_levels();
        if levels.len() >= 2 {
            Some(ThinkingChoices::Effort(levels))
        } else {
            // A token budget supplies the low/medium/high presets. A simple
            // reasoning toggle or a single fixed effort has no levels to pick.
            self.thinking_support().1.then_some(ThinkingChoices::Budget)
        }
    }

    fn thinking_support(&self) -> (bool, bool) {
        self.models
            .iter()
            .find(|m| m["id"] == self.model)
            .map(|m| inference::reasoning_support(&m["capabilities"]))
            .unwrap_or_default()
    }

    pub(crate) fn model_slot(&self, cx: &Context<Self>) -> Div {
        row().flex_1().min_w_0().gap_1()
            .child(div().flex_1().min_w_0().overflow_hidden()
                .child(self.composer_trigger(Picker::Models, self.model_button(cx).w_full())))
            .when(self.can_manage() && self.residency["model_id"].as_str().is_some_and(|id| !id.is_empty()), |bar| bar.child(
                icon_button("eject-model", Glyph::Eject, format!("Unload {}", text(&self.residency["model_id"])))
                    .disabled(self.busy || self.model_operation.is_some() || self.streaming
                        || matches!(self.page, Page::Agent(_)) && !self.can_change_agent_model())
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(Command::Unload));
                        cx.notify();
                    }))
            ))
    }

    fn composer(&self, window: &Window, cx: &Context<Self>) -> Div {
        let private = self.options.private;
        let attached = self.options.has_attachments();
        let composer = cx.weak_entity();
        let focused = self.draft.read(cx).focus_handle(cx).is_focused(window);
        let stopping = self.streaming_here() || self.watching;
        let follow_up = self.can_submit_follow_up(cx);
        let can_queue = follow_up && self.turn_coordinator_key.is_some();
        let can_interrupt = follow_up && self.stream_ready;
        // Duplex sessions cannot import the current chat history.
        let offer_voice = cfg!(voice_enabled)
            && self.modes["voice"] == true
            && self.messages.is_empty()
            && self.reply.is_empty()
            && self.edit_parent.is_none()
            && !attached
            && !stopping
            && !self.stopping
            && !self.streaming
            && !self.voice_live
            && self.draft.read(cx).value().trim().is_empty();
        let disabled = self.stopping || !stopping
            && (self.busy
                || self.streaming
                || self.opening_chat.is_some()
                || self.model_operation.is_some()
                || (!attached && self.draft.read(cx).value().trim().is_empty()));
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let weak = cx.weak_entity();
        let tools = if private {
            0
        } else {
            self.options.tools.len()
                + usize::from(self.options.memory && self.supports_chat_tools())
                + self.chat_computer_targets().len().min(1)
        };
        let bar = row()
            .gap_2()
            .w_full()
            .min_w_0()
            .items_center()
            .child(
                icon_button("file", Glyph::Paperclip, "Attach files")
                    .disabled(!self.can_attach())
                    .on_click(cx.listener(|v, _, _, cx| v.pick_file(false, cx))),
            )
            .child(
                icon_button("attach-image", Glyph::Image, "Attach images")
                    .disabled(!self.can_attach())
                    .on_click(cx.listener(|v, _, _, cx| v.pick_attachment(ChatFile::Image, cx))),
            )
            .child(
                self.composer_trigger(
                    Picker::Tools,
                    icon_button("tools", Glyph::Wrench, "Tools and memory")
                        .disabled(self.busy)
                        .w_auto()
                        .px(px(space::MD))
                        .label(if tools > 0 {
                            tools.to_string()
                        } else {
                            "Tools".to_owned()
                        })
                        .tooltip(if self.options.private {
                            "Tools and memory are unavailable in incognito chats".to_owned()
                        } else if tools > 0 {
                            format!("{tools} tools enabled · Tools and memory")
                        } else {
                            "Tools and memory".to_owned()
                        })
                        .custom(crate::ember::ghost_variant(tools > 0, cx))
                        .toggled(tools > 0)
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.loading_page = None;
                            v.tools_request = true;
                            v.start(Job::Work(Command::Visit(Page::Tools)));
                            v.picker = Some(Picker::Tools);
                            v.overlay_focus.focus(w, cx);
                            cx.notify()
                        })),
                ),
            )
            .when_some(self.thinking_choices(), |bar, levels| {
                let current = if matches!(levels, ThinkingChoices::Budget) {
                    (self.options.reasoning, self.options.reasoning_budget, None)
                } else {
                    (None, None, self.options.reasoning_effort.clone())
                };
                let mut choices = vec![((None, None, None), "Default".to_owned(), "Model default".to_owned())];
                if let ThinkingChoices::Effort(levels) = levels {
                    choices.extend(levels.into_iter().map(|key| {
                        let mut label = key.to_owned();
                        if let Some(first) = label.get_mut(..1) {
                            first.make_ascii_uppercase();
                        }
                        ((None, None, Some(key.to_owned())), label.clone(), label)
                    }));
                } else {
                    choices.extend([
                        ((Some(false), None, None), "Off".to_owned(), "Off".to_owned()),
                        ((Some(true), None, None), "On".to_owned(), "On".to_owned()),
                        ((Some(true), Some(1024), None), "Low".to_owned(), "Low · 1,024 tokens".to_owned()),
                        ((Some(true), Some(4096), None), "Medium".to_owned(), "Medium · 4,096 tokens".to_owned()),
                        ((Some(true), Some(8192), None), "High".to_owned(), "High · 8,192 tokens".to_owned()),
                    ]);
                }
                let label = choices
                    .iter()
                    .find(|c| c.0 == current)
                    .map_or_else(|| "Default".to_owned(), |c| c.1.clone());
                let thinking_active = current.0 == Some(true)
                    || current
                        .2
                        .as_deref()
                        .is_some_and(|e| !matches!(e, "off" | "none"));
                bar.child(
                    crate::ember::button("thinking")
                        .custom(crate::ember::ghost_variant(thinking_active, cx))
                        .h(px(CONTROL_HEIGHT))
                        .child(Icon::new(Glyph::Brain).small())
                        .child(if current.0.is_none() && current.2.is_none() {
                            "Thinking".to_owned()
                        } else {
                            label.clone()
                        })
                        .tooltip(format!("Thinking · {label}"))
                        .toggled(thinking_active)
                        .disabled(self.busy)
                        .dropdown_menu(move |mut menu, _, _| {
                            for (value, _, label) in choices.iter().cloned() {
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .checked(current == value)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak.update(cx, |v, cx| {
                                                (v.options.reasoning, v.options.reasoning_budget, v.options.reasoning_effort) =
                                                    value.clone();
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
            })
            .child(
                self.composer_trigger(
                    Picker::Settings,
                    icon_button("settings", Glyph::SlidersHorizontal, "Chat settings")
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.open_chat_settings(w, cx);
                        })),
                ),
            )
            .child(self.model_slot(cx))
            .child(
                icon_button("dictate", Glyph::Mic, "Dictate")
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(Command::Dictate(TranscriptTarget::Chat)));
                        cx.notify()
                    })),
            )
            .when(can_queue, |bar| bar.child(
                control("queue-chat", "Queue", false, cx)
                    .tooltip("Send after this reply finishes (Enter)")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.send(w, cx);
                        v.draft.read(cx).focus_handle(cx).focus(w, cx);
                        cx.notify();
                    })),
            ))
            .when(can_interrupt, |bar| bar.child(
                icon_button("interrupt-chat", Glyph::Zap, "Interrupt")
                    .tooltip("Stop the current reply and send this now (Ctrl/⌘+Enter)")
                    .primary()
                    .on_click(cx.listener(|v, _, _, cx| v.interrupt_and_send(cx))),
            ))
            .child(if offer_voice {
                icon_button("chat-voice", Glyph::AudioWaveform, "Start full-duplex voice chat")
                    .primary()
                    .disabled(self.busy || self.dictating || self.loading_page.is_some())
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.navigate(Page::Voice);
                        v.start_voice_from_chat = v.loading_page == Some(Page::Voice);
                        cx.notify();
                    }))
            } else {
                icon_button(
                    "send",
                    if stopping {
                        Glyph::Square
                    } else {
                        Glyph::ArrowUp
                    },
                    if self.stopping { "Stopping…" } else if stopping { "Stop" }
                    else if self.model.is_empty() { "Choose a model to send" } else { "Send" },
                )
                .when(stopping, |b| b.danger())
                .when(!stopping, |b| {
                    b.primary()
                        .tooltip(if self.model.is_empty() {
                            "Choose a model to send"
                        } else {
                            "Send (Enter) · Shift+Enter for a new line"
                        })
                })
                .disabled(disabled)
                .when(disabled, |b| {
                    b.bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                })
                .on_click(cx.listener(|v, _, w, cx| {
                    if v.watching || v.streaming {
                        v.stop_response(w, cx);
                    } else {
                        v.send(w, cx);
                    }
                    cx.notify()
                }))
            });
        let hint = if can_queue && can_interrupt {
            if cfg!(target_os = "macos") {
                "Return queues a follow-up · ⌘Return interrupts and sends now"
            } else {
                "Enter queues a follow-up · Ctrl+Enter interrupts and sends now"
            }
        } else if can_queue {
            "Press Enter to queue a follow-up"
        } else if self.edit_parent.is_some() {
            "Editing a message · sending starts a new branch · Cancel to discard the edit"
        } else if self.leaf.is_some() {
            "Next message starts a new branch"
        } else if private {
            if self.model.starts_with("remote:") {
                "Incognito · Messages still go to the selected remote server."
            } else {
                "Incognito · History, memory and export are off."
            }
        } else if self.model.starts_with("remote:") {
            "Messages and attachments go to the selected remote server."
        } else {
            "Local models can be inaccurate. Verify important information."
        };
        let editing = self.edit_parent.is_some().then(|| {
            row()
                .gap_2()
                .w_full()
                .max_w(px(780.))
                .pb_1()
                .child(
                    caption(
                        "Editing a message. Sending it starts a new branch.",
                        cx,
                    )
                    .flex_1(),
                )
                .child(
                    control("cancel-edit-message", "Cancel", false, cx).on_click(cx.listener(
                        |v, _, w, cx| {
                            v.cancel_edit_message(w, cx);
                        },
                    )),
                )
        });
        let attachment_error = self.attachment_error.clone().map(|error| {
            crate::observed(row()
                .id("attachment-error")
                .role(Role::Alert)
                .w_full()
                .max_w(px(780.))
                .mb_1()
                .gap_2()
                .px(px(space::MD))
                .py(px(space::SM))
                .rounded(px(radius::GROUP))
                .bg(cx.theme().danger.opacity(0.10))
                .border_1()
                .border_color(cx.theme().danger.opacity(0.32))
                .child(
                    Icon::new(Glyph::CircleAlert)
                        .small()
                        .text_color(cx.theme().danger),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(cx.theme().danger)
                        .child(error),
                )
                .child(
                    icon_button("dismiss-attachment-error", Glyph::X, "Dismiss attachment error")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.attachment_error = None;
                            cx.notify();
                        })),
                ))
        });
        let send_error = self.send_error.clone().map(|error| {
            let copy_key = "copy-send-error";
            let retry = self.failed_send.is_some() || self.failed_regenerate.is_some();
            crate::observed(row()
                .id("composer-send-error")
                .role(Role::Alert)
                .w_full()
                .max_w(px(780.))
                .mb_1()
                .gap_2()
                .px(px(space::MD))
                .py(px(space::SM))
                .rounded(px(radius::GROUP))
                .bg(cx.theme().danger.opacity(0.10))
                .border_1()
                .border_color(cx.theme().danger.opacity(0.32))
                .child(
                    Icon::new(Glyph::CircleAlert)
                        .small()
                        .text_color(cx.theme().danger),
                )
                .child(
                    crate::ember::clamped_text(
                        "composer-send-error-text",
                        error.clone(),
                        2,
                        cx,
                    )
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(cx.theme().danger),
                )
                .when(retry, |r| {
                    r.child(
                        control("retry-send", "Retry", true, cx)
                            .tooltip(format!("Retry with {}", Self::composer_model_name(&self.model)))
                            .disabled(self.busy || self.streaming || self.watching || self.stopping
                                || self.model_operation.is_some() || self.model.is_empty()
                                || self.edit_parent.is_some() || self.opening_chat.is_some())
                            .on_click(cx.listener(|v, _, window, cx| {
                                if v.failed_send.is_some() {
                                    v.retry_failed_send(window, cx);
                                } else if let Some(crate::ChatJobPayload::Regenerate { chat, history, .. }) =
                                    v.failed_regenerate.take()
                                {
                                    v.send_error = None;
                                    v.regenerate_prev_leaf = Some(v.leaf.clone());
                                    if let Some(tip) = history.last().and_then(|m| m["id"].as_str()) {
                                        v.leaf = Some(tip.to_owned());
                                    }
                                    // Use the model now shown in the composer. The next
                                    // draft's attachments belong only to that draft.
                                    let mut options = v.chat_turn_options();
                                    options.clear_attachments();
                                    v.start(Job::Regenerate {
                                        chat, history, model: v.model.clone(), options,
                                    });
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(crate::ember::copy_button(
                    "copy-send-error",
                    copy_key,
                    "Copy details",
                    error,
                    self.copy_feedback_is_copied(copy_key),
                    cx,
                ))
                .child(
                    icon_button("dismiss-send-error", Glyph::X, "Dismiss send error")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.send_error = None;
                            v.failed_send = None;
                            v.failed_regenerate = None;
                            cx.notify();
                        })),
                ))
        });
        column()
            .w_full()
            .items_center()
            .px(px(space::LG + space::SM))
            .pt(px(space::SM))
            .flex_shrink_0()
            .when(self.streaming && !self.streaming_this_chat(), |column| {
                column.child(row()
                    .id("background-reply")
                    .role(Role::Status)
                    .w_full()
                    .max_w(px(780.))
                    .gap_2()
                    .pb_1()
                    .child(crate::ember::spinner(cx))
                    .child(caption(if self.stopping {
                        "Stopping the reply in another chat…"
                    } else {
                        "Waiting for the reply in another chat."
                    }, cx).flex_1())
                    .when(self.streaming_saved_chat() && !self.stopping, |row| {
                        row.child(control("view-active-chat", "View chat", false, cx)
                            .disabled(self.busy || self.opening_chat.is_some())
                            .on_click(cx.listener(|v, _, w, cx| {
                                if v.streaming_saved_chat() {
                                    v.execute(&shell::Entry::Chat(v.streaming_chat.clone()), w, cx);
                                }
                            })))
                    }))
            })
            .when_some(self.queued_follow_up(), |column, prompt| {
                let prompt = if prompt.trim().is_empty() { "Attachment" } else { prompt };
                column.child(crate::observed(row()
                    .id("queued-follow-up")
                    .w_full()
                    .max_w(px(780.))
                    .gap_2()
                    .pb_1()
                    .child(caption("Up next", cx))
                    .child(div().flex_1().min_w_0().child(
                        crate::ember::ellipsis("queued-prompt", prompt.to_owned(), cx)
                    ))
                    .child(control("unqueue-follow-up", "Undo", false, cx)
                        .tooltip("Return the queued message to the composer")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.unqueue_follow_up(w, cx);
                            v.draft.read(cx).focus_handle(cx).focus(w, cx);
                            cx.notify();
                        })))))
            })
            .when_some(editing, |column, banner| column.child(banner))
            .when_some(send_error, |column, banner| column.child(banner))
            .when_some(attachment_error, |column, banner| column.child(banner))
            .child(
                card(cx, radius::CARD)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .max_w(px(780.))
                    .px(px(space::MD))
                    .py(px(space::SM))
                    .drag_over::<ExternalPaths>(|style, _, _, cx| {
                        style
                            .border_color(cx.theme().primary)
                            .bg(cx.theme().accent.opacity(0.45))
                    })
                    .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                        cx.stop_propagation();
                        v.attach_paths(paths.paths().iter().cloned(), cx);
                    }))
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
                                .max_h(px(150.))
                                .child(self.composer_tools(cx)),
                        )
                    })
                    .child(
                        Textarea::new(&self.draft)
                            .on_paste(move |item, _, cx| {
                                composer
                                    .update(cx, |view, cx| view.attach_clipboard(item, cx))
                                    .unwrap_or_default()
                            })
                            .appearance(false)
                            .p_0()
                            .bordered(false)
                            .min_h(px(space::LG * 2.))
                            .max_h(px(140.))
                            .text_size(px(type_scale::BODY))
                            .line_height(relative(1.5)),
                    )
                    .child(bar),
            )
            .child(
                div()
                    .text_size(px(type_scale::CAPTION))
                    .pt(px(3.))
                    .h(px(26.))
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
    }

    pub(crate) fn composer_model_name(model: &str) -> String {
        if let Some(remote) = model.strip_prefix("remote:") {
            format!("Remote · {remote}")
        } else {
            crate::domains::models::picker_name(model)
        }
    }

    pub(crate) fn model_button(&self, cx: &Context<Self>) -> Button {
        let loading = matches!(
            self.model_operation,
            Some(Command::Load(_))
        );
        // Chat can start a selected model on demand. The destination must
        // be visible even before anything is resident on the host.
        let loaded = self.loaded_picker_model();
        let model = match &self.page {
            Page::Chat | Page::Agents if loaded.is_empty() => self.model.as_str(),
            Page::Agent(_) if loaded.is_empty() => self.picker_model(),
            _ => loaded,
        };
        let name = Self::composer_model_name(model);
        let empty = name.is_empty();
        let label = if loading {
            format!("Preparing {name}…")
        } else if empty {
            "Choose Model".to_owned()
        } else {
            name.clone()
        };
        let tooltip = if empty {
            "Choose Model".to_owned()
        } else if loading {
            format!("Preparing {name}…\n{model}")
        } else if model.starts_with("remote:") {
            format!("Messages go to {name}")
        } else if loaded.is_empty() {
            format!("{name}\n{model} · Selected")
        } else {
            format!("{name}\n{model} · Loaded")
        };
        let disabled = self.busy || !self.can_manage()
            || self.streaming || matches!(self.model_operation, Some(Command::Unload))
            || matches!(self.page, Page::Agent(_)) && !self.can_change_agent_model();
        let residency_dot = (!loaded.is_empty() && !loading).then(|| {
            div()
                .size(px(size::STATUS_DOT))
                .rounded_full()
                .flex_shrink_0()
                .bg(crate::chat_extras::residency_color(&self.residency, cx))
        });
        let mut button = crate::ember::button("picker")
            .secondary()
            .small()
            .min_w_0()
            .max_w_full()
            .px(px(space::SM))
            .h(px(CONTROL_HEIGHT))
            .rounded(px(radius::CONTROL))
            .cursor_pointer()
            .disabled(disabled)
            .accessibility_label(label.clone())
            .tooltip(tooltip)
            .on_click(cx.listener(|v, _, w, cx| v.show_picker(Picker::Models, w, cx)));
        if loading {
            button = button.child(crate::ember::spinner(cx));
        } else {
            button = button.child(
                Icon::new(Glyph::Box)
                    .with_size(px(15.))
                    .text_color(cx.theme().primary),
            );
        }
        if let Some(dot) = residency_dot {
            button = button.child(dot);
        }
        button
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(px(type_scale::LABEL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(label),
            )
            .child(
                Icon::new(Glyph::ChevronsUpDown)
                    .with_size(px(11.))
                    .text_color(cx.theme().muted_foreground),
            )
    }

    pub(crate) fn pick_file(&mut self, import: bool, cx: &mut Context<Self>) {
        self.pick_attachment(
            if import {
                ChatFile::Import
            } else {
                ChatFile::Attachment
            },
            cx,
        );
    }

    fn pick_attachment(&mut self, kind: ChatFile, cx: &mut Context<Self>) {
        let import = matches!(kind, ChatFile::Import);
        let images = matches!(kind, ChatFile::Image);
        if !import && !self.can_attach() {
            return;
        }
        let context = self.chat_revision;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: !import,
            prompt: images.then(|| "Attach images".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(files))) = paths.await {
                let _ = this.update(cx, |view, cx| {
                    if view.busy || context != view.chat_revision {
                        return;
                    }
                    if import {
                        if let Some(file) = files.first() {
                            view.start(Job::Work(A::Import(file.to_string_lossy().into_owned())));
                        }
                    } else if images {
                        let (image_files, non_images): (Vec<_>, Vec<_>) =
                            files.into_iter().partition(|p| {
                                mime_guess::from_path(p).first_or_octet_stream().type_() == "image"
                            });
                        if !image_files.is_empty() {
                            view.attach_paths(image_files, cx);
                        }
                        if !non_images.is_empty() {
                            let msg = if non_images.len() == 1 {
                                "Skipped 1 non-image file. Use the paperclip for other files."
                                    .to_owned()
                            } else {
                                format!(
                                    "Skipped {} non-image files. Use the paperclip for other files.",
                                    non_images.len()
                                )
                            };
                            view.attachment_error = Some(match view.attachment_error.take() {
                                Some(existing) => format!("{existing} {msg}"),
                                None => msg,
                            });
                        }
                    } else {
                        view.attach_paths(files, cx);
                    }
                    cx.notify()
                });
            }
        })
        .detach();
    }

    fn can_attach(&self) -> bool {
        self.page == Page::Chat && !self.busy && !self.streaming && self.after_discard.is_none()
    }

    fn model_supports_image(&self) -> bool {
        let Some(model) = self
            .models
            .iter()
            .find(|model| model["id"] == self.model.as_str())
        else {
            return true;
        };
        entries(&model["capabilities"]["input_modalities"])
            .iter()
            .any(|mode| mode == "image")
    }

    pub(crate) fn cancel_edit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_parent = None;
        if self.failed_send.is_none() && self.failed_regenerate.is_none() {
            self.send_error = None;
        }
        if let Some(snapshot) = self.edit_snapshot.take() {
            self.leaf = snapshot.tip;
            self.apply_draft(snapshot.draft, window, cx);
        } else {
            self.options.clear_attachments();
            self.draft_nonempty = false;
            self.draft.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn attachment_supported(&self, path: &std::path::Path) -> bool {
        let Some(model) = self
            .models
            .iter()
            .find(|model| model["id"] == self.model.as_str())
        else {
            return true;
        };
        let caps = &model["capabilities"];
        let modalities = entries(&caps["input_modalities"]);
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        if mime.type_() == "image" {
            modalities.iter().any(|mode| mode == "image")
        } else if mime.type_() == "audio" {
            modalities.iter().any(|mode| mode == "audio")
                || caps["audio_input"] == "native"
        } else if mime.type_() == "video" {
            modalities.iter().any(|mode| mode == "video")
        } else {
            true
        }
    }

    pub(crate) fn attach_paths(
        &mut self,
        paths: impl IntoIterator<Item = std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_attach() {
            let message = "Attachments are unavailable while a reply is running.";
            self.attachment_error = Some(message.into());
            self.status = message.into();
            cx.notify();
            return;
        }
        let mut unavailable = 0;
        let mut oversized = 0;
        let mut unsupported = 0;
        let mut added = 0;
        for path in paths {
            match path.metadata() {
                Ok(meta) if meta.is_file() => {
                    if meta.len() > session::MAX_ATTACHMENT_BYTES as u64 {
                        oversized += 1;
                        continue;
                    }
                    if !self.attachment_supported(&path) {
                        unsupported += 1;
                        continue;
                    }
                    if !self.options.files.contains(&path) {
                        self.attached_file_sizes.insert(path.clone(), meta.len());
                        self.options.files.push(path);
                        added += 1;
                    }
                }
                _ => unavailable += 1,
            }
        }
        let mut messages = Vec::new();
        if oversized > 0 {
            messages.push(format!(
                "Skipped {oversized} {} larger than 32 MB.",
                if oversized == 1 { "file" } else { "files" }
            ));
        }
        if unsupported > 0 {
            messages.push(format!(
                "Skipped {unsupported} {} this model cannot read (unsupported type or input capability).",
                if unsupported == 1 { "file" } else { "files" }
            ));
        }
        if unavailable > 0 {
            messages.push(format!(
                "Skipped {unavailable} unavailable {}.",
                if unavailable == 1 { "item" } else { "items" }
            ));
        }
        if messages.is_empty() {
            self.status.clear();
            self.attachment_error = None;
        } else {
            let message = messages.join(" ");
            self.status = message.clone();
            self.attachment_error = Some(message);
        }
        if added > 0 && self.attachment_error.is_none() {
            self.status.clear();
        }
        cx.notify();
    }

    fn attach_clipboard(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let mut handled = false;
        let mut skipped = None;
        let mut paths = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    handled = true;
                    if self.can_attach() {
                        if !self.model_supports_image() {
                            skipped = Some(
                                "This model cannot read images. Choose a vision model first."
                                    .into(),
                            );
                        } else {
                            match session::validate_clipboard_image(image) {
                                Ok(()) => self
                                    .options
                                    .clipboard_images
                                    .push(std::sync::Arc::new(image.clone())),
                                Err(error) => skipped = Some(error.to_string()),
                            }
                        }
                    }
                }
                ClipboardEntry::ExternalPaths(files) => {
                    handled = true;
                    paths.extend_from_slice(files.paths());
                }
                _ => {}
            }
        }
        if handled && self.can_attach() {
            self.attach_paths(paths, cx);
            if let Some(error) = skipped {
                self.attachment_error = Some(error.clone());
                self.status = error;
            }
            cx.notify();
        } else if handled && !self.can_attach() {
            self.attachment_error =
                Some("Attachments are unavailable while a reply is running.".into());
            self.status = "Attachments are unavailable while a reply is running.".into();
            cx.notify();
        }
        handled
    }

    fn attachment_glyph(name: &str, mime: &str) -> Glyph {
        if mime.starts_with("image/") {
            return Glyph::Image;
        }
        if mime.starts_with("audio/") {
            return Glyph::Mic;
        }
        if mime.starts_with("video/") {
            return Glyph::Video;
        }
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".wav")
            || lower.ends_with(".mp3")
            || lower.ends_with(".m4a")
            || lower.ends_with(".flac")
            || lower.ends_with(".ogg")
        {
            Glyph::Mic
        } else if lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".webp")
            || lower.ends_with(".gif")
            || lower.ends_with(".bmp")
        {
            Glyph::Image
        } else if lower.ends_with(".mp4")
            || lower.ends_with(".mov")
            || lower.ends_with(".webm")
            || lower.ends_with(".mkv")
        {
            Glyph::Video
        } else {
            Glyph::FileText
        }
    }

    pub(crate) fn composer_tools(&self, cx: &Context<Self>) -> Div {
        let mut bar = row().gap_1().flex_wrap().items_start();
        for (i, path) in self.options.files.iter().enumerate() {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let mime = mime_guess::from_path(path)
                .first_or_octet_stream()
                .to_string();
            let glyph = Self::attachment_glyph(&name, &mime);
            let size = self.attached_file_sizes.get(path).copied().unwrap_or(0);
            let wav = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"));
            let remove = icon_button(
                ("remove", i),
                Glyph::X,
                "Remove attachment".to_owned(),
            )
            .ghost()
            .size(px(22.))
            .text_color(cx.theme().muted_foreground)
            .disabled(!self.can_attach())
            .on_click(cx.listener(move |v, _, _, cx| {
                if v.can_attach() && i < v.options.files.len() {
                    let path = v.options.files.remove(i);
                    v.attached_file_sizes.remove(&path);
                    if !v.options.has_attachments() {
                        v.attachment_error = None;
                    }
                    cx.notify()
                }
            }));
            let chip = crate::observed(row()
                .id(("attachment-chip", i))
                .gap_2()
                .px(px(space::SM))
                .py(px(space::XS + space::HAIR))
                .rounded(px(radius::CONTROL))
                .bg(cx.theme().muted)
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    Icon::new(glyph)
                        .small()
                        .text_color(cx.theme().primary),
                )
                .child(
                    column()
                        .gap_0()
                        .min_w_0()
                        .max_w(px(190.))
                        .child(crate::observed(
                            crate::ember::ellipsis(
                                ("attachment-name", i),
                                name.clone(),
                                cx,
                            )
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM),
                        ))
                        .child(caption(
                            if size > 0 {
                                crate::chat_extras::format_bytes(size)
                            } else {
                                mime.clone()
                            },
                            cx,
                        )),
                )
                .when(wav, |r| {
                    r.child(
                        task(
                            ("transcribe", i),
                            "Transcribe WAV",
                            A::Transcribe(path.clone()),
                            cx,
                        )
                        .tooltip("Transcribe this WAV into the draft with whisper.cpp")
                        .disabled(self.busy),
                    )
                })
                .child(remove));
            bar = bar.child(chip);
        }
        for (i, image) in self.options.clipboard_images.iter().enumerate() {
            let (mime, extension) = clipboard_image_type(image.format())
                .unwrap_or(("image/png", "png"));
            let name = format!("Clipboard image.{extension}");
            let size = image.bytes().len() as u64;
            bar = bar.child(
                row()
                    .id(("clipboard-chip", i))
                    .gap_2()
                    .px(px(space::SM))
                    .py(px(space::XS + space::HAIR))
                    .rounded(px(radius::CONTROL))
                    .bg(cx.theme().muted)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(Icon::new(Self::attachment_glyph(&name, mime)).small())
                    .child(
                        column()
                            .gap_0()
                            .min_w_0()
                            .max_w(px(190.))
                            .child(
                                crate::ember::ellipsis(
                                    ("clipboard-name", i),
                                    name.clone(),
                                    cx,
                                )
                                .text_size(px(12.)),
                            )
                            .child(caption(crate::chat_extras::format_bytes(size), cx)),
                    )
                    .child(
                        icon_button(
                            ("clipboard-image", i),
                            Glyph::X,
                            "Remove attachment",
                        )
                        .ghost()
                        .size(px(22.))
                        .text_color(cx.theme().muted_foreground)
                        .disabled(!self.can_attach())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.can_attach() && i < v.options.clipboard_images.len() {
                                v.options.clipboard_images.remove(i);
                                if !v.options.has_attachments() {
                                    v.attachment_error = None;
                                }
                                cx.notify();
                            }
                        })),
                    ),
            );
        }
        for (i, part) in self.options.restored.iter().enumerate() {
            let name = part["brazier_blob"]["name"]
                .as_str()
                .or_else(|| part["name"].as_str())
                .or_else(|| part["image_url"]["url"].as_str().map(|_| "Image"))
                .unwrap_or("image")
                .to_owned();
            let mime = part["brazier_blob"]["mime_type"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            bar = bar.child(
                row()
                    .id(("restored-chip", i))
                    .gap_2()
                    .px(px(space::SM))
                    .py(px(space::XS + space::HAIR))
                    .rounded(px(radius::CONTROL))
                    .bg(cx.theme().muted)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(Icon::new(Self::attachment_glyph(&name, &mime)).small())
                    .child(
                        column()
                            .gap_0()
                            .min_w_0()
                            .max_w(px(190.))
                            .child(
                                crate::ember::ellipsis(
                                    ("restored-name", i),
                                    name.clone(),
                                    cx,
                                )
                                .text_size(px(12.)),
                            )
                            .child(caption("Attached", cx)),
                    )
                    .child(
                        icon_button(
                            ("restored", i),
                            Glyph::X,
                            "Remove attachment",
                        )
                        .ghost()
                        .size(px(22.))
                        .text_color(cx.theme().muted_foreground)
                        .disabled(!self.can_attach())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.can_attach() && i < v.options.restored.len() {
                                v.options.restored.remove(i);
                                if !v.options.has_attachments() {
                                    v.attachment_error = None;
                                }
                                cx.notify()
                            }
                        })),
                    ),
            );
        }
        bar
    }

    pub(crate) fn tools_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        if self.options.private {
            return body.child(caption(
                "Tools, memory, and Computer Use are disabled in incognito chats so nothing leaves or modifies this host.",
                cx,
            ));
        }
        let rows = entries(&self.panel["data"]);
        let supports_tools = self.supports_chat_tools();
        let unavailable_reason = if !supports_tools {
            Some("This model does not advertise tool support.")
        } else if self.busy {
            Some("Wait for the current turn to finish.")
        } else {
            None
        };
        let mut bulk = row().gap_2();
        let all_names: Vec<String> = rows
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect();
        let none_selected = self.options.tools.is_empty() && !self.options.memory;
        let all_selected = (self.options.memory || self.options.private)
            && all_names
                .iter()
                .all(|name| self.options.tools.contains(name));
        bulk = bulk
            .child(
                control("tools-all", "All", all_selected, cx)
                    .disabled(self.busy || !supports_tools || all_selected)
                    .when_some(unavailable_reason, |b, reason| b.tooltip(reason))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.busy && supports_tools {
                            v.options.tools.extend(all_names.iter().cloned());
                            v.options.memory = !v.options.private;
                            if !v.options.private {
                                v.remember();
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                control("tools-none", "None", none_selected, cx)
                    .disabled(self.busy || !supports_tools || none_selected)
                    .when_some(unavailable_reason, |b, reason| b.tooltip(reason))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.busy && supports_tools {
                            v.options.tools.clear();
                            v.options.memory = false;
                            if !v.options.private {
                                v.remember();
                            }
                        }
                        cx.notify();
                    })),
            );
        body = body
            .child(bulk)
            .when(!supports_tools, |d| {
                d.child(caption(
                    "This model does not advertise tool support.",
                    cx,
                ))
            })
            .when(rows.is_empty() && self.options.private, |d| {
                d.child(caption(
                    "No tools available. Add MCP servers in Manage.",
                    cx,
                ))
            })
            .child(hint(
                "The model can use the tools you turn on, starting with your next message.",
                cx,
            ));
        body = self.chat_computer_options(body, cx);
        let mut this_computer: Vec<(usize, &Value)> = Vec::new();
        let mut bundled: Vec<(usize, &Value)> = Vec::new();
        let mut mcp: std::collections::BTreeMap<String, Vec<(usize, &Value)>> =
            std::collections::BTreeMap::new();
        for (i, tool) in rows.iter().enumerate() {
            let source = text(&tool["source"]);
            let name = text(&tool["name"]);
            if source == "mcp" {
                let server = text(&tool["server_name"]);
                let server = if server.is_empty() {
                    "MCP".to_owned()
                } else {
                    server
                };
                mcp.entry(server).or_default().push((i, tool));
            } else if source == "builtin" && name != "computer_use" {
                bundled.push((i, tool));
            } else {
                this_computer.push((i, tool));
            }
        }
        let memory = serde_json::json!({
            "name": "memory", "title": "Search and save memory",
            "description": "Let the model search saved memories and save new ones when needed."
        });
        if !self.options.private {
            bundled.push((rows.len(), &memory));
        }
        let render_group = |mut body: Stateful<Div>,
                                title: String,
                                group: Vec<(usize, &Value)>|
         -> Stateful<Div> {
            if group.is_empty() {
                return body;
            }
            body = body.child(tool_group_label(title, cx));
            for (i, tool) in group {
                let name = text(&tool["name"]);
                let title = tool["title"]
                    .as_str()
                    .filter(|title| !title.is_empty())
                    .unwrap_or(&name)
                    .to_owned();
                let is_memory = i == rows.len();
                let enabled = if is_memory {
                    self.options.memory
                } else {
                    self.options.tools.contains(&name)
                };
                let tooltip = unavailable_reason
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        if enabled {
                            format!("Disable {name}")
                        } else {
                            format!("Enable {name}")
                        }
                    });
                let toggle = crate::ember::toggle(if is_memory { ElementId::from("recall") } else { ("tool", i).into() })
                    .label(title)
                    .checked(enabled)
                    .disabled(self.busy || !supports_tools)
                    .tooltip(tooltip)
                    .on_change(cx.listener(move |v, _, _, cx| {
                        if v.busy || !supports_tools {
                            return;
                        }
                        if is_memory {
                            v.options.memory = !v.options.memory;
                        } else if !v.options.tools.remove(&name) {
                            v.options.tools.insert(name.clone());
                        }
                        if !v.options.private {
                            v.remember();
                        }
                        cx.notify()
                    }));
                body = body.child(tool_row(
                    toggle,
                    (tool["network"] == true).then_some(i),
                    text(&tool["description"]),
                    cx,
                ));
            }
            body
        };
        for (title, group) in [
            ("This computer".to_owned(), this_computer),
            ("Bundled".to_owned(), bundled),
        ] {
            body = render_group(body, title, group);
        }
        for (server, group) in mcp {
            body = render_group(body, format!("MCP server · {server}"), group);
        }
        body
    }

    /// Computer Use in the chat tools list. It stays listed when the model cannot
    /// use it, so the reason can be seen.
    fn chat_computer_options(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        if self.chat_computer_active {
            body = body.child(
                row()
                    .flex_wrap()
                    .gap(px(space::SM))
                    .child(
                        control("stop-chat-computer", "Stop Computer Use", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.close_chat_computer();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        control(
                            "open-chat-live-sidebar",
                            if self.computer.live.open {
                                "Hide Live View"
                            } else {
                                "Open Live View"
                            },
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.toggle_live_sidebar(w, cx);
                        })),
                    ),
            );
        }
        // Without tools there is nothing to turn on, and the list says so already.
        if self.options.private
            || cfg!(windows)
            || self.model.is_empty()
            || !self.supports_chat_tools()
        {
            return body;
        }
        let available = self.chat_computer_available();
        let enabled = available && self.chat_computer.enabled;
        let desktop_available = self.chat_desktop_available();
        body.child(
            column().gap(px(space::XS)).pt_2().border_t_1().border_color(cx.theme().border)
                .child(crate::ember::toggle("chat-computer")
                    .label("Computer Use")
                    .checked(enabled)
                    .disabled(self.busy || !available)
                    .on_change(cx.listener(|v, _, _, cx| {
                        v.update_chat_computer(ChatComputerConfig {
                            enabled: !v.chat_computer.enabled,
                            ..v.chat_computer.clone()
                        });
                        cx.notify();
                    })))
                .child(hint(if available {
                    "Let the model use a browser, simulators, or this computer. Off by default in Chat and remembered once changed."
                } else {
                    NEEDS_VISION
                }, cx))
                .when(enabled, |settings| {
                    settings.child(row().gap(px(space::MD)).flex_wrap().children(
                        [
                            ("browser", "Browser"),
                            ("desktop", "This Computer"),
                            ("android", "Android"),
                            ("ios_simulator", "iOS Simulator"),
                        ]
                        .into_iter()
                            .chain(self.chat_isolated_available().then_some(("isolated", "Isolated Desktop")))
                            .map(|(target, label)| {
                                crate::ember::toggle(format!("chat-computer-{target}"))
                                    .label(label)
                                    .checked(self.chat_computer.targets.contains(target))
                                    .disabled(self.busy || (target == "desktop" && !desktop_available))
                                    .on_change(cx.listener(move |v, on, _, cx| {
                                        v.update_chat_computer(v.chat_computer.with_target(target, *on));
                                        cx.notify();
                                    }))
                            }),
                    )).child(crate::ember::toggle("chat-computer-without-asking")
                        .label("Allow without asking")
                        .checked(self.chat_computer.without_asking)
                        .disabled(self.busy)
                        .on_change(cx.listener(|v, _, _, cx| {
                            v.update_chat_computer(ChatComputerConfig {
                                without_asking: !v.chat_computer.without_asking,
                                ..v.chat_computer.clone()
                            });
                            cx.notify();
                        })))
                        .child(hint("Actions run without a prompt in Chat.", cx))
                }),
        )
    }

    fn memories_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let pref = &self.panel["preferences"];
        let enabled = pref["enabled"] != false;
        if let Some(enabled_value) = pref["enabled"].as_bool() {
            body = body.child(
                row()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::MEDIUM).child("Memory"))
                            .child(caption("Let chats save and recall facts on this host.", cx)),
                    )
                    .child(
                        crate::ember::toggle("memory-enabled")
                            .checked(enabled_value)
                            .disabled(self.busy)
                            .on_change(cx.listener(|v, on: &bool, _, cx| {
                                v.start(Job::Work(A::MemoryPreference(
                                    serde_json::json!({"enabled": *on}),
                                )));
                                cx.notify();
                            })),
                    ),
            );
        }
        if pref.is_object() {
            if enabled {
                let current = text(&pref["dreaming"]);
                let mut modes = crate::ember::group(cx);
                for (mode, label) in [("off", "Off"), ("ask", "Ask"), ("auto", "Auto")] {
                    modes = modes.child(
                        crate::ember::segment(mode, label, current == mode, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.start(Job::Work(A::MemoryPreference(
                                    serde_json::json!({"dreaming": mode}),
                                )));
                                cx.notify();
                            })),
                    );
                }
                let dreaming = row()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::MEDIUM).child("Dreaming"))
                            .child(caption("Review recent chats in the background to distill memories.", cx)),
                    )
                    .child(modes);
                body = body
                    .child(dreaming)
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                task(
                                    "memory-dreaming",
                                    "Dreaming schedule",
                                    A::Visit(Page::Preferences(
                                        crate::settings::Section::Automations,
                                    )),
                                    cx,
                                )
                                .ghost()
                                .icon(Glyph::ChevronRight),
                            )
                            .child(
                                task(
                                    "memory-chat-settings",
                                    "Chat memory settings",
                                    A::Visit(Page::Preferences(crate::settings::Section::Chat)),
                                    cx,
                                )
                                .ghost()
                                .icon(Glyph::ChevronRight),
                            ),
                    );
            } else {
                body = body
                    .child(crate::ember::notice_kind(
                        "Memory is disabled on this host. Recall and dreaming controls are unavailable until memory is enabled.",
                        crate::ember::NoticeKind::Warning,
                        cx,
                    ))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(task(
                                "memory-dreaming",
                                "Dreaming in Automations",
                                A::Visit(Page::Preferences(
                                    crate::settings::Section::Automations,
                                )),
                                cx,
                            ))
                            .child(task(
                                "memory-chat-settings",
                                "Chat memory settings",
                                A::Visit(Page::Preferences(crate::settings::Section::Chat)),
                                cx,
                            )),
                    );
            }
        }
        if let Some(id) = self.fields.editing_memory.clone() {
            body = body.child(
                card(cx, radius::CARD)
                    .p(px(space::MD))
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(heading("Edit memory"))
                    .child(caption("Update the saved fact. Keep it self-contained and specific.", cx))
                    .child(form(
                        &self.fields.memory,
                        "Save edit",
                        move |_, v, _| A::EditMemory(id.clone(), v),
                        cx,
                    ))
                    .child(
                        control("cancel-edit", "Cancel edit", false, cx).on_click(cx.listener(
                            |v, _, w, cx| {
                                v.fields.editing_memory = None;
                                v.fields.memory.update(cx, |s, cx| s.set_value("", w, cx));
                                cx.notify()
                            },
                        )),
                    ),
            );
        } else {
            body = body
                .child(
                    section_card(cx)
                        .child(heading("Add a memory"))
                        .child(caption(
                            "Save a fact or preference the model may recall in later chats. Incognito chats never read or write memories.",
                            cx,
                        ))
                        .child(form(
                            &self.fields.memory,
                            "Remember",
                            |_, v, _| A::Memory(v),
                            cx,
                        )),
                )
                .child(
                    section_card(cx)
                        .child(heading("Find memories"))
                        .child(caption(
                            "Results update as you type.",
                            cx,
                        ))
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div().flex_1().min_w(px(180.)).child(
                                        crate::ember::field(&self.fields.memory_search, cx)
                                            .aria_label("Search memories"),
                                    ),
                                )
                                .child(
                                    div().w(px(130.)).flex_shrink_0().child(
                                        crate::ember::field(&self.fields.memory_kind, cx)
                                            .aria_label("Memory kind filter"),
                                    ),
                                )
                                .child(
                                    div().w(px(130.)).flex_shrink_0().child(
                                        crate::ember::field(&self.fields.memory_source, cx)
                                            .aria_label("Memory source filter"),
                                    ),
                                )
                                .child(
                                    crate::ember::toggle("memory-pinned-filter")
                                        .label("Pinned only")
                                        .checked(self.memory_pinned_only)
                                        .on_change(cx.listener(|v, on, _, cx| {
                                            v.memory_pinned_only = *on;
                                            v.schedule_memory_search(cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    control("memory-search-now", "Search now", false, cx)
                                        .disabled(self.busy || self.memory_loading)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            let params = v.memory_query_params(0, cx);
                                            v.memory_loading = true;
                                            v.start(Job::Work(A::MemoryQuery(params)));
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(self.memory_loading, |d| {
                            d.child(
                                row()
                                    .gap_2()
                                    .items_center()
                                    .child(crate::ember::spinner(cx))
                                    .child(caption("Searching memories…", cx)),
                            )
                        }),
                );
        }
        let query = self
            .fields
            .memory_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let kind_filter = self
            .fields
            .memory_kind
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let source_filter = self
            .fields
            .memory_source
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let all_rows = entries(&self.panel["data"]);
        let rows: Vec<(usize, &Value)> = all_rows
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                let matches_query = query.is_empty()
                    || text(&m["text"]).to_lowercase().contains(&query)
                    || text(&m["kind"]).to_lowercase().contains(&query)
                    || text(&m["source"]).to_lowercase().contains(&query)
                    || entries(&m["tags"]).iter().any(|tag| {
                        text(tag).to_lowercase().contains(&query)
                    });
                let matches_kind = kind_filter.is_empty()
                    || text(&m["kind"]).to_lowercase().contains(&kind_filter);
                let matches_source = source_filter.is_empty()
                    || text(&m["source"]).to_lowercase().contains(&source_filter);
                let matches_pinned = !self.memory_pinned_only || m["pinned"] == true;
                matches_query && matches_kind && matches_source && matches_pinned
            })
            .collect();
        let filtering = !query.is_empty()
            || !kind_filter.is_empty()
            || !source_filter.is_empty()
            || self.memory_pinned_only;
        if all_rows.is_empty() && !self.memory_loading {
            body = body.child(crate::ember::empty_state(
                Glyph::Brain,
                if filtering { "No matching memories" } else { "No saved memories yet" },
                if filtering {
                    "Try a different search, kind, source or pinned filter."
                } else {
                    "Add a fact above or let chat remember things for you."
                },
                cx,
            ));
        } else if rows.is_empty() && !self.memory_loading {
            body = body.child(crate::ember::empty_state(
                Glyph::Brain,
                "No matching memories",
                "No local memory matches those filters yet. Clear the filters or search the host again.",
                cx,
            ));
        }
        for (i, m) in rows {
            let pinned = m["pinned"] == true;
            let key = text(&m["id"]);
            let val = text(&m["text"]);
            let del_key = key.clone();
            let confirming = self.fields.deleting_memory.as_ref() == Some(&key);
            let (delete_icon, delete_confirm): (Option<AnyElement>, Option<AnyElement>) =
                if confirming {
                    (
                        None,
                        Some(
                            row()
                                .gap_1()
                                .child(
                                    task(
                                        ("delete-mem", i),
                                        "Confirm delete",
                                        A::DeleteMemory(key.clone()),
                                        cx,
                                    )
                                    .danger(),
                                )
                                .child(
                                    control(("cancel-delete-mem", i), "Cancel", false, cx)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.fields.deleting_memory = None;
                                            cx.notify();
                                        })),
                                )
                                .into_any_element(),
                        ),
                    )
                } else {
                    (
                        Some(
                            icon_button(("delete-mem", i), Glyph::Trash, "Delete memory")
                                .disabled(self.busy)
                                .text_color(cx.theme().muted_foreground)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.fields.deleting_memory = Some(del_key.clone());
                                    cx.notify()
                                }))
                                .into_any_element(),
                        ),
                        None,
                    )
                };
            let edit = icon_button(("edit-mem", i), Glyph::Pencil, "Edit memory")
                .text_color(cx.theme().muted_foreground)
                .on_click(cx.listener(
                move |v, _, w, cx| {
                    v.fields.editing_memory = Some(key.clone());
                    v.fields
                        .memory
                        .update(cx, |s, cx| s.set_value(val.clone(), w, cx));
                    cx.notify()
                },
            ));
            let kind = text(&m["kind"]);
            let source = text(&m["source"]);
            let tags = entries(&m["tags"])
                .iter()
                .filter_map(Value::as_str)
                .map(|tag| format!("#{tag}"))
                .collect::<Vec<_>>();
            let mut meta = Vec::new();
            if let Some(created) = m["created_at"].as_str().filter(|s| !s.is_empty()) {
                meta.push(format!("Created {}", crate::ember::humanize_timestamp(created)));
            }
            if let Some(updated) = m["updated_at"].as_str().filter(|s| !s.is_empty()) {
                meta.push(format!("Updated {}", crate::ember::humanize_timestamp(updated)));
            }
            let mut content = column()
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .child(div().w_full().child(text(&m["text"])))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .when(pinned, |r| {
                            r.child(crate::ember::badge(
                                "Pinned",
                                crate::ember::Tone::Accent,
                                cx,
                            ))
                        })
                        .when(!kind.is_empty(), |r| {
                            r.child(crate::ember::badge(
                                kind.clone(),
                                crate::ember::Tone::Neutral,
                                cx,
                            ))
                        })
                        .when(!source.is_empty(), |r| {
                            r.child(crate::ember::badge(
                                format!("From {source}"),
                                crate::ember::Tone::Info,
                                cx,
                            ))
                        }),
                );
            if !tags.is_empty() {
                content = content.child(caption(tags.join(" "), cx));
            }
            if !meta.is_empty() {
                content = content.child(caption(meta.join(" · "), cx));
            }
            body = body.child(
                card(cx, radius::GROUP)
                    .p(px(space::SM))
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        row()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .child(content.flex_1())
                            .child(
                                row()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(space::HAIR))
                                    .child({
                                        let id = text(&m["id"]);
                                        icon_button(
                                            ("pin", i),
                                            Glyph::Star,
                                            if pinned { "Unpin" } else { "Pin" },
                                        )
                                        .text_color(if pinned {
                                            cx.theme().primary
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.start(Job::Work(A::Pin(id.clone(), !pinned)));
                                            cx.notify();
                                        }))
                                    })
                                    .child(edit)
                                    .when_some(delete_icon, |r, b| r.child(b)),
                            ),
                    )
                    .when_some(delete_confirm, |d, b| {
                        d.child(
                            row()
                                .w_full()
                                .justify_end()
                                .gap_2()
                                .child(caption("Delete this memory?", cx))
                                .child(b),
                        )
                    }),
            );
        }
        let has_more = self.memory_has_more || self.panel["has_more"] == true;
        if has_more {
            let offset = all_rows.len();
            body = body.child(
                div().flex().justify_center().w_full().child(
                    control(
                        "memory-load-more",
                        if self.memory_loading { "Loading…" } else { "Load more memories" },
                        false,
                        cx,
                    )
                    .disabled(self.busy || self.memory_loading)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let params = v.memory_query_params(offset, cx);
                        v.memory_loading = true;
                        v.start(Job::Work(A::MemoryQuery(params)));
                        cx.notify();
                    })),
                ),
            );
        }
        if let Some(total) = self.memory_total {
            body = body.child(caption(
                format!("Showing {} of {total} memories", all_rows.len()),
                cx,
            ));
        }
        body
    }

    pub(crate) fn settings_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if self.page == Page::Settings {
            body = body.child(hint("Defaults for every model on this host. A model's own settings take precedence.", cx));
        }
        body = self.chat_settings_panel(body, cx);
        let label_for = |name: &'static str| {
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .pt_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(name)
        };
        body = body.child(label_for("Conversations"));
        if !self.chat.is_empty() {
            body = body.child(form(
                &self.fields.title,
                "Rename",
                |v, t, _| A::Rename(v.chat.clone(), t),
                cx,
            ));
        }
        let mut history = row().gap_2().flex_wrap().child(
            control("import", "Import JSON", false, cx)
                .disabled(self.busy || self.options.private)
                .tooltip(if self.options.private {
                    "Import is unavailable in incognito chats."
                } else {
                    "Import a conversation JSON file"
                })
                .on_click(cx.listener(|v, _, _, cx| v.pick_file(true, cx))),
        );
        history = history.child(
            control("export", "Export JSON to Downloads", false, cx)
                .disabled(self.busy || (self.chat.is_empty() && !self.options.private))
                .tooltip(if self.options.private {
                    "Export is unavailable in incognito chats."
                } else {
                    "Export this conversation as JSON to Downloads"
                })
                .on_click(cx.listener(|v, _, _, cx| {
                    if v.options.private {
                        v.status = "Export is unavailable for incognito chats.".into();
                    } else if v.chat.is_empty() {
                        v.status = "Open a saved conversation before exporting.".into();
                    } else {
                        v.start(Job::Work(A::Export(v.chat.clone())));
                    }
                    cx.notify();
                })),
        );
        if !self.chat.is_empty() && !self.options.private {
            history = if self.confirm_delete {
                history.child(
                    row().gap_2().flex_wrap()
                        .child(task(
                            "confirm",
                            "Confirm permanent deletion",
                            A::Remove(self.chat.clone()),
                            cx,
                        ))
                        .child(
                            control("cancel-delete-chat", "Cancel", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.confirm_delete = false;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            } else {
                history.child(
                    control("delete", "Delete chat…", false, cx)
                        .text_color(cx.theme().danger)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.confirm_delete = true;
                            cx.notify();
                        })),
                )
            };
        }
        body.child(history)
    }
}

fn message_status_label(status: &str) -> String {
    match status.to_lowercase().as_str() {
        "queued" | "pending" | "sending" => "Queued".into(),
        "cancelled" | "canceled" => "Cancelled".into(),
        "failed" | "error" => "Failed".into(),
        "superseded" => "Superseded".into(),
        "partial" => "Partial".into(),
        other => {
            let mut chars = other.replace('_', " ").chars().collect::<Vec<_>>();
            if let Some(first) = chars.first_mut() {
                *first = first.to_ascii_uppercase();
            }
            chars.into_iter().collect()
        }
    }
}
