use super::*;
use crate::daemon::checked;
use crate::panels::entries;
use reqwest::Method;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Features,
    Token,
    Checklist,
    Models,
    Background,
}

pub struct Welcome {
    pub stage: Stage,
    pub wanted: Vec<&'static str>,
    pub computer_use: bool,
    pub custom_runtimes: bool,
    pub token_input: Entity<InputState>,
    pub token_source: String,
    pub hardware: Value,
    pub toolchain: Value,
    pub recommendations: Value,
    pub setup_output: String,
    pub queued: std::collections::HashSet<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub initialized: bool,
    pub persistent_agent: bool,
    pub dreaming: bool,
    pub dreaming_mode: &'static str,
    pub background_overview: Value,
    pub background_runtime: Value,
    pub background_allowed: bool,
    pub background_reason: String,
    pub first_responsibility: Entity<InputState>,
    pub background_loads: u64,
}

const FEATURES: &[(&str, &str, &str)] = &[
    ("text", "Chat", "Talk with a model running on this machine."),
    (
        "agent",
        "Agent",
        "Let a model edit files and run commands in a folder you choose.",
    ),
    ("image", "Image", "Make images from a prompt."),
    ("video", "Video", "Make short clips from a prompt."),
    #[cfg(voice_enabled)]
    ("voice", "Voice (alpha)", "Speak with a model in real time."),
];

fn platform_lines(hardware: &Value) -> Vec<String> {
    let os = text(&hardware["os"]).to_ascii_lowercase();
    let arch = text(&hardware["architecture"]).to_ascii_lowercase();
    let mut lines = Vec::new();
    if os == "macos" {
        if arch.contains("arm") || arch.contains("aarch64") {
            lines.push("Apple silicon Mac: MLX text and vision models are supported.".into());
            lines.push("Metal runs llama.cpp and stable-diffusion.cpp models.".into());
        } else {
            lines.push("Intel Mac: MLX models are unavailable; use llama.cpp models.".into());
        }
    } else if os == "windows" {
        lines.push(
            "Windows: llama.cpp and stable-diffusion.cpp run on CPU or a supported GPU.".into(),
        );
    } else if os == "linux" {
        lines.push(
            "Linux: llama.cpp runs on CPU, CUDA, ROCm, or Vulkan depending on the host.".into(),
        );
    }
    lines.push("Building or installing custom tools may require uv, git, and a compiler.".into());
    lines
}

impl Welcome {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let token_input = cx.new(|cx| InputState::new(window, cx).placeholder("hf_…").masked(true));
        let first_responsibility = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional: e.g. Check this project’s releases every morning")
        });
        cx.subscribe(&token_input, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        cx.subscribe(&first_responsibility, |_, _, _: &InputEvent, cx| {
            cx.notify()
        })
        .detach();
        Self {
            stage: Stage::Features,
            wanted: vec!["text"],
            computer_use: false,
            custom_runtimes: false,
            token_input,
            token_source: "none".into(),
            hardware: Value::Null,
            toolchain: Value::Null,
            recommendations: Value::Null,
            setup_output: String::new(),
            queued: Default::default(),
            loading: false,
            error: None,
            initialized: false,
            persistent_agent: false,
            dreaming: false,
            dreaming_mode: "ask",
            background_overview: Value::Null,
            background_runtime: Value::Null,
            background_allowed: true,
            background_reason: String::new(),
            first_responsibility,
            background_loads: 0,
        }
    }

    /// Whether a completion recorded in the local appearance file should be
    /// migrated to the host preference instead of reopening onboarding.
    pub fn local_fallback_completed(
        local_host: bool,
        host_completed: bool,
        local_done: bool,
    ) -> bool {
        local_host && !host_completed && local_done
    }

    /// Pure auto-open rule used by tests. Force overrides everything; otherwise
    /// onboarding opens whenever the host preference has not been completed,
    /// regardless of whether models are already installed on the host.
    pub fn auto_open_decision(host_completed: bool, migrated_local: bool, force: bool) -> bool {
        force || (!host_completed && !migrated_local)
    }

    pub fn should_auto_open(host_completed: bool, migrated_local: bool, _models: &[Value]) -> bool {
        if cfg!(test) {
            return false;
        }
        let force = std::env::var("BRAZIER_FORCE_WELCOME").is_ok_and(|v| v == "1");
        Self::auto_open_decision(host_completed, migrated_local, force)
    }

    fn needs_query(&self) -> String {
        format!(
            "/api/v1/toolchain?custom_runtimes={}&voice={}&computer_use={}&video={}",
            self.custom_runtimes,
            self.wanted.contains(&"voice"),
            self.computer_use,
            self.wanted.contains(&"video")
        )
    }

    fn needs_body(&self) -> Value {
        json!({
            "custom_runtimes": self.custom_runtimes,
            "voice": self.wanted.contains(&"voice"),
            "computer_use": self.computer_use,
            "video": self.wanted.contains(&"video"),
        })
    }
}

impl Desktop {
    pub fn open_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_return = window.focused(cx);
        self.picker = Some(Picker::Welcome);
        // Every open starts from a clean slate and refetches host state.
        self.welcome.stage = Stage::Features;
        self.welcome.wanted = vec!["text"];
        self.welcome.computer_use = false;
        self.welcome.custom_runtimes = false;
        self.welcome.token_source = "none".into();
        self.welcome.hardware = Value::Null;
        self.welcome.toolchain = Value::Null;
        self.welcome.recommendations = Value::Null;
        self.welcome.setup_output.clear();
        self.welcome.queued.clear();
        self.welcome.loading = false;
        self.welcome.error = None;
        self.welcome.persistent_agent = false;
        self.welcome.dreaming = false;
        self.welcome.dreaming_mode = "ask";
        self.welcome.background_overview = Value::Null;
        self.welcome.background_runtime = Value::Null;
        self.welcome.background_allowed = true;
        self.welcome.background_reason.clear();
        self.welcome
            .token_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.welcome
            .first_responsibility
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.overlay_focus.focus(window, cx);
        self.welcome_load_initial(cx);
        self.welcome_load_recommendations(cx);
        cx.notify();
    }

    pub fn finish_welcome(
        &mut self,
        show_downloads: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.welcome.loading {
            return;
        }
        if self.welcome.computer_use
            && let Some(client) = self.queue_client.as_ref().map(|q| q.api())
        {
            self.welcome.loading = true;
            self.welcome.error = None;
            let handle = self.runtime.spawn(async move {
                let data = crate::workspace::get(&client, crate::workspace::MODES).await?;
                let mut modes = data["modes"].clone();
                if modes.is_object() && modes["computer"] != true {
                    modes["computer"] = json!(true);
                    crate::workspace::put(
                        &client,
                        crate::workspace::MODES,
                        json!({"modes": modes}),
                    )
                    .await?;
                }
                anyhow::Ok(())
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
                let _ = this.update_in(cx, |v, window, cx| {
                    v.welcome.loading = false;
                    match result {
                        Ok(()) => v.save_welcome_to_host(show_downloads, window, cx),
                        Err(error) => {
                            v.welcome.error =
                                Some(format!("Could not turn on Computer Use mode · {error:#}"));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        self.save_welcome_to_host(show_downloads, window, cx);
    }

    /// Persist onboarding completion and background-task consent on the host,
    /// then close the walkthrough. The local appearance flag is only a fallback.
    fn save_welcome_to_host(
        &mut self,
        show_downloads: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            self.complete_welcome_local(show_downloads, window, cx);
            return;
        };
        let host = client.generation;
        let persistent = self.welcome.persistent_agent && self.welcome.background_allowed;
        let dreaming = self.welcome.dreaming;
        let dreaming_mode = if dreaming {
            self.welcome.dreaming_mode
        } else {
            "off"
        };
        let first = self
            .welcome
            .first_responsibility
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let overview = self.welcome.background_overview.clone();
        let existing_enabled = overview["settings"]["enabled"] == true;
        let timezone = text(&overview["settings"]["timezone"]);
        let offset = overview["settings"]["utc_offset_minutes"].as_i64();
        let system_timezone = text(&overview["system_timezone"]);
        let system_offset = overview["system_utc_offset_minutes"].as_i64();
        let (timezone_name, offset_minutes) = if !timezone.is_empty() && timezone != "UTC" {
            (timezone, offset.unwrap_or(0))
        } else if !system_timezone.is_empty() && system_timezone != "UTC" {
            (system_timezone, system_offset.unwrap_or(0))
        } else {
            (timezone, offset.unwrap_or(0))
        };
        self.welcome.loading = true;
        self.welcome.error = None;
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::PUT, "/api/v1/preferences/welcome")
                    .json(&json!({"completed": true})),
            )
            .await?;
            let enabled = existing_enabled || persistent || dreaming;
            let mut settings = json!({
                "enabled": enabled,
                "persistent_agent_enabled": persistent,
                "onboarding_completed": true,
            });
            if !timezone_name.is_empty() {
                settings["timezone"] = json!(timezone_name);
                settings["utc_offset_minutes"] = json!(offset_minutes);
            }
            checked(
                client
                    .request(Method::PUT, "/api/v1/automations/settings")
                    .json(&settings),
            )
            .await?;
            checked(
                client
                    .request(Method::PUT, "/api/v1/memories/settings")
                    .json(&json!({"dreaming": dreaming_mode})),
            )
            .await?;
            if persistent && !first.is_empty() {
                let overview =
                    crate::workspace::get(&client, "/api/v1/automations/overview").await?;
                if let Some(agent) = overview["agents"].as_array().and_then(|agents| {
                    agents
                        .iter()
                        .find(|agent| agent["is_primary"] == true && agent["status"] != "retired")
                }) {
                    let id = text(&agent["id"]);
                    let safe = crate::workspace::segment(&id)?;
                    let path = format!("/api/v1/automations/agents/{safe}/goals");
                    crate::workspace::post(
                        &client,
                        &path,
                        json!({
                            "title": first,
                            "instructions": "",
                            "success_criteria": "",
                            "cadence_minutes": 720
                        }),
                    )
                    .await?;
                }
            }
            anyhow::Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |v, window, cx| {
                if v.connection_generation != host {
                    return;
                }
                v.welcome.loading = false;
                match result {
                    Ok(()) => v.complete_welcome_local(show_downloads, window, cx),
                    Err(error) => {
                        v.welcome.error =
                            Some(format!("Could not save onboarding on the host · {error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn complete_welcome_local(
        &mut self,
        show_downloads: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut settings = self.appearance.clone();
        if !settings.is_object() {
            settings = json!({});
        }
        settings["welcome_done"] = json!(true);
        if cfg!(test) || settings::appearance::save(&settings).is_ok() {
            self.appearance = settings;
        }
        if show_downloads {
            self.open_downloads(window, cx);
        } else {
            self.dismiss_picker(window, cx);
        }
    }

    fn welcome_load_initial(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.welcome.background_loads = self.welcome.background_loads.wrapping_add(1);
        let load = self.welcome.background_loads;
        let host = client.generation;
        let handle = self.runtime.spawn(async move {
            let token =
                match checked(client.request(Method::GET, "/api/v1/huggingface/token")).await {
                    Ok(response) => response.json::<Value>().await.unwrap_or_default(),
                    Err(_) => Value::default(),
                };
            let hw = checked(client.request(Method::GET, "/api/v1/hardware"))
                .await
                .ok();
            let hw_json = match hw {
                Some(r) => r.json::<Value>().await.unwrap_or_default(),
                None => Value::Null,
            };
            let overview =
                match checked(client.request(Method::GET, "/api/v1/automations/overview")).await {
                    Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
                    Err(_) => Value::Null,
                };
            let runtime =
                match checked(client.request(Method::GET, "/api/v1/runtime/settings")).await {
                    Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
                    Err(_) => Value::Null,
                };
            (token, hw_json, overview, runtime)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((token, hw, overview, runtime)) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation != host || v.welcome.background_loads != load {
                        return;
                    }
                    if let Some(src) = token["source"].as_str() {
                        v.welcome.token_source = src.to_owned();
                    }
                    if hw.is_object() {
                        v.welcome.hardware = hw;
                    }
                    v.welcome.background_runtime = runtime;
                    if overview.is_object() {
                        let already = overview["settings"]["onboarding_completed"] == true;
                        v.welcome.background_allowed =
                            overview["access"]["persistent_agent_allowed"] != false;
                        v.welcome.background_reason =
                            text(&overview["access"]["reason"]);
                        if already {
                            v.welcome.persistent_agent =
                                overview["settings"]["persistent_agent_enabled"] == true
                                    && v.welcome.background_allowed;
                            let dreaming = text(&overview["memory_preference"]["dreaming"]);
                            v.welcome.dreaming = matches!(dreaming.as_str(), "ask" | "auto");
                            v.welcome.dreaming_mode = if dreaming == "auto" { "auto" } else { "ask" };
                        } else {
                            v.welcome.persistent_agent = false;
                            v.welcome.dreaming = false;
                            v.welcome.dreaming_mode = "ask";
                        }
                        v.welcome.background_overview = overview;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn welcome_load_background(&mut self, cx: &mut Context<Self>) {
        if self.picker == Some(Picker::Welcome) {
            self.welcome_load_initial(cx);
        }
    }

    fn welcome_save_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = self.welcome.token_input.read(cx).value().trim().to_owned();
        if token.is_empty() {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.welcome.loading = true;
        self.welcome.error = None;
        self.welcome
            .token_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::PUT, "/api/v1/huggingface/token")
                    .json(&json!({ "token": token })),
            )
            .await?;
            let status = checked(client.request(Method::GET, "/api/v1/huggingface/token"))
                .await?
                .json::<Value>()
                .await?;
            anyhow::Ok(status)
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.welcome.loading = false;
                match result {
                    Ok(status) => {
                        v.welcome.token_source =
                            status["source"].as_str().unwrap_or("stored").to_owned();
                        v.welcome.recommendations = Value::Null;
                    }
                    Err(e) => v.welcome.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn welcome_check_toolchain(&mut self, install: bool, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let query = self.welcome.needs_query();
        let body = self.welcome.needs_body();
        self.welcome.loading = true;
        self.welcome.error = None;
        let handle = self.runtime.spawn(async move {
            let resp = if install {
                checked(
                    client
                        .request(Method::POST, "/api/v1/toolchain")
                        .json(&body),
                )
                .await?
                .json::<Value>()
                .await?
            } else {
                checked(client.request(Method::GET, &query))
                    .await?
                    .json::<Value>()
                    .await?
            };
            anyhow::Ok(resp)
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.welcome.loading = false;
                match result {
                    Ok(data) => {
                        if install {
                            if data["status"].is_object() {
                                v.welcome.toolchain = data["status"].clone();
                            } else {
                                v.welcome.toolchain = data.clone();
                            }
                            v.welcome.setup_output = text(&data["output"]);
                            if v.welcome.setup_output.is_empty() {
                                v.welcome.setup_output =
                                    "Setup finished. Recheck to verify tools.".into();
                            }
                        } else {
                            v.welcome.toolchain = data;
                        }
                    }
                    Err(e) => v.welcome.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn welcome_load_recommendations(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.welcome.loading = true;
        self.welcome.error = None;
        self.welcome.queued.clear();
        let handle = self.runtime.spawn(async move {
            let data = checked(client.request(Method::GET, "/api/v1/recommendations"))
                .await?
                .json::<Value>()
                .await?;
            anyhow::Ok(data)
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.welcome.loading = false;
                match result {
                    Ok(data) => v.welcome.recommendations = data,
                    Err(e) => v.welcome.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn welcome_overlay(&self, cx: &Context<Self>) -> Div {
        let w = &self.welcome;
        let step_num = match w.stage {
            Stage::Features => 1,
            Stage::Token => 2,
            Stage::Checklist => 3,
            Stage::Models => 4,
            Stage::Background => 5,
        };
        let title = match w.stage {
            Stage::Features => "Welcome to Brazier",
            Stage::Token => "Connect Hugging Face",
            Stage::Checklist => "Check this machine",
            Stage::Models => "Recommended for this machine",
            Stage::Background => "Background work",
        };
        let subtitle = match w.stage {
            Stage::Features => "What do you want to use it for? You can change this later.",
            Stage::Token => {
                "Optional. A free token unlocks license-gated models, including the voice model and the best image models."
            }
            Stage::Checklist => "Only the tools your choices need.",
            Stage::Models => "Downloads run in the background.",
            Stage::Background => {
                "Choose whether this host may do background work for you. You can change this later in Automations."
            }
        };

        let header = row()
            .gap_3()
            .child(
                row()
                    .justify_center()
                    .size(px(44.))
                    .rounded(px(12.))
                    .bg(cx.theme().accent)
                    .border_1()
                    .border_color(cx.theme().primary.opacity(0.3))
                    .child(
                        Icon::new(Glyph::Flame)
                            .with_size(px(20.))
                            .text_color(cx.theme().primary),
                    ),
            )
            .child(
                column()
                    .gap(px(2.))
                    .child(caption(format!("Step {step_num} of 5"), cx))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            );

        let body = match w.stage {
            Stage::Features => self.welcome_features_step(cx),
            Stage::Token => self.welcome_token_step(cx),
            Stage::Checklist => self.welcome_checklist_step(cx),
            Stage::Models => self.welcome_models_step(cx),
            Stage::Background => self.welcome_background_step(cx),
        };

        let mut footer = row().justify_between().w_full().gap_2();
        let left = match w.stage {
            Stage::Features => row()
                .gap_2()
                .child(
                    control("welcome-connect", "Connect to a Host…", false, cx)
                        .disabled(w.loading)
                        .on_click(cx.listener(|v, _, window, cx| {
                            v.open_connections(window, cx);
                        })),
                )
                .child(
                    control("welcome-skip", "Skip Setup", false, cx)
                        .disabled(w.loading)
                        .on_click(cx.listener(|v, _, window, cx| {
                            v.finish_welcome(false, window, cx);
                        })),
                ),
            _ => row().child(
                control("welcome-back", "Back", false, cx)
                    .disabled(w.loading)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.welcome.error = None;
                        v.welcome.stage = match v.welcome.stage {
                            Stage::Features => Stage::Features,
                            Stage::Token => Stage::Features,
                            Stage::Checklist => Stage::Token,
                            Stage::Models => Stage::Checklist,
                            Stage::Background => Stage::Models,
                        };
                        cx.notify();
                    })),
            ),
        };

        let mut right = row().gap_2();
        match w.stage {
            Stage::Features => {
                right = right.child(
                    control("welcome-next-token", "Continue", true, cx)
                        .disabled(w.wanted.is_empty() || w.loading)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.welcome.stage = Stage::Token;
                            cx.notify();
                        })),
                );
            }
            Stage::Token => {
                let next_label = if w.token_source == "none" {
                    "Skip for Now"
                } else {
                    "Continue"
                };
                right = right.child(
                    control("welcome-next-check", next_label, true, cx)
                        .disabled(w.loading)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.welcome.stage = Stage::Checklist;
                            v.welcome_check_toolchain(false, cx);
                            cx.notify();
                        })),
                );
            }
            Stage::Checklist => {
                if w.toolchain["can_install_prerequisites"]
                    .as_bool()
                    .unwrap_or(false)
                {
                    right = right.child(
                        control("welcome-setup-for-me", "Set Up for Me", false, cx)
                            .disabled(w.loading)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.welcome_check_toolchain(true, cx);
                            })),
                    );
                }
                right = right
                    .child(
                        control("welcome-open-runtimes", "Open Runtimes", false, cx)
                            .disabled(w.loading)
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.finish_welcome(false, window, cx);
                                v.start(Job::Work(Command::Visit(Page::Runtimes)));
                            })),
                    )
                    .child(
                        control("welcome-next-models", "Choose Models", true, cx)
                            .disabled(w.loading)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.welcome.stage = Stage::Models;
                                if v.welcome.recommendations.is_null() {
                                    v.welcome_load_recommendations(cx);
                                }
                                cx.notify();
                            })),
                    );
            }
            Stage::Models => {
                if !self.downloads.is_empty() {
                    right = right.child(
                        control("welcome-view-downloads", "View Downloads…", false, cx)
                            .disabled(w.loading)
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.finish_welcome(true, window, cx);
                            })),
                    );
                }
                right = right.child(
                    control("welcome-next-background", "Continue", true, cx)
                        .disabled(w.loading)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.welcome.stage = Stage::Background;
                            if v.welcome.background_overview.is_null() {
                                v.welcome_load_initial(cx);
                            }
                            cx.notify();
                        })),
                );
            }
            Stage::Background => {
                right = right.child(
                    control("welcome-background-not-now", "Not now", false, cx)
                        .disabled(w.loading)
                        .on_click(cx.listener(|v, _, window, cx| {
                            v.welcome.persistent_agent = false;
                            v.welcome.dreaming = false;
                            v.welcome
                                .first_responsibility
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            v.finish_welcome(false, window, cx);
                        })),
                );
                right = right.child(
                    control("welcome-done", "Start Using Brazier", true, cx)
                        .disabled(w.loading)
                        .on_click(cx.listener(|v, _, window, cx| {
                            v.finish_welcome(false, window, cx);
                        })),
                );
            }
        }
        footer = footer.child(left).child(right);

        card(cx, 12.)
            .w(px(640.))
            .max_w_full()
            .max_h(px(560.))
            .p(px(22.))
            .track_focus(&self.overlay_focus)
            .occlude()
            .shadow_xl()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(subtitle),
            )
            .child(
                div()
                    .id("welcome-body")
                    .flex_1()
                    .min_h(px(220.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .when_some(w.error.as_ref(), |d, err| {
                d.child(crate::ember::notice_kind(
                    err.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ))
            })
            .when(w.loading, |d| {
                d.child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(crate::ember::spinner(cx))
                        .child(caption("Working…", cx)),
                )
            })
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(footer)
    }

    fn welcome_background_step(&self, cx: &Context<Self>) -> Div {
        let w = &self.welcome;
        let overview = &w.background_overview;
        let allowed =
            w.background_allowed && overview["access"]["persistent_agent_allowed"] != false;
        let mut col = column().gap_2();
        // Host selection: local host or an existing paired host.
        let current = self.host == "This computer";
        let local_label = self.host_name().to_owned();
        let mut hosts = row().gap_1().flex_wrap().child(
            choice_button(
                "welcome-host-local",
                if current {
                    format!("{local_label} (this host)")
                } else {
                    "This computer".into()
                },
                current,
                cx,
            )
            .disabled(w.loading)
            .on_click(cx.listener(|v, _, _, cx| {
                if v.host != "This computer" && !v.busy {
                    v.start(Job::Connect(None));
                    cx.notify();
                }
            })),
        );
        for (i, profile) in self.hosts.saved.iter().enumerate() {
            let selected = !current
                && self
                    .hosts
                    .current
                    .as_ref()
                    .is_some_and(|current| current.id == profile.id);
            let id = profile.id.clone();
            hosts = hosts.child(
                choice_button(("welcome-host", i), profile.name.clone(), selected, cx)
                    .disabled(w.loading)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.busy {
                            return;
                        }
                        if selected {
                            return;
                        }
                        v.start(Job::Work(Command::Reconnect(id.clone())));
                        cx.notify();
                    })),
            );
        }
        col = col
            .child(
                section_card(cx)
                    .child(heading("Execution host"))
                    .child(caption(
                        "Background work runs on the selected Brazier host. The host must remain running and awake; closing or disconnecting this app does not stop work already on the host.",
                        cx,
                    ))
                    .child(hosts)
                    .child(
                        control("welcome-connect", "Connect to a Host…", false, cx)
                            .disabled(w.loading)
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.open_connections(window, cx);
                            })),
                    ),
            );
        if overview.is_object() {
            let host_name = text(&overview["host_name"]);
            let dream_model = text(&overview["settings"]["dream_model"]);
            let default_model = text(&w.background_runtime["default_chat_model"]);
            let model = if !dream_model.is_empty() {
                dream_model
            } else {
                default_model
            };
            let model_label = if model.is_empty() {
                "the host’s default chat model".to_owned()
            } else {
                crate::ember::model_name(&model)
            };
            let mut info = section_card(cx)
                .child(heading("Where and how it runs"))
                .child(caption(
                    format!(
                        "Execution host · {}",
                        if host_name.is_empty() { local_label.clone() } else { host_name }
                    ),
                    cx,
                ))
                .child(caption(
                    format!(
                        "Model · {model_label}. Local models run on this host’s hardware. A remote or provider-backed model may incur provider charges while background work runs.",
                        ),
                    cx,
                ))
                .child(caption(
                    "Enabling persistent work does not invent a goal, grant tools, or connect accounts. Additional named agents can be created later within your quota.",
                    cx,
                ));
            if !allowed {
                let reason = if w.background_reason.is_empty() {
                    "Administrator policy does not allow persistent agents for this account on this host.".to_owned()
                } else {
                    w.background_reason.clone()
                };
                info = info.child(crate::ember::notice_kind(
                    reason,
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
            }
            col = col.child(info);
        } else {
            col = col.child(
                section_card(cx).child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(crate::ember::spinner(cx))
                        .child(caption(
                            "Loading background policy and model for this host…",
                            cx,
                        )),
                ),
            );
        }
        col = col
            .child(
                section_card(cx)
                    .child(heading("Background choices"))
                    .child(
                        crate::ember::toggle("welcome-persistent-agent")
                            .label("Persistent agent (Zot)")
                            .checked(w.persistent_agent && allowed)
                            .disabled(w.loading || !allowed)
                            .on_change(cx.listener(|v, on, _, cx| {
                                v.welcome.persistent_agent = *on;
                                cx.notify();
                            })),
                    )
                    .child(caption(
                        "Persistent work follows your ongoing goals, checks in on a schedule, and can ask for input when a responsibility needs your decision. You can pause or stop it at any time in Automations.",
                        cx,
                    ))
                    .child(
                        crate::ember::toggle("welcome-dreaming")
                            .label("Dreaming")
                            .checked(w.dreaming)
                            .disabled(w.loading)
                            .on_change(cx.listener(|v, on, _, cx| {
                                v.welcome.dreaming = *on;
                                if *on && !matches!(v.welcome.dreaming_mode, "ask" | "auto") {
                                    v.welcome.dreaming_mode = "ask";
                                }
                                cx.notify();
                            })),
                    )
                    .child(caption(
                        "Dreaming reviews eligible conversation history to consolidate and improve saved memory. Incognito content and other users’ conversations are excluded. It works independently of the persistent agent.",
                        cx,
                    ))
                    .when(w.dreaming, |d| {
                        d.child(
                            row()
                                .gap_1()
                                .flex_wrap()
                                .child("Dreaming schedule")
                                .child(
                                    choice_button(
                                        "welcome-dreaming-ask",
                                        "Ask first",
                                        w.dreaming_mode == "ask",
                                        cx,
                                    )
                                    .disabled(w.loading)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.welcome.dreaming_mode = "ask";
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    choice_button(
                                        "welcome-dreaming-auto",
                                        "Automatic",
                                        w.dreaming_mode == "auto",
                                        cx,
                                    )
                                    .disabled(w.loading)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.welcome.dreaming_mode = "auto";
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(caption(
                            "Ask first pauses before each consolidation pass so you can review it; Automatic runs on the configured interval.",
                            cx,
                        ))
                    }),
            )
            .when(w.persistent_agent && allowed, |d| {
                d.child(
                    section_card(cx)
                        .child(heading("First responsibility (optional)"))
                        .child(caption(
                            "Give your persistent agent something useful to follow, such as checking releases or preparing a recurring briefing. Leave blank to configure it later in Automations.",
                            cx,
                        ))
                        .child(crate::ember::field(&w.first_responsibility, cx).aria_label("First responsibility"))
                        .child(caption(
                            "This creates one goal for your primary agent on this host. You can edit, pause, or remove it at any time.",
                            cx,
                        )),
                )
            });
        col
    }

    fn welcome_choice_card(
        &self,
        id: &'static str,
        title: &'static str,
        blurb: &'static str,
        on: bool,
        disabled: bool,
        cx: &App,
    ) -> Button {
        crate::ember::button(id)
            .ghost()
            .w_full()
            .h_auto()
            .p(px(10.))
            .rounded(px(9.))
            .border_1()
            .border_color(if on {
                cx.theme().primary.opacity(0.45)
            } else {
                cx.theme().border
            })
            .bg(if on {
                cx.theme().accent
            } else {
                cx.theme().group_box
            })
            .disabled(disabled)
            .cursor_pointer()
            .child(
                row()
                    .w_full()
                    .gap_3()
                    .items_start()
                    .child(
                        Icon::new(if on { Glyph::Check } else { Glyph::Circle })
                            .small()
                            .text_color(if on {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(blurb),
                            ),
                    ),
            )
    }

    fn welcome_features_step(&self, cx: &Context<Self>) -> Div {
        let w = &self.welcome;
        let win = cfg!(target_os = "windows") || w.hardware["os"] == "windows";
        let mut list = column().gap_2();
        for &(key, title, blurb) in FEATURES {
            let on = w.wanted.contains(&key);
            list = list.child(
                self.welcome_choice_card(key, title, blurb, on, false, cx)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(pos) = v.welcome.wanted.iter().position(|k| *k == key) {
                            v.welcome.wanted.remove(pos);
                        } else {
                            v.welcome.wanted.push(key);
                        }
                        cx.notify();
                    })),
            );
        }
        list = list
            .child(
                self.welcome_choice_card(
                    "computer_use",
                    "Computer use (beta)",
                    if win {
                        "Not available on Windows yet."
                    } else {
                        "Let a model operate a browser or desktop."
                    },
                    w.computer_use,
                    win,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.welcome.computer_use = !v.welcome.computer_use;
                    cx.notify();
                })),
            )
            .child(
                self.welcome_choice_card(
                    "custom_runtimes",
                    "Custom runtimes (advanced)",
                    "Build llama.cpp, MLX, whisper.cpp, or vLLM from source.",
                    w.custom_runtimes,
                    false,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.welcome.custom_runtimes = !v.welcome.custom_runtimes;
                    cx.notify();
                })),
            );
        list
    }

    fn welcome_token_step(&self, cx: &Context<Self>) -> Div {
        let w = &self.welcome;
        let has_input = !w.token_input.read(cx).value().trim().is_empty();
        let status_line = match w.token_source.as_str() {
            "stored" => Some("Token saved on host."),
            "environment" => Some("Using HF_TOKEN from your environment."),
            _ => None,
        };
        section_card(cx)
            .child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(crate::ember::field(&w.token_input, cx)))
                    .child(
                        control("welcome-save-token", "Save", true, cx)
                            .disabled(!has_input || w.loading)
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.welcome_save_token(window, cx);
                            })),
                    ),
            )
            .when_some(status_line, |d, line| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().primary)
                        .child(line),
                )
            })
            .child(caption(
                "Kept on the host and sent only to Hugging Face. You can change this later in Manage → Download Models.",
                cx,
            ))
            .child(
                control("welcome-get-token", "Get a token on huggingface.co", false, cx).on_click(
                    cx.listener(|_, _, _, cx| {
                        cx.open_url("https://huggingface.co/settings/tokens");
                    }),
                ),
            )
    }

    fn welcome_checklist_step(&self, cx: &Context<Self>) -> Div {
        let w = &self.welcome;
        let mut col = column().gap_2();
        if w.hardware.is_object() {
            let summary = [
                text(&w.hardware["architecture"]),
                text(&w.hardware["gpu"]),
                text(&w.hardware["recommended_target"]).to_uppercase(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty() && s != "AUTO")
            .collect::<Vec<_>>()
            .join(" · ");
            let mut hw_card = section_card(cx).child(caption("Hardware", cx));
            if !summary.is_empty() {
                hw_card = hw_card.child(summary);
            }
            for line in platform_lines(&w.hardware) {
                hw_card = hw_card.child(caption(line, cx));
            }
            col = col.child(hw_card);
        }
        let tools = w.toolchain["tools"].as_array();
        let found = tools
            .map(|tools| {
                tools
                    .iter()
                    .filter(|tool| tool["available"].as_bool().unwrap_or(false))
                    .count()
            })
            .unwrap_or_default();
        let total = tools.map(Vec::len).unwrap_or_default();
        let mut tools_card = section_card(cx).child(
            row()
                .justify_between()
                .gap_2()
                .child(
                    column()
                        .gap(px(2.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Host tools"))
                        .when(total > 0, |d| {
                            d.child(caption(format!("{found} of {total} found"), cx))
                        }),
                )
                .child(
                    row()
                        .gap_2()
                        .when(w.loading, |r| r.child(crate::ember::spinner(cx)))
                        .child(
                            control("welcome-recheck", "Recheck", false, cx)
                                .disabled(w.loading)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.welcome_check_toolchain(false, cx);
                                })),
                        ),
                ),
        );
        if let Some(tools) = tools {
            if tools.is_empty() {
                tools_card = tools_card.child(caption("Nothing extra to install.", cx));
            } else {
                for tool in tools {
                    let ok = tool["available"].as_bool().unwrap_or(false);
                    let label = text(&tool["label"]);
                    let reason = text(&tool["required_for"]);
                    let hint = text(&tool["install_hint"]).replace('`', "");
                    tools_card = tools_card.child(
                        row()
                            .gap_2()
                            .items_start()
                            .child(
                                Icon::new(if ok {
                                    Glyph::CircleCheck
                                } else {
                                    Glyph::TriangleAlert
                                })
                                .small()
                                .text_color(if ok {
                                    cx.theme().success
                                } else {
                                    cx.theme().warning
                                }),
                            )
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(format!(
                                        "{} · {}",
                                        label,
                                        if ok { "Found" } else { "Missing" }
                                    ))
                                    .when(!reason.is_empty(), |d| d.child(caption(reason, cx)))
                                    .when(!ok && !hint.is_empty(), |d| d.child(caption(hint, cx))),
                            ),
                    );
                }
            }
        } else if w.loading {
            tools_card = tools_card.child(
                row()
                    .gap_2()
                    .items_center()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Checking toolchain…", cx)),
            );
        }
        col = col.child(tools_card);
        if !w.setup_output.is_empty() {
            col = col.child(
                section_card(cx).child(
                    div()
                        .font_family("monospace")
                        .text_size(px(11.))
                        .child(w.setup_output.clone()),
                ),
            );
        }
        col
    }

    #[cfg(voice_enabled)]
    fn welcome_voice_recommendations(
        &self,
        mut col: Div,
        voice: &Value,
        cx: &Context<Self>,
    ) -> Div {
        if !voice.is_object() {
            return col;
        }
        let mut stacks: Vec<&Value> = vec![voice];
        for alt in entries(&voice["alternatives"]) {
            if alt.is_object() {
                stacks.push(alt);
            }
        }
        for (stack_idx, stack) in stacks.into_iter().enumerate() {
            if stack_idx > 0 {
                col = col.child(div().h(px(1.)).bg(cx.theme().border));
            }
            if let Some(label) = stack["label"]
                .as_str()
                .filter(|label| !label.trim().is_empty())
            {
                col = col.child(caption(label.to_owned(), cx));
            }
            if let Some(summary) = stack["summary"]
                .as_str()
                .filter(|summary| !summary.trim().is_empty())
            {
                col = col.child(caption(summary.to_owned(), cx));
            }
            let license = &stack["license"];
            let license_needed =
                license["requires_acceptance"] == true && license["accepted"] != true;
            if license.is_object() {
                let id = text(&license["id"]);
                let version = text(&license["version"]);
                let mut card = section_card(cx)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text(&license["name"])),
                    )
                    .child(caption(text(&license["summary"]), cx));
                if license_needed {
                    card = card.child(task(
                        ("welcome-voice-license", stack_idx),
                        "Accept License Terms",
                        Command::Voice(crate::domains::voice::types::VoiceAction::AcceptLicense {
                            license_id: id,
                            version,
                        }),
                        cx,
                    ));
                } else {
                    card = card.child(caption("License accepted.", cx));
                }
                col = col.child(card);
            }
            for (i, model) in entries(&stack["models"]).iter().enumerate() {
                let kind = text(&model["kind"]);
                if !matches!(kind.as_str(), "vllm-omni" | "fish-mlx" | "streaming-asr") {
                    continue;
                }
                let needs_license = (kind == "vllm-omni" || kind == "fish-mlx") && license_needed;
                let label = format!("Queue {}", text(&model["label"]));
                col = col.child(
                    section_card(cx).child(
                        row()
                            .justify_between()
                            .gap_3()
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(text(&model["label"])),
                                    )
                                    .child(caption(text(&model["summary"]), cx))
                                    .when(needs_license, |d| {
                                        d.child(caption(
                                            "Accept the license terms above before downloading.",
                                            cx,
                                        ))
                                    }),
                            )
                            .when(!needs_license, |r| {
                                r.child(task(
                                    ("welcome-voice", stack_idx * 32 + i),
                                    label,
                                    Command::Snapshot(kind, text(&model["repo_id"])),
                                    cx,
                                ))
                            }),
                    ),
                );
            }
        }
        col
    }

    fn welcome_models_step(&self, cx: &Context<Self>) -> Div {
        let w = &self.welcome;
        let mut col = column().gap_2();
        if w.recommendations.is_null() {
            return col.child(
                section_card(cx)
                    .child(caption(
                        if w.loading {
                            "Finding models that fit…"
                        } else {
                            "Couldn't load recommendations."
                        },
                        cx,
                    ))
                    .when(!w.loading, |d| {
                        d.child(control("welcome-retry-recs", "Retry", false, cx).on_click(
                            cx.listener(|v, _, _, cx| v.welcome_load_recommendations(cx)),
                        ))
                    }),
            );
        }
        let mut categories: Vec<(&str, &str)> = Vec::new();
        for &(key, label) in &[
            ("text", "Chat"),
            ("agent", "Agent"),
            ("image", "Image"),
            ("video", "Video"),
            #[cfg(voice_enabled)]
            ("voice", "Voice"),
        ] {
            if w.wanted.contains(&key) {
                categories.push((key, label));
            }
        }
        if w.computer_use {
            categories.push(("computer_use", "Computer use"));
        }
        if w.wanted.contains(&"voice")
            && !w.recommendations["voice"].is_object()
            && w.token_source == "none"
        {
            col = col.child(notice(
                "Voice needs a Hugging Face token. Go back to add one.",
                cx,
            ));
        }
        for (idx, (key, label)) in categories.into_iter().enumerate() {
            if key == "voice" {
                #[cfg(voice_enabled)]
                {
                    col = self.welcome_voice_recommendations(col, &w.recommendations["voice"], cx);
                }
                continue;
            }
            let rec = &w.recommendations["categories"][key];
            if !rec.is_object() {
                col = col.child(
                    section_card(cx)
                        .child(caption(label, cx))
                        .child(caption("Nothing fits this host yet.", cx)),
                );
                continue;
            }
            let title = ["label", "display_name", "model_name"]
                .into_iter()
                .find_map(|field| rec[field].as_str().filter(|s| !s.is_empty()))
                .unwrap_or_default()
                .to_owned();
            let detail = ["summary", "reason"]
                .into_iter()
                .find_map(|field| rec[field].as_str().filter(|s| !s.is_empty()))
                .unwrap_or_default()
                .to_owned();
            let queued_key = format!("{key}:{idx}");
            let queued = w.queued.contains(&queued_key);
            let rec_clone = rec.clone();
            let action = if let Some(bundle_id) = rec["bundle_id"].as_str() {
                Command::Bundle(bundle_id.to_owned())
            } else {
                Command::Recommended(key, rec_clone)
            };
            let mut meta = Vec::new();
            if let Some(quant) = rec["quant"].as_str().filter(|q| !q.is_empty()) {
                meta.push(quant.to_owned());
            }
            if let Some(bytes) = rec["bytes"].as_u64().filter(|b| *b > 0) {
                meta.push(format!("{:.1} GB", bytes as f64 / 1e9));
            }
            if let Some(context) = rec["context_tokens"]
                .as_u64()
                .or_else(|| rec["context_length"].as_u64())
                .filter(|c| *c > 0)
            {
                meta.push(format!("{}K context", context / 1024));
            }
            if let Some(repo) = rec["repo_id"].as_str().filter(|r| !r.is_empty()) {
                meta.push(repo.to_owned());
            }
            let mut rec_card = section_card(cx)
                .child(caption(label, cx))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title));
            if !meta.is_empty() {
                rec_card = rec_card.child(caption(meta.join(" · "), cx));
            }
            if !detail.is_empty() {
                rec_card = rec_card.child(caption(detail, cx));
            }
            if rec["gated"] == true && w.token_source == "none" {
                rec_card = rec_card.child(caption(
                    "Gated model · add a Hugging Face token on the previous step before installing.",
                    cx,
                ));
            }
            if let Some(license) = rec["license"].as_str().filter(|l| !l.is_empty()) {
                rec_card = rec_card.child(caption(format!("License: {license}"), cx));
            }
            if let Some(warning) = rec["unresolved"].as_str().filter(|w| !w.is_empty()) {
                rec_card = rec_card.child(caption(warning, cx));
            }
            let blocked = queued
                || (rec["gated"] == true && w.token_source == "none")
                || rec["unresolved"].is_string();
            rec_card = rec_card.child(
                control(
                    ("welcome-install", idx),
                    if queued { "Queued" } else { "Install" },
                    true,
                    cx,
                )
                .disabled(blocked)
                .on_click(cx.listener({
                    let queued_key = queued_key.clone();
                    let action = action.clone();
                    move |v, _, _, _| {
                        v.welcome.queued.insert(queued_key.clone());
                        v.start(Job::Work(action.clone()));
                    }
                })),
            );
            col = col.child(rec_card);
        }
        col.child(caption("Find more in Manage → Recommended.", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::Welcome;

    #[test]
    fn onboarding_auto_open_follows_host_preference_not_model_list() {
        assert!(Welcome::auto_open_decision(false, false, false));
        assert!(!Welcome::auto_open_decision(true, false, false));
        assert!(!Welcome::auto_open_decision(false, true, false));
        assert!(Welcome::auto_open_decision(true, true, true));
    }

    #[test]
    fn local_fallback_only_migrates_for_uncompleted_local_host() {
        assert!(Welcome::local_fallback_completed(true, false, true));
        assert!(!Welcome::local_fallback_completed(false, false, true));
        assert!(!Welcome::local_fallback_completed(true, true, true));
        assert!(!Welcome::local_fallback_completed(true, false, false));
    }
}
