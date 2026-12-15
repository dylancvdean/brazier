use super::draft;
use crate::{
    panels::{entries, supports_media},
    workspace::Action as A,
    *,
};
use draft::Input as Slot;

impl Desktop {
    pub(crate) fn submit_generation(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.page != Page::Generate {
            return;
        }
        let kind = self.generation.kind();
        let prompt = self.fields.generate.read(cx).value().trim().to_owned();
        if prompt.is_empty() {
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
                self.generation.history_id = None;
                self.generation.show_output = true;
                self.start(Job::Work(A::Generate(
                    kind.into(),
                    model,
                    body,
                    self.generation.references.clone(),
                )));
            }
            Err(error) => self.status = error.to_string(),
        }
        cx.notify()
    }

    pub(crate) fn generation_history(&self, cx: &Context<Self>) -> Stateful<Div> {
        let rows = entries(&self.panel["data"]);
        let query = self
            .generation
            .history_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut list = column()
            .id("generation-history")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .px(px(ember::space::SM))
            .gap(px(ember::space::XS))
            .child(
                control("new-generation", "New generation", false, cx)
                    .icon(Glyph::Image)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _window, cx| {
                        let state = &mut v.generation;
                        state.history_id = None;
                        v.video_player = None;
                        state.show_output = false;
                        state.fullscreen_image = false;
                        state.references = Default::default();
                        state.revision += 1;
                        v.preview = None;
                        cx.notify();
                    })),
            )
            .child(
                crate::ember::field(&self.generation.history_search, cx)
                    .small()
                    .aria_label("Search generations"),
            )
            .child(caption("GENERATION HISTORY", cx));
        if rows.is_empty() {
            return list.child(caption("Your creations will appear here.", cx));
        }
        let mut found = false;
        for (i, item) in rows.iter().enumerate() {
            if !history_matches(item, &query) {
                continue;
            }
            found = true;
            let prompt = text(&item["metadata"]["prompt"]);
            let item = item.clone();
            let date = history_date(&item);
            list = list.child(
                crate::ember::button(("generation-history", i))
                    .ghost()
                    .h_auto()
                    .w_full()
                    .px(px(ember::space::SM))
                    .py(px(ember::space::XS))
                    .tooltip(prompt.clone())
                    .accessibility_label(prompt.clone())
                    .disabled(self.busy)
                    .when(
                        self.generation.history_id.as_deref() == item["id"].as_str(),
                        |b| {
                            b.bg(cx.theme().accent)
                                .text_color(cx.theme().primary)
                                .toggled(true)
                        },
                    )
                    .child(
                        row()
                            .gap(px(ember::space::SM))
                            .w_full()
                            .child(self.generation_preview(&item).map_or_else(
                                || {
                                    Icon::new(media_icon(&item))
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
                                            history_kind(&item).to_owned()
                                        } else {
                                            format!("{} · {date}", history_kind(&item))
                                        },
                                        cx,
                                    )),
                            ),
                    )
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.select_generation(&item, window, cx);
                        if !is_video(&item) {
                            v.start(Job::Work(A::Preview(item["blob"].clone())));
                        }
                        cx.notify();
                    })),
            );
        }
        list.when(!found, |list| {
            list.child(caption("No generations match.", cx))
        })
    }

    pub(super) fn generate_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let state = &self.generation;
        let kind = state.kind();
        let mut modes = group(cx);
        for (video, label, icon) in [
            (false, "Image", Glyph::Image),
            (true, "Video", Glyph::Video),
        ] {
            modes = modes.child(
                segment(label, label, video == state.video, cx)
                    .icon(icon)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.generation.video != video {
                            v.generation.switch_modality(video);
                            let library = v.models.clone();
                            v.generation
                                .ensure_model(&v.panel, &library, window, cx);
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
        let mut models = row().flex_wrap().gap(px(ember::space::SM)).child(
            ember::choice_button("default-media", "Host default", state.model.is_empty(), cx)
                .disabled(self.busy)
                .on_click(cx.listener(|v, _, window, cx| {
                    v.generation.select_model(String::new());
                    v.generation.apply_bundle_defaults(&v.panel, window, cx);
                    cx.notify();
                })),
        );
        for (i, model) in available.clone().enumerate() {
            let id = text(&model["id"]);
            models = models.child(
                ember::choice_button(("gen", i), model_name(&id), state.model == id, cx)
                    .tooltip(id.clone())
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if v.generation.model != id {
                            v.generation.select_model(id.clone());
                            v.generation.apply_bundle_defaults(&v.panel, window, cx);
                        }
                        cx.notify();
                    })),
            );
        }
        let model = state.effective_model(&self.panel);
        let available_count = available.clone().count();
        let form = section_card(cx)
            .child(caption("MODEL", cx))
            .child(models)
            .when(state.model.is_empty(), |card| {
                card.child(caption(
                    if state.needs_model(&self.panel) {
                        "No host default set. Select a model or set a default in Manage → Generate."
                            .into()
                    } else if model.is_empty() {
                        "The host will choose its default model.".into()
                    } else {
                        format!("Host default: {}", model_name(model))
                    },
                    cx,
                ))
            })
            .when(available_count == 0, |card| {
                card.child(
                    column()
                        .gap_2()
                        .child(hint(
                            "No image or video models are installed for this media type yet.",
                            cx,
                        ))
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(task(
                                    "generate-models",
                                    "Model library",
                                    A::Visit(Page::Models),
                                    cx,
                                ))
                                .child(task(
                                    "generate-recommended",
                                    "Recommended models",
                                    A::Visit(Page::Recommendations),
                                    cx,
                                ))
                                .child(task(
                                    "generate-discover",
                                    "Download models",
                                    A::Visit(Page::Discover),
                                    cx,
                                )),
                        ),
                )
            })
            .child(caption("PROMPT", cx))
            .child(
                crate::ember::text_area(&self.fields.generate, cx).h(px(92.)),
            )
            .child(generation_field(
                "Negative prompt",
                state.field("negative_prompt"),
                cx,
            ));

        let slots = state.slots(&self.panel);
        let rows = entries(&self.panel["data"]);
        let output = state
            .show_output
            .then(|| {
                rows.iter()
                    .find(|item| item["id"].as_str() == state.history_id.as_deref())
                    .or_else(|| rows.first())
            })
            .flatten();
        let mut body = body
            .child(header)
            .when_some(self.generation_activity_banner(cx), |body, banner| {
                body.child(banner)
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
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                let slots = v.generation.slots(&v.panel);
                                v.generation.references.remove_unsupported(slots);
                                v.generation.revision += 1;
                                cx.notify();
                            })),
                        ),
                )
            })
            .child(self.generation_parameters(cx))
            .child(
                row().justify_end().child(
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
                    .disabled(
                        self.busy
                            || state.needs_model(&self.panel)
                            || self.fields.generate.read(cx).value().trim().is_empty(),
                    )
                    .on_click(cx.listener(|v, _, _, cx| v.submit_generation(cx))),
                ),
            );

        if let Some(item) = output {
            body = body
                .child(heading("Output"))
                .child(self.generation_output(item, cx));
        }
        body
    }

    fn generation_parameters(&self, cx: &Context<Self>) -> Div {
        let state = &self.generation;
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
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, window, cx| {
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
            let mut group = row().flex_wrap().items_end().gap(px(ember::space::SM));
            for &(name, label) in names {
                group = group.child(
                    div()
                        .min_w(px(120.))
                        .flex_1()
                        .child(generation_field(label, state.field(name), cx)),
                );
            }
            params = params.child(group);
        }
        params.child(
            row()
                .items_end()
                .gap(px(ember::space::SM))
                .child(generation_field("Seed", state.field("seed"), cx))
                .child(
                    ember::choice_button(
                        "lock-seed",
                        if state.locked_seed.is_some() { "Unlock seed" } else { "Lock seed" },
                        state.locked_seed.is_some(),
                        cx,
                    )
                    .tooltip("Lock the seed across runs, or unlock it to use a random seed.")
                        .self_end()
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, window, cx| {
                            let state = &mut v.generation;
                            if state.locked_seed.take().is_some() {
                                state.set("seed", "", window, cx);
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
                                    Err(error) => v.status = error.to_string(),
                                }
                            }
                            cx.notify()
                        })),
                )
                .child(
                    control("random-seed", "New random seed", false, cx)
                        .self_end()
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, window, cx| {
                            let next = draft::random_seed();
                            v.generation.lock(next, window, cx);
                            cx.notify();
                        })),
                ),
        )
    }

    fn generation_inputs(&self, slots: &[Slot], cx: &Context<Self>) -> Div {
        let state = &self.generation;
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
                    "Use a first and optional last frame to guide the video."
                } else {
                    "Optionally guide the result with a starting image."
                },
                cx,
            ));
        for &slot in slots {
            let label = slot.label(state.video);
            let mut line = row()
                .gap(px(ember::space::SM))
                .flex_wrap()
                .child(self.generation_picker(label, slot, label, cx));
            for (index, path) in state.references.get(slot).enumerate() {
                let filename = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                line = line.child(
                    control((label, index), format!("{filename} ×"), false, cx)
                        .disabled(self.busy)
                        .tooltip(format!("Remove {filename}"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.generation.references.remove(slot, index);
                            v.generation.revision += 1;
                            cx.notify();
                        })),
                );
                if slot == Slot::Video {
                    let track = Slot::Soundtrack(index);
                    let track_name = state
                        .references
                        .get(track)
                        .next()
                        .and_then(|path| path.file_name())
                        .map(|name| name.to_string_lossy().into_owned());
                    line = line
                        .child(self.generation_picker(
                            ("soundtrack", index),
                            track,
                            track_name.as_deref().unwrap_or("Add soundtrack"),
                            cx,
                        ))
                        .when_some(track_name, |line, name| {
                            line.child(
                                control(("remove-track", index), "Remove soundtrack", false, cx)
                                    .tooltip(format!("Remove {name} and later paired soundtracks"))
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.generation.references.remove(track, 0);
                                        v.generation.revision += 1;
                                        cx.notify();
                                    })),
                            )
                        });
                }
            }
            card = card.child(line);
        }
        card
    }

    fn generation_picker(
        &self,
        id: impl Into<ElementId>,
        slot: Slot,
        label: &str,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label.to_owned(), false, cx)
            .disabled(self.busy)
            .on_click(cx.listener(move |v, _, _, cx| {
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
                                && !v.busy
                                && v.generation.revision == revision
                                && v.generation.effective_model(&v.panel) == model
                            {
                                match v.generation.references.attach(slot, paths) {
                                    Ok(()) => {
                                        v.generation.revision += 1;
                                        v.status.clear();
                                    }
                                    Err(error) => v.status = error.to_string(),
                                }
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }))
    }

    fn generation_output(&self, item: &Value, cx: &Context<Self>) -> Div {
        let reuse = item.clone();
        let blob = &item["blob"];
        let image = self.generation_preview(item);
        let player = self.video_player.as_ref()
            .filter(|(hash, _)| blob["sha256"] == hash.as_str())
            .map(|(_, player)| player.clone());
        let expand = image.is_some() && !is_video(item);
        section_card(cx)
            .child(
                row()
                    .gap(px(ember::space::SM))
                    .child(
                        Icon::new(media_icon(item))
                            .small()
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(ember::type_scale::BODY))
                                    .child(text(&item["metadata"]["prompt"])),
                            )
                            .child(caption(history_detail(item), cx)),
                    ),
            )
            .when_some(image, |card, image| {
                card.child(
                    img(image)
                        .id("generate-preview")
                        .h(px(360.))
                        .w_full()
                        .rounded(px(ember::radius::GROUP))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when_some(player.clone(), |card, player| card.child(player))
            .child(
                row()
                    .flex_wrap()
                    .gap(px(ember::space::SM))
                    .child(
                        control("reuse-gen", "Reuse settings", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.reuse_generation(&reuse, window, cx);
                                cx.notify();
                            })),
                    )
                    .when_some(history_seed(item), |row, seed| {
                        row.child(
                            control("reuse-seed", "Reuse seed", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(move |v, _, window, cx| {
                                    v.generation.lock(seed, window, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!is_video(item), |row| {
                        row.child(
                            task("preview-gen", "Preview", A::Preview(blob.clone()), cx)
                                .disabled(self.busy),
                        )
                    })
                    .when(expand, |row| {
                        row.child(control("expand-image", "Expand image", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.generation.fullscreen_image = true;
                                cx.notify();
                            }),
                        ))
                    })
                    .when(is_video(item) && player.is_none(), |row| {
                        row.child(
                            task(
                                "play-gen",
                                "Play video",
                                A::PlayVideo(blob.clone()),
                                cx,
                            )
                            .disabled(self.busy),
                        )
                    })
                    .when(player.is_some(), |row| row.child(
                        control("close-video", "Close player", false, cx)
                            .on_click(cx.listener(|v, _, _, cx| { v.video_player = None; cx.notify(); }))
                    ))
                    .child(
                        task(
                            "save-gen",
                            "Save to Downloads",
                            A::Save(blob.clone()),
                            cx,
                        )
                        .disabled(self.busy),
                    ),
            )
    }

    fn select_generation(&mut self, item: &Value, window: &mut Window, cx: &mut Context<Self>) {
        if self.video_player.as_ref().is_some_and(|(hash, _)| item["blob"]["sha256"] != hash.as_str()) {
            self.video_player = None;
        }
        // Reflect the selected item's modality and parameters without replacing
        // an in-progress prompt draft.
        let metadata = &item["metadata"];
        let video = is_video(item);
        self.generation.video = video;
        if let Some(model) = metadata["model_id"].as_str().filter(|m| !m.is_empty()) {
            self.generation.model = model.to_owned();
        }
        self.generation.locked_seed = history_seed(item);
        for (name, input) in &self.generation.params {
            let value = metadata[*name]
                .as_str()
                .map(str::to_owned)
                .or_else(|| metadata[*name].as_number().map(ToString::to_string))
                .unwrap_or_default();
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        self.generation.history_id = item["id"].as_str().map(str::to_owned);
        self.generation.show_output = true;
        self.generation.fullscreen_image = false;
    }

    fn reuse_generation(&mut self, item: &Value, window: &mut Window, cx: &mut Context<Self>) {
        self.select_generation(item, window, cx);
        let metadata = &item["metadata"];
        let state = &mut self.generation;
        let video = is_video(item);
        let changed_modality = state.video != video;
        state.video = video;
        if let Some(model) = metadata["model_id"].as_str().filter(|model| !model.is_empty()) {
            state.model = model.to_owned();
        } else if changed_modality {
            state.model.clear();
        }
        state.references = Default::default();
        state.revision += 1;
        state.locked_seed = history_seed(item);
        self.fields.generate.update(cx, |s, cx| {
            s.set_value(text(&metadata["prompt"]), window, cx)
        });
        for (name, input) in &state.params {
            let value = metadata[*name]
                .as_str()
                .map(str::to_owned)
                .or_else(|| metadata[*name].as_number().map(ToString::to_string))
                .unwrap_or_default();
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    fn generation_preview(&self, item: &Value) -> Option<std::sync::Arc<Image>> {
        let hash = item["blob"]["sha256"].as_str()?;
        self.preview
            .as_ref()
            .filter(|(key, _)| key == hash)
            .map(|(_, image)| image.clone())
            .or_else(|| self.image_cache.get(hash).cloned())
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
                                    "{} · {}s elapsed · gives up after {}s",
                                    if current > 0 && total > 0 {
                                        format!("Step {current} of {total}")
                                    } else {
                                        format!("Preparing · {total} steps")
                                    },
                                    elapsed,
                                    timeout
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
                                .disabled(state.stopping || self.busy)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.generation.stopping = true;
                                    v.start(Job::Work(A::CancelGenerate));
                                    cx.notify();
                                })),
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
        if state.waiting_for_other_user {
            return Some(crate::ember::notice_kind(
                format!(
                    "Waiting for another user’s job on {}. Yours starts as soon as it finishes.",
                    self.host_name()
                ),
                crate::ember::NoticeKind::Info,
                cx,
            ));
        }
        None
    }

    pub(super) fn fullscreen_generation(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.generation.fullscreen_image {
            return None;
        }
        let rows = entries(&self.panel["data"]);
        let item = rows
            .iter()
            .find(|item| item["id"].as_str() == self.generation.history_id.as_deref())
            .or_else(|| rows.first())?;
        let image = self.generation_preview(item)?;
        Some(
            column()
                .size_full()
                .min_h_0()
                .p(px(ember::space::LG))
                .gap(px(ember::space::MD))
                .child(
                    control("close-expanded-image", "Back to Generate", false, cx).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.generation.fullscreen_image = false;
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    img(image)
                        .id("expanded-generation")
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .object_fit(ObjectFit::Contain),
                ),
        )
    }
}

fn generation_field(label: &str, input: &Entity<InputState>, cx: &App) -> Div {
    column()
        .min_w_0()
        .flex_1()
        .gap(px(ember::space::XS))
        .child(crate::ember::field_label(label.to_owned(), cx))
        .child(crate::ember::field(input, cx).small().aria_label(label.to_owned()))
}

fn resolution_matches((width, height): (&str, &str), (w, h): (u32, u32)) -> bool {
    width.trim().parse().ok() == Some(w) && height.trim().parse().ok() == Some(h)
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

fn resolution_label(w: u32, h: u32) -> String {
    let ratio = match (w, h) {
        (1280, 720) => Some("720p"),
        (720, 1280) => Some("720p portrait"),
        (1024, 768) => Some("4:3"),
        (768, 1024) => Some("3:4"),
        (1024, 1024) | (768, 768) | (512, 512) => Some("1:1"),
        (832, 480) | (480, 832) => Some("16:9"),
        _ => None,
    };
    ratio
        .map(|label| format!("{w}×{h} · {label}"))
        .unwrap_or_else(|| format!("{w}×{h}"))
}

fn history_date(item: &Value) -> String {
    let raw = item["created_at"]
        .as_str()
        .or_else(|| item["metadata"]["created_at"].as_str());
    let Some(raw) = raw else {
        return String::new();
    };
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(raw) {
        date.with_timezone(&chrono::Local)
            .format("%b %-d, %H:%M")
            .to_string()
    } else {
        raw.chars().take(16).collect()
    }
}

fn is_video(item: &Value) -> bool {
    item["modality"] == "video"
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
    item["metadata"]["seed"].as_i64().filter(|seed| *seed >= 0)
}

fn history_detail(item: &Value) -> String {
    let meta = &item["metadata"];
    [
        Some(history_kind(item).to_owned()),
        meta["width"]
            .as_u64()
            .zip(meta["height"].as_u64())
            .map(|(w, h)| format!("{w}×{h}")),
        meta["steps"].as_u64().map(|n| format!("{n} steps")),
        history_seed(item).map(|n| format!("seed {n}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn history_matches(item: &Value, query: &str) -> bool {
    ["prompt", "negative_prompt"]
        .into_iter()
        .any(|key| text(&item["metadata"][key]).to_lowercase().contains(query))
}

#[cfg(test)]
mod tests {
    use super::{history_matches, history_seed, resolution_matches};
    use serde_json::json;

    #[test]
    fn resolution_preset_tracks_both_editable_dimensions() {
        assert!(resolution_matches(("1024", " 768 "), (1024, 768)));
        assert!(!resolution_matches(("768", "1024"), (1024, 768)));
        assert!(!resolution_matches(("", "768"), (1024, 768)));
    }

    #[test]
    fn history_search_includes_both_prompts_and_preserves_exact_seed() {
        let item = json!({"metadata":{"prompt":"Mountain lake","negative_prompt":"Fog","seed":9007199254740993_i64}});
        assert!(history_matches(&item, "lake"));
        assert!(history_matches(&item, "fog"));
        assert!(!history_matches(&item, "city"));
        assert_eq!(history_seed(&item), Some(9007199254740993));
    }
}
