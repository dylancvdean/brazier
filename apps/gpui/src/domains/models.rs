pub(crate) mod downloads;
mod knowledge;
pub(crate) mod library;
pub(crate) mod pirate;
mod quant;
pub(crate) mod requests;
pub(crate) mod sdcpp;
pub(crate) mod vllm;

use crate::ember::space;
use crate::panels::{entries, form, transfer_ops};
use crate::workspace::Action as A;
use crate::*;
use serde_json::json;

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    match &view.page {
        Page::Models | Page::Downloads => pane.child(view.models(cx)),
        _ => pane.child(view.workspace_panel(cx, |body| match &view.page {
            Page::Recommendations => view.recommendations_panel(body, cx),
            Page::Build => view.build_panel(body, cx),
            Page::Profile(id) => view.profile_panel(
                body.when_some(view.projectors_card(id, cx), |body, card| body.child(card)),
                id,
                cx,
            ),
            Page::Archives(source) => view.archives_panel(body, source, cx),
            Page::Knowledge => view.knowledge_panel(body, cx),
            Page::Runtimes => view.runtimes_panel(body, cx),
            Page::Discover | Page::Files(_) => view.discover_panel(body, cx),
            _ => unreachable!(),
        })),
    }
}

impl Desktop {
    pub(crate) fn refresh_model_files(&self, page: &Page) -> Option<Command> {
        requests::refresh_model_files(&self.page, page, &self.panel)
    }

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
                        icon_button("refresh", Glyph::RefreshCw, "Refresh")
                            .disabled(self.busy)
                            .on_click(cx.listener(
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
            let total_bytes: u64 = self.models.iter().map(model_disk_bytes).sum();
            let total_gb = total_bytes as f64 / 1e9;
            let mut filtered: Vec<(usize, &Value)> = self
                .models
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    if filter_q.is_empty() {
                        return true;
                    }
                    let haystack = [
                        text(&m["id"]),
                        model_name(&text(&m["id"])),
                        text(&m["engine"]),
                        text(&m["repo_id"]),
                        text(&m["library_label"]),
                        entries(&m["projectors"])
                            .iter()
                            .map(|projector| text(&projector["name"]))
                            .collect::<Vec<_>>()
                            .join(" "),
                    ]
                    .join(" ")
                    .to_lowercase();
                    haystack.contains(&filter_q)
                })
                .collect();
            match self.manage.model_sort {
                manage_extras::ModelSort::Name => filtered.sort_by(|(_, a), (_, b)| {
                    model_name(&text(&a["id"]))
                        .to_lowercase()
                        .cmp(&model_name(&text(&b["id"])).to_lowercase())
                }),
                manage_extras::ModelSort::Largest => filtered.sort_by(|(_, a), (_, b)| {
                    model_disk_bytes(b).cmp(&model_disk_bytes(a))
                }),
                manage_extras::ModelSort::Smallest => filtered.sort_by(|(_, a), (_, b)| {
                    model_disk_bytes(a).cmp(&model_disk_bytes(b))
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
                                .child(crate::ember::field(&self.manage.model_filter, cx).small()),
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
                library = library.child(crate::ember::empty_state(
                    Glyph::Box,
                    "No installed models",
                    "Download a model or connect to a host with models already installed.",
                    cx,
                ))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(task(
                            "discover",
                            "Download models",
                            Command::Visit(Page::Discover),
                            cx,
                        ))
                        .child(task(
                            "models-recommended",
                            "Recommended models",
                            Command::Visit(Page::Recommendations),
                            cx,
                        ))
                        .child(task(
                            "models-runtimes",
                            "Runtimes",
                            Command::Visit(Page::Runtimes),
                            cx,
                        )),
                );
            }
            for (i, m) in filtered {
                let id = text(&m["id"]);
                let active = id == self.model;
                let is_loaded = !loaded_id.is_empty() && loaded_id == id;
                let name = model_name(&id);
                let size_bytes = model_disk_bytes(m);
                let sub = if size_bytes > 0 {
                    format!("{} · {:.1} GB", id, size_bytes as f64 / 1e9)
                } else {
                    id.clone()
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
                                r.child(crate::ember::badge(
                                    "Loaded",
                                    crate::ember::Tone::Success,
                                    cx,
                                ))
                            })
                            .when(!text(&m["engine"]).is_empty(), |r| {
                                r.child(crate::ember::badge(
                                    text(&m["engine"]),
                                    crate::ember::Tone::Neutral,
                                    cx,
                                ))
                            })
                            .when(configured_count(&self.panel, &id) > 0, |r| {
                                r.child(crate::ember::badge(
                                    format!("Configured · {}", configured_count(&self.panel, &id)),
                                    crate::ember::Tone::Accent,
                                    cx,
                                ))
                            })
                            .when(
                                id.starts_with("whisper") || id.contains("streaming-asr"),
                                |r| r.child(crate::ember::badge(
                                    "ASR",
                                    crate::ember::Tone::Info,
                                    cx,
                                )),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .text_size(px(11.))
                            .child(sub),
                    )
                    .child(
                        row()
                            .gap_1()
                            .flex_wrap()
                            .children(model_capability_badges(m).into_iter().map(|label| {
                                crate::ember::badge(label, crate::ember::Tone::Neutral, cx)
                            })),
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
                        crate::ember::button(("model", i))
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
                                    v.model_is_explicit = true;
                                    v.remember();
                                    v.page = Page::Chat;
                                    cx.notify()
                                }
                            })),
                    )
                } else {
                    let usable = id.starts_with("vllm-omni:")
                        || id.starts_with("fish-mlx:")
                        || id.starts_with("sdcpp-image:")
                        || id.starts_with("sdcpp-video:");
                    let use_id = id.clone();
                    let mut content = line.child(label);
                    if usable {
                        content = content.child(
                            control(("use-model", i), "Use", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.activate_downloaded_model(use_id.clone(), cx);
                                })),
                        );
                    }
                    content
                };
                let deleting = self.manage.deleting_model.as_deref() == Some(id.as_str());
                let del_id = id.clone();
                let copy_id = id.clone();
                let reveal = self.reveal_model_button(&id, i, cx);
                let del_btn = if deleting {
                    row()
                        .gap_1()
                        .child(
                            control(("confirm-del-model", i), "Confirm delete", true, cx).on_click(
                                cx.listener(move |v, _, _, cx| {
                                    v.delete_model_from_disk(del_id.clone(), cx);
                                }),
                            ),
                        )
                        .child(control(("cancel-del-model", i), "Cancel", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.manage.deleting_model = None;
                                cx.notify();
                            }),
                        ))
                } else {
                    row().child(
                        icon_button(("del-model", i), Glyph::Trash, "Delete model from disk")
                            .ghost()
                            .size(px(26.))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.manage.deleting_model = Some(del_id.clone());
                                cx.notify();
                            })),
                    )
                };
                let engine = m["engine"].as_str().unwrap_or_default();
                let compatible: Vec<(usize, &Value)> = entries(&self.panel["runtimes"])
                    .iter()
                    .enumerate()
                    .filter(|(_, runtime)| runtime["engine"] == engine)
                    .collect();
                if !compatible.is_empty() && !engine.is_empty() {
                    let bound = self.panel["bindings"][id.as_str()]
                        .as_str()
                        .unwrap_or_default();
                    let mut runtime_row = row().gap_1().flex_wrap().child(caption("Runtime", cx));
                    runtime_row = runtime_row.child(
                        control(
                            ("model-binding-default", i),
                            "Default",
                            bound.is_empty(),
                            cx,
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener({
                            let id = id.clone();
                            move |v, _, _, cx| {
                                v.start(Job::Work(Command::ModelManage(
                                    requests::Edit::SetBinding(id.clone(), None),
                                )));
                                cx.notify();
                            }
                        })),
                    );
                    for (j, (_, runtime)) in compatible.iter().enumerate() {
                        let runtime_id = text(&runtime["id"]);
                        let label = if runtime["label"].as_str().is_some_and(|s| !s.is_empty()) {
                            text(&runtime["label"])
                        } else {
                            runtime_id.clone()
                        };
                        runtime_row = runtime_row.child(
                            control(
                                ("model-binding", i * 64 + j),
                                label,
                                bound == runtime_id.as_str(),
                                cx,
                            )
                                .disabled(self.busy)
                                .on_click(cx.listener({
                                    let id = id.clone();
                                    let runtime_id = runtime_id.clone();
                                    move |v, _, _, cx| {
                                        v.start(Job::Work(Command::ModelManage(
                                            requests::Edit::SetBinding(
                                                id.clone(),
                                                Some(runtime_id.clone()),
                                            ),
                                        )));
                                        cx.notify();
                                    }
                                })),
                        );
                    }
                    line = line.child(runtime_row);
                }
                let copy_key = format!("copy-model-{i}");
                let copied = self.copy_feedback_is_copied(&copy_key);
                library = library.child(
                    line.child(crate::ember::copy_button(
                        ("copy-model", i),
                        copy_key,
                        "Copy ID",
                        copy_id.clone(),
                        copied,
                        cx,
                    ))
                    .child(task(
                        ("configure", i),
                        "Configure",
                        Command::Visit(Page::Profile(id)),
                        cx,
                    ))
                    .when_some(reveal, |line, button| line.child(button))
                    .when(m["read_only"] != true, |line| line.child(del_btn)),
                );
            }
            panel = panel
                .child(library)
                .child(self.library_paths_card(cx))
                .child(self.adapters_card(cx));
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

    fn activate_downloaded_model(&mut self, model_id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.picker = None;
        if model_id.starts_with("vllm-omni:") || model_id.starts_with("fish-mlx:") {
            self.voice_model = model_id;
            if Page::Voice.available_in_build() {
                if self.page == Page::Voice {
                    self.start(Job::Work(Command::Visit(Page::Voice)));
                } else {
                    self.navigate(Page::Voice);
                }
            }
        } else if model_id.starts_with("sdcpp-image:") || model_id.starts_with("sdcpp-video:") {
            let is_video = model_id.starts_with("sdcpp-video:");
            self.generation.switch_modality(is_video);
            self.generation.select_model(model_id);
            if self.page == Page::Generate {
                self.start(Job::Work(Command::Visit(Page::Generate)));
            } else {
                self.navigate(Page::Generate);
            }
        } else {
            self.navigate(Page::Chat);
            self.start(Job::Work(Command::Load(model_id)));
        }
        cx.notify();
    }

    fn is_downloaded_model_in_use(&self, model_id: &str) -> bool {
        self.model == model_id
            || self.voice_model == model_id
            || self.generation.selected_model() == model_id
    }

    fn download_job_row(
        &self,
        id_prefix: &'static str,
        i: usize,
        job: &Value,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let status = job["status"].as_str().unwrap_or_default();
        let failed = status == "failed";
        let paused = status == "paused";
        let completed = status == "completed";
        let open = downloads::is_open_job(job);
        let active = downloads::is_active_job(job);
        let pct = downloads::job_percent(job);
        let rate = job["id"]
            .as_str()
            .and_then(|id| self.download_tracker.rate(id));
        let detail = downloads::job_detail(job, rate);
        let title = downloads::job_title(job);
        let resolved_model = downloads::resolve_completed_job_model(job, &self.models);
        let show_bar = open && (pct.is_some() || active);
        let bar_frac = match pct {
            Some(p) => (p / 100.0).clamp(0.0, 1.0),
            None if active => 0.12,
            None => 0.0,
        };
        let bar_fill = if paused {
            cx.theme().muted_foreground.opacity(0.45)
        } else {
            cx.theme().primary
        };
        let detail_color = if failed {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };

        let mut controls = row().gap_1().items_center().flex_shrink_0();
        if let Some(model_id) = resolved_model {
            if self.is_downloaded_model_in_use(&model_id) {
                controls = controls.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(radius::CONTROL))
                        .bg(cx.theme().accent)
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child("In use"),
                );
            } else {
                let use_id = model_id;
                let label = if compact { "Use" } else { "Use model" };
                controls = controls.child(
                    control((id_prefix, i * 16 + 15), label, true, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.activate_downloaded_model(use_id.clone(), cx);
                        })),
                );
            }
        }
        controls = controls.child(self.transfer_controls(id_prefix, i, job, cx));

        column()
            .gap_1()
            .when(compact, |d| d.px_3().py_2())
            .when(!compact, |d| d.pt_2())
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(px(if compact { 12. } else { 13. }))
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .when_some(pct.filter(|_| !completed), |r, p| {
                        r.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{p:.0}%")),
                        )
                    })
                    .when(completed, |r| {
                        r.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(cx.theme().primary)
                                .child("Done"),
                        )
                    }),
            )
            .when(show_bar, |d| {
                d.child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .h_full()
                                .w(relative(bar_frac))
                                .rounded_full()
                                .bg(bar_fill),
                        ),
                )
            })
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(detail_color)
                            .child(detail),
                    )
                    .child(controls),
            )
    }

    pub(crate) fn download_tray(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        if self.picker == Some(Picker::Downloads) || self.page == Page::Downloads {
            return None;
        }
        let visible = self
            .download_tracker
            .visible_tray_jobs(&self.downloads, std::time::Instant::now());
        if visible.is_empty() {
            return None;
        }
        let running = visible.iter().filter(|j| downloads::is_active_job(j)).count();
        let queued = visible
            .iter()
            .filter(|j| {
                matches!(
                    j["status"].as_str(),
                    Some("pending" | "queued" | "paused")
                )
            })
            .count();
        let summary = match (running, queued) {
            (r, q) if r > 0 && q > 0 => format!("{r} running · {q} queued"),
            (r, 0) if r > 0 => format!("{r} running"),
            (0, q) if q > 0 => format!("{q} queued"),
            _ => "Finished".to_owned(),
        };
        let collapsed = self.download_tracker.tray_collapsed;
        let mut tray = column()
            .id("download-tray")
            .absolute()
            .bottom(px(16.))
            .right(px(16.))
            .w(px(348.))
            .max_w(relative(0.92))
            .rounded(px(radius::CARD))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .occlude()
            .child(
                row()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        crate::ember::button("download-tray-toggle")
                            .ghost()
                            .h(px(crate::ember::size::CONTROL_HEIGHT))
                            .px_0()
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .accessibility_label(format!(
                                "{} downloads, {summary}",
                                if collapsed { "Expand" } else { "Collapse" }
                            ))
                            .tooltip(if collapsed {
                                "Expand downloads"
                            } else {
                                "Collapse downloads"
                            })
                            .child(
                                Icon::new(Glyph::Download)
                                    .with_size(px(14.))
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Downloads"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(cx.theme().secondary)
                                    .text_size(px(11.))
                                    .text_color(if running > 0 {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(summary),
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.download_tracker.tray_collapsed =
                                    !v.download_tracker.tray_collapsed;
                                cx.notify();
                            })),
                    )
                    .child(
                        control("download-tray-open", "Open", false, cx)
                            .on_click(cx.listener(|v, _, w, cx| v.open_downloads(w, cx))),
                    ),
            );
        if !collapsed {
            let mut list = column()
                .id("download-tray-list")
                .max_h(px(280.))
                .overflow_y_scroll();
            for (i, job) in visible.iter().enumerate() {
                list = list.child(self.download_job_row("tray-dl", i, job, true, cx));
            }
            tray = tray.child(list);
            if let Some(err) = self.download_error.as_ref() {
                tray = tray.child(div().px_3().pb_2().child(notice(err, cx)));
            }
        }
        Some(tray)
    }

    pub(crate) fn download_content(&self, cx: &Context<Self>) -> Div {
        let running = self
            .downloads
            .iter()
            .filter(|j| downloads::is_active_job(j))
            .count();
        let queued = self
            .downloads
            .iter()
            .filter(|j| {
                matches!(
                    j["status"].as_str(),
                    Some("pending" | "queued" | "paused")
                )
            })
            .count();
        let has_finished = self.downloads.iter().any(|job| {
            matches!(
                job["status"].as_str(),
                Some("completed" | "cancelled" | "canceled" | "failed")
            )
        });
        let queue_summary = match (running, queued) {
            (r, q) if r > 0 && q > 0 => Some(format!("{r} running · {q} queued")),
            (r, 0) if r > 0 => Some(format!("{r} running")),
            (0, q) if q > 0 => Some(format!("{q} queued")),
            _ => None,
        };
        let mut queue = section_card(cx).child(
            row()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Download Queue"),
                        )
                        .when_some(queue_summary, |r, text| {
                            r.child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(cx.theme().secondary)
                                    .text_size(px(11.))
                                    .text_color(cx.theme().primary)
                                    .child(text),
                            )
                        }),
                )
                .when(has_finished, |r| {
                    r.child(
                        task(
                            "clear-finished-downloads",
                            "Clear Finished",
                            A::ModelManage(requests::Edit::ClearFinished),
                            cx,
                        )
                        .disabled(self.busy),
                    )
                }),
        );
        if self.downloads.is_empty() {
            queue = queue.child(crate::ember::empty_state(
                Glyph::Download,
                "No downloads yet",
                "Queued model downloads, runtime installs, and recommendation setups will appear here.",
                cx,
            ));
        }
        for (i, job) in self.downloads.iter().enumerate() {
            queue = queue.child(self.download_job_row("modal-dl", i, job, false, cx));
        }
        column()
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .when_some(self.download_error.as_ref(), |column, error| {
                column.child(notice(error, cx))
            })
            .child(queue)
            .child(
                section_card(cx)
                    .child(heading("Download from Hugging Face"))
                    .child(crate::ember::field_label("Repository", cx))
                    .child(
                        crate::ember::field(&self.repo, cx)
                            .aria_label("Hugging Face repository owner/name"),
                    )
                    .child(crate::ember::field_label("Filename", cx))
                    .child(
                        crate::ember::field(&self.file, cx)
                            .aria_label("Model filename ending in .gguf"),
                    )
                    .child(
                        row().child(control("download", "Queue download", true, cx)
                            .disabled(self.busy)
                            .on_click(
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
            .child(self.recipe_downloads_card(cx))
    }

    fn transfer_controls(
        &self,
        id_prefix: &'static str,
        i: usize,
        job: &Value,
        cx: &Context<Self>,
    ) -> Div {
        if downloads::is_runtime_build(job) && downloads::is_open_job(job) {
            return row().child(task(
                (id_prefix, i * 16 + 14),
                "Cancel build",
                A::CancelBuild(text(&job["id"])),
                cx,
            ));
        }
        let status = job["status"].as_str().unwrap_or_default();
        let ops = transfer_ops(job);
        let mut line = row().gap_1();
        for (j, op) in ops.iter().enumerate() {
            line = line.child(
                task(
                    (id_prefix, i * 16 + j),
                    downloads::action_label(op, status),
                    A::Transfer(text(&job["id"]), (*op).to_owned()),
                    cx,
                )
                .disabled(self.busy),
            )
        }
        line
    }

    fn recommendations_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        body = body
            .child(heading("Set up your workspace"))
            .child(caption(
                format!("Selected host · {}", self.host_name()),
                cx,
            ))
            .child(hint(
                "Choose a model below, then select it in Models & downloads. Use Runtimes to install the matching engine.",
                cx,
            ))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(task(
                        "models-back",
                        "Model library",
                        A::Visit(Page::Models),
                        cx,
                    ))
                    .child(task("runtime", "Runtimes", A::Visit(Page::Runtimes), cx)),
            );
        let suppressed = data["state"]["suppressed"] == true;
        body = body.child(
            crate::ember::toggle("recommended-suppress")
                .label("Don't tell me when a recommendation changes")
                .checked(suppressed)
                .disabled(self.busy)
                .on_change(cx.listener(|v, on, _, cx| {
                    v.start(Job::Work(A::ModelManage(
                        requests::Edit::SuppressRecommendations(*on),
                    )));
                    cx.notify();
                })),
        );
        let any_gated = ["text", "agent", "computer_use", "image", "video"]
            .into_iter()
            .any(|key| data["categories"][key]["gated"] == true)
            || data["voice"]["gated"] == true;
        if any_gated {
            body = body.child(self.hf_token_card(cx));
        }
        if let Some(reason) = data["reason"].as_str().filter(|reason| !reason.is_empty()) {
            body = body.child(crate::ember::notice_kind(
                reason.to_owned(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
            return body;
        }
        let setups = entries(&data["setups"]);
        let installed = &data["state"]["installed"];
        for (category_index, (key, title)) in [
            ("text", "Chat"),
            ("agent", "Agent"),
            ("computer_use", "Computer use"),
            ("image", "Images"),
            ("video", "Video"),
        ]
        .into_iter()
        .enumerate()
        {
            let entry = &data["categories"][key];
            if !entry.is_object() {
                continue;
            }
            let installed_entry = installed[key]["recommendation_id"] == entry["id"];
            let setup = setups.iter().find(|setup| {
                setup["recommendation_id"] == entry["id"]
                    && entries(&setup["categories"]).iter().any(|c| c == key)
                    && matches!(
                        setup["status"].as_str(),
                        Some("pending" | "running" | "paused")
                    )
            });
            let setup_status = setup.map(|setup| text(&setup["status"]));
            let gated_blocked =
                entry["gated"] == true && self.manage.hf_token_source == "none";
            let mut card_div = card(cx, radius::CARD)
                .p(px(18.))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(crate::ember::section_label(title, cx))
                        .when(entry["gated"] == true, |r| {
                            r.child(crate::ember::badge(
                                "Gated",
                                crate::ember::Tone::Warning,
                                cx,
                            ))
                        })
                        .when(entry["tight"] == true, |r| {
                            r.child(crate::ember::badge(
                                "Tight fit",
                                crate::ember::Tone::Warning,
                                cx,
                            ))
                        })
                        .when(installed_entry, |r| {
                            r.child(crate::ember::badge(
                                "Installed",
                                crate::ember::Tone::Success,
                                cx,
                            ))
                        })
                        .when(setup.is_some(), |r| {
                            r.child(crate::ember::badge(
                                format!(
                                    "Setup {}",
                                    setup_status.clone().unwrap_or_default()
                                ),
                                crate::ember::Tone::Info,
                                cx,
                            ))
                        }),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(14.))
                        .child(text(&entry["label"])),
                )
                .child(hint(text(&entry["summary"]), cx));
            let mut meta = Vec::new();
            if let Some(quant) = entry["quant"].as_str().filter(|q| !q.is_empty()) {
                meta.push(quant.to_owned());
            }
            if let Some(bytes) = entry["bytes"].as_u64().filter(|b| *b > 0) {
                meta.push(format!("{:.1} GB", bytes as f64 / 1e9));
            }
            if let Some(repo) = entry["repo_id"].as_str().filter(|r| !r.is_empty()) {
                meta.push(repo.to_owned());
            }
            if !meta.is_empty() {
                card_div = card_div.child(caption(meta.join(" · "), cx));
            }
            if let Some(substituted) = entry["substituted"].as_str() {
                card_div = card_div.child(caption(substituted.to_owned(), cx));
            }
            if let Some(problem) = entry["unresolved"].as_str() {
                card_div = card_div.child(crate::ember::notice_kind(
                    problem.to_owned(),
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
            }
            for field in ["unresolved_companions", "unresolved_drafts"] {
                if let Some(warning) = entry[field].as_str() {
                    card_div = card_div.child(crate::ember::notice_kind(
                        warning.to_owned(),
                        crate::ember::NoticeKind::Warning,
                        cx,
                    ));
                }
            }
            if entry["gated"] == true {
                card_div = card_div.child(hint(
                    "Gated on Hugging Face. Accept its terms there and save a token above before installing.",
                    cx,
                ));
            }
            if key == "computer_use"
                && let Some(context_tokens) = entry["context_tokens"].as_u64()
            {
                card_div = card_div.child(caption(
                    format!(
                        "Uses {}K tokens of context by default so long screenshot sessions fit.",
                        context_tokens / 1024
                    ),
                    cx,
                ));
            }
            if let Some(label) = entry["runtime_build"]["label"].as_str() {
                card_div = card_div.child(caption(
                    format!("Builds {label} automatically."),
                    cx,
                ));
            }
            if entry["tight"] == true {
                card_div = card_div.child(hint(
                    if entry["moe"] == true {
                        "This model is larger than your memory. It's a mixture-of-experts model, so it can still run by streaming experts from the SSD, more slowly."
                    } else {
                        "This model may exceed your available memory."
                    },
                    cx,
                ));
            }
            let companion_files = entries(&entry["companion_files"]);
            let draft_files = entries(&entry["draft_files"]);
            let companions_enabled = key == "computer_use"
                || !self.manage.recommended_skip_companions.contains(key);
            let drafts_enabled = !self.manage.recommended_skip_drafts.contains(key);
            if !companion_files.is_empty() && key != "computer_use" {
                let category = key.to_owned();
                card_div = card_div.child(
                    crate::ember::toggle(("recommended-image-input", category_index))
                        .label("Image input")
                        .checked(companions_enabled)
                        .disabled(self.busy)
                        .on_change(cx.listener(move |view, on, _, cx| {
                            if *on {
                                view.manage
                                    .recommended_skip_companions
                                    .remove(&category);
                            } else {
                                view.manage
                                    .recommended_skip_companions
                                    .insert(category.clone());
                            }
                            cx.notify();
                        })),
                );
            }
            if !draft_files.is_empty() {
                let category = key.to_owned();
                card_div = card_div.child(
                    crate::ember::toggle(("recommended-faster-decoding", category_index))
                        .label("Faster decoding")
                        .checked(drafts_enabled)
                        .disabled(self.busy)
                        .on_change(cx.listener(move |view, on, _, cx| {
                            if *on {
                                view.manage.recommended_skip_drafts.remove(&category);
                            } else {
                                view.manage.recommended_skip_drafts.insert(category.clone());
                            }
                            cx.notify();
                        })),
                );
            }
            if !entries(&entry["files"]).is_empty() {
                let gb = entry["bytes"].as_u64().unwrap_or_default() as f64 / 1e9;
                let mut included = Vec::new();
                if !companion_files.is_empty() && companions_enabled {
                    included.push("Image input".to_owned());
                }
                if !draft_files.is_empty() && drafts_enabled {
                    included.push("Faster decoding".to_owned());
                }
                if entry["runtime_build"].is_object() {
                    included.push(
                        entry["runtime_build"]["label"]
                            .as_str()
                            .map(|label| format!("Build {label}"))
                            .unwrap_or_else(|| "Runtime build".to_owned()),
                    );
                }
                let included = if included.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", included.join(" · "))
                };
                let mut recommended_entry = entry.clone();
                if key != "computer_use" && !companions_enabled {
                    recommended_entry["companion_files"] = json!([]);
                }
                if !drafts_enabled {
                    recommended_entry["draft_files"] = json!([]);
                }
                let label = if installed_entry {
                    "Installed".to_owned()
                } else if let Some(status) = setup_status.as_deref() {
                    format!(
                        "{}…",
                        match status {
                            "paused" => "Setup paused",
                            "pending" => "Setup queued",
                            _ => "Setting up",
                        }
                    )
                } else {
                    format!("Set up {} · {gb:.1} GB{included}", text(&entry["quant"]))
                };
                card_div = card_div.child(
                    task(
                        key,
                        label,
                        A::Recommended(key, recommended_entry),
                        cx,
                    )
                    .primary()
                    .disabled(
                        installed_entry
                            || setup.is_some()
                            || gated_blocked
                            || self.busy
                            || entry["unresolved"].is_string(),
                    ),
                );
                if gated_blocked {
                    card_div = card_div.child(caption(
                        "Save a Hugging Face token above to install this gated model.",
                        cx,
                    ));
                }
            }
            let mut bundle_buttons = row().gap_2().flex_wrap();
            for (i, part) in entries(&entry["parts"])
                .iter()
                .chain(std::iter::once(entry))
                .enumerate()
            {
                if let Some(id) = part["bundle_id"].as_str() {
                    bundle_buttons = bundle_buttons.child(
                        task(
                            (key, i),
                            format!("Queue {id}"),
                            A::Bundle(id.into()),
                            cx,
                        )
                        .disabled(self.busy || installed_entry),
                    );
                }
            }
            card_div = card_div.child(bundle_buttons);
            body = body.child(card_div);
        }
        if let Some(options) = data["agent_options"].as_array().filter(|o| !o.is_empty()) {
            body = body.child(heading("Other agent options"));
            for (i, option) in options.iter().enumerate() {
                if !option.is_object() {
                    continue;
                }
                let mut card_div = card(cx, radius::CARD)
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(crate::ember::section_label("Agent", cx))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text(&option["label"])),
                    )
                    .child(hint(text(&option["summary"]), cx));
                if let Some(id) = option["id"].as_str() {
                    let installed_option =
                        installed["agent"]["recommendation_id"] == option["id"];
                    card_div = card_div.child(
                        task(
                            ("agent-option", i),
                            if installed_option {
                                "Installed".to_owned()
                            } else {
                                format!("Set up {}", text(&option["label"]))
                            },
                            A::Recommended("agent", option.clone()),
                            cx,
                        )
                        .disabled(installed_option || self.busy),
                    );
                    let _ = id;
                }
                body = body.child(card_div);
            }
        }
        #[cfg(voice_enabled)]
        if data["voice"].is_object() {
            let mut voice_stacks: Vec<&Value> = vec![&data["voice"]];
            for alt in entries(&data["voice"]["alternatives"]) {
                if alt.is_object() {
                    voice_stacks.push(alt);
                }
            }
            let has_any = voice_stacks
                .iter()
                .any(|stack| !entries(&stack["models"]).is_empty() || stack["license"].is_object());
            if has_any {
                body = body.child(heading("Voice"));
                for (stack_idx, stack) in voice_stacks.into_iter().enumerate() {
                    body = body.child(self.voice_recommendation_block(stack_idx, stack, cx));
                }
            }
        }
        body
    }

    #[cfg(voice_enabled)]
    fn voice_recommendation_block(
        &self,
        stack_idx: usize,
        stack: &Value,
        cx: &Context<Self>,
    ) -> Div {
        let voice_models = entries(&stack["models"]);
        let voice_license = &stack["license"];
        let voice_license_needed =
            voice_license["requires_acceptance"] == true && voice_license["accepted"] != true;
        let is_experimental = stack["experimental"] == true;
        let stack_label = text(&stack["label"]);

        let mut block = column().gap(px(space::SM));
        if stack_idx > 0 {
            block = block.pt_3().border_t_1().border_color(cx.theme().border);
        }
        if !stack_label.is_empty() || is_experimental {
            let mut title_row = row().gap_2().items_center();
            if !stack_label.is_empty() {
                title_row = title_row.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(stack_label),
                );
            }
            if is_experimental {
                title_row = title_row.child(
                    caption("Experimental", cx)
                        .rounded(px(4.))
                        .bg(cx.theme().accent)
                        .text_color(cx.theme().primary)
                        .px_2()
                        .py(px(1.)),
                );
            }
            block = block.child(title_row);
        }
        if let Some(summary) = stack["summary"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            block = block.child(summary.to_owned());
        }
        if voice_license.is_object() {
            let mut lic = column()
                .gap(px(space::XS))
                .child(caption(text(&voice_license["name"]), cx))
                .child(caption(text(&voice_license["summary"]), cx));
            for url in entries(&voice_license["urls"]) {
                let href = text(url);
                if !href.is_empty() {
                    lic = lic.child(caption(href, cx));
                }
            }
            if voice_license_needed {
                let license_id = text(&voice_license["id"]);
                let version = text(&voice_license["version"]);
                lic = lic.child(task(
                    ("voice-license-accept", stack_idx),
                    "Accept License Terms",
                    A::Voice(crate::domains::voice::types::VoiceAction::AcceptLicense {
                        license_id,
                        version,
                    }),
                    cx,
                ));
            } else {
                lic = lic.child(caption("License accepted.", cx));
            }
            block = block.child(lic);
        }
        for (i, entry) in voice_models.iter().enumerate() {
            let kind = text(&entry["kind"]);
            if kind == "vllm-omni" || kind == "fish-mlx" || kind == "streaming-asr" {
                let mut label_row = row().gap_2().items_center().child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(text(&entry["label"])),
                );
                if entry["experimental"] == true && !is_experimental {
                    label_row = label_row.child(
                        caption("Experimental", cx)
                            .rounded(px(4.))
                            .bg(cx.theme().accent)
                            .text_color(cx.theme().primary)
                            .px_2()
                            .py(px(1.)),
                    );
                }
                block = block
                    .child(label_row)
                    .child(caption(text(&entry["summary"]), cx));
                let needs_fish_license =
                    (kind == "vllm-omni" || kind == "fish-mlx") && voice_license_needed;
                if needs_fish_license {
                    block = block.child(caption(
                        "Accept the Fish Audio license terms above before downloading.",
                        cx,
                    ));
                } else {
                    block = block.child(task(
                        ("voice", stack_idx * 32 + i),
                        format!("Queue {}", text(&entry["label"])),
                        A::Snapshot(kind, text(&entry["repo_id"])),
                        cx,
                    ));
                }
            }
        }
        block
    }

    fn knowledge_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        body = body.child(section_card(cx)
            .child(heading("Search installed knowledge"))
            .child(caption("Search indexed documents on this host without sending queries to a web provider.", cx))
            .child(form(
                &self.fields.knowledge,
                "Search offline",
                |_, q, _| A::FindKnowledge(q),
                cx,
            ))
            .when_some(data["text"].as_str().filter(|s| !s.is_empty()), |card, result| card.child(result.to_owned())));
        let mut choices = row().gap(px(ember::space::SM)).flex_wrap();
        for (source, title) in [
            ("wikipedia", "Wikipedia"),
            ("kiwix", "Kiwix Catalogue"),
            ("packs", "Knowledge Packs"),
        ] {
            choices = choices.child(task(source, title, A::Visit(Page::Archives(source)), cx))
        }
        body = body.child(
            section_card(cx)
                .child(heading("Browse archives"))
                .child(caption(
                    "Install an archive to make it available to search and chat tools.",
                    cx,
                ))
                .child(choices),
        );
        let mut installed = section_card(cx)
            .child(heading("Offline sources"))
            .child(caption(
                "Make a folder or file of HTML, Markdown or text files on this host searchable. Nothing is uploaded.",
                cx,
            ))
            .child(
                control(
                    "import-knowledge-dir",
                    if self.manage.knowledge_import_open {
                        "Close Import Form"
                    } else {
                        "Import local document folder…"
                    },
                    self.manage.knowledge_import_open,
                    cx,
                )
                .disabled(self.busy)
                .on_click(cx.listener(|v, _, w, cx| {
                    if v.manage.knowledge_import_open {
                        v.close_knowledge_import(w, cx);
                    } else {
                        v.open_knowledge_import(cx);
                    }
                })),
            );
        if self.manage.knowledge_import_open {
            let name = self.manage.knowledge_name.read(cx).value().trim().to_owned();
            let path = self.manage.knowledge_path.read(cx).value().trim().to_owned();
            let license = self.manage.knowledge_license.read(cx).value().trim().to_owned();
            let ready = !name.is_empty() && !path.is_empty();
            let name_state = self.manage.knowledge_name.clone();
            installed = installed.child(
                card(cx, radius::CARD)
                    .p(px(space::MD))
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(heading("Review local document import"))
                    .child(caption(
                        "Confirm the collection name, folder path and licence terms before importing. The host reads files from the chosen path; content is not uploaded.",
                        cx,
                    ))
                    .child(caption("Collection name", cx))
                    .child(
                        div()
                            .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                                let key = &event.keystroke;
                                if key.key == "enter"
                                    && !key.modifiers.shift
                                    && !key.modifiers.alt
                                    && !name_state.read(cx).is_composing()
                                    && !v.manage.knowledge_importing
                                {
                                    v.submit_knowledge_import(w, cx);
                                }
                            }))
                            .child(
                                crate::ember::field(&self.manage.knowledge_name, cx)
                                    .aria_label("Collection name"),
                            ),
                    )
                    .child(caption("Folder or file path on this host", cx))
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(
                                div().flex_1().min_w(px(200.)).child(
                                    crate::ember::field(&self.manage.knowledge_path, cx)
                                        .aria_label("Folder or file path"),
                                ),
                            )
                            .child(
                                control("choose-knowledge-dir", "Choose…", false, cx)
                                    .disabled(self.busy || self.manage.knowledge_importing)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.choose_knowledge_folder(w, cx);
                                    })),
                            ),
                    )
                    .when(!path.is_empty(), |d| {
                        d.child(
                            crate::ember::middle_ellipsis(
                                "knowledge-import-path",
                                path.clone(),
                                cx,
                            )
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .child(caption("Licence or terms (optional)", cx))
                    .child(
                        crate::ember::field(&self.manage.knowledge_license, cx)
                            .aria_label("Licence or terms"),
                    )
                    .when_some(self.manage.error.as_ref(), |d, error| {
                        d.child(notice(error, cx))
                    })
                    .child(caption(
                        if license.is_empty() {
                            "No licence or terms will be recorded for this collection."
                        } else {
                            "The licence or terms you enter will be shown with search results."
                        },
                        cx,
                    ))
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(
                                control(
                                    "submit-knowledge-import",
                                    if self.manage.knowledge_importing {
                                        "Importing…"
                                    } else {
                                        "Import"
                                    },
                                    true,
                                    cx,
                                )
                                .disabled(
                                    self.busy
                                        || self.manage.knowledge_importing
                                        || !ready,
                                )
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.submit_knowledge_import(w, cx);
                                })),
                            )
                            .child(
                                control("cancel-knowledge-import", "Cancel", false, cx)
                                    .disabled(self.manage.knowledge_importing)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.close_knowledge_import(w, cx);
                                    })),
                            ),
                    ),
            );
        }
        if entries(&data["sources"]).is_empty() {
            installed = installed.child(crate::ember::empty_state(
                Glyph::Library,
                "No sources installed",
                "Install an archive above or import a local folder of documents to start searching offline.",
                cx,
            ));
        }
        for (i, s) in entries(&data["sources"]).iter().enumerate() {
            let sid = text(&s["id"]);
            let skind = s["backend"]
                .as_str()
                .or_else(|| s["kind"].as_str())
                .unwrap_or_default()
                .to_owned();
            let title = text(&s["title"]);
            let status = text(&s["status"]);
            let chunks = s["chunk_count"].as_u64().or_else(|| s["document_count"].as_u64());
            installed = installed.child(
                row()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_between()
                    .gap_2()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(if title.is_empty() { sid.clone() } else { title }),
                                    )
                                    .child(crate::ember::badge(
                                        skind.clone(),
                                        crate::ember::Tone::Neutral,
                                        cx,
                                    ))
                                    .when(!status.is_empty(), |r| {
                                        r.child(crate::ember::badge(
                                            status.clone(),
                                            crate::ember::Tone::from_status(&status),
                                            cx,
                                        ))
                                    }),
                            )
                            .child(caption(
                                format!(
                                    "{sid}{}",
                                    chunks
                                        .map(|n| format!(" · {n} {}",
                                            if skind == "packs" { "documents" } else { "chunks" }))
                                        .unwrap_or_default()
                                ),
                                cx,
                            )),
                    )
                    .child(
                        control(("rm-know", i), "Remove…", false, cx)
                            .danger()
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                let kind = skind.clone();
                                let id = sid.clone();
                                v.pending_confirm = Some(crate::PendingConfirm::RemoveKnowledge {
                                    kind,
                                    id,
                                });
                                v.confirm_focus.open(true, window, cx);
                                cx.notify();
                            })),
                    ),
            );
        }
        body = body.child(installed).child(task(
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
        let mut hardware_parts = vec![format!("{} · {}", text(&hw["os"]), text(&hw["architecture"]))];
        if let Some(cpus) = hw["logical_cpus"].as_u64() {
            hardware_parts.push(format!("{cpus} CPUs"));
        }
        if let Some(memory) = hw["memory_bytes"].as_u64() {
            hardware_parts.push(format!("{:.1} GiB RAM", memory as f64 / 1024_f64.powi(3)));
        }
        if let Some(gpu) = hw["gpu"].as_str().filter(|gpu| !gpu.is_empty()) {
            hardware_parts.push(if let Some(arch) = hw["gpu_arch"].as_str().filter(|a| !a.is_empty()) {
                format!("{gpu} ({arch})")
            } else {
                gpu.to_owned()
            });
        }
        if let Some(target) = hw["recommended_target"].as_str().filter(|t| !t.is_empty()) {
            hardware_parts.push(format!("Recommended target: {target}"));
        }
        body = body
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .children(hardware_parts.into_iter().map(|part| caption(part, cx)))
                    .child(
                        control("check-rt-updates", "Check for updates", false, cx)
                            .disabled(self.manage.loading)
                            .on_click(cx.listener(|v, _, _, cx| v.check_runtime_updates(cx))),
                    )
                    .when(self.manage.loading, |r| r.child(crate::ember::spinner(cx))),
            )
            .child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(task(
                        "build",
                        "Build from source",
                        A::Visit(Page::Build),
                        cx,
                    )),
            );
        let runtime_settings = data["runtime_settings"].clone();
        let selected_target = text(&runtime_settings["target"]);
        let mut target_row = row().gap_1().flex_wrap();
        for (i, target) in entries(&hw["targets"])
            .iter()
            .filter(|target| target["id"] != "auto")
            .enumerate()
        {
            let id = text(&target["id"]);
            let available = target["available"] == true;
            let label = if target["recommended"] == true {
                format!("{} · Recommended", text(&target["name"]))
            } else if available {
                text(&target["name"])
            } else {
                format!("{} · Not detected", text(&target["name"]))
            };
            let original = runtime_settings.clone();
            let patch_id = id.clone();
            target_row = target_row.child(
                control(("runtime-target", i), label, selected_target == id, cx)
                    .disabled(self.busy || !available)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let change = crate::workspace::preferences::Change::Settings(
                            settings::Section::Engine,
                            original.clone(),
                            json!({"target": patch_id.clone()}),
                        );
                        v.start(Job::Work(A::ModelManage(requests::Edit::Settings(
                            Page::Runtimes,
                            change,
                        ))));
                        cx.notify();
                    })),
            );
        }
        body = body.child(
            section_card(cx)
                .child(heading("Acceleration target"))
                .child(target_row),
        );
        for (key, label) in [
            ("llama_release_channel", "llama.cpp release channel"),
            ("whisper_release_channel", "whisper.cpp release channel"),
            ("sdcpp_release_channel", "stable-diffusion.cpp release channel"),
        ] {
            let current = runtime_settings[key].as_str().unwrap_or("stable");
            let original = runtime_settings.clone();
            let mut choices = row().gap_1().flex_wrap().child(div().flex_1().child(label));
            for (i, (value, title)) in [("stable", "Stable"), ("nightly", "Nightly")].into_iter().enumerate() {
                let original = original.clone();
                choices = choices.child(
                    control((key, i), title, current == value, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let change = crate::workspace::preferences::Change::Settings(
                                settings::Section::Engine,
                                original.clone(),
                                json!({key: value}),
                            );
                            v.start(Job::Work(A::ModelManage(requests::Edit::Settings(
                                Page::Runtimes,
                                change,
                            ))));
                            cx.notify();
                        })),
                );
            }
            body = body.child(choices);
        }
        body = body
            .child(
                section_card(cx)
                    .child(heading("Runtime diagnostics"))
                    .child(self.runtime_diagnostics(cx))
                    .child(
                        task(
                            "probe-engines",
                            "Run Diagnostics",
                            A::ModelManage(requests::Edit::ProbeRuntimes),
                            cx,
                        )
                        .disabled(self.busy),
                    ),
            )
            .when_some(self.manage.runtime_updates.as_ref(), |d, msg| {
                d.child(caption(msg.clone(), cx))
            })
            .child(heading("Managed installs"));
        for engine in ["llama.cpp", "whisper.cpp", "stable-diffusion.cpp"] {
            let detected = rows.iter().any(|r| r["engine"] == engine);
            let managed = &data["managed"][engine];
            let targets = entries(&managed["targets"]);
            let update_available = targets
                .iter()
                .any(|target| target["update_available"] == true);
            let any_installed = targets.iter().any(|target| target["installed"] == true);
            let supported = managed["managed_supported"] != false;
            let latest = managed["latest_version"]
                .as_str()
                .filter(|version| !version.is_empty());
            let note = managed["note"].as_str().filter(|note| !note.is_empty());
            let mut card_div = card(cx, 10.)
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(engine.to_owned()),
                        )
                        .when(detected, |r| {
                            r.child(crate::ember::badge(
                                "Detected",
                                crate::ember::Tone::Success,
                                cx,
                            ))
                        })
                        .when(update_available, |r| {
                            r.child(crate::ember::badge(
                                "Update available",
                                crate::ember::Tone::Warning,
                                cx,
                            ))
                        })
                        .child(div().flex_1())
                        .child(
                            task(
                                engine,
                                if update_available {
                                    format!("Update {engine}")
                                } else if any_installed {
                                    format!("Reinstall {engine}")
                                } else {
                                    format!("Install {engine}")
                                },
                                A::Install(engine.into()),
                                cx,
                            )
                            .disabled(self.busy || !supported),
                        ),
                )
                .when_some(latest, |d, version| {
                    d.child(caption(format!("Latest release · {version}"), cx))
                })
                .when(targets.is_empty(), |d| {
                    d.child(caption(
                        if detected { "Detected on this host." } else { "Not installed yet." },
                        cx,
                    ))
                });
            for target in targets {
                let installed = target["installed"] == true;
                let update = target["update_available"] == true;
                let installed_version = text(&target["installed_version"]);
                card_div = card_div.child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(caption(text(&target["target"]), cx))
                        .child(crate::ember::badge(
                            if update {
                                "Update available"
                            } else if installed {
                                "Installed"
                            } else {
                                "Not installed"
                            },
                            if update {
                                crate::ember::Tone::Warning
                            } else if installed {
                                crate::ember::Tone::Success
                            } else {
                                crate::ember::Tone::Neutral
                            },
                            cx,
                        ))
                        .when(!installed_version.is_empty(), |r| {
                            r.child(caption(installed_version, cx))
                        })
                        .when(target["managed_supported"] == false, |r| {
                            r.child(caption("Managed prebuilt unavailable for this target", cx))
                        }),
                );
            }
            if let Some(note) = note {
                card_div = card_div.child(caption(note.to_owned(), cx));
            }
            body = body.child(card_div);
        }
        body = body.child(heading("Detected runtimes"));
        if rows.is_empty() {
            body = body.child(caption("No runtimes detected on this host.", cx));
        }
        for (i, r) in rows.iter().enumerate() {
            let active = r["active"] == true;
            let rid = text(&r["id"]);
            let del_rid = rid.clone();
            body = body.child(
                section_card(cx)
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(
                                column().flex_1().min_w_0().child(text(&r["label"])).child(
                                    caption(
                                        [
                                            r["engine"].as_str(),
                                            r["kind"].as_str(),
                                            r["target"].as_str(),
                                            r["version"].as_str(),
                                        ]
                                        .into_iter()
                                        .flatten()
                                        .collect::<Vec<_>>()
                                        .join(" · "),
                                        cx,
                                    ),
                                ),
                            )
                            .child(task(
                                ("runtime", i),
                                if active { "Deactivate" } else { "Activate" },
                                A::Runtime(rid, active),
                                cx,
                            ))
                            .when(!active && r["deletable"] == true, |row_div| {
                                row_div.child(
                                    icon_button(("del-rt", i), Glyph::Trash, "Delete runtime")
                                        .ghost()
                                        .size(px(26.))
                                        .text_color(cx.theme().muted_foreground)
                                        .on_click(cx.listener(move |v, _, window, cx| {
                                            v.confirm_delete_runtime(del_rid.clone(), window, cx);
                                        })),
                                )
                            }),
                    )
                    .child(caption(text(&r["path"]), cx)),
            )
        }
        body.child(self.vllm_card(cx))
            .child(self.extension_engines_card(cx))
    }

    fn runtime_diagnostics(&self, cx: &Context<Self>) -> Div {
        let mut details = column().gap(px(space::XS));
        let diagnostics = &self.panel["diagnostics"];
        for (key, label) in [
            ("llama_binary", "llama.cpp binary"),
            ("mlx_lm_python", "MLX text Python"),
            ("mlx_vlm_python", "MLX vision Python"),
            ("vllm_python", "vLLM Python"),
            ("platform_asset_tag", "Platform release asset"),
        ] {
            if let Some(value) = diagnostics.get(key) {
                details = details.child(caption(
                    format!("{label} · {}", value.as_str().unwrap_or("Not detected")),
                    cx,
                ));
            }
        }
        if self.panel["probed"] == true {
            for (key, label) in [("llama_probe", "llama.cpp"), ("mlx_probe", "MLX")] {
                if let Some(result) = diagnostics.get(key) {
                    details = details.child(caption(
                        format!(
                            "{label} · {}",
                            if result.is_null() {
                                "No running server to probe".to_owned()
                            } else {
                                result.to_string()
                            }
                        ),
                        cx,
                    ));
                }
            }
        }
        let settings = &self.panel["runtime_settings"];
        details
            .child(caption(
                format!(
                    "Release channels · llama.cpp: {} · whisper.cpp: {} · stable-diffusion.cpp: {}",
                    text(&settings["llama_release_channel"]),
                    text(&settings["whisper_release_channel"]),
                    text(&settings["sdcpp_release_channel"])
                ),
                cx,
            ))
            .child(task(
                "runtime-engine-preferences",
                "Engine Settings",
                A::Visit(Page::Preferences(settings::Section::Engine)),
                cx,
            ))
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
                    .disabled(self.busy)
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
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.manage.discover_source = manage_extras::DiscoverSource::PirateFace;
                        if v.panel["pirate"].is_null() {
                            v.pirate(pirate::Operation::Refresh, cx);
                        }
                        cx.notify();
                    })),
                ),
        );
        if source == manage_extras::DiscoverSource::PirateFace {
            return body.child(self.pirateface_panel(cx));
        }
        if let Page::Files(repo) = &self.page {
            return self.hub_files_panel(body, repo, cx);
        }
        let mut eng_row = row().gap_1().flex_wrap();
        for (ei, &(eng_id, eng_label)) in manage_extras::DISCOVER_ENGINES.iter().enumerate() {
            eng_row = eng_row.child(
                ember::choice_button(
                    ("disc-eng", ei),
                    eng_label,
                    self.manage.discover_engine == eng_id,
                    cx,
                )
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.manage.discover_engine = eng_id;
                    if eng_id == "stable-diffusion.cpp" {
                        v.sdcpp_refresh_catalog(cx);
                    }
                    cx.notify();
                })),
            );
        }
        let engine = self.manage.discover_engine;
        let is_sdcpp = engine == "stable-diffusion.cpp";
        let mut rows = if self.panel["engine"] == engine {
            entries(&self.panel["data"]).iter().collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        rows.retain(|item| !self.manage.hub_public || item["gated"] != true);
        if self.manage.hub_popular {
            rows.sort_by_key(|item| {
                std::cmp::Reverse(item["downloads"].as_u64().unwrap_or_default())
            });
        }
        let engine_help = match engine {
            "llama.cpp" => "GGUF models for llama.cpp. Split files download together with the selected quant.",
            "whisper.cpp" => "Whisper GGML/GGUF speech recognition models for whisper.cpp.",
            "mlx-lm" => "MLX text models for Apple Silicon.",
            "mlx-vlm" => "MLX vision-language models for Apple Silicon.",
            "streaming-asr" => "Streaming speech recognition models.",
            "stable-diffusion.cpp" => "Curated image and video model bundles for stable-diffusion.cpp.",
            "vllm-omni" => "vLLM-Omni multimodal and realtime voice models.",
            "fish-mlx" => "Fish Audio MLX realtime voice models.",
            _ => "",
        };
        body = body
            .child(
                section_card(cx)
                    .child(heading(if is_sdcpp {
                        "Stable Diffusion models"
                    } else {
                        "Search Hugging Face"
                    }))
                    .child(eng_row)
                    .when(!engine_help.is_empty(), |c| c.child(hint(engine_help, cx)))
                    .when(!is_sdcpp, |c| {
                        c.child(
                            div().child(
                                crate::ember::field(&self.fields.search, cx)
                                    .aria_label("Search Hugging Face models"),
                            ),
                        )
                        .child(
                            row()
                                .gap(px(space::SM))
                                .flex_wrap()
                                .child(
                                    control("search-hub", "Search", true, cx)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            let q =
                                                v.fields.search.read(cx).value().trim().to_owned();
                                            v.start(Job::Work(A::Search(
                                                q,
                                                v.manage.discover_engine,
                                            )));
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    task(
                                        "trending-hub",
                                        "Browse Trending",
                                        A::Search(String::new(), engine),
                                        cx,
                                    )
                                    .disabled(self.busy),
                                )
                                .child(
                                    ember::choice_button(
                                        "hf-public",
                                        "Public only",
                                        self.manage.hub_public,
                                        cx,
                                    )
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.manage.hub_public = !v.manage.hub_public;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    ember::choice_button(
                                        "hf-popular",
                                        "Most downloaded",
                                        self.manage.hub_popular,
                                        cx,
                                    )
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.manage.hub_popular = !v.manage.hub_popular;
                                        cx.notify();
                                    })),
                                )
                                .when(self.busy, |r| r.child(ember::spinner(cx))),
                        )
                    }),
            )
            .child(self.hf_token_card(cx));
        if is_sdcpp {
            return body.child(self.sdcpp_panel(cx));
        }
        if self.panel["engine"] == engine && rows.is_empty() {
            let query = self.fields.search.read(cx).value().trim().to_owned();
            body = body.child(if query.is_empty() {
                crate::ember::empty_state(
                    Glyph::CircleArrowDown,
                    "Search or browse models",
                    "Search Hugging Face above or browse trending models for the selected engine.",
                    cx,
                )
            } else {
                crate::ember::empty_state(
                    Glyph::Search,
                    "No matching models",
                    "Try a different query or remove the public-only filter.",
                    cx,
                )
            });
        }
        let mut result_list = column().gap_2();
        let mut has_results = false;
        for (i, model) in rows.into_iter().enumerate() {
            has_results = true;
            let repo = text(&model["id"]);
            let action = match engine {
                "llama.cpp" | "whisper.cpp" => Some(task(
                    ("hub-open", i),
                    "Choose Files",
                    A::ModelManage(requests::Edit::HubFiles(repo.clone(), engine)),
                    cx,
                )),
                "stable-diffusion.cpp" => None,
                _ => Some(task(
                    ("hub-snapshot", i),
                    "Download snapshot",
                    A::ModelManage(requests::Edit::HubDownload(
                        repo.clone(),
                        engine,
                        Vec::new(),
                    )),
                    cx,
                )),
            };
            let description = text(&model["description"]);
            result_list = result_list.child(
                card(cx, 10.)
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(repo.clone()),
                            )
                            .when(model["gated"] == true, |r| {
                                r.child(ember::badge(
                                    "Gated",
                                    ember::Tone::Warning,
                                    cx,
                                ))
                            })
                            .when(model["trust"]["requires_acknowledgement"] == true, |r| {
                                r.child(ember::badge(
                                    "Acknowledgement required",
                                    ember::Tone::Warning,
                                    cx,
                                ))
                            }),
                    )
                    .when(!description.is_empty(), |c| c.child(hint(description, cx)))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(caption(
                                format!(
                                    "{} downloads · {} likes",
                                    model["downloads"].as_u64().unwrap_or_default(),
                                    model["likes"].as_u64().unwrap_or_default()
                                ),
                                cx,
                            ))
                            .child(div().flex_1())
                            .when_some(action, |r, button| {
                                r.child(button.disabled(self.busy))
                            })
                            .when(engine == "stable-diffusion.cpp", |r| {
                                r.child(
                                    task(
                                        ("hub-bundles", i),
                                        "Recommended Bundles",
                                        A::Visit(Page::Recommendations),
                                        cx,
                                    )
                                    .disabled(self.busy),
                                )
                            }),
                    ),
            );
        }
        if has_results {
            body = body.child(section_card(cx).child(result_list));
        }
        body
    }

    fn hub_files_panel(
        &self,
        body: Stateful<Div>,
        repo: &str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let engine = if self.panel["engine"] == "whisper.cpp" {
            "whisper.cpp"
        } else {
            "llama.cpp"
        };
        let files = entries(&self.panel["data"]);
        let supported = |path: &str| {
            let path = path.to_ascii_lowercase();
            if engine == "whisper.cpp" {
                path.ends_with(".bin") || path.ends_with(".gguf")
            } else {
                path.ends_with(".gguf")
            }
        };
        let supported_files = files
            .iter()
            .filter(|file| supported(&text(&file["path"])))
            .cloned()
            .collect::<Vec<_>>();
        let groups = quant::sort_quant_groups(
            quant::group_quants(&supported_files),
            &self.panel["hardware"],
        );
        let preferred = self.panel["preferred_filename"].as_str();
        let projector = self.panel["projector_filename"]
            .as_str()
            .filter(|filename| !filename.is_empty());
        let draft = self.panel["draft_filename"]
            .as_str()
            .filter(|filename| !filename.is_empty());
        let trust = &self.panel["trust"];
        let requires_acknowledgement = trust["requires_acknowledgement"] == true;
        let acknowledged = self.manage.hub_acknowledged.contains(repo);
        let mut content = body
            .child(task(
                "back-hub",
                "Back to Discovery",
                A::Visit(Page::Discover),
                cx,
            ))
            .child(
                section_card(cx)
                    .child(heading(repo.to_owned()))
                    .child(caption(
                "Pick a quant. Split GGUFs download all of their parts. The projector and draft model below are added automatically when enabled.",
                cx,
                    )),
            );
        let gated_without_token = trust["gated"] == true && self.manage.hf_token_source == "none";
        if requires_acknowledgement {
            let mut trust_card = section_card(cx).child(heading("Repository acknowledgement"));
            if let Some(license) = trust["license"].as_str().filter(|license| !license.is_empty())
            {
                trust_card = trust_card.child(caption(format!("License: {license}"), cx));
            }
            if trust["remote_code"] == true {
                trust_card = trust_card.child(notice(
                    "This repository includes non-GGUF artifacts (Transformers / Python). You are downloading weights only; do not execute untrusted code from the Hub.",
                    cx,
                ));
            }
            if trust["gated"] == true {
                trust_card = trust_card.child(crate::ember::notice_kind(
                    if self.manage.hf_token_source == "none" {
                        "A Hugging Face token is required for this gated model. Accept the license on the model page, then save a token in Download Models."
                    } else {
                        "This gated model needs access approval on Hugging Face before download can succeed."
                    },
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
            }
            if let Some(url) = trust["url"].as_str().or_else(|| trust["model_url"].as_str()) {
                trust_card = trust_card.child(caption(format!("Repository: {url}"), cx));
            }
            let ack_repo = repo.to_owned();
            trust_card = trust_card.child(
                crate::ember::toggle("hub-ack")
                    .label("I understand and want to download from this repository.")
                    .checked(acknowledged)
                    .disabled(self.busy)
                    .on_change(cx.listener(move |view, on, _, cx| {
                        if *on {
                            view.manage.hub_acknowledged.insert(ack_repo.clone());
                        } else {
                            view.manage.hub_acknowledged.remove(&ack_repo);
                        }
                        cx.notify();
                    })),
            );
            content = content.child(trust_card);
        }
        if projector.is_some() || draft.is_some() {
            let mut capabilities = section_card(cx).child(heading("Add capabilities"));
            if let Some(projector) = projector {
                let label = format!(
                    "Image input · {}",
                    projector.rsplit('/').next().unwrap_or(projector)
                );
                let repo_key = repo.to_owned();
                capabilities = capabilities.child(
                    crate::ember::toggle("hub-projector")
                        .label(label)
                        .checked(!self.manage.hub_skip_projector.contains(repo))
                        .disabled(self.busy)
                        .on_change(cx.listener(move |view, on, _, cx| {
                            if *on {
                                view.manage.hub_skip_projector.remove(&repo_key);
                            } else {
                                view.manage.hub_skip_projector.insert(repo_key.clone());
                            }
                            cx.notify();
                        })),
                );
            }
            if let Some(draft) = draft {
                let label = format!("Faster decoding · {}", draft.rsplit('/').next().unwrap_or(draft));
                let repo_key = repo.to_owned();
                capabilities = capabilities.child(
                    crate::ember::toggle("hub-draft")
                        .label(label)
                        .checked(!self.manage.hub_skip_draft.contains(repo))
                        .disabled(self.busy)
                        .on_change(cx.listener(move |view, on, _, cx| {
                            if *on {
                                view.manage.hub_skip_draft.remove(&repo_key);
                            } else {
                                view.manage.hub_skip_draft.insert(repo_key.clone());
                            }
                            cx.notify();
                        })),
                );
            }
            content = content.child(capabilities);
        }
        if groups.is_empty() {
            content = content.child(
                section_card(cx).child(caption("No compatible model files found.", cx)),
            );
        }
        for (index, group) in groups.into_iter().enumerate() {
            let name = quant::quant_group_name(&group);
            let lower_name = name.to_lowercase();
            let is_projector = lower_name.contains("mmproj");
            let is_draft = !is_projector
                && (lower_name.contains("dspark")
                    || lower_name.contains("dflash")
                    || lower_name.contains("draft"));
            let is_preferred = preferred.is_some_and(|preferred| {
                group.files.iter().any(|file| {
                    file == preferred || file.ends_with(&format!("/{preferred}"))
                })
            });
            let title = format!(
                "{name}{}{}",
                if is_projector {
                    " · multimodal projector"
                } else if is_draft {
                    " · speculative draft"
                } else {
                    ""
                },
                if is_preferred { " · preferred" } else { "" }
            );
            let mut title_row = row()
                .gap(px(space::SM))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title));
            if !is_projector && !is_draft {
                let fit = quant::generation_fit(group.size, &self.panel["hardware"]);
                let tone = match fit {
                    quant::QuantFit::Gpu | quant::QuantFit::System => crate::ember::Tone::Success,
                    quant::QuantFit::Offload => crate::ember::Tone::Warning,
                    quant::QuantFit::None => crate::ember::Tone::Danger,
                    quant::QuantFit::Unknown => crate::ember::Tone::Neutral,
                };
                title_row = title_row.child(crate::ember::badge(
                    quant::fit_label(fit),
                    tone,
                    cx,
                ));
            }
            let mut details = vec![group.key.clone()];
            if let Some(size) = group.size {
                details.push(format!("{:.1} GB", size as f64 / 1_000_000_000.0));
            }
            if group.files.len() > 1 {
                details.push(format!("{} parts", group.files.len()));
            }
            let label = if is_projector || is_draft {
                "Add capability"
            } else {
                "Download"
            };
            let mut download_files = group.files.clone();
            if !is_projector && !is_draft {
                if let Some(projector) = projector
                    .filter(|_| !self.manage.hub_skip_projector.contains(repo))
                    && !download_files.iter().any(|file| file == projector)
                {
                    download_files.push(projector.to_owned());
                }
                if let Some(draft) = draft.filter(|_| !self.manage.hub_skip_draft.contains(repo))
                    && !download_files.iter().any(|file| file == draft)
                {
                    download_files.push(draft.to_owned());
                }
            }
            let quant_row = card(cx, 10.).p_3().flex().flex_col().gap_2().child(
                row()
                    .justify_between()
                    .gap(px(space::MD))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(space::XS))
                            .child(title_row)
                            .child(caption(details.join(" · "), cx)),
                    )
                    .child(
                        task(
                            ("hub-quant", index),
                            label,
                            A::ModelManage(requests::Edit::HubDownload(
                                repo.to_owned(),
                                engine,
                                download_files,
                            )),
                            cx,
                        )
                        .disabled(
                            self.busy
                                || (requires_acknowledgement && !acknowledged)
                                || gated_without_token,
                        ),
                    ),
            );
            content = content.child(quant_row);
        }
        content
    }
}fn model_disk_bytes(model: &Value) -> u64 {
    let base = model["size_bytes"]
        .as_u64()
        .or_else(|| model["bytes"].as_u64())
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let projector_bytes: u64 = entries(&model["projectors"])
        .iter()
        .filter_map(|projector| {
            let key = projector["filename"]
                .as_str()
                .or_else(|| projector["name"].as_str())
                .or_else(|| projector["path"].as_str())
                .unwrap_or_default()
                .to_owned();
            if key.is_empty() || !seen.insert(key) {
                return None;
            }
            projector["size_bytes"]
                .as_u64()
                .or_else(|| projector["bytes"].as_u64())
        })
        .sum();
    base.saturating_add(projector_bytes)
}

fn configured_count(panel: &Value, id: &str) -> usize {
    panel["profiles"][id]
        .as_object()
        .map(|profile| profile.keys().filter(|key| key.as_str() != "kind").count())
        .unwrap_or_default()
}

fn model_capability_badges(model: &Value) -> Vec<String> {
    let caps = &model["capabilities"];
    let mut badges = Vec::new();
    if entries(&caps["input_modalities"])
        .iter()
        .any(|mode| mode == "image")
        || caps["vision"] == true
    {
        badges.push("Vision".to_owned());
    }
    if caps["tools"] == true {
        badges.push("Tools".to_owned());
    }
    if caps["reasoning"] == true {
        badges.push("Reasoning".to_owned());
    }
    if caps["computer_use"] == true {
        badges.push("Computer use".to_owned());
    }
    if caps["audio_input"] == "native" {
        badges.push("Audio".to_owned());
    }
    badges
}
