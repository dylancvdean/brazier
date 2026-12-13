use super::*;
use crate::daemon::checked;
use reqwest::Method;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModelSort {
    Name,
    Largest,
    Smallest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DiscoverSource {
    HuggingFace,
    PirateFace,
}

pub const DISCOVER_ENGINES: &[(&str, &str)] = &[
    ("llama.cpp", "GGUF (llama.cpp)"),
    ("mlx-lm", "MLX Text"),
    ("mlx-vlm", "MLX Vision"),
    ("whisper.cpp", "Whisper ASR"),
    ("streaming-asr", "Streaming ASR"),
    ("stable-diffusion.cpp", "Image / Video"),
    ("personaplex", "Voice"),
];

pub struct ManageState {
    pub model_filter: Entity<InputState>,
    pub model_sort: ModelSort,
    pub deleting_model: Option<String>,
    pub adapters: Vec<Value>,
    pub discover_source: DiscoverSource,
    pub discover_engine: &'static str,
    pub hf_token_input: Entity<InputState>,
    pub hf_token_source: String,
    pub pirate_query: Entity<InputState>,
    pub pirate_catalogue: Vec<Value>,
    pub pirate_torrents: Vec<Value>,
    pub extension_recipes: Vec<Value>,
    pub runtime_updates: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
}

impl ManageState {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let model_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter models…"));
        cx.subscribe(&model_filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let hf_token_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("hf_…").masked(true));
        let pirate_query =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search Pirate Face P2P index…"));
        cx.subscribe(&pirate_query, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            model_filter,
            model_sort: ModelSort::Name,
            deleting_model: None,
            adapters: Vec::new(),
            discover_source: DiscoverSource::HuggingFace,
            discover_engine: "llama.cpp",
            hf_token_input,
            hf_token_source: "none".into(),
            pirate_query,
            pirate_catalogue: Vec::new(),
            pirate_torrents: Vec::new(),
            extension_recipes: Vec::new(),
            runtime_updates: None,
            loading: false,
            error: None,
        }
    }
}

impl Desktop {
    pub fn load_library_extras(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            let adapters = checked(client.request(Method::GET, "/api/v1/adapters"))
                .await
                .ok();
            let list = match adapters {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().cloned())
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            list
        });
        cx.spawn(async move |this, cx| {
            if let Ok(list) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    v.manage.adapters = list;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn delete_model_from_disk(&mut self, model_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.manage.deleting_model = None;
        self.manage.loading = true;
        self.manage.error = None;
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::DELETE, "/api/v1/models")
                    .json(&json!({ "model_id": model_id })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.loading = false;
                match result {
                    Ok(()) => {
                        v.notice = "Model deleted from disk.".into();
                        v.start(Job::Refresh);
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn register_adapter_file(&mut self, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = pick.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |v, cx| {
                    let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
                        return;
                    };
                    let path_str = path.display().to_string();
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("adapter")
                        .to_owned();
                    let handle = v.runtime.spawn(async move {
                        checked(
                            client
                                .request(Method::POST, "/api/v1/adapters/register")
                                .json(&json!({ "kind": "lora", "name": name, "path": path_str })),
                        )
                        .await?;
                        anyhow::Ok(())
                    });
                    cx.spawn(async move |this, cx| {
                        let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
                        let _ = this.update(cx, |v, cx| {
                            match res {
                                Ok(()) => {
                                    v.notice = "Adapter registered.".into();
                                    v.load_library_extras(cx);
                                }
                                Err(e) => v.manage.error = Some(format!("{e:#}")),
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                });
            }
        })
        .detach();
    }

    pub fn delete_adapter(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::POST, "/api/v1/adapters/forget")
                    .json(&json!({ "id": id })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(())) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    v.load_library_extras(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn load_pirateface(&mut self, update_index: bool, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.manage.loading = true;
        self.manage.error = None;
        let handle = self.runtime.spawn(async move {
            if update_index {
                let _ = checked(
                    client
                        .request(Method::POST, "/api/v1/models/pirateface/catalogue")
                        .json(&json!({})),
                )
                .await?;
            }
            let cat = checked(client.request(Method::GET, "/api/v1/models/pirateface/catalogue"))
                .await
                .ok();
            let catalogue = match cat {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| {
                        v["models"]
                            .as_array()
                            .or_else(|| v["data"].as_array())
                            .cloned()
                    })
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let tor = checked(client.request(Method::GET, "/api/v1/models/pirateface/torrents"))
                .await
                .ok();
            let torrents = match tor {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| {
                        v["torrents"]
                            .as_array()
                            .or_else(|| v["data"].as_array())
                            .cloned()
                    })
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            anyhow::Ok((catalogue, torrents))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.loading = false;
                match result {
                    Ok((cat, tor)) => {
                        v.manage.pirate_catalogue = cat;
                        v.manage.pirate_torrents = tor;
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn pirateface_torrent_action(
        &mut self,
        hash: String,
        action: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(
                        Method::POST,
                        &format!("/api/v1/models/pirateface/torrents/{hash}"),
                    )
                    .json(&json!({ "action": action })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok(()) => v.load_pirateface(false, cx),
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_extension_recipes(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            let resp = checked(client.request(Method::GET, "/api/v1/engines/recipes"))
                .await
                .ok();
            match resp {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| {
                        v["recipes"]
                            .as_array()
                            .or_else(|| v["data"].as_array())
                            .cloned()
                    })
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        });
        cx.spawn(async move |this, cx| {
            if let Ok(recipes) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    v.manage.extension_recipes = recipes;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn check_runtime_updates(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.manage.loading = true;
        let handle = self.runtime.spawn(async move {
            let data = checked(
                client
                    .request(Method::POST, "/api/v1/runtimes/check-updates")
                    .json(&json!({})),
            )
            .await?
            .json::<Value>()
            .await?;
            anyhow::Ok(data)
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.loading = false;
                match res {
                    Ok(data) => {
                        let count = data["updates"]
                            .as_array()
                            .map(|a| a.len())
                            .unwrap_or(0);
                        v.manage.runtime_updates = Some(if count == 0 {
                            "All managed runtimes are up to date.".into()
                        } else {
                            format!("{count} runtime update(s) available.")
                        });
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn delete_runtime_id(&mut self, runtime_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::DELETE, "/api/v1/runtimes")
                    .json(&json!({ "runtime_id": runtime_id })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match res {
                    Ok(()) => {
                        v.notice = "Runtime removed.".into();
                        v.start(Job::Work(Command::Visit(Page::Runtimes)));
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn remove_knowledge_source(
        &mut self,
        kind: String,
        id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let route_kind = match kind.as_str() {
            "wikipedia" => "wikipedia",
            "kiwix" => "kiwix",
            _ => "packs",
        };
        let handle = self.runtime.spawn(async move {
            checked(client.request(
                Method::DELETE,
                &format!("/api/v1/knowledge/{route_kind}/{id}"),
            ))
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match res {
                    Ok(()) => {
                        v.notice = "Knowledge source removed.".into();
                        v.start(Job::Work(Command::Visit(Page::Knowledge)));
                    }
                    Err(e) => v.status = format!("{e:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn import_knowledge_folder(&mut self, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = pick.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |v, cx| {
                    let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
                        return;
                    };
                    let path_str = dir.display().to_string();
                    let name = dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Local Documents")
                        .to_owned();
                    let handle = v.runtime.spawn(async move {
                        checked(
                            client
                                .request(Method::POST, "/api/v1/knowledge/imports")
                                .json(&json!({ "name": name, "path": path_str })),
                        )
                        .await?;
                        anyhow::Ok(())
                    });
                    cx.spawn(async move |this, cx| {
                        let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
                        let _ = this.update(cx, |v, cx| {
                            match res {
                                Ok(()) => {
                                    v.notice = "Document folder imported into Knowledge.".into();
                                    v.start(Job::Work(Command::Visit(Page::Knowledge)));
                                }
                                Err(e) => v.status = format!("{e:#}"),
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                });
            }
        })
        .detach();
    }

    pub fn hf_token_card(&self, cx: &Context<Self>) -> Div {
        let has_input = !self.manage.hf_token_input.read(cx).value().trim().is_empty();
        let src = self.manage.hf_token_source.as_str();
        section_card(cx)
            .child(heading("Hugging Face Token"))
            .child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.manage.hf_token_input).small()))
                    .child(
                        control("save-hf-token", "Save token", true, cx)
                            .disabled(!has_input || self.manage.loading)
                            .on_click(cx.listener(|v, _, window, cx| {
                                let token = v.manage.hf_token_input.read(cx).value().trim().to_owned();
                                if token.is_empty() {
                                    return;
                                }
                                let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
                                    return;
                                };
                                v.manage
                                    .hf_token_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                let handle = v.runtime.spawn(async move {
                                    checked(
                                        client
                                            .request(Method::PUT, "/api/v1/huggingface/token")
                                            .json(&json!({ "token": token })),
                                    )
                                    .await?;
                                    anyhow::Ok(())
                                });
                                cx.spawn(async move |this, cx| {
                                    let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
                                    let _ = this.update(cx, |v, cx| {
                                        match res {
                                            Ok(()) => {
                                                v.manage.hf_token_source = "stored".into();
                                                v.notice = "Hugging Face token saved.".into();
                                            }
                                            Err(e) => v.manage.error = Some(format!("{e:#}")),
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .when(src == "stored", |r| {
                        r.child(
                            control("clear-hf-token", "Clear", false, cx).on_click(cx.listener(
                                |v, _, _, cx| {
                                    let Some(client) = v.queue_client.as_ref().map(|q| q.api())
                                    else {
                                        return;
                                    };
                                    let handle = v.runtime.spawn(async move {
                                        checked(
                                            client.request(Method::DELETE, "/api/v1/huggingface/token"),
                                        )
                                        .await?;
                                        anyhow::Ok(())
                                    });
                                    cx.spawn(async move |this, cx| {
                                        if let Ok(Ok(())) = handle.await {
                                            let _ = this.update(cx, |v, cx| {
                                                v.manage.hf_token_source = "none".into();
                                                v.notice = "Hugging Face token cleared.".into();
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                },
                            )),
                        )
                    }),
            )
            .child(caption(
                match src {
                    "stored" => "Token saved on host for gated models.",
                    "environment" => "Using HF_TOKEN from environment.",
                    _ => "Optional token for license-gated Hugging Face models.",
                },
                cx,
            ))
    }

    pub fn adapters_card(&self, cx: &Context<Self>) -> Div {
        let mut card_div = section_card(cx).child(
            row()
                .justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Adapters (LoRA / ControlNet)"))
                .child(
                    control("add-adapter", "Register local file…", false, cx)
                        .on_click(cx.listener(|v, _, _, cx| v.register_adapter_file(cx))),
                ),
        );
        if self.manage.adapters.is_empty() {
            card_div = card_div.child(caption("No adapters registered.", cx));
        }
        for (i, a) in self.manage.adapters.iter().enumerate() {
            let id = text(&a["id"]);
            let name = text(&a["name"]);
            let kind = text(&a["kind"]);
            card_div = card_div.child(
                row()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_between()
                    .child(
                        column()
                            .child(if name.is_empty() { id.clone() } else { name })
                            .child(caption(kind, cx)),
                    )
                    .child(
                        control(("del-adapter", i), "Forget", false, cx).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.delete_adapter(id.clone(), cx);
                            },
                        )),
                    ),
            );
        }
        card_div
    }

    pub fn pirateface_panel(&self, cx: &Context<Self>) -> Div {
        let m = &self.manage;
        let query = m.pirate_query.read(cx).value().to_lowercase();
        let mut col = column().gap_3().child(
            row()
                .gap_2()
                .child(div().flex_1().child(Input::new(&m.pirate_query)))
                .child(
                    control("pf-refresh", "Refresh", false, cx)
                        .disabled(m.loading)
                        .on_click(cx.listener(|v, _, _, cx| v.load_pirateface(false, cx))),
                )
                .child(
                    control("pf-update", "Update Index", true, cx)
                        .disabled(m.loading)
                        .on_click(cx.listener(|v, _, _, cx| v.load_pirateface(true, cx))),
                ),
        );
        if let Some(err) = &m.error {
            col = col.child(notice(err, cx));
        }
        if !m.pirate_torrents.is_empty() {
            let mut tor_card = section_card(cx).child(heading("Active Torrents"));
            for (i, t) in m.pirate_torrents.iter().enumerate() {
                let hash = text(&t["info_hash"]);
                let name = text(&t["name"]);
                let status = text(&t["status"]);
                let pct = t["progress"].as_f64().unwrap_or(0.0) * 100.0;
                let h_pause = hash.clone();
                let h_resume = hash.clone();
                let h_remove = hash.clone();
                tor_card = tor_card.child(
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
                                .child(name)
                                .child(caption(format!("{status} · {pct:.1}%"), cx)),
                        )
                        .child(
                            row()
                                .gap_1()
                                .child(
                                    control(("pf-pause", i), "Pause", false, cx).on_click(
                                        cx.listener(move |v, _, _, cx| {
                                            v.pirateface_torrent_action(
                                                h_pause.clone(),
                                                "pause",
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    control(("pf-resume", i), "Resume", false, cx).on_click(
                                        cx.listener(move |v, _, _, cx| {
                                            v.pirateface_torrent_action(
                                                h_resume.clone(),
                                                "resume",
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    control(("pf-rm", i), "Remove", false, cx).on_click(
                                        cx.listener(move |v, _, _, cx| {
                                            v.pirateface_torrent_action(
                                                h_remove.clone(),
                                                "remove",
                                                cx,
                                            );
                                        }),
                                    ),
                                ),
                        ),
                );
            }
            col = col.child(tor_card);
        }
        let filtered: Vec<&Value> = m
            .pirate_catalogue
            .iter()
            .filter(|item| {
                query.is_empty()
                    || text(&item["name"]).to_lowercase().contains(&query)
                    || text(&item["repo_id"]).to_lowercase().contains(&query)
            })
            .take(30)
            .collect();
        let mut cat_card = section_card(cx).child(heading(format!(
            "Catalogue ({} shown)",
            filtered.len()
        )));
        if filtered.is_empty() {
            cat_card = cat_card.child(caption(
                "No Pirate Face index loaded yet. Click Update Index to fetch the P2P catalogue.",
                cx,
            ));
        }
        for item in filtered {
            let name = text(&item["name"]);
            let repo = text(&item["repo_id"]);
            let size_gb = item["size_bytes"].as_u64().unwrap_or(0) as f64 / 1e9;
            cat_card = cat_card.child(
                column()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(if name.is_empty() { repo } else { name })
                    .child(caption(format!("{size_gb:.1} GB"), cx)),
            );
        }
        col.child(cat_card)
    }

    pub fn extension_engines_card(&self, cx: &Context<Self>) -> Div {
        let mut card_div = section_card(cx).child(
            row()
                .justify_between()
                .child(heading("Extension Engines"))
                .child(
                    control("load-ext-recipes", "Refresh recipes", false, cx)
                        .on_click(cx.listener(|v, _, _, cx| v.load_extension_recipes(cx))),
                ),
        );
        if self.manage.extension_recipes.is_empty() {
            card_div = card_div.child(caption(
                "Click Refresh recipes to browse installable extension engine recipes.",
                cx,
            ));
        }
        for (i, r) in self.manage.extension_recipes.iter().enumerate() {
            let id = text(&r["id"]);
            let name = text(&r["name"]);
            let summary = text(&r["summary"]);
            let installed = r["installed"].as_bool().unwrap_or(false);
            let remove_id = id.clone();
            card_div = card_div.child(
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
                            .child(if name.is_empty() { id.clone() } else { name })
                            .when(!summary.is_empty(), |d| d.child(caption(summary, cx))),
                    )
                    .when(installed, |row_div| {
                        row_div.child(
                            control(("rm-ext", i), "Remove", false, cx).on_click(cx.listener(
                                move |v, _, _, cx| {
                                    let Some(client) = v.queue_client.as_ref().map(|q| q.api())
                                    else {
                                        return;
                                    };
                                    let eid = remove_id.clone();
                                    let handle = v.runtime.spawn(async move {
                                        checked(client.request(
                                            Method::DELETE,
                                            &format!("/api/v1/engines/{eid}"),
                                        ))
                                        .await?;
                                        anyhow::Ok(())
                                    });
                                    cx.spawn(async move |this, cx| {
                                        if let Ok(Ok(())) = handle.await {
                                            let _ = this.update(cx, |v, cx| {
                                                v.load_extension_recipes(cx);
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                },
                            )),
                        )
                    }),
            );
        }
        card_div
    }
}
