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

/// Keyboard selection follows the result ID across host updates. The list only
/// measures and renders rows in or near the current viewport.
pub(crate) struct HistoryList {
    pub(crate) scroll: ListState,
    pub(crate) selected: Option<String>,
}

impl Default for HistoryList {
    fn default() -> Self {
        Self {
            scroll: ListState::new(0, ListAlignment::Top, px(96.)),
            selected: None,
        }
    }
}

impl HistoryList {
    pub(crate) fn reset(&mut self) {
        self.selected = None;
        self.scroll.reset(0);
    }

    pub(crate) fn input(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Change => self.reset(),
            InputEvent::Blur => self.selected = None,
            _ => {}
        }
    }

    pub(crate) fn rows(
        &self,
        count: usize,
        render: impl Fn(&mut Desktop, usize, &mut Context<Desktop>) -> AnyElement + 'static,
        cx: &Context<Desktop>,
    ) -> AnyElement {
        let old = self.scroll.item_count();
        if old != count {
            let common = old.min(count);
            self.scroll.splice(common..old, count - common);
        }
        let render = cx.processor(move |view, index: usize, _, cx| {
            div()
                .w_full()
                .pb(px(3.))
                .child(render(view, index, cx))
                .into_any_element()
        });
        gpui_kit::list(self.scroll.clone(), render)
            .flex_1()
            .min_h_0()
            .w_full()
            .into_any_element()
    }
}

pub(crate) fn history_hint(
    search: &Entity<InputState>,
    matches: usize,
    window: &Window,
    cx: &App,
) -> Div {
    let hint = if search.read(cx).focus_handle(cx).is_focused(window) {
        "↑ ↓ Select · Enter to open".to_string()
    } else if matches == 1 {
        "1 result".to_string()
    } else {
        format!("{matches} results")
    };
    caption(hint, cx).px(px(space::SM)).py_1()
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
    pub(crate) computer_history: HistoryList,
    pub(super) agent: Entity<TextareaState>,
    #[allow(dead_code)]
    pub(crate) agent_note: Entity<InputState>,
    pub(crate) agent_notes: Vec<Entity<InputState>>,
    pub(crate) agent_search: Entity<InputState>,
    pub(crate) agent_history: HistoryList,
    pub(crate) agent_rename: Entity<InputState>,
    pub(super) generate: Entity<TextareaState>,
    pub(crate) memory_search: Entity<InputState>,
    pub(crate) memory_kind: Entity<InputState>,
    pub(crate) memory_source: Entity<InputState>,
    pub(crate) search: Entity<InputState>,
    pub memory: Entity<InputState>,
    pub(crate) title: Entity<InputState>,
}
pub(crate) fn agent_note_slot(approval_id: &str) -> usize {
    let mut hash = 2166136261u32;
    for byte in approval_id.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16777619);
    }
    (hash as usize) % 8
}

fn input_field(
    window: &mut Window,
    cx: &mut Context<Desktop>,
    label: &'static str,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(label))
}

impl Fields {
    pub fn clear_title(&self, w: &mut Window, cx: &mut Context<Desktop>) {
        self.title.update(cx, |s, cx| s.set_value("", w, cx))
    }

    pub(crate) fn agent_note_for(&self, approval_id: &str) -> &Entity<InputState> {
        &self.agent_notes[agent_note_slot(approval_id)]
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
        let folder =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional folder on the host"));
        cx.subscribe(&folder, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.fields.agent_settings.worktree = None;
                cx.notify();
            }
        })
        .detach();
        let agent_notes = (0..8)
            .map(|_| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("Optional note for the agent (shown when you deny)…")
                })
            })
            .collect();
        let search = input_field(window, cx, "Search by model name or author");
        cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let agent_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search agent sessions"));
        cx.subscribe(&agent_search, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                v.agent_search_collapsed.clear();
            }
            v.fields.agent_history.input(event);
            cx.notify();
        })
        .detach();
        let agent_rename = cx.new(|cx| InputState::new(window, cx).placeholder("Session title"));
        cx.subscribe(&agent_rename, |_, _, _: &InputEvent, cx| cx.notify())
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
        let computer_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search computer sessions"));
        cx.subscribe(&computer_search, |v, _, event: &InputEvent, cx| {
            v.fields.computer_history.input(event);
            cx.notify();
        })
        .detach();
        let memory_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search memories"));
        let memory_kind = cx.new(|cx| InputState::new(window, cx).placeholder("Kind (optional)"));
        let memory_source =
            cx.new(|cx| InputState::new(window, cx).placeholder("Source (optional)"));
        for input in [&memory_search, &memory_kind, &memory_source] {
            cx.subscribe(input, |view, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.schedule_memory_search(cx);
                }
                cx.notify();
            })
            .detach();
        }
        Self {
            agent_settings: Default::default(),
            editing_memory: None,
            deleting_memory: None,
            persona,
            folder,
            zot,
            desktop: input_field(window, cx, "Task for this computer"),
            browser: input_field(window, cx, "What should the browser do?"),
            computer_search,
            computer_history: Default::default(),
            agent,
            agent_note: input_field(
                window,
                cx,
                "Optional note for the agent (shown when you deny)…",
            ),
            agent_notes,
            agent_search,
            agent_history: Default::default(),
            agent_rename,
            memory_search,
            memory_kind,
            memory_source,
            generate,
            search,
            memory: input_field(window, cx, "A fact to remember"),
            title: input_field(window, cx, "Conversation title"),
            knowledge: input_field(window, cx, "Search installed sources"),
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
            if let A::Visit(page) = &action {
                if matches!(view.page, Page::Preferences(_)) {
                    view.execute(&shell::Entry::Visit(page.clone()), w, cx);
                    return;
                }
                if view.guard_page_visit(page.clone(), w, cx) {
                    return;
                }
            }
            if matches!(&action, A::Claim(..)) {
                let job = Job::Work(action.clone());
                if view.has_unsaved_edits(cx)
                    && view.guard_host_job(
                        match &action {
                            A::Claim(review, save) => Job::Work(A::Claim(review.clone(), *save)),
                            _ => unreachable!(),
                        },
                        w,
                        cx,
                    )
                {
                    return;
                }
                let _ = job;
            }
            let ensure_runtime = match &action {
                A::Recommended(_, entry) => {
                    entry["bundle_id"].is_null()
                        && entries(&entry["parts"]).is_empty()
                        && entry["repo_id"]
                            .as_str()
                            .is_some_and(|repo| !repo.is_empty())
                }
                A::Download(..) => true,
                _ => false,
            };
            view.start(Job::Work(action.clone()));
            if ensure_runtime {
                view.install_runtime_target("llama.cpp", None, false, cx);
            }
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
    let empty = field.clone();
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
                        && (v.picker.is_none() || v.picker == Some(Picker::Settings))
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
            control(label, label, true, cx).on_click(cx.listener(move |v, _, w, cx| {
                focus_if_empty(&empty, w, cx);
                click(v, cx)
            })),
        )
}

/// Put the cursor where the missing text goes, so a submit button pressed too
/// early does not look broken.
pub(crate) fn focus_if_empty(field: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    if field.read(cx).value().trim().is_empty() {
        field.read(cx).focus_handle(cx).focus(window, cx);
    }
}

/// Filter Computer sessions by title, target, model, status and localized or
/// raw updated timestamp. Space-separated terms must all match.
pub(crate) fn computer_session_matches(item: &Value, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let model = text(&item["model_id"]);
    let running = item["status"] == "running" || item["running"] == true;
    let status = text(&item["status"]);
    let haystack = [
        text(&item["title"]),
        text(&item["target"]),
        text(&item["device_name"]),
        match item["target"].as_str() {
            Some("desktop") => "desktop".to_owned(),
            Some("isolated") => "isolated desktop".to_owned(),
            Some("android") => "android emulator adb".to_owned(),
            Some("ios_simulator") => "ios simulator xcode".to_owned(),
            _ => "browser".to_owned(),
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
    ]
    .join(" ")
    .to_lowercase();
    // A short task number can appear anywhere in an unrelated UUID. Keep
    // pasted IDs searchable without making those hidden matches the default
    // target for Enter. Format dates only for rows that need them.
    let id = item["id"].as_str().unwrap_or_default();
    let mut dates = None;
    query.split_whitespace().all(|term| {
        haystack.contains(term)
            || id.eq_ignore_ascii_case(term)
            || (term.len() >= 8 && id.starts_with(term))
            || dates
                .get_or_insert_with(|| {
                    let updated = text(&item["updated_at"]);
                    format!("{updated} {}", crate::ember::humanize_timestamp(&updated))
                        .to_lowercase()
                })
                .contains(term)
    })
}

enum AgentHistoryItem {
    Folder {
        index: usize,
        path: Option<String>,
        label: String,
        collapsed: bool,
    },
    Task(usize),
}

impl Desktop {
    pub fn workspace_history(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        if self.page == Page::Generate {
            return self.generation_history(window, cx);
        }
        let mut area = column().id("history-area").flex_1().min_h_0();
        if self.page == Page::Zots {
            return self.zots_sidebar_head(area, cx).child(
                column()
                    .id("Zots")
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .px(px(6.))
                    .gap(px(3.))
                    .child(self.zots_sidebar_list(cx)),
            );
        }
        if matches!(self.page, Page::Agents | Page::Agent(_)) {
            area = area.child(
                crate::ember::sidebar_head()
                    .child(
                        row().child(
                            crate::ember::sidebar_new("add-agent", "New task", cx)
                                .tooltip(
                                    "Start another task. Running tasks continue in the background.",
                                )
                                .on_click(cx.listener(|v, _, window, cx| {
                                    v.agent_rename_id = None;
                                    v.execute(&shell::Entry::New, window, cx);
                                    cx.notify()
                                })),
                        ),
                    )
                    .child(crate::ember::sidebar_search(
                        &self.fields.agent_search,
                        "Search agent sessions",
                        cx,
                    )),
            );
            let query = self.fields.agent_search.read(cx).value();
            let search = query.trim();
            return area
                .child(crate::ember::sidebar_label(
                    if search.is_empty() {
                        "Recent"
                    } else {
                        "Search results"
                    },
                    cx,
                ))
                .child(self.agent_history_list(search, window, cx));
        }
        let query = self
            .fields
            .computer_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let rows = entries(&self.panel["sessions"]);
        let sources = (!query.is_empty()).then(|| self.computer_history_sources(&query));
        let count = sources.as_ref().map_or(rows.len(), Vec::len);
        area = area
            .child(
                crate::ember::sidebar_head()
                    .child(row().child(
                        crate::ember::sidebar_new("add-computer", "New session", cx).on_click(
                            cx.listener(|v, _, window, cx| {
                                v.execute(&shell::Entry::New, window, cx)
                            }),
                        ),
                    ))
                    .child(crate::ember::sidebar_search(
                        &self.fields.computer_search,
                        "Search computer sessions",
                        cx,
                    )),
            )
            .child(crate::ember::sidebar_label(
                if query.is_empty() {
                    "Recent"
                } else {
                    "Search results"
                },
                cx,
            ));
        let mut list = column()
            .id("Computer Sessions")
            .flex_1()
            .min_h_0()
            .px(px(6.));
        if count == 0 {
            self.fields.computer_history.scroll.reset(0);
            let (title, detail) = if !query.is_empty() {
                (
                    "No matches",
                    "Search by title, target, model, status or date.",
                )
            } else {
                (
                    "No computer sessions yet",
                    "Start a browser or desktop session.",
                )
            };
            return area.child(list.child(crate::ember::sidebar_empty(title, detail, cx)));
        }
        list = list.child(self.fields.computer_history.rows(
            count,
            move |view, index, cx| {
                let source = sources.as_ref().map_or(index, |indices| indices[index]);
                let Some(item) = entries(&view.panel["sessions"]).get(source) else {
                    return div().into_any_element();
                };
                view.computer_history_row(index, item, cx)
            },
            cx,
        ));
        if !query.is_empty() {
            list = list.child(history_hint(
                &self.fields.computer_search,
                count,
                window,
                cx,
            ));
        }
        area.child(list)
    }

    pub(super) fn computer_history_sources(&self, query: &str) -> Vec<usize> {
        entries(&self.panel["sessions"])
            .iter()
            .enumerate()
            .filter_map(|(i, item)| computer_session_matches(item, query).then_some(i))
            .collect()
    }

    pub(super) fn open_computer_history(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.fields.computer_history.selected = None;
        self.execute(&shell::Entry::Visit(Page::Steps(id)), window, cx);
        self.workspace_focus.focus(window, cx);
        cx.notify();
    }

    fn computer_history_row(&self, i: usize, item: &Value, cx: &Context<Self>) -> AnyElement {
        let id = text(&item["id"]);
        let label = text(&item["title"]);
        let label = if label.trim().is_empty() {
            "Untitled".to_owned()
        } else {
            label
        };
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
            parts.push(match target.as_str() {
                "desktop" => "Desktop".into(),
                "isolated" => "Isolated desktop".into(),
                "android" => "Android".into(),
                "ios_simulator" => "iOS Simulator".into(),
                _ => "Browser".into(),
            });
        }
        if !model.is_empty() {
            parts.push(crate::ember::model_name(&model));
        }
        let date = crate::ember::humanize_timestamp(&updated);
        if !date.is_empty() {
            parts.push(date);
        }
        let detail = parts.join(" · ");
        let active = self.fields.computer_history.selected.as_deref().map_or(
            matches!(&self.page, Page::Steps(current) if *current == id),
            |selected| selected == id,
        );
        let open_id = id.clone();
        let icon = if matches!(
            item["target"].as_str(),
            Some("desktop" | "isolated" | "android" | "ios_simulator")
        ) {
            Glyph::Monitor
        } else {
            Glyph::Globe
        };
        let row_button = crate::ember::button(("history-item", i))
            .custom(crate::ember::ghost_variant(active, cx))
            .cursor_pointer()
            .w_full()
            .h(px(if detail.is_empty() {
                ember::size::LIST_ROW
            } else {
                ember::size::HISTORY_ROW
            }))
            .px(px(8.))
            .rounded(px(radius::CONTROL))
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
                    .when(running, |r| {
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
                                crate::ember::ellipsis(("history-title", i), label.clone(), cx)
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
            .on_click(cx.listener(move |v, _, window, cx| {
                v.open_computer_history(open_id.clone(), window, cx)
            }));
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
                    move |_, window, cx| {
                        let open = open.clone();
                        let _ = weak_open.update(cx, |v, cx| {
                            v.open_computer_history(open, window, cx);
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
    }

    pub(super) fn reset_agent_search(&mut self) {
        self.agent_search_collapsed.clear();
        self.fields.agent_history.reset();
    }

    fn agent_history_items(&self, search: &str) -> Vec<AgentHistoryItem> {
        let query = search.trim().to_lowercase();
        let filtered = self.agent_sessions.iter().enumerate().filter(|(_, task)| {
            task["runtime_metadata"]["kind"] != "subagent"
                && (query.is_empty() || agent_session_matches(task, &query))
        });
        let groups = agent_folder_groups(filtered);
        // Search opens matching folders temporarily and leaves the user's normal layout intact.
        let collapsed = if search.is_empty() {
            &self.agent_collapsed_folders
        } else {
            &self.agent_search_collapsed
        };
        let mut counts = std::collections::HashMap::new();
        for (folder, _) in &groups {
            if let Some(path) = folder {
                *counts.entry(folder_name(path)).or_insert(0usize) += 1;
            }
        }
        let mut rows = Vec::with_capacity(self.agent_sessions.len() + groups.len());
        for (index, (folder, sessions)) in groups.into_iter().enumerate() {
            let label = match folder {
                Some(path) if counts[folder_name(path)] > 1 => path,
                Some(path) => folder_name(path),
                None => "No workspace",
            };
            let closed = collapsed.contains(folder.unwrap_or_default());
            rows.push(AgentHistoryItem::Folder {
                index,
                path: folder.map(str::to_owned),
                label: label.to_owned(),
                collapsed: closed,
            });
            if !closed {
                rows.extend(
                    sessions
                        .into_iter()
                        .map(|(source, _)| AgentHistoryItem::Task(source)),
                );
            }
        }
        rows
    }

    // Keep keyboard navigation in exactly the same order as the grouped sidebar.
    pub(super) fn agent_search_targets(&self, search: &str) -> Vec<(usize, &str)> {
        self.agent_history_items(search)
            .into_iter()
            .enumerate()
            .filter_map(|(row, item)| {
                let AgentHistoryItem::Task(source) = item else {
                    return None;
                };
                Some((row, self.agent_sessions.get(source)?["id"].as_str()?))
            })
            .collect()
    }

    fn agent_history_list(&self, search: &str, window: &Window, cx: &Context<Self>) -> AnyElement {
        let rows = self.agent_history_items(search);
        let mut list = column().id("Agent Sessions").flex_1().min_h_0().px(px(6.));
        if rows.is_empty() {
            self.fields.agent_history.scroll.reset(0);
            let (title, detail) = if search.is_empty() {
                ("No tasks yet", "Start a task to see it here.")
            } else {
                ("No matches", "Search by title, folder, model or status.")
            };
            return list
                .child(crate::ember::sidebar_empty(title, detail, cx))
                .into_any_element();
        }

        let matches = if search.is_empty() {
            0
        } else {
            rows.iter()
                .filter(|row| matches!(row, AgentHistoryItem::Task(_)))
                .count()
        };
        list = list.child(self.fields.agent_history.rows(
            rows.len(),
            move |view, index, cx| {
                let Some(row) = rows.get(index) else {
                    return div().into_any_element();
                };
                match row {
                    AgentHistoryItem::Folder {
                        index,
                        path,
                        label,
                        collapsed,
                    } => view.agent_folder_header(*index, path.as_deref(), label, *collapsed, cx),
                    AgentHistoryItem::Task(source) => {
                        let Some(task) = view.agent_sessions.get(*source) else {
                            return div().into_any_element();
                        };
                        view.agent_history_row(*source, task, &cx.weak_entity(), cx)
                    }
                }
                .into_any_element()
            },
            cx,
        ));
        if matches > 0 {
            list = list.child(history_hint(&self.fields.agent_search, matches, window, cx));
        }
        list.into_any_element()
    }

    fn agent_folder_header(
        &self,
        index: usize,
        path: Option<&str>,
        label: &str,
        collapsed: bool,
        cx: &Context<Self>,
    ) -> Div {
        let toggle_key = path.unwrap_or_default().to_owned();
        let mut header = row().w_full().mt_1().items_center().gap_1().child(
            crate::ember::button(("agent-folder", index))
                .ghost()
                .small()
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .aria_expanded(!collapsed)
                .accessibility_label(format!(
                    "{} {}",
                    if collapsed { "Expand" } else { "Collapse" },
                    label
                ))
                .child(
                    Icon::new(if collapsed {
                        Glyph::ChevronRight
                    } else {
                        Glyph::ChevronDown
                    })
                    .small()
                    .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_left()
                        .text_size(px(type_scale::LABEL))
                        .child(label.to_owned()),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.fields.agent_history.selected = None;
                    let folders = if v.fields.agent_search.read(cx).value().trim().is_empty() {
                        &mut v.agent_collapsed_folders
                    } else {
                        &mut v.agent_search_collapsed
                    };
                    if !folders.remove(&toggle_key) {
                        folders.insert(toggle_key.clone());
                    }
                    cx.notify();
                })),
        );
        if let Some(path) = path {
            let path = path.to_owned();
            header = header.child(
                icon_button(
                    ("agent-folder-new", index),
                    Glyph::Plus,
                    format!("New task in {path}"),
                )
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, window, cx| {
                    v.agent_rename_id = None;
                    v.set_agent_folder(path.clone(), window, cx);
                    v.execute(&shell::Entry::New, window, cx);
                    cx.notify();
                })),
            );
        }
        header
    }

    fn agent_history_row(
        &self,
        i: usize,
        item: &Value,
        weak: &gpui_kit::WeakEntity<Desktop>,
        cx: &Context<Self>,
    ) -> Div {
        let id = text(&item["id"]);
        let raw_label = text(&item["title"]);
        let label = if raw_label.trim().is_empty() {
            "Untitled".to_owned()
        } else {
            raw_label.clone()
        };
        let renaming = self.agent_rename_id.as_deref() == Some(id.as_str());
        if renaming {
            let save_id = id.clone();
            let cancel_id = id.clone();
            return row()
                .gap_1()
                .px(px(4.))
                .py(px(2.))
                .child(
                    div().flex_1().min_w_0().child(
                        crate::ember::field(&self.fields.agent_rename, cx)
                            .small()
                            .text_size(px(type_scale::LABEL)),
                    ),
                )
                .child(
                    icon_button("agent-rename-save", Glyph::Check, "Save name")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let title = v.fields.agent_rename.read(cx).value().trim().to_owned();
                            if title.is_empty() {
                                v.notice = "Enter a session title.".into();
                                cx.notify();
                            } else {
                                v.rename_agent_session(save_id.clone(), title, cx);
                            }
                        })),
                )
                .child(
                    icon_button("agent-rename-cancel", Glyph::X, "Cancel rename")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let _ = &cancel_id;
                            v.agent_rename_id = None;
                            cx.notify();
                        })),
                );
        }
        let detail = if self.paused_queues.contains(&id) {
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
            if let Some(outcome) = self.agent_outcomes.get(&id)
                && matches!(
                    status.as_str(),
                    "completed" | "failed" | "cancelled" | "interrupted"
                )
            {
                let preview: String = outcome
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(60)
                    .collect();
                if !preview.is_empty() {
                    parts.push(preview);
                }
            }
            parts.join(" · ")
        };
        let active = matches!(&self.page, Page::Agent(current) if current == &id);
        let running = self.agent_running_live(&id)
            || (active
                && entries(&self.panel["runs"])
                    .iter()
                    .any(session::occupied_run))
            || agent_session_running(item);
        let active = self
            .fields
            .agent_history
            .selected
            .as_deref()
            .map_or(active, |selected| selected == id);
        let icon = Glyph::Bot;
        let open_id = id.clone();
        let open_click = id.clone();
        let stop_click = id.clone();
        let rename_id = id.clone();
        let rename_title = label.clone();
        let stop_id = id.clone();
        let delete_id = id.clone();
        let open_weak = weak.clone();
        let rename_weak = weak.clone();
        let stop_weak = weak.clone();
        let delete_weak = weak.clone();
        let running_menu = running;
        let row_wrapper = row()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                crate::ember::button(("history-item", i))
                    .custom(crate::ember::ghost_variant(active, cx))
                    .cursor_pointer()
                    .flex_1()
                    .min_w_0()
                    .h(px(if detail.is_empty() {
                        ember::size::LIST_ROW
                    } else {
                        ember::size::HISTORY_ROW
                    }))
                    .px(px(8.))
                    .rounded(px(radius::CONTROL))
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
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(if active {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .truncate()
                                            .child(label.clone()),
                                    )
                                    .when(!detail.is_empty(), |d| {
                                        d.child(
                                            ember::ellipsis(
                                                ("history-detail", i),
                                                detail.clone(),
                                                cx,
                                            )
                                            .text_size(px(type_scale::CAPTION))
                                            .text_color(cx.theme().muted_foreground)
                                            .line_height(relative(1.4)),
                                        )
                                    }),
                            )
                            .when(running, |r| {
                                r.child(
                                    self.followups
                                        .get(&id)
                                        .filter(|q| !q.is_empty())
                                        .map(|_| ember::badge("Queued", ember::Tone::Info, cx))
                                        .unwrap_or_else(|| {
                                            ember::badge("Running", ember::Tone::Info, cx)
                                        }),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.open_agent_history(open_click.clone(), window, cx);
                        cx.notify()
                    })),
            )
            .when(running, |r| {
                r.child(
                    icon_button(("agent-stop-sidebar", i), Glyph::Square, "Stop task")
                        .tooltip("Stop this running task")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.stop_agent_session(stop_click.clone(), cx);
                        })),
                )
            });
        div().child(row_wrapper.context_menu(move |menu, _, _| {
            let open = open_id.clone();
            let open_weak = open_weak.clone();
            let rename = rename_id.clone();
            let rename_title = rename_title.clone();
            let rename_weak = rename_weak.clone();
            let stop = stop_id.clone();
            let stop_weak = stop_weak.clone();
            let delete = delete_id.clone();
            let delete_weak = delete_weak.clone();
            menu.item(
                PopupMenuItem::new("Open task").on_click(move |_, window, cx| {
                    let open = open.clone();
                    let _ = open_weak.update(cx, |v, cx| {
                        v.open_agent_history(open, window, cx);
                        cx.notify();
                    });
                }),
            )
            .item(PopupMenuItem::new("Rename").on_click(move |_, window, cx| {
                let rename = rename.clone();
                let title = rename_title.clone();
                let _ = rename_weak.update(cx, |v, cx| {
                    v.agent_rename_id = Some(rename.clone());
                    v.fields.agent_rename.update(cx, |field, cx| {
                        field.set_value(title.clone(), window, cx);
                    });
                    v.fields
                        .agent_rename
                        .read(cx)
                        .focus_handle(cx)
                        .focus(window, cx);
                    cx.notify();
                });
            }))
            .when(running_menu, |menu| {
                menu.item(PopupMenuItem::new("Stop task").on_click(move |_, _, cx| {
                    let stop = stop.clone();
                    let _ = stop_weak.update(cx, |v, cx| {
                        v.stop_agent_session(stop.clone(), cx);
                    });
                }))
            })
            .separator()
            .item(
                PopupMenuItem::new("Delete session")
                    .danger()
                    .on_click(move |_, window, cx| {
                        let delete = delete.clone();
                        let _ = delete_weak.update(cx, |v, cx| {
                            v.confirm_delete_agent(delete.clone(), window, cx);
                        });
                    }),
            )
        }))
    }

    /// The page's scrolling area. It keeps the focused control in view.
    pub(crate) fn workspace_scroll(
        &self,
        fill: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    ) -> AnyElement {
        let scroll_id: SharedString = match &self.page {
            Page::Agent(id) => format!("agent-scroll-{id}").into(),
            _ => self.page.label().into(),
        };
        let handle = match &self.page {
            Page::Generate => Some(self.generation.scroll.clone()),
            Page::Agents => Some(self.agent_editor.scroll.clone()),
            Page::Agent(_) => Some(self.agent_scroll.clone()),
            _ => None,
        };
        let body = column()
            .id(scroll_id.clone())
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .items_center();
        crate::follow_focus::follow_focus(scroll_id, fill(body), handle).into_any_element()
    }

    pub(crate) fn workspace_panel(
        &self,
        cx: &Context<Self>,
        render: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    ) -> AnyElement {
        let contents = self.workspace_panel_contents(cx, render);
        self.workspace_scroll(|scroll| scroll.child(contents))
    }

    /// Shared heading and controls for both scrolling forms and list headers.
    pub(crate) fn workspace_panel_contents(
        &self,
        cx: &Context<Self>,
        render: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    ) -> Div {
        let generate = self.page == Page::Generate;
        let settings = matches!(
            self.page,
            Page::Preferences(_)
                | Page::Customization
                | Page::Settings
                | Page::Tools
                | Page::Memories
                | Page::Modes
        );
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
                | Page::Recommendations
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
                | Page::Preferences(_)
        ) {
            column()
                .gap_4()
                .when(settings, |d| d.gap(px(space::MD)))
                .flex_shrink_0()
        } else if settings {
            settings::settings_card(cx)
        } else {
            section_card(cx)
        }
        .id("form");
        let panel = render(body);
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
            .child(panel)
    }
}

pub(crate) fn agent_session_running(session: &Value) -> bool {
    matches!(
        session["last_run_status"].as_str(),
        Some("running" | "awaiting-approval")
    )
}

/// Match each word in a normalized query, including the status label shown to users.
pub(crate) fn agent_session_matches(session: &Value, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut haystack = String::new();
    for value in [
        &session["title"],
        &session["workspace_path"],
        &session["runtime_id"],
        &session["last_run_status"],
        &session["model"],
        &session["runtime_metadata"]["worktree"]["branch"],
        &session["runtime_metadata"]["worktree"]["path"],
        &session["runtime_metadata"]["worktree"]["source_path"],
    ] {
        if let Some(text) = value.as_str() {
            haystack.push(' ');
            haystack.push_str(text);
        }
    }
    if let Some(status) = session["last_run_status"].as_str() {
        haystack.push(' ');
        haystack.push_str(&agent_status_label(status));
    }
    let haystack = haystack.to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
}

pub(crate) fn agent_folder(session: &Value) -> Option<&str> {
    [
        &session["runtime_metadata"]["worktree"]["source_path"],
        &session["workspace_path"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|path| !path.trim().is_empty())
}

fn folder_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

type FolderGroup<'a> = (Option<&'a str>, Vec<(usize, &'a Value)>);

fn agent_folder_groups<'a>(
    items: impl IntoIterator<Item = (usize, &'a Value)>,
) -> Vec<FolderGroup<'a>> {
    let mut groups: Vec<FolderGroup<'_>> = Vec::new();
    let mut indices = std::collections::HashMap::new();
    for (index, item) in items {
        let folder = agent_folder(item);
        let position = *indices.entry(folder).or_insert_with(|| {
            groups.push((folder, Vec::new()));
            groups.len() - 1
        });
        groups[position].1.push((index, item));
    }
    groups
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
    fn agent_groups_keep_source_paths_and_session_order() {
        let sessions = [
            json!({"workspace_path":"/one/web"}),
            json!({"workspace_path":"/two/web","runtime_metadata":{"worktree":{"source_path":""}}}),
            json!({"workspace_path":"/tmp/checkout","runtime_metadata":{"worktree":{"source_path":"/one/web"}}}),
            json!({}),
        ];
        let groups = super::agent_folder_groups(sessions.iter().enumerate());
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].0, Some("/one/web"));
        assert_eq!(groups[0].1, [(0, &sessions[0]), (2, &sessions[2])]);
        assert_eq!(groups[1].0, Some("/two/web"));
        assert_eq!(groups[2].0, None);
    }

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
