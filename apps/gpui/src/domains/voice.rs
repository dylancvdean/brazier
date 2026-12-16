pub(crate) mod capture;
pub(crate) mod config;
pub(crate) mod qualification;
pub(crate) mod requests;
pub(crate) mod segmenter;
pub(crate) mod silero;
pub(crate) mod types;
pub(crate) mod vad;

use crate::ember::{radius, space, type_scale};
use crate::panels::entries;
use crate::workspace::Action as A;
use gpui_kit::component::scroll::ScrollableElement as _;
use crate::*;
use config::{AsrAvailability, AsrPreference, resolve_asr_engine};
use gpui_kit::component::text::TextView;
use qualification::{MicrophoneClass, QualificationInput};
use std::time::{Duration, Instant};
use types::{LiveSessionConfig, VoiceAction, VoiceEvent, VoiceJob, VoicePhase};

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) struct VoiceToolActivity {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    pub output: Option<String>,
    pub ok: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceEntryKind {
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceTranscriptEntry {
    pub id: u64,
    pub kind: VoiceEntryKind,
    pub at_unix: i64,
    pub text: String,
    pub streaming: bool,
    pub call_id: String,
    pub tool_name: String,
    pub arguments: String,
    pub output: Option<String>,
    pub ok: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct VoiceError {
    pub message: String,
    pub details: String,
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

fn average(values: &[f64]) -> Option<f64> {
    let finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        None
    } else {
        Some(finite.iter().sum::<f64>() / finite.len() as f64)
    }
}

fn p95(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        let value = qualification::percentile(values, 0.95);
        value.is_finite().then_some(value)
    }
}

fn last(values: &[f64]) -> Option<f64> {
    values.last().copied().filter(|value| value.is_finite())
}

impl VoiceMetrics {
    pub(crate) fn transcript_last(&self) -> Option<f64> {
        last(&self.transcript_wait_ms)
    }

    pub(crate) fn transcript_avg(&self) -> Option<f64> {
        average(&self.transcript_wait_ms)
    }

    pub(crate) fn transcript_p95(&self) -> Option<f64> {
        p95(&self.transcript_wait_ms)
    }

    pub(crate) fn interrupt_last(&self) -> Option<f64> {
        last(&self.interrupt_to_speech_stop_ms)
    }

    pub(crate) fn interrupt_avg(&self) -> Option<f64> {
        average(&self.interrupt_to_speech_stop_ms)
    }

    pub(crate) fn interrupt_p95(&self) -> Option<f64> {
        p95(&self.interrupt_to_speech_stop_ms)
    }

    /// Silero VAD processes 32 ms windows; average inference time divided by
    /// the window duration is the VAD real-time factor.
    pub(crate) fn vad_rtf(&self) -> Option<f64> {
        (self.vad_processed_windows > 0 && self.vad_average_inference_ms > 0.0)
            .then_some(self.vad_average_inference_ms / 32.0)
    }

    pub(crate) fn has_any(&self) -> bool {
        !self.transcript_wait_ms.is_empty()
            || !self.interrupt_to_speech_stop_ms.is_empty()
            || self.vad_processed_windows > 0
            || self.vad_samples > 0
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
    pub noise_started_at: Option<Instant>,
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
    pub active_model: String,
    pub started_at: Option<i64>,
    pub user_transcript: String,
    pub partial_transcript: String,
    pub entries: Vec<VoiceTranscriptEntry>,
    pub next_entry_id: u64,
    pub active_assistant: Option<u64>,
    pub tool_activity: Vec<VoiceToolActivity>,
    pub show_config: bool,
    pub notice: String,
    pub status_line: String,
    pub error: Option<VoiceError>,
    pub last_start_config: Option<LiveSessionConfig>,
    pub metrics: VoiceMetrics,
    pub qualification: QualificationState,
    pub last_transcript: Option<(String, Instant)>,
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
            active_model: String::new(),
            started_at: None,
            user_transcript: String::new(),
            partial_transcript: String::new(),
            entries: Vec::new(),
            next_entry_id: 1,
            active_assistant: None,
            tool_activity: Vec::new(),
            show_config: true,
            notice: String::new(),
            status_line: String::new(),
            error: None,
            last_start_config: None,
            metrics: VoiceMetrics::default(),
            qualification: QualificationState::default(),
            last_transcript: None,
        }
    }
}

impl VoiceState {
    pub(crate) fn on_start(&mut self, config: &LiveSessionConfig) {
        self.phase = VoicePhase::Starting;
        self.engine.clear();
        self.wire_protocol.clear();
        self.native_tools = false;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.active_model = config.voice_model.clone();
        self.started_at = Some(chrono::Utc::now().timestamp());
        self.user_transcript.clear();
        self.partial_transcript.clear();
        self.entries.clear();
        self.next_entry_id = 1;
        self.active_assistant = None;
        self.tool_activity.clear();
        self.notice.clear();
        self.status_line.clear();
        self.error = None;
        self.last_start_config = Some(config.clone());
        self.metrics = VoiceMetrics::default();
        self.qualification.phase = QualificationPhase::Idle;
        self.qualification.noise_started_at = None;
        self.qualification.failures.clear();
        self.last_transcript = None;
        self.show_config = false;
    }

    pub(crate) fn on_done(&mut self) {
        self.phase = VoicePhase::Idle;
        self.playback_muted = false;
        self.input_level = 0.0;
        self.output_level = 0.0;
        self.partial_transcript.clear();
        self.active_assistant = None;
        for entry in &mut self.entries {
            entry.streaming = false;
        }
        self.status_line.clear();
        self.qualification.phase = QualificationPhase::Idle;
        self.qualification.noise_started_at = None;
        self.last_transcript = None;
    }

    pub(crate) fn set_error(&mut self, message: impl Into<String>, details: impl Into<String>) {
        self.error = Some(VoiceError {
            message: message.into(),
            details: details.into(),
        });
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    fn time_now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    fn push_entry(&mut self, kind: VoiceEntryKind, text: String) -> u64 {
        let id = self.next_entry_id;
        self.next_entry_id = self.next_entry_id.wrapping_add(1).max(1);
        self.entries.push(VoiceTranscriptEntry {
            id,
            kind,
            at_unix: Self::time_now(),
            text,
            streaming: false,
            call_id: String::new(),
            tool_name: String::new(),
            arguments: String::new(),
            output: None,
            ok: None,
        });
        id
    }

    pub(crate) fn record_user_partial(&mut self, text: String) {
        self.partial_transcript = text;
    }

    pub(crate) fn record_user_transcript(&mut self, line: String) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        self.user_transcript = trimmed.to_owned();
        self.partial_transcript.clear();
        self.active_assistant = None;
        self.push_entry(VoiceEntryKind::User, trimmed.to_owned());
        self.metrics.transcript_texts.push(trimmed.to_owned());
        if self.metrics.transcript_texts.len() > 500 {
            let drop = self.metrics.transcript_texts.len() - 500;
            self.metrics.transcript_texts.drain(..drop);
            self.qualification.transcript_text_baseline =
                self.qualification.transcript_text_baseline.saturating_sub(drop);
        }
    }

    pub(crate) fn record_model_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(id) = self.active_assistant
            && let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id)
            && entry.kind == VoiceEntryKind::Assistant
        {
            entry.text.push_str(delta);
            if entry.text.len() > 100_000 {
                let cut = entry.text.ceil_char_boundary(entry.text.len() - 80_000);
                entry.text.drain(..cut);
            }
            return;
        }
        let id = self.push_entry(VoiceEntryKind::Assistant, String::new());
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            entry.text.push_str(delta);
            entry.streaming = true;
        }
        self.active_assistant = Some(id);
    }

    pub(crate) fn finish_assistant(&mut self, final_text: String) {
        let final_text = final_text.trim();
        if let Some(id) = self.active_assistant.take() {
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
                if !final_text.is_empty() {
                    entry.text = final_text.to_owned();
                }
                entry.streaming = false;
            }
            return;
        }
        if !final_text.is_empty() {
            self.push_entry(VoiceEntryKind::Assistant, final_text.to_owned());
        }
    }

    pub(crate) fn finish_response(&mut self) {
        if let Some(id) = self.active_assistant.take()
            && let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id)
        {
            entry.streaming = false;
        }
    }

    pub(crate) fn record_tool_call(&mut self, call_id: String, name: String, arguments: String) {
        self.tool_activity.push(VoiceToolActivity {
            call_id: call_id.clone(),
            name: name.clone(),
            arguments: arguments.clone(),
            output: None,
            ok: None,
        });
        if self.tool_activity.len() > 100 {
            let drop_count = self.tool_activity.len() - 100;
            self.tool_activity.drain(..drop_count);
        }
        let id = self.push_entry(VoiceEntryKind::Tool, String::new());
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            entry.call_id = call_id;
            entry.tool_name = name;
            entry.arguments = arguments;
            entry.output = None;
            entry.ok = None;
        }
    }

    pub(crate) fn record_tool_result(&mut self, call_id: String, name: String, output: String, ok: bool) {
        if let Some(entry) = self
            .tool_activity
            .iter_mut()
            .rev()
            .find(|item| item.call_id == call_id)
        {
            entry.output = Some(output.clone());
            entry.ok = Some(ok);
        } else {
            self.tool_activity.push(VoiceToolActivity {
                call_id: call_id.clone(),
                name: name.clone(),
                arguments: String::new(),
                output: Some(output.clone()),
                ok: Some(ok),
            });
        }
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.kind == VoiceEntryKind::Tool && entry.call_id == call_id)
        {
            entry.output = Some(output);
            entry.ok = Some(ok);
        } else {
            let id = self.push_entry(VoiceEntryKind::Tool, String::new());
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
                entry.call_id = call_id;
                entry.tool_name = name;
                entry.output = Some(output);
                entry.ok = Some(ok);
            }
        }
    }

    pub(crate) fn pending_tool_count(&self) -> usize {
        self.tool_activity
            .iter()
            .filter(|item| item.output.is_none())
            .count()
    }

    pub(crate) fn has_transcript(&self) -> bool {
        !self.entries.is_empty() || !self.partial_transcript.trim().is_empty()
    }

    pub(crate) fn transcript_plain(&self) -> String {
        let mut output = String::new();
        for entry in &self.entries {
            let timestamp = crate::ember::format_datetime_secs(entry.at_unix);
            match entry.kind {
                VoiceEntryKind::User => {
                    output.push_str(&format!("You [{timestamp}]: {}\n\n", entry.text.trim()));
                }
                VoiceEntryKind::Assistant => {
                    output.push_str(&format!(
                        "Assistant [{timestamp}]: {}\n\n",
                        entry.text.trim()
                    ));
                }
                VoiceEntryKind::Tool => {
                    let status = match entry.ok {
                        None => "running",
                        Some(true) => "completed",
                        Some(false) => "failed",
                    };
                    output.push_str(&format!(
                        "Tool {} [{timestamp}] ({status})",
                        entry.tool_name
                    ));
                    if !entry.arguments.trim().is_empty() && entry.arguments.trim() != "{}" {
                        output.push_str(&format!("\nArguments: {}", entry.arguments.trim()));
                    }
                    if let Some(result) = entry.output.as_deref() {
                        output.push_str(&format!("\nResult: {}", result.trim()));
                    }
                    output.push_str("\n\n");
                }
            }
        }
        if !self.partial_transcript.trim().is_empty() {
            output.push_str(&format!("You (live): {}\n", self.partial_transcript.trim()));
        }
        output.trim_end().to_owned()
    }

    pub(crate) fn transcript_markdown(&self) -> String {
        let mut output = String::from("# Brazier voice transcript\n\n");
        if let Some(started) = self.started_at {
            output.push_str(&format!(
                "Started {}\n\n",
                crate::ember::format_datetime_secs(started)
            ));
        }
        if !self.active_model.is_empty() {
            output.push_str(&format!("Model: `{}`\n\n", self.active_model));
        }
        if !self.engine.is_empty() {
            output.push_str(&format!(
                "Engine: {} · {}\n\n",
                engine_label(&self.engine),
                self.wire_protocol
            ));
        }
        for entry in &self.entries {
            let timestamp = crate::ember::format_datetime_secs(entry.at_unix);
            match entry.kind {
                VoiceEntryKind::User => {
                    output.push_str(&format!("### You · {timestamp}\n\n{}\n\n", entry.text.trim()));
                }
                VoiceEntryKind::Assistant => {
                    output.push_str(&format!(
                        "### Assistant · {timestamp}\n\n{}\n\n",
                        entry.text.trim()
                    ));
                }
                VoiceEntryKind::Tool => {
                    let status = match entry.ok {
                        None => "running",
                        Some(true) => "completed",
                        Some(false) => "failed",
                    };
                    output.push_str(&format!(
                        "### Tool `{}` · {timestamp} · {status}\n\n",
                        entry.tool_name
                    ));
                    if !entry.arguments.trim().is_empty() && entry.arguments.trim() != "{}" {
                        output.push_str(&format!("```json\n{}\n```\n\n", entry.arguments.trim()));
                    }
                    if let Some(result) = entry.output.as_deref() {
                        output.push_str(&format!("```\n{}\n```\n\n", result.trim()));
                    }
                }
            }
        }
        if !self.partial_transcript.trim().is_empty() {
            output.push_str(&format!(
                "### You · live\n\n{}\n",
                self.partial_transcript.trim()
            ));
        }
        output
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceFix {
    OpenSettings,
    OpenRuntimes,
    OpenRecommended,
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceBlocker {
    pub message: String,
    pub fix: VoiceFix,
    pub fix_label: &'static str,
}

impl VoiceBlocker {
    fn action(&self) -> A {
        match self.fix {
            VoiceFix::OpenSettings => A::Visit(Page::Preferences(settings::Section::Voice)),
            VoiceFix::OpenRuntimes => A::Visit(Page::Runtimes),
            VoiceFix::OpenRecommended => A::Visit(Page::Recommendations),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceReadiness {
    pub ready: bool,
    pub blockers: Vec<VoiceBlocker>,
    pub resolved_model: String,
    pub engine: String,
    pub native_tools: bool,
    pub realtime_ready: bool,
    pub voice_enabled: bool,
}

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    pane.child(view.workspace_panel(cx, |body| view.voice_panel(body, cx)))
}

pub(crate) fn meter_percent(level: f32) -> f32 {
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

fn engine_label(engine: &str) -> &str {
    match engine {
        "vllm-omni" => "vLLM-Omni",
        "fish-mlx" => "Fish MLX",
        "" => "Realtime voice",
        other => other,
    }
}

fn voice_model_engine(id: &str) -> Option<&'static str> {
    if id.starts_with("vllm-omni:") {
        Some("vllm-omni")
    } else if id.starts_with("fish-mlx:") {
        Some("fish-mlx")
    } else {
        None
    }
}

fn voice_model_engine_for(m: &Value) -> Option<&'static str> {
    let id = text(&m["id"]);
    if let Some(engine) = voice_model_engine(&id) {
        return Some(engine);
    }
    match text(&m["engine"]).as_str() {
        "vllm-omni" => Some("vllm-omni"),
        "fish-mlx" => Some("fish-mlx"),
        _ => None,
    }
}

fn is_voice_model_id(id: &str) -> bool {
    voice_model_engine(id).is_some()
}

/// Only native-tool duplex voice models can drive a live Voice session.
pub(crate) fn is_compatible_voice_model(m: &Value) -> bool {
    let id = text(&m["id"]);
    let engine = voice_model_engine_for(m);
    let Some(engine) = engine else {
        return false;
    };
    if !is_voice_model_id(&id) && !matches!(text(&m["engine"]).as_str(), "vllm-omni" | "fish-mlx") {
        return false;
    }
    if let Some(operations) = m["operations"].as_array()
        && !operations.iter().any(|operation| operation == "realtime-voice")
    {
        return false;
    }
    let caps = &m["capabilities"];
    if !caps.is_null() {
        if caps["tools"] != true {
            return false;
        }
        let inputs = entries(&caps["input_modalities"]);
        if !inputs.is_empty() && !inputs.iter().any(|mode| mode == "audio") {
            return false;
        }
        let outputs = entries(&caps["output_modalities"]);
        if !outputs.is_empty() && !outputs.iter().any(|mode| mode == "audio") {
            return false;
        }
    }
    matches!(engine, "vllm-omni" | "fish-mlx")
}

fn is_voice_runtime(rt: &Value) -> bool {
    let rt_id = text(&rt["id"]).to_ascii_lowercase();
    let engine = text(&rt["engine"]).to_ascii_lowercase();
    let kind = text(&rt["kind"]).to_ascii_lowercase();
    engine == "vllm-omni"
        || engine == "fish-mlx"
        || rt_id.contains("vllm-omni")
        || rt_id.contains("fish-mlx")
        || kind.contains("voice")
}

fn is_whisper_model(m: &Value) -> bool {
    let id = text(&m["id"]);
    id.starts_with("whisper:") || text(&m["engine"]) == "whisper.cpp"
}

fn is_streaming_model(m: &Value) -> bool {
    let id = text(&m["id"]);
    id.starts_with("streaming-asr:") || text(&m["engine"]) == "streaming-asr"
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn selectable_code(
    id: impl Into<ElementId>,
    text: &str,
    color: Hsla,
) -> TextView {
    TextView::html(
        id,
        format!("<pre>{}</pre>", escape_html(text)),
    )
    .selectable(true)
    .text_size(px(11.))
    .text_color(color)
}

/// Translate low-level microphone/device/transport failures into actionable
/// UI copy while keeping the raw error in copyable details.
pub(crate) fn friendly_voice_error(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("permission")
        || lower.contains("not permitted")
        || lower.contains("operation not permitted")
        || lower.contains("access is denied")
        || lower.contains("notallowed")
        || lower.contains("privacy")
        || lower.contains("unauthorized")
    {
        return "Microphone access is blocked. Allow Brazier in System Settings → Privacy & Security → Microphone (or your desktop audio privacy settings), then retry.".into();
    }
    if lower.contains("no microphone") || lower.contains("no input") || lower.contains("input device") {
        return "No microphone was found. Connect an input device and retry.".into();
    }
    if lower.contains("no speaker") || lower.contains("no output") || lower.contains("output device") {
        return "No speaker was found. Connect an output device and retry.".into();
    }
    if lower.contains("microphone disconnected") {
        return "The microphone disconnected during the session. Check the connection and retry.".into();
    }
    if lower.contains("unsupported audio device format") || lower.contains("sample format") {
        return "The selected audio device format is not supported. Choose another microphone or speaker in your system audio settings and retry.".into();
    }
    if lower.contains("no voice runtime")
        || lower.contains("no voice runtime is installed")
        || lower.contains("does not provide vllm-omni")
    {
        return "No usable voice runtime was found. Build or activate vLLM-Omni or Fish MLX in Runtimes, then retry.".into();
    }
    if lower.contains("license") {
        return "Accept the Fish Audio license in Recommended before starting the voice model.".into();
    }
    if lower.contains("handshake rejected") || lower.contains("voice disconnected") {
        return "The connection to the local voice server was interrupted. Check the host and retry.".into();
    }
    if lower.contains("speech detector") || lower.contains("silero") {
        return format!("Voice detection could not start cleanly. {error}");
    }
    if lower.contains("no speech") {
        return "No speech was detected in that recording. Try again closer to the microphone.".into();
    }
    if lower.contains("expected wav") || lower.contains("not a wav") || lower.contains("choose a wav") {
        return "Choose a PCM/WAV recording under 32 MB and try again.".into();
    }
    if lower.contains("no transcription engine")
        || lower.contains("transcription")
        || lower.contains("whisper")
        || lower.contains("streaming-asr")
    {
        return format!("Transcription could not run. Install or select Whisper / streaming ASR in Runtimes or Recommended, then retry. ({error})");
    }
    if lower.contains("no audio captured") || lower.contains("no speech detected") {
        return "No audio was captured. Check that a microphone is connected and allowed, then retry.".into();
    }
    error.to_owned()
}

pub(crate) fn friendly_dictation_error(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("permission")
        || lower.contains("not permitted")
        || lower.contains("operation not permitted")
        || lower.contains("access is denied")
        || lower.contains("notallowed")
        || lower.contains("privacy")
        || lower.contains("unauthorized")
    {
        return "Microphone access is blocked. Allow Brazier in System Settings → Privacy & Security → Microphone (or your desktop audio privacy settings), then retry.".into();
    }
    if lower.contains("no microphone") || lower.contains("no input") || lower.contains("input device") {
        return "No microphone was found. Connect an input device and retry.".into();
    }
    if lower.contains("microphone disconnected") {
        return "The microphone disconnected during dictation. Check the connection and retry.".into();
    }
    if lower.contains("expected wav")
        || lower.contains("not a wav")
        || lower.contains("choose a wav")
        || lower.contains("wav recording")
    {
        return "Choose a PCM/WAV recording under 32 MB and try again.".into();
    }
    if lower.contains("no transcription engine")
        || lower.contains("transcription")
        || lower.contains("whisper")
        || lower.contains("streaming-asr")
    {
        return format!("Transcription could not run. Install or select Whisper / streaming ASR in Runtimes or Recommended, then retry. ({error})");
    }
    if lower.contains("no speech") {
        return "No speech was detected in that recording. Try again closer to the microphone.".into();
    }
    if lower.contains("no audio captured") {
        return "No audio was captured. Check that a microphone is connected and allowed, then retry.".into();
    }
    if lower.contains("unsupported audio device format") || lower.contains("sample format") {
        return "The selected microphone format is not supported. Choose another input device and retry.".into();
    }
    error.to_owned()
}

impl Desktop {
    pub(crate) fn voice_readiness(&self) -> VoiceReadiness {
        let realtime = &self.panel["features"]["audio_interfaces"]["realtime_voice"];
        let voice_enabled = self.panel["features"]["voice_enabled"] == true;
        let realtime_ready = realtime["available"] == true;
        let native_tools = realtime["native_tools"] == true;
        let capability_engine = text(&realtime["engine"]);
        let runtimes: Vec<&Value> = entries(&self.panel["_voice_runtimes"]["data"])
            .iter()
            .filter(|rt| is_voice_runtime(rt))
            .collect();
        let compatible: Vec<&Value> = self
            .models
            .iter()
            .filter(|model| is_compatible_voice_model(model))
            .collect();
        let host_default = text(&self.panel["_voice_settings"]["default_voice_model"]);
        let selected = self.voice_model.as_str();
        let selected_ok = selected.is_empty()
            || compatible
                .iter()
                .any(|model| text(&model["id"]) == selected);
        let resolved_model = if selected_ok && !selected.is_empty() {
            selected.to_owned()
        } else if !host_default.is_empty()
            && compatible
                .iter()
                .any(|model| text(&model["id"]) == host_default)
        {
            host_default
        } else {
            compatible
                .first()
                .map(|model| text(&model["id"]))
                .unwrap_or_default()
        };
        let model_engine = voice_model_engine(&resolved_model);
        let has_runtime_for_model = match model_engine {
            Some(engine) => {
                if runtimes.is_empty() {
                    realtime_ready && (capability_engine.is_empty() || capability_engine == engine)
                } else {
                    runtimes.iter().any(|rt| {
                        text(&rt["engine"]).eq_ignore_ascii_case(engine)
                            || text(&rt["id"]).to_ascii_lowercase().contains(engine)
                    })
                }
            }
            None => !runtimes.is_empty() || realtime_ready,
        };
        let engine = if realtime_ready && !capability_engine.is_empty() {
            capability_engine
        } else if let Some(engine) = model_engine {
            engine.to_owned()
        } else {
            capability_engine
        };
        let mut blockers = Vec::new();
        if !voice_enabled {
            blockers.push(VoiceBlocker {
                message: "Realtime voice is disabled on this host.".into(),
                fix: VoiceFix::OpenSettings,
                fix_label: "Open Voice settings",
            });
        }
        let renewal = self.voice_config.voice_session_max_duration_ms;
        if renewal != 0 && !(60_000..=24 * 60 * 60 * 1000).contains(&renewal) {
            blockers.push(VoiceBlocker {
                message: "Voice session renewal budget is outside the supported range.".into(),
                fix: VoiceFix::OpenSettings,
                fix_label: "Open Voice settings",
            });
        }
        if !selected_ok {
            blockers.push(VoiceBlocker {
                message: "The selected voice model is not an installed compatible native-tool duplex model. Choose a vLLM-Omni or Fish MLX voice model.".into(),
                fix: VoiceFix::OpenRecommended,
                fix_label: "Choose voice model",
            });
        }
        if resolved_model.is_empty() {
            blockers.push(VoiceBlocker {
                message: "No compatible native-tool duplex voice model is installed. Download a vLLM-Omni or Fish MLX voice model first.".into(),
                fix: VoiceFix::OpenRecommended,
                fix_label: "Find voice models",
            });
        }
        if voice_enabled {
            let engine_name = model_engine
                .map(engine_label)
                .unwrap_or_else(|| engine_label(&engine));
            if !has_runtime_for_model {
                blockers.push(VoiceBlocker {
                    message: format!(
                        "No {engine_name} runtime is installed for the selected voice model."
                    ),
                    fix: VoiceFix::OpenRuntimes,
                    fix_label: "Open Runtimes",
                });
            } else if !native_tools && realtime_ready {
                blockers.push(VoiceBlocker {
                    message: "The active voice runtime does not advertise native tool calling. Rebuild vLLM-Omni or Fish MLX in Runtimes.".into(),
                    fix: VoiceFix::OpenRuntimes,
                    fix_label: "Open Runtimes",
                });
            } else if !realtime_ready {
                blockers.push(VoiceBlocker {
                    message: "The realtime voice runtime is not ready yet. Check Runtimes and the voice model download.".into(),
                    fix: VoiceFix::OpenRuntimes,
                    fix_label: "Open Runtimes",
                });
            } else if !native_tools {
                blockers.push(VoiceBlocker {
                    message: "The voice runtime does not support native tool duplex models. Rebuild vLLM-Omni or Fish MLX in Runtimes.".into(),
                    fix: VoiceFix::OpenRuntimes,
                    fix_label: "Open Runtimes",
                });
            }
        }
        VoiceReadiness {
            ready: voice_enabled && blockers.is_empty(),
            blockers,
            resolved_model,
            engine,
            native_tools,
            realtime_ready,
            voice_enabled,
        }
    }

    pub(crate) fn current_voice_config(&self, cx: &App) -> LiveSessionConfig {
        let readiness = self.voice_readiness();
        let persona = self.fields.persona.read(cx).value().trim().to_owned();
        LiveSessionConfig {
            voice_model: readiness.resolved_model,
            persona,
            max_duration_ms: self.voice_config.max_duration_ms(),
        }
    }

    pub(crate) fn voice_is_near_bottom(&self) -> bool {
        let max = self.voice_scroll.max_offset().y;
        if max <= px(0.) {
            return true;
        }
        let offset = self.voice_scroll.offset().y;
        (max + offset) <= px(72.)
    }

    pub(crate) fn handle_voice_event(&mut self, ev: VoiceEvent) {
        let follow = self.voice_is_near_bottom();
        let mut scroll = false;
        match ev {
            VoiceEvent::Phase(phase) => {
                if self.voice.phase == VoicePhase::Ending
                    && matches!(phase, VoicePhase::Starting | VoicePhase::Live)
                {
                    return;
                }
                self.voice.phase = phase;
                if phase == VoicePhase::Live {
                    self.status.clear();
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
                self.voice.record_user_transcript(line);
                scroll = true;
            }
            VoiceEvent::UserPartial(partial) => {
                self.voice.record_user_partial(partial);
                scroll = true;
            }
            VoiceEvent::AssistantDone(text) => {
                self.voice_text.clear();
                if !text.is_empty() {
                    self.voice_text.push_str(&text);
                }
                self.voice.finish_assistant(text);
                scroll = true;
            }
            VoiceEvent::ResponseDone => {
                self.voice.finish_response();
            }
            VoiceEvent::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                self.voice.record_tool_call(call_id, name, arguments);
                scroll = true;
            }
            VoiceEvent::ToolResult {
                call_id,
                name,
                output,
                ok,
            } => {
                if !ok {
                    self.voice.status_line = format!("Tool failed: {name}");
                }
                self.voice.record_tool_result(call_id, name, output, ok);
                scroll = true;
            }
            VoiceEvent::Notice(msg) => {
                self.voice.notice = msg;
            }
            VoiceEvent::Status(status) => {
                self.voice.status_line = status;
            }
            VoiceEvent::BargeIn => {
                self.voice.status_line = "Listening…".into();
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
            VoiceEvent::DictationLevel {
                input,
                elapsed_ms,
                limit_ms,
                speaking,
            } => {
                self.dictation_level = input;
                self.dictation_elapsed_ms = elapsed_ms;
                self.dictation_limit_secs = (limit_ms / 1000).max(1);
                self.dictation_speaking = speaking;
                self.dictation_at_limit = elapsed_ms >= limit_ms;
                if self.status.starts_with("Opening microphone")
                    || self.status.starts_with("Recording")
                {
                    self.status.clear();
                }
            }
            VoiceEvent::DictationLimit => {
                self.dictation_at_limit = true;
                self.dictation_speaking = false;
            }
        }
        if self.voice.phase == VoicePhase::Live
            && !self.muted
            && !(self.voice.output_level > 0.01 && !self.voice.playback_muted)
            && self.voice.pending_tool_count() == 0
            && matches!(
                self.voice.status_line.as_str(),
                "" | "Listening" | "Hearing you…" | "Connecting…" | "Speaking…" | "Interrupted"
            )
        {
            self.voice.status_line = if self.voice.input_level > 0.015 {
                "Hearing you…".into()
            } else {
                "Listening".into()
            };
        }
        if scroll && follow {
            self.voice_scroll.scroll_to_bottom();
        }
    }

    fn start_voice_qualification(&mut self, cx: &mut Context<Self>) {
        if self.voice.phase != VoicePhase::Live {
            return;
        }
        if self.voice.metrics.capture_vad != "silero-v5" {
            self.voice.notice =
                "Beta qualification requires Silero voice activity detection. Wait for Silero VAD to become available (the energy fallback cannot qualify).".into();
            cx.notify();
            return;
        }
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
        qualification.noise_started_at = Some(Instant::now());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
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

    fn finish_save_qualification(
        &mut self,
        path: &std::path::Path,
        bytes: &[u8],
        passed: bool,
        failures: Vec<String>,
    ) {
        match std::fs::write(path, bytes) {
            Ok(()) => {
                self.voice.qualification.failures = failures.clone();
                self.voice.qualification.saved_path = Some(path.display().to_string());
                self.voice.qualification.phase = QualificationPhase::Idle;
                self.voice.qualification.noise_started_at = None;
                if passed {
                    self.voice.status_line = format!(
                        "Qualification report saved and beta gate passed · {}",
                        path.display()
                    );
                    self.voice.notice.clear();
                } else {
                    self.voice.notice = format!(
                        "Report saved to {}, but this trial did not satisfy the beta gate: {}",
                        path.display(),
                        failures.first().cloned().unwrap_or_else(|| "failed".into())
                    );
                }
            }
            Err(error) => {
                self.voice.notice = format!(
                    "Could not save qualification report to {} · {error}",
                    path.display()
                );
            }
        }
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
        let voice_model = if !self.voice.active_model.is_empty() {
            self.voice.active_model.clone()
        } else {
            self.voice_readiness().resolved_model
        };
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
            models: (voice_model, "none".into()),
            created_at: None,
        });
        let host_id = report
            .json["host_id"]
            .as_str()
            .unwrap_or("host")
            .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_', "-");
        let stamp = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%SZ");
        let name = format!("brazier-voice-{host_id}-{stamp}.json");
        let mut bytes = serde_json::to_vec_pretty(&report.json).unwrap_or_default();
        bytes.push(b'\n');
        let directory = std::env::home_dir()
            .map(|home| {
                let downloads = home.join("Downloads");
                if downloads.is_dir() { downloads } else { home }
            })
            .unwrap_or_else(brazier_protocol::desktop::default_data_dir);
        let picker = cx.prompt_for_new_path(&directory, Some(&name));
        let passed = report.passed;
        let failures = report.failures.clone();
        cx.spawn(async move |view, cx| {
            let selected = picker.await;
            let _ = view.update(cx, |v, cx| {
                match selected {
                    Ok(Ok(Some(path))) => {
                        v.finish_save_qualification(&path, &bytes, passed, failures);
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        v.voice.notice =
                            "Could not open the save dialog. Check desktop file permissions and try again.".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_voice_transcript(&mut self, cx: &mut Context<Self>) {
        if !self.voice.has_transcript() {
            return;
        }
        let markdown = self.voice.transcript_markdown();
        let stamp = chrono::Local::now().format("%Y-%m-%d-%H%M%S");
        let name = format!("brazier-voice-transcript-{stamp}.md");
        let directory = std::env::home_dir()
            .map(|home| {
                let downloads = home.join("Downloads");
                if downloads.is_dir() { downloads } else { home }
            })
            .unwrap_or_else(brazier_protocol::desktop::default_data_dir);
        let picker = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |view, cx| {
            let selected = picker.await;
            let _ = view.update(cx, |v, cx| {
                match selected {
                    Ok(Ok(Some(path))) => match std::fs::write(&path, markdown.as_bytes()) {
                        Ok(()) => {
                            v.voice.status_line =
                                format!("Transcript saved · {}", path.display());
                            v.voice.notice.clear();
                        }
                        Err(error) => {
                            v.voice.notice = format!(
                                "Could not save transcript to {} · {error}",
                                path.display()
                            );
                        }
                    },
                    Ok(Ok(None)) => {}
                    _ => {
                        v.voice.notice =
                            "Could not open the save dialog. Check desktop file permissions and try again.".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn voice_asr_availability(&self) -> AsrAvailability {
        AsrAvailability::from_capabilities(&self.panel)
    }

    fn voice_status_label(&self, readiness: &VoiceReadiness) -> &'static str {
        match self.voice.phase {
            VoicePhase::Starting => "Loading voice model…",
            VoicePhase::Ending => "Ending…",
            VoicePhase::Idle => {
                if self.voice.error.is_some() {
                    "Error"
                } else if !readiness.ready {
                    "Needs setup"
                } else {
                    "Ready"
                }
            }
            VoicePhase::Live => {
                if self.muted {
                    "Muted"
                } else if self.voice.pending_tool_count() > 0 {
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
        let readiness = self.voice_readiness();
        let status_label = self.voice_status_label(&readiness);
        let live = self.voice.phase == VoicePhase::Live;
        let starting = self.voice.phase == VoicePhase::Starting;

        body = body.child(self.voice_header_card(&readiness, status_label, cx));

        if self.voice.error.is_some() {
            body = body.child(self.voice_error_card(&readiness, cx));
        }
        if !self.voice.notice.is_empty() {
            body = body.child(crate::ember::notice_kind(
                self.voice.notice.clone(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        if !self.voice.status_line.is_empty() {
            body = body.child(caption(self.voice.status_line.clone(), cx));
        }

        if live || starting {
            body = body.child(self.voice_activity_card(cx));
        }
        if live || starting || self.voice.metrics.has_any() {
            body = body.child(self.voice_diagnostics_card(&readiness, cx));
        }
        if live {
            body = body.child(self.voice_qualification_card(cx));
        }

        if !live || self.voice.show_config {
            body = body.child(self.voice_config_card(&readiness, cx));
        }

        if self.voice_config.show_voice_transcripts
            && (self.voice.has_transcript() || !self.voice_text.is_empty())
        {
            body = body.child(self.voice_transcript_card(cx));
        }

        body
    }

    fn voice_error_card(&self, readiness: &VoiceReadiness, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(error) = &self.voice.error else {
            return div().id("voice-error-empty").into_any_element();
        };
        let can_retry = readiness.ready
            && !self.busy
            && self.voice.phase == VoicePhase::Idle
            && !self.voice_live;
        let copied = self.copy_feedback_is_copied("copy-voice-error");
        let details = if error.details.trim().is_empty()
            || error.details.trim() == error.message.trim()
        {
            None
        } else {
            Some(error.details.clone())
        };
        let card = crate::ember::card(cx, radius::GROUP)
            .id("voice-error")
            .role(Role::Alert)
            .p(px(space::MD))
            .flex()
            .flex_col()
            .gap(px(space::SM))
            .border_color(theme.danger.opacity(0.42))
            .bg(theme.danger.opacity(0.08))
            .child(
                row()
                    .items_start()
                    .gap_2()
                    .child(Icon::new(Glyph::CircleAlert).small().text_color(theme.danger))
                    .child(
                        column()
                            .gap(px(space::XS))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(type_scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(error.message.clone()),
                            )
                            .when_some(details.clone(), |column, details| {
                                column.child(
                                    div()
                                        .id("voice-error-details")
                                        .max_h(px(120.))
                                        .overflow_y_scroll()
                                        .child(selectable_code(
                                            "voice-error-details-text",
                                            &details,
                                            theme.muted_foreground,
                                        )),
                                )
                            }),
                    ),
            );
        let mut actions = row().gap(px(space::SM)).flex_wrap();
        if can_retry {
            actions = actions.child(
                control("voice-retry-error", "Retry", true, cx).on_click(cx.listener(
                    |v, _, _, cx| {
                        if v.busy || !v.voice_readiness().ready {
                            return;
                        }
                        let cfg = v.current_voice_config(cx);
                        v.voice.clear_error();
                        v.start(Job::Work(A::Voice(VoiceAction::Start(Box::new(cfg)))));
                        cx.notify();
                    },
                )),
            );
        }
        actions = actions.child(
            control("voice-dismiss-error", "Dismiss", false, cx).on_click(cx.listener(
                |v, _, _, cx| {
                    v.voice.clear_error();
                    cx.notify();
                },
            )),
        );
        if details.is_some() {
            actions = actions.child(crate::ember::copy_button(
                "voice-copy-error",
                "copy-voice-error",
                "Copy details",
                error.details.clone(),
                copied,
                cx,
            ));
        }
        let card = card.child(actions);
        #[cfg(test)]
        let card = {
            use gpui_kit::TestSupportExt as _;
            card.test_support()
        };
        card.into_any_element()
    }

    fn voice_header_card(
        &self,
        readiness: &VoiceReadiness,
        status_label: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let live = self.voice.phase == VoicePhase::Live;
        let starting = self.voice.phase == VoicePhase::Starting;
        let ending = self.voice.phase == VoicePhase::Ending;
        let active_model = if !self.voice.active_model.is_empty() && (live || starting) {
            self.voice.active_model.as_str()
        } else {
            readiness.resolved_model.as_str()
        };
        let lower_model = active_model.to_ascii_lowercase();
        let using_fish = lower_model.starts_with("fish-mlx:")
            || lower_model.starts_with("vllm-omni:fishaudio/")
            || lower_model.contains("realtime1")
            || lower_model.contains("fishaudio")
            || lower_model.contains("fish-audio")
            || lower_model.contains("s2-pro");
        let engine_name = if !self.voice.engine.is_empty() && (live || starting) {
            engine_label(&self.voice.engine)
        } else {
            engine_label(&readiness.engine)
        };
        let subtitle = if !readiness.voice_enabled {
            "Realtime voice is disabled. Enable it in Voice settings or Advanced."
        } else if live && self.voice.native_tools {
            "Full-duplex voice via a native-tool duplex model. Use headphones to avoid echo."
        } else if live {
            "Full-duplex realtime voice session. Use headphones to avoid echo."
        } else if starting {
            "Loading the voice model and opening the audio session…"
        } else if readiness.ready {
            "Talk with a native-tool duplex model in real time. Use headphones to avoid echo."
        } else {
            "Voice setup needs attention before a call can start."
        };

        let status_color = match self.voice.phase {
            VoicePhase::Live => theme.success,
            VoicePhase::Starting | VoicePhase::Ending => theme.warning,
            VoicePhase::Idle => {
                if self.voice.error.is_some() {
                    theme.danger
                } else if readiness.ready {
                    theme.muted_foreground
                } else {
                    theme.warning
                }
            }
        };
        let model_caption = if active_model.is_empty() {
            "No compatible model selected".to_owned()
        } else {
            format!(
                "{} · {} · Duplex",
                ember::model_name(active_model),
                engine_name,
            )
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
                                .flex_wrap()
                                .items_center()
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
                                })
                                .when(starting || ending, |r| r.child(crate::ember::spinner(cx)))
                                .child(status_pill(status_label, status_color, cx)),
                        )
                        .child(hint(subtitle, cx))
                        .when(live || starting, |column| {
                            column.child(caption(model_caption.clone(), cx))
                        }),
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
        } else if readiness.voice_enabled {
            let can_start = readiness.ready && !self.busy && !self.voice_live;
            let reason = if !readiness.ready {
                readiness
                    .blockers
                    .first()
                    .map(|blocker| blocker.message.clone())
                    .unwrap_or_else(|| "Complete Voice setup first".into())
            } else if self.busy {
                "Another operation is in progress".into()
            } else {
                "Start a realtime voice session".into()
            };
            let start_btn = control("voice-start", "Start Voice", can_start, cx)
                .disabled(!can_start)
                .tooltip(reason)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.busy || !v.voice_readiness().ready {
                        return;
                    }
                    let cfg = v.current_voice_config(cx);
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

        if !live && !starting && readiness.voice_enabled && !readiness.ready {
            let mut blockers = column().gap(px(space::SM)).w_full();
            for (index, blocker) in readiness.blockers.iter().enumerate() {
                blockers = blockers.child(
                    row()
                        .gap(px(space::SM))
                        .items_center()
                        .flex_wrap()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.))
                                .text_size(px(type_scale::CAPTION))
                                .text_color(theme.warning)
                                .child(blocker.message.clone()),
                        )
                        .child(task(
                            ("voice-fix", index),
                            blocker.fix_label,
                            blocker.action(),
                            cx,
                        )),
                );
            }
            header = header.child(
                crate::ember::card(cx, radius::GROUP)
                    .p(px(space::MD))
                    .border_color(theme.warning.opacity(0.35))
                    .bg(theme.warning.opacity(0.08))
                    .child(
                        column()
                            .gap(px(space::SM))
                            .child(
                                row()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Icon::new(Glyph::TriangleAlert)
                                            .small()
                                            .text_color(theme.warning),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(type_scale::LABEL))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Voice setup needs attention"),
                                    ),
                            )
                            .child(blockers)
                            .when(!readiness.ready, |column| {
                                column.child(
                                    row()
                                        .gap(px(space::SM))
                                        .flex_wrap()
                                        .child(task(
                                            "voice-open-settings",
                                            "Voice settings",
                                            A::Visit(Page::Preferences(settings::Section::Voice)),
                                            cx,
                                        ))
                                        .child(task(
                                            "voice-open-runtimes",
                                            "Runtimes",
                                            A::Visit(Page::Runtimes),
                                            cx,
                                        ))
                                        .child(task(
                                            "voice-open-recommended",
                                            "Recommended models",
                                            A::Visit(Page::Recommendations),
                                            cx,
                                        )),
                                )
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
        } else {
            format!(
                "{} · {} · {}",
                engine_label(&self.voice.engine),
                if self.voice.wire_protocol.is_empty() {
                    "duplex"
                } else {
                    self.voice.wire_protocol.as_str()
                },
                if self.voice.native_tools {
                    "Native tools"
                } else {
                    "No native tools"
                }
            )
        };
        let model_label = if self.voice.active_model.is_empty() {
            "Host default voice model".to_owned()
        } else {
            format!("Model: {}", ember::model_name(&self.voice.active_model))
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

        let capture = self.voice.metrics.capture_vad.clone();
        let mut capture_line = format!(
            "Speech detection: {} · {} windows · inference p95 {:.1} ms · queue lag p95 {:.1} ms",
            capture,
            self.voice.metrics.vad_processed_windows,
            self.voice.metrics.vad_window_p95_ms,
            self.voice.metrics.vad_queue_lag_p95_ms,
        );
        if capture != "silero-v5" {
            capture_line.push_str(" · Silero VAD required for qualification");
        }

        section_card(cx).child(
            column()
                .gap(px(space::MD))
                .child(
                    row()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(heading(if self.voice.phase == VoicePhase::Starting {
                            "Audio"
                        } else {
                            "Live Audio"
                        }))
                        .child(
                            column()
                                .items_end()
                                .gap(px(space::HAIR))
                                .child(caption(&model_label, cx))
                                .child(caption(&engine_label, cx)),
                        ),
                )
                .when(!self.voice.active_model.is_empty(), |card| {
                    card.child(
                        div().max_w_full().child(crate::ember::middle_ellipsis(
                            "voice-active-model-id",
                            self.voice.active_model.clone(),
                            cx,
                        )),
                    )
                })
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
                .child(caption(capture_line, cx)),
        )
    }

    fn voice_diagnostics_card(&self, readiness: &VoiceReadiness, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let metrics = &self.voice.metrics;
        let ms = |value: Option<f64>| {
            value
                .map(|value| format!("{value:.0} ms"))
                .unwrap_or_else(|| "—".into())
        };
        let engine = if !self.voice.engine.is_empty() {
            engine_label(&self.voice.engine).to_owned()
        } else {
            engine_label(&readiness.engine).to_owned()
        };
        let model = if !self.voice.active_model.is_empty() {
            self.voice.active_model.clone()
        } else {
            readiness.resolved_model.clone()
        };
        let truthy = |value: bool| if value { "yes" } else { "no" };
        let started = self
            .voice
            .started_at
            .map(crate::ember::format_datetime_secs)
            .unwrap_or_else(|| "—".into());
        let row_line = |label: &str, value: String| {
            row()
                .items_start()
                .gap(px(space::SM))
                .child(
                    div()
                        .w(px(112.))
                        .flex_shrink_0()
                        .text_size(px(type_scale::CAPTION))
                        .text_color(theme.muted_foreground)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_size(px(type_scale::CAPTION))
                        .text_color(theme.foreground)
                        .child(value),
                )
        };
        let transcript_line = if metrics.transcript_wait_ms.is_empty() {
            "No transcript timing samples yet".into()
        } else {
            format!(
                "last {} · avg {} · p95 {} ({} samples)",
                ms(metrics.transcript_last()),
                ms(metrics.transcript_avg()),
                ms(metrics.transcript_p95()),
                metrics.transcript_wait_ms.len()
            )
        };
        let interrupt_line = if metrics.interrupt_to_speech_stop_ms.is_empty() {
            "No interrupt timing samples yet".into()
        } else {
            format!(
                "last {} · avg {} · p95 {} ({} samples)",
                ms(metrics.interrupt_last()),
                ms(metrics.interrupt_avg()),
                ms(metrics.interrupt_p95()),
                metrics.interrupt_to_speech_stop_ms.len()
            )
        };
        let vad_line = format!(
            "{} · {} windows · inference last {:.1} ms / avg {:.1} ms / p95 {:.1} ms · RTF {} · queue lag last {:.1} ms / p95 {:.1} ms",
            metrics.capture_vad,
            metrics.vad_processed_windows,
            metrics.vad_last_inference_ms,
            metrics.vad_average_inference_ms,
            metrics.vad_window_p95_ms,
            metrics
                .vad_rtf()
                .map(|rtf| format!("{rtf:.3}x"))
                .unwrap_or_else(|| "—".into()),
            metrics.vad_current_queue_lag_ms,
            metrics.vad_queue_lag_p95_ms,
        );
        let capabilities_line = format!(
            "{} · model {} · native tools {} · realtime ready {}",
            engine,
            if model.is_empty() {
                "none".into()
            } else {
                ember::model_name(&model)
            },
            truthy(self.voice.native_tools || readiness.native_tools),
            truthy(readiness.realtime_ready)
        );
        section_card(cx).child(
            column()
                .gap(px(space::SM))
                .child(heading("Session diagnostics"))
                .child(row_line("Session started", started))
                .child(row_line("Phase", format!("{:?}", self.voice.phase)))
                .child(row_line("Engine", capabilities_line))
                .child(row_line("Transcript wait", transcript_line))
                .child(row_line("Interrupt", interrupt_line))
                .child(row_line("VAD", vad_line)),
        )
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
                let silero = self.voice.metrics.capture_vad == "silero-v5";
                let reason = if silero {
                    "Run the speech and noise test"
                } else {
                    "Qualification needs Silero VAD voice detection; the energy fallback cannot qualify"
                };
                row = row.child(
                    control("voice-qual-start", "Qualify voice", silero, cx)
                        .disabled(!silero)
                        .tooltip(reason)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.start_voice_qualification(cx);
                        })),
                );
                card = card.child(row).child(caption(
                    "Read the 20 fixed sentences, interrupt at least three answers, then keep the microphone open for a 5 minute noise window. The report is saved as JSON and evaluated against the beta gate.",
                    cx,
                ));
                if !silero {
                    card = card.child(caption(
                        format!(
                            "Silero VAD is required before qualification can start. Current speech detector: {}.",
                            self.voice.metrics.capture_vad
                        ),
                        cx,
                    ));
                }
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
                        control("voice-qual-save", "Save qualification report…", true, cx)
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

    fn voice_transcript_entry(&self, entry: &VoiceTranscriptEntry, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let timestamp = crate::ember::format_datetime_secs(entry.at_unix);
        match entry.kind {
            VoiceEntryKind::User => {
                let mut column = column()
                    .gap(px(space::XS))
                    .p(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(theme.group_box)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(Glyph::Mic).small().text_color(theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(type_scale::CAPTION))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child("You"),
                            )
                            .child(caption(timestamp, cx)),
                    );
                if !entry.text.trim().is_empty() {
                    column = column.child(markdown(("voice-user", entry.id), &entry.text));
                }
                column
            }
            VoiceEntryKind::Assistant => {
                let mut column = column()
                    .gap(px(space::XS))
                    .p(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(theme.group_box)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Icon::new(Glyph::Flame)
                                    .small()
                                    .text_color(theme.primary),
                            )
                            .child(
                                div()
                                    .text_size(px(type_scale::CAPTION))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child("Assistant"),
                            )
                            .child(caption(timestamp, cx))
                            .when(entry.streaming, |r| {
                                r.child(crate::ember::spinner(cx))
                                    .child(caption("Streaming…", cx))
                            }),
                    );
                if !entry.text.trim().is_empty() {
                    column = column.child(markdown(("voice-assistant", entry.id), &entry.text));
                }
                column
            }
            VoiceEntryKind::Tool => {
                let status_text = match entry.ok {
                    None => "Running…",
                    Some(true) => "Done",
                    Some(false) => "Failed",
                };
                let status_color = match entry.ok {
                    None => theme.primary,
                    Some(true) => theme.success,
                    Some(false) => theme.danger,
                };
                let mut column = column()
                    .gap(px(space::XS))
                    .p(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(theme.group_box)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        row()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                row()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .child(
                                        Icon::new(Glyph::Wrench)
                                            .small()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(type_scale::LABEL))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(format!("Tool · {}", entry.tool_name)),
                                    )
                                    .child(caption(timestamp, cx)),
                            )
                            .child(status_pill(status_text, status_color, cx)),
                    );
                if !entry.arguments.trim().is_empty() && entry.arguments.trim() != "{}" {
                    column = column.child(
                        div()
                            .id(("voice-tool-args-wrap", entry.id))
                            .max_h(px(100.))
                            .overflow_y_scrollbar()
                            .child(selectable_code(
                                ("voice-tool-args", entry.id),
                                entry.arguments.trim(),
                                theme.secondary_foreground,
                            )),
                    );
                }
                if let Some(output) = entry.output.as_deref() {
                    column = column.child(
                        div()
                            .id(("voice-tool-output-wrap", entry.id))
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .child(selectable_code(
                                ("voice-tool-output", entry.id),
                                output,
                                if entry.ok == Some(false) {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                },
                            )),
                    );
                }
                column
            }
        }
    }

    fn voice_transcript_card(&self, cx: &Context<Self>) -> Div {
        let live = self.voice.phase == VoicePhase::Live;
        let theme = cx.theme();
        let has_content = self.voice.has_transcript() || !self.voice_text.is_empty();
        let plain = self.voice.transcript_plain();
        let copied = self.copy_feedback_is_copied("copy-voice-transcript");
        let mut card = column()
            .gap(px(space::SM))
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(heading(if live { "Transcript" } else { "Last session" }))
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(
                                crate::ember::copy_button(
                                    "voice-copy-transcript",
                                    "copy-voice-transcript",
                                    "Copy transcript",
                                    plain.clone(),
                                    copied,
                                    cx,
                                )
                                .disabled(!has_content),
                            )
                            .child(
                                control("voice-save-transcript", "Save transcript…", false, cx)
                                    .icon(Glyph::Download)
                                    .disabled(!has_content)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.save_voice_transcript(cx);
                                    })),
                            ),
                    ),
            )
            .child(caption(
                "Live voice conversation · user speech, model speech, and native tool activity. Not saved to chat.",
                cx,
            ));
        let mut list = column().gap(px(space::SM)).w_full();
        let has_entries = !self.voice.entries.is_empty();
        if has_entries {
            for entry in &self.voice.entries {
                list = list.child(self.voice_transcript_entry(entry, cx));
            }
        } else if self.voice_text.trim().is_empty() && live {
            list = list.child(caption(
                "Go ahead and speak. User transcripts, model speech, and tool calls appear here.",
                cx,
            ));
        }
        if !self.voice.partial_transcript.trim().is_empty() {
            list = list.child(
                column()
                    .gap(px(space::XS))
                    .p(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(theme.group_box)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(Glyph::Mic).small().text_color(theme.muted_foreground))
                            .child(caption("You · live", cx))
                            .child(crate::ember::spinner(cx)),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::MESSAGE))
                            .line_height(relative(1.5))
                            .text_color(theme.secondary_foreground)
                            .child(self.voice.partial_transcript.clone()),
                    ),
            );
        }
        if !has_entries && self.voice_text.trim().is_empty() && !live {
            list = list.child(caption("No transcript was captured in the last session.", cx));
        }
        let scroll = div()
            .id("voice-transcript-scroll")
            .track_scroll(&self.voice_scroll)
            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            .max_h(px(380.))
            .overflow_y_scroll()
            .w_full()
            .child(list);
        #[cfg(test)]
        let scroll = {
            use gpui_kit::TestSupportExt as _;
            scroll.test_support()
        };
        card = card.child(scroll);
        if !self.voice_is_near_bottom() && has_content {
            card = card.child(
                row().justify_center().child(
                    control("voice-jump-latest", "Jump to latest", false, cx)
                        .icon(Glyph::ArrowDown)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.voice_scroll.scroll_to_bottom();
                            cx.notify();
                        })),
                ),
            );
        }
        section_card(cx).child(card)
    }

    fn voice_config_card(&self, readiness: &VoiceReadiness, cx: &Context<Self>) -> Div {
        let locked = self.voice.phase != VoicePhase::Idle || self.voice_live;
        let busy = self.busy;
        let mut config = column().gap(px(space::MD)).child(heading("Voice Setup"));
        if locked {
            config = config.child(caption(
                "Setup is locked while a call is starting or live. Changes apply the next time you start a voice session.",
                cx,
            ));
        }

        if readiness.voice_enabled {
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
                            .disabled(locked || busy)
                            .tooltip(if locked {
                                "Changes apply the next time you start a voice session".to_owned()
                            } else {
                                text(&rt["label"])
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                                    return;
                                }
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
                        "No vLLM-Omni (for Fish Realtime1-Mini) or Fish MLX runtime is installed yet.",
                        cx,
                    ))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                task(
                                    "voice-runtimes",
                                    "Open Runtimes…",
                                    A::Visit(Page::Runtimes),
                                    cx,
                                )
                                .disabled(locked || busy),
                            )
                            .child(
                                task(
                                    "voice-find-models",
                                    "Find voice models…",
                                    A::Visit(Page::Recommendations),
                                    cx,
                                )
                                .disabled(locked || busy),
                            ),
                    );
            }
        }

        let voice_models: Vec<&Value> = self
            .models
            .iter()
            .filter(|model| is_compatible_voice_model(model))
            .collect();
        let incompatible_voice_models = self
            .models
            .iter()
            .filter(|model| {
                let id = text(&model["id"]);
                (is_voice_model_id(&id)
                    || entries(&model["operations"])
                        .iter()
                        .any(|operation| operation == "realtime-voice"))
                    && !is_compatible_voice_model(model)
            })
            .count();
        config = config.child(crate::ember::field_label("Voice model", cx));
        if !voice_models.is_empty() {
            let mut model_row = row().gap(px(space::SM)).flex_wrap().child(
                choice_button(
                    "voice-model-default",
                    "Host default",
                    self.voice_model.is_empty(),
                    cx,
                )
                .disabled(locked || busy)
                .tooltip("Use the host default voice model when compatible")
                .on_click(cx.listener(|v, _, _, cx| {
                    if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                        return;
                    }
                    v.voice_model.clear();
                    cx.notify();
                })),
            );
            for (i, model) in voice_models.iter().enumerate() {
                let id = text(&model["id"]);
                let selected = self.voice_model == id;
                let pick = id.clone();
                model_row = model_row.child(
                    choice_button(("voice-model", i), model_name(&id), selected, cx)
                        .disabled(locked || busy)
                        .tooltip(id.clone())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                                return;
                            }
                            v.voice_model = pick.clone();
                            cx.notify();
                        })),
                );
            }
            config = config.child(model_row);
            if incompatible_voice_models > 0 {
                config = config.child(caption(
                    format!(
                        "{incompatible_voice_models} installed voice model(s) are not native-tool duplex models and are hidden."
                    ),
                    cx,
                ));
            }
        } else {
            config = config
                .child(hint("No compatible native-tool duplex voice models are installed on this host yet.", cx))
                .when(incompatible_voice_models > 0, |column| {
                    column.child(caption(
                        format!(
                            "{incompatible_voice_models} installed voice model(s) are not native-tool duplex models and are hidden."
                        ),
                        cx,
                    ))
                })
                .child(
                    task(
                        "voice-browse-models",
                        "Browse voice models…",
                        A::Visit(Page::Recommendations),
                        cx,
                    )
                    .disabled(locked || busy),
                );
        }

        let shown_model = if !self.voice_model.is_empty() {
            self.voice_model.clone()
        } else {
            readiness.resolved_model.clone()
        };
        if !shown_model.is_empty() {
            let model = self
                .models
                .iter()
                .find(|model| text(&model["id"]) == shown_model);
            let model_engine = model
                .and_then(voice_model_engine_for)
                .or_else(|| voice_model_engine(&shown_model));
            let caps = model.map(|model| &model["capabilities"]);
            let native_tools = caps
                .map(|caps| caps["tools"] == true)
                .unwrap_or(readiness.native_tools);
            let is_fish = shown_model.contains("realtime1")
                || shown_model.contains("fishaudio")
                || shown_model.contains("s2-pro");
            let mut badges = row().gap(px(space::SM)).flex_wrap().items_center();
            if let Some(engine) = model_engine {
                badges = badges.child(crate::ember::badge(
                    engine_label(engine),
                    crate::ember::Tone::Accent,
                    cx,
                ));
            }
            badges = badges.child(crate::ember::badge(
                if native_tools { "Native tools" } else { "No native tools" },
                if native_tools {
                    crate::ember::Tone::Success
                } else {
                    crate::ember::Tone::Warning
                },
                cx,
            ));
            badges = badges.child(crate::ember::badge(
                "Duplex",
                crate::ember::Tone::Info,
                cx,
            ));
            if is_fish {
                badges = badges.child(crate::ember::badge(
                    "Fish Audio",
                    crate::ember::Tone::Accent,
                    cx,
                ));
            }
            let effective_caps = if let Some(caps) = caps {
                let inputs = entries(&caps["input_modalities"])
                    .iter()
                    .filter_map(|mode| mode.as_str())
                    .collect::<Vec<_>>()
                    .join("+");
                let outputs = entries(&caps["output_modalities"])
                    .iter()
                    .filter_map(|mode| mode.as_str())
                    .collect::<Vec<_>>()
                    .join("+");
                format!(
                    "Audio {}{} · tools {} · streaming {}",
                    if inputs.is_empty() { "in".into() } else { inputs },
                    if outputs.is_empty() {
                        String::new()
                    } else {
                        format!(" → {outputs}")
                    },
                    if caps["tools"] == true { "yes" } else { "no" },
                    if caps["streaming"] == true { "yes" } else { "no" },
                )
            } else {
                format!(
                    "Native-tool duplex model · engine {}",
                    model_engine.map(engine_label).unwrap_or("voice")
                )
            };
            config = config.child(
                column().gap(px(space::XS)).child(badges).child(
                    div().max_w_full().child(crate::ember::middle_ellipsis(
                        "voice-selected-model-id",
                        shown_model.clone(),
                        cx,
                    )),
                ).child(caption(effective_caps, cx)),
            );
        }

        config = config.child(
            column()
                .gap(px(space::XS))
                .child(crate::ember::field_label("Persona / instructions", cx))
                .child(
                    crate::ember::text_area(&self.fields.persona, cx)
                        .disabled(locked || busy),
                ),
        );

        config = config.child(
            crate::ember::toggle("voice-show-transcripts")
                .label("Show voice transcripts")
                .checked(self.voice_config.show_voice_transcripts)
                .disabled(locked || busy)
                .on_change(cx.listener(|v, on, _, cx| {
                    if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                        return;
                    }
                    v.voice_config.show_voice_transcripts = *on;
                    v.remember();
                    cx.notify();
                })),
        );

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
                .disabled(locked || busy)
                .tooltip("Recreate the voice session after this long while live")
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                        return;
                    }
                    v.voice_config.voice_session_max_duration_ms = ms;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        config = config
            .child(crate::ember::field_label("Voice session renewal budget", cx))
            .child(duration_row);

        config = config.child(self.voice_dictation_setup_card(locked || busy, cx));

        let configured_voice = if !shown_model.is_empty() {
            shown_model
        } else {
            self.voice_model.clone()
        };
        config = config.child(
            row()
                .gap(px(space::SM))
                .flex_wrap()
                .when(!configured_voice.is_empty(), |row| {
                    row.child(
                        task(
                            "voice-model-profile",
                            "Configure voice model…",
                            A::Visit(Page::Profile(configured_voice)),
                            cx,
                        )
                        .disabled(locked || busy),
                    )
                })
                .child(
                    task(
                        "voice-settings",
                        "Voice & transcription settings…",
                        A::Visit(Page::Preferences(settings::Section::Voice)),
                        cx,
                    )
                    .disabled(locked || busy),
                )
                .child(
                    task("voice-runtimes-link", "Runtimes…", A::Visit(Page::Runtimes), cx)
                        .disabled(locked || busy),
                )
                .child(
                    task(
                        "voice-recommended-link",
                        "Recommended models…",
                        A::Visit(Page::Recommendations),
                        cx,
                    )
                    .disabled(locked || busy),
                ),
        );

        section_card(cx).child(config)
    }

    fn voice_dictation_setup_card(&self, disabled: bool, cx: &Context<Self>) -> Div {
        let availability = self.voice_asr_availability();
        let host = &self.panel["_voice_settings"];
        let whisper_current = text(&host["whisper_model"]);
        let streaming_current = text(&host["streaming_asr_model"]);
        let whisper_models: Vec<String> = self
            .models
            .iter()
            .filter(|model| is_whisper_model(model))
            .map(|model| text(&model["id"]))
            .collect();
        let streaming_models: Vec<String> = self
            .models
            .iter()
            .filter(|model| is_streaming_model(model))
            .map(|model| text(&model["id"]))
            .collect();
        let resolved = resolve_asr_engine(self.voice_config.asr_preference, availability);
        let mut card = column()
            .gap(px(space::SM))
            .pt(px(space::SM))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(crate::ember::field_label(
                "Dictation & WAV transcription (separate from live voice)",
                cx,
            ));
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
                .disabled(disabled || !usable)
                .tooltip(if usable {
                    preference.label().to_owned()
                } else {
                    "Not installed".to_owned()
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                        return;
                    }
                    v.voice_config.asr_preference = preference;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card.child(asr_row);
        if !availability.any() {
            card = card
                .child(hint(
                    "No transcription engine is installed. Install Whisper or Nemotron streaming from Recommended or Runtimes for dictation and WAV transcription.",
                    cx,
                ))
                .child(
                    row().gap(px(space::SM)).flex_wrap().child(
                        task(
                            "voice-asr-models",
                            "Find transcription models…",
                            A::Visit(Page::Recommendations),
                            cx,
                        )
                        .disabled(disabled),
                    ),
                );
        } else {
            let label = match resolved {
                Some("streaming-asr") => "Nemotron streaming",
                _ => "Whisper",
            };
            card = card.child(caption(format!("Dictation and WAV transcription are transcribed by {label}."), cx));
        }

        if self.voice_config.asr_preference != AsrPreference::StreamingAsr {
            card = card.child(crate::ember::field_label("Whisper model", cx));
            if whisper_models.is_empty() {
                card = card.child(caption(
                    if availability.batch {
                        "Whisper is available, but no Whisper model is installed. The host uses its default model."
                    } else {
                        "No Whisper model is installed yet."
                    },
                    cx,
                ));
            } else {
                let mut row = row().gap(px(space::SM)).flex_wrap().child(
                    choice_button(
                        "voice-whisper-auto",
                        "Automatic",
                        whisper_current.is_empty(),
                        cx,
                    )
                    .disabled(disabled)
                    .tooltip("Use the host's automatic Whisper model")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                            return;
                        }
                        v.start(Job::Work(A::Voice(VoiceAction::SetHostVoiceSetting {
                            key: "whisper_model".into(),
                            value: Value::Null,
                        })));
                        cx.notify();
                    })),
                );
                for (i, id) in whisper_models.into_iter().enumerate() {
                    let selected = whisper_current == id;
                    let choose = id.clone();
                    row = row.child(
                        choice_button(("voice-whisper-model", i), model_name(&id), selected, cx)
                            .disabled(disabled)
                            .tooltip(id)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                                    return;
                                }
                                v.start(Job::Work(A::Voice(VoiceAction::SetHostVoiceSetting {
                                    key: "whisper_model".into(),
                                    value: Value::String(choose.clone()),
                                })));
                                cx.notify();
                            })),
                    );
                }
                card = card.child(row);
            }
        }

        if self.voice_config.asr_preference != AsrPreference::WhisperCpp {
            card = card.child(crate::ember::field_label("Streaming ASR model", cx));
            if streaming_models.is_empty() {
                card = card.child(caption(
                    if availability.streaming {
                        "Streaming ASR is available, but no streaming model is installed. The host uses its default model."
                    } else {
                        "No streaming ASR model is installed yet."
                    },
                    cx,
                ));
            } else {
                let mut row = row().gap(px(space::SM)).flex_wrap().child(
                    choice_button(
                        "voice-streaming-auto",
                        "Automatic",
                        streaming_current.is_empty(),
                        cx,
                    )
                    .disabled(disabled)
                    .tooltip("Use the host's automatic streaming ASR model")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                            return;
                        }
                        v.start(Job::Work(A::Voice(VoiceAction::SetHostVoiceSetting {
                            key: "streaming_asr_model".into(),
                            value: Value::Null,
                        })));
                        cx.notify();
                    })),
                );
                for (i, id) in streaming_models.into_iter().enumerate() {
                    let selected = streaming_current == id;
                    let choose = id.clone();
                    row = row.child(
                        choice_button(
                            ("voice-streaming-model", i),
                            model_name(&id),
                            selected,
                            cx,
                        )
                        .disabled(disabled)
                        .tooltip(id)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.voice.phase != VoicePhase::Idle || v.voice_live || v.busy {
                                return;
                            }
                            v.start(Job::Work(A::Voice(VoiceAction::SetHostVoiceSetting {
                                key: "streaming_asr_model".into(),
                                value: Value::String(choose.clone()),
                            })));
                            cx.notify();
                        })),
                    );
                }
                card = card.child(row);
            }
        }
        card
    }

    /// Local voice and transcription preferences shown in Settings → Voice
    /// (stored in the GPUI local preference document, not on the host).
    pub(crate) fn voice_preferences_card(&self, cx: &Context<Self>) -> Div {
        let locked = self.voice.phase != VoicePhase::Idle || self.voice_live;
        let mut card = column()
            .gap(px(space::MD))
            .child(heading("Local voice & transcription"))
            .child(caption(
                "These preferences are stored on this computer. Live voice talks directly to vLLM-Omni or Fish MLX native-tool duplex models; transcription preferences apply to dictation and WAV transcription.",
                cx,
            ));
        if locked {
            card = card.child(caption(
                "Changes apply the next time you start a voice session while a call is active.",
                cx,
            ));
        }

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
                .disabled(locked || !usable)
                .tooltip(if usable {
                    preference.label().to_owned()
                } else {
                    "Not installed".to_owned()
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.voice.phase != VoicePhase::Idle || v.voice_live {
                        return;
                    }
                    v.voice_config.asr_preference = preference;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card
            .child(crate::ember::field_label("Dictation transcription engine", cx))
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
                .disabled(locked)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.voice.phase != VoicePhase::Idle || v.voice_live {
                        return;
                    }
                    v.voice_config.voice_session_max_duration_ms = ms;
                    v.remember();
                    cx.notify();
                })),
            );
        }
        card = card
            .child(crate::ember::field_label("Voice session renewal budget", cx))
            .child(duration_row)
            .child(
                crate::ember::toggle("settings-voice-transcripts")
                    .label("Show voice transcripts")
                    .checked(self.voice_config.show_voice_transcripts)
                    .disabled(locked)
                    .on_change(cx.listener(|v, on, _, cx| {
                        if v.voice.phase != VoicePhase::Idle || v.voice_live {
                            return;
                        }
                        v.voice_config.show_voice_transcripts = *on;
                        v.remember();
                        cx.notify();
                    })),
            );
        section_card(cx).child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        friendly_dictation_error, friendly_voice_error, is_compatible_voice_model,
        VoiceEntryKind, VoiceState,
    };
    use serde_json::json;

    #[test]
    fn native_tool_results_surface_success_and_failure() {
        let mut state = VoiceState::default();
        state.record_tool_call("call-1".into(), "shell".into(), "{}".into());
        assert_eq!(state.tool_activity[0].ok, None);
        state.record_tool_result("call-1".into(), "shell".into(), "exit 1".into(), false);
        assert_eq!(state.tool_activity[0].ok, Some(false));
        assert_eq!(state.tool_activity[0].output.as_deref(), Some("exit 1"));
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].ok, Some(false));
        state.record_tool_result("orphan".into(), "read".into(), "boom".into(), false);
        assert_eq!(state.tool_activity.len(), 2);
        assert_eq!(state.tool_activity[1].name, "read");
        assert_eq!(state.entries.len(), 2);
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
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].kind, VoiceEntryKind::User);
    }

    #[test]
    fn transcript_accumulates_ordered_events_and_formats_copy_and_markdown() {
        let mut state = VoiceState::default();
        state.record_user_partial("hel".into());
        assert_eq!(state.partial_transcript, "hel");
        state.record_user_transcript("hello".into());
        state.record_model_delta("Hi ");
        state.record_model_delta("there");
        assert_eq!(state.entries.len(), 2);
        assert_eq!(state.entries[1].kind, VoiceEntryKind::Assistant);
        assert!(state.entries[1].streaming);
        assert_eq!(state.entries[1].text, "Hi there");
        state.finish_assistant("Hi there!".into());
        assert_eq!(state.entries[1].text, "Hi there!");
        assert!(!state.entries[1].streaming);
        state.record_tool_call("c1".into(), "calculator".into(), "{\"x\":2}".into());
        state.record_tool_result("c1".into(), "calculator".into(), "4".into(), true);
        assert_eq!(state.entries.len(), 3);
        let plain = state.transcript_plain();
        assert!(plain.contains("You ["));
        assert!(plain.contains("Assistant ["));
        assert!(plain.contains("Tool calculator"));
        assert!(plain.contains("Result: 4"));
        let markdown = state.transcript_markdown();
        assert!(markdown.starts_with("# Brazier voice transcript"));
        assert!(markdown.contains("### Tool `calculator`"));
    }

    #[test]
    fn friendly_errors_explain_microphone_permission_and_wav_problems() {
        assert!(friendly_voice_error("No microphone available").contains("No microphone"));
        assert!(
            friendly_voice_error("Failed to build input stream: Permission denied")
                .contains("Microphone access is blocked")
        );
        assert!(
            friendly_dictation_error("Expected WAV audio").contains("WAV")
        );
        assert!(
            friendly_dictation_error("No speech detected").contains("No speech")
        );
    }

    #[test]
    fn voice_model_compatibility_requires_native_tool_duplex_audio() {
        let good = json!({
            "id": "vllm-omni:fishaudio/realtime1-mini-thinker",
            "engine": "vllm-omni",
            "operations": ["realtime-voice"],
            "capabilities": {
                "tools": true,
                "input_modalities": ["audio"],
                "output_modalities": ["audio", "text"],
                "streaming": true
            }
        });
        assert!(is_compatible_voice_model(&good));
        let mut no_tools = good.clone();
        no_tools["capabilities"]["tools"] = json!(false);
        assert!(!is_compatible_voice_model(&no_tools));
        let mut text_only = good.clone();
        text_only["capabilities"]["input_modalities"] = json!(["text"]);
        assert!(!is_compatible_voice_model(&text_only));
        let whisper = json!({
            "id": "whisper:ggml-base.bin",
            "engine": "whisper.cpp",
            "operations": ["transcription"],
            "capabilities": {"tools": false}
        });
        assert!(!is_compatible_voice_model(&whisper));
    }
}
