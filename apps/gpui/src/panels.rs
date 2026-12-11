use super::*;
use workspace::Action as A;

pub fn chat_model(m: &Value) -> bool {
    m["operations"]
        .as_array()
        .is_none_or(|ops| ops.iter().any(|op| op == "chat"))
}

pub struct Fields {
    origin: Entity<InputState>,
    key: Entity<InputState>,
    knowledge: Entity<InputState>,
    folder: Entity<InputState>,
    zot: Entity<InputState>,
    schedule: Entity<InputState>,
    browser: Entity<InputState>,
    agent: Entity<InputState>,
    generate: Entity<InputState>,
    search: Entity<InputState>,
    memory: Entity<InputState>,
    title: Entity<InputState>,
}
impl Fields {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let mut field =
            |label: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(label));
        Self {
            folder: field("Optional workspace folder on the selected host"),
            zot: field("New Zot name"),
            schedule: field("Daily task prompt"),
            browser: field("What should the browser do?"),
            agent: field("Task for the sandboxed agent"),
            generate: field("Describe the scene"),
            search: field("Search Hugging Face for GGUF models"),
            memory: field("A fact to remember"),
            title: field("Conversation title"),
            knowledge: field("Search installed sources"),
            origin: field("https://host.example"),
            key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("API key for this session")
            }),
        }
    }
}

pub fn task(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    action: A,
    cx: &Context<Desktop>,
) -> Button {
    control(id, label, false, cx).on_click(cx.listener(move |view, _, _, cx| {
        view.start(Job::Work(action.clone()));
        cx.notify()
    }))
}

fn entries(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn form(
    field: &Entity<InputState>,
    label: &'static str,
    make: impl Fn(&Desktop, String, &App) -> A + 'static,
    cx: &Context<Desktop>,
) -> Div {
    let input = field.clone();
    row()
        .gap_2()
        .child(div().flex_1().child(Input::new(field)))
        .child(
            control(label, label, true, cx).on_click(cx.listener(move |view, _, _, cx| {
                let value = input.read(cx).value().trim().to_owned();
                if !value.is_empty() {
                    view.start(Job::Work(make(view, value, cx)));
                    cx.notify()
                }
            })),
        )
}

impl Desktop {
    pub fn navigation(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut nav = column().gap_1();
        for (i, pair) in [
            [Page::Chat, Page::Agents],
            [Page::Generate, Page::Zots],
            [Page::Computer, Page::Knowledge],
            [Page::Memories, Page::Runtimes],
        ]
        .into_iter()
        .enumerate()
        {
            let mut line = row().gap_1();
            for (j, p) in pair.into_iter().enumerate() {
                line = line.child(
                    div()
                        .flex_1()
                        .child(task(("nav", 2 * i + j), p.label(), A::Visit(p), cx).w_full()),
                );
            }
            nav = nav.child(line);
        }
        nav.child(task(
            "models",
            "Models & downloads",
            A::Visit(Page::Models),
            cx,
        ))
    }

    pub fn transfer(&self, i: usize, job: &Value, cx: &Context<Self>) -> Div {
        let ops: &[&str] = match job["status"].as_str() {
            Some("paused" | "failed") => &["resume", "cancel"],
            Some("completed" | "cancelled" | "canceled") => &["dismiss"],
            _ => &["pause", "cancel"],
        };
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

    fn pick_file(&mut self, import: bool, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut files))) = paths.await
                && let Some(file) = files.pop()
            {
                let _ = this.update(cx, |view, cx| {
                    if import {
                        view.start(Job::Work(A::Import(file.to_string_lossy().into_owned())))
                    } else {
                        view.options.attachment = Some(file)
                    }
                    cx.notify()
                });
            }
        })
        .detach();
    }

    pub fn composer_tools(&self, cx: &Context<Self>) -> Div {
        let label = self
            .options
            .attachment
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| format!("Remove {}", n.to_string_lossy()))
            .unwrap_or_else(|| "Attach file".into());
        row()
            .gap_1()
            .flex_wrap()
            .child(
                control("file", label, false, cx).on_click(cx.listener(|view, _, _, cx| {
                    if !view.busy && view.options.attachment.take().is_none() {
                        view.pick_file(false, cx)
                    }
                    cx.notify()
                })),
            )
            .when_some(
                self.options.attachment.clone().filter(|p| {
                    p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                }),
                |d, p| d.child(task("transcribe", "Transcribe WAV", A::Transcribe(p), cx)),
            )
            .child(task(
                "tools",
                format!("Tools · {}", self.options.tools.len()),
                A::Visit(Page::Tools),
                cx,
            ))
            .child(
                control("recall", "Recall memory", self.options.memory, cx).on_click(cx.listener(
                    |view, _, _, cx| {
                        view.options.memory = !view.options.memory;
                        cx.notify()
                    },
                )),
            )
            .child(task(
                "settings",
                "Chat settings",
                A::Visit(Page::Settings),
                cx,
            ))
    }

    pub fn workspace(&self, cx: &Context<Self>) -> impl IntoElement {
        let body = column()
            .id(self.page.label())
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .p_6()
            .gap_3();

        match &self.page {
            Page::Host => self.host_panel(body, cx),
            Page::Archives(source) => self.archives_panel(body, source, cx),
            Page::Agents | Page::Agent(_) => self.agents_panel(body, cx),
            Page::Generate => self.generate_panel(body, cx),
            Page::Zots => self.zots_panel(body, cx),
            Page::Computer => self.computer_panel(body, cx),
            Page::Steps(id) => self.steps_panel(body, id, cx),
            Page::Tools => self.tools_panel(body, cx),
            Page::Memories => self.memories_panel(body, cx),
            Page::Knowledge => self.knowledge_panel(body, cx),
            Page::Runtimes => self.runtimes_panel(body, cx),
            Page::Discover | Page::Files(_) => self.discover_panel(body, cx),
            Page::Settings => self.settings_panel(body, cx),
            Page::Chat | Page::Models => body,
        }
    }
    fn host_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let local = control("local", "Use this computer", false, cx).on_click(cx.listener(
            |v, _, _, cx| {
                v.start(Job::Connect(None));
                cx.notify()
            },
        ));
        let connect =
            control("connect", "Connect", true, cx).on_click(cx.listener(|v, _, w, cx| {
                if !v.busy {
                    let host = v.fields.origin.read(cx).value().trim().to_owned();
                    let key = v.fields.key.read(cx).value().trim().to_owned();
                    v.fields.key.update(cx, |s, cx| s.set_value("", w, cx));
                    v.start(Job::Connect(Some((host, key))));
                    cx.notify()
                }
            }));
        body = body
            .child(heading("Inference host"))
            .child(format!("Current · {}", self.host))
            .child(local);
        body.child(heading("Remote HTTPS"))
            .child("Only connect to a trusted host. Switching hosts clears the current draft, file and tool selection.")
            .child(Input::new(&self.fields.origin)).child(Input::new(&self.fields.key)).child(connect)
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
                    .child(div().flex_1().child(text(&archive["title"])))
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
    fn agents_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let rows = entries(&self.panel["data"]);
        if let Page::Agent(id) = &self.page {
            body = body.child(task("back", "All sessions", A::Visit(Page::Agents), cx));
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
                    body = body
                        .child(heading("Approval required"))
                        .child(text(&approval["summary"]))
                        .child(format!(
                            "Host · {}\nRisk · {}\n{}",
                            approval["execution_location"],
                            text(&approval["risk"]),
                            approval["arguments"]
                        ));
                    let mut buttons = row().gap_2();
                    for allow in [false, true] {
                        buttons = buttons.child(task(
                            ("decision", i * 2 + usize::from(allow)),
                            if allow { "Allow once" } else { "Deny" },
                            A::Decide(id.clone(), text(&run["id"]), approval.clone(), allow),
                            cx,
                        ))
                    }
                    body = body.child(buttons)
                }
                if matches!(status.as_str(), "running" | "awaiting-approval") {
                    body = body.child(row().child(status).child(task(
                        ("cancel", i),
                        "Cancel run",
                        A::CancelRun(id.clone(), text(&run["id"])),
                        cx,
                    )));
                } else if let Some(error) = run["error"].as_str() {
                    body = body.child(error.to_owned())
                }
            }
            for msg in rows {
                let content = text(&msg["payload"]["content"]);
                body = body
                    .child(heading_role(text(&msg["role"])))
                    .child(if content.is_empty() {
                        text(&msg["payload"]["text"])
                    } else {
                        content
                    });
            }
            let id = id.clone();
            body = body.child(form(
                &self.fields.agent,
                "Continue",
                move |_, p, _| A::Run(id.clone(), p),
                cx,
            ));
        } else {
            body = body
                .child(heading("New sandboxed session"))
                .child(format!("Model · {}   /   {}", self.model, self.host))
                .child(Input::new(&self.fields.folder))
                .child(form(
                    &self.fields.agent,
                    "Run task",
                    |view, p, cx| {
                        A::CreateAgent(
                            view.model.clone(),
                            p,
                            view.fields.folder.read(cx).value().trim().to_owned(),
                        )
                    },
                    cx,
                ))
                .child(heading("Recent sessions"));
            for (i, item) in rows.iter().enumerate() {
                body = body.child(task(
                    ("session", i),
                    format!(
                        "{}   ·   {}",
                        text(&item["title"]),
                        text(&item["last_run_status"])
                    ),
                    A::Visit(Page::Agent(text(&item["id"]))),
                    cx,
                ));
            }
        };
        body
    }
    fn generate_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        body = body
            .child(heading("Image or video"))
            .child("Use the daemon default or choose a media model.");
        for (i, m) in self
            .models
            .iter()
            .filter(|m| {
                entries(&m["capabilities"]["output_modalities"])
                    .iter()
                    .any(|x| x == "image" || x == "video")
                    || m["engine"] == "stable-diffusion.cpp"
            })
            .enumerate()
        {
            let id = text(&m["id"]);
            body = body.child(
                control(("gen", i), id.clone(), self.media_model == id, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.media_model = if v.media_model == id {
                            String::new()
                        } else {
                            id.clone()
                        };
                        cx.notify()
                    },
                )),
            )
        }
        body = body.child(Input::new(&self.fields.generate));
        let mut buttons = row().gap_2();
        for kind in ["image", "video"] {
            buttons = buttons.child(
                control(kind, format!("Generate {kind}"), kind == "image", cx).on_click(
                    cx.listener(move |v, _, _, cx| {
                        let prompt = v.fields.generate.read(cx).value().trim().to_owned();
                        if !prompt.is_empty() {
                            v.start(Job::Work(A::Generate(
                                kind.into(),
                                v.media_model.clone(),
                                prompt,
                            )));
                            cx.notify()
                        }
                    }),
                ),
            );
        }
        body = body.child(buttons).child(heading("History"));
        for (i, item) in rows.iter().enumerate() {
            body = body.child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(text(&item["metadata"]["prompt"])))
                    .when(
                        matches!(
                            item["blob"]["mime_type"].as_str(),
                            Some("image/png" | "image/jpeg" | "image/webp")
                        ),
                        |d| {
                            d.child(task(
                                ("preview", i),
                                "Preview",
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
            );
            if let Some((hash, image)) = &self.preview
                && item["blob"]["sha256"] == *hash
            {
                body = body.child(
                    img(image.clone())
                        .w_full()
                        .h(px(360.))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );
            }
        }
        body
    }
    fn zots_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let paused = data["settings"]["paused"] == true;
        body = body.child(heading("Automations")).child(task(
            "pause",
            if paused {
                "Resume scheduler"
            } else {
                "Pause scheduler"
            },
            A::Schedule(paused),
            cx,
        ));
        body = body
            .child(format!(
                "Model · {}. New daily tasks start disabled, without tools.",
                self.model
            ))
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
        for (key, title) in [
            ("agents", "Zots"),
            ("goals", "Goals"),
            ("jobs", "Scheduled jobs"),
        ] {
            body = body.child(heading(title));
            for (i, item) in entries(&data[key]).iter().enumerate() {
                body = body.child(format!(
                    "{}    {} {}",
                    item["name"]
                        .as_str()
                        .or(item["title"].as_str())
                        .unwrap_or_default(),
                    text(&item["status"]),
                    text(&item["progress_summary"])
                ));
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
                    body = body.child(actions);
                }
            }
        }
        body
    }
    fn computer_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        body = body.child(heading("Supervised browser"))
            .child(format!("Vision model · {} on {}",self.model,self.host))
            .child("Each suggestion sends the browser screenshot to this model. Review one step at a time.")
            .child(form(&self.fields.browser,"Start session",|v,goal,_|A::StartBrowser(goal,v.model.clone()),cx))
            .child(heading("Computer sessions"));
        for (i, item) in entries(&data["sessions"]).iter().enumerate() {
            let id = text(&item["id"]);
            body = body.child(
                row()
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
            body = body.child("No saved sessions on this host.")
        };
        body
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
                    .child(data["proposal"].to_string());
            }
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
    fn tools_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        body = body
            .child("Enabled tools are available to the model for subsequent chat turns.")
            .child(task("done", "Back to chat", A::Visit(Page::Chat), cx));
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
                row()
                    .gap_3()
                    .child(
                        control(("tool", i), label, enabled, cx).on_click(cx.listener(
                            move |v, _, _, cx| {
                                if !v.options.tools.remove(&name) {
                                    v.options.tools.insert(name.clone());
                                }
                                cx.notify()
                            },
                        )),
                    )
                    .child(div().flex_1().child(text(&t["description"]))),
            );
        }
        body
    }
    fn memories_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        body = body.child(form(
            &self.fields.memory,
            "Remember",
            |_, v, _| A::Memory(v),
            cx,
        ));
        for (i, m) in rows.iter().enumerate() {
            let pinned = m["pinned"] == true;
            body = body.child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(text(&m["text"])))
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
        body = body.child(heading("Offline sources"));
        for s in entries(&data["sources"]) {
            body = body.child(format!("{}   {}", text(&s["id"]), text(&s["title"])))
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
            body = body.child(
                row()
                    .child(div().flex_1().child(format!(
                        "{} · {}",
                        text(&r["label"]),
                        text(&r["version"])
                    )))
                    .child(task(
                        ("runtime", i),
                        if active { "Deactivate" } else { "Activate" },
                        A::Runtime(text(&r["id"]), active),
                        cx,
                    )),
            )
        }
        body
    }
    fn discover_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        body = body.child(form(
            &self.fields.search,
            "Search",
            |_, q, _| A::Search(q),
            cx,
        ));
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
    fn settings_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        body = body.child(heading("Reasoning"));
        let mut line = row().gap_2();
        for (label, value) in [
            ("Model default", None),
            ("On", Some(true)),
            ("Off", Some(false)),
        ] {
            line = line.child(
                control(label, label, self.options.reasoning == value, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.options.reasoning = value;
                        cx.notify()
                    },
                )),
            )
        }
        body = body.child(line).child(heading("Maximum reply tokens"));
        let mut line = row().gap_2();
        for n in [None, Some(512), Some(2048), Some(8192)] {
            line = line.child(
                control(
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
        body = body.child(line).child(heading("Temperature"));
        let mut line = row().gap_2();
        for (i, value) in [None, Some(0.0f32), Some(0.3), Some(0.7), Some(1.)]
            .into_iter()
            .enumerate()
        {
            let label = value
                .map(|x| x.to_string())
                .unwrap_or_else(|| "Default".into());
            line = line.child(
                control(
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
        body = body.child(line).child(heading("Conversations")).child(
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
                    control("delete", "Delete chat…", false, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.confirm_delete = true;
                            cx.notify()
                        },
                    )),
                )
            };
        }
        body = body.child(task("done", "Back to chat", A::Visit(Page::Chat), cx));
        body
    }
}
fn heading_role(role: String) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(role)
}
