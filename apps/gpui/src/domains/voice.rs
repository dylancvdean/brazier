pub(crate) mod requests;
pub(crate) mod types;
pub(crate) mod vad;

use crate::ember::{radius, space, type_scale};
use gpui_kit::component::scroll::ScrollableElement as _;
use crate::panels::entries;
use crate::workspace::Action as A;
use crate::*;
use types::{LiveSessionConfig, VoiceAction, VoiceEvent, VoiceJob, VoicePhase};

#[derive(Clone, Debug)]
pub(crate) struct VoiceToolActivity {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    pub output: Option<String>,
    pub ok: Option<bool>,
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceState {
    pub phase: VoicePhase,
    pub engine: String,
    pub wire_protocol: String,
    pub native_tools: bool,
    pub playback_muted: bool,
    pub input_level: f32,
    pub output_level: f32,
    pub user_transcript: String,
    pub tool_activity: Vec<VoiceToolActivity>,
    pub show_config: bool,
    pub notice: String,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            phase: VoicePhase::Idle,
            engine: String::new(),
            wire_protocol: String::new(),
            native_tools: false,
            playback_muted: false,
            input_level: 0.0,
            output_level: 0.0,
            user_transcript: String::new(),
            tool_activity: Vec::new(),
            show_config: true,
            notice: String::new(),
        }
    }
}

impl VoiceState {
    pub(crate) fn on_start(&mut self, _config: &LiveSessionConfig) {
        self.phase = VoicePhase::Starting;
        self.engine.clear();
        self.wire_protocol.clear();
        self.native_tools = false;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.user_transcript.clear();
        self.tool_activity.clear();
        self.notice.clear();
        self.show_config = false;
    }

    pub(crate) fn on_done(&mut self) {
        self.phase = VoicePhase::Idle;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.native_tools = false;
        self.notice.clear();
    }
}

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    pane.child(view.workspace_panel(cx, |body| view.voice_panel(body, cx)))
}

fn meter_percent(level: f32) -> f32 {
    (level * 4.5).clamp(0.0, 1.0)
}

fn status_pill(label: &str, color: Hsla, cx: &App) -> Div {
    div()
        .px(px(space::SM))
        .py(px(space::HAIR))
        .rounded_full()
        .bg(cx.theme().secondary)
        .text_size(px(type_scale::CAPTION))
        .text_color(color)
        .child(label.to_owned())
}

fn is_voice_model(m: &Value) -> bool {
    let id = text(&m["id"]);
    id.starts_with("vllm-omni:")
        || id.starts_with("fish-mlx:")
        || id.starts_with("personaplex:")
        || entries(&m["operations"])
            .iter()
            .any(|o| o == "realtime-voice")
}

fn is_voice_runtime(rt: &Value) -> bool {
    let rt_id = text(&rt["id"]).to_ascii_lowercase();
    let engine = text(&rt["engine"]).to_ascii_lowercase();
    let kind = text(&rt["kind"]).to_ascii_lowercase();
    engine == "vllm-omni"
        || engine == "fish-mlx"
        || engine == "personaplex"
        || engine == "personaplex-mlx"
        || rt_id.contains("vllm-omni")
        || rt_id.contains("fish-mlx")
        || rt_id.contains("personaplex")
        || kind.contains("voice")
}

impl Desktop {
    pub(crate) fn handle_voice_event(&mut self, ev: VoiceEvent) {
        match ev {
            VoiceEvent::Phase(phase) => {
                if self.voice.phase == VoicePhase::Ending
                    && matches!(phase, VoicePhase::Starting | VoicePhase::Live)
                {
                    return;
                }
                self.voice.phase = phase;
                if phase == VoicePhase::Live {
                    self.status = "Listening".into();
                } else if phase == VoicePhase::Idle {
                    self.voice.on_done();
                }
            }
            VoiceEvent::SessionInfo {
                engine,
                wire_protocol,
                native_tools,
            } => {
                self.voice.engine = engine;
                self.voice.wire_protocol = wire_protocol;
                self.voice.native_tools = native_tools;
            }
            VoiceEvent::Levels {
                input,
                output,
                playback_muted,
            } => {
                self.voice.input_level = input;
                self.voice.output_level = output;
                self.voice.playback_muted = playback_muted;
            }
            VoiceEvent::UserTranscript(line) => {
                if !line.trim().is_empty() {
                    self.voice.user_transcript = line;
                }
            }
            VoiceEvent::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                self.voice.tool_activity.push(VoiceToolActivity {
                    call_id,
                    name,
                    arguments,
                    output: None,
                    ok: None,
                });
                if self.voice.tool_activity.len() > 20 {
                    let drop_count = self.voice.tool_activity.len() - 20;
                    self.voice.tool_activity.drain(..drop_count);
                }
            }
            VoiceEvent::ToolResult {
                call_id,
                name,
                output,
                ok,
            } => {
                if let Some(entry) = self
                    .voice
                    .tool_activity
                    .iter_mut()
                    .rev()
                    .find(|item| item.call_id == call_id)
                {
                    entry.output = Some(output);
                    entry.ok = Some(ok);
                } else {
                    self.voice.tool_activity.push(VoiceToolActivity {
                        call_id,
                        name,
                        arguments: String::new(),
                        output: Some(output),
                        ok: Some(ok),
                    });
                }
            }
            VoiceEvent::Notice(msg) => {
                self.voice.notice = msg;
            }
        }
    }

    fn voice_status_label(&self) -> &'static str {
        match self.voice.phase {
            VoicePhase::Starting => "Loading voice model…",
            VoicePhase::Ending => "Ending…",
            VoicePhase::Idle => "Ready",
            VoicePhase::Live => {
                if self.muted {
                    "Muted"
                } else if self
                    .voice
                    .tool_activity
                    .iter()
                    .any(|item| item.output.is_none())
                {
                    "Working…"
                } else if self.voice.output_level > 0.01 && !self.voice.playback_muted {
                    "Speaking"
                } else if self.voice.input_level > 0.015 {
                    "Hearing you…"
                } else {
                    "Listening"
                }
            }
        }
    }

    fn voice_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let voice_enabled = self.panel["features"]["voice_enabled"] == true;
        let realtime_ready =
            self.panel["features"]["audio_interfaces"]["realtime_voice"]["available"] == true;
        let status_label = self.voice_status_label();
        let live = self.voice.phase == VoicePhase::Live;
        let starting = self.voice.phase == VoicePhase::Starting;

        body = body.child(self.voice_header_card(voice_enabled, realtime_ready, status_label, cx));

        if !self.voice.notice.is_empty() {
            body = body.child(crate::ember::notice_kind(
                self.voice.notice.clone(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }

        if live || starting {
            body = body.child(self.voice_activity_card(cx));
        }

        if !self.voice.tool_activity.is_empty() {
            body = body.child(self.voice_tools_card(cx));
        }

        if !live || self.voice.show_config {
            body = body.child(self.voice_config_card(voice_enabled, realtime_ready, cx));
        }

        if !self.voice_text.is_empty() || !self.voice.user_transcript.is_empty() {
            body = body.child(self.voice_transcript_card(cx));
        }

        body
    }

    fn voice_header_card(
        &self,
        voice_enabled: bool,
        realtime_ready: bool,
        status_label: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let live = self.voice.phase == VoicePhase::Live;
        let starting = self.voice.phase == VoicePhase::Starting;
        let ending = self.voice.phase == VoicePhase::Ending;
        let subtitle = if !voice_enabled {
            "Realtime voice is disabled. Enable it in Voice & transcription settings or Advanced."
        } else if live && self.voice.native_tools {
            "Full-duplex voice via vLLM-Omni with native tool calling."
        } else if live {
            "Full-duplex realtime voice session. Use headphones to avoid echo."
        } else if starting {
            "Loading the voice model and opening the audio session…"
        } else if realtime_ready {
            "Talk with a model in real time. Use headphones to avoid echo."
        } else {
            "Choose a voice model or activate a vLLM-Omni / PersonaPlex runtime to start."
        };

        let using_fish = self.voice.engine == "vllm-omni"
            || self.voice.engine == "fish-mlx"
            || self.voice_model.starts_with("vllm-omni:")
            || self.voice_model.starts_with("fish-mlx:");

        let status_color = match self.voice.phase {
            VoicePhase::Live => theme.success,
            VoicePhase::Starting | VoicePhase::Ending => theme.warning,
            VoicePhase::Idle => theme.muted_foreground,
        };
        let mut header = column().gap(px(space::MD)).child(
            row()
                .justify_between()
                .items_start()
                .gap_3()
                .child(
                    column()
                        .gap(px(space::XS))
                        .min_w_0()
                        .flex_1()
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(px(type_scale::HEADING))
                                        .child(if live {
                                            "Live voice"
                                        } else if starting {
                                            "Starting voice"
                                        } else {
                                            "Realtime voice"
                                        }),
                                )
                                .when(using_fish, |r| {
                                    r.child(crate::ember::badge(
                                        "Fish Audio",
                                        crate::ember::Tone::Accent,
                                        cx,
                                    ))
                                }),
                        )
                        .child(hint(subtitle, cx)),
                )
                .child(
                    row()
                        .gap_2()
                        .when(starting || ending, |r| r.child(crate::ember::spinner(cx)))
                        .child(status_pill(status_label, status_color, cx)),
                ),
        );

        if live {
            let mut controls = row().gap(px(space::SM)).flex_wrap();
            let next_muted = !self.muted;
            controls = controls.child(
                control(
                    "voice-mute",
                    if self.muted { "Unmute mic" } else { "Mute mic" },
                    self.muted,
                    cx,
                )
                .disabled(ending)
                .tooltip(if self.muted {
                    "Resume sending microphone audio"
                } else {
                    "Mute microphone audio"
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.muted = next_muted;
                    v.foreground_control(Job::Mute(next_muted));
                    cx.notify();
                })),
            );
            let next_stop = !self.voice.playback_muted;
            controls = controls.child(
                control(
                    "voice-playback-mute",
                    if self.voice.playback_muted {
                        "Resume audio"
                    } else {
                        "Stop speaking"
                    },
                    self.voice.playback_muted,
                    cx,
                )
                .disabled(ending)
                .tooltip("Silence model audio until you resume it")
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice.playback_muted = next_stop;
                    v.foreground_control(Job::Voice(VoiceJob::StopSpeaking(next_stop)));
                    cx.notify();
                })),
            );
            controls = controls.child(
                control("voice-config-toggle", "Setup", self.voice.show_config, cx).on_click(
                    cx.listener(|v, _, _, cx| {
                        v.voice.show_config = !v.voice.show_config;
                        cx.notify();
                    }),
                ),
            );
            controls = controls.child(
                control("voice-stop", "End Voice", false, cx)
                    .danger()
                    .disabled(ending)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.voice.phase = VoicePhase::Ending;
                        v.cancel_foreground();
                        cx.notify();
                    })),
            );
            header = header.child(controls);
        } else if starting {
            header = header.child(
                row()
                    .gap(px(space::SM))
                    .items_center()
                    .child(caption("Loading voice model…", cx))
                    .child(crate::ember::spinner(cx))
                    .child(
                        control("voice-cancel-start", "Cancel Start", false, cx)
                            .danger()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.voice.phase = VoicePhase::Ending;
                                v.cancel_foreground();
                                cx.notify();
                            })),
                    ),
            );
        } else if voice_enabled {
            let can_start = realtime_ready || !self.voice_model.is_empty();
            let reason = if can_start {
                "Start a realtime voice session"
            } else {
                "Download a voice model or activate a voice runtime first"
            };
            let start_btn = control("voice-start", "Start Voice", can_start, cx)
                .disabled(self.busy || !can_start)
                .tooltip(reason)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let voice_model = if !v.voice_model.is_empty() {
                        v.voice_model.clone()
                    } else {
                        v.models
                            .iter()
                            .find(|m| is_voice_model(m))
                            .map(|m| text(&m["id"]))
                            .unwrap_or_default()
                    };
                    let cfg = LiveSessionConfig {
                        voice_model,
                        persona: v.fields.persona.read(cx).value().trim().into(),
                        speaker: v.fields.speaker.read(cx).value().trim().into(),
                    };
                    v.start(Job::Work(A::Voice(VoiceAction::Start(Box::new(cfg)))));
                    cx.notify();
                }));
            header = header.child(start_btn);
        } else {
            header = header.child(
                control("voice-open-advanced", "Open Voice Settings", true, cx).on_click(
                    cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(A::Visit(Page::Preferences(
                            settings::Section::Voice,
                        ))));
                        cx.notify();
                    }),
                ),
            );
        }

        section_card(cx).child(header)
    }

    fn voice_activity_card(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let mic_pct = meter_percent(self.voice.input_level);
        let out_pct = meter_percent(self.voice.output_level);
        let engine_label = if self.voice.engine.is_empty() {
            "Connecting…".to_owned()
        } else if self.voice.native_tools {
            format!("{} · Native tools", self.voice.engine)
        } else {
            self.voice.engine.clone()
        };

        let meter = |label: &str, pct: f32, fill: Hsla| {
            column()
                .gap(px(space::XS))
                .child(caption(label, cx))
                .child(
                    div()
                        .h(px(6.))
                        .w_full()
                        .rounded(px(radius::CONTROL))
                        .bg(theme.secondary)
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct))
                                .rounded(px(radius::CONTROL))
                                .bg(fill),
                        ),
                )
        };

        section_card(cx).child(
            column()
                .gap(px(space::MD))
                .child(
                    row()
                        .justify_between()
                        .items_center()
                        .child(heading(if self.voice.phase == VoicePhase::Starting {
                            "Audio"
                        } else {
                            "Live Audio"
                        }))
                        .child(caption(&engine_label, cx)),
                )
                .child(meter(
                    if self.muted {
                        "Microphone (muted)"
                    } else {
                        "Microphone"
                    },
                    if self.muted { 0.0 } else { mic_pct },
                    theme.primary,
                ))
                .child(meter(
                    if self.voice.playback_muted {
                        "Speaker (muted)"
                    } else {
                        "Speaker"
                    },
                    if self.voice.playback_muted {
                        0.0
                    } else {
                        out_pct
                    },
                    theme.success,
                )),
        )
    }

    fn voice_tools_card(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let mut card = column()
            .gap(px(space::SM))
            .child(heading("Native Tool Calls"));
        for item in self.voice.tool_activity.iter().rev().take(8) {
            let status_text = match item.ok {
                None => "Running…",
                Some(true) => "Done",
                Some(false) => "Failed",
            };
            let status_color = match item.ok {
                None => theme.primary,
                Some(true) => theme.success,
                Some(false) => theme.danger,
            };
            let mut entry = column()
                .gap(px(space::XS))
                .p(px(space::SM))
                .rounded(px(radius::CONTROL))
                .bg(theme.group_box)
                .border_1()
                .border_color(theme.border)
                .child(
                    row()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(type_scale::LABEL))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(item.name.clone()),
                        )
                        .child(status_pill(status_text, status_color, cx)),
                );
            if !item.arguments.is_empty() && item.arguments != "{}" {
                entry = entry.child(
                    div()
                        .font_family("monospace")
                        .text_size(px(11.))
                        .text_color(theme.secondary_foreground)
                        .child(item.arguments.clone()),
                );
            }
            if let Some(output) = item.output.as_deref() {
                let preview = if output.chars().count() > 1200 {
                    let text: String = output.chars().take(1200).collect();
                    format!("{text}…")
                } else {
                    output.to_owned()
                };
                entry = entry.child(
                    div()
                        .max_h(px(160.))
                        .overflow_y_scrollbar()
                        .font_family("monospace")
                        .text_size(px(11.))
                        .when(item.ok == Some(false), |d| d.text_color(theme.danger))
                        .when(item.ok != Some(false), |d| d.text_color(theme.muted_foreground))
                        .child(preview),
                );
            }
            card = card.child(entry);
        }
        section_card(cx).child(card)
    }

    fn voice_transcript_card(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let live = self.voice.phase == VoicePhase::Live;
        let mut card = column()
            .gap(px(space::SM))
            .child(heading(if live { "Transcript" } else { "Last session" }));
        if !self.voice.user_transcript.is_empty() {
            card = card.child(
                column()
                    .gap(px(space::XS))
                    .child(caption("You", cx))
                    .child(
                        div()
                            .text_size(px(type_scale::MESSAGE))
                            .line_height(relative(1.5))
                            .text_color(theme.foreground)
                            .child(self.voice.user_transcript.clone()),
                    ),
            );
        }
        if !self.voice_text.is_empty() {
            card = card.child(
                column()
                    .gap(px(space::XS))
                    .child(
                        row()
                            .gap_2()
                            .child(caption("Assistant", cx))
                            .child(caption("Live model speech · not saved to chat", cx)),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::MESSAGE))
                            .line_height(relative(1.5))
                            .text_color(theme.foreground)
                            .child(self.voice_text.clone()),
                    ),
            );
        }
        section_card(cx).child(card)
    }

    fn voice_config_card(
        &self,
        voice_enabled: bool,
        _realtime_ready: bool,
        cx: &Context<Self>,
    ) -> Div {
        let mut config = column().gap(px(space::MD)).child(heading("Voice Setup"));

        if self.voice_live {
            config = config.child(caption(
                "Changes apply the next time you start a voice session.",
                cx,
            ));
        }

        if voice_enabled {
            let runtimes = entries(&self.panel["_voice_runtimes"]["data"]);
            let mut rt_row = row().gap(px(space::SM)).flex_wrap();
            let mut found = false;
            for (i, rt) in runtimes.iter().enumerate() {
                if is_voice_runtime(rt) {
                    found = true;
                    let activate_id = text(&rt["id"]);
                    let label = text(&rt["label"]);
                    let display = if label.is_empty() {
                        activate_id.clone()
                    } else {
                        label
                    };
                    rt_row = rt_row.child(
                        choice_button(("voice-rt", i), display, rt["active"] == true, cx)
                            .disabled(self.voice.phase != VoicePhase::Idle || self.busy && !self.voice_live)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.start(Job::Work(A::Voice(VoiceAction::ActivateRuntime(
                                    activate_id.clone(),
                                ))));
                                cx.notify();
                            })),
                    );
                }
            }
            config = config.child(crate::ember::field_label("Voice runtime", cx));
            if found {
                config = config.child(rt_row);
            } else {
                config = config
                    .child(hint(
                        "No vLLM-Omni (for Fish Realtime1-Mini) or PersonaPlex runtime is installed yet.",
                        cx,
                    ))
                    .child(
                        row()
                            .gap_2()
                            .child(task(
                                "voice-runtimes",
                                "Open Runtimes…",
                                A::Visit(Page::Runtimes),
                                cx,
                            ))
                            .child(task(
                                "voice-find-models",
                                "Find voice models…",
                                A::Visit(Page::Recommendations),
                                cx,
                            )),
                    );
            }
        }

        let voice_models: Vec<String> = self
            .models
            .iter()
            .filter(|m| is_voice_model(m))
            .map(|m| text(&m["id"]))
            .collect();
        config = config.child(crate::ember::field_label("Voice model", cx));
        if !voice_models.is_empty() {
            let mut model_row = row().gap(px(space::SM)).flex_wrap().child(
                choice_button("voice-model-default", "Host default", self.voice_model.is_empty(), cx)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.voice_model.clear();
                        cx.notify();
                    })),
            );
            for (i, id) in voice_models.into_iter().enumerate() {
                let selected = self.voice_model == id;
                let pick = id.clone();
                model_row = model_row.child(
                    choice_button(("voice-model", i), model_name(&id), selected, cx)
                        .tooltip(id.clone())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.voice_model = pick.clone();
                            cx.notify();
                        })),
                );
            }
            config = config.child(model_row);
        } else {
            config = config
                .child(hint(
                    "No voice models are installed on this host yet.",
                    cx,
                ))
                .child(task(
                    "voice-browse-models",
                    "Browse voice models…",
                    A::Visit(Page::Recommendations),
                    cx,
                ));
        }

        config = config
            .child(
                column()
                    .gap(px(space::XS))
                    .child(crate::ember::field_label("Persona / instructions", cx))
                    .child(crate::ember::text_area(&self.fields.persona, cx)),
            )
            .child(
                column()
                    .gap(px(space::XS))
                    .child(crate::ember::field_label("Voice prompt path (optional)", cx))
                    .child(crate::ember::field(&self.fields.speaker, cx))
                    .child(hint(
                        "Path to a reference voice clip on the host. Leave blank to use the model default.",
                        cx,
                    )),
            );
        let configured_voice = if !self.voice_model.is_empty() {
            self.voice_model.clone()
        } else {
            self.models
                .iter()
                .find(|model| is_voice_model(model))
                .map(|model| text(&model["id"]))
                .unwrap_or_default()
        };
        config = config.child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .when(!configured_voice.is_empty(), |row| {
                    row.child(task(
                        "voice-model-profile",
                        "Configure voice model…",
                        A::Visit(Page::Profile(configured_voice)),
                        cx,
                    ))
                })
                .child(task(
                    "voice-settings",
                    "Voice & transcription settings…",
                    A::Visit(Page::Preferences(settings::Section::Voice)),
                    cx,
                )),
        );

        section_card(cx).child(config)
    }
}
