pub(crate) mod downloads;
mod knowledge;
pub(crate) mod library;
pub(crate) mod pirate;
mod names;
pub(crate) use names::picker_name;
mod quant;
pub(crate) mod requests;
pub(crate) mod sdcpp;
pub(crate) mod vllm;

use crate::ember::space;
use crate::panels::{entries, form, transfer_ops};
use crate::workspace::Action as A;
use crate::*;
use serde_json::json;

pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
    let short = window.viewport_size().height < px(660.);
    match &view.page {
        Page::Models | Page::Downloads => pane.child(view.models(cx)),
        Page::Discover
            if view.manage.discover_source == manage_extras::DiscoverSource::HuggingFace
                && view.catalog_engine() != "stable-diffusion.cpp" =>
        {
            pane.child(view.hub_catalog(short, cx))
        }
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
            Page::Discover | Page::Files(_) => view.discover_panel(body, 0, short, cx),
            _ => unreachable!(),
        })),
    }
}

impl Desktop {
    pub(crate) fn refresh_model_files(&self, page: &Page) -> Option<Command> {
        requests::refresh_model_files(&self.page, page, &self.panel)
    }

    fn library_runtime(
        &self,
        id: &str,
        engine: &str,
        index: usize,
        cx: &Context<Self>,
    ) -> Option<Div> {
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let runtimes: Vec<_> = entries(&self.panel["runtimes"])
            .iter()
            .filter(|runtime| !engine.is_empty() && runtime["engine"] == engine)
            .collect();
        let first = *runtimes.first()?;
        let bound = self.panel["bindings"][id].as_str().unwrap_or_default();
        let name = |runtime: &Value| {
            runtime["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| runtime["id"].as_str().unwrap_or_default())
                .to_owned()
        };
        if runtimes.len() == 1 && bound.is_empty() {
            let status = if first["active"] == true {
                ""
            } else {
                " · inactive"
            };
            return Some(
                div().max_w_full().min_w_0().child(
                    crate::ember::ellipsis(
                        ("model-runtime-summary", index),
                        format!("{}{status}", name(first)),
                        cx,
                    )
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground),
                ),
            );
        }

        // A paired model's runtime can be the active one for now. What unpaired
        // models use is the default the host will return to.
        let default = self.panel["runtime_defaults"][engine].as_str();
        let default = runtimes
            .iter()
            .find(|r| default.map_or(r["active"] == true, |id| r["id"] == id))
            .map(|r| format!("Default · {}", name(r)))
            .unwrap_or_else(|| "Default".to_owned());
        let tooltip = default.clone();
        let mut choices = vec![(None, default)];
        // The full runtime name is long; it stays in the tooltip and the menu.
        let mut title = if bound.is_empty() {
            "Default runtime".to_owned()
        } else {
            bound.to_owned()
        };
        let mut inactive = !bound.is_empty();
        for runtime in runtimes {
            let key = text(&runtime["id"]);
            let label = name(runtime);
            if key == bound {
                title = label.clone();
                inactive = runtime["active"] != true;
            }
            let status = if runtime["active"] == true {
                "active"
            } else {
                "inactive"
            };
            let fork = runtime["repository"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|repo| format!(" · {repo}"))
                .unwrap_or_default();
            choices.push((Some(key), format!("{label} · {status}{fork}")));
        }

        let weak = cx.weak_entity();
        let model = id.to_owned();
        let current = bound.to_owned();
        let trigger = crate::ember::button(("library-runtime", index))
            .ghost()
            .small()
            .text_size(px(type_scale::LABEL))
            .text_color(cx.theme().secondary_foreground)
            .icon(Glyph::Cpu)
            .disabled(self.busy)
            .tooltip(if bound.is_empty() {
                format!("Choose runtime · {tooltip}")
            } else {
                format!("Choose runtime · {title}")
            })
            .child(
                crate::ember::middle_ellipsis(("runtime-label", index), title, cx).max_w(px(196.)),
            )
            .child(Icon::new(Glyph::ChevronDown).small())
            .dropdown_menu(move |mut menu, _, _| {
                for (binding, label) in &choices {
                    let weak = weak.clone();
                    let model = model.clone();
                    let binding = binding.clone();
                    let selected = binding.as_deref().unwrap_or_default() == current;
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(selected)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |view, cx| {
                                    if !view.busy && !selected && view.page == Page::Models {
                                        view.start(Job::Work(Command::ModelManage(
                                            requests::Edit::SetBinding(
                                                model.clone(),
                                                binding.clone(),
                                            ),
                                        )));
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
                menu
            });
        Some(
            row()
                .gap_1()
                .flex_wrap()
                .child(trigger)
                .when(inactive, |r| {
                    r.child(
                        caption("Inactive · activate in Runtimes or choose Default", cx)
                            .text_color(cx.theme().warning),
                    )
                }),
        )
    }

    fn models(&self, cx: &Context<Self>) -> impl IntoElement {
        let downloads = self.page == Page::Downloads;
        let mut panel = column()
            .max_w(px(820.))
            .w_full()
            .gap_4()
            .flex_shrink_0()
            .child(
                row()
                    .justify_between()
                    .child(panel_title(self.page.panel_icon(), self.page.label(), cx))
                    .child(
                        icon_button("refresh", Glyph::RefreshCw, "Refresh")
                            .disabled(self.busy)
                            .on_click(cx.listener(
                                |v, _, window, cx| {
                                    v.execute(&shell::Entry::Refresh, window, cx);
                                },
                            )),
                    ),
            );
        if !downloads {
            let filter_q = self.manage.model_filter.read(cx).value().to_lowercase();
            let loaded_id = text(&self.residency["model_id"]);
            let total_bytes = library_disk_bytes(&self.models);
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
            // Group by model type; the stable sort keeps the chosen order within each group.
            filtered.sort_by_key(|(_, m)| library_category(m).0);
            let mut category_counts = std::collections::HashMap::new();
            for (_, m) in &filtered {
                *category_counts.entry(library_category(m).0).or_insert(0_usize) += 1;
            }
            let mut last_category: Option<u8> = None;
            let filtered_bytes = library_disk_bytes(
                &filtered.iter().map(|(_, model)| (*model).clone()).collect::<Vec<_>>(),
            );
            let filtered_count = filtered.len();
            let filter_active = !filter_q.is_empty();
            let models_loading = self.manage.models_loading && self.models.is_empty();
            let summary = if filter_active {
                format!(
                    "Showing {filtered_count} of {} models · {} on disk",
                    self.models.len(),
                    downloads::format_bytes(filtered_bytes)
                )
            } else {
                format!(
                    "Installed models ({}) · {} on disk",
                    self.models.len(),
                    downloads::format_bytes(total_bytes)
                )
            };
            let mut library = section_card(cx)
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            column()
                                .flex_1().min_w(px(140.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(summary),
                                ),
                        )
                        .when(!self.model.is_empty(), |d| {
                            d.child(
                                task(
                                    "load",
                                    "Load selected",
                                    Command::Load(self.model.clone()),
                                    cx,
                                )
                                .disabled(self.busy || loaded_id == self.model),
                            )
                        })
                        .child(
                            task("unload", "Unload", Command::Unload, cx)
                                .disabled(self.busy || loaded_id.is_empty()),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(140.))
                                .child(crate::ember::field(&self.manage.model_filter, cx)),
                        )
                        .child(
                            crate::ember::group(cx)
                                .flex_wrap()
                                .child(
                                    crate::ember::segment(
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
                                    crate::ember::segment(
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
                                    crate::ember::segment(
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
                        ),
                );
            if let Some(err) = &self.manage.error {
                library = library.child(notice(err, cx));
            }
            if models_loading {
                library = library.child(crate::ember::loading("Loading installed models…", cx));
            } else if self.models.is_empty() {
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
            } else if filtered.is_empty() && filter_active {
                library = library.child(crate::ember::empty_state(
                    Glyph::Search,
                    "No matching models",
                    format!("Nothing matches “{}”. Try a different name, folder, engine or projector.", self.manage.model_filter.read(cx).value().trim()),
                    cx,
                ));
            }
            for (i, m) in filtered {
                let (category, category_title, category_glyph) = library_category(m);
                if last_category != Some(category) {
                    last_category = Some(category);
                    library = library.child(
                        row()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .pt(px(space::SM))
                            .child(
                                Icon::new(category_glyph)
                                    .small()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(crate::ember::section_label(category_title.to_uppercase(), cx))
                            .child(crate::ember::section_label(
                                category_counts.get(&category).copied().unwrap_or_default().to_string(),
                                cx,
                            ))
                            .child(div().flex_1().h(px(1.)).bg(cx.theme().border)),
                    );
                }
                let id = text(&m["id"]);
                let active = id == self.model;
                let is_loaded = !loaded_id.is_empty() && loaded_id == id;
                let name = model_name(&id);
                let size_bytes = model_disk_bytes(m);
                let engine = m["engine"].as_str().unwrap_or_default();
                let engine_label = engine_display_label(engine);
                let external = is_external_library_model(m);
                let loading_this = self
                    .model_operation
                    .as_ref()
                    .is_some_and(|command| matches!(command, Command::Load(load) if load == &id));
                let failed_detail = self
                    .status
                    .starts_with("Chat stream failed")
                    .then_some(())
                    .filter(|_| active)
                    .map(|_| "Load failed".to_owned());
                let size_label = if size_bytes > 0 {
                    format!("{} on disk", downloads::format_bytes(size_bytes))
                } else {
                    "Size unknown".to_owned()
                };
                let label = column()
                    .w_full()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        row()
                            .w_full()
                            .gap_2()
                            .min_w_0()
                            .child(
                                crate::observed(crate::ember::middle_ellipsis(("model-name", i), name, cx)
                                    .w_full()
                                    .flex_1()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if active {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().foreground
                                    })),
                            )
                    )
                    .child(
                        row()
                            .gap_1()
                            .flex_wrap()
                            .when(loading_this, |r| {
                                r.child(crate::ember::badge(
                                    self.model_load.message.clone().unwrap_or_else(|| "Loading…".into()),
                                    crate::ember::Tone::Info,
                                    cx,
                                ))
                            })
                            .when(is_loaded, |r| {
                                r.child(crate::ember::badge(
                                    "Loaded",
                                    crate::ember::Tone::Success,
                                    cx,
                                ))
                            })
                            .when(active && !is_loaded && !loading_this, |r| {
                                r.child(crate::ember::badge(
                                    "Selected · not loaded",
                                    crate::ember::Tone::Neutral,
                                    cx,
                                ))
                            })
                            .when_some(failed_detail, |r, detail| {
                                r.child(crate::ember::badge(
                                    detail,
                                    crate::ember::Tone::Danger,
                                    cx,
                                ))
                            })
                            .when(configured_count(&self.panel, &id) > 0, |r| {
                                r.child(crate::ember::badge(
                                    "Custom settings",
                                    crate::ember::Tone::Accent,
                                    cx,
                                ))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_size(px(11.))
                                    .child(if engine_label.is_empty() {
                                        size_label
                                    } else {
                                        format!("{engine_label} · {size_label}")
                                    }),
                            )
                            .when(external, |r| {
                                r.child(crate::ember::badge(
                                    "External folder",
                                    crate::ember::Tone::Warning,
                                    cx,
                                ))
                            })
                            .child(capability_icons(&m["capabilities"], true, cx)),
                    );
                let mut line = row()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        // Level with the name, which sits inside its own padding.
                        div().flex_shrink_0().pt(px(space::COMPACT)).child(
                            Icon::new(if active {
                                Glyph::CircleCheck
                            } else {
                                category_glyph
                            })
                            .small()
                            .text_color(if active {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }),
                        ),
                    );
                let click_id = id.clone();
                line = if chat_model(m) {
                    line.child(
                        div()
                            .id(("model", i))
                            .w_full()
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .rounded(px(radius::CONTROL))
                            .px_1()
                            .py_1()
                            .hover(|s| s.bg(cx.theme().muted.opacity(0.5)))
                            .tooltip({
                                let id = id.clone();
                                move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(id.clone())
                                        .build(w, cx)
                                }
                            })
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
                    .child(
                        control(("use-model", i), "Use", false, cx)
                            .tooltip("Chat with this model")
                            .disabled(self.busy)
                            .on_click(cx.listener({
                                let use_id = id.clone();
                                move |v, _, _, cx| {
                                    v.model = use_id.clone();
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
                    let mut content =
                        line.child(div().flex_1().min_w_0().px_1().py_1().child(label));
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
                let identity_line = line;
                let mut line = row()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .pl(px(24.));
                let deleting = self.manage.deleting_model.as_deref() == Some(id.as_str());
                let del_id = id.clone();
                let copy_id = id.clone();
                let reveal = self.reveal_model_button(&id, i, cx);
                let del_btn = if deleting {
                    row()
                        .gap_1()
                        .flex_wrap()
                        .child(caption(
                            if external {
                                "Brazier did not download this model. Deleting removes the file from its external folder."
                            } else {
                                "Delete this model file from disk?"
                            },
                            cx,
                        ))
                        .child(
                            control(
                                ("confirm-del-model", i),
                                if external { "Delete external file" } else { "Confirm delete" },
                                true,
                                cx,
                            )
                            .danger()
                            .tooltip(if external {
                                "Brazier did not download this model. This removes the file from its external folder."
                            } else {
                                "Remove this model's files from disk"
                            })
                            .on_click(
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
                    let tooltip = if external {
                        "Brazier did not download this model. Deleting removes the file from its external folder."
                    } else {
                        "Delete model from disk"
                    };
                    row().child(
                        icon_button(("del-model", i), Glyph::Trash, tooltip)
                            .ghost()
                            .size(px(26.))
                            .text_color(cx.theme().muted_foreground)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.confirm_delete_model(del_id.clone(), external, window, cx);
                            })),
                    )
                };
                if let Some(runtime) = self.library_runtime(&id, engine, i, cx) {
                    line = line.child(runtime);
                }
                let copy_key = format!("copy-model-{i}");
                let copied = self.copy_feedback_is_copied(&copy_key);
                let actions = line
                    .child(div().flex_1())
                    .child(
                        task(
                            ("configure", i),
                            "Configure",
                            Command::Visit(Page::Profile(id)),
                            cx,
                        )
                        .ghost()
                        .icon(Glyph::Settings),
                    );
                let del_btn = (m["read_only"] != true).then_some(del_btn);
                let (del_icon, del_confirm) = if deleting {
                    (None, del_btn)
                } else {
                    (del_btn, None)
                };
                let utility = row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(space::HAIR))
                    .child({
                        let copy_key = copy_key.clone();
                        icon_button(
                            ("copy-model", i),
                            if copied { Glyph::Check } else { Glyph::Copy },
                            if copied { "Copied" } else { "Copy model ID" },
                        )
                        .ghost()
                        .size(px(26.))
                        .text_color(if copied {
                            cx.theme().success
                        } else {
                            cx.theme().muted_foreground
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.copy_to_clipboard(copy_key.clone(), copy_id.clone(), cx);
                        }))
                    })
                    .when_some(reveal, |line, button| line.child(button))
                    .when_some(del_icon, |line, button| line.child(button));
                let identity = identity_line.items_start().child(utility);
                let hover = format!("model-row-hover-{i}");
                library = library.child(
                    column()
                        .id(("model-row", i))
                        .group(hover)
                        .w_full()
                        .min_w_0()
                        .gap_1()
                        .px(px(space::SM))
                        .py(px(space::SM))
                        .rounded(px(radius::GROUP))
                        .border_1()
                        .border_color(if active {
                            cx.theme().primary.opacity(0.45)
                        } else {
                            cx.theme().border
                        })
                        .bg(if active {
                            cx.theme().primary.opacity(0.06)
                        } else {
                            cx.theme().secondary.opacity(0.35)
                        })
                        .hover(|s| s.bg(cx.theme().muted.opacity(0.6)))
                        .child(identity)
                        .child(actions)
                        .when_some(del_confirm, |d, confirm| d.child(confirm.pl(px(24.)))),
                );
            }
            panel = panel
                .child(library)
                .child(self.library_paths_card(cx))
                .child(self.adapters_card(cx));
        } else {
            panel = panel.child(self.download_content(false, cx));
        }
        column()
            .id(self.page.label())
            .w_full()
            .min_w_0()
            .items_center()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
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
            if self.generation_locked() {
                self.notice = "Wait for the current generation to finish before changing models.".into();
                cx.notify();
                return;
            }
            let is_video = model_id.starts_with("sdcpp-video:");
            if self.generation.is_video_mode() != is_video {
                let removed = self.generation.switch_modality(is_video);
                self.release_attachments(removed);
            }
            let removed = self.generation.select_model(model_id);
            self.release_attachments(removed);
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

    pub(crate) fn setup_row(&self, setup: &Value, compact: bool, cx: &Context<Self>) -> Div {
        let id = text(&setup["id"]);
        let status = setup["status"].as_str().unwrap_or_default();
        let title = setup["title"]
            .as_str()
            .or_else(|| setup["name"].as_str())
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| text(&setup["recommendation_id"]));
        let progress = &setup["progress"];
        let percent = progress["percent"]
            .as_f64()
            .unwrap_or_else(|| if status == "completed" { 100.0 } else { 0.0 })
            .clamp(0.0, 100.0) as f32;
        let completed = progress["completed"].as_u64().unwrap_or_default();
        let total = progress["total"].as_u64().unwrap_or_default();
        let current = progress["current_step"]
            .as_str()
            .filter(|step| !step.is_empty() && !step.to_ascii_lowercase().ends_with(".gguf"))
            .map(str::to_owned);
        let can_cancel = setup["can_cancel"] == true;
        let status_label = match status {
            "pending" => "Queued".to_owned(),
            "running" => "Setting up".to_owned(),
            "paused" => "Paused".to_owned(),
            "completed" => "Done".to_owned(),
            "failed" => "Failed".to_owned(),
            "cancelled" | "canceled" => "Cancelled".to_owned(),
            other => other.replace('_', " "),
        };
        let mut detail_parts = if let Some(total) = progress["total_bytes"].as_u64() {
            let done = progress["bytes_downloaded"].as_u64().unwrap_or_default();
            vec![
                format!("{percent:.0}%"),
                format!(
                    "{} of {}",
                    downloads::format_bytes(done),
                    downloads::format_bytes(total)
                ),
            ]
        } else if entries(&setup["steps"])
            .iter()
            .any(|step| step["kind"] == "gguf")
        {
            vec![format!("{percent:.0}%")]
        } else {
            vec![format!("{completed} of {total} steps")]
        };
        if let Some(step) = &current {
            detail_parts.push(step.clone());
        }
        let mut row_div = column()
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
                        row()
                            .gap_2()
                            .min_w_0()
                            .items_center()
                            .when(matches!(status, "pending" | "running"), |r| {
                                r.child(ember::spinner(cx))
                            })
                            .child(
                                ember::ellipsis(format!("setup-title-{id}"), title, cx)
                                    .min_w_0()
                                    .flex_1()
                                    .text_size(px(if compact { 12. } else { 13. }))
                                    .font_weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(ember::badge(
                        status_label,
                        ember::Tone::from_status(status),
                        cx,
                    )),
            );
        if can_cancel || matches!(status, "pending" | "running" | "paused") {
            row_div = row_div.child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .h_full()
                            .w(relative((percent / 100.0).clamp(0.01, 1.0)))
                            .rounded_full()
                            .bg(cx.theme().primary),
                    ),
            );
        }
        row_div = row_div.child(
            row()
                .gap_2()
                .flex_wrap()
                .items_center()
                .justify_between()
                .child(caption(detail_parts.join(" · "), cx))
                .when(can_cancel, |r| {
                    let cancel_id = id.clone();
                    r.child(
                        control(
                            format!("cancel-setup-{cancel_id}"),
                            if compact { "Cancel" } else { "Cancel setup" },
                            false,
                            cx,
                        )
                        .disabled(self.busy || self.manage.setups_in_flight)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.cancel_setup(cancel_id.clone(), cx);
                        })),
                    )
                }),
        );
        if !compact {
            let steps = entries(&setup["steps"]);
            if !steps.is_empty() {
                let mut step_list = column().gap(px(2.));
                for step in steps {
                    let step_status = step["status"].as_str().unwrap_or_default();
                    let label = text(&step["label"]);
                    if step["kind"] == "gguf" || label.to_ascii_lowercase().ends_with(".gguf") {
                        continue;
                    }
                    let tone = ember::Tone::from_status(step_status);
                    step_list = step_list.child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(ember::tone_color(tone, cx)),
                            )
                            .child(
                                ember::ellipsis(
                                    format!("setup-step-{id}-{label}"),
                                    format!(
                                        "{label} · {}",
                                        match step_status {
                                            "completed" => "done",
                                            "running" => "running",
                                            "pending" => "queued",
                                            "failed" => "failed",
                                            "cancelled" | "canceled" => "cancelled",
                                            "paused" => "paused",
                                            other => other,
                                        }
                                    ),
                                    cx,
                                )
                                .text_size(px(11.5))
                                .text_color(if step_status == "failed" {
                                    cx.theme().danger
                                } else {
                                    cx.theme().muted_foreground
                                }),
                            ),
                    );
                }
                row_div = row_div.child(step_list);
            }
        }
        if let Some(error) = setup["error"]
            .as_str()
            .or_else(|| setup["message"].as_str())
            .filter(|error| !error.trim().is_empty())
        {
            row_div = row_div.child(caption(error.to_owned(), cx).text_color(cx.theme().danger));
        }
        row_div
    }

    pub(crate) fn download_job_row(
        &self,
        id_prefix: &'static str,
        i: usize,
        group: &downloads::DownloadGroup<'_>,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let job = &group.summary();
        let status = job["status"].as_str().unwrap_or_default();
        let failed = status == "failed";
        let paused = status == "paused";
        let completed = status == "completed";
        let open = downloads::is_open_job(job);
        let active = downloads::is_active_job(job);
        let pct = downloads::job_percent(job);
        let rate = group
            .jobs
            .iter()
            .filter_map(|job| self.download_tracker.rate(job["id"].as_str()?))
            .reduce(|a, b| a + b);
        let detail = if completed {
            String::new()
        } else {
            downloads::job_detail(job, rate)
        };
        let title = group
            .setup
            .and_then(|s| s["title"].as_str())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| downloads::job_title(job));
        let resolved_model = if completed {
            group
                .jobs
                .iter()
                .filter(|job| {
                    let name = job["filename"].as_str().unwrap_or_default();
                    group.jobs.len() == 1 || !downloads::is_draft_file(name)
                })
                .find_map(|job| downloads::resolve_completed_job_model(job, &self.models))
        } else {
            None
        };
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
        let one_line = !compact && detail.is_empty() && !show_bar;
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
        controls = controls.child(self.transfer_controls(id_prefix, i, group, job, cx));

        // A finished job has nothing to say on a second line.
        let (one_line_controls, controls) = if one_line {
            (Some(controls), None)
        } else {
            (None, Some(controls))
        };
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
                        crate::ember::ellipsis(
                            (id_prefix, i * 32 + 30),
                            title,
                            cx,
                        )
                        .min_w_0()
                        .flex_1()
                        .text_size(px(if compact { 12. } else { 13. }))
                        .font_weight(FontWeight::MEDIUM),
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
                                .text_color(cx.theme().success)
                                .child("Done"),
                        )
                    })
                    .when_some(one_line_controls, |r, controls| r.child(controls)),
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
            .when_some(controls, |d, controls| {
                d.child(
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
            })
    }

    pub(crate) fn download_content(&self, compact: bool, cx: &Context<Self>) -> Div {
        let groups = downloads::groups(&self.downloads, &self.manage.setups);
        let running = groups
            .iter()
            .filter(|group| matches!(group.status(), "running" | "downloading"))
            .count();
        let queued = groups
            .iter()
            .filter(|group| matches!(group.status(), "pending" | "queued" | "paused"))
            .count();
        let finished_count = groups
            .iter()
            .filter(|group| {
                matches!(
                    group.status(),
                    "completed" | "cancelled" | "canceled" | "failed"
                )
            })
            .count();
        let has_finished = finished_count > 0;
        let queue_summary = match (running, queued) {
            (r, q) if r > 0 && q > 0 => Some(format!("{r} running · {q} waiting")),
            (r, 0) if r > 0 => Some(format!("{r} running")),
            (0, q) if q > 0 => Some(format!("{q} waiting")),
            _ => None,
        };
        let visible_setups: Vec<&Value> = self
            .manage
            .setups
            .iter()
            .filter(|setup| setup["status"] != "cancelled" && setup["status"] != "canceled")
            .filter(|setup| {
                let steps = entries(&setup["steps"]);
                steps.is_empty()
                    || steps.iter().any(|step| step["kind"] != "gguf")
                    || (setup["can_cancel"] == true
                        && !groups.iter().any(|group| group.setup == Some(*setup)))
            })
            .rev()
            .take(8)
            .collect();
        let content = column()
            .w_full()
            .gap_3()
            .flex_shrink_0()
            .when_some(self.download_error.as_ref(), |column, error| {
                column.child(notice(error, cx))
            })
            .when_some(self.manage.setup_error.as_ref(), |column, error| {
                column.child(crate::ember::notice_kind(
                    error.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ))
            })
            .when_some(self.manage.setups_error.as_ref(), |column, error| {
                column.child(caption(
                    format!("Could not refresh setup progress: {error}"),
                    cx,
                ))
            });
        if compact {
            let mut tray =
                column().w_full().flex_shrink_0().child(
                    row()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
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
                        .when_some(queue_summary, |r, text| {
                            r.child(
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
                                    .child(text),
                            )
                        })
                        .child(div().flex_1())
                        .child(control("download-tray-open", "Open", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.download_tracker.show_details = true;
                                cx.notify();
                            }),
                        )),
                );
            if self.manage.downloads_stale || self.manage.setups_stale {
                tray = tray.child(div().px_3().pb_2().child(ember::badge(
                    "offline · last known",
                    ember::Tone::Warning,
                    cx,
                )));
            }
            let recent = self
                .download_tracker
                .visible_tray_jobs(&self.downloads, std::time::Instant::now());
            let mut groups: Vec<_> = groups
                .iter()
                .filter(|group| {
                    group
                        .jobs
                        .iter()
                        .any(|job| recent.iter().any(|visible| std::ptr::eq(*job, *visible)))
                })
                .collect();
            groups.sort_by_key(|group| !downloads::is_open_status(group.status()));
            let visible_setups: Vec<_> = visible_setups
                .into_iter()
                .filter(|setup| {
                    setup["can_cancel"] == true
                        || matches!(
                            setup["status"].as_str(),
                            Some("failed" | "paused" | "running" | "pending")
                        )
                })
                .collect();
            if groups.is_empty() && visible_setups.is_empty() {
                tray = tray.child(
                    div()
                        .px_3()
                        .pb_2()
                        .child(caption("No active downloads", cx)),
                );
            }
            for (i, group) in groups.iter().enumerate() {
                tray = tray.child(self.download_job_row("modal-dl", i, group, true, cx));
            }
            for setup in visible_setups {
                tray = tray.child(self.setup_row(setup, true, cx));
            }
            return tray.child(content.px_3());
        }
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
                            heading("Queue"),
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
                .when(
                    self.manage.downloads_stale || self.manage.setups_stale,
                    |r| {
                        r.child(ember::badge(
                            "offline · last known",
                            ember::Tone::Warning,
                            cx,
                        ))
                    },
                )
                .when(has_finished, |r| {
                    r.child(
                        task(
                            "clear-finished-downloads",
                            format!("Clear {finished_count} finished"),
                            A::ModelManage(requests::Edit::ClearFinished),
                            cx,
                        )
                        .tooltip("Remove finished, failed, and cancelled downloads from this list")
                        .disabled(self.busy),
                    )
                }),
        );
        if self.downloads.is_empty() && visible_setups.is_empty() {
            queue = queue.child(crate::ember::empty_state(
                Glyph::Download,
                "No downloads yet",
                "Queued model downloads, runtime installs, and recommendation setups will appear here.",
                cx,
            ));
        }
        for setup in visible_setups {
            queue = queue.child(self.setup_row(setup, false, cx));
        }
        for (i, group) in groups.iter().enumerate() {
            queue = queue.child(self.download_job_row("page-dl", i, group, false, cx));
        }
        content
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
                        row().child(
                            control("download", "Queue download", true, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if view.busy {
                                        return;
                                    }
                                    let repo = view.repo.read(cx).value().trim().to_owned();
                                    let file = view.file.read(cx).value().trim().to_owned();
                                    if repo.contains('/') && file.to_lowercase().ends_with(".gguf")
                                    {
                                        view.start(Job::Work(Command::Download(repo, file)))
                                    } else {
                                        let error =
                                            "Enter an owner/repo and a .gguf filename.".to_owned();
                                        view.download_error = Some(error);
                                    }
                                    cx.notify()
                                })),
                        ),
                    ),
            )
            .child(self.recipe_downloads_card(cx))
    }

    fn transfer_controls(
        &self,
        id_prefix: &'static str,
        i: usize,
        group: &downloads::DownloadGroup<'_>,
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
            let ids = group.targets(op);
            let op = *op;
            let cancel_setup = group
                .setup
                .filter(|s| s["can_cancel"] == true && op == "cancel")
                .map(|s| text(&s["id"]));
            line = line.child(
                control(
                    (id_prefix, i * 16 + j),
                    downloads::action_label(op, status),
                    false,
                    cx,
                )
                .ghost()
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(id) = &cancel_setup {
                        v.cancel_setup(id.clone(), cx);
                    } else {
                        for id in &ids {
                            v.start(Job::Work(A::Transfer(id.clone(), op.to_owned())));
                        }
                    }
                    cx.notify();
                })),
            )
        }
        line
    }

    fn recommendations_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        body = body
            .child(hint(
                "Models picked for this host. Find downloaded models in Model Library and install missing engines in Runtimes.",
                cx,
            ));
        let hw = &data["hardware"];
        let mut hardware_parts = vec![self.host_name().to_owned()];
        if let Some(memory) = hw["memory_bytes"].as_u64() {
            hardware_parts.push(format!("{:.0} GB memory", memory as f64 / 1024_f64.powi(3)));
        }
        if let Some(usable) = hw["usable_model_memory_bytes"].as_u64() {
            hardware_parts.push(format!(
                "{:.0} GB usable for models",
                usable as f64 / 1024_f64.powi(3)
            ));
        }
        if data["memory_source"] == "vram" {
            hardware_parts.push("sized for GPU memory".into());
        }
        if let Some(gpu) = hw["gpu"].as_str().filter(|gpu| !gpu.is_empty()) {
            if let Some(arch) = hw["gpu_arch"].as_str().filter(|arch| !arch.is_empty()) {
                hardware_parts.push(format!("{gpu} ({arch})"));
            } else {
                hardware_parts.push(gpu.to_owned());
            }
        }
        if let (Some(os), Some(arch)) = (hw["os"].as_str(), hw["architecture"].as_str()) {
            hardware_parts.push(platform_label(os, arch));
        }
        body = body.child(caption(hardware_parts.join(" · "), cx));
        if let Some(state) = self.manage.runtime_installs.get("llama.cpp:selected")
            && (state.running || state.error.is_some())
        {
            let mut line = row().gap_2().items_center();
            if state.running {
                line = line.child(ember::spinner(cx));
            }
            line = line.child(caption(
                if state.running {
                    format!("Preparing llama.cpp runtime · {}", state.phase)
                } else {
                    format!(
                        "Download is queued, but the runtime was not installed yet: {}",
                        state.error.as_deref().unwrap_or("install failed")
                    )
                },
                cx,
            ));
            body = body.child(if state.error.is_some() {
                line.child(task(
                    "recommended-open-runtimes",
                    "Open Runtimes",
                    A::Visit(Page::Runtimes),
                    cx,
                ))
            } else {
                line
            });
        }
        body = body.child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(task(
                        "models-back",
                        "Model Library",
                        A::Visit(Page::Models),
                        cx,
                    ))
                    .child(task("runtime", "Runtimes", A::Visit(Page::Runtimes), cx)),
            );
        let suppressed = data["state"]["suppressed"] == true;
        body = body.child(
            crate::ember::toggle("recommended-suppress")
                .label("Tell me when a recommendation changes")
                .checked(!suppressed)
                .disabled(self.busy)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.start(Job::Work(A::ModelManage(
                        requests::Edit::SuppressRecommendations(!*on),
                    )));
                    cx.notify();
                })),
        );
        let any_gated = ["text", "agent", "computer_use", "image", "video"]
            .into_iter()
            .any(|key| data["categories"][key]["gated"] == true)
            || data["voice"]["gated"] == true;
        // With a token saved there is nothing to do here; Download Models keeps
        // the card for changing it.
        if any_gated && self.manage.hf_token_source == "none" {
            body = body.child(self.hf_token_card(cx));
            if !self.manage.access_requests.is_empty() || self.manage.access_error.is_some() {
                body = body.child(self.hf_access_requests_card(cx));
            }
        }
        let first = self.manage.setup_category;
        let mut voice = if cfg!(voice_enabled) { self.voice_setup_card(cx) } else { None };
        if first == Some("voice")
            && let Some(card) = voice.take()
        {
            body = body.child(heading("Voice")).child(card);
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
        let mut categories = [
            ("text", "Chat"),
            ("agent", "Agent"),
            ("computer_use", "Computer use"),
            ("image", "Images"),
            ("video", "Video"),
        ];
        categories.sort_by_key(|(key, _)| Some(*key) != first);
        for (category_index, (key, title)) in categories.into_iter().enumerate() {
            let entry = &data["categories"][key];
            if !entry.is_object() {
                if first == Some(key) {
                    body = body.child(hint(
                        format!("No recommendation for {} on this host. Other options are listed below.", title.to_lowercase()),
                        cx,
                    ));
                }
                continue;
            }
            let installed_entry = installed[key]["recommendation_id"] == entry["id"]
                || recommendation_in_library(&self.models, entry);
            let setup = setups.iter().rev().find(|setup| {
                setup["recommendation_id"] == entry["id"]
                    && entries(&setup["categories"]).iter().any(|c| c == key)
                    && !matches!(
                        setup["status"].as_str(),
                        Some("cancelled" | "canceled")
                    )
            });
            let setup_status = setup.map(|setup| text(&setup["status"]));
            let gated_blocked =
                entry["gated"] == true && self.manage.hf_token_source == "none";
            let mut card_div = card(cx, radius::CARD)
                .p(px(space::LG))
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
                                setup_status
                                    .as_deref()
                                    .map(crate::ember::Tone::from_status)
                                    .unwrap_or(crate::ember::Tone::Info),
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
                meta.push(downloads::format_bytes(bytes));
            }
            if let Some((publisher, _)) = entry["repo_id"]
                .as_str()
                .and_then(|repo| repo.split_once('/'))
            {
                meta.push(format!("by {publisher}"));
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
                    "Gated on Hugging Face. Request access and accept its terms there before installing.",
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
            let setup_active = setup.is_some_and(|setup| setup["can_cancel"] == true);
            if !entries(&entry["files"]).is_empty() {
                let size = downloads::format_bytes(entry["bytes"].as_u64().unwrap_or_default());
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
                    match status {
                        "failed" => "Retry setup".to_owned(),
                        status => format!(
                            "{}…",
                            match status {
                                "paused" => "Setup paused",
                                "pending" => "Setup queued",
                                _ => "Setting up",
                            }
                        ),
                    }
                } else {
                    format!("Set up {} · {size}{included}", text(&entry["quant"]))
                };
                card_div = card_div.child(
                    task(
                        key,
                        label,
                        A::Recommended(key, recommended_entry),
                        cx,
                    )
                    .map(|b| crate::ember::accent_tint(b, cx))
                    .disabled(
                        installed_entry
                            || setup_active
                            || gated_blocked
                            || self.busy
                            || entry["unresolved"].is_string(),
                    ),
                );
                if let Some(setup) = setup {
                    card_div = card_div.child(self.setup_row(setup, true, cx));
                }
            }
            if gated_blocked {
                card_div = card_div.child(caption(
                    "Save a Hugging Face token above to install this gated model.",
                    cx,
                ));
            }
            if entry["gated"] == true {
                let gated_repos: Vec<String> = if key == "image" || key == "video" {
                    // Two files of one bundle can come from the same repository.
                    let mut seen = std::collections::HashSet::new();
                    entries(&entry["gated_repos"])
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|repo| seen.insert(*repo))
                        .map(str::to_owned)
                        .collect()
                } else {
                    entry["repo_id"]
                        .as_str()
                        .filter(|repo| !repo.is_empty())
                        .map(|repo| vec![repo.to_owned()])
                        .unwrap_or_default()
                };
                for (gi, repo) in gated_repos.into_iter().enumerate() {
                    let url = format!("https://huggingface.co/{repo}");
                    let repo_click = repo.clone();
                    card_div = card_div.child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .items_center()
                            .child(caption(repo.clone(), cx))
                            .child(
                                control(
                                    ("recommended-request-access", category_index * 16 + gi),
                                    "Request access",
                                    false,
                                    cx,
                                )
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    cx.open_url(&url);
                                    v.add_access_request(repo_click.clone(), cx);
                                })),
                            ),
                    );
                }
            }
            let mut bundle_buttons = row().gap_2().flex_wrap();
            let mut has_bundle_buttons = false;
            for (i, part) in entries(&entry["parts"])
                .iter()
                .chain(std::iter::once(entry))
                .enumerate()
            {
                if let Some(id) = part["bundle_id"].as_str() {
                    let variant = part["variant"]
                        .as_str()
                        .filter(|variant| !variant.is_empty())
                        .or_else(|| entry["variant"].as_str().filter(|variant| !variant.is_empty()));
                    let mut part_entry = entry.clone();
                    part_entry["bundle_id"] = json!(id);
                    part_entry["parts"] = json!([]);
                    part_entry["variant"] = json!(variant);
                    let role = part["role"].as_str().unwrap_or_default();
                    let label = if parts_len(entry) > 0 {
                        format!(
                            "Install {}",
                            if role.is_empty() { id } else { role }
                        )
                    } else if let Some(variant) = variant {
                        format!("Set up {variant}")
                    } else {
                        "Set up".to_owned()
                    };
                    has_bundle_buttons = true;
                    bundle_buttons = bundle_buttons.child(
                        task(
                            (key, i),
                            label,
                            A::Recommended(key, part_entry),
                            cx,
                        )
                        .map(|b| crate::ember::accent_tint(b, cx))
                        .disabled(
                            self.busy
                                || installed_entry
                                || setup_active
                                || gated_blocked
                                || entry["unresolved"].is_string(),
                        ),
                    );
                }
            }
            if has_bundle_buttons {
                card_div = card_div.child(bundle_buttons);
            }
            body = body.child(card_div);
        }
        let shown_agent = &data["categories"]["agent"]["id"];
        let options: Vec<&Value> = entries(&data["agent_options"])
            .iter()
            .filter(|option| option.is_object() && option["id"] != *shown_agent)
            .collect();
        if !options.is_empty() {
            body = body.child(heading("Other agent options"));
            for (i, option) in options.into_iter().enumerate() {
                let mut card_div = card(cx, radius::CARD)
                    .p(px(space::LG))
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
        if let Some(card) = voice {
            body = body.child(heading("Voice")).child(card);
        }
        body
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
            let is_wikipedia = entries(&data["wikipedia"]["installed"])
                .iter()
                .any(|wiki| wiki["id"].as_str() == Some(sid.as_str()))
                || s["homepage"]
                    .as_str()
                    .is_some_and(|url| url.contains(".wikipedia.org"));
            let skind = if is_wikipedia {
                "wikipedia".to_owned()
            } else {
                s["backend"]
                    .as_str()
                    .or_else(|| s["kind"].as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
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
                                        knowledge_kind_label(&skind),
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
                            .when_some(chunks, |d, n| {
                                d.child(caption(
                                    format!(
                                        "{n} {}",
                                        if skind == "packs" { "documents" } else { "passages" }
                                    ),
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        control(("rm-know", i), "Remove…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                let kind = skind.clone();
                                let id = sid.clone();
                                v.pending_confirm = Some(crate::ConfirmAction::RemoveKnowledge {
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
        if let Some(error) = &self.manage.error {
            body = body.child(notice(error, cx));
        }
        let hw = &data["hardware"];
        let mut hardware_parts = vec![platform_label(&text(&hw["os"]), &text(&hw["architecture"]))];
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
        body = body
            .child(caption(hardware_parts.join(" · "), cx))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        control("check-rt-updates", "Check for updates", false, cx)
                            .disabled(self.manage.loading)
                            .on_click(cx.listener(|v, _, _, cx| v.check_runtime_updates(cx))),
                    )
                    .child(task(
                        "build",
                        "Build from source",
                        A::Visit(Page::Build),
                        cx,
                    ))
                    .when(self.manage.loading, |r| r.child(crate::ember::spinner(cx))),
            );
        let runtime_settings = data["runtime_settings"].clone();
        let selected_target = if text(&runtime_settings["target"]).is_empty() {
            "auto".to_owned()
        } else {
            text(&runtime_settings["target"])
        };
        let mut target_row = group(cx).flex_wrap().self_start();
        let mut target_notes = Vec::new();
        let targets_list = entries(&hw["targets"]);
        let auto_recommended = hw["recommended_target"].as_str().unwrap_or_default();
        let auto_label = if auto_recommended.is_empty() {
            "Automatic".to_owned()
        } else {
            let name = targets_list
                .iter()
                .find(|target| target["id"] == auto_recommended)
                .and_then(|target| target["name"].as_str())
                .unwrap_or(auto_recommended);
            format!("Automatic ({name})")
        };
        target_row = target_row.child(
                    ember::choice_button("runtime-target-auto", auto_label, selected_target == "auto", cx)
                        .disabled(self.busy)
                        .tooltip("Let Brazier choose the acceleration target for this host")
                        .on_click(cx.listener({
                            let original = runtime_settings.clone();
                            move |v, _, _, cx| {
                                let change = crate::workspace::preferences::Change::Settings(
                                    settings::Section::Engine,
                                    original.clone(),
                                    json!({"target": "auto"}),
                                );
                                v.start(Job::Work(A::ModelManage(requests::Edit::Settings(
                                    Page::Runtimes,
                                    change,
                                ))));
                                cx.notify();
                            }
                        })),
        );
        if selected_target == "auto" {
            target_notes.push("Uses the recommended target for this computer.".to_owned());
        }
        let mut non_auto: Vec<(usize, Value)> = targets_list
            .iter()
            .filter(|target| target["id"] != "auto")
            .cloned()
            .enumerate()
            .collect();
        for (i, target) in non_auto.drain(..) {
            let id = text(&target["id"]);
            let available = target["available"] == true;
            let detail = text(&target["detail"]);
            let label = if target["recommended"] == true {
                format!("{} · Recommended", text(&target["name"]))
            } else if available {
                text(&target["name"])
            } else {
                format!("{} · Unavailable", text(&target["name"]))
            };
            let original = runtime_settings.clone();
            let patch_id = id.clone();
            if selected_target == id && !detail.is_empty() {
                target_notes.push(format!("{detail}."));
            } else if !available {
                target_notes.push(format!(
                    "{}: {}.",
                    text(&target["name"]),
                    if detail.is_empty() {
                        "unavailable on this computer"
                    } else {
                        &detail
                    }
                ));
            }
            target_row = target_row.child(
                        ember::choice_button(("runtime-target", i), label, selected_target == id, cx)
                            .tooltip(if detail.is_empty() {
                                if available {
                                    format!("Use {}", text(&target["name"]))
                                } else {
                                    format!("{} is unavailable on this host", text(&target["name"]))
                                }
                            } else {
                                detail.clone()
                            })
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
                .child(caption(
                    "The hardware models run on. It also decides which prebuilt engines Brazier installs.",
                    cx,
                ))
                .child(target_row)
                .children(target_notes.into_iter().map(|note| caption(note, cx))),
        );
        let mut channels = section_card(cx)
            .child(heading("Release channels"))
            .child(caption(
                "Stable follows tagged releases. Nightly follows the latest prebuilt.",
                cx,
            ));
        for (key, label) in [
            ("llama_release_channel", "llama.cpp"),
            ("whisper_release_channel", "whisper.cpp"),
            ("sdcpp_release_channel", "stable-diffusion.cpp"),
        ] {
            let current = runtime_settings[key].as_str().unwrap_or("stable");
            let original = runtime_settings.clone();
            let mut segments = group(cx);
            for (i, (value, title)) in [("stable", "Stable"), ("nightly", "Nightly")].into_iter().enumerate() {
                let original = original.clone();
                segments = segments.child(
                    segment((key, i), title, current == value, cx)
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
            channels = channels.child(
                row()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(div().flex_1().child(label))
                    .child(segments),
            );
        }
        body = body
            .child(channels)
            .child(
                section_card(cx)
                    .child(heading("Runtime diagnostics"))
                    .child(self.runtime_diagnostics(cx))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                task(
                                    "probe-engines",
                                    "Run diagnostics",
                                    A::ModelManage(requests::Edit::ProbeRuntimes),
                                    cx,
                                )
                                .disabled(self.busy),
                            )
                            .child(task(
                                "runtime-engine-preferences",
                                "Engine settings",
                                A::Visit(Page::Preferences(settings::Section::Engine)),
                                cx,
                            )),
                    ),
            )
            .when_some(self.manage.runtime_updates.as_ref(), |d, msg| {
                d.child(caption(msg.clone(), cx))
            })
            .child(self.runtime_updates_section(cx))
            .child(heading("Managed installs"));
        for (engine_index, engine) in ["llama.cpp", "whisper.cpp", "stable-diffusion.cpp"]
            .into_iter()
            .enumerate()
        {
            let detected = rows.iter().any(|r| r["engine"] == engine);
            let managed = &data["managed"][engine];
            let targets = entries(&managed["targets"]);
            let update_available = targets
                .iter()
                .any(|target| target["update_available"] == true);
            let supported = managed["managed_supported"] != false;
            let latest = managed["latest_version"]
                .as_str()
                .filter(|version| !version.is_empty());
            let pending = managed["latest_pending"] == true;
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
                        .items_center()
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
                        .when(pending, |r| {
                            r.child(crate::ember::spinner(cx))
                                .child(caption("Checking release info…", cx))
                        })
                        .when(!supported, |r| {
                            r.child(crate::ember::badge(
                                "Build from source",
                                crate::ember::Tone::Neutral,
                                cx,
                            ))
                        }),
                )
                .when_some(latest, |d, version| {
                    d.child(caption(format!("Latest release · {version}"), cx))
                })
                .when(targets.is_empty(), |d| {
                    d.child(caption(
                        if detected {
                            "Detected on this host."
                        } else {
                            "Not installed yet."
                        },
                        cx,
                    ))
                });
            for (ti, target) in targets.iter().enumerate() {
                let target_id = text(&target["target"]);
                let installed = target["installed"] == true;
                // The note below says how to get an engine with no managed
                // build, so a row of dead Install buttons adds nothing.
                if !supported && !installed {
                    continue;
                }
                let update = target["update_available"] == true;
                let installed_version = text(&target["installed_version"]);
                let target_supported = target["managed_supported"] != false && supported;
                let key = format!("{engine}:{target_id}");
                let install_state = self.manage.runtime_installs.get(&key);
                let running = install_state.is_some_and(|state| state.running);
                let force = update || installed;
                let target_name = match target_id.as_str() {
                    "cpu" => "CPU".to_owned(),
                    "cuda" => "NVIDIA CUDA".to_owned(),
                    "rocm" => "AMD ROCm".to_owned(),
                    "vulkan" => "Vulkan".to_owned(),
                    "sycl" => "Intel SYCL".to_owned(),
                    "metal" => "Metal".to_owned(),
                    other => other.to_owned(),
                };
                let label = if running {
                    install_state
                        .map(|state| {
                            if let Some(percent) = state.percent {
                                format!("Installing… {percent:.0}%")
                            } else {
                                "Installing…".to_owned()
                            }
                        })
                        .unwrap_or_else(|| "Installing…".to_owned())
                } else if update {
                    format!("Update {target_name}")
                } else if installed {
                    format!("Reinstall {target_name}")
                } else {
                    format!("Install {target_name}")
                };
                let target_id_for_click = target_id.clone();
                let mut target_card = card(cx, 8.)
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .items_center()
                            .child(div().font_weight(FontWeight::MEDIUM).child(target_name))
                            .child(crate::ember::badge(
                                if update {
                                    "Update available"
                                } else if running {
                                    "Installing"
                                } else if installed {
                                    "Installed"
                                } else {
                                    "Not installed"
                                },
                                if update {
                                    crate::ember::Tone::Warning
                                } else if running {
                                    crate::ember::Tone::Info
                                } else if installed {
                                    crate::ember::Tone::Success
                                } else {
                                    crate::ember::Tone::Neutral
                                },
                                cx,
                            ))
                            .when(!installed_version.is_empty(), |r| {
                                r.child(caption(installed_version.clone(), cx))
                            })
                            .when(!target_supported, |r| {
                                r.child(caption(
                                    "Managed prebuilt unavailable for this target",
                                    cx,
                                ))
                            })
                            .child(div().flex_1())
                            .when(running, |r| r.child(ember::spinner(cx)))
                            .child(
                                control(
                                    ("managed-install", engine_index * 16 + ti),
                                    label,
                                    update || !installed,
                                    cx,
                                )
                                .disabled(self.busy || !target_supported || running)
                                .tooltip(if !target_supported {
                                    "Brazier does not ship a managed prebuilt for this target; build from source instead."
                                } else if update {
                                    "Download and install the newer managed release for this target"
                                } else if installed {
                                    "Download this release again and replace the installed files"
                                } else {
                                    "Install the managed release for this target"
                                })
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.install_runtime_target(
                                        engine,
                                        Some(target_id_for_click.clone()),
                                        force,
                                        cx,
                                    );
                                })),
                            ),
                    );
                if let Some(state) = install_state {
                    if running {
                        target_card = target_card.child(
                            row()
                                .gap_2()
                                .items_center()
                                .child(caption(state.phase.clone(), cx))
                                .when_some(state.percent, |r, percent| {
                                    r.child(caption(format!("{percent:.0}%"), cx))
                                }),
                        );
                        if let Some(percent) = state.percent {
                            target_card = target_card.child(
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .overflow_hidden()
                                    .bg(cx.theme().secondary)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(
                                                (percent / 100.0).clamp(0.0, 1.0) as f32,
                                            ))
                                            .rounded_full()
                                            .bg(cx.theme().primary),
                                    ),
                            );
                        }
                    } else if let Some(error) = &state.error {
                        target_card = target_card.child(
                            caption(format!("Install failed · {error}"), cx)
                                .text_color(cx.theme().danger),
                        );
                    } else if state.done {
                        target_card = target_card.child(caption("Ready", cx));
                    }
                }
                card_div = card_div.child(target_card);
            }
            if let Some(note) = note {
                card_div = card_div.child(caption(note.to_owned(), cx));
            }
            body = body.child(card_div);
        }
        let system_count = rows.iter().filter(|r| r["kind"] == "system").count();
        body = body
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(heading("Detected runtimes"))
                    .when(self.busy || self.manage.loading, |r| r.child(ember::spinner(cx)))
                    .child(
                        ember::toggle("runtime-show-system")
                            .label(format!("Show system runtimes ({system_count})"))
                            .checked(self.manage.system_runtimes)
                            .on_change(cx.listener(|v, on, _, cx| {
                                v.manage.system_runtimes = *on;
                                cx.notify();
                            })),
                    ),
            )
            .child(caption(
                "System runtimes discovered on PATH are hidden by default. Brazier-managed and source-built runtimes are always shown.",
                cx,
            ));
        let visible_rows: Vec<(usize, &Value)> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| self.manage.system_runtimes || r["kind"] != "system")
            .collect();
        if visible_rows.is_empty() {
            body = body.child(caption(
                if rows.is_empty() {
                    "No runtimes detected on this host."
                } else {
                    "Only system runtimes were found; enable Show system runtimes to see them."
                },
                cx,
            ));
        }
        for (i, r) in visible_rows {
            let active = r["active"] == true;
            let rid = text(&r["id"]);
            let del_rid = rid.clone();
            let fork = r["repository"].as_str().filter(|repo| !repo.is_empty());
            let mut details = vec![
                text(&r["kind"]),
                text(&r["target"]),
                text(&r["version"]),
            ];
            details.retain(|part| !part.is_empty());
            if let Some(repo) = fork {
                details.push(repo.trim_start_matches("https://github.com/").to_owned());
            }
            body = body.child(
                section_card(cx)
                    .gap(px(space::XS))
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .items_center()
                            .child(
                                column().flex_1().min_w_0().child(text(&r["label"])).child(
                                    caption(details.join(" · "), cx),
                                ),
                            )
                            .when(active, |r| {
                                r.child(ember::badge("Active", ember::Tone::Success, cx))
                            })
                            .child(
                                control(
                                    ("runtime", i),
                                    if active { "Deactivate" } else { "Activate" },
                                    false,
                                    cx,
                                )
                                .self_center()
                                .disabled(self.busy || self.manage.loading)
                                .on_click(cx.listener({
                                    let rid = rid.clone();
                                    move |v, _, _, cx| {
                                        if v.busy {
                                            return;
                                        }
                                        v.start(Job::Work(A::Runtime(rid.clone(), active)));
                                        cx.notify();
                                    }
                                })),
                            )
                            .when(!active && r["deletable"] == true, |row_div| {
                                row_div.child(
                                    icon_button(("del-rt", i), Glyph::Trash, "Delete runtime")
                                        .ghost()
                                        .size(px(26.))
                                        .disabled(self.busy || self.manage.loading)
                                        .text_color(cx.theme().muted_foreground)
                                        .on_click(cx.listener(move |v, _, window, cx| {
                                            if v.busy {
                                                return;
                                            }
                                            v.confirm_delete_runtime(del_rid.clone(), window, cx);
                                        })),
                                )
                            }),
                    )
                    .child(caption(text(&r["path"]), cx)),
            );
        }
        body.child(self.vllm_card(cx))
            .child(self.extension_engines_card(cx))
    }

    fn runtime_updates_section(&self, cx: &Context<Self>) -> Div {
        let data = &self.manage.runtime_update_data;
        let updates = entries(&data["data"]);
        if updates.is_empty() && self.manage.runtime_updates.is_none() {
            return div();
        }
        let mut card_div = section_card(cx)
            .child(heading("Source runtime updates"))
            .child(caption(
                "Checks whether source-built runtimes have a newer upstream commit. Pinned commit builds are never flagged.",
                cx,
            ));
        if let Some(checked) = data["checked_at_ms"].as_i64() {
            card_div = card_div.child(caption(
                format!("Last checked · {}", ember::format_datetime_millis(checked)),
                cx,
            ));
        }
        if let Some(summary) = data["summary"].as_object() {
            let mut parts = Vec::new();
            for (key, label) in [
                ("update_available", "updates available"),
                ("up_to_date", "up to date"),
                ("pinned", "pinned"),
                ("errors", "errors"),
            ] {
                if let Some(count) = summary.get(key).and_then(Value::as_u64) {
                    parts.push(format!("{count} {label}"));
                }
            }
            if !parts.is_empty() {
                card_div = card_div.child(caption(parts.join(" · "), cx));
            }
        }
        if updates.is_empty() {
            card_div = card_div.child(caption(
                "No source-built runtimes to check. Managed installs report update status on each target card.",
                cx,
            ));
        }
        for (i, update) in updates.iter().enumerate() {
            let pinned = update["pinned"] == true;
            let available = update["update_available"] == true;
            let up_to_date = update["up_to_date"] == true;
            let error = update["error"].as_str().filter(|error| !error.is_empty());
            let (label, tone) = if error.is_some() {
                ("Check failed", ember::Tone::Danger)
            } else if available {
                ("Update available", ember::Tone::Warning)
            } else if pinned {
                ("Pinned commit", ember::Tone::Neutral)
            } else if up_to_date {
                ("Up to date", ember::Tone::Success)
            } else {
                ("Checked", ember::Tone::Neutral)
            };
            let engine = text(&update["engine"]);
            let repository = text(&update["repository"]);
            let revision = text(&update["revision"]);
            let update_label = text(&update["label"]);
            let mut row_div = card(cx, 8.)
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(
                            ember::ellipsis(("runtime-update-label", i), update_label, cx)
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(ember::badge(label, tone, cx)),
                )
                .child(caption(
                    format!(
                        "{engine} · {revision} · {}",
                        if repository.is_empty() {
                            "repository unknown"
                        } else {
                            repository.as_str()
                        }
                    ),
                    cx,
                ));
            let current = update["current_commit"]
                .as_str()
                .filter(|commit| !commit.is_empty());
            let upstream = update["upstream_commit"]
                .as_str()
                .filter(|commit| !commit.is_empty());
            if current.is_some() || upstream.is_some() {
                row_div = row_div.child(caption(
                    format!(
                        "Built commit {} · Upstream {}",
                        current.unwrap_or("unknown"),
                        upstream.unwrap_or("unknown")
                    ),
                    cx,
                ));
            }
            if let Some(error) = error {
                row_div =
                    row_div.child(caption(error.to_owned(), cx).text_color(cx.theme().danger));
            }
            let engine_for_click = engine.clone();
            let repo_for_click = repository.clone();
            let revision_for_click = revision.clone();
            let name_for_click = update["label"].as_str().map(str::to_owned);
            row_div = row_div.child(
                control(("runtime-rebuild", i), "Rebuild this source", false, cx)
                    .disabled(self.busy || engine.is_empty() || repository.is_empty())
                    .tooltip(
                        "Open Build from source prefilled with this runtime's repository and revision",
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.prefill_build(
                            &engine_for_click,
                            &repo_for_click,
                            &revision_for_click,
                            name_for_click.as_deref(),
                            w,
                            cx,
                        );
                    })),
            );
            card_div = card_div.child(row_div);
        }
        card_div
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
        details
    }

    fn catalog_engine(&self) -> &'static str {
        if discover_engine_supported_for(self.manage.discover_engine, &self.manage.hardware) {
            self.manage.discover_engine
        } else {
            "llama.cpp"
        }
    }

    fn hub_catalog(&self, short: bool, cx: &Context<Self>) -> Stateful<Div> {
        let engine = self.catalog_engine();
        let hits = entries(&self.manage.discover_results["data"]);
        let mut rows = if self.manage.discover_for_engine == engine {
            (0..hits.len())
                .filter(|&i| !self.manage.hub_public || hits[i]["gated"] != true)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if self.manage.hub_popular {
            rows.sort_by_key(|&i| {
                std::cmp::Reverse(hits[i]["downloads"].as_u64().unwrap_or_default())
            });
        }
        // Keep search and access controls in the same scrolling surface as
        // model cards. A focused input must survive scrolling off screen.
        let scroll = &self.manage.discover_scroll;
        if scroll.item_count() != rows.len() + 1 {
            scroll.reset_with_uniform_height(rows.len() + 1, px(106.));
            scroll.splice_focusable(0..1, [Some(self.manage.discover_header_focus.clone())]);
        }
        let render = cx.processor(move |view, index: usize, _, cx| {
            let row = column().w_full().items_center();
            if index == 0 {
                let header = view
                    .workspace_panel_contents(cx, |body| {
                        view.discover_panel(body, rows.len(), short, cx)
                    })
                    .when(short, |panel| panel.pt_3().gap_2());
                return row
                    .track_focus(&view.manage.discover_header_focus)
                    .child(header.pb_3())
                    .into_any_element();
            }
            let i = index - 1;
            let Some(model) = rows
                .get(i)
                .and_then(|&source| entries(&view.manage.discover_results["data"]).get(source))
            else {
                return row.into_any_element();
            };
            let card = view.hub_catalog_item(i, model, engine, cx);
            row.child(column().w_full().max_w(px(868.)).px_6().pb_2().child(card))
                .into_any_element()
        });
        column()
            .id(self.page.label())
            .min_h_0()
            .flex_1()
            .w_full()
            .child(
                gpui_kit::list(scroll.clone(), render)
                    .min_h_0()
                    .flex_1()
                    .w_full(),
            )
    }

    fn discover_panel(
        &self,
        mut body: Stateful<Div>,
        count: usize,
        short: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let source = self.manage.discover_source;
        body = body.when(short, |body| body.gap_2()).child(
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
        let engine = self.catalog_engine();
        let mut eng_row = row().gap_1().flex_wrap();
        for (ei, &(eng_id, eng_label)) in manage_extras::DISCOVER_ENGINES.iter().enumerate() {
            if !discover_engine_supported_for(eng_id, &self.manage.hardware) {
                continue;
            }
            eng_row = eng_row.child(
                ember::choice_button(("disc-eng", ei), eng_label, engine == eng_id, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.discover_set_engine(eng_id, cx);
                    })),
            );
        }
        let is_sdcpp = engine == "stable-diffusion.cpp";
        let engine_help = match engine {
            "llama.cpp" => "Choose a model version that fits this host’s memory.",
            "whisper.cpp" => "Whisper GGML/GGUF speech recognition models for whisper.cpp.",
            "mlx-lm" => "MLX text models for Apple Silicon.",
            "mlx-vlm" => "MLX vision-language models for Apple Silicon.",
            "streaming-asr" => "Streaming speech recognition models.",
            "stable-diffusion.cpp" => {
                "Curated image and video model bundles for stable-diffusion.cpp."
            }
            "vllm-omni" => "vLLM-Omni multimodal and realtime voice models.",
            "fish-mlx" => "Fish Audio MLX realtime voice models.",
            _ => "",
        };
        let searching = self.manage.discover_loading;
        let mut card_div = section_card(cx)
            .when(short, |c| c.py_3().gap_2())
            .when(!short, |c| {
                c.child(heading(if is_sdcpp {
                    "Stable Diffusion models"
                } else {
                    "Search Hugging Face"
                }))
            })
            .child(eng_row)
            .when(
                !engine_help.is_empty() && (!short || engine != "llama.cpp"),
                |c| c.child(hint(engine_help, cx)),
            );
        if !is_sdcpp {
            let query = self.fields.search.read(cx).value().trim().to_owned();
            card_div = card_div
                .child(
                    div()
                        .capture_key_down(cx.listener(|v, event: &KeyDownEvent, w, cx| {
                            let key = &event.keystroke;
                            if key.key == "enter"
                                && !key.modifiers.shift
                                && !key.modifiers.alt
                                && !v.fields.search.read(cx).is_composing()
                                && !v.busy
                            {
                                w.prevent_default();
                                cx.stop_propagation();
                                let q = v.fields.search.read(cx).value().trim().to_owned();
                                if !q.is_empty() && !event.is_held {
                                    v.discover_load(q, cx);
                                }
                            }
                        }))
                        .child(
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
                                .disabled(self.busy || query.is_empty())
                                .on_click(cx.listener(|v, _, _, cx| {
                                    let q = v.fields.search.read(cx).value().trim().to_owned();
                                    v.discover_load(q, cx);
                                })),
                        )
                        .child(
                            control("trending-hub", "Browse Trending", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(move |v, _, window, cx| {
                                    v.fields
                                        .search
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    v.discover_load(String::new(), cx);
                                })),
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
                        .when(searching, |r| {
                            r.child(ember::spinner(cx))
                                .child(caption("Searching Hugging Face…", cx))
                        }),
                );
        }
        body = body.child(card_div).child(self.hf_token_card(cx)).when(
            !self.manage.access_requests.is_empty() || self.manage.access_error.is_some(),
            |body| body.child(self.hf_access_requests_card(cx)),
        );
        if engine == "llama.cpp"
            && let Some(state) = self.manage.runtime_installs.get("llama.cpp:selected")
            && (state.running || state.error.is_some())
        {
            let mut progress = row().gap_2().items_center();
            if state.running {
                progress = progress.child(ember::spinner(cx));
            }
            progress = progress.child(caption(
                if state.running {
                    format!("Preparing llama.cpp runtime · {}", state.phase)
                } else {
                    format!(
                        "Download is queued, but the runtime was not installed yet: {}",
                        state.error.as_deref().unwrap_or("install failed")
                    )
                },
                cx,
            ));
            body = body.child(if state.error.is_some() {
                progress.child(task(
                    "discover-open-runtimes",
                    "Open Runtimes",
                    A::Visit(Page::Runtimes),
                    cx,
                ))
            } else {
                progress
            });
        }
        if let Some(error) = &self.manage.discover_error {
            body = body.child(
                crate::ember::notice_kind(
                    format!("Could not search Hugging Face: {error}"),
                    crate::ember::NoticeKind::Error,
                    cx,
                )
                .child(control("retry-discover", "Retry", false, cx).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.discover_load(v.manage.discover_query.clone(), cx);
                    }),
                )),
            );
        }
        if is_sdcpp {
            return body.child(self.sdcpp_panel(cx));
        }
        let has_results = self.manage.discover_for_engine == engine
            && self.manage.discover_results["data"].is_array();
        if !has_results && self.manage.discover_error.is_some() {
            return body;
        }
        if !has_results || (searching && count == 0) {
            body = body.child(if searching {
                ember::loading("Loading models…", cx)
            } else {
                ember::empty_state(
                    Glyph::CircleArrowDown,
                    "Search or browse models",
                    "Search Hugging Face above or browse trending models for the selected engine.",
                    cx,
                )
            });
            return body;
        }
        if count == 0 {
            return body.child(if !self.manage.discover_query.is_empty() {
                let query = self.manage.discover_query.clone();
                ember::empty_state(
                    Glyph::Search,
                    "No matching models",
                    format!(
                        "No models matched “{query}”. Try a different name or author, or remove the public-only filter."
                    ),
                    cx,
                )
            } else {
                ember::empty_state(
                    Glyph::CircleArrowDown,
                    "No suggested models",
                    "Nothing is trending for this engine right now. Try a search or another engine.",
                    cx,
                )
            });
        }
        body.child(caption(
            if !self.manage.discover_query.is_empty() {
                let noun = if count == 1 { "result" } else { "results" };
                format!("{count} {noun} for “{}”", self.manage.discover_query)
            } else {
                format!("Suggested · popular & recent · {count}")
            },
            cx,
        ))
    }

    // If an expansion would be below the fold, keep the selected model
    // together with its details. Row zero contains the search controls.
    fn reveal_hub_details(&self, index: usize) {
        let scroll = &self.manage.discover_scroll;
        let item_ix = index + 1;
        if let Some(row) = scroll.bounds_for_item(item_ix)
            && row.bottom() + px(220.) > scroll.viewport_bounds().bottom()
        {
            scroll.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
    }

    fn hub_catalog_item(
        &self,
        i: usize,
        model: &Value,
        engine: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let repo = text(&model["id"]);
        let expanded = self.manage.hub_expanded.as_deref() == Some(repo.as_str());
        let loading_files = self.manage.hub_files_loading.as_deref() == Some(repo.as_str());
        let file_engine = matches!(engine, "llama.cpp" | "whisper.cpp");
        let toggle_repo = repo.clone();
        let toggle_engine = engine.to_owned();
        let action_label = if loading_files {
            "Loading…".to_owned()
        } else if expanded {
            if file_engine {
                "Hide versions"
            } else {
                "Hide details"
            }
            .to_owned()
        } else if file_engine {
            "Choose version".to_owned()
        } else {
            "Download".to_owned()
        };
        let short_name = names::model_title(&repo);
        let publisher = repo
            .split_once('/')
            .map_or(repo.as_str(), |(owner, _)| owner);
        let description_open = self.manage.description_open.as_deref() == Some(repo.as_str());
        let desc_repo = repo.clone();
        let fit = hub_fit(model);
        let gated = model["gated"] == true;
        let title_row = row()
            .gap_2()
            .flex_wrap()
            .min_w_0()
            .child(
                crate::ember::button(("hub-name", i))
                    .ghost()
                    .cursor_pointer()
                    .px_1()
                    .min_w_0()
                    .accessibility_label(format!("Show model description for {repo}"))
                    .tooltip(format!("{repo} · Show model description"))
                    .child(
                        crate::ember::ellipsis(("hub-name-text", i), short_name, cx)
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .when(description_open, |b| {
                        b.child(Icon::new(Glyph::ChevronDown).small())
                    })
                    .when(!description_open, |b| {
                        b.child(Icon::new(Glyph::ChevronRight).small())
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !description_open {
                            v.reveal_hub_details(i);
                        }
                        v.toggle_hub_description(desc_repo.clone(), cx);
                    })),
            )
            .when(fit != HubFit::Unknown, |r| r.child(hub_fit_badge(fit, cx)))
            .when_some(model["estimated_memory_bytes"].as_u64(), |r, bytes| {
                let basis = if entries(&model["tags"]).iter().any(|tag| tag == "gguf") {
                    "Q4 weights"
                } else {
                    "weights"
                };
                r.child(caption(
                    format!("~{} {basis}", downloads::format_bytes(bytes)),
                    cx,
                ))
            })
            .when(fit == HubFit::Unknown && file_engine, |r| {
                r.child(caption("Choose a version to check fit", cx))
            })
            .when(model["preferred_quantizer"] == true, |r| {
                r.child(ember::badge("Unsloth preferred", ember::Tone::Accent, cx))
            })
            .when(gated, |r| {
                let status = if self.manage.access_loaded {
                    self.manage
                        .access_requests
                        .iter()
                        .find(|request| request["repo_id"] == repo)
                        .and_then(|request| request["status"].as_str())
                } else {
                    model["access"]["status"]
                        .as_str()
                        .or_else(|| model["gated_status"].as_str())
                }
                .unwrap_or("not_requested");
                match status {
                    "granted" => r.child(ember::badge("Access granted", ember::Tone::Success, cx)),
                    "pending" => r.child(ember::badge("Waiting for access", ember::Tone::Info, cx)),
                    "expired" => r.child(ember::badge("Access expired", ember::Tone::Danger, cx)),
                    _ => r.child(ember::badge("Gated", ember::Tone::Warning, cx)),
                }
            })
            .child(hub_capability_icons(&model["capabilities"], cx));
        let mut model_card = card(cx, 10.).p_3().flex().flex_col().gap_2().child(
            row()
                .justify_between()
                .gap_2()
                .items_start()
                .child(
                    column().flex_1().min_w_0().gap_1().child(title_row).child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                crate::ember::ellipsis(
                                    ("hub-repo", i),
                                    format!("by {publisher}"),
                                    cx,
                                )
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground),
                            )
                            .child(caption(
                                format!(
                                    "{} downloads · {} likes",
                                    format_count(model["downloads"].as_u64().unwrap_or_default()),
                                    format_count(model["likes"].as_u64().unwrap_or_default())
                                ),
                                cx,
                            )),
                    ),
                )
                .child(
                    control(("hub-toggle", i), action_label, false, cx)
                        .disabled(self.busy || loading_files)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if !expanded {
                                v.reveal_hub_details(i);
                            }
                            v.toggle_hub_repo(toggle_repo.clone(), &toggle_engine, cx);
                        })),
                ),
        );
        if description_open {
            let loading = self.manage.description_loading.as_deref() == Some(repo.as_str());
            model_card = if loading {
                model_card.child(
                    row()
                        .gap_2()
                        .child(ember::spinner(cx))
                        .child(caption("Loading description…", cx)),
                )
            } else {
                model_card.child(
                    crate::ember::clamped_text(
                        ("hub-desc", i),
                        self.manage
                            .descriptions
                            .get(&repo)
                            .cloned()
                            .unwrap_or_else(|| "No description available.".into()),
                        6,
                        cx,
                    )
                    .text_size(px(12.))
                    .text_color(cx.theme().secondary_foreground),
                )
            };
        }
        if expanded {
            model_card = model_card.child(self.hub_inline_details(&repo, engine, cx));
        }
        model_card
    }

    fn hub_inline_details(&self, repo: &str, engine: &'static str, cx: &Context<Self>) -> Div {
        let mut details = column().gap_2().w_full();
        if let Some(error) = &self.manage.hub_files_error {
            let retry = repo.to_owned();
            return details
                .child(crate::ember::notice_kind(
                    error.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ))
                .child(
                    control("retry-hub-files", "Retry", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.manage.hub_expanded = None;
                            v.toggle_hub_repo(retry.clone(), engine, cx);
                        })),
                );
        }
        let Some(data) = self.manage.hub_files.get(repo) else {
            return details.child(
                row()
                    .gap_2()
                    .child(ember::spinner(cx))
                    .child(caption("Loading repository files and trust details…", cx)),
            );
        };
        let trust = &data["trust"];
        let blocker = |queued| {
            hub_download_blocker(
                queued,
                self.busy,
                trust,
                &self.manage.hf_token_source,
                self.manage.hub_acknowledged.contains(repo),
            )
        };
        details = details.child(self.hub_trust_section(repo, trust, cx));
        if matches!(engine, "llama.cpp" | "whisper.cpp") {
            let supported = |path: &str| {
                let path = path.to_ascii_lowercase();
                if engine == "whisper.cpp" {
                    path.ends_with(".bin") || path.ends_with(".gguf")
                } else {
                    path.ends_with(".gguf")
                }
            };
            let supported_files = entries(&data["data"])
                .iter()
                .filter(|file| supported(&text(&file["path"])))
                .cloned()
                .collect::<Vec<_>>();
            let groups = quant::sort_quant_groups(
                quant::group_quants(&supported_files),
                &data["hardware"],
            );
            if groups.is_empty() {
                details = details.child(caption("No compatible model files found.", cx));
            } else {
                let preferred = data["preferred_filename"].as_str();
                let projector = data["projector_filename"]
                    .as_str()
                    .filter(|filename| !filename.is_empty());
                let draft = data["draft_filename"]
                    .as_str()
                    .filter(|filename| !filename.is_empty());
                if projector.is_some() || draft.is_some() {
                    let mut capabilities = column().gap_1();
                    if projector.is_some() {
                        let label = "Image input";
                        let repo_key = repo.to_owned();
                        capabilities = capabilities.child(
                            crate::ember::toggle(format!("hub-projector-{repo}"))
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
                    if draft.is_some() {
                        let label = "Faster decoding";
                        let repo_key = repo.to_owned();
                        capabilities = capabilities.child(
                            crate::ember::toggle(format!("hub-draft-{repo}"))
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
                    details = details.child(capabilities);
                }
                for (index, group) in groups.into_iter().enumerate() {
                    let name = quant::quant_group_name(&group);
                    let lower_name = name.to_lowercase();
                    let is_projector = lower_name.contains("mmproj");
                    let is_draft = !is_projector && downloads::is_draft_file(name);
                    let is_preferred = preferred.is_some_and(|preferred| {
                        group.files.iter().any(|file| {
                            file == preferred || file.ends_with(&format!("/{preferred}"))
                        })
                    });
                    let title = if is_projector {
                        "Image input".to_owned()
                    } else if is_draft {
                        "Faster decoding".to_owned()
                    } else {
                        let name = names::model_title(repo);
                        if is_preferred {
                            format!("{name} · preferred")
                        } else {
                            name
                        }
                    };
                    let fit = quant::generation_fit(group.size, &data["hardware"]);
                    let mut details_line = vec![quant::variant_label(repo, &group)];
                    if let Some(size) = group.size {
                        details_line.push(downloads::format_bytes(size));
                    }
                    let mut download_files = group.files.clone();
                    if !is_projector && !is_draft {
                        if let Some(projector) = projector
                            .filter(|_| !self.manage.hub_skip_projector.contains(repo))
                            && !download_files.iter().any(|file| file == projector)
                        {
                            download_files.push(projector.to_owned());
                        }
                        if let Some(draft) =
                            draft.filter(|_| !self.manage.hub_skip_draft.contains(repo))
                            && !download_files.iter().any(|file| file == draft)
                        {
                            download_files.push(draft.to_owned());
                        }
                    }
                    let queued = group
                        .files
                        .iter()
                        .any(|file| file_queued(&self.downloads, repo, file));
                    let blocked = blocker(queued);
                    let label = if queued {
                        "Queued".to_owned()
                    } else if is_projector || is_draft {
                        "Add capability".to_owned()
                    } else {
                        "Download".to_owned()
                    };
                    let engine_owned: &'static str = engine;
                    let repo_owned = repo.to_owned();
                    let files_owned = download_files.clone();
                    let mut title_row = row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(title));
                    if !is_projector && !is_draft {
                        title_row = title_row.child(quant_fit_badge(fit, cx));
                    }
                    if queued {
                        title_row = title_row.child(ember::spinner(cx));
                    }
                    details = details.child(
                        card(cx, 10.).p_2().flex().flex_col().gap_1().child(
                            row()
                                .justify_between()
                                .gap_2()
                                .child(
                                    column()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(title_row)
                                        .child(caption(details_line.join(" · "), cx)),
                                )
                                .child(
                                    control(("hub-quant", index), label, false, cx)
                                        .tooltip(blocked.unwrap_or("Download this version to the host"))
                                        .disabled(blocked.is_some())
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if v.busy {
                                                return;
                                            }
                                            v.start(Job::Work(A::ModelManage(
                                                requests::Edit::HubDownload(
                                                    repo_owned.clone(),
                                                    engine_owned,
                                                    files_owned.clone(),
                                                ),
                                            )));
                                            if engine_owned == "llama.cpp" {
                                                v.install_runtime_target(
                                                    "llama.cpp",
                                                    None,
                                                    false,
                                                    cx,
                                                );
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                    );
                }
            }
        } else {
            let queued = repo_queued(&self.downloads, repo);
            let blocked = blocker(queued);
            let repo_owned = repo.to_owned();
            let engine_owned: &'static str = engine;
            details = details.child(
                card(cx, 10.)
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(match engine {
                                                "mlx-lm" | "mlx-vlm" => "Full MLX snapshot",
                                                "streaming-asr" => "Streaming ASR snapshot",
                                                "vllm-omni" | "fish-mlx" => "Voice model snapshot",
                                                _ => "Full snapshot",
                                            }),
                                    )
                                    .child(caption(
                                        "Downloads config, tokenizer, and weights. The host detects the exact model type from the repository config.",
                                        cx,
                                    )),
                            )
                            .child(
                                control(
                                    "hub-snapshot-download",
                                    if queued { "Queued" } else { "Download" },
                                    true,
                                    cx,
                                )
                                .tooltip(blocked.unwrap_or("Download this snapshot to the host"))
                                .disabled(blocked.is_some())
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if v.busy {
                                        return;
                                    }
                                    v.start(Job::Work(A::ModelManage(
                                        requests::Edit::HubDownload(
                                            repo_owned.clone(),
                                            engine_owned,
                                            Vec::new(),
                                        ),
                                    )));
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }
        details
    }

    fn hub_trust_section(&self, repo: &str, trust: &Value, cx: &Context<Self>) -> Div {
        let requires_ack = trust["requires_acknowledgement"] == true;
        let gated = trust["gated"] == true;
        let remote_code = trust["remote_code"] == true;
        let acknowledged = self.manage.hub_acknowledged.contains(repo);
        let mut card_div = card(cx, 10.)
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .bg(cx.theme().group_box.opacity(0.5));
        if let Some(license) = trust["license"]
            .as_str()
            .filter(|license| !license.is_empty())
        {
            card_div = card_div.child(caption(format!("License · {license}"), cx));
        } else if requires_ack {
            card_div = card_div.child(caption(
                "License details are available on the model page.",
                cx,
            ));
        }
        if remote_code {
            card_div = card_div.child(caption(
                "This repository includes Python or Transformers files. Brazier downloads weights only. Do not run untrusted code from the Hub.",
                cx,
            ));
        }
        if gated {
            let message = if self.manage.hf_token_source == "none" {
                "This model requires access. Accept the license on the model page, then open Hugging Face token above to save a read token."
            } else {
                "This gated model needs access approval on Hugging Face before download can succeed."
            };
            card_div = card_div.child(crate::ember::notice_kind(
                message,
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        let model_url = format!("https://huggingface.co/{repo}");
        let license_url = trust["url"]
            .as_str()
            .or_else(|| trust["model_url"].as_str())
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| model_url.clone());
        let repo_for_open = repo.to_owned();
        let mut links = row()
            .gap_2()
            .flex_wrap()
            .child(
                control(
                    format!("hub-open-repo-{repo}"),
                    "Open model page",
                    false,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.open_url(&model_url);
                    if gated {
                        v.add_access_request(repo_for_open.clone(), cx);
                    }
                })),
            );
        if !license_url.is_empty() {
            let href = license_url.clone();
            links = links.child(
                control(
                    format!("hub-open-license-{repo}"),
                    "License & files",
                    false,
                    cx,
                )
                .on_click(move |_, _, cx| cx.open_url(&href)),
            );
        }
        if gated && self.manage.hf_token_source == "none" {
            links = links.child(
                control("hub-create-token", "Create a token", false, cx).on_click(
                    |_, _, cx| cx.open_url("https://huggingface.co/settings/tokens"),
                ),
            );
        }
        card_div = card_div.child(links);
        if requires_ack {
            let ack_repo = repo.to_owned();
            card_div = card_div.child(
                crate::ember::toggle(format!("hub-ack-{repo}"))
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
        }
        card_div
    }

    fn hf_access_requests_card(&self, cx: &Context<Self>) -> Div {
        let requests = &self.manage.access_requests;
        let mut card_div = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(heading("Model access"))
                            .when(!requests.is_empty(), |r| {
                                r.child(ember::badge(
                                    format!("{}", requests.len()),
                                    ember::Tone::Neutral,
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        row()
                            .gap_1()
                            .child(
                                control(
                                    "files-check-hf-access",
                                    if self.manage.access_loading {
                                        "Checking…"
                                    } else {
                                        "Check access"
                                    },
                                    false,
                                    cx,
                                )
                                .disabled(self.manage.access_loading || self.busy)
                                .on_click(cx.listener(
                                    |v, _, _, cx| {
                                        v.check_access_request(None, cx);
                                    },
                                )),
                            )
                            .child(
                                control("refresh-hf-access", "Refresh", false, cx)
                                    .disabled(self.manage.access_loading || self.busy)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.load_access_requests(cx);
                                    })),
                            ),
                    ),
            )
            .child(caption(
                "Accept the terms on Hugging Face. The host checks for access automatically.",
                cx,
            ));
        if let Some(error) = &self.manage.access_error {
            card_div = card_div.child(crate::ember::notice_kind(
                error.clone(),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        if self.manage.access_loading && requests.is_empty() {
            card_div = card_div.child(
                row()
                    .gap_2()
                    .child(ember::spinner(cx))
                    .child(caption("Checking saved requests…", cx)),
            );
        } else if requests.is_empty() && self.manage.access_loaded {
            card_div = card_div.child(caption(
                "No gated models are being watched. Choose a gated model below to request access.",
                cx,
            ));
        }
        for (i, request) in requests.iter().enumerate() {
            let repo = text(&request["repo_id"]);
            let granted = request["granted"] == true;
            let expired = request["expired"] == true;
            let status_tone = if granted {
                ember::Tone::Success
            } else if expired {
                ember::Tone::Danger
            } else {
                ember::Tone::Info
            };
            let status_text = if granted {
                "Access granted — install now".to_owned()
            } else if expired {
                "Checking stopped — request access again".to_owned()
            } else {
                match request["checks_left"].as_u64() {
                    Some(1) => "Waiting · 1 check left".into(),
                    Some(n) => format!("Waiting · {n} checks left"),
                    None => "Waiting for access".into(),
                }
            };
            let model_url = format!("https://huggingface.co/{repo}");
            let open_label = if granted {
                "Open model"
            } else {
                "Request access"
            };
            let repo_for_add = repo.clone();
            let repo_for_check = repo.clone();
            let repo_for_remove = repo.clone();
            card_div = card_div.child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                crate::ember::ellipsis(("access-repo", i), repo.clone(), cx)
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .child(row().child(ember::badge(status_text, status_tone, cx)))
                            .when_some(
                                request["last_checked_at"].as_u64().filter(|&at| at > 0),
                                |c, at| {
                                    c.child(caption(
                                        format!(
                                            "Last checked · {}",
                                            ember::format_datetime_secs(at as i64)
                                        ),
                                        cx,
                                    ))
                                },
                            ),
                    )
                    .child(control(("access-open", i), open_label, false, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            cx.open_url(&model_url);
                            if !v.manage.access_requests.iter().any(|request| {
                                request["repo_id"] == repo_for_add.as_str()
                                    && request["granted"] == true
                            }) {
                                v.add_access_request(repo_for_add.clone(), cx);
                            }
                        }),
                    ))
                    .when(!granted && !expired, |r| {
                        r.child(
                            control(("access-check", i), "Check now", false, cx)
                                .disabled(self.manage.access_loading || self.busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.check_access_request(Some(repo_for_check.clone()), cx);
                                })),
                        )
                    })
                    .child(
                        icon_button(("access-remove", i), Glyph::X, "Remove from waiting list")
                            .ghost()
                            .size(px(24.))
                            .disabled(self.manage.access_loading || self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.remove_access_request(repo_for_remove.clone(), cx);
                            })),
                    ),
            );
        }
        card_div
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
        let data = if self.panel["data"].is_array() {
            &self.panel
        } else {
            self.manage.hub_files.get(repo).unwrap_or(&self.panel)
        };
        let mut content = body
            .child(task(
                "back-hub",
                "Back to Discovery",
                A::Visit(Page::Discover),
                cx,
            ))
            .child(
                section_card(cx)
                    .child(heading(names::model_title(repo)))
                    .child(caption("Choose a version by size and memory fit.", cx)),
            );
        if data["trust"]["gated"] == true && self.manage.hf_token_source == "none" {
            content = content.child(self.hf_token_card(cx));
        }
        if data["data"].is_array() {
            let files = entries(&data["data"])
                .iter()
                .filter(|file| {
                    let path = text(&file["path"]).to_ascii_lowercase();
                    if engine == "whisper.cpp" {
                        path.ends_with(".bin") || path.ends_with(".gguf")
                    } else {
                        path.ends_with(".gguf")
                    }
                })
                .cloned()
                .collect::<Vec<_>>();
            let groups = quant::sort_quant_groups(quant::group_quants(&files), &data["hardware"]);
            content = content.child(self.hub_trust_section(repo, &data["trust"], cx));
            if groups.is_empty() {
                content = content.child(caption("No compatible model files found.", cx));
            }
            for (index, group) in groups.into_iter().enumerate() {
                let name = names::model_title(repo);
                let variant = quant::variant_label(repo, &group);
                let fit = quant::generation_fit(group.size, &data["hardware"]);
                let queued = group
                    .files
                    .iter()
                    .any(|file| file_queued(&self.downloads, repo, file));
                let blocked = hub_download_blocker(
                    queued,
                    self.busy,
                    &data["trust"],
                    &self.manage.hf_token_source,
                    self.manage.hub_acknowledged.contains(repo),
                );
                content = content.child(
                    card(cx, 10.)
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .items_center()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(name.to_owned()))
                                .child(quant_fit_badge(fit, cx))
                                .child(caption(
                                    match group.size {
                                        Some(size) => format!(
                                            "{} · {}",
                                            variant,
                                            downloads::format_bytes(size)
                                        ),
                                        None => variant,
                                    },
                                    cx,
                                )),
                        )
                        .child(
                            control(
                                ("hub-quant-page", index),
                                if queued { "Queued" } else { "Download" },
                                false,
                                cx,
                            )
                            .tooltip(blocked.unwrap_or("Download this version to the host"))
                            .disabled(blocked.is_some())
                            .on_click(cx.listener({
                                let repo = repo.to_owned();
                                let files = group.files.clone();
                                move |v, _, _, cx| {
                                    if v.busy {
                                        return;
                                    }
                                    v.start(Job::Work(A::ModelManage(
                                        requests::Edit::HubDownload(
                                            repo.clone(),
                                            engine,
                                            files.clone(),
                                        ),
                                    )));
                                    if engine == "llama.cpp" {
                                        v.install_runtime_target("llama.cpp", None, false, cx);
                                    }
                                    cx.notify();
                                }
                            })),
                        ),
                );
            }
        } else if self.manage.hub_files.contains_key(repo) {
            content = content.child(self.hub_inline_details(repo, engine, cx));
        }
        content
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum HubFit {
    Fits,
    Tight,
    TooLarge,
    Unknown,
}

pub(crate) fn discover_engine_supported_for(engine: &str, hardware: &Value) -> bool {
    let platform = crate::configure::host_platform_for(hardware);
    match engine {
        "mlx-lm" | "mlx-vlm" | "fish-mlx" => platform == "macos-arm64",
        "vllm-omni" => matches!(platform, "linux-x64" | "linux-arm64"),
        "streaming-asr" => !matches!(platform, "windows-x64" | "windows-arm64"),
        _ => true,
    }
}

pub(super) fn hub_fit(model: &Value) -> HubFit {
    match model["fit"]["level"].as_str() {
        Some("fits") => HubFit::Fits,
        Some("tight") => HubFit::Tight,
        Some("too_large") => HubFit::TooLarge,
        _ => HubFit::Unknown,
    }
}

pub(super) fn hub_fit_label(fit: HubFit) -> &'static str {
    match fit {
        HubFit::Fits => "Fits in memory",
        HubFit::Tight => "Tight fit",
        HubFit::TooLarge => "Too large for this machine",
        HubFit::Unknown => "Memory estimate unavailable",
    }
}

pub(super) fn hub_fit_badge(fit: HubFit, cx: &Context<Desktop>) -> Div {
    let tone = match fit {
        HubFit::Fits => ember::Tone::Success,
        HubFit::Tight => ember::Tone::Warning,
        HubFit::TooLarge => ember::Tone::Danger,
        HubFit::Unknown => ember::Tone::Neutral,
    };
    ember::badge(hub_fit_label(fit), tone, cx)
}

pub(super) fn quant_fit_badge(fit: quant::QuantFit, cx: &Context<Desktop>) -> Div {
    let tone = match fit {
        quant::QuantFit::Gpu | quant::QuantFit::System => ember::Tone::Success,
        quant::QuantFit::Offload => ember::Tone::Warning,
        quant::QuantFit::None => ember::Tone::Danger,
        quant::QuantFit::Unknown => ember::Tone::Neutral,
    };
    ember::badge(quant::fit_label(fit), tone, cx)
}

pub(crate) fn picker_fit(size: Option<u64>, hardware: &Value) -> (&'static str, ember::Tone) {
    if hardware.is_null() || size.is_none() {
        return ("Fit unknown", ember::Tone::Neutral);
    }
    let fit = quant::generation_fit(size, hardware);
    let tone = match fit {
        quant::QuantFit::Gpu | quant::QuantFit::System => ember::Tone::Success,
        quant::QuantFit::Offload => ember::Tone::Warning,
        quant::QuantFit::None => ember::Tone::Danger,
        quant::QuantFit::Unknown => ember::Tone::Neutral,
    };
    (quant::fit_label(fit), tone)
}

fn parts_len(entry: &Value) -> usize {
    entries(&entry["parts"]).len()
}

fn knowledge_kind_label(kind: &str) -> String {
    match kind {
        "wikipedia" => "Wikipedia".to_owned(),
        "kiwix" | "zim" => "Kiwix".to_owned(),
        "packs" | "pack" => "Knowledge pack".to_owned(),
        "folder" | "local" => "Folder".to_owned(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// Whether the library already holds the weights a recommendation would download,
/// including the same file from another publisher's repository. A setup that also
/// builds a runtime is not finished by having the weights alone.
pub(crate) fn recommendation_in_library(models: &[Value], entry: &Value) -> bool {
    if entry["runtime_build"].is_object() {
        return false;
    }
    let Some(file) = entries(&entry["files"])
        .first()
        .and_then(Value::as_str)
        .and_then(|file| file.rsplit('/').next())
        .filter(|file| file.to_ascii_lowercase().ends_with(".gguf"))
    else {
        return false;
    };
    models.iter().any(|model| {
        model["id"]
            .as_str()
            .and_then(|id| id.rsplit('/').next())
            .is_some_and(|name| name.eq_ignore_ascii_case(file))
    })
}

/// How people name the platform, rather than Rust's target names.
pub(crate) fn platform_label(os: &str, arch: &str) -> String {
    let os_name = match os {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    let arch_name = match (os, arch) {
        ("macos", "aarch64") => "Apple silicon",
        ("macos", "x86_64") => "Intel",
        (_, "aarch64") => "ARM64",
        (_, "x86_64") => "x86-64",
        (_, other) => other,
    };
    [os_name, arch_name]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Groups installed models by what they do: (sort order, title, glyph).
fn library_category(model: &Value) -> (u8, &'static str, Glyph) {
    let id = text(&model["id"]);
    let engine = model["engine"].as_str().unwrap_or_default();
    if id.starts_with("sdcpp-video:") {
        (2, "Video generation", Glyph::Video)
    } else if id.starts_with("sdcpp-") || engine == "stable-diffusion.cpp" {
        (1, "Image generation", Glyph::Image)
    } else if engine == "whisper.cpp" || engine == "streaming-asr" || id.starts_with("whisper") {
        (3, "Speech recognition", Glyph::Mic)
    } else if engine == "vllm-omni" || engine == "fish-mlx" {
        (4, "Voice", Glyph::AudioWaveform)
    } else if crate::panels::chat_model(model) {
        (0, "Language models", Glyph::MessagesSquare)
    } else {
        (5, "Other", Glyph::Box)
    }
}

pub(crate) fn hub_capability_icons(caps: &Value, cx: &Context<Desktop>) -> Div {
    capability_icons(caps, false, cx)
}

/// Capability glyphs shared by the hub, model picker and library. With
/// `only_active`, unsupported capabilities are omitted instead of dimmed.
pub(crate) fn capability_icons(caps: &Value, only_active: bool, cx: &Context<Desktop>) -> Div {
    let accepts = |kind: &str| {
        entries(&caps["input_modalities"])
            .iter()
            .any(|mode| mode == kind)
    };
    let outputs = |kind: &str| {
        entries(&caps["output_modalities"])
            .iter()
            .any(|mode| mode == kind)
    };
    let flags = [
        (
            Glyph::Image,
            accepts("image") || caps["vision"] == true || caps["image_generation"] == true,
            "images",
        ),
        (
            Glyph::Video,
            accepts("video") || caps["video_generation"] == true || outputs("video"),
            "video",
        ),
        (
            Glyph::Mic,
            accepts("audio")
                || caps["audio"] == true
                || !caps["audio_input"].is_null()
                || outputs("audio"),
            "audio",
        ),
        (
            Glyph::Brain,
            caps["reasoning"] == true
                || entries(&caps["reasoning_modes"])
                    .iter()
                    .any(|mode| mode == "on" || mode == "budget"),
            "reasoning",
        ),
        (
            Glyph::Wrench,
            caps["tools"] == true,
            "tool calling",
        ),
    ];
    let mut row = row().gap_1().items_center();
    for (glyph, on, label) in flags {
        let _ = label;
        if only_active && !on {
            continue;
        }
        row = row.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded(px(4.))
                .bg(if on {
                    cx.theme().accent
                } else {
                    cx.theme().secondary
                })
                .child(
                    Icon::new(glyph)
                        .with_size(px(11.))
                        .text_color(if on {
                            cx.theme().primary
                        } else {
                            cx.theme().muted_foreground
                        }),
                ),
        );
    }
    row
}

/// Keep the button state and its explanation in sync on both catalog pages.
fn hub_download_blocker(
    queued: bool,
    busy: bool,
    trust: &Value,
    token_source: &str,
    acknowledged: bool,
) -> Option<&'static str> {
    if queued {
        Some("Track progress in Downloads")
    } else if trust["gated"] == true && token_source == "none" {
        Some("Add a Hugging Face token with access to this model")
    } else if trust["requires_acknowledgement"] == true && !acknowledged {
        Some("Review the repository details and confirm above")
    } else if busy {
        Some("Wait for the current operation to finish")
    } else {
        None
    }
}

pub(super) fn file_queued(jobs: &[Value], repo: &str, file: &str) -> bool {
    jobs.iter().any(|job| {
        downloads::is_open_job(job)
            && job["kind"] != "runtime-build"
            && job["repo_id"].as_str() == Some(repo)
            && job["filename"].as_str() == Some(file)
    })
}

pub(super) fn repo_queued(jobs: &[Value], repo: &str) -> bool {
    jobs.iter().any(|job| {
        downloads::is_open_job(job)
            && job["kind"] != "runtime-build"
            && job["repo_id"].as_str() == Some(repo)
    })
}

fn engine_display_label(engine: &str) -> String {
    match engine {
        "mlx-lm" => "MLX · text".into(),
        "mlx-vlm" => "MLX · vision".into(),
        "llama.cpp" => "GGUF · llama.cpp".into(),
        "whisper.cpp" => "ASR · whisper.cpp".into(),
        "streaming-asr" => "ASR · streaming".into(),
        "stable-diffusion.cpp" => "Generation · stable-diffusion.cpp".into(),
        "vllm-omni" => "Voice · vLLM-Omni".into(),
        "fish-mlx" => "Voice · Fish MLX".into(),
        "vllm" => "vLLM".into(),
        "remote" => "Remote".into(),
        other => other.to_owned(),
    }
}

fn model_folder_key(model: &Value) -> Option<String> {
    let id = text(&model["id"]);
    if let Some(rest) = id.strip_prefix("gguf-ext:") {
        let (index, path) = rest.split_once(':')?;
        let dir = path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        return Some(format!("gguf-ext:{index}:{dir}"));
    }
    if let Some(path) = id.strip_prefix("gguf:") {
        let dir = path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        return Some(format!("gguf:{dir}"));
    }
    None
}

fn model_projector_bytes(model: &Value) -> u64 {
    let mut seen = std::collections::HashSet::new();
    entries(&model["projectors"])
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
        .sum()
}

fn model_weight_bytes(model: &Value) -> u64 {
    model["size_bytes"]
        .as_u64()
        .or_else(|| model["bytes"].as_u64())
        .unwrap_or_default()
}

fn library_disk_bytes(models: &[Value]) -> u64 {
    let mut total = 0_u64;
    let mut seen = std::collections::HashSet::new();
    for model in models {
        total = total.saturating_add(model_weight_bytes(model));
        let folder = model_folder_key(model);
        for projector in entries(&model["projectors"]) {
            let key = projector["filename"]
                .as_str()
                .or_else(|| projector["name"].as_str())
                .or_else(|| projector["path"].as_str())
                .unwrap_or_default();
            let dedupe_key = folder
                .as_ref()
                .map(|folder| format!("{folder}/{key}"))
                .unwrap_or_else(|| format!("{}:{key}", text(&model["id"])));
            if key.is_empty() || !seen.insert(dedupe_key) {
                continue;
            }
            total = total.saturating_add(model_projector_bytes(&json!({"projectors":[projector]})));
        }
    }
    total
}

fn is_external_library_model(model: &Value) -> bool {
    let id = text(&model["id"]);
    id.starts_with("gguf-ext:") || id.starts_with("mlx-ext:") || id.starts_with("mlx-vlm-ext:")
}

fn model_disk_bytes(model: &Value) -> u64 {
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



#[cfg(test)]
mod tests {
    use super::{
        file_queued, hub_download_blocker, hub_fit, is_external_library_model, library_disk_bytes,
        model_disk_bytes, recommendation_in_library, repo_queued, HubFit,
    };
    use serde_json::json;

    #[test]
    fn download_explains_each_remaining_step_before_a_transfer_can_start() {
        let trust = json!({"gated": true, "requires_acknowledgement": true});
        let blocked = |queued, busy, token, acknowledged| {
            hub_download_blocker(queued, busy, &trust, token, acknowledged)
        };
        assert!(
            blocked(false, false, "none", false)
                .unwrap()
                .contains("token")
        );
        assert!(
            blocked(false, false, "stored", false)
                .unwrap()
                .contains("confirm")
        );
        assert!(
            blocked(false, true, "environment", true)
                .unwrap()
                .contains("Wait")
        );
        assert!(
            blocked(true, true, "none", false)
                .unwrap()
                .contains("progress")
        );
        assert_eq!(blocked(false, false, "environment", true), None);
        assert_eq!(
            hub_download_blocker(false, false, &json!({}), "none", false),
            None
        );
    }

    #[test]
    fn a_recommendation_counts_as_installed_from_any_publisher() {
        let library = vec![json!({ "id": "gguf:ggml-org/Inkling-GGUF/Inkling-Q8_0.gguf" })];
        let entry = |file: &str| json!({ "repo_id": "bartowski/Inkling-GGUF", "files": [file] });
        assert!(recommendation_in_library(&library, &entry("Inkling-Q8_0.gguf")));
        assert!(recommendation_in_library(&library, &entry("q8/inkling-Q8_0.gguf")));
        assert!(!recommendation_in_library(&library, &entry("Inkling-Q4_K_M.gguf")));
        assert!(!recommendation_in_library(&library, &json!({ "bundle_id": "x" })));
        assert!(!recommendation_in_library(&library, &entry("model.safetensors")));
    }

    #[test]
    fn library_disk_bytes_counts_shared_projectors_once_per_folder() {
        let models = vec![
            json!({
                "id": "gguf:org/model/model-Q4_K_M.gguf",
                "size_bytes": 1000,
                "projectors": [{"filename": "mmproj.gguf", "size_bytes": 250}]
            }),
            json!({
                "id": "gguf:org/model/model-Q8_0.gguf",
                "size_bytes": 2000,
                "projectors": [{"filename": "mmproj.gguf", "size_bytes": 250}]
            }),
            json!({
                "id": "gguf:other/model/model-Q4_K_M.gguf",
                "size_bytes": 500,
                "projectors": [{"filename": "mmproj.gguf", "size_bytes": 250}]
            }),
        ];
        assert_eq!(library_disk_bytes(&models), 1000 + 2000 + 500 + 250 + 250);
        assert_eq!(model_disk_bytes(&models[0]), 1250);
    }

    #[test]
    fn external_models_are_recognized_and_queued_files_match_the_repo() {
        assert!(is_external_library_model(
            &json!({"id": "gguf-ext:0:org/model.gguf"})
        ));
        assert!(!is_external_library_model(
            &json!({"id": "gguf:org/model.gguf"})
        ));
        let jobs = vec![
            json!({"id":"1","status":"downloading","repo_id":"org/model","filename":"a.gguf","kind":"gguf"}),
            json!({"id":"2","status":"completed","repo_id":"org/model","filename":"b.gguf","kind":"gguf"}),
        ];
        assert!(file_queued(&jobs, "org/model", "a.gguf"));
        assert!(!file_queued(&jobs, "org/model", "b.gguf"));
        assert!(repo_queued(&jobs, "org/model"));
        assert!(!repo_queued(&jobs, "org/other"));
    }

    #[test]
    fn hub_fit_maps_daemon_levels() {
        assert_eq!(hub_fit(&json!({"fit":{"level":"fits"}})), HubFit::Fits);
        assert_eq!(hub_fit(&json!({"fit":{"level":"tight"}})), HubFit::Tight);
        assert_eq!(
            hub_fit(&json!({"fit":{"level":"too_large"}})),
            HubFit::TooLarge
        );
        assert_eq!(hub_fit(&json!({})), HubFit::Unknown);
    }
}
