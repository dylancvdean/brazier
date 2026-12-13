pub(crate) mod requests;

use crate::*;
use crate::workspace::Action as A;
use crate::panels::{entries, form, transfer_ops};

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    match &view.page {
        Page::Models | Page::Downloads => pane.child(view.models(cx)),
        _ => pane.child(view.workspace_panel(cx, |body| match &view.page {
            Page::Recommendations => view.recommendations_panel(body, cx),
            Page::Build => view.build_panel(body, cx),
            Page::Profile(id) => view.profile_panel(body, id, cx),
            Page::Archives(source) => view.archives_panel(body, source, cx),
            Page::Knowledge => view.knowledge_panel(body, cx),
            Page::Runtimes => view.runtimes_panel(body, cx),
            Page::Discover | Page::Files(_) => view.discover_panel(body, cx),
            _ => unreachable!(),
        })),
    }
}

impl Desktop {
    fn models(&self, cx: &Context<Self>) -> impl IntoElement {
        let downloads = self.page == Page::Downloads;
        let mut panel = column()
            .max_w(px(820.))
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .child(
                row()
                    .justify_between()
                    .child(panel_title(self.page.panel_icon(), self.page.label(), cx))
                    .child(
                        icon_button("refresh", Glyph::RefreshCw, "Refresh").on_click(cx.listener(
                            |v, _, _, cx| {
                                v.start(Job::Refresh);
                                cx.notify()
                            },
                        )),
                    ),
            );
        if !downloads {
            let filter_q = self.manage.model_filter.read(cx).value().to_lowercase();
            let loaded_id = text(&self.residency["model_id"]);
            let total_bytes: u64 = self
                .models
                .iter()
                .filter_map(|m| m["size_bytes"].as_u64().or_else(|| m["bytes"].as_u64()))
                .sum();
            let total_gb = total_bytes as f64 / 1e9;
            let mut filtered: Vec<(usize, &Value)> = self
                .models
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    filter_q.is_empty()
                        || text(&m["id"]).to_lowercase().contains(&filter_q)
                        || model_name(&text(&m["id"]))
                            .to_lowercase()
                            .contains(&filter_q)
                })
                .collect();
            match self.manage.model_sort {
                manage_extras::ModelSort::Name => filtered.sort_by(|(_, a), (_, b)| {
                    model_name(&text(&a["id"]))
                        .to_lowercase()
                        .cmp(&model_name(&text(&b["id"])).to_lowercase())
                }),
                manage_extras::ModelSort::Largest => filtered.sort_by(|(_, a), (_, b)| {
                    let sa = a["size_bytes"]
                        .as_u64()
                        .or_else(|| a["bytes"].as_u64())
                        .unwrap_or(0);
                    let sb = b["size_bytes"]
                        .as_u64()
                        .or_else(|| b["bytes"].as_u64())
                        .unwrap_or(0);
                    sb.cmp(&sa)
                }),
                manage_extras::ModelSort::Smallest => filtered.sort_by(|(_, a), (_, b)| {
                    let sa = a["size_bytes"]
                        .as_u64()
                        .or_else(|| a["bytes"].as_u64())
                        .unwrap_or(0);
                    let sb = b["size_bytes"]
                        .as_u64()
                        .or_else(|| b["bytes"].as_u64())
                        .unwrap_or(0);
                    sa.cmp(&sb)
                }),
            }
            let mut library = section_card(cx)
                .child(
                    row()
                        .gap_2()
                        .child(
                            column()
                                .flex_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("Installed models ({})", self.models.len())),
                                )
                                .when(total_bytes > 0, |d| {
                                    d.child(caption(format!("{total_gb:.1} GB on disk"), cx))
                                }),
                        )
                        .when(!self.model.is_empty(), |d| {
                            d.child(task(
                                "load",
                                "Load selected",
                                Command::Load(self.model.clone()),
                                cx,
                            ))
                        })
                        .child(task("unload", "Unload", Command::Unload, cx)),
                )
                .child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.manage.model_filter).small()),
                        )
                        .child(
                            control(
                                "sort-name",
                                "Name",
                                self.manage.model_sort == manage_extras::ModelSort::Name,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.model_sort = manage_extras::ModelSort::Name;
                                cx.notify();
                            })),
                        )
                        .child(
                            control(
                                "sort-largest",
                                "Largest",
                                self.manage.model_sort == manage_extras::ModelSort::Largest,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.model_sort = manage_extras::ModelSort::Largest;
                                cx.notify();
                            })),
                        )
                        .child(
                            control(
                                "sort-smallest",
                                "Smallest",
                                self.manage.model_sort == manage_extras::ModelSort::Smallest,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.model_sort = manage_extras::ModelSort::Smallest;
                                cx.notify();
                            })),
                        ),
                );
            if let Some(err) = &self.manage.error {
                library = library.child(notice(err, cx));
            }
            if self.models.is_empty() {
                library = library
                    .child("No installed models. Discover a model or connect to a host.")
                    .child(task(
                        "discover",
                        "Discover models",
                        Command::Visit(Page::Discover),
                        cx,
                    ));
            }
            for (i, m) in filtered {
                let id = text(&m["id"]);
                let active = id == self.model;
                let is_loaded = !loaded_id.is_empty() && loaded_id == id;
                let name = model_name(&id);
                let size_bytes = m["size_bytes"].as_u64().or_else(|| m["bytes"].as_u64());
                let sub = match size_bytes {
                    Some(b) if b > 0 => format!("{} · {:.1} GB", id, b as f64 / 1e9),
                    _ => id.clone(),
                };
                let label = column()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if active {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().foreground
                                    })
                                    .child(name),
                            )
                            .when(is_loaded, |r| {
                                r.child(
                                    caption("Loaded", cx)
                                        .rounded(px(4.))
                                        .bg(rgb(0x4ade80).opacity(0.18))
                                        .text_color(rgb(0x4ade80))
                                        .px_2()
                                        .py(px(1.)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .text_size(px(11.))
                            .child(sub),
                    );
                let mut line = row()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Icon::new(if active {
                            Glyph::CircleCheck
                        } else {
                            Glyph::Box
                        })
                        .small()
                        .text_color(if active {
                            cx.theme().primary
                        } else {
                            cx.theme().muted_foreground
                        }),
                    );
                let click_id = id.clone();
                line = if chat_model(m) {
                    line.child(
                        Button::new(("model", i))
                            .ghost()
                            .cursor_pointer()
                            .px_1()
                            .h(px(42.))
                            .flex_1()
                            .min_w_0()
                            .accessibility_label(id.clone())
                            .tooltip(id.clone())
                            .child(label)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if !v.busy {
                                    v.model = click_id.clone();
                                    v.remember();
                                    v.page = Page::Chat;
                                    cx.notify()
                                }
                            })),
                    )
                } else {
                    line.child(label)
                };
                let deleting = self.manage.deleting_model.as_deref() == Some(id.as_str());
                let del_id = id.clone();
                let del_btn = if deleting {
                    control(("confirm-del-model", i), "Confirm delete", true, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.delete_model_from_disk(del_id.clone(), cx);
                        }),
                    )
                } else {
                    icon_button(("del-model", i), Glyph::Trash, "Delete model from disk")
                        .ghost()
                        .size(px(26.))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.manage.deleting_model = Some(del_id.clone());
                            cx.notify();
                        }))
                };
                library = library.child(
                    line.child(task(
                        ("configure", i),
                        "Configure",
                        Command::Visit(Page::Profile(id)),
                        cx,
                    ))
                    .child(del_btn),
                );
            }
            panel = panel.child(library).child(self.adapters_card(cx));
        } else {
            panel = panel.child(self.download_content(cx));
        }
        column()
            .id(self.page.label())
            .items_center()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_6()
            .child(panel)
    }

    pub(crate) fn download_content(&self, cx: &Context<Self>) -> Div {
        let mut queue = section_card(cx).child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Download Queue"),
        );
        if self.downloads.is_empty() {
            queue = queue.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("No downloads"),
            );
        }
        for (i, job) in self.downloads.iter().enumerate() {
            let dl_bytes = job["bytes_downloaded"].as_u64().unwrap_or_default();
            let total_bytes = job["total_bytes"]
                .as_u64()
                .or_else(|| job["bytes_total"].as_u64())
                .unwrap_or_default();
            let mb = dl_bytes / 1_000_000;
            let total_mb = total_bytes / 1_000_000;
            let frac = if total_bytes > 0 {
                (dl_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let status_str = text(&job["status"]);
            let completed = status_str == "completed";
            let model_id = text(&job["model_id"]);
            let detail = job["error"]
                .as_str()
                .or(job["message"].as_str())
                .unwrap_or_default();
            let progress_text = if total_bytes > 0 {
                format!(
                    "{status_str} · {mb} / {total_mb} MB ({:.0}%)  {detail}",
                    frac * 100.0
                )
            } else {
                format!("{status_str} · {mb} MB  {detail}")
            };
            queue = queue.child(
                column()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_2()
                            .child(
                                column()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div().truncate().child(text(
                                            job.get("label")
                                                .filter(|v| v.is_string())
                                                .unwrap_or(&job["filename"]),
                                        )),
                                    )
                                    .child(caption(progress_text, cx)),
                            )
                            .when(completed && !model_id.is_empty(), |r| {
                                let use_id = model_id.clone();
                                r.child(control(("use-dl", i), "Use model", true, cx).on_click(
                                    cx.listener(move |v, _, _, cx| {
                                        v.model = use_id.clone();
                                        v.remember();
                                        v.picker = None;
                                        v.page = Page::Chat;
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(self.transfer(i, job, cx)),
                    )
                    .when(total_bytes > 0 && !completed, |d| {
                        d.child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(cx.theme().secondary)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(cx.theme().primary),
                                ),
                        )
                    }),
            );
        }
        column()
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .child(queue)
            .child(
                section_card(cx)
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
                                    let error =
                                        "Enter an owner/repo and a .gguf filename.".to_owned();
                                    if view.picker == Some(Picker::Downloads) {
                                        view.download_error = Some(error);
                                    } else {
                                        view.status = error;
                                    }
                                }
                                cx.notify()
                            }),
                        )),
                    ),
            )
    }

    pub(crate) fn transfer(&self, i: usize, job: &Value, cx: &Context<Self>) -> Div {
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
}
