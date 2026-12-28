use super::{
    draft::{self, Attachment, Input as Slot, UploadStatus},
    previews::media_hash,
    state::{GenerationRequest, PromptPreview, field_help},
};
use crate::{
    daemon::checked,
    panels::{entries, supports_media},
    workspace::{Action as A, get},
    *,
};
use anyhow::Context as _;
use base64::Engine as _;
use reqwest::Method;
use serde_json::{Value, json};
use std::path::PathBuf;

const HISTORY_LIMIT: usize = super::requests::HISTORY_PAGE_SIZE;

impl Desktop {
    pub(crate) fn generation_running(&self) -> bool {
        self.generation.running || self.generation.active.is_object()
    }

    pub(crate) fn generation_locked(&self) -> bool {
        self.busy || self.generation_running() || self.generation.stopping
    }

    pub(crate) fn submit_generation(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Generate || self.generation_locked()
            || self.generation.references.upload_blocker().is_some()
        {
            return;
        }
        // A validation error for a new draft must never offer to re-run
        // a previous request with different inputs.
        self.generation.last_request = None;
        let kind = self.generation.kind();
        let prompt = self.fields.generate.read(cx).value().trim().to_owned();
        if prompt.is_empty() {
            self.generation.error = Some("Enter a prompt to generate.".into());
            cx.notify();
            return;
        }
        let model = self.generation.effective_model(&self.panel).to_owned();
        let models = generation_models(&self.panel, &self.models);
        let result = self
            .generation
            .payload(&self.panel, models, &model, prompt, cx);
        match result {
            Ok(body) => {
                self.video_player = None;
                self.stop_video_preview();
                self.generation.history_id = None;
                self.generation.prompt_preview = None;
                self.generation.awaiting_result = true;
                self.generation.fullscreen_image = false;
                self.generation.reset_inspector();
                self.generation.error = None;
                self.generation.preview_error = None;
                self.generation.stopping = false;
                let references = self.generation.references.clone();
                self.generation.last_request = Some(GenerationRequest {
                    kind: kind.into(),
                    model: model.clone(),
                    body: body.clone(),
                    references: references.clone(),
                });
                self.start(Job::Work(A::Generate(
                    kind.into(),
                    model,
                    body,
                    references,
                )));
                if !self.controls.contains_key(&session::JobKind::Generate) && !self.busy {
                    self.generation.error = Some(
                        "Could not start generation. Check the host connection and try again.".into(),
                    );
                }
            }
            Err(error) => self.generation.error = Some(error.to_string()),
        }
        cx.notify()
    }

    pub(crate) fn retry_generation(
        &mut self,
        with_seed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.generation_locked() || self.generation.error.is_none() {
            return;
        }
        let Some(request) = self.generation.last_request.clone() else {
            return;
        };
        if with_seed {
            let Some(seed) = request.body["seed"].as_i64() else {
                // A server-generated random seed is unknown after a failed run.
                return;
            };
            self.generation.lock(seed, window, cx);
        }
        self.generation.error = None;
        self.generation.preview_error = None;
        self.generation.stopping = false;
        self.generation.awaiting_result = true;
        self.generation.history_id = None;
        self.generation.prompt_preview = None;
        self.video_player = None;
        self.start(Job::Work(A::Generate(
            request.kind,
            request.model,
            request.body,
            request.references,
        )));
        cx.notify();
    }

    pub(crate) fn stop_generation(&mut self, cx: &mut Context<Self>) {
        if self.generation.stopping {
            return;
        }
        self.generation.stopping = true;
        self.generation.error = None;
        let mut sent = false;
        if let Some(targets) = self.controls.get(&session::JobKind::Generate) {
            for (_, target) in targets {
                if target.send(Job::Stop).is_ok() {
                    sent = true;
                }
            }
        }
        if !sent && !self.busy {
            self.start(Job::Work(A::CancelGenerate));
            sent = true;
        }
        if !sent {
            self.generation.stopping = false;
            self.status = "No active generation to stop.".into();
        }
        cx.notify();
    }

    fn generation_prompts(&self, cx: &App) -> (String, String) {
        (
            self.fields.generate.read(cx).value().to_string(),
            self.generation.field("negative_prompt").read(cx).value().to_string(),
        )
    }

    fn set_generation_prompts(
        &self,
        (prompt, negative): (String, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fields.generate.update(cx, |field, cx| field.set_value(prompt, window, cx));
        self.generation.field("negative_prompt").update(cx, |field, cx| {
            field.set_value(negative, window, cx);
        });
    }

    fn restore_generation_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.generation_locked() {
            return;
        }
        let Some(preview) = self.generation.prompt_preview.take() else {
            return;
        };
        self.set_generation_prompts(preview.draft, window, cx);
        self.generation.history_id = None;
        self.generation.preview_error = None;
        self.stop_video_preview();
        self.video_player = None;
        self.generation.scroll.set_offset(Default::default());
        self.fields.generate.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn enter_generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.generation_running() {
            return;
        }
        let id = self.generation.history_id.take();
        if let Some(preview) = self.generation.prompt_preview.take() {
            // Both fields belong together. If either changed, preserve the edited pair.
            if self.generation_prompts(cx) == preview.shown {
                self.set_generation_prompts(preview.draft, window, cx);
            }
        } else if let Some(id) = id
            && let Some((_, panel)) = self.page_cache.iter().find(|(page, _)| *page == Page::Generate)
            && let Some(item) = entries(&panel["data"]).iter().find(|item| item["id"] == id)
            && self.generation_prompts(cx) == (history_text(item, "prompt"), history_text(item, "negative_prompt"))
        {
            self.set_generation_prompts(Default::default(), window, cx);
        }
        self.generation.awaiting_result = false;
        self.generation.fullscreen_image = false;
        self.generation.session_results.clear();
        self.generation.scroll.set_offset(Default::default());
    }

    pub(crate) fn new_generation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.generation_locked() {
            return;
        }
        let removed = self.generation.references.clear();
        self.release_attachments(removed);
        self.fields.generate.update(cx, |field, cx| {
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
        self.sidebar_overlay_open = false;
        let state = &mut self.generation;
        state.field("negative_prompt").update(cx, |field, cx| field.set_value("", window, cx));
        state.history_id = None;
        state.prompt_preview = None;
        state.session_results.clear();
        state.awaiting_result = false;
        state.fullscreen_image = false;
        state.reset_inspector();
        state.scroll.set_offset(Default::default());
        state.error = None;
        state.last_request = None;
        state.preview_error = None;
        state.revision += 1;
        self.video_player = None;
        self.stop_video_preview();
        self.preview = None;
    }

    pub(crate) fn generation_history(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        let query = self
            .generation
            .history_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let locked = self.generation_locked();
        let mut list = column()
            .id("generation-history")
            .flex_1()
            .min_h_0()
            .px(px(ember::space::SM))
            .gap(px(ember::space::XS));
        let area = column().id("generation-history-area").flex_1().min_h_0()
            .child(
                ember::sidebar_head()
                    .child(row().child(
                        ember::sidebar_new("new-generation", "New generation", cx)
                            .disabled(locked)
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.new_generation(window, cx);
                                cx.notify();
                            })),
                    ))
                    .child(ember::sidebar_search(
                        &self.generation.history_search,
                        "Search generations",
                        cx,
                    )),
            )
            .child(ember::sidebar_label(
                if query.is_empty() { "Recent" } else { "Search results" }, cx,
            ));
        if rows.is_empty() {
            self.generation.history_list.scroll.reset(0);
            if self.loading_page == Some(Page::Generate) {
                return area.child(list.child(div().px(px(ember::space::SM)).child(crate::ember::loading("Loading generations…", cx))));
            }
            return area.child(list.child(ember::sidebar_empty(
                "No generations yet",
                "Your creations will appear here.",
                cx,
            )));
        }
        let has_more = history_has_more(&self.panel, rows.len());
        let sources = (!query.is_empty()).then(|| self.generation_history_sources(&query));
        let count = sources.as_ref().map_or(rows.len(), Vec::len);
        if count == 0 {
            self.generation.history_list.scroll.reset(0);
            list = list
                .child(ember::sidebar_empty(
                    if has_more { "No matches in loaded history" } else { "No matches" },
                    "Search by prompt, model, file name, type or seed.",
                    cx,
                ))
                .child(
                    control("clear-history-search", "Clear search", false, cx).on_click(
                        cx.listener(|v, _, window, cx| {
                            v.generation.history_list.reset();
                            v.generation.history_search.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                                input.focus(window, cx);
                            });
                            cx.notify();
                        }),
                    ),
                );
        } else {
            list = list.child(self.generation.history_list.rows(count, move |view, index, cx| {
                let source = sources.as_ref().map_or(index, |indices| indices[index]);
                view.request_history_thumbnail(source, cx);
                let Some(item) = entries(&view.panel["data"]).get(source) else {
                    return div().into_any_element();
                };
                view.generation_history_row(source, item, cx)
            }, cx));
            if !query.is_empty() {
                list = list.child(crate::panels::history_hint(
                    &self.generation.history_search, count, window, cx,
                ));
            }
        }
        if has_more {
            let label = if self.generation.history_loading_more {
                "Loading history…".to_owned()
            } else if let Some(total) = history_total(&self.panel) {
                format!("Load more ({}/{total})", rows.len())
            } else {
                "Load more".to_owned()
            };
            list = list.child(
                control("load-more-history", label, false, cx)
                    .disabled(self.generation.history_loading_more)
                    .on_click(cx.listener(|v, _, _, cx| v.load_more_generation_history(cx))),
            );
        }
        area.child(list)
    }

    pub(crate) fn generation_history_sources(&self, query: &str) -> Vec<usize> {
        entries(&self.panel["data"]).iter().enumerate()
            .filter_map(|(i, item)| history_matches(item, query).then_some(i))
            .collect()
    }

    fn generation_history_item(&self, id: &str) -> Option<&Value> {
        entries(&self.panel["data"]).iter().find(|item| item["id"] == id)
    }

    pub(crate) fn open_generation_history(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.generation_locked() {
            return;
        }
        if let Some(item) = self.generation_history_item(id).cloned() {
            self.select_generation(&item, window, cx);
            cx.notify();
        }
    }

    fn generation_history_row(&self, i: usize, item: &Value, cx: &Context<Self>) -> AnyElement {
        let locked = self.generation_locked();
        let prompt = if history_text(item, "prompt").trim().is_empty() {
            "Untitled generation".to_owned()
        } else {
            history_text(item, "prompt")
        };
        let negative = history_text(item, "negative_prompt");
        let date = history_date(item);
        let tooltip = history_tooltip(item);
        let id = text(&item["id"]);
        let open = id.clone();
        let current = self.generation.history_list.selected.as_ref().or(self.generation.history_id.as_ref());
        let active = current == Some(&id);
        let hover = format!("generation-history-hover-{i}");
        let shade = crate::ember::sidebar_row_shade(active, cx);
        row()
                .id(("generation-history-row", i))
                .group(hover.clone())
                .relative()
                .gap(px(ember::space::XS))
                .w_full()
                .items_start()
                .child(
                    crate::ember::button(("generation-history", i))
                        .ghost()
                        .h_auto()
                        .flex_1()
                        .min_w_0()
                        .px(px(ember::space::SM))
                        .py(px(ember::space::XS))
                        .tooltip(tooltip)
                        .accessibility_label(prompt.clone())
                        .disabled(locked)
                        .when(active, |b| {
                            b.bg(cx.theme().accent)
                                .text_color(cx.theme().primary)
                                .toggled(true)
                        })
                        .child(
                            row()
                                .gap(px(ember::space::SM))
                                .w_full()
                                .items_start()
                                .child(self.generation_thumbnail(item).map_or_else(
                                    || {
                                        Icon::new(media_icon(item))
                                            .small()
                                            .text_color(cx.theme().primary)
                                            .into_any_element()
                                    },
                                    |image| {
                                        img(image)
                                            .size(px(ember::space::LG * 2.))
                                            .rounded(px(ember::radius::CONTROL))
                                            .object_fit(ObjectFit::Cover)
                                            .into_any_element()
                                    },
                                ))
                                .child(
                                    column()
                                        .flex_1()
                                        .min_w_0()
                                        .items_start()
                                        .child(
                                            div()
                                                .text_size(px(ember::type_scale::BODY))
                                                .truncate()
                                                .w_full()
                                                .child(prompt),
                                        )
                                        .child(caption(
                                            if date.is_empty() {
                                                history_kind(item).to_owned()
                                            } else {
                                                format!("{} · {date}", history_kind(item))
                                            },
                                            cx,
                                        ))
                                        .child(
                                            caption(
                                                history_card_summary(item),
                                                cx,
                                            )
                                            .truncate()
                                            .w_full(),
                                        )
                                        .when(!negative.trim().is_empty(), |detail| {
                                            detail.child(
                                                caption(
                                                    format!("Avoid: {negative}"),
                                                    cx,
                                                )
                                                .truncate()
                                                .w_full(),
                                            )
                                        }),
                                ),
                        )
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.open_generation_history(&open, window, cx);
                        })),
                )
                .child(
                    div()
                        .absolute()
                        .occlude()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .flex()
                        .items_center()
                        .pl(px(18.))
                        .pr(px(2.))
                        .rounded_r(px(ember::radius::CONTROL))
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(shade.opacity(0.), 0.),
                            linear_color_stop(shade, 0.28),
                        ))
                        .opacity(0.0)
                        .group_hover(hover, |style| style.opacity(1.))
                        .child(
                            icon_button(("generation-delete", i), Glyph::Trash, "Delete from history")
                                .ghost()
                                .size(px(ember::size::ICON_TARGET))
                                .text_color(cx.theme().muted_foreground)
                                .disabled(locked)
                                .on_click(cx.listener(move |v, _, window, cx| {
                                    if v.generation_locked() {
                                        return;
                                    }
                                    if let Some(item) = v.generation_history_item(&id).cloned() {
                                        v.request_delete_generation(&item, window, cx);
                                    }
                                })),
                        ),
                )
                .into_any_element()
    }

    pub(crate) fn load_more_generation_history(&mut self, cx: &mut Context<Self>) {
        if self.generation.history_loading_more {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|q| q.api()) else {
            self.notice = "Connect to a host to load more history.".into();
            cx.notify();
            return;
        };
        let offset = entries(&self.panel["data"]).len();
        let host = self.host.clone();
        let generation = self.connection_generation;
        self.generation.history_loading_more = true;
        self.generation.history_request = self.generation.history_request.wrapping_add(1);
        let request = self.generation.history_request;
        let task = self.runtime.spawn(async move {
            get(
                &api,
                &format!("/api/v1/generate/history?limit={HISTORY_LIMIT}&offset={offset}"),
            )
            .await
        });
        cx.spawn(async move |view, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = view.update(cx, |v, cx| {
                if v.host != host || v.connection_generation != generation
                    || v.generation.history_request != request
                {
                    return;
                }
                v.generation.history_loading_more = false;
                if v.page != Page::Generate {
                    return;
                }
                match result {
                    Ok(page) => {
                        let existing: std::collections::HashSet<String> = entries(&v.panel["data"])
                            .iter()
                            .filter_map(|item| item["id"].as_str().map(str::to_owned))
                            .collect();
                        let incoming: Vec<Value> = entries(&page["data"])
                            .iter()
                            .filter(|item| {
                                item["id"]
                                    .as_str()
                                    .is_some_and(|id| !existing.contains(id))
                            })
                            .cloned()
                            .collect();
                        if !v.panel["data"].is_array() {
                            v.panel["data"] = json!([]);
                        }
                        if let Some(data) = v.panel["data"].as_array_mut() {
                            data.extend(incoming);
                        }
                        for key in ["total", "limit", "offset", "has_more"] {
                            if !page[key].is_null() {
                                v.panel[key] = page[key].clone();
                            }
                        }
                    }
                    Err(error) => {
                        v.notice = format!("Could not load more history: {error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn generate_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let state = &self.generation;
        let kind = state.kind();
        let locked = self.generation_locked();
        let mut modes = group(cx);
        for (video, label, icon) in [
            (false, "Image", Glyph::Image),
            (true, "Video", Glyph::Video),
        ] {
            modes = modes.child(
                segment(label, label, video == state.video, cx)
                    .icon(icon)
                    .disabled(locked)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.generation_locked() {
                            return;
                        }
                        if v.generation.video != video {
                            let mut removed = v.generation.switch_modality(video);
                            removed.extend(v.generation.ensure_model(&v.panel, &v.models, window, cx));
                            v.release_attachments(removed);
                            cx.notify();
                        }
                    })),
            );
        }
        let header = row()
            .justify_between()
            .gap(px(ember::space::SM))
            .child(
                column()
                    .min_w_0()
                    .flex_1()
                    .gap(px(ember::space::XS))
                    .child(panel_title(Glyph::Sparkles, "Generate", cx))
                    .child(caption(
                        format!("Create images and videos on {}.", self.host_name()),
                        cx,
                    )),
            )
            .child(modes);
        let available = generation_models(&self.panel, &self.models)
            .iter()
            .filter(|m| supports_media(m, kind));
        let model = state.effective_model(&self.panel);
        let default = state.host_default(&self.panel);
        let has_default = if default.is_empty() {
            // Older hosts choose the model themselves and omit runtime settings.
            !self.panel["runtime"].is_object()
        } else {
            available.clone().any(|m| m["id"] == default)
        };
        let has_models = available.clone().next().is_some();
        let needs_model = if state.model.is_empty() {
            !has_default
        } else {
            !available.clone().any(|m| m["id"] == model)
        };
        let mut models = row().flex_wrap().gap(px(ember::space::SM))
            .when(has_default, |row| {
                row.child(
                    ember::choice_button("default-media", "Host default", state.model.is_empty(), cx)
                        .disabled(locked)
                        .on_click(cx.listener(|v, _, window, cx| {
                            if v.generation_locked() || v.generation.model.is_empty() {
                                return;
                            }
                            let removed = v.generation.select_model(String::new());
                            v.release_attachments(removed);
                            v.generation.apply_bundle_defaults(&v.panel, window, cx);
                            cx.notify();
                        })),
                )
            });
        for (i, model) in available.clone().enumerate() {
            let id = text(&model["id"]);
            models = models.child(
                ember::choice_button(("gen", i), model_name(&id), state.model == id, cx)
                    .tooltip(id.clone())
                    .disabled(locked)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.generation_locked() {
                            return;
                        }
                        if v.generation.model != id {
                            let removed = v.generation.select_model(id.clone());
                            v.release_attachments(removed);
                            v.generation.apply_bundle_defaults(&v.panel, window, cx);
                        }
                        cx.notify();
                    })),
            );
        }
        let form = section_card(cx)
            .child(crate::ember::field_label("Model", cx))
            .when(has_models || has_default, |card| card.child(models))
            .when(state.model.is_empty() && has_default, |card| {
                card.child(caption(
                    if model.is_empty() {
                        "The host will choose its default model.".into()
                    } else {
                        format!("Host default · {}", model_name(model))
                    },
                    cx,
                ))
            })
            .when(needs_model && !has_models, |card| {
                let can_manage = self.can_manage();
                let label = match (state.video, can_manage) {
                    (true, true) => "Download a video model to generate videos on this host.",
                    (false, true) => "Download an image model to generate images on this host.",
                    (true, false) => "Ask the host administrator to install a video model.",
                    (false, false) => "Ask the host administrator to install an image model.",
                };
                card.child(hint(label, cx)).when(can_manage, |card| {
                    card.child(row()
                        .gap_2()
                        .flex_wrap()
                        .child(task("generate-recommended", "Recommended models", A::Visit(Page::Recommendations), cx)
                            .map(|b| ember::accent_tint(b, cx)))
                        .child(task("generate-discover", "Download models", A::Visit(Page::Discover), cx))
                        .child(task("generate-models", "Model library", A::Visit(Page::Models), cx)))
                })
            })
            .when(needs_model && has_models, |card| {
                card.child(hint("Select a compatible model above.", cx))
            })
            .child(
                row()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(ember::space::SM))
                    .child(crate::ember::field_label("Prompt", cx))
                    .child(caption(
                        if needs_model {
                            "Shift+Enter for a new line"
                        } else if cfg!(target_os = "macos") {
                            "Return to generate · Shift+Return for a new line"
                        } else {
                            "Enter to generate · Shift+Enter for a new line"
                        },
                        cx,
                    )),
            )
            .child(
                crate::ember::text_area(&self.fields.generate, cx)
                    .h(px(92.))
                    .disabled(locked),
            )
            .child(generation_field(
                "negative_prompt",
                "Negative prompt",
                state.field("negative_prompt"),
                state.field_error("negative_prompt"),
                "Describe what to avoid. Optional.",
                locked,
                cx,
            ));

        let slots = state.slots(&self.panel);
        let output = state.history_id.as_deref().and_then(|id| {
            entries(&self.panel["data"]).iter().find(|item| item["id"] == id)
        });
        body.child(header)
            .when_some(self.generation_activity_banner(cx), |body, banner| body.child(banner))
            .when(state.prompt_preview.as_ref().is_some_and(|preview| {
                preview.draft != preview.shown && (!preview.draft.0.is_empty() || !preview.draft.1.is_empty())
            }), |body| {
                body.child(
                    row().gap_2().flex_wrap().justify_between()
                        .child(caption("Your previous prompt is saved for this preview.", cx))
                        .child(control("restore-generation-draft", "Restore draft", false, cx)
                            .disabled(locked)
                            .on_click(cx.listener(|v, _, window, cx| v.restore_generation_draft(window, cx)))),
                )
            })
            .when_some(output, |body, item| {
                body.child(self.generation_output(item, cx))
                    .when_some(self.generation_gallery(cx), |body, gallery| body.child(gallery))
            })
            .child(form)
            .when(!slots.is_empty(), |body| {
                body.child(self.generation_inputs(slots, cx))
            })
            .when(!state.references.allowed(slots), |body| {
                body.child(
                    row()
                        .gap(px(ember::space::SM))
                        .child(caption(
                            "The current model cannot use some attached files.",
                            cx,
                        ))
                        .child(
                            control(
                                "remove-unsupported",
                                "Remove incompatible attachments",
                                false,
                                cx,
                            )
                            .disabled(locked)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if v.generation_locked() {
                                    return;
                                }
                                let slots = v.generation.slots(&v.panel);
                                let removed = v.generation.references.remove_unsupported(slots);
                                v.generation.error = None;
                                v.generation.last_request = None;
                                v.release_attachments(removed);
                                v.generation.revision += 1;
                                cx.notify();
                            })),
                        ),
                )
            })
            .child(self.generation_parameters(cx))
            .child(
                row()
                    .justify_end()
                    .gap(px(ember::space::SM))
                    .when(!self.generation_running(), |row| {
                        let missing = if needs_model && !has_models {
                            Some("Install a compatible model to generate.")
                        } else if needs_model {
                            Some("Choose a model to generate.")
                        } else if self.fields.generate.read(cx).value().trim().is_empty() {
                            Some("Write a prompt to generate.")
                        } else if state.has_field_errors() {
                            Some("Fix the highlighted settings to generate.")
                        } else if !state.references.allowed(slots) {
                            Some("Remove unsupported attachments.")
                        } else {
                            state.references.upload_blocker()
                        };
                        row.when_some(missing.filter(|_| !locked), |row, reason| {
                            row.child(caption(reason, cx))
                        })
                        .child(
                            control(
                                "generate",
                                if state.video {
                                    "Generate video"
                                } else {
                                    "Generate image"
                                },
                                true,
                                cx,
                            )
                            .icon(Glyph::Sparkles)
                            .disabled(locked || missing.is_some())
                            .on_click(cx.listener(|v, _, _, cx| v.submit_generation(cx))),
                        )
                    })
                    .when(self.generation_running(), |row| {
                        row.child(
                            control("generate", "Generating…", false, cx)
                                .icon(Glyph::Sparkles)
                                .disabled(true),
                        )
                        .child(
                            control(
                                "stop-generation",
                                if state.stopping { "Stopping…" } else { "Stop" },
                                false,
                                cx,
                            )
                            .danger()
                            .disabled(state.stopping)
                            .on_click(cx.listener(|v, _, _, cx| v.stop_generation(cx))),
                        )
                    }),
            )
    }

    fn generation_gallery(&self, cx: &Context<Self>) -> Option<Div> {
        let rows = entries(&self.panel["data"]);
        let items: Vec<&Value> = self
            .generation
            .session_results
            .iter()
            .filter_map(|id| {
                rows.iter()
                    .find(|item| item["id"].as_str() == Some(id.as_str()))
            })
            .collect();
        if items.len() < 2 {
            return None;
        }
        let locked = self.generation_locked();
        let mut strip = row()
            .id("generation-gallery")
            .flex_wrap()
            .gap(px(ember::space::SM))
            .child(caption("This session", cx));
        for (index, item) in items.iter().enumerate() {
            let item = (*item).clone();
            let active = self.generation.history_id.as_deref() == item["id"].as_str();
            let label = format!(
                "{} {}",
                history_kind(&item),
                history_text(&item, "prompt")
            );
            let preview = self.generation_thumbnail(&item);
            strip = strip.child(
                crate::ember::button(("result-thumb", index))
                    .ghost()
                    .p(px(2.))
                    .rounded(px(ember::radius::GROUP))
                    .tooltip(label.clone())
                    .accessibility_label(label)
                    .disabled(locked)
                    .when(active, |button| button.bg(cx.theme().accent))
                    .child(preview.map_or_else(
                        || {
                            div()
                                .size(px(64.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(ember::radius::CONTROL))
                                .bg(cx.theme().muted)
                                .child(
                                    Icon::new(media_icon(&item))
                                        .small()
                                        .text_color(cx.theme().primary),
                                )
                                .into_any_element()
                        },
                        |image| {
                            img(image)
                                .size(px(64.))
                                .rounded(px(ember::radius::CONTROL))
                                .object_fit(ObjectFit::Cover)
                                .into_any_element()
                        },
                    ))
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.generation_locked() {
                            return;
                        }
                        v.select_generation(&item, window, cx);
                        cx.notify();
                    })),
            );
        }
        Some(div().child(strip))
    }

    fn generation_parameters(&self, cx: &Context<Self>) -> Div {
        let state = &self.generation;
        let locked = self.generation_locked();
        let resolutions: &[(u32, u32)] = if state.video {
            &[
                (512, 512),
                (640, 360),
                (832, 480),
                (480, 832),
                (1280, 720),
                (720, 1280),
            ]
        } else {
            &[
                (512, 512),
                (768, 768),
                (1024, 1024),
                (1024, 768),
                (768, 1024),
                (1280, 720),
                (720, 1280),
            ]
        };
        let size = (
            state.field("width").read(cx).value(),
            state.field("height").read(cx).value(),
        );
        let mut presets = group(cx).flex_wrap().self_start();
        for &(w, h) in resolutions {
            presets = presets.child(
                ember::choice_button(
                    ("resolution", (w * 2048 + h) as usize),
                    resolution_label(w, h),
                    resolution_matches((&size.0, &size.1), (w, h)),
                    cx,
                )
                .disabled(locked)
                .on_click(cx.listener(move |v, _, window, cx| {
                    if v.generation_locked() {
                        return;
                    }
                    v.generation.set("width", &w.to_string(), window, cx);
                    v.generation.set("height", &h.to_string(), window, cx);
                    cx.notify();
                })),
            );
        }
        let mut params = section_card(cx).child(heading("Parameters")).child(presets);
        for names in [
            [("width", "Width"), ("height", "Height"), ("steps", "Steps")].as_slice(),
            [("cfg_scale", "CFG scale"), ("guidance", "Guidance")].as_slice(),
            [("video_frames", "Frames"), ("fps", "FPS")].as_slice(),
        ] {
            if !state.video && names[0].0 == "video_frames" {
                continue;
            }
            let mut group = row().flex_wrap().items_start().gap(px(ember::space::SM));
            for &(name, label) in names {
                group = group.child(
                    div().min_w(px(120.)).flex_1().child(generation_field(
                        name,
                        label,
                        state.field(name),
                        state.field_error(name),
                        field_help(name),
                        locked,
                        cx,
                    )),
                );
            }
            params = params.child(group);
        }
        params.child(
            row()
                .items_start()
                .gap(px(ember::space::SM))
                .child(
                    div()
                        .min_w(px(140.))
                        .flex_1()
                        .child(generation_field(
                            "seed",
                            "Seed",
                            state.field("seed"),
                            state.field_error("seed"),
                            field_help("seed"),
                            locked,
                            cx,
                        )),
                )
                .child(
                    // Clears the label above the seed field.
                    row()
                        .gap(px(ember::space::SM))
                        .pt(px(20.))
                        .child(
                            ember::choice_button(
                                "lock-seed",
                                if state.locked_seed.is_some() {
                                    "Unlock seed"
                                } else {
                                    "Lock seed"
                                },
                                state.locked_seed.is_some(),
                                cx,
                            )
                            .tooltip(
                                "Lock the seed across runs, or unlock it to use a random seed.",
                            )
                            .disabled(locked)
                            .on_click(cx.listener(|v, _, window, cx| {
                                let state = &mut v.generation;
                                if state.locked_seed.take().is_some() {
                                    state.set("seed", "", window, cx);
                                    state.validate_field("seed", "");
                                } else {
                                    match draft::seed(
                                        state.field("seed").read(cx).value().as_str(),
                                        true,
                                        || {
                                            entries(&v.panel["data"])
                                                .first()
                                                .and_then(history_seed)
                                                .unwrap_or_else(draft::random_seed)
                                        },
                                    ) {
                                        Ok(Some(seed)) => state.lock(seed, window, cx),
                                        Ok(None) => {}
                                        Err(error) => {
                                            state.field_errors.insert("seed", error.to_string());
                                        }
                                    }
                                }
                                cx.notify()
                            })),
                        )
                        .child(
                            control("random-seed", "New random seed", false, cx)
                                .disabled(locked)
                                .on_click(cx.listener(|v, _, window, cx| {
                                    let next = draft::random_seed();
                                    v.generation.lock(next, window, cx);
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    fn generation_inputs(&self, slots: &[Slot], cx: &Context<Self>) -> Div {
        let state = &self.generation;
        let locked = self.generation_locked();
        let mut card = section_card(cx)
            .child(heading(if slots.contains(&Slot::Video) {
                "Reference media"
            } else {
                "Image conditioning"
            }))
            .child(caption(
                if slots.contains(&Slot::Video) {
                    "Up to 9 images, 3 videos and 3 audio clips (12 files total)."
                } else if slots.contains(&Slot::Last) {
                    "Use a first and optional last frame to guide the video. Images up to 10 MB."
                } else {
                    "Optionally guide the result with a starting image up to 10 MB."
                },
                cx,
            ));
        for &slot in slots {
            let label = slot.label(state.video);
            let mut line = row()
                .gap(px(ember::space::SM))
                .flex_wrap()
                .items_start()
                .child(self.generation_picker(label, slot, label, locked, cx));
            let list: Vec<_> = state
                .references
                .attachments()
                .filter(|item| item.input == slot)
                .cloned()
                .collect();
            for (index, attachment) in list.iter().enumerate() {
                line = line.child(self.generation_chip(slot, label, index, attachment, locked, cx));
                if slot == Slot::Video {
                    let track = Slot::Soundtrack(index);
                    let track_name = state
                        .references
                        .attachments()
                        .find(|item| item.input == track)
                        .map(|item| item.filename.clone());
                    line = line.child(self.generation_picker(
                        ("soundtrack", index),
                        track,
                        track_name.as_deref().unwrap_or("Add soundtrack"),
                        locked,
                        cx,
                    ));
                    if let Some(name) = track_name {
                        line = line.child(
                            control(("remove-track", index), "Remove soundtrack", false, cx)
                                .tooltip(format!("Remove {name} and later paired soundtracks"))
                                .disabled(locked)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if v.generation_locked() {
                                        return;
                                    }
                                    let removed = v.generation.references.remove(track, 0);
                                    v.generation.error = None;
                                    v.generation.last_request = None;
                                    v.release_attachments(removed);
                                    v.generation.revision += 1;
                                    cx.notify();
                                })),
                        );
                    }
                }
            }
            card = card.child(line);
        }
        card
    }

    fn generation_chip(
        &self,
        slot: Slot,
        label: &'static str,
        index: usize,
        attachment: &Attachment,
        locked: bool,
        cx: &Context<Self>,
    ) -> Div {
        let status_icon = match &attachment.status {
            UploadStatus::Pending | UploadStatus::Uploading => {
                crate::ember::spinner(cx).into_any_element()
            }
            UploadStatus::Ready => Icon::new(Glyph::Check)
                .with_size(px(13.))
                .text_color(cx.theme().success)
                .into_any_element(),
            UploadStatus::Failed(_) => Icon::new(Glyph::CircleAlert)
                .with_size(px(13.))
                .text_color(cx.theme().danger)
                .into_any_element(),
        };
        let status_text = match &attachment.status {
            UploadStatus::Pending => "Queued".to_owned(),
            UploadStatus::Uploading => format!("Uploading · {}", format_bytes(attachment.size_bytes)),
            UploadStatus::Ready => format!("Ready · {}", format_bytes(attachment.size_bytes)),
            UploadStatus::Failed(error) => format!("Upload failed: {error}"),
        };
        let filename = attachment.filename.clone();
        column()
            .gap(px(2.))
            .child(
                row()
                    .gap(px(ember::space::XS))
                    .px(px(ember::space::SM))
                    .py(px(ember::space::XS))
                    .rounded(px(ember::radius::CONTROL))
                    .bg(cx.theme().muted)
                    .child(status_icon)
                    .child(div().max_w(px(170.)).truncate().child(filename.clone()))
                    .child(
                        icon_button((label, index), Glyph::X, format!("Remove {filename}"))
                            .ghost()
                            .size(px(ember::size::ICON_TARGET))
                            .disabled(locked)
                            .tooltip(format!("Remove {filename}"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.generation_locked() {
                                    return;
                                }
                                let removed = v.generation.references.remove(slot, index);
                                v.generation.error = None;
                                v.generation.last_request = None;
                                v.release_attachments(removed);
                                v.generation.revision += 1;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                caption(status_text, cx)
                    .text_size(px(10.5))
                    .when(
                        matches!(attachment.status, UploadStatus::Failed(_)),
                        |line| line.text_color(cx.theme().danger),
                    ),
            )
    }

    fn generation_picker(
        &self,
        id: impl Into<ElementId>,
        slot: Slot,
        label: &str,
        locked: bool,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label.to_owned(), false, cx)
            .disabled(locked)
            .on_click(cx.listener(move |v, _, _, cx| {
                if v.generation_locked() {
                    return;
                }
                let revision = v.generation.revision;
                let host = v.host.clone();
                let model = v.generation.effective_model(&v.panel).to_owned();
                let pick = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: slot.multiple(),
                    prompt: None,
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = pick.await {
                        let _ = this.update(cx, |v, cx| {
                            if v.host == host
                                && v.page == Page::Generate
                                && !v.generation_locked()
                                && v.generation.revision == revision
                                && v.generation.effective_model(&v.panel) == model
                            {
                                v.attach_references(slot, paths, cx);
                            }
                        });
                    }
                })
                .detach();
            }))
    }

    fn attach_references(&mut self, slot: Slot, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.generation.last_request = None;
        let next_id = self.generation.next_attachment_id;
        let mut id_counter = next_id;
        let result = self
            .generation
            .references
            .prepare(slot, paths, &mut id_counter);
        self.generation.next_attachment_id = id_counter;
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(error) => {
                self.generation.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.generation.error = None;
        self.generation.revision += 1;
        self.release_attachments(prepared.removed);
        let Some(api) = self.queue_client.as_ref().map(|q| q.api()) else {
            let ids: Vec<u64> = prepared.added.iter().map(|item| item.id).collect();
            let removed = self.generation.references.remove_ids(&ids);
            self.release_attachments(removed);
            self.generation.error = Some("Connect to a host to upload references.".into());
            cx.notify();
            return;
        };
        let host_generation = self.connection_generation;
        for attachment in prepared.added {
            let id = attachment.id;
            self.generation.references.mark_uploading(id);
            let api = api.clone();
            let release_api = api.clone();
            let lease = attachment.lease.clone();
            let task = self
                .runtime
                .spawn(async move { upload_reference(api, attachment).await });
            cx.spawn(async move |view, cx| {
                let result = task
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|inner| inner);
                let _ = view.update(cx, |v, cx| {
                    // Removal may have released the lease before the upload
                    // reached the host. Release it again on completion.
                    if v.connection_generation != host_generation
                        || !v.generation.references.expects_upload(id, &lease)
                    {
                        v.runtime.spawn(async move {
                            let _ = checked(release_api.request(
                                Method::DELETE,
                                &format!("/api/v1/blobs/drafts/{lease}"),
                            ))
                            .await;
                        });
                        return;
                    }
                    match result {
                        Ok((id, hash)) => {
                            v.generation.references.mark_ready(id, hash);
                            v.generation.revision += 1;
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            v.generation.references.mark_failed(id, message.clone());
                            v.release_leases(vec![lease]);
                            v.generation.error =
                                Some(format!("Reference upload failed: {message}"));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn release_attachments(&self, attachments: Vec<Attachment>) {
        let leases: Vec<String> = attachments
            .into_iter()
            .map(|item| item.lease)
            .filter(|lease| !lease.is_empty())
            .collect();
        self.release_leases(leases);
    }

    fn release_leases(&self, leases: Vec<String>) {
        if leases.is_empty() {
            return;
        }
        let Some(api) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.runtime.spawn(async move {
            for lease in leases {
                let _ = checked(
                    api.request(Method::DELETE, &format!("/api/v1/blobs/drafts/{lease}")),
                )
                .await;
            }
        });
    }

    pub(crate) fn open_generation_inspector(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.generation.fullscreen_image = true;
        self.generation.reset_inspector();
        self.generation.inspector_focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_generation_inspector(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.generation.fullscreen_image = false;
        self.generation.reset_inspector();
        self.fields.generate.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn generation_play_overlay(&self, item: &Value, cx: &Context<Self>) -> Div {
        let blob = save_blob(item);
        div().absolute().inset_0().flex().items_center().justify_center()
            .child(icon_button("play-gen", Glyph::Play, "Play video")
                .size(px(56.)).rounded_full().bg(cx.theme().background)
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.stop_video_preview();
                    v.start(Job::Work(A::PlayVideo(blob.clone())));
                    cx.notify();
                })))
    }

    fn generation_output(&self, item: &Value, cx: &Context<Self>) -> Div {
        let reuse_item = item.clone();
        let save_choose = save_blob(item);
        let delete_item = item.clone();
        let blob = &save_choose;
        let hash = blob["sha256"].as_str();
        let image = self.generation_preview(item);
        let has_preview = image.is_some();
        let player = self
            .video_player
            .as_ref()
            .filter(|(key, _)| hash == Some(key.as_str()))
            .map(|(_, player)| player.clone());
        let locked = self.generation_locked();
        let is_video_item = is_video(item);
        let prompt = history_text(item, "prompt");
        let copy_key = format!("gen-prompt-{}", text(&item["id"]));
        let saved = hash
            .and_then(|hash| self.generation.saved.get(hash))
            .cloned();
        let saving = hash
            .is_some_and(|hash| self.generation.saving.contains(hash));
        let tools = self.generation.tools;
        let mut card = section_card(cx);
        if let Some(player) = player.clone() {
            card = card.child(player);
        } else if is_video_item || image.is_some() {
            let mut preview = div()
                .id("generate-preview")
                .relative()
                .w_full()
                .h(px(360.))
                .flex_shrink_0()
                .rounded(px(ember::radius::GROUP))
                .overflow_hidden()
                .bg(gpui_kit::black())
                .when_some(image, |surface, image| {
                    surface.child(img(image).size_full().object_fit(ObjectFit::Contain))
                });
            if is_video_item {
                preview = preview.child(self.generation_play_overlay(item, cx));
            } else {
                preview = preview.cursor_pointer().on_click(cx.listener(|v, _, window, cx| {
                    v.open_generation_inspector(window, cx);
                }));
            }
            card = card.child(preview.child(
                div().absolute().right_2().top_2().rounded_full().bg(cx.theme().background)
                    .child(icon_button("expand-image", Glyph::Maximize, "Fullscreen")
                        .on_click(cx.listener(|v, _, window, cx| {
                            cx.stop_propagation();
                            v.open_generation_inspector(window, cx);
                        }))),
            ));
        }
        card = card
            .child(
                row()
                    .gap(px(ember::space::SM))
                    .items_start()
                    .child(
                        Icon::new(media_icon(item))
                            .small()
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(ember::space::XS))
                            .child(
                                div()
                                    .text_size(px(ember::type_scale::BODY))
                                    .child(if prompt.trim().is_empty() {
                                        "Untitled generation".into()
                                    } else {
                                        prompt.clone()
                                    }),
                            )
                            .child(caption(history_detail(item), cx)),
                    )
                    .when(!prompt.trim().is_empty(), |header| {
                        header.child(
                            crate::ember::copy_button(
                                "copy-gen-prompt",
                                copy_key.clone(),
                                "Copy prompt",
                                prompt.clone(),
                                self.copy_feedback_is_copied(&copy_key),
                                cx,
                            ),
                        )
                    }),
            )
            .when(!history_text(item, "negative_prompt").trim().is_empty(), |card| {
                card.child(caption(
                    format!("Negative prompt: {}", history_text(item, "negative_prompt")),
                    cx,
                ))
            });
        if is_video_item && let Some(hint) = tools.missing_message() {
            card = card.child(
                div()
                    .rounded(px(ember::radius::GROUP))
                    .bg(cx.theme().warning.opacity(0.10))
                    .p(px(ember::space::SM))
                    .child(caption(hint, cx)),
            );
        }
        card = card
            .child(
                row()
                    .flex_wrap()
                    .gap(px(ember::space::SM))
                    .child(
                        control("reuse-gen", "Reuse settings", false, cx)
                            .disabled(locked)
                            .tooltip("Copy prompt, negative prompt, model, parameters and seed into the form.")
                            .on_click(cx.listener(move |v, _, window, cx| {
                                if v.generation_locked() {
                                    return;
                                }
                                v.reuse_generation(&reuse_item, window, cx);
                                cx.notify();
                            })),
                    )
                    .when_some(history_seed(item), |row, seed| {
                        row.child(
                            control("reuse-seed", "Reuse seed", false, cx)
                                .disabled(locked)
                                .tooltip("Lock this seed without changing other fields.")
                                .on_click(cx.listener(move |v, _, window, cx| {
                                    if v.generation_locked() {
                                        return;
                                    }
                                    v.generation.lock(seed, window, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!is_video_item && !has_preview, |row| {
                        let loading = hash.is_some_and(|hash| self.generation.previews.loading.contains(hash));
                        let label = if loading { "Loading preview…" } else { "Load preview" };
                        row.child(task("preview-gen", label, A::Preview(save_blob(item)), cx)
                            .disabled(locked || loading))
                    })
                    .when(is_video_item, |row| {
                        row.child(
                            control("open-video-external", "Open externally", false, cx)
                                .disabled(self.busy)
                                .tooltip(if tools.external_ready() {
                                    "Open this video in FFplay".to_owned()
                                } else {
                                    "FFplay is not installed. Install FFmpeg/FFplay, or save the original and open it with another player."
                                        .to_owned()
                                })
                                .on_click(cx.listener({
                                    let blob = blob.clone();
                                    move |v, _, _, cx| {
                                        v.start(Job::Work(A::OpenExternalVideo(blob.clone())));
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .when(player.is_some(), |row| {
                        row.child(
                            control("close-video", "Close player", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.video_player = None;
                                    cx.notify();
                                }),
                            ),
                        )
                    })
                    .child(
                        control(
                            "save-gen",
                            if saving { "Saving…" } else { "Save" },
                            false,
                            cx,
                        )
                        .disabled(self.busy || saving)
                        .tooltip("Choose where to save the original file")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.busy || v.generation.pending_save.is_some() {
                                return;
                            }
                            v.save_generation(save_choose.clone(), cx);
                        })),
                    )
                    .child(
                        control("delete-history-output", "Delete from history", false, cx)
                            .danger()
                            .disabled(locked)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                if v.generation_locked() {
                                    return;
                                }
                                v.request_delete_generation(&delete_item, window, cx);
                            })),
                    ),
            )
            .when_some(saved, |card, path| {
                card.child(
                    row()
                        .gap(px(ember::space::SM))
                        .child(caption(
                            format!("Saved to {}", path.display()),
                            cx,
                        ))
                        .child(
                            control("reveal-gen-saved", "Show in Folder", false, cx).on_click(
                                cx.listener(move |_, _, _, cx| cx.reveal_path(&path)),
                            ),
                        ),
                )
            });
        card
    }

    fn save_generation(&mut self, blob: Value, cx: &mut Context<Self>) {
        let filename = draft::output_filename(&blob);
        let home = std::env::home_dir()
            .unwrap_or_else(brazier_protocol::desktop::default_data_dir);
        let downloads = home.join("Downloads");
        let dir = if downloads.is_dir() { downloads } else { home };
        let picker = cx.prompt_for_new_path(&dir, Some(&filename));
        let host = self.host.clone();
        let connection = self.connection_generation;
        cx.spawn(async move |view, cx| {
            let selected = picker.await;
            let _ = view.update(cx, |v, cx| {
                if v.host != host || v.connection_generation != connection {
                    return;
                }
                match selected {
                    Ok(Ok(Some(path))) => {
                        let mime = blob["mime_type"].as_str().unwrap_or_default();
                        let path = draft::with_extension(path, mime);
                        v.begin_save(blob, path, cx);
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        v.status =
                            "Could not open the save dialog."
                                .into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn begin_save(
        &mut self,
        blob: Value,
        destination: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let hash = blob["sha256"].as_str().unwrap_or_default().to_owned();
        if hash.is_empty() || self.busy || self.generation.pending_save.is_some() {
            return;
        }
        self.generation.saving.insert(hash.clone());
        self.generation.pending_save = Some(hash);
        self.generation.error = None;
        self.status.clear();
        self.start(Job::Work(A::Save(blob, Some(destination))));
        cx.notify();
    }

    fn request_delete_generation(
        &mut self,
        item: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.generation.delete_target = Some(item.clone());
        self.generation
            .confirm_focus
            .open(true, window, cx);
        cx.notify();
    }

    pub(crate) fn cancel_delete_generation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.generation.delete_target = None;
        self.generation.confirm_focus.close(window, cx);
        cx.notify();
    }

    pub(crate) fn confirm_delete_generation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.generation.delete_target.take();
        self.generation.confirm_focus.close(window, cx);
        if let Some(id) = target
            .as_ref()
            .and_then(|item| item["id"].as_str())
            .map(str::to_owned)
            && !self.busy
        {
            self.start(Job::Work(A::DeleteGeneration(id)));
        }
        cx.notify();
    }

    pub(super) fn generation_delete_modal(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let item = self.generation.delete_target.as_ref()?;
        let prompt = history_text(item, "prompt");
        let label = if prompt.trim().is_empty() {
            "Untitled generation".to_owned()
        } else {
            format!("“{}”", truncate_prompt(&prompt, 80))
        };
        let message = format!(
            "Remove {label} from generation history? The original media stays available to conversations that reference it."
        );
        let cancel = cx.weak_entity();
        let confirm = cx.weak_entity();
        let on_cancel = move |window: &mut Window, cx: &mut App| {
            let _ = cancel.update(cx, |v, cx| v.cancel_delete_generation(window, cx));
        };
        let on_confirm = move |window: &mut Window, cx: &mut App| {
            let _ = confirm.update(cx, |v, cx| v.confirm_delete_generation(window, cx));
        };
        Some(crate::ember::confirm_dialog(
            "delete-generation",
            "Delete generation from history?",
            message,
            "Delete",
            true,
            false,
            &self.generation.confirm_focus,
            on_cancel,
            on_confirm,
            cx,
        ))
    }

    fn select_generation(&mut self, item: &Value, window: &mut Window, cx: &mut Context<Self>) {
        if self.video_player.as_ref().is_some_and(|(hash, _)| {
            item["blob"]["sha256"] != hash.as_str()
                && item["media_id"].as_str() != Some(hash.as_str())
        }) {
            self.video_player = None;
        }
        self.sidebar_overlay_open = false;
        self.generation.history_list.selected = None;
        self.workspace_focus.focus(window, cx);
        self.generation.scroll.set_offset(Default::default());
        // Selecting history previews the result and fills prompt/negative only.
        // Numeric parameters, model, modality and seed lock stay untouched.
        let current = self.generation_prompts(cx);
        let draft = match self.generation.prompt_preview.take() {
            Some(preview) if preview.shown == current => preview.draft,
            _ => current,
        };
        let shown = (history_text(item, "prompt"), history_text(item, "negative_prompt"));
        self.set_generation_prompts(shown.clone(), window, cx);
        self.generation.prompt_preview = Some(PromptPreview { draft, shown });
        self.generation.last_request = None;
        self.generation.error = None;
        self.generation.preview_error = None;
        self.generation.history_id = item["id"].as_str().map(str::to_owned);
        self.generation.awaiting_result = false;
        self.generation.fullscreen_image = false;
        self.generation.reset_inspector();
        self.load_generation_previews(cx);
    }

    fn reuse_generation(&mut self, item: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let video = is_video(item);
        let removed = self.generation.references.clear();
        self.release_attachments(removed);
        self.video_player = None;
        let preferred = history_text(item, "model_id");
        let preferred = if preferred.is_empty() {
            history_text(item, "model")
        } else {
            preferred
        };
        let model = super::state::State::resolve_model(
            video,
            &preferred,
            &self.panel,
            &self.models,
        );
        let state = &mut self.generation;
        state.video = video;
        state.model = model;
        state.references = Default::default();
        state.revision += 1;
        state.error = None;
        state.last_request = None;
        state.field_errors.clear();
        state.fullscreen_image = false;
        state.reset_inspector();
        state.history_id = item["id"].as_str().map(str::to_owned);
        state.prompt_preview = None;
        state.awaiting_result = false;
        let seed = history_seed(item);
        state.locked_seed = seed;
        self.fields.generate.update(cx, |s, cx| {
            s.set_value(history_text(item, "prompt"), window, cx)
        });
        state.field("negative_prompt").update(cx, |s, cx| {
            s.set_value(history_text(item, "negative_prompt"), window, cx)
        });
        for index in 0..state.params.len() {
            let (name, input) = &state.params[index];
            let name = *name;
            if name == "negative_prompt" {
                continue;
            }
            let value = if name == "seed" {
                seed.map(|seed| seed.to_string()).unwrap_or_default()
            } else {
                history_param(item, name)
                    .map(|value| match value {
                        Value::String(text) => text.clone(),
                        Value::Number(number) => number.to_string(),
                        _ => String::new(),
                    })
                    .unwrap_or_default()
            };
            input.update(cx, |s, cx| s.set_value(value.clone(), window, cx));
            state.validate_field(name, &value);
        }
    }

    fn generation_preview(&self, item: &Value) -> Option<std::sync::Arc<Image>> {
        self.generation_preview_by_hash(media_hash(item)?)
    }

    fn generation_preview_by_hash(&self, hash: &str) -> Option<std::sync::Arc<Image>> {
        self.generation.previews.full.get(hash).cloned()
    }

    pub(crate) fn load_generation_previews(&mut self, cx: &mut Context<Self>) {
        let selected = self.generation.history_id.as_deref()
            .and_then(|id| self.generation_history_item(id))
            .and_then(|item| {
                let hash = media_hash(item)?.to_owned();
                let mime = is_video(item).then(|| text(&save_blob(item)["mime_type"]));
                Some((hash, mime))
            });
        match selected {
            Some((hash, Some(mime))) => self.load_video_preview(&hash, &mime, cx),
            Some((hash, None)) => {
                self.stop_video_preview();
                self.load_generation_image(&hash, cx);
            }
            None => self.stop_video_preview(),
        }
        self.load_generation_inputs(cx);
    }

    pub(crate) fn load_generation_inputs(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.generation.active.as_object() {
            let mut hashes: Vec<String> = Vec::new();
            for key in ["init_image_blob", "end_image_blob"] {
                if let Some(hash) = active[key].as_str() {
                    hashes.push(hash.to_owned());
                }
            }
            if let Some(list) = active["conditioning_blobs"].as_array() {
                for hash in list.iter().filter_map(Value::as_str) {
                    hashes.push(hash.to_owned());
                }
            }
            for hash in hashes {
                self.load_generation_image(&hash, cx);
            }
        }
    }

    pub(crate) fn record_generation_save(&mut self, notice: &str) {
        if let Some(hash) = self.generation.pending_save.clone()
            && let Some(path) = notice.strip_prefix("Saved ")
        {
            self.generation
                .saved
                .insert(hash.clone(), PathBuf::from(path));
            self.generation.saving.remove(&hash);
            self.generation.pending_save = None;
        }
    }

    pub(crate) fn generation_panel_synced(
        &mut self,
        previous_ids: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        // A refreshed first page invalidates any outstanding offset request.
        self.generation.history_request = self.generation.history_request.wrapping_add(1);
        self.generation.history_loading_more = false;
        self.generation.refresh_video_tools();
        let rows = entries(&self.panel["data"]);
        let current_ids: Vec<String> = rows
            .iter()
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        if self.generation.awaiting_result {
            let previous: std::collections::HashSet<_> =
                previous_ids.unwrap_or_default().into_iter().collect();
            let new_ids: Vec<String> = current_ids
                .iter()
                .filter(|id| !previous.contains(*id))
                .cloned()
                .collect();
            if !new_ids.is_empty() {
                if let Some(first) = new_ids.first() {
                    self.generation.scroll.set_offset(Default::default());
                    self.generation.history_id = Some(first.clone());
                    self.generation.awaiting_result = false;
                }
                for id in new_ids {
                    self.generation.session_results.retain(|other| other != &id);
                    self.generation.session_results.insert(0, id);
                }
                self.generation.session_results.truncate(12);
                self.generation.error = None;
            }
        }
        if let Some(id) = self.generation.history_id.clone()
            && !current_ids.iter().any(|current| current == &id)
        {
            self.generation.history_id = None;
            self.generation.awaiting_result = false;
            self.generation.fullscreen_image = false;
            self.generation.reset_inspector();
            self.video_player = None;
        }
        self.generation.previews.unavailable.clear();
        self.load_generation_previews(cx);
    }

    pub(crate) fn generation_activity_banner(&self, cx: &Context<Self>) -> Option<Div> {
        let state = &self.generation;
        if let Some(active) = state.active.as_object() {
            let modality = text(&active["modality"]);
            let by_model = active["origin"] == "model";
            let current = active["current_step"].as_u64().unwrap_or(0);
            let total = active["total_steps"].as_u64().unwrap_or(0);
            let elapsed = active["elapsed_secs"].as_u64().unwrap_or(0);
            let timeout = active["timeout_secs"].as_u64().unwrap_or(0);
            let percent = if total > 0 {
                (current.min(total) as f32 / total as f32) * 100.
            } else {
                0.
            };
            let prompt = text(&active["prompt"]);
            let negative = text(&active["negative_prompt"]);
            let model_id = text(&active["model_id"]);
            let thumbnail_hash = active["init_image_blob"]
                .as_str()
                .or_else(|| active["end_image_blob"].as_str())
                .or_else(|| {
                    active["conditioning_blobs"]
                        .as_array()
                        .and_then(|items| items.first())
                        .and_then(Value::as_str)
                });
            let timing = activity_timing(elapsed, timeout);
            return Some(
                card(cx, radius::CARD)
                    .w_full()
                    .p(px(space::MD))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .items_start()
                            .when_some(thumbnail_hash, |bar, hash| {
                                bar.child(
                                    self.generation_preview_by_hash(hash).map_or_else(
                                        || {
                                            row()
                                                .size(px(64.))
                                                .items_center()
                                                .justify_center()
                                                .rounded(px(ember::radius::CONTROL))
                                                .bg(cx.theme().muted)
                                                .child(crate::ember::spinner(cx))
                                                .into_any_element()
                                        },
                                        |image| {
                                            img(image)
                                                .size(px(64.))
                                                .rounded(px(ember::radius::CONTROL))
                                                .object_fit(ObjectFit::Cover)
                                                .into_any_element()
                                        },
                                    ),
                                )
                            })
                            .child(crate::ember::spinner(cx))
                            .child(
                                Icon::new(if modality == "video" {
                                    Glyph::Video
                                } else {
                                    Glyph::Image
                                })
                                .small()
                                .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!(
                                        "{} a {}",
                                        if by_model {
                                            "The model is generating"
                                        } else {
                                            "Generating"
                                        },
                                        if modality.is_empty() { "image" } else { &modality }
                                    )),
                            )
                            .child(caption(
                                format!(
                                    "{} · {timing}",
                                    if current > 0 && total > 0 {
                                        format!("Step {current} of {total}")
                                    } else {
                                        format!("Preparing · {total} steps")
                                    },
                                ),
                                cx,
                            ))
                            .child(div().flex_1())
                            .child(
                                control(
                                    "stop-generation-activity",
                                    if state.stopping { "Stopping…" } else { "Stop" },
                                    false,
                                    cx,
                                )
                                .danger()
                                .disabled(state.stopping)
                                .on_click(cx.listener(|v, _, _, cx| v.stop_generation(cx))),
                            ),
                    )
                    .child(
                        div()
                            .h(px(5.))
                            .w_full()
                            .rounded_full()
                            .bg(cx.theme().muted)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(percent / 100.))
                                    .rounded_full()
                                    .bg(cx.theme().primary),
                            ),
                    )
                    .when(!prompt.is_empty(), |c| {
                        c.child(div().text_size(px(12.5)).child(prompt.clone()))
                    })
                    .when(!negative.is_empty(), |c| {
                        c.child(caption(format!("Avoiding: {negative}"), cx))
                    })
                    .when(!model_id.is_empty(), |c| {
                        c.child(caption(model_name(&model_id), cx))
                    }),
            );
        }
        if state.running {
            return Some(
                card(cx, radius::CARD)
                    .w_full()
                    .p(px(space::MD))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(crate::ember::spinner(cx))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Generating…"),
                            )
                            .child(caption("Waiting for the host to start your generation.", cx))
                            .child(div().flex_1())
                            .child(
                                control(
                                    "stop-generation-activity",
                                    if state.stopping { "Stopping…" } else { "Stop" },
                                    false,
                                    cx,
                                )
                                .danger()
                                .disabled(state.stopping)
                                .on_click(cx.listener(|v, _, _, cx| v.stop_generation(cx))),
                            ),
                    ),
            );
        }
        if state.waiting_for_other_user {
            return Some(
                card(cx, radius::CARD)
                    .w_full()
                    .p(px(space::MD))
                    .flex()
                    .flex_row()
                    .gap_2()
                    .items_center()
                    .child(
                        crate::ember::notice_kind(
                            format!(
                                "Waiting for another user’s job on {}. Yours starts as soon as it finishes.",
                                self.host_name()
                            ),
                            crate::ember::NoticeKind::Info,
                            cx,
                        )
                        .flex_1(),
                    )
                    .when(state.running || state.stopping, |row| {
                        row.child(
                            control(
                                "stop-generation-activity",
                                if state.stopping { "Stopping…" } else { "Stop" },
                                false,
                                cx,
                            )
                            .danger()
                            .disabled(state.stopping)
                            .on_click(cx.listener(|v, _, _, cx| v.stop_generation(cx))),
                        )
                    }),
            );
        }
        if let Some(error) = &state.error {
            return Some(
                card(cx, radius::CARD)
                    .w_full()
                    .p(px(space::MD))
                    .gap_2()
                    .child(crate::ember::notice_kind(
                        error.clone(),
                        crate::ember::NoticeKind::Error,
                        cx,
                    ))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .when_some(state.last_request.as_ref(), |row, request| {
                                row.child(
                                    control("retry-generation", "Retry", false, cx)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|v, _, window, cx| {
                                            v.retry_generation(false, window, cx)
                                        })),
                                )
                                .when(request.body["seed"].as_i64().is_some(), |row| row.child(
                                    control(
                                        "retry-generation-seed",
                                        "Retry with same seed",
                                        false,
                                        cx,
                                    )
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|v, _, window, cx| {
                                        v.retry_generation(true, window, cx)
                                    })),
                                ))
                            })
                            .child(control("dismiss-generation-error", "Dismiss", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.generation.error = None;
                                    v.generation.last_request = None;
                                    v.generation.preview_error = None;
                                    cx.notify();
                                }),
                            )),
                    )
                    .when_some(state.preview_error.as_ref(), |card, error| {
                        card.child(caption(error.clone(), cx))
                    }),
            );
        }
        if let Some(error) = &state.preview_error {
            return Some(crate::ember::notice_kind(
                format!("Preview failed: {error}"),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        None
    }

    pub(crate) fn fullscreen_generation(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.generation.fullscreen_image {
            return None;
        }
        let id = self.generation.history_id.as_deref()?;
        let item = entries(&self.panel["data"]).iter().find(|item| item["id"] == id)?;
        let state = &self.generation;
        let preview = self.generation_preview(item);
        let is_video_item = is_video(item);
        let tools = state.tools;
        let viewport = window.viewport_size();
        let available_w = (viewport.width.as_f32() - 48.).max(240.);
        let available_h = (viewport.height.as_f32() - 170.).max(200.);
        let (image_w, image_h) = history_dimensions(item);
        let (fit_w, fit_h) = fit_dimensions(available_w, available_h, image_w, image_h);
        let zoom = state.inspector_zoom;
        let (pan_x, pan_y) = state.inspector_pan;
        let prompt = history_text(item, "prompt");

        let mut header = row()
            .gap(px(ember::space::SM))
            .flex_wrap()
            .items_center()
            .child(
                icon_button("close-expanded-image", Glyph::Minimize, "Exit fullscreen").on_click(cx.listener(
                    |v, _, window, cx| {
                        v.close_generation_inspector(window, cx);
                    },
                )),
            )
            .child(Icon::new(media_icon(item)).small().text_color(cx.theme().primary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(if prompt.trim().is_empty() {
                        "Generation preview".into()
                    } else {
                        prompt.clone()
                    }),
            );
        if !is_video_item {
            header = header
                .child(
                    control("inspector-zoom-out", "−", false, cx)
                        .tooltip("Zoom out (−)")
                        .disabled(zoom <= 0.26)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.generation.zoom_by(1. / 1.25);
                            cx.notify();
                        })),
                )
                .child(caption(format!("{:.0}%", zoom * 100.), cx))
                .child(
                    control("inspector-zoom-in", "+", false, cx)
                        .tooltip("Zoom in (+)")
                        .disabled(zoom >= 7.9)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.generation.zoom_by(1.25);
                            cx.notify();
                        })),
                )
                .child(
                    control("inspector-zoom-reset", "Fit", false, cx)
                        .tooltip("Reset zoom and pan (0)")
                        .disabled((zoom - 1.).abs() < 0.001 && pan_x.abs() < 0.5 && pan_y.abs() < 0.5)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.generation.reset_inspector();
                            cx.notify();
                        })),
                );
        }
        let mut viewport_element = div()
            .id("generation-inspector-viewport")
            .role(Role::Group)
            .aria_label("Generation inspector viewport")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .rounded(px(ember::radius::GROUP))
            .bg(cx.theme().group_box)
            .on_scroll(cx.listener(|v, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(40.)).y.as_f32();
                if delta != 0. {
                    v.generation.zoom_by((-delta * 0.0025).exp());
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_pinch(cx.listener(|v, event: &PinchEvent, _, cx| {
                v.generation
                    .zoom_by((1. + event.delta).clamp(0.5, 2.));
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, event: &MouseDownEvent, _, cx| {
                    v.generation.inspector_dragging = true;
                    v.generation.inspector_drag = Some((
                        (event.position.x.as_f32(), event.position.y.as_f32()),
                        v.generation.inspector_pan,
                    ));
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|v, event: &MouseMoveEvent, _, cx| {
                if let Some(((start_x, start_y), start_pan)) = v.generation.inspector_drag
                    && event.pressed_button == Some(MouseButton::Left)
                {
                    let dx = event.position.x.as_f32() - start_x;
                    let dy = event.position.y.as_f32() - start_y;
                    v.generation.inspector_pan = (start_pan.0 + dx, start_pan.1 + dy);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    v.generation.inspector_dragging = false;
                    v.generation.inspector_drag = None;
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    v.generation.inspector_dragging = false;
                    v.generation.inspector_drag = None;
                    cx.notify();
                }),
            );
        if let Some(image) = preview {
            viewport_element = viewport_element.child(
                div()
                    .relative()
                    .left(px(pan_x))
                    .top(px(pan_y))
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_grab()
                    .child(
                        div()
                            .id("expanded-generation")
                            .role(Role::Image)
                            .aria_label("Expanded generation")
                            .w(px((fit_w * zoom).max(32.)))
                            .h(px((fit_h * zoom).max(32.)))
                            .flex_shrink_0()
                            .child(img(image).size_full().object_fit(ObjectFit::Contain)),
                    ),
            );
        } else if is_video_item {
            let help = tools.missing_message().or_else(|| {
                tools.preview_hint()
            }).unwrap_or_else(|| "Preparing video preview…".into());
            viewport_element = viewport_element.child(
                column()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Icon::new(Glyph::Video).text_color(cx.theme().primary))
                    .child(caption(help, cx)),
            );
        } else {
            viewport_element = viewport_element.child(
                column()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(crate::ember::loading("Loading preview…", cx)),
            );
        }
        if is_video_item {
            viewport_element = viewport_element.child(self.generation_play_overlay(item, cx));
        }
        Some(
            column()
                .id("generation-inspector")
                .size_full()
                .min_h_0()
                .track_focus(&state.inspector_focus)
                .role(Role::Group)
                .aria_label("Generation inspector")
                .p(px(ember::space::LG))
                .gap(px(ember::space::MD))
                .child(header)
                .child(viewport_element)
                .when(!is_video_item, |body| body.child(caption(
                    format!(
                        "{} · Scroll or pinch to zoom · Drag to pan · +/−/0 keyboard shortcuts · Escape closes",
                        history_detail(item)
                    ),
                    cx,
                )))
                .into_any_element(),
        )
    }
}

async fn upload_reference(
    api: std::sync::Arc<crate::daemon::Daemon>,
    attachment: Attachment,
) -> anyhow::Result<(u64, String)> {
    let bytes = tokio::fs::read(&attachment.path)
        .await
        .with_context(|| format!("Could not read {}", attachment.filename))?;
    anyhow::ensure!(
        bytes.len() as u64 <= 50 * 1024 * 1024,
        "{} exceeds the 50 MB upload limit",
        attachment.filename
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let blob: Value = checked(
        api.request(Method::POST, "/api/v1/blobs").json(&json!({
            "filename": attachment.filename,
            "mime_type": attachment.mime,
            "draft_id": attachment.lease,
            "data_base64": encoded,
        })),
    )
    .await?
    .json()
    .await?;
    let hash = blob["sha256"]
        .as_str()
        .context("Host returned an invalid reference blob")?
        .to_owned();
    Ok((attachment.id, hash))
}

fn generation_field(
    name: &'static str,
    label: &str,
    input: &Entity<InputState>,
    error: Option<&str>,
    help: &str,
    disabled: bool,
    cx: &App,
) -> Div {
    let label_row = row()
        .gap(px(ember::space::XS))
        .items_center()
        .child(crate::ember::field_label(label.to_owned(), cx))
        .when(!help.is_empty(), |row| {
            row.child(
                crate::ember::icon_button(format!("param-help-{name}"), Glyph::Info, "Field help")
                    .ghost()
                    .size(px(16.))
                    .tooltip(help.to_owned()),
            )
        });
    column()
        .min_w_0()
        .flex_1()
        .gap(px(ember::space::XS))
        .child(label_row)
        .child(
            crate::ember::field(input, cx)
                .small()
                .aria_label(label.to_owned())
                .disabled(disabled),
        )
        .when_some(error, |field, error| {
            field.child(
                div()
                    .id(format!("param-error-{name}"))
                    .role(Role::Alert)
                    .aria_label(error.to_owned())
                    .text_size(px(11.))
                    .text_color(cx.theme().danger)
                    .child(error.to_owned()),
            )
        })
}

fn generation_models<'a>(panel: &'a Value, library: &'a [Value]) -> &'a [Value] {
    if panel["models"].is_array() {
        entries(&panel["models"])
    } else {
        library
    }
}

pub(super) fn generation_models_public<'a>(
    panel: &'a Value,
    library: &'a [Value],
) -> &'a [Value] {
    generation_models(panel, library)
}

fn resolution_matches((width, height): (&str, &str), (w, h): (u32, u32)) -> bool {
    width.trim().parse().ok() == Some(w) && height.trim().parse().ok() == Some(h)
}

fn resolution_label(w: u32, h: u32) -> String {
    format!("{w}×{h}")
}

fn history_value<'a>(item: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(value) = item.get(key).filter(|value| !value.is_null()) {
        return Some(value);
    }
    if let Some(value) = item["metadata"].get(key).filter(|value| !value.is_null()) {
        return Some(value);
    }
    item["params"].get(key).filter(|value| !value.is_null()).or_else(|| {
        (key == "size_bytes")
            .then(|| item["blob"].get(key))
            .flatten()
            .filter(|value| !value.is_null())
    })
}

fn history_param<'a>(item: &'a Value, key: &str) -> Option<&'a Value> {
    item["metadata"]
        .get(key)
        .filter(|value| !value.is_null())
        .or_else(|| item["params"].get(key).filter(|value| !value.is_null()))
        .or_else(|| item.get(key).filter(|value| !value.is_null()))
}

fn history_text(item: &Value, key: &str) -> String {
    history_value(item, key)
        .map(|value| match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(value) => value.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default()
}

fn history_date(item: &Value) -> String {
    let raw = item["created_at"]
        .as_str()
        .or_else(|| item["metadata"]["created_at"].as_str());
    if let Some(raw) = raw {
        return ember::humanize_timestamp(raw);
    }
    if let Some(millis) = item["created_at_ms"].as_i64() {
        return ember::format_datetime_millis(millis);
    }
    let secs = item["created_at"]
        .as_i64()
        .or_else(|| item["metadata"]["created_at"].as_i64());
    secs.map(ember::format_datetime_secs).unwrap_or_default()
}

pub(super) fn is_video(item: &Value) -> bool {
    item["modality"] == "video"
        || item["blob"]["mime_type"]
            .as_str()
            .or_else(|| item["mime_type"].as_str())
            .or_else(|| item["media_type"].as_str())
            .is_some_and(|mime| mime.starts_with("video/"))
}

fn media_icon(item: &Value) -> Glyph {
    if is_video(item) {
        Glyph::Video
    } else {
        Glyph::Image
    }
}

fn history_kind(item: &Value) -> &'static str {
    if is_video(item) { "Video" } else { "Image" }
}

pub(super) fn history_seed(item: &Value) -> Option<i64> {
    history_value(item, "seed").and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
    .filter(|seed| *seed >= 0)
}

fn history_number(item: &Value, key: &str) -> Option<f64> {
    history_value(item, key).and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
}

fn history_u64(item: &Value, key: &str) -> Option<u64> {
    history_number(item, key)
        .filter(|value| *value >= 0.)
        .map(|value| value as u64)
}

fn activity_timing(elapsed: u64, timeout: u64) -> String {
    if timeout > 0 {
        format!(
            "{} elapsed · gives up after {}",
            ember::format_elapsed_secs(elapsed),
            ember::format_elapsed_secs(timeout)
        )
    } else {
        format!("{} elapsed", ember::format_elapsed_secs(elapsed))
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kb = bytes as f64 / 1024.;
    if kb < 1024. {
        return format!("{:.0} KB", kb.max(1.));
    }
    let mb = kb / 1024.;
    format!("{mb:.1} MB")
}

fn format_seconds(seconds: f64) -> String {
    if (seconds - seconds.round()).abs() < 0.05 {
        format!("{}s", seconds.round() as u64)
    } else {
        format!("{seconds:.1}s")
    }
}

fn history_stats(item: &Value) -> Vec<String> {
    let mut stats = Vec::new();
    if let (Some(w), Some(h)) = (history_u64(item, "width"), history_u64(item, "height")) {
        stats.push(format!("{w}×{h}"));
    }
    let model = {
        let id = history_text(item, "model_id");
        if id.is_empty() {
            history_text(item, "model")
        } else {
            id
        }
    };
    if !model.is_empty() {
        stats.push(model_name(&model));
    }
    if let Some(steps) = history_u64(item, "steps") {
        stats.push(format!("{steps} steps"));
    }
    if let Some(seed) = history_seed(item) {
        stats.push(format!("seed {seed}"));
    }
    if let Some(cfg) = history_number(item, "cfg_scale") {
        stats.push(format!("CFG {cfg}"));
    }
    if let Some(guidance) = history_number(item, "guidance") {
        stats.push(format!("guidance {guidance}"));
    }
    if let Some(frames) = history_u64(item, "video_frames") {
        stats.push(format!("{frames} frames"));
    }
    if let Some(fps) = history_number(item, "fps") {
        stats.push(format!("{fps} FPS"));
    }
    if let Some(duration) = history_number(item, "duration_seconds") {
        stats.push(format_seconds(duration));
    }
    stats
}

fn history_detail(item: &Value) -> String {
    let mut parts = vec![history_kind(item).to_owned()];
    parts.extend(history_stats(item));
    if let Some(size) = history_u64(item, "size_bytes") {
        parts.push(format_bytes(size));
    }
    if let Some(mime) = item["blob"]["mime_type"]
        .as_str()
        .or_else(|| item["mime_type"].as_str())
        .or_else(|| item["media_type"].as_str())
    {
        parts.push(mime.to_owned());
    }
    parts.join(" · ")
}

fn history_card_summary(item: &Value) -> String {
    let mut parts = Vec::new();
    if let (Some(w), Some(h)) = (history_u64(item, "width"), history_u64(item, "height")) {
        parts.push(format!("{w}×{h}"));
    }
    if let Some(size) = history_u64(item, "size_bytes") {
        parts.push(format_bytes(size));
    }
    if let Some(cfg) = history_number(item, "cfg_scale") {
        parts.push(format!("CFG {cfg}"));
    }
    if let Some(guidance) = history_number(item, "guidance") {
        parts.push(format!("guidance {guidance}"));
    }
    if let Some(fps) = history_number(item, "fps") {
        parts.push(format!("{fps} FPS"));
    }
    if let Some(duration) = history_number(item, "duration_seconds") {
        parts.push(format_seconds(duration));
    }
    let model = history_text(item, "model_id");
    let model = if model.is_empty() {
        history_text(item, "model")
    } else {
        model
    };
    if !model.is_empty() {
        parts.push(model_name(&model));
    }
    parts.join(" · ")
}

fn history_tooltip(item: &Value) -> String {
    let prompt = history_text(item, "prompt");
    let negative = history_text(item, "negative_prompt");
    let mut lines = vec![prompt];
    if !negative.trim().is_empty() {
        lines.push(format!("Negative: {negative}"));
    }
    lines.push(history_detail(item));
    let date = history_date(item);
    if !date.is_empty() {
        lines.push(date);
    }
    lines.join("\n")
}

fn truncate_prompt(prompt: &str, max_chars: usize) -> String {
    if prompt.chars().count() <= max_chars {
        return prompt.to_owned();
    }
    let mut result: String = prompt.chars().take(max_chars.saturating_sub(1)).collect();
    result.push('…');
    result
}

fn history_has_more(panel: &Value, rows: usize) -> bool {
    panel["has_more"] == true
        || panel["total"]
            .as_u64()
            .is_some_and(|total| total as usize > rows)
}

fn history_total(panel: &Value) -> Option<usize> {
    panel["total"].as_u64().map(|total| total as usize)
}

fn history_matches(item: &Value, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut haystack = history_kind(item).to_owned();
    for key in ["prompt", "negative_prompt", "model_id", "model", "original_filename", "seed"] {
        haystack.push(' ');
        haystack.push_str(&history_text(item, key));
    }
    if let Some(name) = item["blob"]["original_name"].as_str() {
        haystack.push(' ');
        haystack.push_str(name);
    }
    let haystack = haystack.to_lowercase();
    query.split_whitespace().all(|term| haystack.contains(term))
}

fn save_blob(item: &Value) -> Value {
    let mut blob = if item["blob"].is_object() {
        item["blob"].clone()
    } else {
        json!({})
    };
    if let Some(hash) = item["blob"]["sha256"]
        .as_str()
        .or_else(|| item["media_id"].as_str())
        .or_else(|| item["sha256"].as_str())
    {
        blob["sha256"] = json!(hash);
    }
    if let Some(mime) = item["blob"]["mime_type"]
        .as_str()
        .or_else(|| item["mime_type"].as_str())
        .or_else(|| item["media_type"].as_str())
    {
        blob["mime_type"] = json!(mime);
    }
    let filename = ["original_filename", "filename"]
        .into_iter()
        .find_map(|key| history_field_text(item, key))
        .or_else(|| {
            ["original_name", "name"]
                .into_iter()
                .find_map(|key| item["blob"][key].as_str().map(str::to_owned))
        });
    if let Some(filename) = filename {
        blob["original_filename"] = json!(filename);
    }
    blob
}

fn history_field_text(item: &Value, key: &str) -> Option<String> {
    let value = history_value(item, key)?;
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn history_dimensions(item: &Value) -> (f32, f32) {
    let width = history_number(item, "width").unwrap_or(0.) as f32;
    let height = history_number(item, "height").unwrap_or(0.) as f32;
    if width > 0. && height > 0. {
        (width, height)
    } else if is_video(item) {
        (16., 9.)
    } else {
        (4., 3.)
    }
}

fn fit_dimensions(available_w: f32, available_h: f32, width: f32, height: f32) -> (f32, f32) {
    let scale = (available_w / width).min(available_h / height);
    (width * scale, height * scale)
}

#[cfg(test)]
mod tests {
    use super::{history_matches, history_seed, save_blob};
    use crate::domains::generate::draft::output_filename;
    use serde_json::json;

    #[test]
    fn generation_history_search_preserves_seed_and_original_filename() {
        let item = json!({
            "modality": "video",
            "blob": {"sha256": "a".repeat(64), "mime_type": "video/mp4", "original_name": "clip.mp4"},
            "prompt": "Ocean waves",
            "negative_prompt": "blur",
            "original_filename": "ocean.mp4",
            "metadata": {"seed":9007199254740993_i64,"model_id":"example/FilmMaker"}
        });
        assert!(history_matches(&item, "waves"));
        assert!(history_matches(&item, "blur"));
        assert!(history_matches(&item, "waves video filmmaker"));
        assert!(history_matches(&item, "ocean.mp4 clip.mp4 9007199254740993"));
        assert!(!history_matches(&item, "waves image"));
        assert!(!history_matches(&item, "city"));
        assert_eq!(history_seed(&item), Some(9007199254740993));
        let blob = save_blob(&item);
        assert_eq!(output_filename(&blob), "ocean.mp4");
    }
}
