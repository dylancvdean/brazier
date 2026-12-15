pub(crate) mod asr;
pub(crate) mod capture;
pub(crate) mod config;
pub(crate) mod qualification;
pub(crate) mod requests;
pub(crate) mod routing;
pub(crate) mod segmenter;
pub(crate) mod silero;
pub(crate) mod types;
pub(crate) mod vad;

use crate::ember::{radius, space, type_scale};
use gpui_kit::component::scroll::ScrollableElement as _;
use crate::panels::entries;
use crate::workspace::Action as A;
use crate::*;
use config::{
    AsrAvailability, AsrPreference, VoiceBackgroundRouting, VoiceConfig, VoiceSessionTarget,
    resolve_asr_engine,
};
use qualification::{MicrophoneClass, QualificationInput};
use routing::{
    build_voice_context, context_from_agent_values, context_from_chat_values, render_voice_prompt,
    summarize_for_voice, VoiceContextInput, TaskState,
};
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
pub(crate) struct VoiceApproval {
    pub session: String,
    pub run: String,
    pub approval: Value,
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceMetrics {
    pub transcript_wait_ms: Vec<f64>,
    pub interrupt_to_speech_stop_ms: Vec<f64>,
    pub transcript_texts: Vec<String>,
    pub vad_samples: u64,
    pub vad_window_p95_ms: f64,
    pub vad_queue_lag_p95_ms: f64,
    pub capture_vad: String,
    pub vad_processed_windows: u64,
    pub vad_last_inference_ms: f64,
    pub vad_average_inference_ms: f64,
    pub vad_current_queue_lag_ms: f64,
}

impl Default for VoiceMetrics {
    fn default() -> Self {
        Self {
            transcript_wait_ms: Vec::new(),
            interrupt_to_speech_stop_ms: Vec::new(),
            transcript_texts: Vec::new(),
            vad_samples: 0,
            vad_window_p95_ms: f64::INFINITY,
            vad_queue_lag_p95_ms: f64::INFINITY,
            capture_vad: "unavailable".into(),
            vad_processed_windows: 0,
            vad_last_inference_ms: 0.0,
            vad_average_inference_ms: 0.0,
            vad_current_queue_lag_ms: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QualificationPhase {
    #[default]
    Idle,
    Speech,
    Noise,
}

#[derive(Clone, Debug)]
pub(crate) struct QualificationState {
    pub microphone: MicrophoneClass,
    pub phase: QualificationPhase,
    pub transcript_baseline: usize,
    pub transcript_text_baseline: usize,
    pub vad_baseline: u64,
    pub interrupt_baseline: usize,
    pub speech_transcript_end: usize,
    pub speech_transcript_text_end: usize,
    pub noise_started_at: Option<std::time::Instant>,
    pub failures: Vec<String>,
    pub saved_path: Option<String>,
}

impl Default for QualificationState {
    fn default() -> Self {
        Self {
            microphone: MicrophoneClass::BuiltIn,
            phase: QualificationPhase::Idle,
            transcript_baseline: 0,
            transcript_text_baseline: 0,
            vad_baseline: 0,
            interrupt_baseline: 0,
            speech_transcript_end: 0,
            speech_transcript_text_end: 0,
            noise_started_at: None,
            failures: Vec::new(),
            saved_path: None,
        }
    }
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
    pub partial_transcript: String,
    pub tool_activity: Vec<VoiceToolActivity>,
    pub show_config: bool,
    pub notice: String,
    pub route_status: String,
    pub active_agent: Option<(String, String)>,
    pub agent_status: String,
    pub agent_text: String,
    pub pending_approval: Option<VoiceApproval>,
    pub metrics: VoiceMetrics,
    pub qualification: QualificationState,
    pub last_transcript: Option<(String, std::time::Instant)>,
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
            partial_transcript: String::new(),
            tool_activity: Vec::new(),
            show_config: true,
            notice: String::new(),
            route_status: String::new(),
            active_agent: None,
            agent_status: String::new(),
            agent_text: String::new(),
            pending_approval: None,
            metrics: VoiceMetrics::default(),
            qualification: QualificationState::default(),
            last_transcript: None,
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
        self.partial_transcript.clear();
        self.tool_activity.clear();
        self.notice.clear();
        self.route_status.clear();
        self.active_agent = None;
        self.agent_status.clear();
        self.agent_text.clear();
        self.pending_approval = None;
        self.metrics = VoiceMetrics::default();
        self.qualification.phase = QualificationPhase::Idle;
        self.qualification.noise_started_at = None;
        self.last_transcript = None;
        self.show_config = false;
    }

    pub(crate) fn on_done(&mut self) {
        self.phase = VoicePhase::Idle;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.native_tools = false;
        self.partial_transcript.clear();
        self.notice.clear();
        self.route_status.clear();
        self.active_agent = None;
        self.pending_approval = None;
        self.qualification.phase = QualificationPhase::Idle;
        self.qualification.noise_started_at = None;
        self.last_transcript = None;
    }

    pub(crate) fn record_user_transcript(&mut self, line: String) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        self.user_transcript = trimmed.to_owned();
        self.partial_transcript.clear();
        self.metrics.transcript_texts.push(trimmed.to_owned());
        if self.metrics.transcript_texts.len() > 500 {
            let drop = self.metrics.transcript_texts.len() - 500;
            self.metrics.transcript_texts.drain(..drop);
            self.qualification.transcript_text_baseline =
                self.qualification.transcript_text_baseline.saturating_sub(drop);
        }
    }

    pub(crate) fn record_tool_result(&mut self, call_id: String, name: String, output: String, ok: bool) {
        if let Some(entry) = self
            .tool_activity
            .iter_mut()
            .rev()
            .find(|item| item.call_id == call_id)
        {
            entry.output = Some(output);
            entry.ok = Some(ok);
        } else {
            self.tool_activity.push(VoiceToolActivity {
                call_id,
                name,
                arguments: String::new(),
                output: Some(output),
                ok: Some(ok),
            });
        }
    }

    /// Apply agent run events routed from live voice to the voice panel.
    pub(crate) fn apply_agent_event(&mut self, session: &str, run: &str, event: &Value) {
        let kind = text(&event["type"]);
        match kind.as_str() {
            "run-started" | "run-resumed" => {
                self.active_agent = Some((session.to_owned(), run.to_owned()));
                self.agent_status = "Agent working…".into();
                self.agent_text.clear();
            }
            "text-delta" if event["channel"] != "reasoning" => {
                self.agent_text.push_str(&text(&event["delta"]));
                if self.agent_text.chars().count() > 4000 {
                    let tail: String = self
                        .agent_text
                        .chars()
                        .rev()
                        .take(4000)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    self.agent_text = tail;
                }
            }
            "approval-required" => {
                let approval = event["approval"].clone();
                if approval.is_object() {
                    let summary = approval["summary"]
                        .as_str()
                        .or_else(|| approval["intent"].as_str())
                        .unwrap_or("Review the requested action.");
                    self.agent_status = format!("Waiting for approval: {summary}");
                    self.pending_approval = Some(VoiceApproval {
                        session: session.to_owned(),
                        run: run.to_owned(),
                        approval,
                    });
                }
            }
            "approval-resolved" => {
                let approval_id = text(&event["approvalId"]);
                if self.pending_approval.as_ref().is_some_and(|pending| {
                    text(&pending.approval["id"]) == approval_id || approval_id.is_empty()
                }) {
                    self.pending_approval = None;
                    self.agent_status = "Agent working…".into();
                }
            }
            "tool-started" => {
                let tool = text(&event["tool"]);
                if !tool.is_empty() {
                    self.agent_status = format!("Running {tool}…");
                }
            }
            "tool-completed" => {
                self.agent_status = "Agent working…".into();
            }
            "tool-failed" => {
                let tool = text(&event["tool"]);
                let error = text(&event["error"]);
                self.agent_status = if tool.is_empty() {
                    format!("Tool failed: {error}")
                } else {
                    format!("{tool} failed: {error}")
                };
            }
            "run-completed" => {
                self.agent_status = "Agent completed".into();
                self.active_agent = None;
                self.pending_approval = None;
            }
            "run-failed" | "run-cancelled" | "run-interrupted" => {
                self.agent_status = if let Some(error) = event["error"].as_str().filter(|e| !e.is_empty()) {
                    error.to_owned()
                } else {
                    match kind.as_str() {
                        "run-failed" => "Agent run failed".into(),
                        "run-cancelled" => "Agent task cancelled".into(),
                        _ => "Agent run interrupted".into(),
                    }
                };
                self.active_agent = None;
                self.pending_approval = None;
            }
            _ => {}
        }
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
                    for coordinator in self.coordinators.values_mut() {
                        coordinator.note_voice_live();
                    }
                } else if phase == VoicePhase::Idle {
                    self.voice.on_done();
                    for coordinator in self.coordinators.values_mut() {
                        coordinator.note_voice_off();
                    }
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
                self.voice.record_user_transcript(line);
            }
            VoiceEvent::UserTranscriptPartial(line) => {
                self.voice.partial_transcript = line.trim().to_owned();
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
                if !ok {
                    self.voice.route_status = format!("Tool failed: {name}");
                }
                self.voice.record_tool_result(call_id, name, output, ok);
            }
            VoiceEvent::Notice(msg) => {
                self.voice.notice = msg;
            }
            VoiceEvent::RouteStatus(status) => {
                self.voice.route_status = status;
            }
            VoiceEvent::BargeIn => {
                self.voice.route_status = "Listening…".into();
            }
            VoiceEvent::Capture {
                vad_samples,
                vad_window_p95_ms,
                vad_queue_lag_p95_ms,
                capture_vad,
                processed_windows,
                last_inference_ms,
                average_inference_ms,
                current_queue_lag_ms,
            } => {
                self.voice.metrics.vad_samples = vad_samples;
                self.voice.metrics.vad_window_p95_ms = vad_window_p95_ms;
                self.voice.metrics.vad_queue_lag_p95_ms = vad_queue_lag_p95_ms;
                self.voice.metrics.capture_vad = capture_vad.to_owned();
                self.voice.metrics.vad_processed_windows = processed_windows;
                self.voice.metrics.vad_last_inference_ms = last_inference_ms;
                self.voice.metrics.vad_average_inference_ms = average_inference_ms;
                self.voice.metrics.vad_current_queue_lag_ms = current_queue_lag_ms;
            }
            VoiceEvent::TranscriptWait(wait) => {
                self.voice.metrics.transcript_wait_ms.push(wait);
                if self.voice.metrics.transcript_wait_ms.len() > 1000 {
                    let drop = self.voice.metrics.transcript_wait_ms.len() - 1000;
                    self.voice.metrics.transcript_wait_ms.drain(..drop);
                }
            }
            VoiceEvent::InterruptLatency(latency) => {
                self.voice.metrics.interrupt_to_speech_stop_ms.push(latency);
                if self.voice.metrics.interrupt_to_speech_stop_ms.len() > 1000 {
                    let drop = self
                        .voice
                        .metrics
                        .interrupt_to_speech_stop_ms
                        .len()
                        - 1000;
                    self.voice.metrics.interrupt_to_speech_stop_ms.drain(..drop);
                }
            }
        }
        if self.voice.phase == VoicePhase::Live
            && !self.muted
            && !(self.voice.output_level > 0.01 && !self.voice.playback_muted)
            && self.voice.tool_activity.iter().all(|item| item.output.is_some())
            && self.voice.agent_status.is_empty()
        {
            self.status = if self.voice.input_level > 0.015 {
                "Hearing you…".into()
            } else {
                "Listening".into()
            };
        }
    }

    /// Apply a routed agent event while the Voice page is visible.
    pub(crate) fn apply_voice_agent_event(&mut self, session: &str, run: &str, event: &Value) {
        self.voice.apply_agent_event(session, run, event);
    }

    fn voice_context_prompt(&self, config: &VoiceConfig, persona: &str) -> String {
        let messages = if config.voice_session_target == VoiceSessionTarget::Agent {
            context_from_agent_values(&self.voice_agent_context)
        } else {
            context_from_chat_values(&self.messages)
        };
        let task = if let Some((session, run)) = &self.voice.active_agent {
            let _ = session;
            let _ = run;
            Some(TaskState {
                label: "Agent task".into(),
                status: if self.voice.agent_status.is_empty() {
                    "running".into()
                } else {
                    self.voice.agent_status.clone()
                },
                active_tool: None,
                confirmed_results: Vec::new(),
            })
        } else {
            None
        };
        let summary = summarize_for_voice(
            &messages,
            config.voice_context_summary_limit_chars as usize,
            None,
            task.as_ref(),
        );
        let context = build_voice_context(VoiceContextInput {
            persona_instructions: persona,
            conversation_summary: &summary,
            messages: &messages,
            task: task.as_ref(),
            response_directive: None,
            current_status: None,
            config,
        });
        render_voice_prompt(&context)
    }

    pub(crate) fn route_voice_transcript(&mut self, text: &str, cx: &mut Context<Self>) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some((previous, at)) = &self.voice.last_transcript
            && previous == trimmed
            && at.elapsed() < std::time::Duration::from_secs(3)
        {
            return;
        }
        self.voice.last_transcript = Some((trimmed.to_owned(), std::time::Instant::now()));
        let target_agent = self.voice_config.voice_session_target == VoiceSessionTarget::Agent;
        let key = if target_agent {
            if let Some(session) = self.voice_agent_session.clone() {
                self.ensure_agent_coordinator(&session)
            } else {
                self.prepare_chat_coordinator()
            }
        } else {
            self.prepare_chat_coordinator()
        };
        let coordinator_pending = self
            .coordinators
            .get(&key)
            .is_some_and(|coordinator| coordinator.snapshot().pending_approval.is_some());
        if self.voice.pending_approval.is_some() && !coordinator_pending {
            if let Some(allow) = routing::approval_decision(trimmed) {
                self.resolve_voice_approval(allow);
            } else {
                self.voice.notice =
                    "That was not a yes or a no, so nothing has run. Say yes to allow it, or no to stop."
                        .into();
            }
            cx.notify();
            return;
        }
        self.voice_utterance_seq = self.voice_utterance_seq.wrapping_add(1);
        let utterance_id = format!("gpui-utt-{}", self.voice_utterance_seq);
        let config = self.voice_config.clone();
        let effects = {
            let coordinator = self.coordinators.get_mut(&key).expect("prepared");
            coordinator.set_config(config);
            coordinator.note_voice_live();
            coordinator.on_voice_event(coordinator::CoordinatorVoiceEvent::UserTranscriptFinal {
                utterance_id,
                text: trimmed.to_owned(),
            });
            coordinator.drain_effects()
        };
        let sent_chat = effects.iter().any(|effect| {
            matches!(
                effect,
                coordinator::CoordinatorEffect::ChatResponseStarted { .. }
            )
        });
        let sent_agent = effects.iter().any(|effect| {
            matches!(
                effect,
                coordinator::CoordinatorEffect::AgentSubmit { .. }
            )
        });
        let queued = effects.iter().any(|effect| {
            matches!(
                effect,
                coordinator::CoordinatorEffect::PatchMessage { metadata, .. }
                    if metadata["queued"] == true
            )
        });
        let persona_only = effects.iter().find_map(|effect| match effect {
            coordinator::CoordinatorEffect::ShowStatus(Some(status))
                if status.contains("PersonaPlex-only") =>
            {
                Some(status.clone())
            }
            _ => None,
        });
        if self.voice_config.voice_session_target == VoiceSessionTarget::Neither {
            self.voice.route_status =
                format!("PersonaPlex-only: “{trimmed}” — not sent anywhere.");
        } else if sent_chat {
            self.voice.route_status = format!("Sent to Chat: “{trimmed}”");
            self.voice.notice.clear();
        } else if sent_agent {
            self.voice.route_status = format!("Sent to Agent: “{trimmed}”");
            self.voice.notice.clear();
        } else if queued {
            self.voice.route_status = format!("Queued: “{trimmed}”");
            self.voice.notice.clear();
        } else if let Some(status) = persona_only {
            self.voice.route_status = status;
        }
        self.apply_coordinator_effects(effects);
        cx.notify();
    }

    pub(crate) fn handle_voice_barge_in(&mut self, cx: &mut Context<Self>) {
        if self.voice.active_agent.is_some() {
            if routing::barge_in_cancels_agent(&self.voice_config, true) {
                let mut cancelled = false;
                if let Some(session) = self.voice_agent_session.clone() {
                    let key = self.ensure_agent_coordinator(&session);
                    let effects = {
                        let coordinator = self.coordinators.get_mut(&key).expect("prepared");
                        coordinator.note_voice_live();
                        coordinator.on_voice_event(
                            coordinator::CoordinatorVoiceEvent::UserSpeechStarted {
                                utterance_id: "barge-in".into(),
                            },
                        );
                        coordinator.drain_effects()
                    };
                    cancelled = effects.iter().any(|effect| {
                        matches!(effect, coordinator::CoordinatorEffect::AgentCancel { .. })
                    });
                    if cancelled {
                        self.apply_coordinator_effects(effects);
                    }
                }
                self.voice.route_status = "Barge-in cancelled the agent task".into();
                if !cancelled {
                    self.cancel_active_voice_agent();
                }
            } else {
                self.voice.route_status =
                    "Agent keeps running while the voice stops speaking".into();
            }
        } else {
            self.voice.route_status = "Listening…".into();
        }
        cx.notify();
    }

    fn start_voice_qualification(&mut self, cx: &mut Context<Self>) {
        let metrics = &self.voice.metrics;
        let qualification = &mut self.voice.qualification;
        qualification.phase = QualificationPhase::Speech;
        qualification.transcript_baseline = metrics.transcript_wait_ms.len();
        qualification.transcript_text_baseline = metrics.transcript_texts.len();
        qualification.vad_baseline = metrics.vad_samples;
        qualification.interrupt_baseline = metrics.interrupt_to_speech_stop_ms.len();
        qualification.failures.clear();
        qualification.saved_path = None;
        cx.notify();
    }

    fn start_voice_noise_window(&mut self, cx: &mut Context<Self>) {
        if self.voice.qualification.phase != QualificationPhase::Speech {
            return;
        }
        let metrics = &self.voice.metrics;
        let qualification = &mut self.voice.qualification;
        qualification.phase = QualificationPhase::Noise;
        qualification.speech_transcript_end = metrics.transcript_wait_ms.len();
        qualification.speech_transcript_text_end = metrics.transcript_texts.len();
        qualification.noise_started_at = Some(std::time::Instant::now());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        if view.voice.qualification.phase == QualificationPhase::Noise {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn save_voice_qualification(&mut self, cx: &mut Context<Self>) {
        let Some(noise_started) = self.voice.qualification.noise_started_at else {
            self.voice.notice =
                "Finish the speech and noise phases before saving qualification evidence.".into();
            cx.notify();
            return;
        };
        if self.voice.qualification.phase != QualificationPhase::Noise {
            self.voice.notice =
                "Finish the speech and noise phases before saving qualification evidence.".into();
            cx.notify();
            return;
        }
        let metrics = &self.voice.metrics;
        let qualification = &self.voice.qualification;
        let recognized = qualification::count_recognized_qualification_phrases(
            &metrics.transcript_texts[qualification
                .transcript_text_baseline
                .min(metrics.transcript_texts.len())
                ..qualification
                    .speech_transcript_text_end
                    .clamp(
                        qualification
                            .transcript_text_baseline
                            .min(metrics.transcript_texts.len()),
                        metrics.transcript_texts.len(),
                    )],
        );
        let noise_minutes = noise_started.elapsed().as_secs_f64() / 60.0;
        let false_noise = metrics
            .transcript_wait_ms
            .len()
            .saturating_sub(qualification.speech_transcript_end) as u64;
        let transcript_wait = metrics.transcript_wait_ms
            [qualification.transcript_baseline.min(metrics.transcript_wait_ms.len())
                ..qualification
                    .speech_transcript_end
                    .clamp(
                        qualification.transcript_baseline.min(metrics.transcript_wait_ms.len()),
                        metrics.transcript_wait_ms.len(),
                    )]
            .to_vec();
        let interrupt_to_stop = metrics
            .interrupt_to_speech_stop_ms
            [qualification
                .interrupt_baseline
                .min(metrics.interrupt_to_speech_stop_ms.len())..]
            .to_vec();
        let host = qualification::detect_host();
        let report = qualification::evaluate_voice_qualification(QualificationInput {
            host,
            microphone_class: qualification.microphone,
            expected_speech_utterances: qualification::VOICE_QUALIFICATION_PHRASES.len(),
            recognized_speech_utterances: recognized,
            noise_minutes,
            false_noise_utterances: false_noise,
            transcript_wait_ms: transcript_wait,
            interrupt_to_speech_stop_ms: interrupt_to_stop,
            vad_window_p95_ms: metrics.vad_window_p95_ms,
            vad_queue_lag_p95_ms: metrics.vad_queue_lag_p95_ms,
            vad_samples: metrics.vad_samples.saturating_sub(qualification.vad_baseline),
            capture_vad: metrics.capture_vad.clone(),
            models: (self.voice_model.clone(), self.model.clone()),
            created_at: None,
        });
        let host_id = report.json["host_id"].as_str().unwrap_or("host");
        let stamp = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%SZ");
        let name = format!("voice-{host_id}-{stamp}.json");
        let mut bytes = serde_json::to_vec_pretty(&report.json).unwrap_or_default();
        bytes.push(b'\n');
        match crate::workspace::save(&name, &bytes) {
            Ok(message) => {
                self.voice.qualification.failures = report.failures.clone();
                self.voice.qualification.saved_path = Some(message.clone());
                self.voice.qualification.phase = QualificationPhase::Idle;
                self.voice.qualification.noise_started_at = None;
                if report.passed {
                    self.voice.route_status =
                        format!("Qualification report saved and beta gate passed · {message}");
                    self.voice.notice.clear();
                } else {
                    self.voice.notice = format!(
                        "Report saved, but this trial did not satisfy the beta gate: {}",
                        report.failures.first().cloned().unwrap_or_else(|| "failed".into())
                    );
                }
            }
            Err(error) => {
                self.voice.notice = format!("Could not save qualification report · {error:#}");
            }
        }
        cx.notify();
    }

    fn voice_asr_availability(&self) -> AsrAvailability {
        AsrAvailability::from_capabilities(&self.panel)
    }

    fn voice_agent_sessions(&self) -> Vec<Value> {
        entries(&self.panel["_voice_agent_sessions"])
            .iter()
            .filter(|entry| {
                entry["id"].as_str().is_some_and(|id| !id.is_empty())
                    && entry["status"] != "retired"
            })
            .cloned()
            .collect()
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

    fn cancel_active_voice_agent(&mut self) {
        let Some((session, run)) = self.voice.active_agent.clone() else {
            return;
        };
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            self.voice.notice = "No host connection is available to cancel the agent task.".into();
            return;
        };
        let events = self.events_tx.clone();
        self.runtime.spawn(async move {
            let result = requests::cancel_agent_run(&client, &session, &run).await;
            let _ = events.unbounded_send(Event::Voice(match result {
                Ok(()) => VoiceEvent::RouteStatus("Agent task cancellation requested".into()),
                Err(error) => {
                    VoiceEvent::Notice(format!("Could not cancel the agent task: {error:#}"))
                }
            }));
        });
    }

    fn resolve_voice_approval(&mut self, allow: bool) {
        let Some(pending) = self.voice.pending_approval.clone() else {
            return;
        };
        let approval_id = text(&pending.approval["id"]);
        let coordinator_key = self.coordinators.iter().find_map(|(key, coordinator)| {
            coordinator
                .snapshot()
                .pending_approval
                .filter(|pending| pending.approval_id == approval_id)
                .map(|_| key.clone())
        });
        if let Some(key) = coordinator_key
            && let Some(coordinator) = self.coordinators.get_mut(&key)
        {
            coordinator.resolve_approval(if allow { "approve" } else { "deny" });
            let effects = coordinator.drain_effects();
            self.apply_coordinator_effects(effects);
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            self.voice.notice = "No host connection is available to answer the approval.".into();
            return;
        };
        let events = self.events_tx.clone();
        self.runtime.spawn(async move {
            let result = requests::decide_agent_approval(
                &client,
                &pending.session,
                &pending.run,
                &pending.approval,
                allow,
            )
            .await;
            let _ = events.unbounded_send(Event::Voice(match result {
                Ok(()) => VoiceEvent::RouteStatus(if allow {
                    "Allowed the agent action".into()
                } else {
                    "Refused the agent action".into()
                }),
                Err(error) => {
                    VoiceEvent::Notice(format!("Could not answer the approval: {error:#}"))
                }
            }));
        });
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
        if !self.voice.route_status.is_empty() {
            body = body.child(caption(self.voice.route_status.clone(), cx));
        }
        if live && self.voice_config.voice_session_target == VoiceSessionTarget::Agent {
            body = body.child(crate::ember::notice_kind(
                "Experimental: speech recognition can mishear you and the routed Agent acts on your words. Held actions need an explicit Allow once.",
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }

        if live || starting {
            body = body.child(self.voice_activity_card(cx));
        }

        if live {
            body = body.child(self.voice_qualification_card(cx));
        }

        if let Some(approval) = &self.voice.pending_approval
            && live
        {
            body = body.child(self.voice_approval_card(approval, cx));
        }

        if live
            && (!self.voice.agent_status.is_empty()
                || !self.voice.agent_text.is_empty()
                || self.voice.active_agent.is_some())
        {
            body = body.child(self.voice_agent_card(cx));
        }

        if !self.voice.tool_activity.is_empty() {
            body = body.child(self.voice_tools_card(cx));
        }

        if !live || self.voice.show_config {
            body = body.child(self.voice_config_card(voice_enabled, realtime_ready, cx));
        }

        if self.voice_config.show_voice_transcripts
            && (!self.voice_text.is_empty()
                || !self.voice.user_transcript.is_empty()
                || !self.voice.partial_transcript.is_empty())
        {
            body = body.child(self.voice_transcript_card(cx));
        }

        body
    }

    fn voice_qualification_card(&self, cx: &Context<Self>) -> Div {
        let qualification = &self.voice.qualification;
        let theme = cx.theme();
        let mut card = column()
            .gap(px(space::SM))
            .child(heading("Beta hardware qualification"));
        match qualification.phase {
            QualificationPhase::Idle => {
                let mut row = row().gap(px(space::SM)).flex_wrap().items_center();
                for (i, class) in MicrophoneClass::ALL.into_iter().enumerate() {
                    row = row.child(
                        choice_button(
                            ("voice-qual-mic", i),
                            class.label(),
                            qualification.microphone == class,
                            cx,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.voice.qualification.microphone = class;
                            cx.notify();
                        })),
                    );
                }
                let asr_any = self.voice_asr_availability().any();
                row = row.child(
                    control("voice-qual-start", "Qualify voice", true, cx)
                        .disabled(!asr_any)
                        .tooltip(if asr_any {
                            "Run the speech and noise test"
                        } else {
                            "Install a transcription runtime first"
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.start_voice_qualification(cx);
                        })),
                );
                card = card.child(row).child(caption(
                    "Read the 20 fixed sentences, interrupt at least three answers, then keep the microphone open for a 5 minute noise window. The report is saved as JSON and evaluated against the beta gate.",
                    cx,
                ));
            }
            QualificationPhase::Speech => {
                let mut phrases = column().gap_2();
                for (index, phrase) in qualification::VOICE_QUALIFICATION_PHRASES
                    .iter()
                    .enumerate()
                {
                    phrases = phrases.child(
                        div()
                            .text_size(px(type_scale::LABEL))
                            .text_color(theme.foreground)
                            .child(format!("{}. {phrase}", index + 1)),
                    );
                }
                card = card
                    .child(caption(
                        format!(
                            "Speech phase: read all {} sentences once, and interrupt at least three answers.",
                            qualification::VOICE_QUALIFICATION_PHRASES.len()
                        ),
                        cx,
                    ))
                    .child(phrases)
                    .child(
                        control("voice-qual-no-speech", "All read — start noise window", true, cx)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.start_voice_noise_window(cx);
                            })),
                    );
            }
            QualificationPhase::Noise => {
                let elapsed = qualification
                    .noise_started_at
                    .map(|started| started.elapsed().as_secs_f64() / 60.0)
                    .unwrap_or(0.0);
                card = card
                    .child(caption(
                        format!(
                            "Noise window: {:.1} / 5 minutes. Do not speak; use the room normally.",
                            elapsed
                        ),
                        cx,
                    ))
                    .child(
                        control("voice-qual-save", "Save qualification report", true, cx)
                            .tooltip(if elapsed < 5.0 {
                                "Reports saved before 5 minutes fail the beta gate"
                            } else {
                                "Evaluate the beta gate and save the JSON report"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.save_voice_qualification(cx);
                            })),
                    );
            }
        }
        if let Some(saved) = &qualification.saved_path {
            card = card.child(caption(format!("Last report · {saved}"), cx));
        }
        if !qualification.failures.is_empty() {
            let mut reasons = column().gap(px(space::HAIR));
            for failure in &qualification.failures {
                reasons = reasons.child(
                    div()
                        .text_size(px(type_scale::CAPTION))
                        .text_color(theme.danger)
                        .child(format!("• {failure}")),
                );
            }
            card = card
                .child(caption("Beta gate failures", cx))
                .child(reasons);
        }
        section_card(cx).child(card)
    }

    fn voice_approval_card(&self, approval: &VoiceApproval, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let value = &approval.approval;
        let summary = value["summary"]
            .as_str()
            .or_else(|| value["intent"].as_str())
            .unwrap_or("Review the requested action.");
        let tool = text(&value["tool"]);
        let risk = text(&value["risk"]);
        let environment = value["environment"].as_str().unwrap_or("sandbox");
        let mut body = column()
            .gap(px(space::XS))
            .child(heading("Approval required"))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(summary.to_owned()),
            )
            .child(caption(
                format!("{tool} · {risk} · {environment}"),
                cx,
            ))
            .child(caption(
                "Say yes to allow it or no to stop. Anything else leaves it held.",
                cx,
            ));
        body = body.child(
            row()
                .gap(px(space::SM))
                .child(
                    control("voice-approval-deny", "Refuse", false, cx)
                        .danger()
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.resolve_voice_approval(false);
                            cx.notify();
                        })),
                )
                .child(
                    control("voice-approval-allow", "Allow once", true, cx)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.resolve_voice_approval(true);
                            cx.notify();
                        })),
                ),
        );
        section_card(cx).child(body)
    }

    fn voice_agent_card(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let mut card = column()
            .gap(px(space::XS))
            .child(heading("Agent task"));
        if !self.voice.agent_status.is_empty() {
            card = card.child(
                row()
                    .justify_between()
                    .items_center()
                    .child(caption(self.voice.agent_status.clone(), cx))
                    .when(self.voice.active_agent.is_some(), |row| {
                        row.child(
                            control("voice-agent-cancel", "Cancel task", false, cx)
                                .danger()
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.cancel_active_voice_agent();
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        if !self.voice.agent_text.is_empty() {
            card = card.child(
                div()
                    .max_h(px(180.))
                    .overflow_y_scrollbar()
                    .text_size(px(type_scale::MESSAGE))
                    .line_height(relative(1.5))
                    .text_color(theme.foreground)
                    .child(self.voice.agent_text.clone()),
            );
        }
        section_card(cx).child(card)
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
                        v.cancel_voice_control();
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
                                v.cancel_voice_control();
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
                    let raw_persona = v.fields.persona.read(cx).value().trim().to_owned();
                    let speaker = v.fields.speaker.read(cx).value().trim().to_owned();
                    let config = v.voice_config.clone();
                    let persona = v.voice_context_prompt(&config, &raw_persona);
                    let cfg = LiveSessionConfig {
                        voice_model,
                        persona,
                        speaker,
                        max_duration_ms: config.max_duration_ms(),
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
                ))
                .child(caption(
                    format!(
                        "Speech detection: {} · {} windows · inference p95 {:.1} ms · queue lag p95 {:.1} ms",
                        self.voice.metrics.capture_vad,
                        self.voice.metrics.vad_processed_windows,
                        self.voice.metrics.vad_window_p95_ms,
                        self.voice.metrics.vad_queue_lag_p95_ms,
                    ),
                    cx,
                )),
        )
    }

    fn voice_tools_card(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let mut card = column()
            .gap(px(space::SM))
            .child(heading("Native Tool Calls"))
            .child(caption(
                "Native voice tools execute directly when the model calls an allowed tool; this host has no approval hold for them. Failures stay visible below.",
                cx,
            ));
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
        if !self.voice.partial_transcript.is_empty() {
            card = card.child(
                column()
                    .gap(px(space::XS))
                    .child(caption("You · live", cx))
                    .child(
                        div()
                            .text_size(px(type_scale::MESSAGE))
                            .line_height(relative(1.5))
                            .text_color(theme.muted_foreground)
                            .child(self.voice.partial_transcript.clone()),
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

        // Shared Chat/Agent routing and local voice integration configuration.
        let mut target_row = row().gap(px(space::SM)).flex_wrap();
        for (i, target) in VoiceSessionTarget::ALL.into_iter().enumerate() {
            target_row = target_row.child(
                choice_button(
                    ("voice-target", i),
                    target.label(),
                    self.voice_config.voice_session_target == target,
                    cx,
                )
                .tooltip(target.detail())
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_session_target = target;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        config = config
            .child(crate::ember::field_label("Send what I say to", cx))
            .child(target_row)
            .child(hint(
                self.voice_config.voice_session_target.detail(),
                cx,
            ));

        if self.voice_config.voice_session_target == VoiceSessionTarget::Agent {
            let sessions = self.voice_agent_sessions();
            config = config.child(crate::ember::field_label("Agent task session", cx));
            if sessions.is_empty() {
                let mut row = row().gap(px(space::SM)).flex_wrap();
                if let Some(selected) = self.voice_agent_session.clone() {
                    row = row.child(choice_button(
                        "voice-agent-session-bound",
                        format!("Session {selected}"),
                        true,
                        cx,
                    ));
                }
                config = config.child(row).child(hint(
                    "No agent session is bound to voice yet. Start or open a task in Agent mode, or bind one there and return here.",
                    cx,
                ));
            } else {
                let mut session_row = row().gap(px(space::SM)).flex_wrap();
                for (i, session) in sessions.iter().enumerate() {
                    let id = text(&session["id"]);
                    let title = session["title"]
                        .as_str()
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or(&id)
                        .chars()
                        .take(40)
                        .collect::<String>();
                    let selected = self.voice_agent_session.as_deref() == Some(id.as_str());
                    let pick = id.clone();
                    session_row = session_row.child(
                        choice_button(("voice-agent-session", i), title, selected, cx)
                            .tooltip(id.clone())
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.voice_agent_session = Some(pick.clone());
                                cx.notify();
                            })),
                    );
                }
                config = config.child(session_row);
            }
        }

        let mut routing_row = row().gap(px(space::SM)).flex_wrap();
        let target_neither =
            self.voice_config.voice_session_target == VoiceSessionTarget::Neither;
        for (i, routing) in VoiceBackgroundRouting::ALL.into_iter().enumerate() {
            routing_row = routing_row.child(
                choice_button(
                    ("voice-routing", i),
                    routing.label(),
                    self.voice_config.voice_background_routing == routing,
                    cx,
                )
                .disabled(target_neither)
                .tooltip(routing.detail())
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_background_routing = routing;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        config = config
            .child(crate::ember::field_label("Send transcript to background", cx))
            .child(routing_row)
            .child(hint(
                self.voice_config.voice_background_routing.detail(),
                cx,
            ));

        let availability = self.voice_asr_availability();
        let mut asr_row = row().gap(px(space::SM)).flex_wrap();
        for (i, preference) in AsrPreference::ALL.into_iter().enumerate() {
            let usable = match preference {
                AsrPreference::Auto => availability.any(),
                AsrPreference::WhisperCpp => availability.batch,
                AsrPreference::StreamingAsr => availability.streaming,
            };
            asr_row = asr_row.child(
                choice_button(
                    ("voice-asr", i),
                    preference.label(),
                    self.voice_config.asr_preference == preference,
                    cx,
                )
                .disabled(!usable)
                .tooltip(if usable {
                    preference.label().to_owned()
                } else {
                    "Not installed".to_owned()
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.asr_preference = preference;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        let resolved = resolve_asr_engine(self.voice_config.asr_preference, availability);
        let asr_detail = if availability.any() {
            if resolved == Some("streaming-asr") {
                "Transcribed by Nemotron streaming.".to_owned()
            } else if self.voice_config.asr_preference == AsrPreference::WhisperCpp
                && !availability.batch
            {
                "Whisper is selected but not installed.".to_owned()
            } else {
                "Transcribed by Whisper.".to_owned()
            }
        } else {
            "No transcription interface is installed on this host yet.".to_owned()
        };
        config = config
            .child(crate::ember::field_label("Transcription engine", cx))
            .child(asr_row)
            .child(hint(asr_detail, cx));

        let mut options_row = row().gap(px(space::SM)).flex_wrap().items_center();
        options_row = options_row
            .child(
                crate::ember::toggle("voice-show-transcripts")
                    .label("Show voice transcripts")
                    .checked(self.voice_config.show_voice_transcripts)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.voice_config.show_voice_transcripts = *on;
                        v.remember();
                        cx.notify();
                    })),
            )
            .child(
                crate::ember::toggle("voice-interrupt-cancels-agent")
                    .label("Interrupting also cancels the agent task")
                    .checked(self.voice_config.interrupt_cancels_agent)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.voice_config.interrupt_cancels_agent = *on;
                        v.remember();
                        cx.notify();
                    })),
            );
        config = config.child(options_row);

        let mut duration_row = row().gap(px(space::SM)).flex_wrap();
        for (i, minutes) in [10u64, 20, 30, 60].into_iter().enumerate() {
            let ms = minutes * 60 * 1000;
            duration_row = duration_row.child(
                choice_button(
                    ("voice-renewal", i),
                    format!("{minutes} min"),
                    self.voice_config.voice_session_max_duration_ms == ms,
                    cx,
                )
                .tooltip("Recreate the voice session after this long while live")
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_session_max_duration_ms = ms;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        config = config
            .child(crate::ember::field_label("Voice session renewal", cx))
            .child(duration_row);

        let mut turn_row = row().gap(px(space::SM)).flex_wrap();
        for (i, limit) in [0u32, 2, 4].into_iter().enumerate() {
            turn_row = turn_row.child(
                choice_button(
                    ("voice-context-turns", i),
                    format!("{limit} turns"),
                    self.voice_config.voice_context_recent_turn_limit == limit,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_context_recent_turn_limit = limit;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        let mut summary_row = row().gap(px(space::SM)).flex_wrap();
        for (i, limit) in [200u32, 400, 600].into_iter().enumerate() {
            summary_row = summary_row.child(
                choice_button(
                    ("voice-context-summary", i),
                    format!("{limit} chars"),
                    self.voice_config.voice_context_summary_limit_chars == limit,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_context_summary_limit_chars = limit;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        config = config
            .child(crate::ember::field_label("Voice context recent turns", cx))
            .child(turn_row)
            .child(crate::ember::field_label("Voice context summary budget", cx))
            .child(summary_row);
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

    /// Local voice routing and transcription preferences shown in Settings →
    /// Voice (stored in the GPUI local preference document, not on the host).
    pub(crate) fn voice_preferences_card(&self, cx: &Context<Self>) -> Div {
        let mut card = column()
            .gap(px(space::MD))
            .child(heading("Local voice routing"))
            .child(caption(
                "These preferences are stored on this computer and apply to voice sessions started in this workspace.",
                cx,
            ));

        let mut target_row = row().gap(px(space::SM)).flex_wrap();
        for (i, target) in VoiceSessionTarget::ALL.into_iter().enumerate() {
            target_row = target_row.child(
                choice_button(
                    ("settings-voice-target", i),
                    target.label(),
                    self.voice_config.voice_session_target == target,
                    cx,
                )
                .tooltip(target.detail())
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_session_target = target;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card
            .child(crate::ember::field_label("Send what I say to", cx))
            .child(target_row)
            .child(hint(self.voice_config.voice_session_target.detail(), cx));

        let neither = self.voice_config.voice_session_target == VoiceSessionTarget::Neither;
        let mut routing_row = row().gap(px(space::SM)).flex_wrap();
        for (i, routing) in VoiceBackgroundRouting::ALL.into_iter().enumerate() {
            routing_row = routing_row.child(
                choice_button(
                    ("settings-voice-routing", i),
                    routing.label(),
                    self.voice_config.voice_background_routing == routing,
                    cx,
                )
                .disabled(neither)
                .tooltip(routing.detail())
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_background_routing = routing;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card
            .child(crate::ember::field_label("Send transcript to background", cx))
            .child(routing_row)
            .child(hint(
                self.voice_config.voice_background_routing.detail(),
                cx,
            ));

        let availability = self.voice_asr_availability();
        let mut asr_row = row().gap(px(space::SM)).flex_wrap();
        for (i, preference) in AsrPreference::ALL.into_iter().enumerate() {
            let usable = match preference {
                AsrPreference::Auto => availability.any(),
                AsrPreference::WhisperCpp => availability.batch,
                AsrPreference::StreamingAsr => availability.streaming,
            };
            asr_row = asr_row.child(
                choice_button(
                    ("settings-voice-asr", i),
                    preference.label(),
                    self.voice_config.asr_preference == preference,
                    cx,
                )
                .disabled(!usable)
                .tooltip(if usable {
                    preference.label().to_owned()
                } else {
                    "Not installed".to_owned()
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.asr_preference = preference;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card
            .child(crate::ember::field_label("Transcription engine", cx))
            .child(asr_row);

        let mut duration_row = row().gap(px(space::SM)).flex_wrap();
        for (i, minutes) in [10u64, 20, 30, 60].into_iter().enumerate() {
            let ms = minutes * 60 * 1000;
            duration_row = duration_row.child(
                choice_button(
                    ("settings-voice-renewal", i),
                    format!("{minutes} min"),
                    self.voice_config.voice_session_max_duration_ms == ms,
                    cx,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.voice_config.voice_session_max_duration_ms = ms;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card
            .child(crate::ember::field_label("Voice session renewal", cx))
            .child(duration_row)
            .child(
                crate::ember::toggle("settings-voice-transcripts")
                    .label("Show voice transcripts")
                    .checked(self.voice_config.show_voice_transcripts)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.voice_config.show_voice_transcripts = *on;
                        v.remember();
                        cx.notify();
                    })),
            )
            .child(
                crate::ember::toggle("settings-voice-interrupt-cancels")
                    .label("Interrupting also cancels the agent task")
                    .checked(self.voice_config.interrupt_cancels_agent)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.voice_config.interrupt_cancels_agent = *on;
                        v.remember();
                        cx.notify();
                    })),
            );
        section_card(cx).child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{VoiceState, VoiceToolActivity};
    use serde_json::json;

    #[test]
    fn native_tool_results_surface_success_and_failure() {
        let mut state = VoiceState::default();
        state.tool_activity.push(VoiceToolActivity {
            call_id: "call-1".into(),
            name: "shell".into(),
            arguments: "{}".into(),
            output: None,
            ok: None,
        });
        state.record_tool_result("call-1".into(), "shell".into(), "exit 1".into(), false);
        assert_eq!(state.tool_activity[0].ok, Some(false));
        assert_eq!(state.tool_activity[0].output.as_deref(), Some("exit 1"));
        state.record_tool_result("orphan".into(), "read".into(), "boom".into(), false);
        assert_eq!(state.tool_activity.len(), 2);
        assert_eq!(state.tool_activity[1].name, "read");
    }

    #[test]
    fn routed_agent_approval_state_tracks_required_and_resolved_events() {
        let mut state = VoiceState::default();
        state.apply_agent_event(
            "session-1",
            "run-1",
            &json!({
                "type": "approval-required",
                "approval": {
                    "id": "apv-1",
                    "tool": "shell_run",
                    "summary": "Run rm -rf build",
                    "risk": "destructive",
                    "environment": "host",
                    "execution_location": {"kind": "daemon", "daemon_display_name": "Lab GPU"}
                }
            }),
        );
        let pending = state.pending_approval.as_ref().expect("pending approval");
        assert_eq!(pending.session, "session-1");
        assert_eq!(pending.run, "run-1");
        assert_eq!(pending.approval["id"], "apv-1");
        assert!(state.agent_status.contains("Run rm -rf build"));

        state.apply_agent_event(
            "session-1",
            "run-1",
            &json!({"type": "approval-resolved", "approvalId": "apv-1"}),
        );
        assert!(state.pending_approval.is_none());
        assert_eq!(state.agent_status, "Agent working…");

        state.apply_agent_event(
            "session-1",
            "run-1",
            &json!({"type": "tool-failed", "tool": "shell_run", "error": "exit 1"}),
        );
        assert!(state.agent_status.contains("exit 1"));
        state.apply_agent_event(
            "session-1",
            "run-1",
            &json!({"type": "run-completed"}),
        );
        assert!(state.active_agent.is_none());
        assert_eq!(state.agent_status, "Agent completed");
    }

    #[test]
    fn routed_agent_tracks_active_run_and_cancellation_outcome() {
        let mut state = VoiceState::default();
        state.apply_agent_event("session-1", "run-1", &json!({"type": "run-started"}));
        assert_eq!(
            state.active_agent,
            Some(("session-1".to_owned(), "run-1".to_owned()))
        );
        state.apply_agent_event(
            "session-1",
            "run-1",
            &json!({"type": "text-delta", "delta": "Working on it", "channel": "text"}),
        );
        assert_eq!(state.agent_text, "Working on it");
        state.apply_agent_event(
            "session-1",
            "run-1",
            &json!({"type": "run-cancelled"}),
        );
        assert!(state.active_agent.is_none());
        assert_eq!(state.agent_status, "Agent task cancelled");
    }

    #[test]
    fn transcript_metrics_feed_qualification_baselines() {
        let mut state = VoiceState {
            partial_transcript: "hel".into(),
            ..Default::default()
        };
        state.record_user_transcript("hello".into());
        state.record_user_transcript("  ".into());
        assert_eq!(state.user_transcript, "hello");
        assert!(state.partial_transcript.is_empty());
        assert_eq!(state.metrics.transcript_texts, vec!["hello"]);
    }
}
