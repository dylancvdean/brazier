use super::*;
use crate::daemon::checked;
use crate::panels::entries;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use reqwest::Method;
use serde_json::json;

#[derive(Clone)]
pub struct ToolTrace {
    pub call_id: String,
    pub name: String,
    pub args: String,
    pub result: String,
    pub is_error: bool,
    pub media: Vec<Value>,
}

#[derive(Clone)]
#[allow(dead_code)]
pub enum TurnSegment {
    Text {
        message_id: String,
        text: String,
    },
    /// What this model call thought before the prose and tool calls after it.
    Reasoning {
        message_id: String,
        text: String,
        ms: Option<u64>,
    },
    Tool {
        index: usize,
    },
    Media {
        message_id: String,
        part: Value,
    },
}

pub struct TurnTrace {
    pub reasoning_ms: Option<u64>,
    pub reasoning: String,
    pub tools: Vec<ToolTrace>,
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kb = bytes as f64 / 1024.;
    if kb < 1024. {
        return format!("{kb:.1} KB");
    }
    let mb = kb / 1024.;
    if mb < 1024. {
        return format!("{mb:.1} MB");
    }
    format!("{:.1} GB", mb / 1024.)
}

pub(crate) fn looks_like_error(result: &str) -> bool {
    let lower = result.trim_start().to_ascii_lowercase();
    [
        "error:",
        "error ",
        "error\n",
        "failed:",
        "failed ",
        "failed\n",
        "failure:",
        "exception:",
        "tool error",
        "cancelled:",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

pub(crate) fn merge_reasoning(existing: &mut String, incoming: &str) {
    let incoming = incoming.trim();
    if incoming.is_empty() {
        return;
    }
    let current = existing.trim();
    if current.is_empty() {
        *existing = incoming.to_owned();
        return;
    }
    if current == incoming {
        return;
    }
    if let Some(rest) = incoming.strip_prefix(current) {
        if !rest.trim().is_empty() {
            existing.push_str(rest);
        }
        return;
    }
    if existing.starts_with(incoming) || existing.contains(incoming) {
        return;
    }
    existing.push('\n');
    existing.push_str(incoming);
}

fn media_part(part: &Value) -> bool {
    part["brazier_blob"].is_object()
        || part["type"] == "image_url"
        || part["type"] == "private_attachment"
}

fn media_call_id(part: &Value) -> Option<&str> {
    part["brazier_blob"]["call_id"]
        .as_str()
        .or_else(|| part["call_id"].as_str())
        .filter(|id| !id.is_empty())
}

fn push_text_segment(row: &mut DisplayRow, message_id: &str, content: &str) {
    let mut content = content.trim();
    // Some saved turns end with a message that repeats everything the turn said
    // between its tool calls. Show only what it adds.
    let spoken = row
        .segments
        .iter()
        .filter(|segment| matches!(segment, TurnSegment::Text { .. }))
        .count();
    if spoken > 1
        && let Some(rest) = content.strip_prefix(row.answer.as_str())
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        content = rest.trim();
    }
    if content.is_empty() {
        return;
    }
    if !row.answer.is_empty() {
        row.answer.push_str("\n\n");
    }
    row.answer.push_str(content);
    row.segments.push(TurnSegment::Text {
        message_id: message_id.to_owned(),
        text: content.to_owned(),
    });
}

/// Text the host adds to the model's context under the user role, because only
/// user messages can carry images. The person never wrote it.
const HOST_NOTE_PREFIX: &str = "[Automatic note from Brazier, not written by the user]";

/// Openings of the same notes as saved before they carried the prefix.
const UNMARKED_HOST_NOTES: [&str; 3] = [
    "The requested media was generated successfully and has already been displayed to the user.",
    "The requested document pages were rendered as images and are included below.",
    "The requested PDF was fetched and stored. Its contents are not included here",
];

fn is_host_note(message: &Value) -> bool {
    message["role"] == "user"
        && message["content"][0]["text"].as_str().is_some_and(|text| {
            text.starts_with(HOST_NOTE_PREFIX)
                || UNMARKED_HOST_NOTES
                    .iter()
                    .any(|note| text.starts_with(note))
        })
}

fn blob_hash(part: &Value) -> Option<&str> {
    part["brazier_blob"]["sha256"].as_str()
}

fn attach_media_part(row: &mut DisplayRow, message_id: &str, part: &Value, call_id: Option<&str>) {
    if let Some(call_id) = call_id
        && let Some(index) = row
            .trace
            .tools
            .iter()
            .rposition(|tool| !tool.call_id.is_empty() && tool.call_id == call_id)
    {
        row.trace.tools[index].media.push(part.clone());
        return;
    }
    row.segments.push(TurnSegment::Media {
        message_id: message_id.to_owned(),
        part: part.clone(),
    });
}

pub(crate) fn residency_color(residency: &Value, cx: &App) -> Hsla {
    match residency["placement"].as_str() {
        Some("gpu") => cx.theme().success,
        Some("cpu_offload") => cx.theme().warning,
        Some("ssd_streaming") => cx.theme().danger,
        _ => cx.theme().muted_foreground,
    }
}

fn residency_detail(residency: &Value, loaded: bool) -> String {
    let parts: Vec<String> = [
        ("gpu_bytes", "GPU"),
        ("cpu_bytes", "RAM"),
        ("ssd_bytes", "SSD"),
    ]
    .into_iter()
    .filter_map(|(field, label)| {
        residency[field]
            .as_u64()
            .map(|bytes| format!("{:.1} GB {label}", bytes as f64 / 1_000_000_000.))
    })
    .collect();
    if parts.is_empty() {
        if loaded {
            "Loaded in memory".into()
        } else {
            "No model currently loaded".into()
        }
    } else {
        parts.join(" · ")
    }
}

impl TurnTrace {
    pub fn is_empty(&self) -> bool {
        self.reasoning.is_empty() && self.tools.is_empty()
    }

    pub fn summary(&self) -> String {
        tool_summary(self.tools.len())
    }
}

pub fn tool_summary(count: usize) -> String {
    if count == 1 {
        "1 tool call".into()
    } else {
        format!("{count} tool calls")
    }
}

pub(crate) fn thought_label(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "Thoughts".into();
    };
    let seconds = ms / 1000;
    match seconds {
        0 => "Thought for less than a second".into(),
        1 => "Thought for 1 second".into(),
        2..60 => format!("Thought for {seconds} seconds"),
        _ => {
            let minutes = seconds / 60;
            let rest = seconds % 60;
            let mut label = format!(
                "Thought for {minutes} minute{}",
                if minutes == 1 { "" } else { "s" }
            );
            if rest > 0 {
                label.push_str(&format!(
                    " {rest} second{}",
                    if rest == 1 { "" } else { "s" }
                ));
            }
            label
        }
    }
}

#[cfg(test)]
pub fn structured_display(path: Vec<Value>) -> Vec<(Value, TurnTrace)> {
    let mut rows: Vec<(Value, TurnTrace)> = Vec::new();
    for message in path {
        if message["role"] == "tool"
            && let Some((parent, trace)) = rows.last_mut()
            && let Some(calls) = parent["tool_calls"].as_array()
            && let Some(pos) = calls
                .iter()
                .position(|c| c["id"] == message["tool_call_id"])
            && let Some(tool) = trace.tools.get_mut(pos)
        {
            tool.result = text(&message["content"]);
            tool.is_error |= message["is_error"] == true || looks_like_error(&tool.result);
            continue;
        }
        let reasoning = message["metadata"]["reasoning_content"]
            .as_str()
            .or_else(|| message["reasoning"].as_str())
            .unwrap_or_default()
            .to_owned();
        let mut tools = Vec::new();
        if let Some(calls) = message["tool_calls"].as_array() {
            for call in calls {
                tools.push(ToolTrace {
                    call_id: text(&call["id"]),
                    name: text(&call["function"]["name"]),
                    args: text(&call["function"]["arguments"]),
                    result: String::new(),
                    is_error: call["function"]["is_error"] == true || call["is_error"] == true,
                    media: Vec::new(),
                });
            }
        }
        rows.push((
            message,
            TurnTrace {
                reasoning,
                tools,
                reasoning_ms: None,
            },
        ));
    }
    rows
}

/// Keep the displayed branch across token updates, keystrokes and scrolling.
/// Mutating the underlying messages drops the cached rows, including any
/// private text or media. Only one branch is retained at a time.
#[derive(Default)]
pub(crate) struct ChatHistory {
    messages: Vec<Value>,
    displayed: std::cell::RefCell<Option<std::rc::Rc<DisplayedBranch>>>,
}

pub(crate) struct DisplayedBranch {
    leaf: Option<String>,
    pub rows: Vec<DisplayRow>,
    pub alternatives: std::collections::HashMap<String, BranchControls>,
}

impl DisplayedBranch {
    pub fn row_index(&self, id: &str) -> Option<usize> {
        self.rows.iter().position(|row| {
            row.message["id"] == id
                || row.branch_id == id
                || row.segments.iter().any(|segment| match segment {
                    TurnSegment::Text { message_id, .. }
                    | TurnSegment::Reasoning { message_id, .. }
                    | TurnSegment::Media { message_id, .. } => message_id == id,
                    TurnSegment::Tool { .. } => false,
                })
        })
    }
}

pub(crate) struct BranchControls {
    pub position: usize,
    pub count: usize,
    pub previous: Option<String>,
    pub next: Option<String>,
}

impl std::ops::Deref for ChatHistory {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        &self.messages
    }
}

impl ChatHistory {
    pub fn edit(&mut self) -> &mut Vec<Value> {
        self.displayed.get_mut().take();
        &mut self.messages
    }

    pub fn displayed(&self, leaf: Option<&str>) -> std::rc::Rc<DisplayedBranch> {
        if let Some(branch) = self.displayed.borrow().as_ref()
            && branch.leaf.as_deref() == leaf
        {
            return branch.clone();
        }

        // Index siblings once, including branches outside the selected path.
        let mut siblings = std::collections::HashMap::new();
        for message in &self.messages {
            if message["status"] != "superseded"
                && let Some(id) = message["id"].as_str()
            {
                let key = (message["parent_id"].as_str(), message["role"].as_str());
                siblings.entry(key).or_insert_with(Vec::new).push(id);
            }
        }
        let mut alternatives = std::collections::HashMap::new();
        for ids in siblings.values().filter(|ids| ids.len() > 1) {
            for (index, id) in ids.iter().enumerate() {
                alternatives.insert(
                    (*id).to_owned(),
                    BranchControls {
                        position: index + 1,
                        count: ids.len(),
                        previous: index.checked_sub(1).map(|i| ids[i].to_owned()),
                        next: ids.get(index + 1).map(|id| (*id).to_owned()),
                    },
                );
            }
        }

        let branch = std::rc::Rc::new(DisplayedBranch {
            leaf: leaf.map(str::to_owned),
            rows: display_rows(session::branch(&self.messages, leaf)),
            alternatives,
        });
        self.displayed.replace(Some(branch.clone()));
        branch
    }
}

pub struct DisplayRow {
    pub message: Value,
    pub trace: TurnTrace,
    pub answer: String,
    pub branch_id: String,
    pub has_array_content: bool,
    pub segments: Vec<TurnSegment>,
    pub status: Option<String>,
    pub model: String,
}

/// Group a branch into display turns while preserving the arrival order of
/// prose, reasoning, tool calls and media inside each assistant turn.
pub fn display_rows(path: Vec<Value>) -> Vec<DisplayRow> {
    use crate::session::{is_computer_screenshot, message_text};

    let mut rows: Vec<DisplayRow> = Vec::new();
    let mut assistant: Option<DisplayRow> = None;

    let flush = |assistant: &mut Option<DisplayRow>, rows: &mut Vec<DisplayRow>| {
        if let Some(mut row) = assistant.take() {
            if let Some(status) = row.status.clone() {
                row.message["status"] = Value::String(status);
            }
            if !row.model.is_empty() {
                row.message["model"] = Value::String(row.model.clone());
            }
            if !row.answer.trim().is_empty()
                || !row.trace.is_empty()
                || row.has_array_content
                || !row.segments.is_empty()
            {
                rows.push(row);
            }
        }
    };

    let new_assistant = |message: Value| -> DisplayRow {
        let branch_id = text(&message["id"]);
        let model = text(&message["model"]);
        let status = message["status"]
            .as_str()
            .filter(|status| !status.is_empty())
            .map(str::to_owned);
        let has_array_content = message["content"].is_array();
        DisplayRow {
            message,
            trace: TurnTrace {
                reasoning: String::new(),
                reasoning_ms: None,
                tools: Vec::new(),
            },
            answer: String::new(),
            branch_id,
            has_array_content,
            segments: Vec::new(),
            status,
            model,
        }
    };

    // Media the assistant shows itself; a host note may carry the same blob.
    let shown: std::collections::HashSet<String> = path
        .iter()
        .filter(|message| message["role"] == "assistant")
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter_map(blob_hash)
        .map(str::to_owned)
        .collect();

    for message in path {
        if is_computer_screenshot(&message) {
            continue;
        }
        if is_host_note(&message) {
            // Keep the turn going and show only the media nothing else shows.
            let message_id = text(&message["id"]);
            for part in message["content"].as_array().into_iter().flatten() {
                if media_part(part)
                    && let Some(row) = assistant.as_mut()
                    && !blob_hash(part).is_some_and(|hash| shown.contains(hash))
                {
                    attach_media_part(row, &message_id, part, media_call_id(part));
                }
            }
            continue;
        }
        match message["role"].as_str().unwrap_or_default() {
            "user" => {
                flush(&mut assistant, &mut rows);
                let answer = message_text(&message["content"]);
                let branch_id = text(&message["id"]);
                let has_array_content = message["content"].is_array();
                let status = message["status"]
                    .as_str()
                    .filter(|status| !status.is_empty())
                    .map(str::to_owned);
                let model = text(&message["model"]);
                rows.push(DisplayRow {
                    message,
                    trace: TurnTrace {
                        reasoning: String::new(),
                        reasoning_ms: None,
                        tools: Vec::new(),
                    },
                    answer,
                    branch_id,
                    has_array_content,
                    segments: Vec::new(),
                    status,
                    model,
                });
            }
            "assistant" => {
                let message_id = text(&message["id"]);
                if assistant.is_none() {
                    assistant = Some(new_assistant(message.clone()));
                }
                let row = assistant.as_mut().expect("assistant row");
                if !message_id.is_empty() {
                    row.branch_id = message_id.clone();
                }
                row.has_array_content |= message["content"].is_array();
                if row.model.is_empty() {
                    let model = text(&message["model"]);
                    if !model.is_empty() {
                        row.model = model;
                    }
                }
                if let Some(status) = message["status"]
                    .as_str()
                    .filter(|status| !status.is_empty())
                {
                    row.status = Some(status.to_owned());
                }
                let reasoning = message["metadata"]["reasoning_content"]
                    .as_str()
                    .or_else(|| message["reasoning"].as_str())
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if !reasoning.is_empty() {
                    let ms = message["metadata"]["reasoning_ms"].as_u64();
                    if let Some(ms) = ms {
                        row.trace.reasoning_ms =
                            Some(row.trace.reasoning_ms.unwrap_or(0).saturating_add(ms));
                    }
                    let before = row.trace.reasoning.len();
                    merge_reasoning(&mut row.trace.reasoning, &reasoning);
                    // A model that sends its reasoning so far with each call
                    // shows only what this call adds. One that thinks the
                    // same thing again before another call still shows it
                    // there; only the copy-all text keeps it once.
                    let added = row.trace.reasoning[before..].trim();
                    let text = if added.is_empty() { &reasoning } else { added };
                    row.segments.push(TurnSegment::Reasoning {
                        message_id: message_id.clone(),
                        text: text.to_owned(),
                        ms,
                    });
                }
                let content = &message["content"];
                if let Some(parts) = content.as_array() {
                    for part in parts {
                        if let Some(text_part) = part["text"].as_str() {
                            push_text_segment(row, &message_id, text_part);
                        } else if media_part(part) {
                            let call_id = media_call_id(part);
                            attach_media_part(row, &message_id, part, call_id);
                        }
                    }
                } else if let Some(text_content) = content.as_str() {
                    push_text_segment(row, &message_id, text_content);
                }
                if let Some(calls) = message["tool_calls"].as_array() {
                    for call in calls {
                        let mut media = Vec::new();
                        if let Some(items) = call["media"].as_array() {
                            media.extend(items.iter().cloned());
                        }
                        if let Some(items) = call["function"]["media"].as_array() {
                            media.extend(items.iter().cloned());
                        }
                        let index = row.trace.tools.len();
                        row.trace.tools.push(ToolTrace {
                            call_id: text(&call["id"]),
                            name: text(&call["function"]["name"]),
                            args: text(&call["function"]["arguments"]),
                            result: String::new(),
                            is_error: call["function"]["is_error"] == true
                                || call["is_error"] == true,
                            media,
                        });
                        row.segments.push(TurnSegment::Tool { index });
                    }
                }
            }
            "tool" => {
                let call_id = message["tool_call_id"].as_str();
                let result = message_text(&message["content"]);
                let is_error = message["is_error"] == true
                    || message["isError"] == true
                    || message["metadata"]["is_error"] == true
                    || message["status"] == "failed"
                    || looks_like_error(&result);
                if let Some(row) = assistant.as_mut() {
                    let position = call_id
                        .and_then(|id| row.trace.tools.iter().rposition(|tool| tool.call_id == id))
                        .or_else(|| {
                            (!row.trace.tools.is_empty()).then_some(row.trace.tools.len() - 1)
                        });
                    if let Some(position) = position {
                        let tool = &mut row.trace.tools[position];
                        tool.result = result;
                        tool.is_error |= is_error;
                        if let Some(parts) = message["content"].as_array() {
                            for part in parts {
                                if media_part(part) {
                                    tool.media.push(part.clone());
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush(&mut assistant, &mut rows);
    rows
}

pub struct SlashCommand {
    pub name: &'static str,
    pub description: &'static str,
}

pub const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "/new",
        description: "Start a new conversation",
    },
    SlashCommand {
        name: "/incognito",
        description: "Start a new incognito chat",
    },
    SlashCommand {
        name: "/model",
        description: "Choose a chat model",
    },
    SlashCommand {
        name: "/settings",
        description: "Open chat inference settings",
    },
    SlashCommand {
        name: "/unload",
        description: "Unload the currently resident model",
    },
    SlashCommand {
        name: "/export",
        description: "Export current conversation to Downloads",
    },
    SlashCommand {
        name: "/dream",
        description: "Run memory dreaming now",
    },
    SlashCommand {
        name: "/welcome",
        description: "Open setup walkthrough",
    },
];

pub fn matching_slash_commands(draft: &str) -> Vec<&'static SlashCommand> {
    let Some((_, word)) = trailing_command(draft) else {
        return Vec::new();
    };
    let q = word.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|cmd| cmd.name.starts_with(&q))
        .collect()
}

fn trailing_command(draft: &str) -> Option<(usize, &str)> {
    let index = draft.rfind(char::is_whitespace).map_or(0, |index| {
        index + draft[index..].chars().next().unwrap().len_utf8()
    });
    let word = &draft[index..];
    let query = word.strip_prefix('/').unwrap_or(word);
    (!word.is_empty()
        && query
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then_some((index, word))
}

fn complete_slash_command(draft: &str, name: &str) -> Option<String> {
    let (index, _) = trailing_command(draft)?;
    Some(format!("{}{name} ", &draft[..index]))
}

fn residency_bars(residency: &Value, cx: &App) -> Option<Div> {
    let gpu = residency["gpu_bytes"].as_u64().unwrap_or_default();
    let cpu = residency["cpu_bytes"].as_u64().unwrap_or_default();
    let ssd = residency["ssd_bytes"].as_u64().unwrap_or_default();
    let gpu_kv = residency["gpu_kv_bytes"].as_u64().unwrap_or_default();
    let cpu_kv = residency["cpu_kv_bytes"].as_u64().unwrap_or_default();
    if gpu == 0 && cpu == 0 && ssd == 0 && gpu_kv == 0 && cpu_kv == 0 {
        return None;
    }
    let kv = gpu_kv.saturating_add(cpu_kv);
    let weights = gpu
        .saturating_sub(gpu_kv)
        .saturating_add(cpu.saturating_sub(cpu_kv))
        .saturating_add(ssd);
    let total = weights.saturating_add(kv);
    if total == 0 {
        return None;
    }
    let weights_ratio = weights as f32 / total as f32;
    let kv_ratio = kv as f32 / total as f32;
    let mut bars = column().gap(px(4.)).child(
        row()
            .id("residency-bars")
            .w_full()
            .h(px(6.))
            .rounded_full()
            .overflow_hidden()
            .bg(cx.theme().muted)
            .when(weights > 0, |r| {
                r.child(
                    div()
                        .h_full()
                        .w(relative(weights_ratio.max(0.01)))
                        .bg(if ssd > 0 {
                            cx.theme().warning
                        } else {
                            cx.theme().primary
                        }),
                )
            })
            .when(kv > 0, |r| {
                r.child(
                    div()
                        .h_full()
                        .w(relative(kv_ratio.max(0.01)))
                        .bg(cx.theme().info),
                )
            }),
    );
    let mut labels = Vec::new();
    if weights > 0 {
        labels.push(format!("Weights {}", format_bytes(weights)));
    }
    if kv > 0 {
        labels.push(format!("KV cache {}", format_bytes(kv)));
    }
    if !labels.is_empty() {
        bars = bars.child(caption(labels.join(" · "), cx));
    }
    let mut extras = Vec::new();
    if let Some(cap) = residency["gpu_capacity_bytes"].as_u64().filter(|&c| c > 0)
        && gpu > 0
    {
        let pct = ((gpu as f64 / cap as f64) * 100.0).round() as u64;
        extras.push(format!(
            "VRAM {} / {} ({pct}%)",
            format_bytes(gpu),
            format_bytes(cap)
        ));
    }
    if let Some(tokens) = residency["aggregate_context_tokens"]
        .as_u64()
        .filter(|&t| t > 0)
    {
        extras.push(format!("Context {} tok", format_count(tokens)));
    }
    if let Some(slots) = residency["parallel_slots"].as_u64().filter(|&s| s > 1) {
        extras.push(format!("{slots} slots"));
    }
    if !extras.is_empty() {
        bars = bars.child(caption(extras.join(" · "), cx));
    }
    Some(bars)
}

impl Desktop {
    pub(crate) fn render_reasoning_card(
        &self,
        reasoning: &str,
        scope: &str,
        ms: Option<u64>,
        thinking: bool,
        cx: &Context<Self>,
    ) -> Div {
        let key = format!("reasoning-open-{scope}");
        let open = self.details.contains(&key);
        let label = if thinking {
            "Thinking…".to_owned()
        } else {
            thought_label(ms)
        };
        let toggle = crate::ember::button(format!("reasoning-toggle-{scope}"))
            .ghost()
            .cursor_pointer()
            .px_0()
            .h(px(24.))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(label)
            .child(
                Icon::new(if open {
                    Glyph::ChevronDown
                } else {
                    Glyph::ChevronRight
                })
                .small(),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                if !view.details.remove(&key) {
                    view.details.insert(key.clone());
                }
                cx.notify();
            }));
        let mut header = row().gap_2().child(toggle);
        if open {
            let copy_key = format!("copy-reasoning-{scope}");
            header = header.child(crate::ember::copy_button(
                format!("copy-reasoning-button-{scope}"),
                copy_key.clone(),
                "Copy reasoning",
                reasoning.to_owned(),
                self.copy_feedback_is_copied(&copy_key),
                cx,
            ));
        }
        column().gap_1().child(header).when(open, |body| {
            body.child(
                div()
                    .pl_3()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .text_color(cx.theme().muted_foreground)
                    .child(crate::domains::chat::rich_text::markdown(
                        format!("reasoning-{scope}"),
                        reasoning,
                    )),
            )
        })
    }

    pub(crate) fn render_tool_card(
        &self,
        tool: &ToolTrace,
        scope: &str,
        index: usize,
        cx: &Context<Self>,
    ) -> Div {
        let tint = if tool.is_error {
            cx.theme().danger
        } else {
            cx.theme().primary
        };
        let collapsed_key = format!("tool-collapsed-{scope}-{index}");
        let collapsed = self.details.contains(&collapsed_key);
        let args_key = format!("copy-tool-args-{scope}-{index}");
        let result_key = format!("copy-tool-result-{scope}-{index}");
        let mut tool_card = card(cx, 9.)
            .when(tool.is_error, |c| {
                c.border_color(cx.theme().danger.opacity(0.4))
            })
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(Icon::new(Glyph::Wrench).small().text_color(tint))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tool.name.clone()),
                    )
                    .when(tool.is_error, |r| {
                        r.child(crate::ember::badge("Error", crate::ember::Tone::Danger, cx))
                    })
                    .child(
                        control(
                            format!("tool-toggle-{scope}-{index}"),
                            if collapsed {
                                "Show details"
                            } else {
                                "Hide details"
                            },
                            false,
                            cx,
                        )
                        .on_click(cx.listener({
                            let collapsed_key = collapsed_key.clone();
                            move |view, _, _, cx| {
                                if !view.details.remove(&collapsed_key) {
                                    view.details.insert(collapsed_key.clone());
                                }
                                cx.notify();
                            }
                        })),
                    )
                    .when(!tool.args.is_empty() && tool.args != "{}", |r| {
                        r.child(crate::ember::copy_button(
                            format!("copy-tool-args-button-{scope}-{index}"),
                            args_key.clone(),
                            "Copy arguments",
                            tool.args.clone(),
                            self.copy_feedback_is_copied(&args_key),
                            cx,
                        ))
                    })
                    .when(!tool.result.is_empty(), |r| {
                        r.child(crate::ember::copy_button(
                            format!("copy-tool-result-button-{scope}-{index}"),
                            result_key.clone(),
                            "Copy result",
                            tool.result.clone(),
                            self.copy_feedback_is_copied(&result_key),
                            cx,
                        ))
                    }),
            );
        if !collapsed {
            if !tool.args.is_empty() && tool.args != "{}" {
                tool_card = tool_card.child(caption("Arguments", cx)).child(
                    div()
                        .id(format!("tool-args-{scope}-{index}"))
                        .max_h(px(140.))
                        .overflow_y_scrollbar()
                        .rounded(px(6.))
                        .bg(cx.theme().background.opacity(0.55))
                        .p_2()
                        .font_family("monospace")
                        .text_size(px(11.))
                        .text_color(cx.theme().secondary_foreground)
                        .child(tool.args.clone()),
                );
            }
            if !tool.result.is_empty() {
                tool_card = tool_card.child(caption("Result", cx)).child(
                    div()
                        .id(format!("tool-result-{scope}-{index}"))
                        .max_h(px(260.))
                        .overflow_y_scrollbar()
                        .rounded(px(6.))
                        .bg(cx.theme().background.opacity(0.55))
                        .p_2()
                        .font_family("monospace")
                        .text_size(px(11.))
                        .when(tool.is_error, |d| d.text_color(cx.theme().danger))
                        .when(!tool.is_error, |d| {
                            d.text_color(cx.theme().secondary_foreground)
                        })
                        .child(tool.result.clone()),
                );
            }
            for (media_index, part) in tool.media.iter().enumerate() {
                if let Some(media) =
                    self.chat_media_part(part, &format!("tool-{scope}-{index}"), media_index, cx)
                {
                    tool_card = tool_card.child(media);
                }
            }
        }
        tool_card
    }
}

impl Desktop {
    pub(crate) fn complete_chat_command(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.page != Page::Chat || self.picker.is_some() || self.after_discard.is_some() {
            return;
        }
        let draft = self.draft.read(cx);
        if draft.is_composing() || !draft.focus_handle(cx).is_focused(window) {
            return;
        }
        let value = draft.value().to_string();
        let matches = matching_slash_commands(&value);
        if matches.is_empty() || self.slash_dismissed {
            return;
        }
        match key.key.as_str() {
            "escape" if !key.modifiers.modified() => {
                self.slash_dismissed = true;
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            "up" | "down" if !key.modifiers.modified() => {
                let len = matches.len();
                if len > 1 {
                    let last = len - 1;
                    let current = self.slash_index.min(last);
                    self.slash_index = if key.key == "up" {
                        if current == 0 { last } else { current - 1 }
                    } else if current == last {
                        0
                    } else {
                        current + 1
                    };
                    // Keep slash_popup height stable by re-rendering the highlighted row.
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            "tab" | "enter" if !key.modifiers.modified() => {}
            _ => return,
        }
        let selected = matches
            .get(self.slash_index.min(matches.len().saturating_sub(1)))
            .copied()
            .unwrap_or(matches[0]);
        let trimmed = value.trim();
        if let Some(exact) = matches
            .iter()
            .find(|command| command.name.eq_ignore_ascii_case(trimmed))
        {
            if key.key == "enter" {
                self.try_run_slash_command(exact.name, window, cx);
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            // Tab on an exact match also executes, matching Enter.
            self.try_run_slash_command(exact.name, window, cx);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let Some(completion) = complete_slash_command(&value, selected.name) else {
            return;
        };
        self.draft
            .update(cx, |draft, cx| draft.set_value(completion, window, cx));
        self.slash_index = 0;
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub fn try_run_slash_command(
        &mut self,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cmd = prompt.trim().to_lowercase();
        if !cmd.starts_with('/') {
            return false;
        }
        let recognized = matches!(
            cmd.as_str(),
            "/new"
                | "/incognito"
                | "/model"
                | "/settings"
                | "/unload"
                | "/export"
                | "/dream"
                | "/welcome"
        );
        if !recognized {
            return false;
        }
        // Clear the command before running it so discard checks and saved
        // drafts never treat "/incognito" itself as unsent text.
        self.draft.update(cx, |s, cx| s.set_value("", window, cx));
        self.draft_nonempty = false;
        self.slash_draft.clear();
        self.slash_index = 0;
        self.slash_dismissed = false;
        match cmd.as_str() {
            "/new" => self.new_chat(false, window, cx),
            "/incognito" => self.new_chat(!self.options.private, window, cx),
            "/model" => self.show_picker(Picker::Models, window, cx),
            "/settings" => self.open_chat_settings(window, cx),
            "/unload" => {
                if self.residency["model_id"]
                    .as_str()
                    .is_none_or(|id| id.trim().is_empty())
                {
                    self.status = "No model is currently loaded.".into();
                } else {
                    self.start(Job::Work(Command::Unload));
                }
            }
            "/export" => {
                if self.options.private {
                    self.status = "Export is unavailable for incognito chats.".into();
                } else if self.chat.is_empty() {
                    self.status = "Open a saved conversation before exporting.".into();
                } else {
                    self.start(Job::Work(Command::Export(self.chat.clone())));
                }
            }
            "/dream" => self.trigger_dream_now(cx),
            "/welcome" => self.open_welcome(window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub fn slash_popup(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        if self.slash_dismissed {
            return None;
        }
        let draft = self.draft.read(cx).value().to_string();
        let matches = matching_slash_commands(&draft);
        if matches.is_empty() {
            return None;
        }
        let selected = self.slash_index.min(matches.len().saturating_sub(1));
        let mut list = card(cx, 10.)
            .id("slash-popup")
            .role(Role::ListBox)
            .aria_label("Slash commands")
            .mx_5()
            .mb_2()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .max_w(px(780.))
            .w_full()
            .self_center();
        for (i, cmd) in matches.into_iter().enumerate() {
            let name = cmd.name;
            let active = i == selected;
            list = list.child(
                crate::ember::button(("slash", i))
                    .custom(crate::ember::ghost_variant(active, cx))
                    .w_full()
                    .h(px(30.))
                    .px_2()
                    .rounded(px(radius::CONTROL))
                    .cursor_pointer()
                    .toggled(active)
                    .when(active, |b| b.border_1().border_color(cx.theme().ring))
                    .accessibility_label(cmd.name)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        let draft = v.draft.read(cx).value().to_string();
                        if let Some(completion) = complete_slash_command(&draft, name) {
                            v.draft.update(cx, |state, cx| {
                                state.set_value(completion, window, cx);
                                state.focus_handle(cx).focus(window, cx);
                            });
                            v.slash_index = 0;
                            cx.notify();
                        }
                    }))
                    .child(
                        row()
                            .w_full()
                            .gap_3()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(12.5))
                                    .text_color(cx.theme().primary)
                                    .child(cmd.name),
                            )
                            .child(caption(cmd.description, cx)),
                    ),
            );
        }
        Some(list)
    }

    pub fn refresh_residency(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.residency_request = self.residency_request.wrapping_add(1);
        let request = self.residency_request;
        let model = if matches!(self.page, Page::Agent(_) | Page::Computer) {
            Some(self.picker_model().to_owned()).filter(|id| !id.is_empty())
        } else {
            self.model_is_explicit.then(|| self.model.clone())
        };
        let handle = self.runtime.spawn(async move {
            let mut loaded_request = client.request(Method::GET, "/api/v1/models/loaded");
            if let Some(model) = model {
                loaded_request = loaded_request.query(&[("model_id", model)]);
            }
            let loaded = checked(loaded_request).await.ok();
            let loaded_json = match loaded {
                Some(r) => r.json::<Value>().await.unwrap_or_default(),
                None => Value::Null,
            };
            let overview = checked(client.request(Method::GET, "/api/v1/automations/overview"))
                .await
                .ok();
            let dream_json = match overview {
                Some(r) => r.json::<Value>().await.unwrap_or_default(),
                None => Value::Null,
            };
            (loaded_json, dream_json)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((loaded, dream)) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    if v.apply_residency(host, request, loaded, dream) {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn apply_residency(
        &mut self,
        host: u64,
        request: u64,
        loaded: Value,
        dream: Value,
    ) -> bool {
        if host != self.connection_generation || request != self.residency_request {
            return false;
        }
        let scoped = matches!(self.page, Page::Agent(_) | Page::Computer);
        let selected = if scoped {
            self.picker_model()
        } else {
            &self.model
        };
        let remote_ready = self.residency["model_id"] == selected
            && self.residency["backend"] == "remote"
            && !selected.starts_with("vllm:");
        if !loaded.is_null() && scoped {
            if loaded["model_id"] == selected || !remote_ready {
                self.residency = loaded;
            }
        } else if !loaded.is_null() {
            if let Some(id) = loaded["model_id"].as_str().filter(|id| {
                *id == self.model
                    || !self.model_is_explicit
                        && self
                            .models
                            .iter()
                            .any(|model| model["id"] == *id && chat_model(model))
            }) {
                self.model = id.to_owned();
                self.residency = loaded;
            } else if !remote_ready {
                self.residency = json!({"model_id": null});
            }
        }
        if dream.is_object() {
            let previous_pending = self.dream_pending_id();
            self.dream_status = dream;
            let current_pending = self.dream_pending_id();
            if current_pending.is_some() && current_pending != previous_pending {
                self.dream_dismissed = false;
            }
        }
        true
    }

    fn dream_pending_id(&self) -> Option<String> {
        let dream = &self.dream_status;
        let pending = &dream["pending_dream"];
        if pending.is_object() {
            return pending["id"].as_str().map(str::to_owned);
        }
        let legacy = &dream["dreaming"];
        if legacy.is_object() {
            return legacy["pending_run"]["id"]
                .as_str()
                .or_else(|| legacy["approval_id"].as_str())
                .map(str::to_owned)
                .or_else(|| pending.as_bool().map(|_| "pending".to_owned()));
        }
        None
    }

    pub fn trigger_dream_now(&mut self, cx: &mut Context<Self>) {
        if self.options.private {
            self.status = "Incognito chats do not use long-term memory.".into();
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let pending = self.dream_pending_id().is_some();
        self.dream_dismissed = false;
        self.notice = "Starting memory dreaming…".into();
        let path = if pending {
            "/api/v1/automations/dream/approve"
        } else {
            "/api/v1/automations/dream/run"
        };
        let handle = self.runtime.spawn(async move {
            checked(client.request(Method::POST, path).json(&json!({})))
                .await?
                .json::<Value>()
                .await
                .map_err(anyhow::Error::from)
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok(_) => {
                        v.notice = "Dreaming started in the background.".into();
                        v.refresh_residency(cx);
                    }
                    Err(e) => v.status = format!("{e:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn dismiss_pending_dream(&mut self, cx: &mut Context<Self>) {
        self.dream_dismissed = true;
        if let Some(client) = self.queue_client.as_ref().map(|q| q.api()) {
            self.runtime.spawn(async move {
                let _ = client
                    .request(Method::POST, "/api/v1/automations/dream/decline")
                    .json(&json!({}))
                    .send()
                    .await;
            });
        }
        self.dream_status["pending_dream"] = Value::Null;
        cx.notify();
    }

    pub fn dreaming_banner(&self, cx: &Context<Self>) -> Option<Div> {
        if self.dream_dismissed {
            return None;
        }
        let overview = &self.dream_status;
        let legacy = &overview["dreaming"];
        let legacy_object = legacy.is_object();
        let pending_overview = overview["pending_dream"].is_object();
        let dreaming_mode = overview["memory_preference"]["dreaming"]
            .as_str()
            .unwrap_or("off");
        let running_overview = entries(&overview["activity"]).iter().any(|activity| {
            activity["kind"] == "dreaming"
                && matches!(
                    activity["status"].as_str(),
                    Some("running" | "queued" | "pending")
                )
        });
        let pending = (legacy_object
            && (legacy["pending_approval"].as_bool().unwrap_or(false)
                || legacy["pending_run"].is_object()))
            || pending_overview;
        let running = (legacy_object && legacy["running"].as_bool().unwrap_or(false))
            || (running_overview && dreaming_mode != "off");
        if !pending && !running {
            return None;
        }
        let is_pending_approval = pending
            && (!legacy_object || legacy["pending_approval"].as_bool().unwrap_or(false))
            && (dreaming_mode == "ask" || legacy["pending_approval"].as_bool().unwrap_or(false));
        let _ = is_pending_approval;
        Some(
            row()
                .mx_5()
                .my_1()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(9.))
                .bg(cx.theme().primary.opacity(0.08))
                .border_1()
                .border_color(cx.theme().primary.opacity(0.25))
                .child(
                    Icon::new(Glyph::Brain)
                        .small()
                        .text_color(cx.theme().primary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .child(if running {
                            "Dreaming is consolidating memories in the background…"
                        } else {
                            "Memory dreaming is ready to review recent conversations."
                        }),
                )
                .when(pending, |r| {
                    r.child(
                        control(
                            "dream-approve-banner",
                            if dreaming_mode == "ask" {
                                "Approve & Dream"
                            } else {
                                "Dream Now"
                            },
                            true,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| v.trigger_dream_now(cx))),
                    )
                    .child(
                        control("dream-decline-banner", "Not Now", false, cx)
                            .on_click(cx.listener(|v, _, _, cx| v.dismiss_pending_dream(cx))),
                    )
                }),
        )
    }

    pub fn residency_card(&self, cx: &Context<Self>) -> Div {
        self.model_residency_card(&self.residency, None, false, cx)
    }

    pub(crate) fn model_residency_card(
        &self,
        residency: &Value,
        model: Option<&str>,
        saving: bool,
        cx: &Context<Self>,
    ) -> Div {
        let loaded_id = text(&residency["model_id"]);
        let residency = if model.is_some_and(|id| id != loaded_id) {
            &Value::Null
        } else {
            residency
        };
        let loaded_id = text(&residency["model_id"]);
        let loaded = !loaded_id.is_empty();
        let detail = residency_detail(residency, loaded);
        let dot_color = if loaded {
            residency_color(residency, cx)
        } else {
            cx.theme().muted_foreground
        };
        card(cx, 9.)
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .when(model.is_some(), |card| {
                card.child(caption("Memory residency", cx))
            })
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if loaded {
                                        model_name(&loaded_id)
                                    } else {
                                        "Not loaded".into()
                                    }),
                            ),
                    )
                    .when(loaded && model.is_none(), |r| {
                        r.child(
                            control("unload-resident", "Unload", false, cx)
                                .disabled(self.busy || saving)
                                .on_click(cx.listener(|v, _, _, _| {
                                    v.start(Job::Work(Command::Unload));
                                })),
                        )
                    }),
            )
            .when_some(residency_bars(residency, cx), |card, bars| card.child(bars))
            .child(caption(detail, cx))
            .when_some(residency["description"].as_str(), |card, description| {
                card.child(caption(description, cx))
            })
            .when_some(residency["warning"].as_str(), |card, warning| {
                card.child(caption(warning, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SLASH_COMMANDS, complete_slash_command, matching_slash_commands, residency_detail,
        structured_display,
    };
    use serde_json::json;

    #[test]
    fn displayed_history_reuses_rows_until_the_branch_or_messages_change() {
        let mut history = super::ChatHistory::default();
        history.edit().extend([
            json!({"role":"user", "id":"q", "content":"Question"}),
            json!({"role":"assistant", "id":"a", "parent_id":"q", "content":"First"}),
            json!({"role":"assistant", "id":"old", "parent_id":"q", "status":"superseded"}),
            json!({"role":"assistant", "id":"b", "parent_id":"q", "content":"Second"}),
        ]);
        let latest = history.displayed(None);
        assert!(std::rc::Rc::ptr_eq(&latest, &history.displayed(None)));
        assert_eq!(latest.rows[1].answer, "Second");
        assert_eq!(latest.alternatives["b"].previous.as_deref(), Some("a"));
        assert_eq!(latest.alternatives["a"].next.as_deref(), Some("b"));
        assert_eq!(latest.alternatives["b"].count, 2);
        assert_eq!(history.displayed(Some("a")).rows[1].answer, "First");
        history.edit()[1]["content"] = json!("Edited");
        assert_eq!(history.displayed(Some("a")).rows[1].answer, "Edited");
        history.edit().clear();
        assert!(history.displayed(None).rows.is_empty());
    }

    #[::core::prelude::v1::test]
    fn slash_commands_match_trailing_word() {
        assert_eq!(matching_slash_commands("/mo").len(), 1);
        assert_eq!(matching_slash_commands("/mo")[0].name, "/model");
        assert_eq!(matching_slash_commands("hello /model")[0].name, "/model");
        assert!(matching_slash_commands("/model extra").is_empty());
        assert_eq!(matching_slash_commands("/").len(), SLASH_COMMANDS.len());
        assert!(matching_slash_commands("https://example.test/mo").is_empty());
        assert_eq!(
            complete_slash_command("réponse\n  /mo", "/model").as_deref(),
            Some("réponse\n  /model ")
        );
    }

    #[::core::prelude::v1::test]
    fn thought_durations_and_legacy_messages() {
        assert_eq!(super::thought_label(None), "Thoughts");
        assert_eq!(super::thought_label(Some(1200)), "Thought for 1 second");
        assert_eq!(super::thought_label(Some(60_000)), "Thought for 1 minute");
        let rows =
            super::display_rows(vec![json!({"id":"a","role":"assistant","content":"answer",
            "metadata":{"reasoning_content":"thought","reasoning_ms":122_000}})]);
        assert_eq!(
            super::thought_label(rows[0].trace.reasoning_ms),
            "Thought for 2 minutes 2 seconds"
        );
    }

    #[::core::prelude::v1::test]
    fn structured_display_pairs_tool_calls_and_reasoning() {
        let path = vec![
            json!({
                "role": "assistant",
                "metadata": {"reasoning_content": "thinking..."},
                "tool_calls": [{"id": "t1", "function": {"name": "search", "arguments": "{\"q\":\"rust\"}"}}]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "t1",
                "content": "found 3 hits"
            }),
            json!({
                "role": "assistant",
                "content": "Done"
            }),
        ];
        let rows = structured_display(path);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1.reasoning, "thinking...");
        assert_eq!(rows[0].1.tools.len(), 1);
        assert_eq!(rows[0].1.tools[0].name, "search");
        assert_eq!(rows[0].1.tools[0].result, "found 3 hits");
        assert_eq!(rows[0].1.summary(), "1 tool call");
    }

    #[::core::prelude::v1::test]
    fn display_rows_collapse_multi_step_assistant_turns() {
        let path = vec![
            json!({"id":"u","role":"user","content":"solve this"}),
            json!({
                "id":"a1",
                "role":"assistant",
                "parent_id":"u",
                "model":"gguf:test",
                "metadata": {"reasoning_content": "thinking"},
                "tool_calls": [{"id":"c1", "function": {"name": "search", "arguments": "{}"}}]
            }),
            json!({"id":"t1", "role": "tool", "tool_call_id": "c1", "content": "found"}),
            json!({
                "id":"a2",
                "role":"assistant",
                "parent_id":"t1",
                "content": "Final answer"
            }),
        ];
        let rows = super::display_rows(path);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].branch_id, "u");
        assert_eq!(rows[1].branch_id, "a2");
        assert_eq!(rows[1].message["id"], "a1");
        assert_eq!(rows[1].answer, "Final answer");
        assert_eq!(rows[1].trace.reasoning, "thinking");
        assert_eq!(rows[1].trace.tools.len(), 1);
        assert_eq!(rows[1].trace.tools[0].result, "found");
        assert_eq!(rows[1].message["parent_id"], "u");
    }

    #[::core::prelude::v1::test]
    fn display_rows_preserve_ordered_segments_and_associate_tool_media() {
        let blob = json!({
            "type": "brazier_blob",
            "brazier_blob": {
                "sha256": "abc", "mime_type": "image/png",
                "call_id": "c1", "name": "out.png"
            }
        });
        let path = vec![
            json!({"id":"u","role":"user","content":"make it"}),
            json!({
                "id":"a1","role":"assistant","parent_id":"u","model":"gguf:test.gguf",
                "content":"Intro",
                "metadata":{"reasoning_content":"I think"},
                "tool_calls":[{"id":"c1","function":{"name":"generate_image","arguments":"{}"}}]
            }),
            json!({"id":"t1","role":"tool","tool_call_id":"c1","content":"Error: boom"}),
            json!({"id":"a2","role":"assistant","parent_id":"t1","content":[{"type":"text","text":"After tool"}],"metadata":{"reasoning_content":"I think"}}),
            json!({"id":"a3","role":"assistant","parent_id":"a2","content":[blob],"metadata":{"generated_media_display":true}}),
            json!({"id":"a4","role":"assistant","parent_id":"a3","content":"Final","metadata":{"reasoning_content":"I think more"}}),
        ];
        let rows = super::display_rows(path);
        assert_eq!(rows.len(), 2);
        let row = &rows[1];
        assert_eq!(row.branch_id, "a4");
        assert_eq!(row.message["id"], "a1");
        assert_eq!(row.model, "gguf:test.gguf");
        assert_eq!(row.trace.reasoning, "I think more");
        assert_eq!(row.trace.tools.len(), 1);
        assert_eq!(row.trace.tools[0].name, "generate_image");
        assert_eq!(row.trace.tools[0].result, "Error: boom");
        assert!(row.trace.tools[0].is_error);
        assert_eq!(row.trace.tools[0].media.len(), 1);
        assert_eq!(row.answer, "Intro\n\nAfter tool\n\nFinal");
        let mut seen_tool = false;
        let mut seen_after = false;
        let mut seen_final = false;
        for segment in &row.segments {
            match segment {
                super::TurnSegment::Text { text, .. } if text == "Intro" => {
                    assert!(!seen_tool && !seen_after && !seen_final);
                }
                super::TurnSegment::Tool { index } => {
                    assert_eq!(*index, 0);
                    seen_tool = true;
                }
                super::TurnSegment::Text { text, .. } if text == "After tool" => {
                    assert!(seen_tool);
                    seen_after = true;
                }
                super::TurnSegment::Text { text, .. } if text == "Final" => {
                    assert!(seen_after);
                    seen_final = true;
                }
                _ => {}
            }
        }
        assert!(seen_tool && seen_after && seen_final);
    }

    #[::core::prelude::v1::test]
    fn display_rows_keep_each_calls_reasoning_before_its_tool_call() {
        let call = |id: &str, x: u32| {
            json!([{"id":id,"function":{"name":"computer_use",
                "arguments":format!("{{\"action\":\"left_click\",\"coordinate\":[{x},9]}}")}}])
        };
        let path = vec![
            json!({"id":"u","role":"user","content":"open the app"}),
            json!({"id":"a1","role":"assistant","parent_id":"u","content":"",
                "metadata":{"reasoning_content":"Open the Start menu.","reasoning_ms":2000},
                "tool_calls":call("c1", 1)}),
            json!({"id":"t1","role":"tool","tool_call_id":"c1","content":"Done."}),
            json!({"id":"a2","role":"assistant","parent_id":"t1","content":"",
                "metadata":{"reasoning_content":"The menu closed. Reopen it.","reasoning_ms":3000},
                "tool_calls":call("c2", 2)}),
            json!({"id":"t2","role":"tool","tool_call_id":"c2","content":"Done."}),
            // The same thought again still leads to its own call.
            json!({"id":"a3","role":"assistant","parent_id":"t2","content":"",
                "metadata":{"reasoning_content":"Open the Start menu.","reasoning_ms":1000},
                "tool_calls":call("c3", 3)}),
            json!({"id":"t3","role":"tool","tool_call_id":"c3","content":"Done."}),
            json!({"id":"a4","role":"assistant","parent_id":"t3","content":"Opened."}),
        ];
        let rows = super::display_rows(path);
        let order: Vec<String> = rows[1]
            .segments
            .iter()
            .map(|segment| match segment {
                super::TurnSegment::Reasoning { text, ms, .. } => format!("think {text} {ms:?}"),
                super::TurnSegment::Tool { index } => format!("tool {index}"),
                super::TurnSegment::Text { text, .. } => format!("text {text}"),
                super::TurnSegment::Media { .. } => "media".into(),
            })
            .collect();
        assert_eq!(
            order,
            [
                "think Open the Start menu. Some(2000)",
                "tool 0",
                "think The menu closed. Reopen it. Some(3000)",
                "tool 1",
                "think Open the Start menu. Some(1000)",
                "tool 2",
                "text Opened.",
            ]
        );
        // Copying the whole reasoning still gives each thought once.
        assert_eq!(
            rows[1].trace.reasoning,
            "Open the Start menu.\nThe menu closed. Reopen it."
        );
    }

    #[::core::prelude::v1::test]
    fn display_rows_hide_host_notes_and_keep_media_shown_nowhere_else() {
        let blob = |hash: &str| {
            json!({"type":"brazier_blob","brazier_blob":{
                "sha256":hash,"mime_type":"image/png","call_id":"c1","name":"out.png"}})
        };
        let path = |note_blob: &str| {
            vec![
                json!({"id":"u","role":"user","content":"make it"}),
                json!({"id":"a1","role":"assistant","parent_id":"u",
                    "tool_calls":[{"id":"c1","function":{"name":"generate_image","arguments":"{}"}}]}),
                json!({"id":"t1","role":"tool","tool_call_id":"c1","content":"ok"}),
                json!({"id":"a2","role":"assistant","parent_id":"t1","content":[blob("shown")]}),
                json!({"id":"n","role":"user","parent_id":"a2","content":[
                    {"type":"text","text":format!("{} More text.", super::HOST_NOTE_PREFIX)},
                    blob(note_blob)]}),
                json!({"id":"a3","role":"assistant","parent_id":"n","content":"Done"}),
            ]
        };
        let media = |rows: &[super::DisplayRow]| rows[1].trace.tools[0].media.len();
        let repeated = super::display_rows(path("shown"));
        assert_eq!(repeated.len(), 2);
        assert_eq!(repeated[1].answer, "Done");
        let extra = super::display_rows(path("only-in-note"));
        assert_eq!(extra.len(), 2);
        assert_eq!(media(&extra), media(&repeated) + 1);
    }

    #[::core::prelude::v1::test]
    fn display_rows_keep_messages_that_only_resemble_host_notes() {
        let rows = super::display_rows(vec![json!({"id":"u","role":"user","content":[
                {"type":"text","text":"What does [Automatic note from Brazier] mean?"}]})]);
        assert_eq!(rows.len(), 1);
    }

    #[::core::prelude::v1::test]
    fn a_closing_message_does_not_repeat_the_turn() {
        let turn = |last: &str| {
            super::display_rows(vec![
                json!({"id":"u","role":"user","content":"check"}),
                json!({"id":"a1","role":"assistant","content":"First."}),
                json!({"id":"a2","role":"assistant","content":"Second."}),
                json!({"id":"a3","role":"assistant","content":last}),
            ])
            .remove(1)
            .answer
        };
        assert_eq!(
            turn("First.\n\nSecond.\n\nThird."),
            "First.\n\nSecond.\n\nThird."
        );
        assert_eq!(turn("First.\n\nSecond."), "First.\n\nSecond.");
        assert_eq!(turn("Third."), "First.\n\nSecond.\n\nThird.");
    }

    #[::core::prelude::v1::test]
    fn error_prefixes_and_repeated_reasoning_are_normalized() {
        assert!(super::looks_like_error("Error: failed to fetch"));
        assert!(super::looks_like_error("failed: timed out"));
        assert!(!super::looks_like_error("found 3 results"));
        let mut reasoning = String::new();
        super::merge_reasoning(&mut reasoning, "First thought");
        super::merge_reasoning(&mut reasoning, "First thought");
        assert_eq!(reasoning, "First thought");
        super::merge_reasoning(&mut reasoning, "First thought, continued");
        assert_eq!(reasoning, "First thought, continued");
        super::merge_reasoning(&mut reasoning, "First thought");
        assert_eq!(reasoning, "First thought, continued");
        super::merge_reasoning(&mut reasoning, "Second thought");
        assert_eq!(reasoning, "First thought, continued\nSecond thought");
    }

    #[::core::prelude::v1::test]
    fn residency_details_use_gpu_ram_and_ssd_allocations() {
        let value = json!({
            "gpu_bytes": 1_500_000_000_u64,
            "cpu_bytes": 2_000_000_000_u64,
            "ssd_bytes": 500_000_000_u64
        });
        assert_eq!(
            residency_detail(&value, true),
            "1.5 GB GPU · 2.0 GB RAM · 0.5 GB SSD"
        );
        assert_eq!(residency_detail(&json!({}), true), "Loaded in memory");
        assert_eq!(
            residency_detail(&json!({}), false),
            "No model currently loaded"
        );
    }
}
