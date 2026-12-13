use super::*;
use workspace::Action as A;

fn transfer_ops(job: &Value) -> &'static [&'static str] {
    match job["status"].as_str() {
        Some("failed") if job["kind"] != "runtime-build" => &["resume", "dismiss"],
        Some("paused") => &["resume", "cancel"],
        Some("completed" | "failed" | "cancelled" | "canceled") => &["dismiss"],
        _ => &["pause", "cancel"],
    }
}
pub fn supports_media(model: &Value, kind: &str) -> bool {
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
    persona: Entity<InputState>,
    speaker: Entity<InputState>,
    knowledge: Entity<InputState>,
    folder: Entity<InputState>,
    pub(crate) zot: Entity<InputState>,
    schedule: Entity<InputState>,
    desktop: Entity<InputState>,
    browser: Entity<InputState>,
    pub(super) agent: Entity<InputState>,
    pub(super) generate: Entity<TextareaState>,
    media_params: Vec<(&'static str, Entity<InputState>)>,
    reference: Option<std::path::PathBuf>,
    video: bool,
    memory_search: Entity<InputState>,
    search: Entity<InputState>,
    pub memory: Entity<InputState>,
    title: Entity<InputState>,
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
        let mut field =
            |label: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(label));
        Self {
            agent_settings: Default::default(),
            editing_memory: None,
            deleting_memory: None,
            persona: field("Optional persona or instructions"),
            speaker: field("Optional voice prompt path on host"),
            folder: field("Optional workspace folder on the selected host"),
            zot: field("New Zot name"),
            schedule: field("Daily task prompt"),
            desktop: field("Task for this computer"),
            browser: field("What should the browser do?"),
            agent,
            media_params: [
                "negative_prompt",
                "width",
                "height",
                "steps",
                "seed",
                "cfg_scale",
                "guidance",
                "video_frames",
                "fps",
            ]
            .into_iter()
            .map(|name| {
                (
                    name,
                    field(match name {
                        "negative_prompt" => "Negative prompt (optional)",
                        "seed" => "Random",
                        _ => "Model default",
                    }),
                )
            })
            .collect(),
            video: false,
            reference: None,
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
    control(id, label, false, cx).on_click(cx.listener(move |view, _, w, cx| {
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
                .child(Input::new(field)),
        )
        .child(
            control(label, label, true, cx).on_click(cx.listener(move |v, _, _, cx| click(v, cx))),
        )
}

impl Desktop {
    pub fn workspace_history(&self, cx: &Context<Self>) -> Stateful<Div> {
        let (title, items) = match &self.page {
            Page::Agents | Page::Agent(_) => ("Agent Sessions", self.agent_sessions.as_slice()),
            Page::Generate => ("Generation History", entries(&self.panel["data"])),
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
                Page::Generate => text(&item["metadata"]["prompt"]),
                Page::Zots => text(&item["name"]),
                _ => text(&item["title"]),
            };
            let action = match self.page {
                Page::Agents | Page::Agent(_) => A::Visit(Page::Agent(id.clone())),
                Page::Computer => A::Visit(Page::Steps(id.clone())),
                Page::Generate => A::Preview(item["blob"].clone()),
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
                Button::new(("history-item", i))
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

    pub fn transfer(&self, i: usize, job: &Value, cx: &Context<Self>) -> Div {
        if job["kind"] == "runtime-build"
            && matches!(
                job["status"].as_str(),
                Some("pending" | "running" | "downloading" | "queued")
            )
        {
            return row().child(task(
                ("cancel-build", i),
                "Cancel build",
                A::CancelBuild(text(&job["id"])),
                cx,
            ));
        }
        let ops = transfer_ops(job);
        let mut line = row();
        for (j, op) in ops.iter().enumerate() {
            line = line.child(task(
                ("transfer", i * 2 + j),
                *op,
                A::Transfer(text(&job["id"]), op.to_string()),
                cx,
            ))
        }
        line
    }

    pub fn pick_file(&mut self, import: bool, cx: &mut Context<Self>) {
        let context = self.chat_revision;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: !import,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut files))) = paths.await
                && let Some(file) = files.pop()
            {
                let _ = this.update(cx, |view, cx| {
                    if view.busy || context != view.chat_revision {
                        return;
                    }
                    if import {
                        view.start(Job::Work(A::Import(file.to_string_lossy().into_owned())))
                    } else {
                        files.push(file);
                        view.options.files.extend(files)
                    }
                    cx.notify()
                });
            }
        })
        .detach();
    }

    pub fn composer_tools(&self, cx: &Context<Self>) -> Div {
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
                        if !v.busy && i < v.options.files.len() {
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
        for (i, part) in self.options.restored.iter().enumerate() {
            let name = part["brazier_blob"]["name"]
                .as_str()
                .or_else(|| part["name"].as_str())
                .unwrap_or("image");
            bar = bar.child(
                control(("restored", i), format!("Remove {name}"), false, cx).on_click(
                    cx.listener(move |v, _, _, cx| {
                        if !v.busy && i < v.options.restored.len() {
                            v.options.restored.remove(i);
                            cx.notify()
                        }
                    }),
                ),
            );
        }
        bar
    }

    pub fn workspace(&self, cx: &Context<Self>) -> impl IntoElement {
        let scroll = column()
            .id(self.page.label())
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .items_center();
        if self.page == Page::Agents {
            return scroll.child(self.new_agent(cx));
        }
        if self.page == Page::Zots {
            return scroll.child(self.zots_workspace(cx));
        }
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
                | Page::Customization
                | Page::Preferences(
                    settings::Section::Engine
                        | settings::Section::Chat
                        | settings::Section::Agent
                        | settings::Section::Computer
                        | settings::Section::Generate
                        | settings::Section::Voice
                        | settings::Section::Web
                )
        ) {
            column().gap_4().flex_shrink_0()
        } else {
            section_card(cx)
        }
        .id("form");
        let panel = match &self.page {
            Page::Recommendations => self.recommendations_panel(body, cx),
            Page::Updates => self.updater.panel(
                body.child(heading("Brazier desktop"))
                    .child(format!("Installed · {}", env!("CARGO_PKG_VERSION"))),
                cx,
            ),
            Page::Preferences(section) => self.preferences_panel(body, *section, cx),
            Page::Customization => self.customization_panel(body, cx),
            Page::Modes => self.modes_panel(body, cx),
            Page::Support => self.support_panel(body, cx),
            Page::Voice => self.voice_panel(body, cx),
            Page::Devices => body.child(self.invitation_form(cx)),
            Page::Users => body.child(self.users_panel(cx)),
            Page::Build => self.build_panel(body, cx),
            Page::Profile(id) => self.profile_panel(body, id, cx),
            Page::Host => body.child(self.connections_panel(cx)),
            Page::Archives(source) => self.archives_panel(body, source, cx),
            Page::Agents | Page::Agent(_) => self.agents_panel(body, cx),
            Page::Generate => self.generate_panel(body, cx),
            Page::Zots => self.zots_panel(body, cx),
            Page::Control => self.control_panel(body, cx),
            Page::Computer => self.computer_panel(body, cx),
            Page::Steps(id) => self.steps_panel(body, id, cx),
            Page::Tools => self.tools_panel(body, cx),
            Page::Memories => self.memories_panel(body, cx),
            Page::Knowledge => self.knowledge_panel(body, cx),
            Page::Runtimes => self.runtimes_panel(body, cx),
            Page::Discover | Page::Files(_) => self.discover_panel(body, cx),
            Page::Settings => self.settings_panel(body, cx),
            Page::Chat | Page::Models | Page::Downloads => body,
        };
        scroll.child(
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
    }
    fn support_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let local = self.host == "This computer";
        let version = env!("CARGO_PKG_VERSION");
        let host_version = text(&self.panel["version"]);
        let summary = format!(
            "Brazier {version}\n{} {}\nHost {host_version} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if local { "local" } else { "remote" }
        );
        body.child(heading("Redacted Support Bundle"))
            .child("Save a diagnostic ZIP to Downloads. Inspect the archive before sharing it.")
            .child(
                task("bundle", "Download Support Bundle…", A::SupportBundle, cx)
                    .disabled(self.busy),
            )
            .child(heading("Report a Problem"))
            .child(
                row()
                    .gap_2()
                    .child(
                        control("copy-summary", "Copy Version Summary", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(summary.clone()));
                                v.notice = "Copied version summary.".into();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        control("open-issues", "Report an Issue on GitHub", false, cx).on_click(
                            |_, _, cx| cx.open_url("https://github.com/dylancvdean/brazier/issues"),
                        ),
                    ),
            )
            .child(heading("About"))
            .child(format!(
                "Brazier {version} · {} · Host {host_version}",
                self.host_name()
            ))
            .when(local, |d| {
                d.child(
                    control("reveal-data", "Show Data Folder", false, cx).on_click(|_, _, cx| {
                        cx.reveal_path(&brazier_protocol::desktop::default_data_dir())
                    }),
                )
            })
    }

    fn recommendations_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        body=body.child(heading("Set up your workspace")).child(format!("Selected host · {}",self.host))
         .child("Choose a model below, then select it in Models & downloads. Use Runtimes to install the matching engine.")
         .child(row().gap_2().child(task("models-back","Models & downloads",A::Visit(Page::Models),cx)).child(task("runtime","Runtimes",A::Visit(Page::Runtimes),cx)));
        if let Some(reason) = data["reason"].as_str() {
            body = body.child(reason.to_owned())
        }
        for (key, title) in [
            ("text", "Chat"),
            ("agent", "Agent"),
            ("computer_use", "Computer use"),
            ("image", "Images"),
            ("video", "Video"),
        ] {
            let entry = &data["categories"][key];
            if entry.is_null() {
                continue;
            }
            body = body
                .child(heading(title))
                .child(text(&entry["label"]))
                .child(text(&entry["summary"]));
            if let Some(problem) = entry["unresolved"].as_str() {
                body = body.child(problem.to_owned());
                continue;
            }
            if entry["tight"] == true {
                body = body.child("This model may exceed your available memory.")
            }
            if !entries(&entry["files"]).is_empty() {
                let gb = entry["bytes"].as_u64().unwrap_or_default() as f64 / 1e9;
                body = body.child(task(
                    key,
                    format!(
                        "Set up {} · {gb:.1} GB plus companions{}",
                        text(&entry["quant"]),
                        if entry["runtime_build"].is_object() {
                            " and runtime build"
                        } else {
                            ""
                        }
                    ),
                    A::Recommended(key, entry.clone()),
                    cx,
                ));
            }
            for (i, part) in entries(&entry["parts"])
                .iter()
                .chain(std::iter::once(entry))
                .enumerate()
            {
                if let Some(id) = part["bundle_id"].as_str() {
                    body = body.child(task(
                        (key, i),
                        format!("Queue {id}"),
                        A::Bundle(id.into()),
                        cx,
                    ));
                }
            }
        }
        #[cfg(voice_enabled)]
        for (i, entry) in entries(&data["voice"]["models"]).iter().enumerate() {
            if entry["kind"] == "personaplex" || entry["kind"] == "streaming-asr" {
                body = body
                    .child(heading("Voice"))
                    .child(text(&entry["summary"]))
                    .child(task(
                        ("voice", i),
                        format!("Queue {}", text(&entry["label"])),
                        A::Snapshot(text(&entry["kind"]), text(&entry["repo_id"])),
                        cx,
                    ));
            }
        }
        body
    }
    fn voice_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let icon = if self.voice_live {
            Glyph::AudioLines
        } else {
            Glyph::Mic
        };
        let tile = card(cx, 10.)
            .size(px(40.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(cx.theme().accent)
            .border_color(cx.theme().primary.opacity(0.3))
            .child(Icon::new(icon).text_color(cx.theme().primary));
        let message = format!(
            "Microphone audio goes to {} while connected. Use headphones to avoid feedback.",
            self.host_name()
        );
        let mut status = row().gap_3().child(tile).child(
            column()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("PersonaPlex"))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().secondary_foreground)
                        .child(message),
                ),
        );
        let mut config = section_card(cx).child(
            row()
                .gap_2()
                .child(Icon::new(Glyph::SlidersHorizontal).small())
                .child("Session configuration"),
        );
        if self.voice_live {
            status = status.child(
                row()
                    .gap_2()
                    .child(
                        control(
                            "mute",
                            if self.muted {
                                "Unmute microphone"
                            } else {
                                "Mute microphone"
                            },
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.muted = !v.muted;
                            let _ = v.jobs.send(Job::Mute(v.muted));
                            cx.notify()
                        })),
                    )
                    .child(
                        control("hangup", "End call", true, cx).on_click(cx.listener(
                            |v, _, _, cx| {
                                let _ = v.jobs.send(Job::Stop);
                                v.status = "Ending call…".into();
                                cx.notify()
                            },
                        )),
                    ),
            );
        } else if self.panel["features"]["voice_enabled"] != true {
            config = config.child("This host needs a voice-enabled daemon.");
        } else {
            if self.panel["features"]["audio_interfaces"]["realtime_voice"]["available"] != true {
                config=config.child("Voice is not ready. Install a PersonaPlex runtime and choose a voice model on the host.");
            }
            for (i, m) in self
                .models
                .iter()
                .filter(|m| {
                    text(&m["id"]).starts_with("personaplex:")
                        || entries(&m["operations"])
                            .iter()
                            .any(|o| o == "realtime-voice")
                })
                .enumerate()
            {
                let id = text(&m["id"]);
                config = config.child(
                    control(("voice-model", i), id.clone(), self.voice_model == id, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.voice_model = id.clone();
                            cx.notify()
                        }),
                    ),
                );
            }
            config = config
                .child(Input::new(&self.fields.persona))
                .child(Input::new(&self.fields.speaker));
            status = status.child(
                control("call", "Start Voice", true, cx)
                    .self_center()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(A::Live(
                            v.voice_model.clone(),
                            v.fields.persona.read(cx).value().trim().into(),
                            v.fields.speaker.read(cx).value().trim().into(),
                        )));
                        cx.notify()
                    })),
            );
        }
        body = body
            .child(section_card(cx).child(status))
            .when(!self.voice_live, |d| d.child(config));
        if !self.voice_text.is_empty() {
            body = body
                .child(heading("Model transcript"))
                .child(self.voice_text.clone());
        }
        body
    }
    fn archives_panel(
        &self,
        mut body: Stateful<Div>,
        source: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let data = &self.panel;
        body = body.child(task(
            "back",
            "Back to knowledge",
            A::Visit(Page::Knowledge),
            cx,
        ));
        let key = match source {
            "wikipedia" => "archives",
            "kiwix" => "sources",
            _ => "packs",
        };
        for (i, archive) in entries(&data[key]).iter().enumerate() {
            let mb = archive["size_bytes"]
                .as_u64()
                .or(archive["download_bytes"].as_u64())
                .unwrap_or_default()
                / 1_000_000;
            body = body.child(
                row()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(text(&archive["title"])))
                    .when(archive["installed"].is_null(), |d| {
                        d.child(task(
                            ("install", i),
                            format!("Install · {mb} MB"),
                            A::InstallArchive(source, text(&archive["id"])),
                            cx,
                        ))
                    })
                    .when(!archive["installed"].is_null(), |d| d.child("Installed")),
            );
        }
        body
    }
    pub(super) fn queue_agent(
        &mut self,
        key: String,
        interrupt: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = self.fields.agent.read(cx).value().trim().to_string();
        if self.busy || p.is_empty() {
            return;
        }
        let q = self.followups.entry(key.clone()).or_default();
        if let Some(run_id) = interrupt {
            q.push_front((uuid::Uuid::new_v4(), p));
            self.start(Job::Work(A::CancelRun(key, run_id)))
        } else {
            q.push_back((uuid::Uuid::new_v4(), p))
        }
        self.fields.agent.update(cx, |s, cx| s.set_value("", w, cx));
        cx.notify()
    }
    fn agents_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let rows = entries(&self.panel["data"]);
        if let Page::Agent(id) = &self.page {
            body = body.child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(task("back", "All sessions", A::Visit(Page::Agents), cx))
                    .child(
                        row()
                            .gap_2()
                            .child(task(
                                "compact-agent",
                                "Compact context",
                                A::CompactAgent(id.clone()),
                                cx,
                            ))
                            .child(task(
                                "delete-agent",
                                "Delete session",
                                A::DeleteAgent(id.clone()),
                                cx,
                            )),
                    ),
            );
            for (i, run) in entries(&data["runs"]).iter().enumerate() {
                let status = text(&run["status"]);
                if run["canResume"] == true {
                    body = body.child(task(
                        ("resume", i),
                        "Resume run",
                        A::Resume(id.clone(), text(&run["id"])),
                        cx,
                    ));
                }
                if let Some(approval_id) = run["approvalId"].as_str()
                    && let Some(approval) = data["approvals"].get(approval_id)
                {
                    let cmd_preview = approval["arguments"]["command"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            serde_json::to_string_pretty(&approval["arguments"])
                                .unwrap_or_else(|_| approval["arguments"].to_string())
                        });
                    body = body.child(
                        card(cx, 10.)
                            .p_3()
                            .border_color(cx.theme().primary.opacity(0.5))
                            .bg(cx.theme().primary.opacity(0.06))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(heading("Approval required"))
                            .child(text(&approval["summary"]))
                            .child(caption(
                                format!(
                                    "Host: {} · Risk: {}",
                                    approval["execution_location"],
                                    text(&approval["risk"])
                                ),
                                cx,
                            ))
                            .child(
                                card(cx, 6.)
                                    .p_2()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(cmd_preview),
                            )
                            .child(
                                row()
                                    .gap_2()
                                    .child(task(
                                        ("decision-deny", i),
                                        "Deny",
                                        A::Decide(
                                            id.clone(),
                                            text(&run["id"]),
                                            approval.clone(),
                                            false,
                                            "once",
                                        ),
                                        cx,
                                    ))
                                    .child(task(
                                        ("decision-session", i),
                                        "Allow for session",
                                        A::Decide(
                                            id.clone(),
                                            text(&run["id"]),
                                            approval.clone(),
                                            true,
                                            "session",
                                        ),
                                        cx,
                                    ))
                                    .child(
                                        task(
                                            ("decision-once", i),
                                            "Allow once",
                                            A::Decide(
                                                id.clone(),
                                                text(&run["id"]),
                                                approval.clone(),
                                                true,
                                                "once",
                                            ),
                                            cx,
                                        )
                                        .primary(),
                                    ),
                            ),
                    );
                }
                if matches!(status.as_str(), "running" | "awaiting-approval") {
                    body = body.child(
                        row()
                            .gap_2()
                            .child(
                                caption(status, cx)
                                    .rounded(px(4.))
                                    .bg(cx.theme().accent)
                                    .text_color(cx.theme().primary)
                                    .px_2()
                                    .py(px(2.)),
                            )
                            .child(task(
                                ("cancel", i),
                                "Cancel run",
                                A::CancelRun(id.clone(), text(&run["id"])),
                                cx,
                            )),
                    );
                } else if let Some(error) = run["error"].as_str() {
                    body = body.child(notice(error, cx))
                }
            }
            for (mi, msg) in rows.iter().enumerate() {
                let role = text(&msg["role"]);
                let content = {
                    let c = text(&msg["payload"]["content"]);
                    if c.is_empty() {
                        text(&msg["payload"]["text"])
                    } else {
                        c
                    }
                };
                if role == "tool" {
                    let tool_name = text(&msg["payload"]["tool_name"]);
                    let preview: String = content.chars().take(900).collect();
                    body = body.child(
                        card(cx, 8.)
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        Icon::new(Glyph::Wrench)
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(caption(
                                        if tool_name.is_empty() {
                                            "Tool output".into()
                                        } else {
                                            tool_name
                                        },
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(preview),
                            ),
                    );
                } else {
                    let user = role == "user";
                    let mut card_div =
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(heading_role(if role == "user" {
                                "You".into()
                            } else if role == "assistant" {
                                "Agent".into()
                            } else {
                                role
                            }));
                    if let Some(calls) = msg["payload"]["tool_calls"].as_array() {
                        for call in calls {
                            let name = text(&call["function"]["name"]);
                            let is_sub = name.contains("subagent");
                            card_div = card_div.child(
                                row()
                                    .gap_2()
                                    .child(
                                        Icon::new(if is_sub {
                                            Glyph::GitBranch
                                        } else {
                                            Glyph::Wrench
                                        })
                                        .small()
                                        .text_color(cx.theme().primary),
                                    )
                                    .child(caption(
                                        format!(
                                            "{} {}",
                                            name,
                                            text(&call["function"]["arguments"])
                                                .chars()
                                                .take(120)
                                                .collect::<String>()
                                        ),
                                        cx,
                                    )),
                            );
                        }
                    }
                    if !content.is_empty() {
                        card_div = card_div.child(markdown(("agent-msg", mi), &content));
                    }
                    body = body.child(
                        row()
                            .items_start()
                            .gap_3()
                            .py_2()
                            .child(avatar(user, cx))
                            .child(card_div),
                    );
                }
            }
            if let Some(q) = self.followups.get(id).filter(|q| !q.is_empty()) {
                if self.paused_queues.contains(id) {
                    let key = id.clone();
                    body = body
                        .child("Send was interrupted. Check the transcript before retrying.")
                        .child(control("resume-queue", "Retry queue", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if !v.busy {
                                    v.paused_queues.remove(&key);
                                    v.start(Job::Work(A::Visit(Page::Agent(key.clone()))));
                                    cx.notify()
                                }
                            }),
                        ));
                }
                let k = id.clone();
                body =
                    body.child(format!("{} queued · Sends in the background", q.len()))
                        .child(control("clear-queue", "Clear queue", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if v.busy {
                                    return;
                                }
                                v.paused_queues.remove(&k);
                                if let Some((_, task)) = v.queued_in_flight.remove(&k) {
                                    task.abort();
                                }
                                v.followups.remove(&k);
                                cx.notify()
                            }),
                        ));
            }
            if !entries(&data["runs"]).iter().any(session::active_run) {
                body = body.child(task(
                    "tree",
                    "Check worktree",
                    A::Worktree(id.clone(), false),
                    cx,
                ));
                if let Some(tree) = data.get("tree") {
                    if tree.is_null() {
                        body = body.child(caption("No managed worktree", cx));
                    } else {
                        let branch_name = text(&tree["branch"]);
                        let changed = tree["changed_files"]
                            .as_array()
                            .or_else(|| tree["files"].as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| {
                                        v.as_str()
                                            .map(str::to_owned)
                                            .or_else(|| v["path"].as_str().map(str::to_owned))
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        let diff_text = text(&tree["diff"]);
                        let mut tree_card =
                            section_card(cx).child(div().font_weight(FontWeight::SEMIBOLD).child(
                                if branch_name.is_empty() {
                                    "Worktree status".into()
                                } else {
                                    format!("Worktree · {branch_name}")
                                },
                            ));
                        if changed.is_empty() {
                            tree_card = tree_card.child(caption("No changed files detected.", cx));
                        } else {
                            tree_card = tree_card
                                .child(caption(format!("{} changed files", changed.len()), cx))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(cx.theme().secondary_foreground)
                                        .child(changed.join("\n")),
                                );
                        }
                        if !diff_text.is_empty() {
                            let preview: String = diff_text.chars().take(1500).collect();
                            tree_card = tree_card.child(
                                card(cx, 6.)
                                    .p_2()
                                    .text_size(px(11.5))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(preview),
                            );
                        }
                        body = body.child(tree_card).child(task(
                            "apply",
                            "Apply worktree changes to workspace",
                            A::Worktree(id.clone(), true),
                            cx,
                        ));
                    }
                }
            }
        }
        body
    }

    pub(super) fn agent_composer(&self, id: &str, cx: &Context<Self>) -> Div {
        let active = entries(&self.panel["runs"])
            .iter()
            .find(|r| session::active_run(r));
        let key = id.to_owned();
        let mut actions = row().gap_2().child(
            icon_button("dictate-task", Glyph::Mic, "Dictate follow-up").on_click(cx.listener(
                |v, _, _, cx| {
                    v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                    cx.notify()
                },
            )),
        );
        let editor = if let Some(run) = active {
            for interrupt in [true, false] {
                let key = key.clone();
                let run_id = text(&run["id"]);
                let label = if interrupt {
                    "Interrupt and send"
                } else {
                    "Queue follow-up"
                };
                actions = actions.child(control(label, label, !interrupt, cx).on_click(
                    cx.listener(move |v, _, w, cx| {
                        v.queue_agent(key.clone(), interrupt.then(|| run_id.clone()), w, cx)
                    }),
                ));
            }
            div().child(
                Input::new(&self.fields.agent)
                    .appearance(false)
                    .bordered(false),
            )
        } else {
            form(
                &self.fields.agent,
                "Continue",
                move |_, p, _| A::Run(key.clone(), p),
                cx,
            )
        };
        row().justify_center().px_4().pb_4().flex_shrink_0().child(
            section_card(cx)
                .w_full()
                .max_w(px(820.))
                .border_color(cx.theme().input)
                .p_3()
                .child(editor)
                .child(actions),
        )
    }

    pub(super) fn submit_agent(&mut self, cx: &mut Context<Self>) {
        let task = self.fields.agent.read(cx).value().trim().to_owned();
        if !task.is_empty() && !self.model.is_empty() {
            self.start(Job::Work(A::CreateAgent(
                self.model.clone(),
                task,
                self.fields.folder.read(cx).value().trim().to_owned(),
                self.fields.agent_settings.clone(),
            )));
            cx.notify()
        }
    }
    fn new_agent(&self, cx: &Context<Self>) -> Div {
        let settings = &self.fields.agent_settings;
        let mode = control(
            "runtime",
            if settings.powerful {
                "Powerful"
            } else {
                "Default"
            },
            false,
            cx,
        )
        .tooltip("Toggle powerful runtime")
        .toggled(settings.powerful)
        .on_click(cx.listener(|v, _, _, cx| {
            let s = &mut v.fields.agent_settings;
            s.powerful = !s.powerful;
            cx.notify()
        }));
        let mut perm_row = row().gap_2().flex_wrap();
        for (idx, (mode_id, label)) in [
            ("ask", "Ask first"),
            ("approve-for-me", "Approve for me"),
            ("sandbox-only", "Sandbox only"),
            ("skip-permissions", "Skip permissions"),
        ]
        .into_iter()
        .enumerate()
        {
            perm_row = perm_row.child(
                control(
                    ("perm-mode", idx),
                    label,
                    settings.permission_mode == mode_id,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.fields.agent_settings.permission_mode = mode_id;
                    cx.notify();
                })),
            );
        }
        let tree = control("worktree", "Git worktree", settings.worktree, cx)
            .toggled(settings.worktree)
            .tooltip("Use a separate Git worktree")
            .on_click(cx.listener(|v, _, _, cx| {
                let s = &mut v.fields.agent_settings;
                s.worktree = !s.worktree;
                cx.notify()
            }));
        let local_host = self.hosts.current.is_none();
        let browse = control("browse-folder", "Browse…", false, cx).on_click(cx.listener(
            |_v, _, window, cx| {
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: None,
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = picker.await
                        && let Some(dir) = paths.into_iter().next()
                    {
                        let _ = this.update_in(cx, |v, window, cx| {
                            v.fields.folder.update(cx, |s, cx| {
                                s.set_value(dir.display().to_string(), window, cx)
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            },
        ));
        let settings = column()
            .px_4()
            .py_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .flex_shrink_0()
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.fields.folder).small()),
                    )
                    .when(local_host, |r| r.child(browse))
                    .child(tree)
                    .child(mode),
            )
            .child(perm_row);
        let mut prompts = row().justify_center().flex_wrap().gap_2().mt_2();
        for (i, (title, prompt)) in [
            (
                "Explore the repository",
                "Summarize this repository: layout, build commands, and test entry points.",
            ),
            ("Run the tests", "Run the test suite and report what fails."),
            (
                "Review my changes",
                "Show me the uncommitted changes and explain them.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            prompts = prompts.child(control(("agent-suggestion", i), title, false, cx).on_click(
                cx.listener(move |v, _, w, cx| {
                    v.fields
                        .agent
                        .update(cx, |s, cx| s.set_value(prompt, w, cx));
                    v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
                }),
            ));
        }
        let folder = self.fields.folder.read(cx).value();
        let location = if folder.trim().is_empty() {
            "a folder you choose"
        } else {
            folder.trim()
        };
        let disabled = self.busy
            || self.model.is_empty()
            || self.fields.agent.read(cx).value().trim().is_empty();
        let run = control("run-agent", "Run", true, cx)
            .icon(Glyph::ArrowUp)
            .disabled(disabled)
            .when(disabled, |b| {
                b.bg(cx.theme().muted)
                    .text_color(cx.theme().muted_foreground)
            })
            .on_click(cx.listener(|v, _, _, cx| {
                v.submit_agent(cx);
            }));
        column()
            .w_full()
            .h_full()
            .child(settings)
            .child(
                column()
                    .flex_1()
                    .min_h(px(210.))
                    .px_4()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        row()
                            .justify_center()
                            .size(px(54.))
                            .rounded(px(14.))
                            .bg(cx.theme().accent)
                            .text_color(cx.theme().primary)
                            .text_size(px(23.))
                            .font_weight(FontWeight::BOLD)
                            .child(">_"),
                    )
                    .child(page_title("Give the agent a task"))
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "It can read, edit, and run commands in {location}."
                            )),
                    )
                    .when(self.model.is_empty(), |d| {
                        d.child(
                            control("agent-choose-model", "Choose a model", true, cx).on_click(
                                cx.listener(|v, _, w, cx| v.show_picker(Picker::Models, w, cx)),
                            ),
                        )
                    })
                    .child(prompts),
            )
            .child(
                row().justify_center().px_4().pb_4().child(
                    card(cx, 14.)
                        .border_color(cx.theme().input)
                        .p(px(14.))
                        .flex()
                        .gap_2()
                        .w_full()
                        .max_w(px(820.))
                        .flex_col()
                        .items_start()
                        .child(
                            div().w_full().child(
                                Input::new(&self.fields.agent)
                                    .appearance(false)
                                    .bordered(false),
                            ),
                        )
                        .child(
                            row()
                                .w_full()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(self.model_button(cx)))
                                .child(
                                    icon_button("dictate-task", Glyph::Mic, "Dictate task")
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.start(Job::Work(A::Dictate(TranscriptTarget::Agent)));
                                            cx.notify()
                                        })),
                                )
                                .child(run),
                        ),
                ),
            )
    }

    pub(super) fn submit_generation(&mut self, cx: &mut Context<Self>) {
        let kind = if self.fields.video { "video" } else { "image" };
        let prompt = self.fields.generate.read(cx).value().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        if !self.media_model.is_empty()
            && !self
                .models
                .iter()
                .any(|m| m["id"] == self.media_model && supports_media(m, kind))
        {
            self.status = "Select a compatible model".into();
            cx.notify();
            return;
        }
        let mut body = serde_json::json!({"prompt":prompt});
        for (name, input) in &self.fields.media_params {
            if kind == "image" && matches!(*name, "fps" | "video_frames") {
                continue;
            }
            let value = input.read(cx).value();
            let raw = value.trim();
            if raw.is_empty() {
                continue;
            }
            if *name == "negative_prompt" {
                body[*name] = Value::String(raw.to_owned())
            } else if let Ok(n) = raw.parse::<serde_json::Number>() {
                body[*name] = Value::Number(n)
            } else {
                self.status = format!("Enter a number for {name}");
                cx.notify();
                return;
            }
        }
        self.start(Job::Work(A::Generate(
            kind.into(),
            self.media_model.clone(),
            body,
            self.fields.reference.clone(),
        )));
        cx.notify()
    }
    fn generate_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        let kind = if self.fields.video { "video" } else { "image" };
        let mut modes = group(cx);
        for m in ["image", "video"] {
            modes = modes.child(
                segment(
                    m,
                    if m == "image" { "Image" } else { "Video" },
                    m == kind,
                    cx,
                )
                .icon(if m == "image" {
                    Glyph::Image
                } else {
                    Glyph::Video
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    if !v.busy && v.fields.video != (m == "video") {
                        v.fields.video = m == "video";
                        v.media_model.clear();
                        cx.notify()
                    }
                })),
            );
        }
        let header = row()
            .justify_between()
            .gap_2()
            .child(
                column()
                    .min_w_0()
                    .flex_1()
                    .child(panel_title(Glyph::Sparkles, "Generate", cx))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("Create images and videos on {}.", self.host_name())),
                    ),
            )
            .child(modes);
        let mut model_row = row().gap_2().flex_wrap().child("Model").child(
            control(
                "default-media",
                "Host default",
                self.media_model.is_empty(),
                cx,
            )
            .on_click(cx.listener(|v, _, _, cx| {
                v.media_model.clear();
                cx.notify()
            })),
        );
        for (i, m) in self
            .models
            .iter()
            .filter(|m| supports_media(m, kind))
            .enumerate()
        {
            let id = text(&m["id"]);
            model_row = model_row.child(
                control(("gen", i), model_name(&id), self.media_model == id, cx)
                    .tooltip(id.clone())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.media_model = if v.media_model == id {
                            String::new()
                        } else {
                            id.clone()
                        };
                        cx.notify()
                    })),
            )
        }
        let mut form = section_card(cx)
            .child(model_row)
            .child(caption("PROMPT", cx))
            .child(
                Textarea::new(&self.fields.generate)
                    .h(px(92.))
                    .bg(cx.theme().background),
            );
        let mut presets = row().gap_2().flex_wrap().child(caption("Size", cx));
        for (idx, (label, w_str, h_str)) in [
            ("512²", "512", "512"),
            ("768²", "768", "768"),
            ("1024²", "1024", "1024"),
            ("16:9", "1280", "720"),
            ("9:16", "720", "1280"),
        ]
        .into_iter()
        .enumerate()
        {
            presets = presets.child(control(("res-preset", idx), label, false, cx).on_click(
                cx.listener(move |v, _, window, cx| {
                    for (name, input) in &v.fields.media_params {
                        if *name == "width" {
                            input.update(cx, |s, cx| s.set_value(w_str, window, cx));
                        } else if *name == "height" {
                            input.update(cx, |s, cx| s.set_value(h_str, window, cx));
                        }
                    }
                    cx.notify();
                }),
            ));
        }
        presets = presets.child(control("rand-seed", "Random seed", false, cx).on_click(
            cx.listener(|v, _, window, cx| {
                let seed = (uuid::Uuid::new_v4().as_u128() % 2_147_483_647) as u64;
                for (name, input) in &v.fields.media_params {
                    if *name == "seed" {
                        input.update(cx, |s, cx| s.set_value(seed.to_string(), window, cx));
                    }
                }
                cx.notify();
            }),
        ));
        form = form.child(presets);
        let mut line = row().gap_2();
        let mut count = 0;
        for (name, input) in &self.fields.media_params {
            let title = match *name {
                "negative_prompt" => {
                    form = form.child(Input::new(input).small());
                    continue;
                }
                "width" => "Width",
                "height" => "Height",
                "steps" => "Steps",
                "cfg_scale" => "CFG scale",
                "guidance" => "Guidance",
                "seed" => "Seed",
                "video_frames" if self.fields.video => "Frames",
                "fps" if self.fields.video => "FPS",
                _ => continue,
            };
            line = line.child(
                column()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(caption(title, cx))
                    .child(Input::new(input).small().aria_label(title)),
            );
            count += 1;
            if count == 3 {
                form = form.child(line);
                line = row().gap_2();
                count = 0;
            }
        }
        if count > 0 {
            form = form.child(line);
        }
        if let Some(path) = self.fields.reference.as_ref() {
            form = form.child(
                img(path.clone())
                    .h(px(96.))
                    .w(px(144.))
                    .object_fit(ObjectFit::Contain),
            );
        }
        let actions = row().gap_2().flex_wrap().child(
            control(
                "init-image",
                if self.fields.reference.is_some() {
                    "Remove starting image"
                } else {
                    "Attach starting image"
                },
                false,
                cx,
            )
            .on_click(cx.listener(|v, _, _, cx| {
                if v.busy {
                    return;
                }
                if v.fields.reference.take().is_some() {
                    cx.notify();
                    return;
                }
                let pick = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: None,
                });
                let host = v.host.clone();
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(mut paths))) = pick.await {
                        let _ = this.update(cx, |v, cx| {
                            if v.host == host && v.page == Page::Generate && !v.busy {
                                v.fields.reference = paths.pop();
                                cx.notify()
                            }
                        });
                    }
                })
                .detach()
            })),
        );
        let disabled = self.busy || self.fields.generate.read(cx).value().trim().is_empty();
        let actions = actions.child(
            control(
                "generate",
                if self.fields.video {
                    "Generate Video"
                } else {
                    "Generate Image"
                },
                true,
                cx,
            )
            .icon(Glyph::Sparkles)
            .disabled(disabled)
            .when(disabled, |b| {
                b.bg(cx.theme().muted)
                    .text_color(cx.theme().muted_foreground)
            })
            .on_click(cx.listener(move |v, _, _, cx| {
                v.submit_generation(cx);
            })),
        );
        body = body
            .child(header)
            .child(form.child(actions))
            .when(!rows.is_empty(), |d| d.child(heading("History")));
        for (i, item) in rows.iter().enumerate() {
            let prompt_str = text(&item["metadata"]["prompt"]);
            let seed_val = item["metadata"]["seed"]
                .as_i64()
                .or_else(|| item["metadata"]["seed"].as_u64().map(|n| n as i64));
            let meta_line = [
                item["metadata"]["width"]
                    .as_u64()
                    .zip(item["metadata"]["height"].as_u64())
                    .map(|(w, h)| format!("{w}×{h}")),
                item["metadata"]["steps"]
                    .as_u64()
                    .map(|s| format!("{s} steps")),
                seed_val.map(|s| format!("seed {s}")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let hash = text(&item["blob"]["sha256"]);
            let thumb = self.image_cache.get(&hash).cloned();
            let reuse_prompt = prompt_str.clone();
            let mut item_card = section_card(cx).child(
                row()
                    .gap_3()
                    .items_start()
                    .when_some(thumb, |r, image| {
                        r.child(
                            img(image)
                                .id(("gen-thumb", i))
                                .size(px(84.))
                                .rounded(px(8.))
                                .flex_shrink_0()
                                .object_fit(ObjectFit::Cover),
                        )
                    })
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().text_size(px(13.)).child(prompt_str))
                            .when(!meta_line.is_empty(), |d| d.child(caption(meta_line, cx)))
                            .child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        control(("reuse-gen", i), "Reuse prompt", false, cx)
                                            .on_click(cx.listener(move |v, _, window, cx| {
                                                v.fields.generate.update(cx, |s, cx| {
                                                    s.set_value(reuse_prompt.clone(), window, cx)
                                                });
                                                if let Some(seed) = seed_val {
                                                    for (name, input) in &v.fields.media_params {
                                                        if *name == "seed" {
                                                            input.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    seed.to_string(),
                                                                    window,
                                                                    cx,
                                                                )
                                                            });
                                                        }
                                                    }
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .when(
                                        matches!(
                                            item["blob"]["mime_type"].as_str(),
                                            Some(
                                                "image/png"
                                                    | "image/jpeg"
                                                    | "image/webp"
                                                    | "video/mp4"
                                                    | "video/webm"
                                            )
                                        ),
                                        |d| {
                                            d.child(task(
                                                ("preview", i),
                                                if item["blob"]["mime_type"]
                                                    .as_str()
                                                    .is_some_and(|m| m.starts_with("video/"))
                                                {
                                                    "Preview 6 s"
                                                } else {
                                                    "Preview"
                                                },
                                                A::Preview(item["blob"].clone()),
                                                cx,
                                            ))
                                        },
                                    )
                                    .child(task(
                                        ("save", i),
                                        "Save to Downloads",
                                        A::Save(item["blob"].clone()),
                                        cx,
                                    )),
                            ),
                    ),
            );
            if let Some((phash, image)) = &self.preview
                && item["blob"]["sha256"] == *phash
            {
                item_card = item_card.child(
                    img(image.clone())
                        .id(("media-preview", i))
                        .w_full()
                        .h(px(360.))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );
            }
            body = body.child(item_card);
        }
        body
    }
    fn zots_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let paused = data["settings"]["paused"] == true;
        let options = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Automations"))
                    .child(task(
                        "pause",
                        if paused {
                            "Resume scheduler"
                        } else {
                            "Pause scheduler"
                        },
                        A::Schedule(paused),
                        cx,
                    )),
            )
            .child(
                row()
                    .gap_2()
                    .child("Model")
                    .child(div().flex_1().min_w_0().child(self.model_button(cx))),
            )
            .child(
                div()
                    .text_color(cx.theme().secondary_foreground)
                    .text_size(px(12.))
                    .child("New daily tasks start disabled, without tools."),
            )
            .child(form(
                &self.fields.zot,
                "Create Zot",
                |v, name, _| A::NewZot(name, v.model.clone()),
                cx,
            ))
            .child(form(
                &self.fields.schedule,
                "Add daily task",
                |v, p, _| A::NewTask(p, v.model.clone()),
                cx,
            ));
        body = body.child(options.child(task(
            "automation-settings",
            "Manage automations…",
            A::Visit(Page::Preferences(settings::Section::Automations)),
            cx,
        )));
        for (key, title) in [
            ("agents", "Zots"),
            ("goals", "Goals"),
            ("jobs", "Scheduled jobs"),
        ] {
            let mut section =
                section_card(cx).child(div().font_weight(FontWeight::SEMIBOLD).child(title));
            if entries(&data[key]).is_empty() {
                section = section.child(caption(format!("No {}", title.to_lowercase()), cx));
            }
            for (i, item) in entries(&data[key]).iter().enumerate() {
                let title = item["name"]
                    .as_str()
                    .or(item["title"].as_str())
                    .unwrap_or_default();
                let status = text(&item["status"]);
                let summary = text(&item["progress_summary"]);
                let mut detail = column()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title.to_owned()),
                            )
                            .when(!status.is_empty(), |d| {
                                d.child(
                                    caption(status, cx)
                                        .rounded(px(4.))
                                        .bg(cx.theme().accent)
                                        .text_color(cx.theme().primary)
                                        .px_2()
                                        .py(px(2.)),
                                )
                            }),
                    )
                    .when(!summary.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(cx.theme().secondary_foreground)
                                .text_size(px(12.))
                                .child(summary),
                        )
                    });
                if key == "jobs" || key == "goals" {
                    let mut actions = row().child(task(
                        (key, i),
                        "Run now",
                        A::RunNow(key, text(&item["id"])),
                        cx,
                    ));
                    if key == "jobs" {
                        let enabled = item["enabled"] == true;
                        actions = actions.child(task(
                            ("toggle", i),
                            if enabled { "Disable" } else { "Enable" },
                            A::ToggleTask(text(&item["id"]), !enabled),
                            cx,
                        ))
                    }
                    detail = detail.child(actions.gap_2());
                }
                section = section.child(detail);
            }
            body = body.child(section);
        }
        body
    }
    fn control_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        body = body.child(
            control("end-control", "Stop desktop control", true, cx).on_click(cx.listener(
                |v, _, _, cx| {
                    v.decision = None;
                    let _ = v.jobs.send(Job::Stop);
                    cx.notify()
                },
            )),
        );
        if self.decision.is_some() {
            body = body
                .child(text(&self.panel["goal"]))
                .child(caption(
                    format!("Execution host · {}", self.panel["location"]),
                    cx,
                ))
                .child(format_computer_action(&self.panel["action"], cx));
            if let Some((_, image)) = &self.preview {
                body = body.child(
                    img(image.clone())
                        .w_full()
                        .h(px(280.))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );
            }
            body=body.child("After approving, switch to the intended window within four seconds. The action uses the current screen and focus.");
            let mut line = row().gap_2();
            for (label, allow) in [("Deny and stop", false), ("Approve once", true)] {
                line = line.child(control(label, label, false, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        if let Some(sender) = v.decision.take() {
                            let _ = sender.send(allow);
                        }
                        v.preview = None;
                        cx.notify()
                    },
                )));
            }
            body = body.child(line);
        }
        body
    }
    fn computer_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let start_browser = form(
            &self.fields.browser,
            "Start session",
            |v, goal, _| A::StartBrowser(goal, v.model.clone()),
            cx,
        );
        let help = "Each suggestion sends a screenshot to the selected vision model. Review one step at a time.";
        body = body.child(
            section_card(cx)
                .child(heading("Supervised browser").mt_0())
                .child(
                    row()
                        .gap_2()
                        .child("Vision model")
                        .child(div().flex_1().min_w_0().child(self.model_button(cx))),
                )
                .child(caption(
                    format!("Execution host · {}", self.host_name()),
                    cx,
                ))
                .child(
                    div()
                        .text_color(cx.theme().secondary_foreground)
                        .child(help),
                )
                .child(start_browser),
        );
        let permissions = &data["permissions"];
        if permissions.is_object() {
            let start_desktop = form(
                &self.fields.desktop,
                "Start desktop task",
                |v, goal, _| A::Desktop(goal, v.model.clone()),
                cx,
            );
            let warning = "Your model receives screenshots of the whole desktop. Hide sensitive windows. Review each input. Esc stops the run. Limit of 12 steps or 10 minutes.";
            body = body.child(
                section_card(cx)
                    .child(heading("Control this desktop").mt_0())
                    .child(format!(
                        "Screen capture · {}    Input · {}",
                        text(&permissions["screen_capture"]),
                        text(&permissions["input_injection"])
                    ))
                    .child(text(&permissions["detail"]))
                    .child(task(
                        "permissions",
                        "Request OS permissions",
                        A::Permissions,
                        cx,
                    ))
                    .child(
                        div()
                            .rounded(px(8.))
                            .p_3()
                            .bg(cx.theme().accent)
                            .child(warning),
                    )
                    .child(start_desktop),
            );
        }
        let mut sessions = section_card(cx).child(heading("Computer sessions").mt_0());
        for (i, item) in entries(&data["sessions"]).iter().enumerate() {
            let id = text(&item["id"]);
            sessions = sessions.child(
                row()
                    .gap_2()
                    .justify_between()
                    .child(task(
                        ("session", i),
                        format!("{} · {}", text(&item["target"]), text(&item["title"])),
                        A::Visit(Page::Steps(id.clone())),
                        cx,
                    ))
                    .child(task(("stop", i), "Stop", A::StopComputer(id), cx)),
            );
        }
        if entries(&data["sessions"]).is_empty() {
            sessions = sessions.child("No saved sessions on this host.")
        };
        body.child(sessions)
    }
    fn steps_panel(&self, mut body: Stateful<Div>, id: &str, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let session = &data["session"];
        body = body.child(
            row()
                .gap_2()
                .child(task(
                    "sessions",
                    "All sessions",
                    A::Visit(Page::Computer),
                    cx,
                ))
                .child(task(
                    "stop-session",
                    "Stop session",
                    A::StopComputer(id.to_owned()),
                    cx,
                )),
        );
        if session["target"] == "browser" && session["permission_mode"] == "ask" {
            body = body.child(format!(
                "{} · {} on {}",
                text(&session["title"]),
                text(&session["model_id"]),
                self.host
            ));
            if let Some((key, image)) = &self.preview
                && key == id
            {
                body = body.child(text(&data["url"])).child(
                    img(image.clone())
                        .w_full()
                        .h(px(320.))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );
            }
            if !data["proposal"].is_null() {
                body = body
                    .child(heading("Proposed step"))
                    .child(format_computer_action(&data["proposal"], cx));
            }
            let nav_id = id.to_owned();
            body = body.child(form(
                &self.fields.browser,
                "Navigate URL",
                move |_, url, _| {
                    A::Submit(
                        nav_id.clone(),
                        serde_json::json!({"action": "navigate", "url": url}),
                    )
                },
                cx,
            ));
            let pending = &data["pending"];
            if !pending.is_null() {
                body = body
                    .child(heading("Execution location"))
                    .child(pending["execution_location"].to_string())
                    .child(
                        row()
                            .gap_2()
                            .child(task(
                                "deny",
                                "Deny",
                                A::Review(id.to_owned(), pending.clone(), false),
                                cx,
                            ))
                            .child(task(
                                "approve",
                                "Approve once",
                                A::Review(id.to_owned(), pending.clone(), true),
                                cx,
                            )),
                    );
            } else {
                if !data["proposal"].is_null() {
                    body = body.child(task(
                        "submit",
                        "Submit step to host",
                        A::Submit(id.to_owned(), data["proposal"].clone()),
                        cx,
                    ));
                }
                body = body.child(task(
                    "suggest",
                    "Capture and suggest next step",
                    A::Suggest(id.to_owned()),
                    cx,
                ));
                let session_id = id.to_owned();
                body = body.child(form(
                    &self.fields.browser,
                    "Set new task",
                    move |_, goal, _| A::BrowserTask(session_id.clone(), goal),
                    cx,
                ));
            }
        }
        body = body.child(heading("History"));
        for step in entries(&data["steps"]) {
            body = body
                .child(heading_role(text(&step["role"])))
                .child(text(&step["content"]))
                .child(text(&step["result"]["message"]))
        }
        body
    }
    pub fn tools_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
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
                        cx.notify()
                    })),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().secondary_foreground)
                    .child("Enabled tools are available to the model for subsequent chat turns."),
            )
            .when(self.picker.is_none(), |d| {
                d.child(task("done", "Back to chat", A::Visit(Page::Chat), cx))
            });
        for (i, t) in rows.iter().enumerate() {
            let name = text(&t["name"]);
            let enabled = self.options.tools.contains(&name);
            let label = format!(
                "{}  {}",
                name,
                if t["network"] == true {
                    "· network"
                } else {
                    ""
                }
            );
            body = body.child(
                column()
                    .pt_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        control(("tool", i), label, enabled, cx)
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
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().secondary_foreground)
                            .child(text(&t["description"])),
                    ),
            );
        }
        body
    }
    fn memories_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        if let Some(enabled) = self.panel["preferences"]["enabled"].as_bool() {
            body = body.child(task(
                "memory-enabled",
                if enabled {
                    "Disable memory"
                } else {
                    "Enable memory"
                },
                A::MemoryPreference(serde_json::json!({"enabled":!enabled})),
                cx,
            ));
        }
        let pref = &self.panel["preferences"];
        if pref.is_object() {
            let mut recall = row()
                .gap_1()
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
                .child(format!("Memory dreaming · {}", text(&pref["dreaming"])));
            for mode in ["off", "ask", "auto"] {
                dreaming = dreaming.child(task(
                    mode,
                    mode,
                    A::MemoryPreference(serde_json::json!({"dreaming":mode})),
                    cx,
                ));
            }
            body = body.child(recall).child(dreaming);
        }
        if let Some(id) = self.fields.editing_memory.clone() {
            body = body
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
                );
        } else {
            body = body
                .child(form(
                    &self.fields.memory,
                    "Remember",
                    |_, v, _| A::Memory(v),
                    cx,
                ))
                .child(form(
                    &self.fields.memory_search,
                    "Search memories",
                    |_, v, _| A::FindMemory(v),
                    cx,
                ))
                .child(task("all-memory", "Show all", A::Visit(Page::Memories), cx));
        }
        for (i, m) in rows.iter().enumerate() {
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
                control(("delete-mem", i), "Delete", false, cx).on_click(cx.listener(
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
            body = body.child(
                row()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(text(&m["text"])))
                    .child(edit)
                    .child(delete)
                    .child(task(
                        ("pin", i),
                        if pinned { "Unpin" } else { "Pin" },
                        A::Pin(text(&m["id"]), !pinned),
                        cx,
                    )),
            )
        }
        body
    }
    fn knowledge_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        body = body
            .child(form(
                &self.fields.knowledge,
                "Search offline",
                |_, q, _| A::FindKnowledge(q),
                cx,
            ))
            .child(text(&data["text"]));
        let mut choices = row();
        for source in ["wikipedia", "kiwix", "packs"] {
            choices = choices.child(task(source, source, A::Visit(Page::Archives(source)), cx))
        }
        body = body.child(choices);
        body = body.child(heading("Offline sources")).child(
            control(
                "import-knowledge-dir",
                "Import local document folder…",
                false,
                cx,
            )
            .on_click(cx.listener(|v, _, _, cx| v.import_knowledge_folder(cx))),
        );
        for (i, s) in entries(&data["sources"]).iter().enumerate() {
            let sid = text(&s["id"]);
            let skind = text(&s["kind"]);
            body = body.child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(format!("{}   {}", sid, text(&s["title"])))
                    .child(
                        control(("rm-know", i), "Remove", false, cx).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.remove_knowledge_source(skind.clone(), sid.clone(), cx);
                            },
                        )),
                    ),
            );
        }
        body = body.child(task(
            "knowledge-tools",
            "Choose knowledge tools for chat",
            A::Visit(Page::Tools),
            cx,
        ));
        body
    }
    fn runtimes_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let rows = entries(&self.panel["data"]);
        let hw = &data["hardware"];
        body = body
            .child(format!(
                "{} · {} · {}",
                text(&hw["os"]),
                text(&hw["architecture"]),
                text(&hw["gpu"])
            ))
            .child(
                row()
                    .gap_2()
                    .child(task(
                        "build",
                        "Build from source",
                        A::Visit(Page::Build),
                        cx,
                    ))
                    .child(
                        control("check-rt-updates", "Check for updates", false, cx)
                            .disabled(self.manage.loading)
                            .on_click(cx.listener(|v, _, _, cx| v.check_runtime_updates(cx))),
                    ),
            )
            .when_some(self.manage.runtime_updates.as_ref(), |d, msg| {
                d.child(caption(msg.clone(), cx))
            })
            .child(heading("Managed installs"));
        for engine in ["llama.cpp", "whisper.cpp", "stable-diffusion.cpp"] {
            body = body.child(task(
                engine,
                format!("Install {engine}"),
                A::Install(engine.into()),
                cx,
            ))
        }
        body = body.child(heading("Detected runtimes"));
        for (i, r) in rows.iter().enumerate() {
            let active = r["active"] == true;
            let rid = text(&r["id"]);
            let del_rid = rid.clone();
            body = body.child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(format!(
                        "{} · {}",
                        text(&r["label"]),
                        text(&r["version"])
                    )))
                    .child(task(
                        ("runtime", i),
                        if active { "Deactivate" } else { "Activate" },
                        A::Runtime(rid, active),
                        cx,
                    ))
                    .when(!active, |row_div| {
                        row_div.child(
                            icon_button(("del-rt", i), Glyph::Trash, "Delete runtime")
                                .ghost()
                                .size(px(26.))
                                .text_color(cx.theme().muted_foreground)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.delete_runtime_id(del_rid.clone(), cx);
                                })),
                        )
                    }),
            )
        }
        body.child(self.extension_engines_card(cx))
    }
    fn discover_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let source = self.manage.discover_source;
        body = body.child(
            group(cx)
                .child(
                    segment(
                        "src-hf",
                        "Hugging Face",
                        source == manage_extras::DiscoverSource::HuggingFace,
                        cx,
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.manage.discover_source = manage_extras::DiscoverSource::HuggingFace;
                        cx.notify();
                    })),
                )
                .child(
                    segment(
                        "src-pf",
                        "Pirate Face (P2P)",
                        source == manage_extras::DiscoverSource::PirateFace,
                        cx,
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.manage.discover_source = manage_extras::DiscoverSource::PirateFace;
                        if v.manage.pirate_catalogue.is_empty() {
                            v.load_pirateface(false, cx);
                        }
                        cx.notify();
                    })),
                ),
        );
        if source == manage_extras::DiscoverSource::PirateFace {
            return body.child(self.pirateface_panel(cx));
        }
        let mut eng_row = row().gap_1().flex_wrap();
        for (ei, &(eng_id, eng_label)) in manage_extras::DISCOVER_ENGINES.iter().enumerate() {
            eng_row = eng_row.child(
                control(
                    ("disc-eng", ei),
                    eng_label,
                    self.manage.discover_engine == eng_id,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.manage.discover_engine = eng_id;
                    cx.notify();
                })),
            );
        }
        let rows = entries(&self.panel["data"]);
        body = body
            .child(eng_row)
            .child(form(
                &self.fields.search,
                "Search",
                |v, q, _| A::Search(q, v.manage.discover_engine),
                cx,
            ))
            .child(self.hf_token_card(cx));
        for (i, m) in rows.iter().enumerate() {
            if let Page::Files(repo) = &self.page {
                let file = text(&m["path"]);
                if file.to_lowercase().ends_with(".gguf") {
                    let mb = m["size"].as_u64().unwrap_or_default() / 1_000_000;
                    body = body.child(task(
                        ("file", i),
                        format!("Download {file} · {mb} MB"),
                        A::Download(repo.clone(), file),
                        cx,
                    ))
                }
            } else {
                let repo = text(&m["id"]);
                body = body.child(task(
                    ("repo", i),
                    repo.clone(),
                    A::Visit(Page::Files(repo)),
                    cx,
                ))
            }
        }
        body
    }
    pub fn settings_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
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
            .child(label_for("Sampling preset"));
        let mut presets = row().gap_1().flex_wrap();
        for (id, label, temp) in [
            ("preset-coding", "Coding · 0.15", Some(0.15f32)),
            ("preset-balanced", "Balanced · 0.7", Some(0.7f32)),
            ("preset-creative", "Creative · 1.0", Some(1.0f32)),
            ("preset-greedy", "Greedy · 0.0", Some(0.0f32)),
        ] {
            let active = self.options.temperature == temp;
            presets = presets.child(choice_button(id, label, active, cx).on_click(cx.listener(
                move |v, _, _, cx| {
                    v.options.temperature = temp;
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
                    cx.notify()
                })),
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
fn heading_role(role: String) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(role)
}

fn format_computer_action(action: &Value, cx: &App) -> Div {
    let kind = action["action"]
        .as_str()
        .or_else(|| action["type"].as_str())
        .unwrap_or("action");
    let mut details = Vec::new();
    if let Some(url) = action["url"].as_str() {
        details.push(format!("URL: {url}"));
    }
    if let (Some(x), Some(y)) = (action["x"].as_f64(), action["y"].as_f64()) {
        details.push(format!("Position: ({x:.0}, {y:.0})"));
    }
    if let Some(t) = action["text"].as_str() {
        details.push(format!("Text: \"{t}\""));
    }
    if let Some(key) = action["key"].as_str() {
        details.push(format!("Key: {key}"));
    }
    if let Some(reason) = action["reason"]
        .as_str()
        .or_else(|| action["thought"].as_str())
    {
        details.push(reason.to_owned());
    }
    let summary = if details.is_empty() {
        serde_json::to_string_pretty(action).unwrap_or_else(|_| action.to_string())
    } else {
        details.join("\n")
    };
    card(cx, 9.)
        .p_3()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            row().gap_2().child(
                caption(kind.to_uppercase(), cx)
                    .rounded(px(4.))
                    .bg(cx.theme().accent)
                    .text_color(cx.theme().primary)
                    .px_2()
                    .py(px(2.)),
            ),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(cx.theme().secondary_foreground)
                .child(summary),
        )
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
