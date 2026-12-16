use super::*;
use crate::ember::ContextMenuExt;
use workspace::Action as A;

pub(crate) fn transfer_ops(job: &Value) -> &'static [&'static str] {
    match job["status"].as_str() {
        Some("failed") if job["kind"] != "runtime-build" => &["resume", "dismiss"],
        Some("paused") => &["resume", "cancel"],
        Some("completed" | "failed" | "cancelled" | "canceled") => &["dismiss"],
        _ => &["pause", "cancel"],
    }
}
pub fn supports_media(model: &Value, kind: &str) -> bool {
    if let Some(operations) = model["operations"].as_array() {
        return operations.iter().any(|operation| operation == kind);
    }
    match model["id"].as_str().unwrap_or_default().split(':').next() {
        Some("sdcpp-image") => kind == "image",
        Some("sdcpp-video") => kind == "video",
        _ => entries(&model["capabilities"]["output_modalities"])
            .iter()
            .any(|op| op == kind),
    }
}

pub fn chat_model(m: &Value) -> bool {
    m["operations"]
        .as_array()
        .is_none_or(|ops| ops.iter().any(|op| op == "chat"))
}

pub struct Fields {
    pub agent_settings: workspace::AgentSettings,
    pub editing_memory: Option<String>,
    pub deleting_memory: Option<String>,
    pub(crate) persona: Entity<TextareaState>,
    pub(crate) knowledge: Entity<InputState>,
    pub(crate) folder: Entity<InputState>,
    pub(crate) zot: Entity<InputState>,
    pub(crate) desktop: Entity<InputState>,
    pub(crate) browser: Entity<InputState>,
    pub(crate) computer_search: Entity<InputState>,
    pub(super) agent: Entity<TextareaState>,
    pub(crate) agent_note: Entity<InputState>,
    pub(super) generate: Entity<TextareaState>,
    pub(crate) memory_search: Entity<InputState>,
    pub(crate) search: Entity<InputState>,
    pub memory: Entity<InputState>,
    pub(crate) title: Entity<InputState>,
}
impl Fields {
    pub fn clear_title(&self, w: &mut Window, cx: &mut Context<Desktop>) {
        self.title.update(cx, |s, cx| s.set_value("", w, cx))
    }
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let generate = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .submit_on_enter(true)
                .placeholder("Describe the scene")
        });
        cx.subscribe(&generate, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let agent = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 7)
                .submit_on_enter(true)
                .placeholder("Describe a task…")
        });
        cx.subscribe(&agent, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let folder = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional workspace folder on the selected host")
        });
        cx.subscribe(&folder, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.fields.agent_settings.worktree = None;
                cx.notify();
            }
        })
        .detach();
        let zot = cx.new(|cx| InputState::new(window, cx).placeholder("New Zot name"));
        cx.subscribe(&zot, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let persona = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("Optional persona or instructions")
        });
        cx.subscribe(&persona, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let computer_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search computer sessions")
        });
        cx.subscribe(&computer_search, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let mut field =
            |label: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(label));
        Self {
            agent_settings: Default::default(),
            editing_memory: None,
            deleting_memory: None,
            persona,
            folder,
            zot,
            desktop: field("Task for this computer"),
            browser: field("What should the browser do?"),
            computer_search,
            agent,
            agent_note: field("Optional note for the agent (shown when you deny)…"),
            memory_search: field("Search memories"),
            generate,
            search: field("Search Hugging Face for GGUF models"),
            memory: field("A fact to remember"),
            title: field("Conversation title"),
            knowledge: field("Search installed sources"),
        }
    }
}

pub fn task(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    action: A,
    cx: &Context<Desktop>,
) -> Button {
    let destructive = matches!(
        action,
        A::Forget(_)
            | A::Revoke(..)
            | A::RepairDevices
            | A::DeleteAgent(..)
            | A::DeleteComputer(_)
            | A::DeleteMemory(_)
            | A::RevokeDesktop
            | A::Remove(_)
            | A::Configure(workspace::preferences::Change::Remove(..))
    );
    control(id, label, false, cx)
        .when(destructive, |button| button.danger())
        .on_click(cx.listener(move |view, _, w, cx| {
            if matches!(view.page, Page::Preferences(_))
                && let A::Visit(page) = &action
            {
                view.execute(&shell::Entry::Visit(page.clone()), w, cx);
                return;
            }
            view.start(Job::Work(action.clone()));
            cx.notify()
        }))
}

pub fn entries(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(crate) fn form(
    field: &Entity<InputState>,
    label: &'static str,
    make: impl Fn(&Desktop, String, &App) -> A + 'static,
    cx: &Context<Desktop>,
) -> Div {
    let input = field.clone();
    let submit = move |view: &mut Desktop, cx: &mut Context<Desktop>| {
        let value = input.read(cx).value().trim().to_owned();
        if !view.busy && !value.is_empty() {
            view.start(Job::Work(make(view, value, cx)));
            cx.notify()
        }
    };
    let keyboard = std::rc::Rc::new(submit);
    let click = keyboard.clone();
    let state = field.clone();
    row()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                    let key = &event.keystroke;
                    if key.key == "enter"
                        && !key.modifiers.shift
                        && !key.modifiers.alt
                        && !state.read(cx).is_composing()
                        && v.picker.is_none()
                        && v.after_discard.is_none()
                    {
                        w.prevent_default();
                        cx.stop_propagation();
                        keyboard(v, cx);
                    }
                }))
                .child(crate::ember::field(field, cx)),
        )
        .child(
            control(label, label, true, cx).on_click(cx.listener(move |v, _, _, cx| click(v, cx))),
        )
}

/// Filter Computer sessions by title, target, model, status and localized or
/// raw updated timestamp. Space-separated terms must all match.
pub(crate) fn computer_session_matches(item: &Value, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let model = text(&item["model_id"]);
    let updated = text(&item["updated_at"]);
    let running = item["status"] == "running" || item["running"] == true;
    let status = text(&item["status"]);
    let haystack = [
        text(&item["title"]),
        text(&item["id"]),
        text(&item["target"]),
        if item["target"] == "desktop" {
            "desktop".to_owned()
        } else {
            "browser".to_owned()
        },
        model.clone(),
        crate::ember::model_name(&model),
        if running {
            "running active".to_owned()
        } else if status.is_empty() {
            "idle stopped".to_owned()
        } else {
            status
        },
        updated.clone(),
        crate::ember::humanize_timestamp(&updated),
    ]
    .join(" ")
    .to_lowercase();
    query.split_whitespace().all(|term| haystack.contains(term))
}

impl Desktop {
    pub fn workspace_history(&self, cx: &Context<Self>) -> Stateful<Div> {
        if self.page == Page::Generate {
            return self.generation_history(cx);
        }
        let agent_page = matches!(self.page, Page::Agents | Page::Agent(_));
        let computer_page = matches!(self.page, Page::Computer | Page::Steps(_));
        let title = if agent_page {
            "Agent Sessions"
        } else if computer_page {
            "Computer Sessions"
        } else {
            "Zots"
        };
        let computer_query = if computer_page {
            self.fields.computer_search.read(cx).value().trim().to_lowercase()
        } else {
            String::new()
        };
        let all_computer_sessions = entries(&self.panel["sessions"]);
        let items: Vec<&Value> = if agent_page {
            self.agent_sessions
                .iter()
                .filter(|session| session["runtime_metadata"]["kind"] != "subagent")
                .collect()
        } else if computer_page {
            all_computer_sessions
                .iter()
                .filter(|item| computer_session_matches(item, &computer_query))
                .collect()
        } else {
            entries(&self.panel["agents"]).iter().collect()
        };
        let mut list = column()
            .id(title)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .px(px(6.))
            .gap(px(3.))
            .child(
                row()
                    .pl_2()
                    .pr_1()
                    .justify_between()
                    .h(px(26.))
                    .child(crate::ember::section_label(title, cx))
                    .when(agent_page, |d| {
                        d.child(
                            icon_button("add-agent", Glyph::SquarePen, "New task")
                                .ghost()
                                .tooltip("New task")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.start(Job::Work(A::Visit(Page::Agents)));
                                    cx.notify()
                                })),
                        )
                    })
                    .when(computer_page, |d| {
                        d.child(
                            icon_button("add-computer", Glyph::Plus, "New computer session")
                                .ghost()
                                .tooltip("New computer session")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.start(Job::Work(A::Visit(Page::Computer)));
                                    cx.notify()
                                })),
                        )
                    }),
            );
        let mut area = column().id("computer-history-area").flex_1().min_h_0();
        if computer_page {
            area = area.child(
                div()
                    .px(px(space::SM + space::HAIR))
                    .pt(px(space::SM + space::HAIR))
                    .child(
                        crate::ember::field(&self.fields.computer_search, cx)
                            .small()
                            .text_size(px(type_scale::LABEL))
                            .min_h(px(27.))
                            .prefix(
                                Icon::new(Glyph::Search)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .cleanable(true),
                    ),
            );
        }
        if self.page == Page::Zots {
            return area.child(list.child(self.zots_sidebar_list(cx)));
        }
        if items.is_empty() {
            list = list.child(
                column()
                    .items_center()
                    .gap_1()
                    .py_6()
                    .px_3()
                    .child(caption(
                        if agent_page {
                            "No tasks yet."
                        } else if computer_page && !computer_query.is_empty() {
                            "No matching sessions."
                        } else if computer_page {
                            "No computer sessions yet."
                        } else {
                            "No saved items."
                        },
                        cx,
                    ))
                    .child(caption(
                        if agent_page {
                            "Start a task to see it here."
                        } else if computer_page && !computer_query.is_empty() {
                            "Search by title, target, model, status or date."
                        } else if computer_page {
                            "Start a browser or desktop session."
                        } else {
                            ""
                        },
                        cx,
                    )),
            );
            return area.child(list);
        }
        for (i, item) in items.iter().enumerate() {
            let id = text(&item["id"]);
            let label = if agent_page || computer_page {
                text(&item["title"])
            } else {
                text(&item["name"])
            };
            let label = if label.trim().is_empty() {
                "Untitled".to_owned()
            } else {
                label
            };
            let action = match self.page {
                Page::Agents | Page::Agent(_) => A::Visit(Page::Agent(id.clone())),
                Page::Computer | Page::Steps(_) => A::Visit(Page::Steps(id.clone())),
                _ => {
                    list = list.child(
                        row()
                            .px_2()
                            .gap_2()
                            .h(px(32.))
                            .child(
                                Icon::new(Glyph::Sparkles)
                                    .small()
                                    .text_color(cx.theme().primary),
                            )
                            .child(div().truncate().child(label)),
                    );
                    continue;
                }
            };
            let detail = if agent_page {
                if self.paused_queues.contains(&id) {
                    "Queue paused".into()
                } else if let Some(q) = self.followups.get(&id).filter(|q| !q.is_empty()) {
                    format!("{} queued", q.len())
                } else {
                    let status = text(&item["last_run_status"]);
                    let branch = text(&item["runtime_metadata"]["worktree"]["branch"]);
                    let mut parts = Vec::new();
                    if !status.is_empty() {
                        parts.push(agent_status_label(&status));
                    }
                    if !branch.is_empty() {
                        parts.push(branch);
                    }
                    parts.join(" · ")
                }
            } else if computer_page {
                let target = text(&item["target"]);
                let running = item["status"] == "running" || item["running"] == true;
                let model = text(&item["model_id"]);
                let updated = text(&item["updated_at"]);
                let mut parts = Vec::new();
                if running {
                    parts.push("Running".to_owned());
                } else if !text(&item["status"]).is_empty() {
                    parts.push(text(&item["status"]));
                }
                if !target.is_empty() {
                    parts.push(if target == "desktop" {
                        "Desktop".into()
                    } else {
                        "Browser".into()
                    });
                }
                if !model.is_empty() {
                    parts.push(crate::ember::model_name(&model));
                }
                let date = crate::ember::humanize_timestamp(&updated);
                if !date.is_empty() {
                    parts.push(date);
                }
                parts.join(" · ")
            } else {
                text(&item["last_run_status"])
            };
            let active = match &self.page {
                Page::Agent(current) if agent_page => current == &id,
                Page::Steps(current) if computer_page => current == &id,
                _ => false,
            };
            let icon = if computer_page {
                if text(&item["target"]) == "desktop" {
                    Glyph::Monitor
                } else {
                    Glyph::Globe
                }
            } else {
                Glyph::Bot
            };
            let sidebar_running = computer_page && (item["status"] == "running" || item["running"] == true);
            let row_button = crate::ember::button(("history-item", i))
                .ghost()
                .cursor_pointer()
                .w_full()
                .h(px(if detail.is_empty() { ember::size::LIST_ROW } else { ember::size::HISTORY_ROW }))
                .px(px(8.))
                .rounded(px(radius::CONTROL))
                .when(active, |b| {
                    b.bg(cx.theme().accent).text_color(cx.theme().primary)
                })
                .toggled(active)
                .tooltip(label.clone())
                .accessibility_label(label.clone())
                .child(
                    row()
                        .w_full()
                        .gap_2()
                        .min_w_0()
                        .child(Icon::new(icon).small().text_color(if active {
                            cx.theme().primary
                        } else {
                            cx.theme().muted_foreground
                        }))
                        .when(sidebar_running, |r| {
                            r.child(
                                div()
                                    .id(("sidebar-running", i))
                                    .size(px(6.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(cx.theme().info)
                                    .aria_label("Running"),
                            )
                        })
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    crate::ember::ellipsis(
                                        ("history-title", i),
                                        label.clone(),
                                        cx,
                                    )
                                    .text_size(px(13.))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    }),
                                )
                                .when(!detail.is_empty(), |d| {
                                    d.child(
                                        ember::ellipsis(("history-detail", i), detail.clone(), cx)
                                            .text_size(px(type_scale::CAPTION))
                                            .text_color(cx.theme().muted_foreground)
                                            .line_height(relative(1.4)),
                                    )
                                }),
                        ),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.start(Job::Work(action.clone()));
                    cx.notify()
                }));
            let row_item = if computer_page {
                let menu_open = id.clone();
                let menu_delete = id.clone();
                let weak = cx.weak_entity();
                let weak_open = weak.clone();
                let weak_delete = weak.clone();
                row_button
                    .context_menu(move |menu, _, _| {
                        let open = menu_open.clone();
                        let delete = menu_delete.clone();
                        let weak_open = weak_open.clone();
                        let weak_delete = weak_delete.clone();
                        menu.item(crate::ember::PopupMenuItem::new("Open session").on_click(
                            move |_, _, cx| {
                                let open = open.clone();
                                let _ = weak_open.update(cx, |v, cx| {
                                    v.start(Job::Work(A::Visit(Page::Steps(open.clone()))));
                                    cx.notify();
                                });
                            },
                        ))
                        .separator()
                        .item(
                            crate::ember::PopupMenuItem::new("Delete session")
                                .danger()
                                .on_click(move |_, window, cx| {
                                    let delete = delete.clone();
                                    let _ = weak_delete.update(cx, |v, cx| {
                                        v.open_delete_computer_confirm(delete.clone(), window, cx);
                                    });
                                }),
                        )
                    })
                    .into_any_element()
            } else {
                row_button.into_any_element()
            };
            list = list.child(row_item);
        }
        area.child(list)
    }

    pub(crate) fn workspace_scroll(&self) -> Stateful<Div> {
        column()
            .id(self.page.label())
            .when(matches!(self.page, Page::Agents | Page::Agent(_)), |body| {
                body.track_scroll(&self.agent_editor.scroll)
            })
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .items_center()
    }

    pub(crate) fn workspace_panel(
        &self,
        cx: &Context<Self>,
        render: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    ) -> AnyElement {
        let generate = self.page == Page::Generate;
        let outer = column()
            .w_full()
            .max_w(px(if generate { 896. } else { 868. }))
            .p_6()
            .gap_4()
            .flex_shrink_0();
        let body = if matches!(
            self.page,
            Page::Generate
                | Page::Computer
                | Page::Voice
                | Page::Agent(_)
                | Page::Runtimes
                | Page::Knowledge
                | Page::Archives(_)
                | Page::Discover
                | Page::Files(_)
                | Page::Profile(_)
                | Page::Customization
                | Page::Host
                | Page::Devices
                | Page::Users
                | Page::Updates
                | Page::Support
                | Page::Preferences(
                    settings::Section::Engine
                        | settings::Section::Chat
                        | settings::Section::Agent
                        | settings::Section::Computer
                        | settings::Section::Generate
                        | settings::Section::Voice
                        | settings::Section::Advanced
                        | settings::Section::Web
                        | settings::Section::Server
                        | settings::Section::Mcp
                        | settings::Section::Remote
                )
        ) {
            column().gap_4().flex_shrink_0()
        } else {
            section_card(cx)
        }
        .id("form");
        let panel = render(body);
        self.workspace_scroll()
            .child(
                outer
                    .when(!generate, |d| {
                        d.child(
                            row()
                                .justify_between()
                                .gap_2()
                                .child(panel_title(self.page.panel_icon(), self.page.label(), cx))
                                .when(matches!(self.page, Page::Preferences(_)), |r| {
                                    r.child(div().flex_1().min_w_0()).child(
                                        caption(self.host_name(), cx)
                                            .truncate()
                                            .max_w(relative(0.4))
                                            .bg(cx.theme().muted)
                                            .rounded_full()
                                            .px_3()
                                            .py_1(),
                                    )
                                })
                                .child(
                                    icon_button("refresh", Glyph::RefreshCw, "Refresh")
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            v.execute(&shell::Entry::Refresh, w, cx)
                                        })),
                                ),
                        )
                    })
                    .child(panel),
            )
            .into_any_element()
    }
}

pub(crate) fn agent_status_label(status: &str) -> String {
    match status {
        "awaiting-approval" => "Waiting for approval".into(),
        "running" => "Running".into(),
        "queued" => "Queued".into(),
        "completed" | "succeeded" => "Completed".into(),
        "failed" => "Failed".into(),
        "cancelled" | "canceled" => "Cancelled".into(),
        "interrupted" => "Interrupted".into(),
        "awaiting-input" => "Needs input".into(),
        "" => "Ready to chat".into(),
        other => {
            let mut chars = other.replace('_', " ").chars().collect::<Vec<_>>();
            if let Some(first) = chars.first_mut() {
                *first = first.to_ascii_uppercase();
            }
            chars.into_iter().collect()
        }
    }
}

pub(crate) fn heading_role(role: String) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(role)
}

#[cfg(test)]
mod tests {
    use super::{supports_media, transfer_ops};
    use serde_json::json;
    #[test]
    fn settled_failures_are_dismissible() {
        assert_eq!(
            transfer_ops(&json!({"status":"failed"})),
            ["resume", "dismiss"]
        );
        assert_eq!(
            transfer_ops(&json!({"status":"failed","kind":"runtime-build"})),
            ["dismiss"]
        );
        assert_eq!(
            transfer_ops(&json!({"status":"paused"})),
            ["resume", "cancel"]
        );
    }
    #[test]
    fn media_models_match_the_selected_output() {
        for kind in ["image", "video"] {
            let m = json!({"id":format!("sdcpp-{kind}:test"),"engine":"stable-diffusion.cpp"});
            assert_eq!(supports_media(&m, "image"), kind == "image");
            assert_eq!(supports_media(&m, "video"), kind == "video");
        }
        assert!(!supports_media(&json!({"id":"chat"}), "image"));
    }
}
