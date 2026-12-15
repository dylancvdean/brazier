use super::*;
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
    pub(crate) persona: Entity<InputState>,
    pub(crate) speaker: Entity<InputState>,
    pub(crate) knowledge: Entity<InputState>,
    pub(crate) folder: Entity<InputState>,
    pub(crate) zot: Entity<InputState>,
    pub(crate) desktop: Entity<InputState>,
    pub(crate) browser: Entity<InputState>,
    pub(super) agent: Entity<InputState>,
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
        let agent = cx.new(|cx| InputState::new(window, cx).placeholder("Describe a task…"));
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
        let mut field =
            |label: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(label));
        Self {
            agent_settings: Default::default(),
            editing_memory: None,
            deleting_memory: None,
            persona: field("Optional persona or instructions"),
            speaker: field("Optional voice prompt path on host"),
            folder,
            zot,
            desktop: field("Task for this computer"),
            browser: field("What should the browser do?"),
            agent,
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
            | A::DeleteAgent(_)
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

impl Desktop {
    pub fn workspace_history(&self, cx: &Context<Self>) -> Stateful<Div> {
        if self.page == Page::Generate {
            return self.generation_history(cx);
        }
        let (title, items) = match &self.page {
            Page::Agents | Page::Agent(_) => ("Agent Sessions", self.agent_sessions.as_slice()),
            Page::Zots => ("Zots", entries(&self.panel["agents"])),
            _ => ("Computer Sessions", entries(&self.panel["sessions"])),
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
                    .justify_between()
                    .h(px(24.))
                    .child(caption(title, cx))
                    .when(matches!(self.page, Page::Agent(_)), |d| {
                        d.child(
                            icon_button("add-agent", Glyph::SquarePen, "New Agent Session")
                                .ghost()
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.start(Job::Work(A::Visit(Page::Agents)));
                                    cx.notify()
                                })),
                        )
                    }),
            );
        if self.page == Page::Zots {
            return list.child(self.zots_sidebar_list(cx));
        }
        for (i, item) in items.iter().enumerate() {
            let id = text(&item["id"]);
            let label = match self.page {
                Page::Zots => text(&item["name"]),
                _ => text(&item["title"]),
            };
            let action = match self.page {
                Page::Agents | Page::Agent(_) => A::Visit(Page::Agent(id.clone())),
                Page::Computer => A::Visit(Page::Steps(id.clone())),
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
            let detail = if self.paused_queues.contains(&id) {
                "Queue paused".into()
            } else if let Some(q) = self.followups.get(&id).filter(|q| !q.is_empty()) {
                format!("{} queued", q.len())
            } else {
                text(&item["last_run_status"])
            };
            let active = self.page == Page::Agent(id);
            list = list.child(
                crate::ember::button(("history-item", i))
                    .ghost()
                    .cursor_pointer()
                    .w_full()
                    .h(px(if detail.is_empty() { 30. } else { 43. }))
                    .when(active, |b| {
                        b.bg(cx.theme().accent).text_color(cx.theme().primary)
                    })
                    .tooltip(label.clone())
                    .accessibility_label(label.clone())
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(13.)).truncate().child(label))
                            .when(!detail.is_empty(), |d| d.child(caption(detail, cx))),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.start(Job::Work(action.clone()));
                        cx.notify()
                    })),
            );
        }
        list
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
