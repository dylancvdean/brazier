pub(super) mod requests;

use crate::*;
use crate::workspace::Action as A;
use crate::panels::{entries, supports_media};

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    pane.child(view.workspace_panel(cx, |body| view.generate_panel(body, cx)))
}

impl Desktop {
    pub(crate) fn submit_generation(&mut self, cx: &mut Context<Self>) {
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
}
