pub(crate) mod media;
pub(crate) mod requests;
pub(crate) mod rich_text;

use crate::panels::{entries, form};
use crate::domains::computer::chat_hook::{ChatComputerConfig, ChatComputerDecision, can_use_desktop_target};
use crate::shell::Picker;
use crate::workspace::Action as A;
use crate::*;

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

pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
    match view.page {
        Page::Chat => pane.child(view.conversation(window, cx)),
        _ => pane.child(view.workspace_panel(cx, |body| match view.page {
            Page::Tools => view.tools_panel(body, cx),
            Page::Memories => view.memories_panel(body, cx),
            Page::Settings => view.settings_panel(body, cx),
            _ => unreachable!(),
        })),
    }
}

impl Desktop {
    pub(crate) fn chat_status_notice(&self, cx: &Context<Self>) -> Div {
        let log = self.status.clone();
        let escaped = log.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let details = div()
            .id("chat-status-details")
            .flex_1()
            .min_w_0()
            .max_h(px(144.))
            .overflow_y_scroll()
            .child(
                gpui_kit::component::text::TextView::html(
                    "chat-status-text",
                    format!("<pre>{escaped}</pre>"),
                )
                .selectable(true)
                .text_size(px(12.)),
            );
        #[cfg(test)]
        let details = {
            use gpui_kit::TestSupportExt as _;
            details.test_support()
        };
        let copied = self.copy_feedback_is_copied("copy-chat-status");
        notice_body(details, notice_kind_for_text(&log), cx)
            .flex_shrink_0()
            .items_start()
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
        options.chat_computer = self.chat_computer_target();
        options.chat_computer_grants = self.chat_computer_grants.clone();
        options
    }

    fn chat_computer_target(&self) -> Option<&'static str> {
        if !self.chat_computer_available() {
            return None;
        }
        self.configured_chat_computer_target()
    }

    pub(crate) fn configured_chat_computer_target(&self) -> Option<&'static str> {
        if !self.chat_computer.enabled || cfg!(windows) {
            return None;
        }
        match self.chat_computer.target.as_str() {
            "browser" => Some("browser"),
            "desktop" if self.chat_desktop_available() => Some("desktop"),
            _ => None,
        }
    }

    pub(crate) fn chat_desktop_available(&self) -> bool {
        self.queue_client.as_ref().is_some_and(|client| {
            can_use_desktop_target(client.local_control && client.api().is_local(), cfg!(windows))
        })
    }

    pub(crate) fn update_chat_computer(&mut self, config: ChatComputerConfig) {
        if !cfg!(test)
            && let Err(error) = config.save(&brazier_protocol::desktop::default_data_dir())
        {
            self.status = format!("{error:#}");
            return;
        }
        if !config.enabled || config.target != self.chat_computer.target {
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
        let Some(target) = self.configured_chat_computer_target() else { return false; };
        session::approval_journal(&self.preference_scope, chat)
            .and_then(|journal| journal.load())
            .is_ok_and(|approval| approval.is_some_and(|approval| approval.target == target))
    }

    pub(crate) fn resume_chat_computer(&mut self) {
        if self.streaming || self.options.private || self.page != Page::Chat
            || !self.interrupted_chat_computer(&self.chat)
        {
            return;
        }
        let mut options = self.chat_turn_options();
        options.chat_computer = self.configured_chat_computer_target();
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
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            .flex_1()
            .min_h_0()
            .items_center()
            .gap(px(space::LG + space::SM))
            .px(px(space::LG + space::SM))
            .py(px(space::LG));
        if self.messages.is_empty() && !self.busy && self.reply.is_empty() {
            let private = self.options.private;
            thread = thread.child(
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(space::MD))
                    .child(tile(private, cx))
                    .child(
                        div()
                            .text_size(px(type_scale::TITLE))
                            .line_height(relative(1.2))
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
                    .when(!private && !self.model.is_empty() && self.draft.read(cx).value().is_empty(), |d| {
                        d.child(row().gap_2().flex_wrap().justify_center().children(
                            [
                                "Explain a concept",
                                "Brainstorm ideas",
                                "Help me write",
                            ].into_iter().enumerate().map(|(index, prompt)| {
                                control(("chat-starter", index), prompt, false, cx)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.draft.update(cx, |draft, cx| {
                                            draft.set_value(prompt, w, cx);
                                        });
                                        v.draft.read(cx).focus_handle(cx).focus(w, cx);
                                        cx.notify();
                                    }))
                            }),
                        ))
                    })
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
        let rows = chat_extras::display_rows(branch(&self.messages, self.leaf.as_deref()));
        for (i, display_row) in rows.into_iter().enumerate() {
            let chat_extras::DisplayRow {
                message: m,
                trace,
                answer: body,
                branch_id,
                has_array_content,
            } = display_row;
            let user = m["role"] == "user";
            let id = branch_id;
            let label = if user { "You" } else { "Brazier" };
            let copy = body.clone();
            let copy_key = format!("copy-message-{i}");
            let copied = self.copy_feedback_is_copied(&copy_key);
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
                        .when(!user, |d| {
                            let model = text(&m["model"]);
                            d.when(!model.is_empty(), |d| d.child(model_name(&model)))
                        })
                        .when(
                            matches!(
                                m["status"].as_str(),
                                Some("cancelled" | "canceled" | "failed" | "queued" | "superseded")
                            ),
                            |d| {
                                let status = text(&m["status"]);
                                d.child(crate::ember::badge(
                                    status.replace('_', " "),
                                    crate::ember::Tone::from_status(&status),
                                    cx,
                                ))
                            },
                        ),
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
                            if !view.busy && !view.streaming && !view.watching {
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
                        v.copy_to_clipboard(copy_key.clone(), copy.clone(), cx);
                    })),
                );
            if !user && !self.busy && !self.watching && !self.streaming
                && self.model_operation.is_none() && !self.model.is_empty()
            {
                let parent_turn = text(&m["parent_id"]);
                if !parent_turn.is_empty() {
                    header = header.child(
                        icon_button(("retry-asst", i), Glyph::RotateCw, "Regenerate")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.model_operation.is_some() {
                                    return;
                                }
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
                {
                    let (original, restored) = session::edit_content(&m["content"]);
                    let parent = text(&m["parent_id"]);
                    header = header.child(
                        icon_button(("edit", i), Glyph::Pencil, "Edit")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                if v.streaming {
                                    return;
                                }
                                if v.edit_snapshot.is_none() || v.edit_parent.as_deref() != Some(parent.as_str()) {
                                    v.edit_snapshot = Some(EditSnapshot {
                                        tip: v.leaf.clone(),
                                        draft: v.draft.read(cx).value().to_string(),
                                        files: v.options.files.clone(),
                                        images: v.options.clipboard_images.clone(),
                                        restored: v.options.restored.clone(),
                                    });
                                }
                                // Show only the context before the edited message.
                                v.leaf = Some(parent.clone());
                                v.options.clear_attachments();
                                v.options.restored = restored.clone();
                                v.edit_parent = Some(parent.clone());
                                v.draft.update(cx, |s, cx| {
                                    s.set_value(original.clone(), window, cx)
                                });
                                v.draft.read(cx).focus_handle(cx).focus(window, cx);
                                v.status.clear();
                                cx.notify()
                            })),
                    );
                }
                if self.model_operation.is_none() && !self.model.is_empty() {
                    header = header.child(
                        icon_button(("retry", i), Glyph::RotateCw, "Regenerate")
                            .ghost()
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.streaming || v.model_operation.is_some() {
                                    return;
                                }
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
                        .disabled(self.busy || self.streaming || self.watching || next.is_none())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(next) = &next {
                                v.leaf = Some(session::descendant(&v.messages, next));
                                if !v.is_near_bottom() {
                                    v.scroll.scroll_to_item(i);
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
                        idx.checked_sub(1),
                    ))
                    .child(
                        div()
                            .px(px(4.))
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}/{}", idx + 1, siblings.len())),
                    )
                    .child(step(
                        "next",
                        Glyph::ChevronRight,
                        "Next branch",
                        Some(idx + 1),
                    ));
            }
            thread = thread.child(
                row()
                    .id(("chat-row", i))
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
                            .gap(px(space::XS))
                            .child(header)
                            .when(show, |d| d.child(chat_extras::render_trace(&trace, cx)))
                            .when(!body.is_empty(), |d| {
                                d.child(markdown(("message", i), &body))
                            })
                            .when(has_array_content, |d| {
                                d.child(self.chat_attachments(&m, cx))
                            }),
                    ),
            );
        }
        let live_trace = chat_extras::TurnTrace {
            reasoning: self.reasoning.clone(),
            tools: self.chat_tools.clone(),
        };
        if self.streaming_here() {
            let expanded = !self.details.contains("live-trace");
            if live_trace.is_empty() && self.reply.is_empty() {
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
                                        .child(crate::ember::spinner(cx))
                                        .child(caption(
                                            if self.status.is_empty() {
                                                "Thinking…".to_owned()
                                            } else {
                                                self.status.clone()
                                            },
                                            cx,
                                        )),
                                ),
                        ),
                );
            }
            if live_trace.is_empty() && self.reply.is_empty() {
                // Placeholder already rendered above.
            } else {
            thread =
                thread.child(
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
                                        .child(crate::ember::spinner(cx))
                                        .when(!live_trace.is_empty(), |header| {
                                            header.child(
                                                control(
                                                    "live-details",
                                                    live_trace.summary(),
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
                                .when(expanded, |d| {
                                    d.child(chat_extras::render_trace(&live_trace, cx))
                                })
                                .when(!self.reply.is_empty(), |d| {
                                    d.child(markdown("reply", &self.reply))
                                }),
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
                                        if proposal.target == "desktop" {
                                            "Computer Use · This computer"
                                        } else {
                                            "Computer Use · Browser"
                                        },
                                        cx,
                                    )),
                            )
                            .child(caption(
                                if proposal.target == "desktop" {
                                    "Brazier wants to control the desktop on this computer."
                                } else {
                                    "Brazier wants to operate the browser for this chat."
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
        if self.watching {
            thread = thread.child(caption("Finishing the reply on the host…", cx));
        }
        column()
            .id("chat-drop")
            .relative()
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                v.attach_paths(paths.paths().iter().cloned(), cx);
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

    pub(crate) fn composer_trigger(&self, picker: Picker, button: Button) -> Div {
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
        let attached = self.options.has_attachments();
        let composer = cx.weak_entity();
        let focused = self.draft.read(cx).focus_handle(cx).is_focused(window);
        let stopping = self.streaming_here() || self.watching;
        let disabled = self.stopping || !stopping
            && (self.busy
                || self.streaming
                || self.model_operation.is_some()
                || self.model.is_empty()
                || (!attached && self.draft.read(cx).value().trim().is_empty()));
        let tools = self.options.tools.len() + usize::from(self.chat_computer_target().is_some());
        let bar = row()
            .gap(px(12.))
            .w_full()
            .child(
                icon_button("file", Glyph::Paperclip, "Attach files")
                    .disabled(!self.can_attach())
                    .on_click(cx.listener(|v, _, _, cx| v.pick_file(false, cx))),
            )
            .child(
                icon_button("paste-img", Glyph::Image, "Paste image from clipboard")
                    .disabled(!self.can_attach())
                    .on_click(cx.listener(|v, _, _, cx| v.paste_clipboard_image(cx))),
            )
            .when(!private, |d| {
                d.child(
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
                            .when(tools > 0 || self.options.memory, |b| {
                                b.bg(cx.theme().accent).text_color(cx.theme().primary)
                            })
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
            .when(self.can_interrupt_chat(cx), |bar| bar.child(
                icon_button("interrupt-chat", Glyph::Zap, "Interrupt")
                    .tooltip("Stop the current reply and send this now (Ctrl/⌘+Enter)")
                    .primary()
                    .on_click(cx.listener(|v, _, _, cx| v.interrupt_and_send(cx))),
            ))
            .child(
                icon_button(
                    "send",
                    if stopping {
                        Glyph::Square
                    } else {
                        Glyph::ArrowUp
                    },
                    if self.stopping { "Stopping…" } else if stopping { "Stop" } else { "Send" },
                )
                .when(stopping, |b| b.danger())
                .when(!stopping, |b| {
                    b.primary()
                        .tooltip("Send (Return) · Shift+Return for a new line")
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
        let hint = if self.edit_parent.is_some() {
            "Editing a message · sending starts a new branch · Cancel to discard the edit"
        } else if self.leaf.is_some() {
            "Next message starts a new branch"
        } else if private {
            "Incognito: this chat is not saved to history. Tools and memory are off."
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
                            v.edit_parent = None;
                            if let Some(snapshot) = v.edit_snapshot.take() {
                                v.leaf = snapshot.tip;
                                v.options.files = snapshot.files;
                                v.options.clipboard_images = snapshot.images;
                                v.options.restored = snapshot.restored;
                                v.draft.update(cx, |s, cx| {
                                    s.set_value(snapshot.draft, w, cx)
                                });
                            } else {
                                v.options.clear_attachments();
                                v.draft.update(cx, |s, cx| s.set_value("", w, cx));
                            }
                            cx.notify();
                        },
                    )),
                )
        });
        column()
            .w_full()
            .items_center()
            .px(px(space::LG + space::SM))
            .pt(px(space::SM))
            .flex_shrink_0()
            .when_some(editing, |column, banner| column.child(banner))
            .child(
                card(cx, radius::CARD)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .max_w(px(780.))
                    .px(px(space::MD))
                    .py(px(space::SM))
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

    pub(crate) fn model_button(&self, cx: &Context<Self>) -> Button {
        let model = self.picker_model();
        let name = model_name(model);
        crate::ember::select(
            "picker",
            if name.is_empty() && self.page == Page::Chat {
                "Choose Model".to_owned()
            } else if name.is_empty() {
                "No Model Selected".to_owned()
            } else if self.page == Page::Chat && matches!(self.model_operation, Some(Command::Load(_))) {
                format!("Loading {name}…")
            } else {
                name
            },
            Some(Glyph::Box),
            cx,
        )
            .disabled(self.busy
                || self.page == Page::Chat && self.model_operation.is_some()
                || matches!(self.page, Page::Agent(_)) && !self.can_change_agent_model())
            .max_w_full()
            .accessibility_label("Choose Model")
            .tooltip(if model.is_empty() {
                "Choose Model".to_owned()
            } else {
                model.to_owned()
            })
            .on_click(cx.listener(|v, _, w, cx| v.show_picker(Picker::Models, w, cx)))
    }

    pub(crate) fn pick_file(&mut self, import: bool, cx: &mut Context<Self>) {
        if !import && !self.can_attach() {
            return;
        }
        let context = self.chat_revision;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: !import,
            prompt: None,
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

    fn attach_paths(
        &mut self,
        paths: impl IntoIterator<Item = std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_attach() {
            return;
        }
        let mut skipped = 0;
        let mut unsupported = 0;
        for path in paths {
            if path
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= 32 * 1024 * 1024)
            {
                if !self.attachment_supported(&path) {
                    unsupported += 1;
                    continue;
                }
                if !self.options.files.contains(&path) {
                    self.options.files.push(path);
                }
            } else {
                skipped += 1;
            }
        }
        self.status = if skipped > 0 {
            format!("Skipped {skipped} unavailable or oversized items. Select files up to 32 MB.")
        } else if unsupported > 0 {
            format!("Skipped {unsupported} files this model cannot read.")
        } else {
            String::new()
        };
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
                        match session::validate_clipboard_image(image) {
                            Ok(()) => self
                                .options
                                .clipboard_images
                                .push(std::sync::Arc::new(image.clone())),
                            Err(error) => skipped = Some(error.to_string()),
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
                self.status = error;
            }
            cx.notify();
        }
        handled
    }

    fn paste_clipboard_image(&mut self, cx: &mut Context<Self>) {
        if !cx
            .read_from_clipboard()
            .is_some_and(|item| self.attach_clipboard(&item, cx))
        {
            self.status = "No image or files found in the clipboard.".into();
            cx.notify();
        }
    }

    pub(crate) fn composer_tools(&self, cx: &Context<Self>) -> Div {
        let mut bar = row().gap_1().flex_wrap();
        for (i, path) in self.options.files.iter().enumerate() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if mime_guess::from_path(path)
                .first()
                .is_some_and(|m| m.type_() == "image")
            {
                bar = bar.child(
                    img(path.clone())
                        .w(px(52.))
                        .h(px(52.))
                        .object_fit(ObjectFit::Contain),
                );
            }
            bar = bar.child(
                control(("remove", i), format!("Remove {name}"), false, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        if v.can_attach() && i < v.options.files.len() {
                            v.options.files.remove(i);
                            cx.notify()
                        }
                    },
                )),
            );
            if !self.options.private
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            {
                bar = bar.child(task(
                    ("transcribe", i),
                    "Transcribe WAV",
                    A::Transcribe(path.clone()),
                    cx,
                ))
            }
        }
        for (i, image) in self.options.clipboard_images.iter().enumerate() {
            bar = bar.child(
                row()
                    .gap_1()
                    .child(
                        img(image.clone())
                            .w(px(space::LG * 2.))
                            .h(px(space::LG * 2.))
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        control(("clipboard-image", i), "Remove clipboard image", false, cx)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.can_attach() && i < v.options.clipboard_images.len() {
                                    v.options.clipboard_images.remove(i);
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
                .unwrap_or("image");
            bar = bar.child(
                control(("restored", i), format!("Remove {name}"), false, cx).on_click(
                    cx.listener(move |v, _, _, cx| {
                        if v.can_attach() && i < v.options.restored.len() {
                            v.options.restored.remove(i);
                            cx.notify()
                        }
                    }),
                ),
            );
        }
        bar
    }

    pub(crate) fn tools_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        let supports_tools = self
            .models
            .iter()
            .find(|model| model["id"] == self.model.as_str())
            .is_none_or(|model| model["capabilities"]["tools"] != false);
        let mut bulk = row().gap_2();
        let all_names: Vec<String> = rows
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect();
        let none_names = all_names.clone();
        let all_selected = !all_names.is_empty()
            && all_names
                .iter()
                .all(|name| self.options.tools.contains(name));
        bulk = bulk
            .child(
                control("tools-all", "All", all_selected, cx)
                    .disabled(self.busy || !supports_tools || all_selected)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.options.tools.extend(all_names.iter().cloned());
                        v.remember();
                        cx.notify();
                    })),
            )
            .child(
                control("tools-none", "None", false, cx)
                    .disabled(self.busy || !supports_tools || self.options.tools.is_empty())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.options.tools.clear();
                        v.remember();
                        cx.notify();
                    })),
            );
        let _ = none_names;
        body = body
            .child(
                control("recall", "Recall memory", self.options.memory, cx)
                    .toggled(self.options.memory)
                    .icon(if self.options.memory {
                        Glyph::CircleCheck
                    } else {
                        Glyph::Circle
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.options.memory = !v.options.memory;
                        v.remember();
                        cx.notify()
                    })),
            )
            .child(bulk)
            .when(self.options.memory, |d| {
                d.child(caption(
                    "Relevant saved memories are added to each chat turn.",
                    cx,
                ))
            })
            .when(!supports_tools, |d| {
                d.child(caption(
                    "This model does not advertise tool support.",
                    cx,
                ))
            })
            .when(rows.is_empty(), |d| {
                d.child(caption(
                    "No tools available. Add MCP servers in Manage.",
                    cx,
                ))
            })
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().secondary_foreground)
                    .child("Enabled tools are available to the model for subsequent chat turns."),
            )
            .when(self.picker.is_none(), |d| {
                d.child(task("done", "Back to chat", A::Visit(Page::Chat), cx))
            });
        if self.chat_computer_active {
            body = body.child(control("stop-chat-computer", "Stop Computer Use", false, cx)
                .on_click(cx.listener(|v, _, _, cx| {
                    v.close_chat_computer();
                    cx.notify();
                })));
        }
        if self.chat_computer_available() {
            let enabled = self.chat_computer.enabled;
            let desktop_available = self.chat_desktop_available();
            body = body.child(
                column().gap(px(space::XS))
                    .child(control("chat-computer", "Computer Use", enabled, cx)
                        .toggled(enabled)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.update_chat_computer(ChatComputerConfig {
                                enabled: !v.chat_computer.enabled,
                                ..v.chat_computer.clone()
                            });
                            cx.notify();
                        })))
                    .child(caption("Review Computer Use actions here in Chat.", cx))
                    .when(enabled, |settings| {
                        settings.child(row().gap(px(space::XS)).children(
                            [("browser", "Browser"), ("desktop", "This Computer")].into_iter()
                                .map(|(target, label)| {
                                    let selected = self.chat_computer.target == target;
                                    control(target, label, selected, cx)
                                        .toggled(selected)
                                        .disabled(target == "desktop" && !desktop_available)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.update_chat_computer(ChatComputerConfig {
                                                target: target.into(),
                                                ..v.chat_computer.clone()
                                            });
                                            cx.notify();
                                        }))
                                }),
                        )).child(control("chat-computer-without-asking", "Allow without asking",
                            self.chat_computer.without_asking, cx)
                            .toggled(self.chat_computer.without_asking)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.update_chat_computer(ChatComputerConfig {
                                    without_asking: !v.chat_computer.without_asking,
                                    ..v.chat_computer.clone()
                                });
                                cx.notify();
                            })))
                            .child(caption("When on, actions run without a separate Chat prompt.", cx))
                    }),
            );
        }
        for (i, t) in rows.iter().enumerate() {
            let name = text(&t["name"]);
            let title = t["title"]
                .as_str()
                .filter(|title| !title.is_empty())
                .unwrap_or(&name)
                .to_owned();
            let enabled = self.options.tools.contains(&name);
            let network = t["network"] == true;
            let mcp = t["source"] == "mcp";
            let server = text(&t["server_name"]);
            let description = text(&t["description"]);
            body = body.child(
                column()
                    .pt_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                control(("tool", i), title, enabled, cx)
                                    .toggled(enabled)
                                    .icon(if enabled {
                                        Glyph::CircleCheck
                                    } else {
                                        Glyph::Circle
                                    })
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if !v.options.tools.remove(&name) {
                                            v.options.tools.insert(name.clone());
                                        }
                                        v.remember();
                                        cx.notify()
                                    })),
                            )
                            .when(network, |r| {
                                r.child(crate::ember::badge(
                                    "Web",
                                    crate::ember::Tone::Info,
                                    cx,
                                ))
                            })
                            .when(mcp, |r| {
                                r.child(crate::ember::badge(
                                    if server.is_empty() {
                                        "MCP".to_owned()
                                    } else {
                                        format!("MCP · {server}")
                                    },
                                    crate::ember::Tone::Neutral,
                                    cx,
                                ))
                            }),
                    )
                    .when(!description.is_empty(), |d| d.child(hint(description, cx))),
            );
        }
        body
    }

    fn memories_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let pref = &self.panel["preferences"];
        let enabled = pref["enabled"] != false;
        if let Some(enabled_value) = pref["enabled"].as_bool() {
            body = body.child(task(
                "memory-enabled",
                if enabled_value {
                    "Disable memory"
                } else {
                    "Enable memory"
                },
                A::MemoryPreference(serde_json::json!({"enabled":!enabled_value})),
                cx,
            ));
        }
        if pref.is_object() {
            if enabled {
                let mut recall = row()
                    .gap_1()
                    .flex_wrap()
                    .child(format!("Recall · {} memories", pref["recall_count"]));
                for count in [0usize, 3, 6, 12] {
                    recall = recall.child(task(
                        ("recall-count", count),
                        count.to_string(),
                        A::MemoryPreference(serde_json::json!({"recall_count":count})),
                        cx,
                    ));
                }
                let mut dreaming = row()
                    .gap_1()
                    .flex_wrap()
                    .child(format!("Memory dreaming · {}", text(&pref["dreaming"])));
                for mode in ["off", "ask", "auto"] {
                    dreaming = dreaming.child(task(
                        mode,
                        mode,
                        A::MemoryPreference(serde_json::json!({"dreaming":mode})),
                        cx,
                    ));
                }
                body = body
                    .child(recall)
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(caption("Memories recalled per turn", cx))
                            .child(
                                div()
                                    .max_w(px(space::LG * 4.))
                                    .child(crate::ember::field(&self.recall_count, cx)),
                            )
                            .child(caption("Recalled characters per turn", cx))
                            .child(
                                div()
                                    .max_w(px(space::LG * 4.))
                                    .child(crate::ember::field(&self.recall_chars, cx)),
                            )
                            .child(
                                control("save-recall-budget", "Save", false, cx)
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let count = view
                                            .recall_count
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .parse::<u32>();
                                        let chars = view
                                            .recall_chars
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .parse::<u32>();
                                        match (count, chars) {
                                            (Ok(count), Ok(chars))
                                                if count <= 100 && chars <= 40_000 =>
                                            {
                                                view.start(Job::Work(A::MemoryPreference(
                                                    serde_json::json!({
                                                        "recall_count": count,
                                                        "recall_chars": chars
                                                    }),
                                                )))
                                            }
                                            _ => {
                                                view.status =
                                                    "Enter 0–100 memories and 0–40,000 characters."
                                                        .into()
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(dreaming)
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(caption(
                                "Memory settings belong here. Dreaming schedule and review live in Automations.",
                                cx,
                            ))
                            .child(task(
                                "memory-dreaming",
                                "Open Dreaming in Automations",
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
                            "Filter locally as you type; the host is searched after a short pause with kind, source, tag and pinned filters.",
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
                                    div().max_w(px(140.)).child(
                                        crate::ember::field(&self.fields.memory_kind, cx)
                                            .aria_label("Memory kind filter"),
                                    ),
                                )
                                .child(
                                    div().max_w(px(140.)).child(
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
            let delete = if self.fields.deleting_memory.as_ref() == Some(&key) {
                task(
                    ("delete-mem", i),
                    "Confirm delete",
                    A::DeleteMemory(key.clone()),
                    cx,
                )
            } else {
                control(("delete-mem", i), "Delete", false, cx).danger().on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.fields.deleting_memory = Some(del_key.clone());
                        cx.notify()
                    },
                ))
            };
            let edit = control(("edit-mem", i), "Edit", false, cx).on_click(cx.listener(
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
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(text(&m["text"]))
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
                                format!("source · {source}"),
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
                    .flex_wrap()
                    .gap_2()
                    .items_start()
                    .child(content)
                    .child(edit)
                    .child(delete)
                    .child(task(
                        ("pin", i),
                        if pinned { "Unpin" } else { "Pin" },
                        A::Pin(text(&m["id"]), !pinned),
                        cx,
                    )),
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
        let label_for = |name: &'static str| {
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .pt_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(name)
        };
        body = body
            .child(self.residency_card(cx))
            .child(control("chat-inference-settings", "Host and model inference settings…", false, cx)
                .on_click(cx.listener(|v, _, w, cx| v.open_inference(w, cx))))
            .child(label_for("Sampling preset"));
        let mut presets = row().gap_1().flex_wrap();
        for (id, label, temperature, top_p) in [
            ("preset-default", "Default", None, None),
            ("preset-coding", "Coding · 0.15", Some(0.15), Some(0.9)),
            ("preset-balanced", "Balanced · 0.7", Some(0.7), Some(0.95)),
            ("preset-creative", "Creative · 1.0", Some(1.0), Some(0.98)),
            ("preset-greedy", "Greedy · 0.0", Some(0.0), Some(1.0)),
        ] {
            let active = self.options.temperature == temperature && self.options.top_p == top_p;
            presets = presets.child(choice_button(id, label, active, cx).on_click(cx.listener(
                move |v, _, _, cx| {
                    v.options.temperature = temperature;
                    v.options.top_p = top_p;
                    cx.notify()
                },
            )));
        }
        body = body.child(presets).child(label_for("Context length"));
        let mut ctx_row = row().gap_1().flex_wrap();
        for (label, len) in [
            ("Default", None),
            ("4K", Some(4096u32)),
            ("8K", Some(8192)),
            ("16K", Some(16384)),
            ("32K", Some(32768)),
            ("64K", Some(65536)),
            ("128K", Some(131072)),
        ] {
            ctx_row = ctx_row.child(
                choice_button(
                    ("ctx-len", len.unwrap_or_default() as usize),
                    label,
                    self.options.context_length == len,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.options.context_length = len;
                    cx.notify()
                })),
            );
        }
        body = body.child(ctx_row).child(label_for("Reasoning"));
        let mut line = row().gap_1().flex_wrap();
        for (label, value) in [
            ("Model default", None),
            ("On", Some(true)),
            ("Off", Some(false)),
        ] {
            line = line.child(
                choice_button(label, label, self.options.reasoning == value, cx).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.options.reasoning = value;
                        cx.notify()
                    }),
                ),
            )
        }
        body = body.child(line).child(label_for("Maximum reply tokens"));
        let mut line = row().gap_1().flex_wrap();
        for n in [None, Some(512), Some(2048), Some(8192)] {
            line = line.child(
                choice_button(
                    ("limit", n.unwrap_or_default() as usize),
                    n.map(|x| x.to_string()).unwrap_or_else(|| "Default".into()),
                    self.options.tokens == n,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.options.tokens = n;
                    cx.notify()
                })),
            )
        }
        body = body.child(line).child(label_for("Temperature"));
        let mut line = row().gap_1().flex_wrap();
        for (i, value) in [None, Some(0.0f32), Some(0.3), Some(0.7), Some(1.)]
            .into_iter()
            .enumerate()
        {
            let label = value
                .map(|x| x.to_string())
                .unwrap_or_else(|| "Default".into());
            line = line.child(
                choice_button(
                    ("temperature", i),
                    label,
                    self.options.temperature == value,
                    cx,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.options.temperature = value;
                    if value.is_none() {
                        view.options.top_p = None;
                    }
                    cx.notify()
                })),
            );
        }
        body = body.child(line).child(label_for("Top P"));
        let mut line = row().gap_1().flex_wrap();
        for (i, value) in [None, Some(0.9f32), Some(0.95), Some(0.98), Some(1.)]
            .into_iter()
            .enumerate()
        {
            let label = value
                .map(|x| x.to_string())
                .unwrap_or_else(|| "Default".into());
            line = line.child(
                choice_button(("top-p", i), label, self.options.top_p == value, cx).on_click(
                    cx.listener(move |view, _, _, cx| {
                        view.options.top_p = value;
                        cx.notify()
                    }),
                ),
            );
        }
        body = body.child(line).child(label_for("Conversations")).child(
            control("import", "Import JSON", false, cx)
                .on_click(cx.listener(|v, _, _, cx| v.pick_file(true, cx))),
        );
        if !self.chat.is_empty() {
            body = body
                .child(form(
                    &self.fields.title,
                    "Rename",
                    |v, t, _| A::Rename(v.chat.clone(), t),
                    cx,
                ))
                .child(task(
                    "export",
                    "Export JSON to Downloads",
                    A::Export(self.chat.clone()),
                    cx,
                ));
            body = if self.confirm_delete {
                body.child(task(
                    "confirm",
                    "Confirm permanent deletion",
                    A::Remove(self.chat.clone()),
                    cx,
                ))
            } else {
                body.child(
                    control("delete", "Delete chat…", false, cx)
                        .text_color(cx.theme().danger)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.confirm_delete = true;
                            cx.notify()
                        })),
                )
            };
        }
        body = body.when(self.picker.is_none(), |d| {
            d.child(task("done", "Back to chat", A::Visit(Page::Chat), cx))
        });
        body
    }
}
