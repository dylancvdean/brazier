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
}

pub struct TurnTrace {
    pub reasoning: String,
    pub tools: Vec<ToolTrace>,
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
        match (self.reasoning.is_empty(), self.tools.len()) {
            (false, 0) => "Reasoning".into(),
            (true, 1) => "1 tool call".into(),
            (true, n) => format!("{n} tool calls"),
            (false, 1) => "Reasoning · 1 tool".into(),
            (false, n) => format!("Reasoning · {n} tools"),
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
            continue;
        }
        let reasoning = text(&message["metadata"]["reasoning_content"]);
        let mut tools = Vec::new();
        if let Some(calls) = message["tool_calls"].as_array() {
            for call in calls {
                tools.push(ToolTrace {
                    call_id: text(&call["id"]),
                    name: text(&call["function"]["name"]),
                    args: text(&call["function"]["arguments"]),
                    result: String::new(),
                    is_error: call["function"]["is_error"] == true || call["is_error"] == true,
                });
            }
        }
        rows.push((message, TurnTrace { reasoning, tools }));
    }
    rows
}

pub struct DisplayRow {
    pub message: Value,
    pub trace: TurnTrace,
    pub answer: String,
    pub branch_id: String,
    pub has_array_content: bool,
}

/// Group a branch into display turns: each user row stays on its own, while a
/// multi-step assistant reply (assistant tool call -> tool result -> final
/// assistant answer) collapses into one assistant row with a combined trace.
pub fn display_rows(path: Vec<Value>) -> Vec<DisplayRow> {
    use crate::session::{is_computer_screenshot, message_text};

    let mut rows: Vec<DisplayRow> = Vec::new();
    let mut assistant: Option<DisplayRow> = None;

    let flush = |assistant: &mut Option<DisplayRow>, rows: &mut Vec<DisplayRow>| {
        if let Some(row) = assistant.take()
            && (!row.answer.trim().is_empty() || !row.trace.is_empty() || row.has_array_content)
        {
            rows.push(row);
        }
    };

    for message in path {
        if is_computer_screenshot(&message) {
            continue;
        }
        match message["role"].as_str().unwrap_or_default() {
            "user" => {
                flush(&mut assistant, &mut rows);
                let answer = message_text(&message["content"]);
                let branch_id = text(&message["id"]);
                let has_array_content = message["content"].is_array();
                rows.push(DisplayRow {
                    message,
                    trace: TurnTrace {
                        reasoning: String::new(),
                        tools: Vec::new(),
                    },
                    answer,
                    branch_id,
                    has_array_content,
                });
            }
            "assistant" => {
                let content = message_text(&message["content"]);
                let reasoning = text(&message["metadata"]["reasoning_content"]);
                let calls = message["tool_calls"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let tools = calls
                    .iter()
                    .map(|call| ToolTrace {
                        call_id: text(&call["id"]),
                        name: text(&call["function"]["name"]),
                        args: text(&call["function"]["arguments"]),
                        result: String::new(),
                        is_error: call["function"]["is_error"] == true || call["is_error"] == true,
                    })
                    .collect::<Vec<_>>();
                if let Some(row) = assistant.as_mut() {
                    if !reasoning.is_empty() {
                        if !row.trace.reasoning.is_empty() {
                            row.trace.reasoning.push('\n');
                        }
                        row.trace.reasoning.push_str(&reasoning);
                    }
                    row.trace.tools.extend(tools);
                    if !content.trim().is_empty() {
                        if !row.answer.is_empty() {
                            row.answer.push_str("\n\n");
                        }
                        row.answer.push_str(&content);
                    }
                    row.has_array_content |= message["content"].is_array();
                    if text(&row.message["model"]).is_empty() && !text(&message["model"]).is_empty()
                    {
                        row.message["model"] = message["model"].clone();
                    }
                } else {
                    let branch_id = text(&message["id"]);
                    let has_array_content = message["content"].is_array();
                    assistant = Some(DisplayRow {
                        message,
                        trace: TurnTrace { reasoning, tools },
                        answer: content,
                        branch_id,
                        has_array_content,
                    });
                }
            }
            "tool" => {
                let call_id = message["tool_call_id"].as_str();
                let result = message_text(&message["content"]);
                let is_error = message["is_error"] == true || message["isError"] == true;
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

pub fn render_trace(trace: &TurnTrace, cx: &App) -> Div {
    let mut box_div = column().gap_2();
    if !trace.reasoning.is_empty() {
        box_div = box_div.child(
            card(cx, 9.)
                .p_3()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    row()
                        .gap_2()
                        .child(
                            Icon::new(Glyph::Brain)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                        .child(caption("Reasoning", cx)),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(relative(1.5))
                        .text_color(cx.theme().secondary_foreground)
                        .child(trace.reasoning.clone()),
                ),
        );
    }
    for tool in &trace.tools {
        let tint = if tool.is_error {
            cx.theme().danger
        } else {
            cx.theme().primary
        };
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
                    .child(Icon::new(Glyph::Wrench).small().text_color(tint))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tool.name.clone()),
                    )
                    .when(tool.is_error, |r| {
                        r.child(crate::ember::badge("Error", crate::ember::Tone::Danger, cx))
                    }),
            );
        if !tool.args.is_empty() && tool.args != "{}" {
            tool_card = tool_card.child(caption("Arguments", cx)).child(
                div()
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
        box_div = box_div.child(tool_card);
    }
    box_div
}

impl Desktop {
    pub(crate) fn complete_chat_command(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.page != Page::Chat
            || self.picker.is_some()
            || self.after_discard.is_some()
            || !matches!(key.key.as_str(), "tab" | "enter")
            || key.modifiers.modified()
        {
            return;
        }
        let draft = self.draft.read(cx);
        if draft.is_composing() || !draft.focus_handle(cx).is_focused(window) {
            return;
        }
        let value = draft.value();
        let matches = matching_slash_commands(&value);
        let Some(command) = matches.first() else {
            return;
        };
        if key.key == "enter" && value.trim().eq_ignore_ascii_case(command.name) {
            return;
        }
        let Some(completion) = complete_slash_command(&value, command.name) else {
            return;
        };
        self.draft
            .update(cx, |draft, cx| draft.set_value(completion, window, cx));
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub fn is_near_bottom(&self) -> bool {
        let max = self.scroll.max_offset().y;
        if max <= px(0.) {
            return true;
        }
        let offset = self.scroll.offset().y;
        (max + offset) <= px(72.)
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
        let matched = match cmd.as_str() {
            "/new" => {
                self.new_chat(false, window, cx);
                true
            }
            "/incognito" => {
                self.new_chat(true, window, cx);
                true
            }
            "/model" => {
                self.show_picker(Picker::Models, window, cx);
                true
            }
            "/settings" => {
                self.picker = Some(Picker::Settings);
                self.overlay_focus.focus(window, cx);
                true
            }
            "/unload" => {
                self.start(Job::Work(Command::Unload));
                true
            }
            "/export" => {
                if !self.chat.is_empty() {
                    self.start(Job::Work(Command::Export(self.chat.clone())));
                }
                true
            }
            "/dream" => {
                self.trigger_dream_now(cx);
                true
            }
            "/welcome" => {
                self.open_welcome(window, cx);
                true
            }
            _ => false,
        };
        if matched {
            self.draft.update(cx, |s, cx| s.set_value("", window, cx));
            cx.notify();
        }
        matched
    }

    pub fn slash_popup(&self, cx: &Context<Self>) -> Option<Div> {
        let draft = self.draft.read(cx).value().to_string();
        let matches = matching_slash_commands(&draft);
        if matches.is_empty() {
            return None;
        }
        let mut list = card(cx, 10.)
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
            list = list.child(
                crate::ember::button(("slash", i))
                    .ghost()
                    .w_full()
                    .h(px(28.))
                    .px_2()
                    .cursor_pointer()
                    .on_click(cx.listener(move |v, _, window, cx| {
                        let draft = v.draft.read(cx).value().to_string();
                        if let Some(completion) = complete_slash_command(&draft, name) {
                            v.draft.update(cx, |state, cx| {
                                state.set_value(completion, window, cx);
                                state.focus_handle(cx).focus(window, cx);
                            });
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

    pub fn ensure_inline_image(&mut self, blob: &Value, cx: &mut Context<Self>) {
        let Some(hash) = blob["sha256"].as_str() else {
            return;
        };
        if self.image_cache.contains_key(hash) || self.image_loading.contains(hash) {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let hash_owned = hash.to_owned();
        let mime = blob["mime_type"].as_str().unwrap_or("image/png").to_owned();
        self.image_loading.insert(hash_owned.clone());
        let loading_hash = hash_owned.clone();
        let handle = self.runtime.spawn(async move {
            let bytes =
                checked(client.request(Method::GET, &format!("/api/v1/blobs/{hash_owned}")))
                    .await?
                    .bytes()
                    .await?;
            let format = match mime.as_str() {
                "image/jpeg" => ImageFormat::Jpeg,
                "image/webp" => ImageFormat::Webp,
                "image/gif" => ImageFormat::Gif,
                _ => ImageFormat::Png,
            };
            anyhow::Ok((
                hash_owned,
                std::sync::Arc::new(Image::from_bytes(format, bytes.to_vec())),
            ))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok((hash, image)) => {
                        v.image_loading.remove(&hash);
                        v.image_cache.insert(hash, image);
                    }
                    Err(_) => {
                        v.image_loading.remove(&loading_hash);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn refresh_residency(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.residency_request = self.residency_request.wrapping_add(1);
        let request = self.residency_request;
        let model = self.model.clone();
        let handle = self.runtime.spawn(async move {
            let mut loaded_request = client.request(Method::GET, "/api/v1/models/loaded");
            if !model.is_empty() {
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
        let externally_managed = self.residency["model_id"] == self.model
            && matches!(
                self.residency["backend"].as_str(),
                Some("remote" | "extension")
            )
            && !self.model.starts_with("vllm:");
        if !loaded.is_null() {
            let matches_selection = self.model.is_empty() || loaded["model_id"] == self.model;
            if matches_selection {
                self.set_chat_residency(loaded);
            } else if !externally_managed {
                self.set_chat_residency(json!({"model_id": null}));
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

    pub(crate) fn set_chat_residency(&mut self, loaded: Value) {
        if self.model.is_empty()
            && let Some(id) = loaded["model_id"].as_str()
            && self
                .models
                .iter()
                .any(|model| model["id"] == id && chat_model(model))
        {
            self.model = id.to_owned();
        }
        self.residency = loaded;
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
        let placement = residency["placement"].as_str().unwrap_or_default();
        let dot_color = match (loaded, placement) {
            (true, "gpu") => rgb(0x4ade80).into(),
            (true, "cpu_offload") => rgb(0xf59e0b).into(),
            (true, "ssd_streaming") => rgb(0xef4444).into(),
            _ => cx.theme().muted_foreground,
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
            .child(caption(detail, cx))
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
        assert_eq!(rows[0].1.summary(), "Reasoning · 1 tool");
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
        assert_eq!(rows[1].branch_id, "a1");
        assert_eq!(rows[1].answer, "Final answer");
        assert_eq!(rows[1].trace.reasoning, "thinking");
        assert_eq!(rows[1].trace.tools.len(), 1);
        assert_eq!(rows[1].trace.tools[0].result, "found");
        assert_eq!(rows[1].message["parent_id"], "u");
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
