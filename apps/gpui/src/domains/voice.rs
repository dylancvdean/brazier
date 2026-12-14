pub(crate) mod requests;
pub(crate) mod routing;
pub(crate) mod types;
pub(crate) mod vad;

use crate::ember::{radius, space, type_scale};
use crate::panels::{chat_model, entries};
use crate::workspace::Action as A;
use crate::*;
use routing::{AsrAvailability, AsrPreference, VoiceRouting, VoiceTarget};
use types::{HearingState, LiveSessionConfig, VoiceAction, VoiceEvent, VoiceJob, VoicePhase};

fn voice_catalog<'a>(payload: &'a Value, legacy_key: &str) -> &'a [Value] {
    payload["data"]
        .as_array()
        .or_else(|| payload[legacy_key].as_array())
        .or_else(|| payload.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn voice_agent_tool_options<'a>(
    panel: &'a Value,
    session_id: Option<&str>,
) -> Option<(Vec<&'a Value>, Vec<String>)> {
    let prefs = &panel["_voice_agent_preferences"];
    let (runtime, existing) = if let Some(id) = session_id {
        let session = entries(&panel["_voice_agent_sessions"]["data"])
            .iter()
            .find(|session| session["id"] == id)?;
        (session["runtime_id"].as_str()?, Some(session["enabled_tools"].as_array()?))
    } else {
        (prefs["default_runtime_id"].as_str()?, None)
    };
    let tools: Vec<_> = entries(&panel["_voice_agent_tools"]["data"])
        .iter()
        .filter(|tool| {
            runtime == "powerful"
                || tool["simple_tool"] == true
                || tool["opt_in"] == true
                || tool["source"] == "mcp"
                || existing.is_some_and(|names| names.contains(&tool["name"]))
        })
        .collect();
    let enabled = if let Some(names) = existing {
        names.iter().filter_map(Value::as_str).map(str::to_owned).collect()
    } else {
        tools.iter()
            .filter(|tool| {
                tool["opt_in"] != true
                    && (tool["power_tool"] != true
                        || entries(&prefs["power_tools"]).contains(&tool["name"]))
            })
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect()
    };
    Some((tools, enabled))
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceState {
    pub phase: VoicePhase,
    active_setup: Option<(VoiceTarget, VoiceRouting, AsrPreference, AsrAvailability)>,
    pub target: VoiceTarget,
    pub routing: VoiceRouting,
    pub asr_preference: AsrPreference,
    pub interrupt_cancels_agent: bool,
    pub playback_muted: bool,
    pub input_level: f32,
    pub output_level: f32,
    pub noise_floor: f32,
    pub speaking: bool,
    pub hearing: HearingState,
    pub partial_transcript: String,
    pub last_transcript: String,
    pub route_status: String,
    pub last_asr_metric: String,
    pub chat_working: bool,
    pub chat_stream: String,
    pub agent_working: bool,
    pub agent_stream: String,
    pub pending_approval: Option<Value>,
    approval_submitting: Option<String>,
    pub agent_sessions: std::collections::HashMap<String, String>,
    pub agent_permission_mode: String,
    pub enabled_tools: Vec<String>,
    pub custom_tools_configured: bool,
    agent_tool_overrides: std::collections::HashMap<String, Vec<String>>,
    pub show_config: bool,
    pub show_model_transcript: bool,
    pub notice: String,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            phase: VoicePhase::Idle,
            active_setup: None,
            target: VoiceTarget::Chat,
            routing: VoiceRouting::Auto,
            asr_preference: AsrPreference::Auto,
            interrupt_cancels_agent: false,
            playback_muted: false,
            input_level: 0.0,
            output_level: 0.0,
            noise_floor: 0.0,
            speaking: false,
            hearing: HearingState::Listening,
            partial_transcript: String::new(),
            last_transcript: String::new(),
            route_status: String::new(),
            last_asr_metric: String::new(),
            chat_working: false,
            chat_stream: String::new(),
            agent_working: false,
            agent_stream: String::new(),
            pending_approval: None,
            approval_submitting: None,
            agent_sessions: std::collections::HashMap::new(),
            agent_permission_mode: "ask".into(),
            enabled_tools: Vec::new(),
            custom_tools_configured: false,
            agent_tool_overrides: Default::default(),
            show_config: true,
            show_model_transcript: false,
            notice: String::new(),
        }
    }
}

impl VoiceState {
    pub(crate) fn clear_agent_tool_draft(&mut self) {
        self.agent_tool_overrides.remove("");
    }

    fn bind_agent_session(&mut self, chat_id: String, id: String) {
        self.agent_tool_overrides.remove(&chat_id);
        self.agent_sessions.insert(chat_id, id);
    }

    fn tool_enabled(&self, chat: &session::Options, name: &str) -> bool {
        if self.custom_tools_configured {
            self.enabled_tools.iter().any(|tool| tool == name)
        } else {
            chat.tools.contains(name)
        }
    }

    fn toggle_tool(&mut self, chat: &session::Options, name: &str) {
        if !self.custom_tools_configured {
            self.enabled_tools = chat.tools.iter().cloned().collect();
            self.custom_tools_configured = true;
        }
        toggle_voice_tool(&mut self.enabled_tools, name);
    }

    pub(crate) fn on_start(&mut self, config: &LiveSessionConfig) {
        self.active_setup = Some((config.target, config.routing, config.asr_preference, config.asr_available));
        self.phase = VoicePhase::Starting;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.speaking = false;
        self.hearing = HearingState::Listening;
        self.partial_transcript.clear();
        self.route_status.clear();
        self.chat_working = false;
        self.chat_stream.clear();
        self.agent_working = false;
        self.agent_stream.clear();
        self.pending_approval = None;
        self.approval_submitting = None;
        self.notice.clear();
        self.show_config = false;
    }

    pub(crate) fn on_done(&mut self) {
        self.active_setup = None;
        self.phase = VoicePhase::Idle;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.speaking = false;
        self.hearing = HearingState::Listening;
        self.chat_working = false;
        self.agent_working = false;
        self.pending_approval = None;
        self.approval_submitting = None;
    }

    pub(crate) fn task_working(&self) -> bool {
        self.chat_working || self.agent_working
    }

    fn active_target(&self) -> VoiceTarget {
        self.active_setup.map_or(self.target, |(target, ..)| target)
    }
}

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    pane.child(view.workspace_panel(cx, |body| view.voice_panel(body, cx)))
}

fn meter_percent(level: f32) -> f32 {
    (level * 4.5).clamp(0.0, 1.0)
}

fn is_voice_model(m: &Value) -> bool {
    text(&m["id"]).starts_with("personaplex:")
        || entries(&m["operations"])
            .iter()
            .any(|o| o == "realtime-voice")
}

fn is_asr_model(m: &Value, kind: &str) -> bool {
    let id = text(&m["id"]).to_ascii_lowercase();
    let ops = entries(&m["operations"]);
    match kind {
        "whisper" => {
            ops.iter().any(|o| o == "speech-to-text" || o == "transcription")
                || id.contains("whisper")
        }
        "streaming" => {
            ops.iter().any(|o| o == "streaming-speech-to-text")
                || id.contains("nemotron")
                || id.contains("parakeet")
        }
        _ => false,
    }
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
            VoiceEvent::Levels {
                input,
                output,
                noise_floor,
                speaking,
                playback_muted,
            } => {
                self.voice.input_level = input;
                self.voice.output_level = output;
                self.voice.noise_floor = noise_floor;
                self.voice.speaking = speaking;
                self.voice.playback_muted = playback_muted;
            }
            VoiceEvent::Hearing(state) => {
                self.voice.hearing = state;
            }
            VoiceEvent::TranscriptPartial(text) => {
                self.voice.partial_transcript = text;
            }
            VoiceEvent::TranscriptFinal { text, route_status } => {
                self.voice.partial_transcript.clear();
                if !text.is_empty() {
                    self.voice.last_transcript = text;
                }
                self.voice.route_status = route_status;
            }
            VoiceEvent::AsrMetric {
                engine,
                duration_ms,
                audio_ms,
                wait_ms,
            } => {
                self.voice.last_asr_metric =
                    format!("{engine} · {duration_ms} ms ({audio_ms} ms audio, {wait_ms} ms wait)");
            }
            VoiceEvent::ChatWorking(working) => {
                self.voice.chat_working = working;
                if working {
                    self.voice.chat_stream.clear();
                }
            }
            VoiceEvent::ChatDelta(delta) => {
                self.voice.chat_stream.push_str(&delta);
            }
            VoiceEvent::ConversationSynced { id, messages } => {
                if self.chat.is_empty()
                    && !id.is_empty()
                    && let Some(bound) = self.voice.agent_sessions.remove("")
                {
                    self.voice.agent_sessions.entry(id.clone()).or_insert(bound);
                }
                self.chat = id;
                self.messages = messages;
                self.leaf = None;
            }
            VoiceEvent::AgentWorking(working) => {
                self.voice.agent_working = working;
                if working {
                    self.voice.agent_stream.clear();
                }
            }
            VoiceEvent::AgentDelta(delta) => {
                self.voice.agent_stream.push_str(&delta);
            }
            VoiceEvent::ApprovalRequired(approval) => {
                self.voice.pending_approval = Some(approval);
            }
            VoiceEvent::ApprovalResolved => {
                self.voice.pending_approval = None;
            }
            VoiceEvent::ApprovalCancelled => {
                self.voice.pending_approval = None;
                self.voice.approval_submitting = None;
            }
            VoiceEvent::ApprovalSubmitting(id) => {
                if self.voice.pending_approval.as_ref().is_some_and(|approval| approval["id"] == id) {
                    self.voice.approval_submitting = Some(id);
                }
            }
            VoiceEvent::ApprovalSubmitted { id, approve, spoken, error } => {
                if self.voice.approval_submitting.as_deref() != Some(&id) {
                    return;
                }
                self.voice.approval_submitting = None;
                if let Some(error) = error {
                    self.voice.notice = error;
                    if spoken {
                        self.voice.route_status = "Approval decision was not accepted".into();
                    }
                } else {
                    if self.voice.pending_approval.as_ref().is_some_and(|approval| approval["id"] == id) {
                        self.voice.pending_approval = None;
                    }
                    if spoken {
                        self.voice.route_status = if approve { "Approved once by voice" } else { "Refused by voice" }.into();
                    }
                }
            }
            VoiceEvent::AgentSessionBound(chat_id, session) => {
                let id = text(&session["id"]);
                if !id.is_empty() {
                    self.voice.bind_agent_session(chat_id, id);
                }
                if let Some(mode) = session["permission_mode"].as_str() {
                    self.voice.agent_permission_mode = mode.to_owned();
                }
            }
            VoiceEvent::SettingsUpdated(updated) => {
                if let Value::Object(map) = &mut self.panel {
                    map.insert("_voice_settings".into(), updated);
                }
            }
            VoiceEvent::Notice(msg) => {
                self.voice.notice = msg;
            }
        }
    }

    fn voice_status_label(&self) -> &'static str {
        match self.voice.phase {
            VoicePhase::Starting => return "Starting",
            VoicePhase::Ending => return "Ending",
            VoicePhase::Idle => return "Ready",
            VoicePhase::Live => {}
        }
        if self.voice.approval_submitting.is_some() {
            "Submitting decision"
        } else if self.voice.pending_approval.is_some() {
            "Approval needed"
        } else if self.muted {
            "Muted"
        } else if self.voice.task_working() {
            "Working"
        } else if self.voice.hearing == HearingState::Transcribing {
            "Transcribing"
        } else if self.voice.speaking || self.voice.hearing == HearingState::Speaking {
            "Hearing you"
        } else if self.voice.output_level > 0.01 && !self.voice.playback_muted {
            "Speaking"
        } else {
            "Listening"
        }
    }

    fn voice_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let avail = AsrAvailability::from_capabilities(&self.panel);
        let voice_enabled = self.panel["features"]["voice_enabled"] == true;
        let realtime_ready =
            self.panel["features"]["audio_interfaces"]["realtime_voice"]["available"] == true;
        let status_label = self.voice_status_label();

        body = body.child(self.voice_header_card(
            voice_enabled,
            realtime_ready,
            avail,
            status_label,
            cx,
        ));

        if !self.voice.notice.is_empty() {
            body = body.child(
                section_card(cx).child(
                    row()
                        .justify_between()
                        .gap(px(space::SM))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(type_scale::LABEL))
                                .text_color(cx.theme().foreground)
                                .child(self.voice.notice.clone()),
                        )
                        .child(
                            control("voice-dismiss-notice", "Dismiss", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.voice.notice.clear();
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
            );
        }

        if let Some(approval) = self.voice.pending_approval.as_ref() {
            body = body.child(self.voice_approval_card(approval, cx));
        }

        if self.voice_live || !self.voice.last_transcript.is_empty() {
            body = body.child(self.voice_activity_card(avail, cx));
        }

        if let Some((target, routing, asr, _)) = self.voice.active_setup {
            body = body.child(
                row()
                    .justify_between()
                    .child(caption(
                        format!(
                            "Target: {} · Routing: {} · ASR: {}",
                            target.label(),
                            routing.label(),
                            asr.label()
                        ),
                        cx,
                    ))
                    .child(
                        control(
                            "voice-toggle-config",
                            if self.voice.show_config {
                                "Hide setup"
                            } else {
                                "Next-call setup"
                            },
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.voice.show_config = !v.voice.show_config;
                            cx.notify();
                        })),
                    ),
            );
        }

        if !self.voice_live || self.voice.show_config {
            body = body.child(self.voice_config_card(voice_enabled, realtime_ready, avail, cx));
        }

        if !self.voice.chat_stream.is_empty()
            || !self.voice.agent_stream.is_empty()
            || (self.voice.active_target() != VoiceTarget::Neither && !self.messages.is_empty())
        {
            body = body.child(self.voice_conversation_card(cx));
        }

        if !self.voice_text.is_empty() {
            body = body.child(self.voice_model_transcript_card(cx));
        }

        body
    }

    fn voice_header_card(
        &self,
        voice_enabled: bool,
        realtime_ready: bool,
        avail: AsrAvailability,
        status_label: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let icon = if self.voice_live {
            Glyph::AudioLines
        } else {
            Glyph::Mic
        };
        let tile = card(cx, radius::GROUP)
            .size(px(40.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(if self.voice_live {
                cx.theme().primary.opacity(0.16)
            } else {
                cx.theme().accent
            })
            .border_color(cx.theme().primary.opacity(if self.voice_live { 0.45 } else { 0.3 }))
            .child(Icon::new(icon).text_color(cx.theme().primary));

        let badge = div()
            .px(px(space::SM))
            .py(px(space::HAIR))
            .rounded(px(radius::CONTROL))
            .border_1()
            .border_color(if self.voice.pending_approval.is_some() {
                cx.theme().danger.opacity(0.5)
            } else if self.voice_live {
                cx.theme().primary.opacity(0.4)
            } else {
                cx.theme().border
            })
            .bg(if self.voice.pending_approval.is_some() {
                cx.theme().danger.opacity(0.12)
            } else if self.voice_live {
                cx.theme().primary.opacity(0.12)
            } else {
                cx.theme().secondary
            })
            .text_size(px(type_scale::CAPTION))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if self.voice.pending_approval.is_some() {
                cx.theme().danger
            } else {
                cx.theme().foreground
            })
            .child(status_label);

        let subtitle = format!(
            "Microphone audio goes to {} while connected. Use headphones to avoid feedback.",
            self.host_name()
        );

        let mut header = row().gap(px(space::MD)).child(tile).child(
            column()
                .flex_1()
                .min_w_0()
                .gap(px(space::XS))
                .child(
                    row()
                        .gap(px(space::SM))
                        .child(
                            div()
                                .text_size(px(type_scale::HEADING))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("PersonaPlex"),
                        )
                        .child(badge),
                )
                .child(caption(subtitle, cx)),
        );

        if self.voice_live {
            let mut controls = row().gap(px(space::SM)).flex_wrap();
            controls = controls.child(
                control(
                    "voice-mute",
                    if self.muted {
                        "Unmute mic"
                    } else {
                        "Mute mic"
                    },
                    self.muted,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.muted = !v.muted;
                    v.foreground_control(Job::Mute(v.muted));
                    cx.notify();
                })),
            );
            controls = controls.child(
                control(
                    "voice-stop-speaking",
                    if self.voice.playback_muted {
                        "Resume audio"
                    } else {
                        "Stop speaking"
                    },
                    self.voice.playback_muted,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.voice.playback_muted = !v.voice.playback_muted;
                    v.foreground_control(Job::Voice(VoiceJob::StopSpeaking(v.voice.playback_muted)));
                    cx.notify();
                })),
            );
            if self.voice.task_working() {
                controls = controls.child(
                    control("voice-cancel-task", "Cancel task", false, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.foreground_control(Job::Voice(VoiceJob::CancelTask));
                            cx.notify();
                        },
                    )),
                );
            }
            controls = controls.child(
                control("voice-hangup", "End call", true, cx).on_click(cx.listener(
                    |v, _, _, cx| {
                        v.cancel_foreground();
                        v.voice.phase = VoicePhase::Ending;
                        v.status = "Ending call…".into();
                        cx.notify();
                    },
                )),
            );
            header = header.child(controls);
        } else if voice_enabled {
            let can_start = realtime_ready || !self.voice_model.is_empty();
            let start_btn = control("voice-start", "Start Voice", can_start, cx).on_click(
                cx.listener(move |v, _, _, cx| {
                    let voice_model = if !v.voice_model.is_empty() {
                        v.voice_model.clone()
                    } else {
                        v.models
                            .iter()
                            .find(|m| is_voice_model(m))
                            .map(|m| text(&m["id"]))
                            .unwrap_or_default()
                    };
                    let mut chat_options = v.options.clone();
                    if v.voice.custom_tools_configured {
                        chat_options.tools = v.voice.enabled_tools.iter().cloned().collect();
                    }
                    let cfg = LiveSessionConfig {
                        voice_model,
                        persona: v.fields.persona.read(cx).value().trim().into(),
                        speaker: v.fields.speaker.read(cx).value().trim().into(),
                        target: v.voice.target,
                        routing: v.voice.routing,
                        asr_preference: v.voice.asr_preference,
                        asr_available: avail,
                        interrupt_cancels_agent: v.voice.interrupt_cancels_agent,
                        conversation_id: v.chat.clone(),
                        conversation_summary: None,
                        recent_messages: session::branch(&v.messages, v.leaf.as_deref()),
                        chat_model: v.model.clone(),
                        chat_options,
                        agent_session_id: v.voice.agent_sessions.get(&v.chat).cloned(),
                    };
                    v.start(Job::Work(A::Voice(VoiceAction::Start(Box::new(cfg)))));
                    cx.notify();
                }),
            );
            header = header.child(start_btn);
        }

        section_card(cx).child(header)
    }

    fn voice_activity_card(&self, avail: AsrAvailability, cx: &Context<Self>) -> Div {
        let (asr, avail) = self.voice.active_setup.map_or(
            (self.voice.asr_preference, avail),
            |(_, _, asr, active_avail)| (asr, active_avail),
        );
        let mic_pct = meter_percent(self.voice.input_level);
        let out_pct = meter_percent(self.voice.output_level);
        let mic_state = if self.muted {
            "Muted"
        } else if self.voice.speaking {
            "Speaking"
        } else if self.voice_live {
            "Listening"
        } else {
            "Idle"
        };
        let out_state = if self.voice.playback_muted {
            "Silenced"
        } else if self.voice.output_level > 0.01 {
            "Playing"
        } else {
            "Quiet"
        };

        let meter_row = |label: &'static str,
                         pct: f32,
                         state: &'static str,
                         fill_color: Hsla|
         -> Div {
            let width_pct = (pct * 100.0).round() as u32;
            column()
                .flex_1()
                .min_w(px(160.))
                .gap(px(space::XS))
                .child(
                    row()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(type_scale::CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .child(label),
                        )
                        .child(caption(format!("{state} · {width_pct}%"), cx)),
                )
                .child(
                    div()
                        .h(px(6.))
                        .w_full()
                        .rounded(px(radius::CONTROL))
                        .bg(cx.theme().secondary)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct.max(0.02)))
                                .rounded(px(radius::CONTROL))
                                .bg(fill_color),
                        ),
                )
        };

        let mut card_col = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .child(
                        row()
                            .gap(px(space::SM))
                            .child(Icon::new(Glyph::AudioLines).small())
                            .child(
                                div()
                                    .text_size(px(type_scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Audio & speech activity"),
                            ),
                    )
                    .child(caption(
                        format!(
                            "Noise floor {:.3} · ASR: {}",
                            self.voice.noise_floor,
                            routing::resolve_asr_engine(asr, avail)
                                .map(routing::asr_engine_label)
                                .unwrap_or("Unavailable")
                        ),
                        cx,
                    )),
            )
            .child(
                row()
                    .gap(px(space::MD))
                    .flex_wrap()
                    .child(meter_row(
                        "Microphone",
                        mic_pct,
                        mic_state,
                        if self.muted {
                            cx.theme().muted_foreground
                        } else {
                            cx.theme().primary
                        },
                    ))
                    .child(meter_row(
                        "Speaker",
                        out_pct,
                        out_state,
                        if self.voice.playback_muted {
                            cx.theme().muted_foreground
                        } else {
                            cx.theme().accent_foreground
                        },
                    )),
            );

        if !self.voice.partial_transcript.is_empty() {
            card_col = card_col.child(
                card(cx, radius::CONTROL)
                    .px(px(space::SM))
                    .py(px(space::XS))
                    .child(caption(
                        format!("Hearing: {}", self.voice.partial_transcript),
                        cx,
                    )),
            );
        } else if !self.voice.last_transcript.is_empty() || !self.voice.route_status.is_empty() {
            let mut transcript_box = card(cx, radius::CONTROL)
                .px(px(space::SM))
                .py(px(space::SM))
                .flex()
                .flex_col()
                .gap(px(space::XS));
            if !self.voice.last_transcript.is_empty() {
                transcript_box = transcript_box.child(
                    div()
                        .text_size(px(type_scale::LABEL))
                        .child(self.voice.last_transcript.clone()),
                );
            }
            let meta = if !self.voice.last_asr_metric.is_empty() {
                format!("{} · {}", self.voice.route_status, self.voice.last_asr_metric)
            } else {
                self.voice.route_status.clone()
            };
            if !meta.is_empty() {
                transcript_box = transcript_box.child(caption(meta, cx));
            }
            card_col = card_col.child(transcript_box);
        }

        card_col
    }

    fn voice_approval_card(&self, approval: &Value, cx: &Context<Self>) -> Div {
        let id = text(&approval["id"]);
        let tool = text(&approval["tool_name"]);
        let summary = approval["summary"]
            .as_str()
            .or_else(|| approval["command"].as_str())
            .or_else(|| approval["reason"].as_str())
            .unwrap_or("Review this action before allowing execution.");
        let location = approval["execution_location"]
            .as_str()
            .unwrap_or("host");
        let approve_id = id.clone();
        let submitting = self.voice.approval_submitting.is_some() || self.foreground_controls.is_none();
        let deny_id = id;

        section_card(cx)
            .border_color(cx.theme().danger.opacity(0.45))
            .child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(type_scale::BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().danger)
                            .child(format!("Approval required · {tool}")),
                    )
                    .child(caption(format!("Runs on: {location}"), cx)),
            )
            .child(
                div()
                    .text_size(px(type_scale::LABEL))
                    .child(summary.to_owned()),
            )
            .child(caption(
                if submitting { "Submitting approval decision…" } else { "Approvals are single-use. Click below or say \"yes\" / \"no\"." },
                cx,
            ))
            .child(
                row()
                    .gap(px(space::SM))
                    .child(
                        control("voice-approve", "Approve once", true, cx).disabled(submitting).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.foreground_control(Job::Voice(VoiceJob::DecideApproval {
                                    id: approve_id.clone(),
                                    approve: true,
                                }));
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        control("voice-refuse", "Refuse", false, cx).disabled(submitting).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.foreground_control(Job::Voice(VoiceJob::DecideApproval {
                                    id: deny_id.clone(),
                                    approve: false,
                                }));
                                cx.notify();
                            },
                        )),
                    ),
            )
    }

    fn voice_config_card(
        &self,
        voice_enabled: bool,
        realtime_ready: bool,
        avail: AsrAvailability,
        cx: &Context<Self>,
    ) -> Div {
        let mut config = section_card(cx).child(
            row()
                .gap(px(space::SM))
                .child(Icon::new(Glyph::SlidersHorizontal).small())
                .child(
                    div()
                        .text_size(px(type_scale::BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if self.voice_live { "Next-call configuration" } else { "Session configuration" }),
                ),
        );

        if self.voice_live {
            config = config.child(caption("Edits here apply to your next call, not the active call.", cx));
        }
        if !voice_enabled {
            return config.child(notice("This host needs a voice-enabled daemon.", cx));
        }

        if !realtime_ready {
            let mut runtime_notice = column().gap(px(space::SM)).child(notice(
                "Voice runtime is not active yet. Activate an installed PersonaPlex runtime or install one in Runtimes.",
                cx,
            ));
            let runtimes = voice_catalog(&self.panel["_voice_runtimes"], "runtimes");
            if !runtimes.is_empty() {
                let mut rt_row = row().gap(px(space::SM)).flex_wrap();
                let mut found = false;
                for (i, rt) in runtimes.iter().enumerate() {
                    let rt_id = text(&rt["id"]);
                    let kind = text(&rt["kind"]).to_ascii_lowercase();
                    if rt_id.to_ascii_lowercase().contains("personaplex")
                        || kind.contains("personaplex")
                        || kind.contains("voice")
                    {
                        found = true;
                        let activate_id = rt_id.clone();
                        rt_row = rt_row.child(
                            control(
                                ("voice-activate-rt", i),
                                format!("Activate {rt_id}"),
                                true,
                                cx,
                            )
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.start(Job::Work(A::Voice(VoiceAction::ActivateRuntime(
                                    activate_id.clone(),
                                ))));
                                cx.notify();
                            })),
                        );
                    }
                }
                if found {
                    runtime_notice = runtime_notice.child(rt_row);
                }
            }
            config = config.child(runtime_notice);
        }

        // Voice models
        let voice_models: Vec<String> = self
            .models
            .iter()
            .filter(|m| is_voice_model(m))
            .map(|m| text(&m["id"]))
            .collect();
        if !voice_models.is_empty() {
            let mut model_row = row().gap(px(space::SM)).flex_wrap();
            for (i, id) in voice_models.into_iter().enumerate() {
                let selected = self.voice_model == id;
                let pick = id.clone();
                model_row = model_row.child(
                    choice_button(("voice-model", i), id, selected, cx).on_click(cx.listener(
                        move |v, _, _, cx| {
                            v.voice_model = pick.clone();
                            cx.notify();
                        },
                    )),
                );
            }
            config = config.child(
                column()
                    .gap(px(space::XS))
                    .child(caption("Voice model", cx))
                    .child(model_row),
            );
        }

        // Destination (Target)
        let mut target_group = group(cx);
        for (i, target) in VoiceTarget::ALL.into_iter().enumerate() {
            target_group = target_group.child(
                segment(
                    ("voice-target", i),
                    target.label(),
                    self.voice.target == target,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice.target = target;
                    cx.notify();
                })),
            );
        }
        config = config.child(
            column()
                .gap(px(space::XS))
                .child(caption("Send work to", cx))
                .child(target_group)
                .child(caption(self.voice.target.description(), cx)),
        );

        // Background routing & ASR when target needs transcripts
        if self.voice.target.needs_transcripts() {
            let mut routing_group = group(cx);
            for (i, mode) in VoiceRouting::ALL.into_iter().enumerate() {
                routing_group = routing_group.child(
                    segment(
                        ("voice-routing", i),
                        mode.label(),
                        self.voice.routing == mode,
                        cx,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.voice.routing = mode;
                        cx.notify();
                    })),
                );
            }
            config = config.child(
                column()
                    .gap(px(space::XS))
                    .child(caption("Background routing", cx))
                    .child(routing_group)
                    .child(caption(self.voice.routing.description(), cx)),
            );

            // ASR engine preference
            let mut asr_group = group(cx);
            for (i, pref) in AsrPreference::ALL.into_iter().enumerate() {
                let label = match pref {
                    AsrPreference::Auto => "Automatic",
                    AsrPreference::Streaming => {
                        if avail.streaming {
                            "Streaming"
                        } else {
                            "Streaming (unavailable)"
                        }
                    }
                    AsrPreference::Whisper => {
                        if avail.batch {
                            "Whisper"
                        } else {
                            "Whisper (unavailable)"
                        }
                    }
                };
                asr_group = asr_group.child(
                    segment(
                        ("voice-asr", i),
                        label,
                        self.voice.asr_preference == pref,
                        cx,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.voice.asr_preference = pref;
                        cx.notify();
                    })),
                );
            }
            let asr_hint = if !avail.any() {
                "No ASR engine is enabled on this host. Configure Whisper or Streaming ASR to route speech."
            } else if !self.voice.asr_preference.usable(avail) {
                "Selected ASR engine is unavailable on this host."
            } else {
                match routing::resolve_asr_engine(self.voice.asr_preference, avail) {
                    Some("streaming-asr") => {
                        "Uses Streaming ASR with live partial transcripts (falls back to Whisper in Automatic)."
                    }
                    Some("whisper.cpp") => "Uses local Whisper batch transcription.",
                    _ => "Selected ASR engine is unavailable on this host.",
                }
            };
            config = config.child(
                column()
                    .gap(px(space::XS))
                    .child(caption("Speech recognition (ASR)", cx))
                    .child(asr_group)
                    .child(caption(asr_hint, cx)),
            );

            // ASR model setup (saved to host settings)
            let saved_whisper = text(&self.panel["_voice_settings"]["whisper_model"]);
            let saved_streaming = text(&self.panel["_voice_settings"]["streaming_asr_model"]);
            let whisper_models: Vec<String> = self
                .models
                .iter()
                .filter(|m| is_asr_model(m, "whisper"))
                .map(|m| text(&m["id"]))
                .collect();
            let streaming_models: Vec<String> = self
                .models
                .iter()
                .filter(|m| is_asr_model(m, "streaming"))
                .map(|m| text(&m["id"]))
                .collect();

            if !whisper_models.is_empty() {
                let mut row_w = row().gap(px(space::SM)).flex_wrap();
                for (i, id) in whisper_models.into_iter().enumerate() {
                    let active = saved_whisper == id;
                    let pick = id.clone();
                    row_w = row_w.child(
                        choice_button(("whisper-model", i), id, active, cx).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.start(Job::Work(A::Voice(VoiceAction::SaveAsrModel {
                                    key: "whisper_model",
                                    model: Some(pick.clone()),
                                })));
                                cx.notify();
                            },
                        )),
                    );
                }
                config = config.child(
                    column()
                        .gap(px(space::XS))
                        .child(caption("Whisper model", cx))
                        .child(row_w),
                );
            }

            if !streaming_models.is_empty() {
                let mut row_s = row().gap(px(space::SM)).flex_wrap();
                for (i, id) in streaming_models.into_iter().enumerate() {
                    let active = saved_streaming == id;
                    let pick = id.clone();
                    row_s = row_s.child(
                        choice_button(("streaming-asr-model", i), id, active, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                v.start(Job::Work(A::Voice(VoiceAction::SaveAsrModel {
                                    key: "streaming_asr_model",
                                    model: Some(pick.clone()),
                                })));
                                cx.notify();
                            }),
                        ),
                    );
                }
                config = config.child(
                    column()
                        .gap(px(space::XS))
                        .child(caption("Streaming ASR model", cx))
                        .child(row_s),
                );
            }

            // Per-target controls: Chat model / Agent workspace & permissions / tools
            let chat_models: Vec<String> = self
                .models
                .iter()
                .filter(|m| chat_model(m))
                .map(|m| text(&m["id"]))
                .take(8)
                .collect();
            if !chat_models.is_empty() {
                let mut cm_row = row().gap(px(space::SM)).flex_wrap();
                for (i, id) in chat_models.into_iter().enumerate() {
                    let active = self.model == id;
                    let pick = id.clone();
                    cm_row = cm_row.child(
                        choice_button(("voice-chat-model", i), id, active, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                v.model = pick.clone();
                                cx.notify();
                            }),
                        ),
                    );
                }
                config = config.child(
                    column()
                        .gap(px(space::XS))
                        .child(caption(
                            if self.voice.target == VoiceTarget::Agent {
                                "Agent model"
                            } else {
                                "Chat model"
                            },
                            cx,
                        ))
                        .child(cm_row),
                );
            }

            let agent = self.voice.target == VoiceTarget::Agent;
            let agent_session = self.voice.agent_sessions.get(&self.chat).map(String::as_str);
            let tool_options = if agent {
                voice_agent_tool_options(&self.panel, agent_session)
            } else {
                Some((voice_catalog(&self.panel["_voice_tools"], "tools").iter().collect(), vec![]))
            };
            let can_edit_agent_tools = agent && tool_options.is_some();
            if agent && agent_session.is_some() && !can_edit_agent_tools {
                config = config.child(caption(
                    "Tools are unavailable here. Open the bound session in Agents to edit its tools.",
                    cx,
                ));
            }
            if let Some((tools, agent_defaults)) = tool_options
                && !tools.is_empty()
            {
                let mut tools_row = row().gap(px(space::SM)).flex_wrap();
                let limit = if agent { tools.len() } else { 10 };
                for (i, t) in tools.iter().take(limit).enumerate() {
                    let name = t["name"]
                        .as_str()
                        .or_else(|| t["id"].as_str())
                        .or_else(|| t.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    if name.is_empty() {
                        continue;
                    }
                    let enabled = if agent {
                        self.voice.agent_tool_overrides.get(&self.chat).unwrap_or(&agent_defaults).contains(&name)
                    } else {
                        self.voice.tool_enabled(&self.options, &name)
                    };
                    let toggle_name = name.clone();
                    let agent_defaults = agent_defaults.clone();
                    tools_row = tools_row.child(
                        choice_button(("voice-tool", i), name, enabled, cx).on_click(cx.listener(
                            move |v, _, _, cx| {
                                if agent {
                                    let tools = v.voice.agent_tool_overrides.entry(v.chat.clone())
                                        .or_insert_with(|| agent_defaults.clone());
                                    toggle_voice_tool(tools, &toggle_name);
                                } else {
                                    v.voice.toggle_tool(&v.options, &toggle_name);
                                }
                                cx.notify();
                            },
                        )),
                    );
                }
                config = config.child(
                    column()
                        .gap(px(space::XS))
                        .child(caption("Tools", cx))
                        .child(tools_row),
                );
            }

            if self.voice.target == VoiceTarget::Agent {
                let mut perm_group = group(cx);
                for (i, (mode, label)) in [
                    ("ask", "Ask"),
                    ("approve-for-me", "Approve for me"),
                    ("sandbox-only", "Sandbox only"),
                ]
                .into_iter()
                .enumerate()
                {
                    let m = mode.to_owned();
                    perm_group = perm_group.child(
                        segment(
                            ("voice-perm", i),
                            label,
                            self.voice.agent_permission_mode == mode,
                            cx,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.voice.agent_permission_mode = m.clone();
                            cx.notify();
                        })),
                    );
                }
                let bound_caption = match self.voice.agent_sessions.get(&self.chat).map(String::as_str) {
                    Some(id) => format!("Bound agent session: {id}"),
                    None => "No agent session bound yet. Bind a workspace before routing to Agent."
                        .into(),
                };
                let local_host = self.hosts.current.is_none();
                let browse = control("voice-browse-workspace", "Browse…", false, cx).on_click(
                    cx.listener(|_v, _, window, cx| {
                        let picker = cx.prompt_for_paths(PathPromptOptions {
                            files: false,
                            directories: true,
                            multiple: false,
                            prompt: None,
                        });
                        cx.spawn_in(window, async move |this, cx| {
                            if let Ok(Ok(Some(paths))) = picker.await
                                && let Some(dir) = paths.into_iter().next()
                            {
                                let _ = this.update_in(cx, |v, window, cx| {
                                    v.fields.voice_workspace.update(cx, |s, cx| {
                                        s.set_value(dir.display().to_string(), window, cx)
                                    });
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }),
                );
                config = config.child(
                    column()
                        .gap(px(space::SM))
                        .child(caption(
                            "Agent actions run in the selected workspace and still require explicit approval.",
                            cx,
                        ))
                        .child(
                            row()
                                .gap(px(space::SM))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(crate::ember::field(&self.fields.voice_workspace, cx)),
                                )
                                .when(local_host, |r| r.child(browse)),
                        )
                        .child(
                            row()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(space::SM))
                                .child(perm_group)
                                .child(
                                    control("voice-bind-agent", "Bind agent session", false, cx)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let ws = v
                                                .fields
                                                .voice_workspace
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_owned();
                                            let tools = if can_edit_agent_tools {
                                                v.voice.agent_tool_overrides.get(&v.chat).cloned()
                                            } else {
                                                None
                                            };
                                            v.start(Job::Work(A::Voice(
                                                VoiceAction::BindAgentSession {
                                                    session_id: v
                                                        .voice
                                                        .agent_sessions
                                                        .get(&v.chat)
                                                        .cloned(),
                                                    conversation_id: v.chat.clone(),
                                                    model: v.model.clone(),
                                                    workspace_path: (!ws.is_empty()).then_some(ws),
                                                    permission_mode: v
                                                        .voice
                                                        .agent_permission_mode
                                                        .clone(),
                                                    enabled_tools: tools,
                                                },
                                            )));
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(caption(bound_caption, cx)),
                );
            }

            // Interrupt behavior toggle
            config = config.child(
                row().child(
                    choice_button(
                        "voice-interrupt-cancels",
                        "Speaking interrupts active Chat/Agent task",
                        self.voice.interrupt_cancels_agent,
                        cx,
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.voice.interrupt_cancels_agent = !v.voice.interrupt_cancels_agent;
                        cx.notify();
                    })),
                ),
            );
        }

        // Persona & speaker inputs
        config = config.child(
            column()
                .gap(px(space::SM))
                .child(caption("Persona & voice prompt", cx))
                .child(crate::ember::field(&self.fields.persona, cx))
                .child(crate::ember::field(&self.fields.speaker, cx)),
        );

        config
    }

    fn voice_conversation_card(&self, cx: &Context<Self>) -> Div {
        let mut col = section_card(cx).child(
            row()
                .justify_between()
                .child(
                    div()
                        .text_size(px(type_scale::BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if self.voice.active_target() == VoiceTarget::Agent {
                            "Routed agent output"
                        } else {
                            "Shared conversation"
                        }),
                )
                .child(caption(
                    if self.voice.task_working() {
                        "Working…"
                    } else {
                        "Synced"
                    },
                    cx,
                )),
        );

        for msg in self.messages.iter().rev().take(4).rev() {
            let role = msg["role"].as_str().unwrap_or("message");
            let content = text(&msg["content"]);
            if content.is_empty() {
                continue;
            }
            col = col.child(
                card(cx, radius::CONTROL)
                    .px(px(space::SM))
                    .py(px(space::XS))
                    .flex()
                    .flex_col()
                    .gap(px(space::HAIR))
                    .child(caption(role.to_owned(), cx))
                    .child(div().text_size(px(type_scale::LABEL)).child(content)),
            );
        }

        let live_stream = if !self.voice.agent_stream.is_empty() {
            Some(("Agent (streaming)", self.voice.agent_stream.as_str()))
        } else if !self.voice.chat_stream.is_empty() {
            Some(("Assistant (streaming)", self.voice.chat_stream.as_str()))
        } else {
            None
        };
        if let Some((label, content)) = live_stream {
            col = col.child(
                card(cx, radius::CONTROL)
                    .px(px(space::SM))
                    .py(px(space::SM))
                    .border_color(cx.theme().primary.opacity(0.35))
                    .flex()
                    .flex_col()
                    .gap(px(space::HAIR))
                    .child(caption(label, cx))
                    .child(div().text_size(px(type_scale::LABEL)).child(content.to_owned())),
            );
        }

        col
    }

    fn voice_model_transcript_card(&self, cx: &Context<Self>) -> Div {
        let mut card_col = section_card(cx).child(
            row()
                .justify_between()
                .child(
                    div()
                        .text_size(px(type_scale::BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .child("PersonaPlex model transcript"),
                )
                .child(
                    control(
                        "voice-toggle-transcript",
                        if self.voice.show_model_transcript {
                            "Hide"
                        } else {
                            "Show"
                        },
                        false,
                        cx,
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.voice.show_model_transcript = !v.voice.show_model_transcript;
                        cx.notify();
                    })),
                ),
        );
        if self.voice.show_model_transcript {
            card_col = card_col.child(
                div()
                    .text_size(px(type_scale::LABEL))
                    .text_color(cx.theme().secondary_foreground)
                    .child(self.voice_text.clone()),
            );
        }
        card_col
    }
}

fn toggle_voice_tool(tools: &mut Vec<String>, name: &str) {
    if let Some(index) = tools.iter().position(|tool| tool == name) {
        tools.remove(index);
    } else {
        tools.push(name.into());
    }
}

#[cfg(test)]
mod tests {
    use super::{AsrPreference, LiveSessionConfig, VoicePhase, VoiceRouting, VoiceState, VoiceTarget, meter_percent, voice_agent_tool_options, voice_catalog};

    #[core::prelude::v1::test]
    fn successful_bind_clears_pending_edits_and_uses_current_session_tools() {
        let mut voice = VoiceState::default();
        voice.agent_tool_overrides.insert("chat".into(), vec!["mcp/disabled/search".into()]);
        voice.agent_tool_overrides.insert("other".into(), vec!["read".into()]);
        voice.bind_agent_session("chat".into(), "bound".into());
        assert!(!voice.agent_tool_overrides.contains_key("chat"));
        assert_eq!(voice.agent_tool_overrides["other"], ["read"]);

        let panel = serde_json::json!({
            "_voice_agent_sessions": {"data":[
                {"id":"bound", "runtime_id":"simple", "enabled_tools":["write"]}
            ]},
            "_voice_agent_tools": {"data":[
                {"name":"read", "simple_tool":true},
                {"name":"write", "simple_tool":true},
                {"name":"mcp/disabled/search", "source":"mcp"}
            ]}
        });
        let (_, saved) = voice_agent_tool_options(&panel, Some(&voice.agent_sessions["chat"])).unwrap();
        assert_eq!(voice.agent_tool_overrides.get("chat").unwrap_or(&saved), &["write"]);
    }

    #[core::prelude::v1::test]
    fn resetting_chat_clears_only_the_unsaved_agent_tool_draft() {
        let mut voice = VoiceState::default();
        voice.agent_tool_overrides.insert(String::new(), vec!["read".into()]);
        voice.agent_tool_overrides.insert("saved".into(), vec!["write".into()]);
        voice.clear_agent_tool_draft();
        assert!(!voice.agent_tool_overrides.contains_key(""));
        assert_eq!(voice.agent_tool_overrides["saved"], ["write"]);
    }

    #[core::prelude::v1::test]
    fn voice_chat_tool_override_cannot_empty_a_simple_agent_tool_selection() {
        let mut voice = VoiceState::default();
        voice.toggle_tool(&crate::session::Options::default(), "web_search");
        assert_eq!(voice.enabled_tools, ["web_search"]);
        assert!(!voice.agent_tool_overrides.contains_key("chat"));

        let panel = serde_json::json!({
            "_voice_agent_preferences": {"default_runtime_id":"simple", "power_tools":["web_search"]},
            "_voice_agent_tools":{"data":[
                {"name":"read", "simple_tool":true},
                {"name":"write", "simple_tool":true},
                {"name":"web_search", "power_tool":true}
            ]}
        });
        let (tools, defaults) = voice_agent_tool_options(&panel, None).unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(defaults, ["read", "write"]);
    }

    #[core::prelude::v1::test]
    fn bound_agent_tool_picker_never_falls_back_to_global_defaults() {
        let panel = serde_json::json!({
            "_voice_agent_preferences": {"default_runtime_id":"simple"},
            "_voice_agent_sessions": {"data":[
                {"id":"legacy", "runtime_id":"simple", "enabled_tools":null},
                {"id":"empty", "runtime_id":"simple", "enabled_tools":[]}
            ]},
            "_voice_agent_tools": {"data":[{"name":"read", "simple_tool":true}]}
        });
        assert!(voice_agent_tool_options(&panel, Some("missing")).is_none());
        assert!(voice_agent_tool_options(&panel, Some("legacy")).is_none());
        assert!(voice_agent_tool_options(&panel, Some("empty")).unwrap().1.is_empty());
        assert_eq!(voice_agent_tool_options(&panel, None).unwrap().1, ["read"]);
    }

    #[core::prelude::v1::test]
    fn first_voice_toggle_inherits_only_the_chat_selection() {
        let chat = crate::session::Options {
            tools: ["selected".into()].into(),
            ..Default::default()
        };
        let mut voice = VoiceState::default();
        assert!(voice.tool_enabled(&chat, "selected"));
        assert!(!voice.tool_enabled(&chat, "off"));
        voice.toggle_tool(&chat, "selected");
        assert!(voice.custom_tools_configured);
        assert!(voice.enabled_tools.is_empty());
        voice.toggle_tool(&chat, "another");
        assert_eq!(voice.enabled_tools, ["another"]);
    }

    #[core::prelude::v1::test]
    fn voice_catalog_reads_daemon_runtime_and_tool_payloads() {
        let runtimes = serde_json::json!({"data":[{"id":"personaplex-source-1"}]});
        let tools = serde_json::json!({"data":[{"name":"web_search"}]});
        assert_eq!(voice_catalog(&runtimes, "runtimes")[0]["id"], "personaplex-source-1");
        assert_eq!(voice_catalog(&tools, "tools")[0]["name"], "web_search");
    }

    #[core::prelude::v1::test]
    fn voice_state_lifecycle_resets_cleanly() {
        let mut state = VoiceState::default();
        assert_eq!(state.phase, VoicePhase::Idle);
        assert!(state.show_config);

        state.on_start(&LiveSessionConfig {
            voice_model: String::new(),
            persona: String::new(),
            speaker: String::new(),
            target: VoiceTarget::Agent,
            routing: VoiceRouting::Auto,
            asr_preference: AsrPreference::Whisper,
            asr_available: Default::default(),
            interrupt_cancels_agent: false,
            conversation_id: String::new(),
            conversation_summary: None,
            recent_messages: vec![],
            chat_model: String::new(),
            chat_options: Default::default(),
            agent_session_id: None,
        });
        assert_eq!(state.phase, VoicePhase::Starting);
        assert!(!state.show_config);
        assert!(!state.playback_muted);
        state.target = VoiceTarget::Neither;
        assert_eq!(state.active_target(), VoiceTarget::Agent);
        assert_eq!(state.active_setup.unwrap().2, AsrPreference::Whisper);

        state.chat_working = true;
        state.playback_muted = true;
        state.pending_approval = Some(serde_json::json!({"id": "a1"}));
        assert!(state.task_working());

        state.on_done();
        assert_eq!(state.phase, VoicePhase::Idle);
        assert!(!state.task_working());
        assert!(!state.playback_muted);
        assert!(state.pending_approval.is_none());
        assert!(state.active_setup.is_none());
    }

    #[core::prelude::v1::test]
    fn meter_percent_clamps_to_unit_interval() {
        assert_eq!(meter_percent(-0.2), 0.0);
        assert_eq!(meter_percent(0.0), 0.0);
        assert!(meter_percent(0.1) > 0.4 && meter_percent(0.1) < 0.5);
        assert_eq!(meter_percent(1.0), 1.0);
    }
}
