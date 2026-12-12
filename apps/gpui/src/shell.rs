use super::*;
use gpui_kit::component::TitleBar;

const MODES: [Page; 6] = [
    Page::Chat,
    Page::Zots,
    Page::Agents,
    Page::Computer,
    Page::Generate,
    Page::Voice,
];
const MANAGE: &[(&str, Glyph, Page)] = &[
    ("Model Library", Glyph::Library, Page::Models),
    ("Recommended", Glyph::Star, Page::Recommendations),
    ("Download Models", Glyph::CircleArrowDown, Page::Discover),
    ("Runtimes", Glyph::Box, Page::Runtimes),
    ("Downloads", Glyph::Download, Page::Downloads),
    ("Chat Settings", Glyph::MessagesSquare, Page::Settings),
    ("Chat Tools", Glyph::Wrench, Page::Tools),
    ("Memory", Glyph::Brain, Page::Memories),
    ("Knowledge", Glyph::BookOpen, Page::Knowledge),
    ("Connections", Glyph::Cloud, Page::Host),
    ("Desktop Updates", Glyph::RefreshCw, Page::Updates),
];

impl Page {
    fn section(&self) -> Self {
        match self {
            Page::Agent(_) => Page::Agents,
            Page::Steps(_) | Page::Control => Page::Computer,
            Page::Build => Page::Runtimes,
            Page::Profile(_) => Page::Models,
            Page::Files(_) => Page::Discover,
            Page::Devices => Page::Host,
            Page::Archives(_) => Page::Knowledge,
            other => other.clone(),
        }
    }
}

#[derive(Clone)]
enum Entry {
    New,
    Privacy,
    Sidebar,
    Search,
    Refresh,
    Visit(Page),
    Model(String),
    Chat(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Picker {
    Commands,
    Models,
    Settings,
    Tools,
}

impl Desktop {
    fn navigate(&mut self, page: Page) {
        if self.busy || self.page == page {
            return;
        }
        if !MODES.contains(&page.section()) {
            self.sidebar_visible = true;
        }
        if matches!(page, Page::Models | Page::Downloads) && !self.options.private {
            self.page = page;
            self.start(Job::Refresh);
        } else if page == Page::Chat {
            self.page = page;
            self.status.clear();
            self.notice.clear();
        } else {
            self.start(Job::Work(Command::Visit(page)));
        }
    }

    pub fn new_chat(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.options.private {
            self.after_discard = None;
            self.discard = true;
        } else {
            self.reset_chat(private, window, cx);
            self.draft.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub fn show_picker(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.picker = Some(picker);
        self.selected_index = 0;
        self.picker_scroll.set_offset(Point::default());
        self.filter.update(cx, |s, cx| {
            s.set_placeholder(
                if picker == Picker::Models {
                    "Search models"
                } else {
                    "Find a command"
                },
                window,
                cx,
            );
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub fn dismiss_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.confirm_delete = false;
        if self.page == Page::Chat {
            self.draft.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn execute(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let picking_model = self.picker == Some(Picker::Models);
        if self.picker.is_some() {
            self.dismiss_picker(window, cx);
        }
        match entry {
            Entry::Sidebar => self.sidebar_visible = !self.sidebar_visible,
            _ if self.busy => return,
            Entry::New => self.new_chat(false, window, cx),
            Entry::Privacy => self.new_chat(!self.options.private, window, cx),
            Entry::Search => {
                self.navigate(Page::Chat);
                self.sidebar_visible = true;
                self.search.read(cx).focus_handle(cx).focus(window, cx);
            }
            Entry::Refresh => self.start(match &self.page {
                Page::Chat if !self.chat.is_empty() && !self.options.private => {
                    Job::Sync(self.chat.clone())
                }
                Page::Chat | Page::Models | Page::Downloads => Job::Refresh,
                p => Job::Work(Command::Visit(p.clone())),
            }),
            Entry::Visit(p) => self.navigate(p.clone()),
            Entry::Chat(id) => self.start(Job::Open(id.clone())),
            Entry::Model(id) => {
                self.model = id.clone();
                self.remember();
                if !picking_model {
                    self.navigate(Page::Chat);
                }
            }
        }
        cx.notify();
    }

    fn entries(&self, cx: &App) -> Vec<(String, &'static str, Entry)> {
        let mut items = vec![];
        let query = self.filter.read(cx).value().to_lowercase();
        let mut add = |label: &str, detail, entry| {
            let haystack = label.to_lowercase();
            if query.split_whitespace().all(|word| haystack.contains(word)) {
                items.push((label.to_owned(), detail, entry));
            }
        };
        let commands = self.picker == Some(Picker::Commands);
        if commands {
            add("New Chat", "Chat", Entry::New);
            add(
                if self.options.private {
                    "Leave Incognito"
                } else {
                    "Enter Incognito"
                },
                "Chat",
                Entry::Privacy,
            );
            add("Search Conversations", "Chat", Entry::Search);
            add("Toggle Sidebar", "View", Entry::Sidebar);
            add("Refresh", "View", Entry::Refresh);
            for page in MODES {
                add(page.label(), "Workspace", Entry::Visit(page));
            }
            for (label, _, page) in MANAGE {
                add(label, "Manage", Entry::Visit(page.clone()));
            }
        }
        for model in self.models.iter().filter(|m| chat_model(m)) {
            let id = text(&model["id"]);
            add(
                &id,
                if id == self.model {
                    "Selected"
                } else {
                    "Model"
                },
                Entry::Model(id.clone()),
            );
        }
        if commands {
            for chat in &self.chats {
                add(
                    &text(&chat["title"]),
                    "Conversation",
                    Entry::Chat(text(&chat["id"])),
                );
            }
        } else {
            add("Manage Models…", "Library", Entry::Visit(Page::Models));
        }
        items
    }

    pub fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if self.picker.is_some() {
            match key.key.as_str() {
                "escape" => self.dismiss_picker(window, cx),
                _ if matches!(self.picker, Some(Picker::Settings | Picker::Tools)) => return,
                "enter" => {
                    if let Some((_, _, entry)) = self.entries(cx).get(self.selected_index) {
                        self.execute(entry, window, cx);
                    }
                }
                "up" | "down" => {
                    let last = self.entries(cx).len().saturating_sub(1);
                    self.selected_index = if key.key == "up" {
                        self.selected_index.saturating_sub(1)
                    } else {
                        (self.selected_index + 1).min(last)
                    };
                    self.picker_scroll.scroll_to_item(self.selected_index);
                    cx.notify();
                }
                _ => return,
            }
        } else if key.modifiers.platform || key.modifiers.control {
            match key.key.as_str() {
                "k" => self.show_picker(Picker::Commands, window, cx),
                "m" if key.modifiers.shift => self.show_picker(Picker::Models, window, cx),
                "n" => self.execute(&Entry::New, window, cx),
                "b" => self.execute(&Entry::Sidebar, window, cx),
                "f" => self.execute(&Entry::Search, window, cx),
                "r" => self.execute(&Entry::Refresh, window, cx),
                "j" => self.navigate(Page::Downloads),
                "," => self.toggle_manage(),
                "enter" => self.send(window, cx),
                _ => return,
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub fn picker_overlay(&self, cx: &Context<Self>) -> impl IntoElement {
        let backdrop = div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_center()
            .occlude()
            .child(
                div()
                    .id("dismiss")
                    .absolute()
                    .inset_0()
                    .bg(black().opacity(0.38))
                    .on_click(cx.listener(|v, _, w, cx| v.dismiss_picker(w, cx))),
            );
        let popup = card(cx, 12.)
            .occlude()
            .flex()
            .flex_col()
            .w(px(460.))
            .p_5()
            .gap_3()
            .shadow_xl();
        if let Some(picker @ (Picker::Settings | Picker::Tools)) = self.picker {
            let tools = picker == Picker::Tools;
            let title = if tools {
                "Tools and memory"
            } else {
                "Chat settings"
            };
            let body = column().id(title).gap_3().flex_shrink_0();
            let contents = if tools {
                self.tools_panel(body, cx)
            } else {
                self.settings_panel(body, cx)
            };
            return backdrop.child(
                popup
                    .track_focus(&self.overlay_focus)
                    .max_h(relative(0.78))
                    .child(
                        row().justify_between().child(page_title(title)).child(
                            icon_button("close-panel", Glyph::X, "Close")
                                .ghost()
                                .on_click(cx.listener(|v, _, w, cx| v.dismiss_picker(w, cx))),
                        ),
                    )
                    .child(
                        column()
                            .id("panel-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(contents),
                    ),
            );
        }
        let entries = self.entries(cx);
        let mut list = column()
            .id("matches")
            .track_scroll(&self.picker_scroll)
            .h(px(285.))
            .overflow_y_scroll()
            .gap(px(3.));
        if entries.is_empty() {
            list = list.child(caption("No matches", cx));
        }
        for (i, (label, detail, entry)) in entries.into_iter().enumerate() {
            let highlighted = i == self.selected_index;
            let button = if let Entry::Model(id) = &entry {
                let selected = id == &self.model;
                Button::new(("entry", i))
                    .ghost()
                    .h(px(52.))
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .accessibility_label(label.clone())
                    .toggled(selected)
                    .when(selected, |b| b.bg(cx.theme().accent))
                    .when(highlighted, |b| b.border_1().border_color(cx.theme().ring))
                    .child(Icon::new(Glyph::Box).small().text_color(cx.theme().primary))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(model_name(id)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(id.clone()),
                            ),
                    )
                    .when(selected, |b| {
                        b.child(
                            Icon::new(Glyph::Check)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                    })
            } else {
                list_button(("entry", i), label.clone(), highlighted, cx).child(caption(detail, cx))
            };
            list = list.child(
                button
                    .tooltip(label)
                    .on_click(cx.listener(move |v, _, w, cx| v.execute(&entry, w, cx))),
            );
        }
        backdrop.child(
            popup
                .when(self.picker == Some(Picker::Models), |d| {
                    d.child(page_title("Choose a model"))
                })
                .child(
                    Input::new(&self.filter)
                        .prefix(Icon::new(Glyph::Search))
                        .cleanable(true),
                )
                .child(list),
        )
    }

    fn toggle_manage(&mut self) {
        self.navigate(if MODES.contains(&self.page.section()) {
            Page::Models
        } else {
            Page::Chat
        });
    }

    pub fn toolbar(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let section = self.page.section();
        let compact = window.viewport_size().width < px(860.);
        let width = if self.sidebar_visible {
            240.
        } else if cfg!(target_os = "macos") {
            132.
        } else {
            52.
        };
        let mut modes = group(cx);
        for (i, page) in MODES.into_iter().enumerate() {
            let label = if page == Page::Computer {
                "Computer"
            } else {
                page.label()
            };
            modes = modes.child(
                segment(("mode", i), label, section == page, cx)
                    .when(compact, |b| b.px(px(6.)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.navigate(page.clone());
                        cx.notify()
                    })),
            );
        }
        let downloading = self.downloads.iter().any(|d| {
            matches!(
                d["status"].as_str(),
                Some("pending" | "running" | "downloading" | "queued")
            )
        });
        let actions = group(cx)
            .child(
                icon_button("commands", Glyph::Command, "Command Palette")
                    .ghost()
                    .on_click(cx.listener(|v, _, w, cx| v.show_picker(Picker::Commands, w, cx))),
            )
            .child(
                icon_button("downloads", Glyph::CircleArrowDown, "Downloads")
                    .ghost()
                    .when(downloading || section == Page::Downloads, |b| {
                        b.text_color(cx.theme().primary)
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.navigate(Page::Downloads);
                        cx.notify()
                    })),
            )
            .child(
                icon_button("manage", Glyph::SlidersHorizontal, "Manage")
                    .ghost()
                    .when(!MODES.contains(&section), |b| {
                        b.text_color(cx.theme().primary).bg(cx.theme().accent)
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.toggle_manage();
                        cx.notify()
                    })),
            );
        let bar = row()
            .w_full()
            .h(px(52.))
            .flex_shrink_0()
            .child(
                row()
                    .w(px(width))
                    .flex_shrink_0()
                    .h_full()
                    .justify_end()
                    .pr(px(8.))
                    .when(self.sidebar_visible, |d| d.bg(cx.theme().sidebar))
                    .child(
                        icon_button("sidebar", Glyph::PanelLeft, "Toggle Sidebar")
                            .ghost()
                            .size(px(36.))
                            .rounded(px(18.))
                            .bg(cx.theme().secondary)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.sidebar_visible = !v.sidebar_visible;
                                cx.notify()
                            })),
                    ),
            )
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .px(px(5.))
                    .gap_2()
                    .child(modes)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(15.))
                            .when(!compact, |d| d.child("Brazier")),
                    )
                    .child(actions),
            );
        if cfg!(target_os = "macos") {
            TitleBar::new()
                .pl_0()
                .h(px(52.))
                .border_0()
                .bg(transparent_black())
                .child(bar)
                .into_any_element()
        } else {
            bar.into_any_element()
        }
    }

    fn history(&self, cx: &Context<Self>) -> Div {
        let query = self.search.read(cx).value().to_lowercase();
        let mut list = column()
            .id("history")
            .flex_1()
            .min_h_0()
            .px(px(6.))
            .overflow_y_scroll()
            .gap(px(2.));
        let results = self
            .matches
            .as_ref()
            .filter(|(q, _)| q.to_lowercase() == query && !q.is_empty());
        let mut empty = true;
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
            empty = false;
            let id = text(&c["id"]);
            list = list.child(
                list_button(
                    ("chat", i),
                    title.replace(['\n', '\r'], " "),
                    self.page == Page::Chat && self.chat == id,
                    cx,
                )
                .tooltip(title)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.start(Job::Open(id.clone()));
                    cx.notify()
                })),
            );
        }
        if empty {
            list = list.child(
                div()
                    .px(px(10.))
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(if query.is_empty() {
                        "No saved chats yet"
                    } else {
                        "No matches"
                    }),
            );
        }
        column()
            .flex_1()
            .min_h_0()
            .child(
                column()
                    .p(px(10.))
                    .gap(px(10.))
                    .child(
                        Button::new("new")
                            .h(px(30.))
                            .w_full()
                            .cursor_pointer()
                            .rounded(px(8.))
                            .border_color(cx.theme().border)
                            .accessibility_label("New chat")
                            .child(
                                Icon::new(Glyph::Plus)
                                    .with_size(px(14.))
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.5))
                                    .text_color(cx.theme().foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("New chat"),
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.new_chat(false, w, cx))),
                    )
                    .child(
                        Input::new(&self.search)
                            .small()
                            .text_size(px(12.))
                            .min_h(px(27.))
                            .bg(cx.theme().background)
                            .border_color(cx.theme().border)
                            .prefix(
                                Icon::new(Glyph::Search)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .cleanable(true),
                    ),
            )
            .child(
                row()
                    .pl(px(14.))
                    .pr(px(4.))
                    .justify_between()
                    .child(caption("Recent", cx))
                    .child(
                        icon_button("history-import", Glyph::Upload, "Import Chat")
                            .ghost()
                            .size(px(20.))
                            .text_color(cx.theme().muted_foreground)
                            .disabled(self.busy || self.options.private)
                            .on_click(cx.listener(|v, _, _, cx| v.pick_file(true, cx))),
                    ),
            )
            .child(list)
    }

    fn management(&self, cx: &Context<Self>) -> Stateful<Div> {
        let mut nav = column()
            .id("manage-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(14.))
            .gap(px(2.));
        let section = self.page.section();
        for (i, (label, glyph, page)) in MANAGE.iter().enumerate() {
            if let Some(header) = match page {
                Page::Models => Some("Models & Engine"),
                Page::Settings => Some("Chat"),
                Page::Host => Some("System"),
                _ => None,
            } {
                nav = nav.child(caption(header, cx).mt_2().mb_1());
            }
            nav = nav.child(
                list_button(("manage", i), label.to_string(), section == *page, cx)
                    .icon(Icon::new(*glyph).text_color(cx.theme().primary))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.navigate(page.clone());
                        cx.notify()
                    })),
            );
        }
        nav
    }

    pub fn host_name(&self) -> &str {
        if cfg!(target_os = "macos") && self.host == "This computer" {
            "This Mac"
        } else {
            &self.host
        }
    }

    pub fn sidebar(&self, cx: &Context<Self>) -> Div {
        let online = self.queue_client.is_some() && self.sync_error.is_none();
        let status = if online {
            "Connected"
        } else if self.busy {
            "Connecting…"
        } else {
            "Offline"
        };
        let host = self.host_name();
        let content = match self.page.section() {
            Page::Chat | Page::Voice => self.history(cx).into_any_element(),
            Page::Agents | Page::Generate | Page::Computer | Page::Zots => {
                self.workspace_history(cx).into_any_element()
            }
            _ => self.management(cx).into_any_element(),
        };
        column()
            .w(px(240.))
            .h_full()
            .flex_shrink_0()
            .bg(cx.theme().sidebar)
            .child(content)
            .child(
                div()
                    .p(px(10.))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("host")
                            .w_full()
                            .h(px(43.))
                            .rounded(px(8.))
                            .border_color(cx.theme().border)
                            .cursor_pointer()
                            .accessibility_label(format!("{host}, {status}"))
                            .tooltip("Switch host")
                            .child(div().size(px(7.)).rounded_full().bg(if online {
                                Hsla::from(rgb(0x30d158))
                            } else {
                                cx.theme().muted_foreground
                            }))
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::NORMAL)
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(cx.theme().foreground)
                                            .child(host.to_owned()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(status),
                                    ),
                            )
                            .child(
                                Icon::new(Glyph::ChevronsUpDown)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.navigate(Page::Host);
                                cx.notify()
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{MANAGE, MODES, Page};

    #[test]
    fn detail_pages_keep_their_parent_selected() {
        for (page, expected) in [
            (Page::Agent("id".into()), Page::Agents),
            (Page::Steps("id".into()), Page::Computer),
            (Page::Control, Page::Computer),
            (Page::Files("org/repo".into()), Page::Discover),
            (Page::Profile("model".into()), Page::Models),
            (Page::Devices, Page::Host),
            (Page::Build, Page::Runtimes),
            (Page::Archives("kiwix"), Page::Knowledge),
        ] {
            assert!(page.section() == expected, "{}", page.label());
            assert!(MODES.contains(&expected) || MANAGE.iter().any(|(_, _, p)| *p == expected));
        }
    }
}
