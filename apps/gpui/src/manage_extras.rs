use super::*;
use crate::daemon::checked;
use crate::panels::entries;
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
    #[cfg(voice_enabled)]
    ("vllm-omni", "vLLM-Omni Voice"),
    #[cfg(voice_enabled)]
    ("fish-mlx", "Fish MLX Voice (Experimental)"),
    #[cfg(voice_enabled)]
    ("personaplex", "PersonaPlex Voice"),
];

pub struct ManageState {
    pub library_path: Entity<InputState>,
    pub remove_projector: Option<(String, String)>,
    pub projector_search: Option<crate::domains::models::library::ProjectorSearch>,
    pub vllm_editor: Option<crate::domains::models::vllm::Editor>,
    pub archive_filter: Entity<InputState>,
    pub archive_languages: bool,
    pub archive_remove: Option<(&'static str, String)>,
    pub registry_url: Entity<InputState>,
    pub registry_hosts: Entity<InputState>,
    pub hub_public: bool,
    pub hub_popular: bool,
    pub hub_skip_projector: std::collections::HashSet<String>,
    pub hub_skip_draft: std::collections::HashSet<String>,
    pub hub_acknowledged: std::collections::HashSet<String>,
    pub recommended_skip_companions: std::collections::HashSet<String>,
    pub recommended_skip_drafts: std::collections::HashSet<String>,
    pub model_filter: Entity<InputState>,
    pub model_sort: ModelSort,
    pub deleting_model: Option<String>,
    pub adapters: Vec<Value>,
    pub deleting_adapter: Option<String>,
    pub discover_source: DiscoverSource,
    pub discover_engine: &'static str,
    pub hf_token_input: Entity<InputState>,
    pub hf_token_source: String,
    pub pirate: crate::domains::models::pirate::Form,
    pub integration_status: std::collections::HashMap<(String, bool, String), (Value, Value)>,
    pub extension_recipes: Vec<Value>,
    pub runtime_updates: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
}

impl ManageState {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let library_path =
            cx.new(|cx| InputState::new(window, cx).placeholder("Folder path on this host"));
        cx.subscribe(&library_path, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let archive_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter by title, category or language…")
        });
        cx.subscribe(&archive_filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let registry_url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.org/index.json"));
        let registry_hosts =
            cx.new(|cx| InputState::new(window, cx).placeholder("downloads.example.org"));
        let model_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter models…"));
        cx.subscribe(&model_filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let hf_token_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("hf_…").masked(true));
        let pirate = crate::domains::models::pirate::Form::new(window, cx);
        Self {
            library_path,
            remove_projector: None,
            projector_search: None,
            vllm_editor: None,
            archive_filter,
            archive_languages: false,
            archive_remove: None,
            registry_url,
            registry_hosts,
            hub_public: false,
            hub_popular: false,
            hub_skip_projector: Default::default(),
            hub_skip_draft: Default::default(),
            hub_acknowledged: Default::default(),
            recommended_skip_companions: Default::default(),
            recommended_skip_drafts: Default::default(),
            model_filter,
            model_sort: ModelSort::Largest,
            deleting_model: None,
            adapters: Vec::new(),
            deleting_adapter: None,
            discover_source: DiscoverSource::HuggingFace,
            discover_engine: "llama.cpp",
            hf_token_input,
            hf_token_source: "none".into(),
            pirate,
            integration_status: Default::default(),
            extension_recipes: Vec::new(),
            runtime_updates: None,
            loading: false,
            error: None,
        }
    }

    pub fn open_archive(
        &mut self,
        changed_page: bool,
        data: &Value,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.archive_remove = None;
        if changed_page {
            self.archive_filter
                .update(cx, |input, cx| input.set_value("", w, cx));
            self.archive_languages = false;
        }
        if let Some(registry) = data.get("registry_settings") {
            self.registry_url.update(cx, |input, cx| {
                input.set_value(text(&registry["url"]), w, cx)
            });
            let hosts = panels::entries(&registry["download_hosts"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            self.registry_hosts
                .update(cx, |input, cx| input.set_value(hosts, w, cx));
        }
    }
}

impl Desktop {
    pub fn load_library_extras(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.adapters_request = self.adapters_request.wrapping_add(1);
        let request = self.adapters_request;
        let handle = self.runtime.spawn(async move {
            let adapters = checked(client.request(Method::GET, "/api/v1/adapters"))
                .await
                .ok();
            let adapters = match adapters {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().cloned())
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let token = checked(client.request(Method::GET, "/api/v1/huggingface/token"))
                .await
                .ok();
            let token_source = match token {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["source"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "none".into()),
                None => "none".into(),
            };
            (adapters, token_source)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((list, token_source)) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation == host {
                        v.manage.hf_token_source = token_source;
                    }
                    if v.apply_adapters(host, request, list) {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn apply_adapters(&mut self, host: u64, request: u64, adapters: Vec<Value>) -> bool {
        if host != self.connection_generation || request != self.adapters_request {
            return false;
        }
        self.manage.adapters = adapters;
        true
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

    pub fn register_adapter_kind(&mut self, kind: &'static str, cx: &mut Context<Self>) {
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
                                .json(&json!({ "kind": kind, "name": name, "path": path_str })),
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
                        let count = data["updates"].as_array().map(|a| a.len()).unwrap_or(0);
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

    pub fn confirm_delete_runtime(
        &mut self,
        runtime_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Delete runtime?",
            Some("Remove this runtime from Brazier? The engine files managed by Brazier are removed. This cannot be undone."),
            &[
                PromptButton::Cancel("Cancel".into()),
                PromptButton::Other("Delete runtime".into()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |v, _, cx| {
                    if !v.busy {
                        v.delete_runtime_id(runtime_id.clone(), cx);
                    }
                });
            }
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
                    .json(&json!({ "id": runtime_id })),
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

    pub fn remove_knowledge_source(&mut self, kind: String, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let route_kind = match kind.as_str() {
            "wikipedia" | "kiwix" => kind.as_str(),
            _ => "packs",
        };
        let Ok(id_segment) = crate::workspace::segment(&id) else {
            self.status = "Invalid knowledge source identifier.".into();
            cx.notify();
            return;
        };
        let id_segment = id_segment.to_owned();
        let route_kind = route_kind.to_owned();
        let handle = self.runtime.spawn(async move {
            checked(client.request(
                Method::DELETE,
                &format!("/api/v1/knowledge/{route_kind}/{id_segment}"),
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
        let has_input = !self
            .manage
            .hf_token_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        let src = self.manage.hf_token_source.as_str();
        section_card(cx)
            .child(heading("Hugging Face Token"))
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(
                                crate::ember::field(&self.manage.hf_token_input, cx)
                                    .small()
                                    .aria_label("Hugging Face token"),
                            ),
                    )
                    .child(
                        control("save-hf-token", "Save token", true, cx)
                            .disabled(!has_input || self.manage.loading || self.busy)
                            .on_click(cx.listener(|v, _, window, cx| {
                                let token =
                                    v.manage.hf_token_input.read(cx).value().trim().to_owned();
                                if token.is_empty() {
                                    return;
                                }
                                let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
                                    return;
                                };
                                let handle = v.runtime.spawn(async move {
                                    checked(
                                        client
                                            .request(Method::PUT, "/api/v1/huggingface/token")
                                            .json(&json!({ "token": token })),
                                    )
                                    .await?;
                                    anyhow::Ok(())
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    let res =
                                        handle.await.map_err(anyhow::Error::from).and_then(|r| r);
                                    let _ = this.update_in(cx, |v, window, cx| {
                                        match res {
                                            Ok(()) => {
                                                v.manage.hf_token_source = "stored".into();
                                                v.manage.hf_token_input.update(cx, |s, cx| {
                                                    s.set_value("", window, cx)
                                                });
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
                        r.child(control("clear-hf-token", "Clear", false, cx)
                            .disabled(self.busy)
                            .on_click(
                            cx.listener(|v, _, _, cx| {
                                let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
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
                            }),
                        ))
                    }),
            )
            .child(caption(
                match src {
                    "stored" => "Token saved on host for gated models. Stored locally with owner-only permissions.",
                    "environment" => "Using HF_TOKEN from environment.",
                    _ => "Optional token for license-gated Hugging Face models. Create one at huggingface.co/settings/tokens with read access.",
                },
                cx,
            ))
    }

    pub fn adapters_card(&self, cx: &Context<Self>) -> Div {
        let mut card_div = section_card(cx).child(
            row()
                .justify_between()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Adapters (LoRA / ControlNet)"),
                )
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            control("add-adapter", "Add LoRA…", false, cx)
                                .disabled(self.busy)
                                .on_click(
                                    cx.listener(|v, _, _, cx| v.register_adapter_kind("lora", cx)),
                                ),
                        )
                        .child(
                            control("add-controlnet", "Add ControlNet…", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.register_adapter_kind("controlnet", cx)
                                })),
                        ),
                ),
        );
        if self.manage.adapters.is_empty() {
            card_div = card_div.child(caption("No adapters registered.", cx));
        }
        for (i, a) in self.manage.adapters.iter().enumerate() {
            let id = text(&a["id"]);
            let name = text(&a["name"]);
            let kind = text(&a["kind"]);
            let engines = entries(&a["engines"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let size = a["size_bytes"]
                .as_u64()
                .map(|b| format!("{:.1} MB", b as f64 / 1e6));
            let external = a["external"] == true || a["read_only"] == true;
            let detail = [
                Some(kind.clone()),
                (!engines.is_empty()).then_some(engines),
                size,
                external.then(|| "External".into()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let pending = self.manage.deleting_adapter.as_deref() == Some(id.as_str());
            let del_id = id.clone();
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
                            .child(caption(detail, cx)),
                    )
                    .when(pending, |r| {
                        r.child(
                            row()
                                .gap_2()
                                .child(
                                    control(("confirm-del-adapter", i), "Confirm", true, cx)
                                        .danger()
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.manage.deleting_adapter = None;
                                            v.delete_adapter(del_id.clone(), cx);
                                        })),
                                )
                                .child(
                                    control(("cancel-del-adapter", i), "Cancel", false, cx)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.manage.deleting_adapter = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    .when(!pending, |r| {
                        let del_id = id.clone();
                        r.child(
                            control(("del-adapter", i), "Forget", false, cx)
                                .danger()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.manage.deleting_adapter = Some(del_id.clone());
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        card_div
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
                            control(("rm-ext", i), "Remove", false, cx)
                                .danger()
                                .on_click(cx.listener(move |v, _, _, cx| {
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
                                })),
                        )
                    }),
            );
        }
        card_div
    }
}
