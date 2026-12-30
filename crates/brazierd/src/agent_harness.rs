use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{agent_types::ToolImage, types::OpenAiMessage};

pub(crate) mod compaction;
pub(crate) mod goal;
pub(crate) mod report;
pub(crate) mod review;
pub(crate) mod stream;
pub(crate) mod subagent;

pub(crate) fn parallel_tools(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    [
        "gpt-oss",
        "gpt_oss",
        "gptoss",
        "qwen3",
        "qwen2.5",
        "qwen-",
        "qwq",
        "devstral",
        "glm-4",
        "glm-5",
        "glm-",
        "kimi",
        "deepseek-v3",
        "deepseek-r1",
        "mistral-large",
        "mistral-small",
        "ministral",
        "codestral",
        "gemma-3",
        "gemma-4",
        "gemma4",
        "bonsai",
        "llama-3.1",
        "llama-3.2",
        "llama-3.3",
        "llama-4",
        "minimax",
        "nemotron",
        "phi-4",
        "smollm3",
        "command-",
        "step-",
        "claude-",
        "gpt-4",
        "gpt-5",
        "o1",
        "o3",
        "o4",
        "gemini-",
        "grok-",
    ]
    .into_iter()
    .any(|family| model.contains(family))
}

#[cfg(test)]
pub(crate) fn tool_waves<T>(mut calls: &[T], concurrent: impl Fn(&T) -> bool) -> Vec<&[T]> {
    let mut waves = Vec::new();
    while !calls.is_empty() {
        let end = calls
            .iter()
            .take_while(|call| concurrent(call))
            .count()
            .max(1);
        let (wave, remaining) = calls.split_at(end);
        waves.push(wave);
        calls = remaining;
    }
    waves
}

/// Partition calls into sequential waves while grouping consecutive calls that
/// belong to the same concurrent cohort (for example, keeping `spawn_subagent`
/// calls in their own wave separate from `wait_agent`, `list_agents`, or `read`).
pub(crate) fn tool_waves_by_group<T, G: PartialEq>(
    mut calls: &[T],
    group: impl Fn(&T) -> Option<G>,
) -> Vec<&[T]> {
    let mut waves = Vec::new();
    while !calls.is_empty() {
        let end = match group(&calls[0]) {
            Some(first) => calls
                .iter()
                .take_while(|call| group(call).as_ref() == Some(&first))
                .count()
                .max(1),
            None => 1,
        };
        let (wave, remaining) = calls.split_at(end);
        waves.push(wave);
        calls = remaining;
    }
    waves
}

#[cfg(test)]
#[test]
fn parallel_tools_capability_only_controls_concurrent_waves() {
    assert!(parallel_tools("remote/lab/Qwen3-32b"));
    assert!(!parallel_tools("gguf:tiny-llama"));
    let calls = ["read", "safe", "write", "read", "unknown", "read", "read"];
    let waves = tool_waves(&calls, |call| matches!(*call, "safe" | "read"));
    assert_eq!(
        waves,
        [
            &calls[0..2],
            &calls[2..3],
            &calls[3..4],
            &calls[4..5],
            &calls[5..7]
        ]
    );
    assert!(
        tool_waves(&calls, |_| false)
            .iter()
            .all(|wave| wave.len() == 1)
    );
}

#[derive(Default)]
pub(crate) struct LoopGuard {
    outcomes: HashMap<String, (bool, u64, u32)>,
    latest: HashMap<String, u32>,
    error_streak: Option<((String, bool, u64), u32)>,
    blocked: HashSet<String>,
}

/// File tools that alter the workspace. Shell commands are left out: they are
/// what gets repeated, and most of them only observe.
pub(crate) fn changes_files(tool: &str) -> bool {
    matches!(
        tool,
        "edit"
            | "write"
            | "fs_write"
            | "fs_patch"
            | "fs_copy"
            | "fs_move"
            | "fs_delete"
            | "fs_mkdir"
    )
}

pub(crate) enum LoopDecision {
    Allow,
    Skip,
    Halt,
}

impl LoopGuard {
    fn key(tool: &str, arguments: &Value) -> String {
        // GPUI enables serde_json preserve_order in workspace builds. Nested
        // object key order must never change a tool call identity.
        let mut canonical = arguments.clone();
        canonical.sort_all_objects();
        format!("{tool}:{canonical}")
    }

    /// Files changed, so re-running a test or re-reading a file is progress, not
    /// a loop. Edits keep their own counts: undoing and redoing one still trips.
    pub fn workspace_changed(&mut self) {
        let edit = |key: &str| key.split(':').next().is_some_and(changes_files);
        self.outcomes.retain(|key, _| edit(key));
        self.latest.retain(|key, _| edit(key));
        self.blocked.retain(|key| edit(key));
        self.error_streak = self.error_streak.take().filter(|((key, ..), _)| edit(key));
    }

    pub fn before(&mut self, tool: &str, arguments: &Value) -> LoopDecision {
        let key = Self::key(tool, arguments);
        if self.blocked.contains(&key) {
            return LoopDecision::Halt;
        }
        if self.latest.get(&key).is_some_and(|count| *count >= 4)
            || self
                .error_streak
                .as_ref()
                .is_some_and(|(outcome, count)| outcome.0 == key && *count >= 3)
        {
            self.blocked.insert(key);
            return LoopDecision::Skip;
        }
        LoopDecision::Allow
    }

    pub fn after(&mut self, tool: &str, arguments: &Value, error: bool, output: &str) -> String {
        let key = Self::key(tool, arguments);
        let digest = output.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        let outcome = (key.clone(), error, digest);
        let count = match self.outcomes.get_mut(&key) {
            Some((prev_error, prev_digest, prev_count))
                if *prev_error == error && *prev_digest == digest =>
            {
                *prev_count += 1;
                *prev_count
            }
            _ => {
                self.outcomes.insert(key.clone(), (error, digest, 1));
                1
            }
        };
        self.latest.insert(key, count);
        self.error_streak = if !error {
            None
        } else {
            let streak = self
                .error_streak
                .take()
                .filter(|(prior, _)| prior == &outcome)
                .map_or(1, |(_, count)| count + 1);
            Some((outcome, streak))
        };
        if count < 3 {
            output.to_owned()
        } else {
            format!(
                "{output}\n\n[harness notice: `{tool}` has returned the same {} {count} times with no file changes in between. Repeating it will not help; use this result or try something different.]",
                if error { "error" } else { "result" },
            )
        }
    }
}

pub(crate) fn request_messages(
    system: &Value,
    transcript: impl IntoIterator<Item = Value>,
    drop_reasoning: bool,
    tool_images: &HashMap<String, Vec<ToolImage>>,
) -> Vec<OpenAiMessage> {
    let transcript: Vec<_> = transcript.into_iter().collect();
    let last_user = transcript.iter().rposition(|msg| msg["role"] == "user");
    // A follow-up usually still means the pictures attached last, so those stay.
    let last_images = transcript.iter().rposition(|msg| {
        msg["role"] == "user"
            && msg["images"]
                .as_array()
                .is_some_and(|images| !images.is_empty())
    });
    let mut messages = vec![message("system", system.clone())];
    let mut outstanding: Vec<(String, String)> = Vec::new();
    let mut deferred_images = Vec::new();
    for (index, entry) in transcript.into_iter().enumerate() {
        let role = entry["role"].as_str().unwrap_or_default();
        if role != "tool" {
            settle_outstanding(&mut messages, &mut outstanding);
            push_user_parts(&mut messages, std::mem::take(&mut deferred_images));
            // Strict templates ignore tool exchanges when checking alternation.
            // Close a stopped turn on the wire only, after all owed results.
            if matches!(role, "user" | "system")
                && messages.last().is_some_and(|m| m.role == "tool")
            {
                messages.push(message("assistant", json!("[Turn interrupted.]")));
            }
        }
        match role {
            "user" => {
                let text = entry["text"].as_str().unwrap_or_default();
                if Some(index) == last_images
                    && let Some(images) = entry["images"]
                        .as_array()
                        .filter(|images| !images.is_empty())
                {
                    let mut parts = vec![json!({ "type": "text", "text": text })];
                    parts.extend(
                        images
                            .iter()
                            .map(|url| json!({ "type": "image_url", "image_url": { "url": url } })),
                    );
                    push_user_parts(&mut messages, parts);
                } else {
                    push_user_text(&mut messages, text);
                    // Only the latest set of images is still sent.
                    if let Some(count) = entry["images"].as_array().map(Vec::len)
                        && count > 0
                    {
                        let images = if count == 1 { "image" } else { "images" };
                        push_user_text(
                            &mut messages,
                            &format!(
                                "[context] {count} {images} attached here earlier, no longer shown. Ask the user to attach again if you need to look."
                            ),
                        );
                    }
                }
            }
            "system" => push_user_text(
                &mut messages,
                &format!("[context] {}", entry["text"].as_str().unwrap_or_default()),
            ),
            "assistant" => {
                let mut assistant = message("assistant", entry["text"].clone());
                if let Some(calls) = entry["toolCalls"]
                    .as_array()
                    .filter(|calls| !calls.is_empty())
                {
                    assistant.tool_calls = Some(json!(calls.iter().filter_map(|call| {
                        let id = call["id"].as_str()?;
                        let name = call["name"].as_str()?;
                        outstanding.push((id.to_owned(), name.to_owned()));
                        Some(json!({
                            "id": id, "type": "function",
                            "function": { "name": name, "arguments": call["arguments"].to_string() }
                        }))
                    }).collect::<Vec<_>>()));
                }
                if !drop_reasoning
                    || last_user.is_none_or(|last| index > last)
                    || assistant.tool_calls.is_some()
                {
                    assistant.reasoning_content = entry["reasoning"].as_str().map(str::to_owned);
                }
                messages.push(assistant);
            }
            "tool" => {
                let id = entry["toolCallId"].as_str().unwrap_or_default();
                if let Some(position) = outstanding.iter().position(|(call_id, _)| call_id == id) {
                    outstanding.remove(position);
                    let images = tool_images.get(id).filter(|images| !images.is_empty());
                    let mut output = entry["output"].clone();
                    // Older screenshots are dropped, so their results must not
                    // promise a picture that is not there.
                    if images.is_none()
                        && entry["tool"] == crate::agent_computer::TOOL_NAME
                        && let Some(text) = output.as_str()
                    {
                        output = json!(text.replace(
                            crate::agent_computer::SCREENSHOT_ATTACHED,
                            "The screenshot is no longer shown."
                        ));
                    }
                    let mut tool = message("tool", output);
                    tool.tool_call_id = Some(id.to_owned());
                    messages.push(tool);
                    if let Some(images) = images {
                        let name = entry["tool"].as_str().unwrap_or("tool");
                        let mut parts = vec![json!({
                            "type": "text", "text": format!("[Tool image output from {name}]")
                        })];
                        parts.extend(images.iter().map(|image| {
                            json!({
                                "type":"image_url", "image_url":{
                                    "url":format!("data:{};base64,{}", image.mime_type, image.data)
                                }
                            })
                        }));
                        deferred_images.extend(parts);
                    }
                } else {
                    settle_outstanding(&mut messages, &mut outstanding);
                    push_user_parts(&mut messages, std::mem::take(&mut deferred_images));
                    push_user_text(
                        &mut messages,
                        &format!(
                            "[context] Earlier {} result: {}",
                            entry["tool"].as_str().unwrap_or("tool"),
                            entry["output"].as_str().unwrap_or_default(),
                        ),
                    );
                }
            }
            _ => {}
        }
    }
    settle_outstanding(&mut messages, &mut outstanding);
    push_user_parts(&mut messages, deferred_images);
    messages
}

fn message(role: &str, content: Value) -> OpenAiMessage {
    OpenAiMessage {
        role: role.into(),
        content,
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
    }
}

// Keep adjacent context, screenshots and user input in one turn for strict templates.
fn push_user_parts(messages: &mut Vec<OpenAiMessage>, mut parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(previous) = messages.last_mut().filter(|m| m.role == "user") {
        if let Some(existing) = previous.content.as_array_mut() {
            existing.append(&mut parts);
        } else {
            parts.insert(0, json!({"type":"text", "text":previous.content}));
            previous.content = Value::Array(parts);
        }
    } else {
        messages.push(message("user", Value::Array(parts)));
    }
}

fn push_user_text(messages: &mut Vec<OpenAiMessage>, text: &str) {
    if let Some(previous) = messages.last_mut()
        && previous.role == "user"
    {
        if let Some(parts) = previous.content.as_array_mut() {
            parts.push(json!({"type":"text","text":text}));
        } else {
            let prior = previous.content.as_str().unwrap_or_default();
            previous.content = json!(format!("{prior}\n\n{text}"));
        }
    } else {
        messages.push(message("user", json!(text)));
    }
}

fn settle_outstanding(messages: &mut Vec<OpenAiMessage>, outstanding: &mut Vec<(String, String)>) {
    for (id, tool) in outstanding.drain(..) {
        let mut entry = message(
            "tool",
            json!(format!(
                "[Interrupted: {tool} did not return a result. Check the workspace before taking any further action.]"
            )),
        );
        entry.tool_call_id = Some(id);
        messages.push(entry);
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunSummary {
    pub(crate) files_changed: Vec<String>,
    /// Present for a manual compact run. Zero means the recent turns all fit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) compacted_messages: Option<usize>,
    commands_run: Vec<String>,
    tool_calls: usize,
    tool_call_list: Vec<Value>,
    failures: Vec<String>,
    host_actions: Vec<String>,
    approvals_requested: usize,
    approvals_auto_approved: usize,
    approvals: Vec<Value>,
    text: String,
}

impl RunSummary {
    fn tool_entry_mut(&mut self, event: &Value) -> Option<&mut Value> {
        let call_id = event["toolCallId"].as_str();
        let tool = event["tool"].as_str();
        self.tool_call_list.iter_mut().rev().find(|entry| {
            (call_id.is_some() && entry["id"] == call_id.unwrap_or_default())
                || (call_id.is_none()
                    && tool.is_some()
                    && entry["tool"] == tool.unwrap_or_default()
                    && matches!(entry["status"].as_str(), Some("running" | "proposed")))
        })
    }

    pub fn observe(&mut self, kind: &str, event: &Value) {
        let tool = event["tool"].as_str().unwrap_or_default();
        match kind {
            "tool-call-proposed" => {
                self.tool_calls += 1;
                self.tool_call_list.push(json!({
                    "id": event["toolCallId"],
                    "tool": tool,
                    "args": event["args"],
                    "environment": event["environment"],
                    "status": "proposed",
                }));
            }
            "tool-started" => {
                if let Some(entry) = self.tool_entry_mut(event) {
                    entry["status"] = json!("running");
                    if event["toolCallId"].is_string() {
                        entry["id"] = event["toolCallId"].clone();
                    }
                    entry["tool"] = json!(tool);
                    if event["environment"].is_string() {
                        entry["environment"] = event["environment"].clone();
                    }
                } else if !tool.is_empty() {
                    self.tool_calls += 1;
                    self.tool_call_list.push(json!({
                        "id": event["toolCallId"],
                        "tool": tool,
                        "args": event["args"],
                        "environment": event["environment"],
                        "status": "running",
                    }));
                }
                if matches!(tool, "bash" | "shell_run" | "shell_start")
                    && let Some(command) = event["args"]["command"].as_str()
                    && !command.is_empty()
                    && !self.commands_run.iter().any(|prior| prior == command)
                {
                    self.commands_run.push(command.to_owned());
                }
            }
            "approval-required" => {
                self.approvals_requested += 1;
                self.approvals.push(json!({
                    "approval_id": event["approval"]["id"],
                    "tool_call_id": event["toolCallId"],
                    "tool": event["approval"]["tool"],
                    "status": "pending",
                    "decision": "pending",
                    "auto_approved": false,
                }));
            }
            "approval-reviewed" => {
                if event["phase"] == "approved" {
                    self.approvals_auto_approved += 1;
                }
                self.approvals.push(json!({
                    "approval_id": event["approvalId"],
                    "tool_call_id": event["toolCallId"],
                    "phase": event["phase"],
                    "decision": event["decision"],
                    "auto_approved": event["autoApproved"] == true || event["phase"] == "approved",
                    "reason": event["reason"],
                }));
            }
            "approval-resolved" => {
                self.approvals.push(json!({
                    "approval_id": event["approvalId"],
                    "tool_call_id": event["toolCallId"],
                    "status": event["status"],
                    "decision": event["status"],
                    "decided_by": event["decidedBy"],
                }));
            }
            "tool-completed" => {
                if let Some(entry) = self.tool_entry_mut(event) {
                    entry["status"] = json!("completed");
                    if event["changedPaths"].is_array() {
                        entry["changed_paths"] = event["changedPaths"].clone();
                    }
                }
                for path in event["changedPaths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if !self.files_changed.iter().any(|prior| prior == path) {
                        self.files_changed.push(path.to_owned());
                    }
                }
                if event["environment"] == "host" {
                    self.host_actions.push(format!("{tool} (host)"));
                }
            }
            "tool-failed" => {
                if let Some(entry) = self.tool_entry_mut(event) {
                    entry["status"] = json!("failed");
                    entry["error"] = event["error"].clone();
                    entry["denied"] = event["denied"].clone();
                }
                let error = if event["denied"] == true {
                    "refused"
                } else {
                    event["error"].as_str().unwrap_or("failed")
                };
                let line = error
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default();
                self.failures.push(format!(
                    "{tool}: {}",
                    line.chars().take(200).collect::<String>()
                ));
            }
            _ => {}
        }
    }

    pub fn finish(mut self) -> Self {
        let mut parts = Vec::new();
        let counted =
            |n: usize, label: &str| format!("{n} {label}{}", if n == 1 { "" } else { "s" });
        if let Some(count) = self.compacted_messages {
            parts.push(match count {
                0 => "No older messages to compact".to_owned(),
                1 => "Compacted one older message".to_owned(),
                _ => format!("Compacted {count} older messages"),
            });
        }
        if !self.files_changed.is_empty() {
            parts.push(format!(
                "Changed {} ({}{})",
                counted(self.files_changed.len(), "file"),
                self.files_changed
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                if self.files_changed.len() > 8 {
                    ", …"
                } else {
                    ""
                }
            ));
        }
        if !self.commands_run.is_empty() {
            parts.push(format!(
                "Ran {}",
                counted(self.commands_run.len(), "command")
            ));
        }
        if !self.host_actions.is_empty() {
            parts.push(format!(
                "{} ran outside the sandbox",
                counted(self.host_actions.len(), "action")
            ));
        }
        if !self.failures.is_empty() {
            parts.push(format!(
                "{} ({})",
                counted(self.failures.len(), "failure"),
                self.failures
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        self.text = parts.join(" · ");
        self
    }

    /// Structured payload folded into the durable `run-completed` event.
    pub fn event_fields(&self) -> Value {
        let mut fields = json!({
            "summary": self.text,
            "tool_call_count": self.tool_calls,
            "tool_calls": self.tool_call_list,
            "files_changed": self.files_changed,
            "commands_run": self.commands_run,
            "approvals_requested": self.approvals_requested,
            "approvals_auto_approved": self.approvals_auto_approved,
            "approvals": self.approvals,
            "host_actions": self.host_actions,
            "failures": self.failures,
        });
        if let Some(count) = self.compacted_messages {
            fields["compacted_messages"] = json!(count);
        }
        fields
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_guard_allows_retesting_after_an_edit() {
        let mut guard = LoopGuard::default();
        let test = json!({"command":"cargo test"});
        let edit = json!({"path":"a.rs"});
        for _ in 0..6 {
            assert!(matches!(guard.before("bash", &test), LoopDecision::Allow));
            assert_eq!(guard.after("bash", &test, false, "ok"), "ok");
            guard.workspace_changed();
        }
        // Repeating the edit itself is still a loop.
        for _ in 0..4 {
            guard.after("edit", &edit, false, "done");
            guard.workspace_changed();
        }
        assert!(matches!(guard.before("edit", &edit), LoopDecision::Skip));
    }

    #[test]
    fn loop_guard_warns_then_blocks_and_halts() {
        for (error, allowed) in [(false, 4), (true, 3)] {
            let mut guard = LoopGuard::default();
            let args = json!({"z": [1, 2], "a": "x"});
            for count in 1..=allowed {
                assert!(matches!(guard.before("read", &args), LoopDecision::Allow));
                let output = guard.after("read", &args, error, "same");
                assert_eq!(output.contains("harness notice"), count >= 3);
            }
            assert!(matches!(
                guard.before("read", &json!({"a": "x", "z": [1, 2]})),
                LoopDecision::Skip
            ));
            assert!(matches!(guard.before("read", &args), LoopDecision::Halt));
            assert!(matches!(
                guard.before("read", &json!({"a": "y"})),
                LoopDecision::Allow
            ));
        }
    }

    #[test]
    fn restore_repairs_an_incomplete_tool_round_without_executing_it() {
        let messages = request_messages(
            &json!("system"),
            [
                json!({"role":"user", "text":"first"}),
                json!({"role":"assistant", "text":"", "toolCalls":[{"id":"call", "name":"read", "arguments":{}}]}),
                json!({"role":"user", "text":"second"}),
                json!({"role":"user", "text":"third"}),
            ],
            false,
            &HashMap::new(),
        );
        assert_eq!(messages[3].role, "tool");
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("call"));
        assert!(
            messages[3]
                .content
                .as_str()
                .unwrap()
                .contains("Interrupted")
        );
        assert_eq!(messages[4].role, "assistant");
        assert_eq!(messages[5].content, "second\n\nthird");
    }

    #[test]
    fn followup_after_completed_tool_result_closes_the_stopped_turn() {
        let messages = request_messages(
            &json!("system"),
            [
                json!({"role":"user","text":"read"}),
                json!({"role":"assistant","text":"","toolCalls":[{"id":"a","name":"read","arguments":{}}]}),
                json!({"role":"tool","toolCallId":"a","output":"done"}),
                json!({"role":"user","text":"change direction"}),
            ],
            false,
            &HashMap::new(),
        );
        assert_eq!(messages[3].content, "done");
        assert_eq!(messages[4].role, "assistant");
        assert!(messages[4].tool_calls.is_none());
        assert_eq!(messages[5].content, "change direction");
    }

    #[test]
    fn tool_images_follow_the_entire_tool_block() {
        let images = HashMap::from([
            (
                "shot".to_string(),
                vec![ToolImage {
                    mime_type: "image/png".into(),
                    data: "AAAA".into(),
                }],
            ),
            (
                "page".to_string(),
                vec![ToolImage {
                    mime_type: "image/jpeg".into(),
                    data: "BBBB".into(),
                }],
            ),
        ]);
        let messages = request_messages(
            &json!("system"),
            [
                json!({"role":"assistant","text":"","toolCalls":[
                    {"id":"shot","name":"computer_use","arguments":{}},
                    {"id":"page","name":"doc_read","arguments":{}}
                ]}),
                json!({"role":"tool","tool":"computer_use","toolCallId":"shot","output":"Screenshot"}),
                json!({"role":"tool","tool":"doc_read","toolCallId":"page","output":"Page"}),
            ],
            false,
            &images,
        );
        assert_eq!(messages[2].tool_call_id.as_deref(), Some("shot"));
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("page"));
        assert_eq!(messages[4].role, "user");
        assert_eq!(
            messages[4].content[1]["image_url"]["url"],
            "data:image/png;base64,AAAA"
        );
        assert_eq!(
            messages[4].content[3]["image_url"]["url"],
            "data:image/jpeg;base64,BBBB"
        );
        assert_eq!(messages.len(), 5);
    }

    #[test]
    fn images_that_are_no_longer_sent_are_not_promised() {
        let shot = |id: &str| {
            [
                json!({"role":"assistant","text":"","toolCalls":[{"id":id,"name":"computer_use","arguments":{}}]}),
                json!({"role":"tool","tool":"computer_use","toolCallId":id,"output":"Done. The screenshot is attached."}),
            ]
        };
        let images = HashMap::from([(
            "new".to_string(),
            vec![ToolImage {
                mime_type: "image/png".into(),
                data: "AAAA".into(),
            }],
        )]);
        let mut transcript = vec![
            json!({"role":"user","text":"look","images":["a","b"]}),
            json!({"role":"assistant","text":"ok"}),
            json!({"role":"user","text":"this one","images":["c"]}),
            json!({"role":"assistant","text":"ok"}),
            json!({"role":"user","text":"go on"}),
        ];
        transcript.extend(shot("old"));
        transcript.extend(shot("new"));
        let messages = request_messages(&json!("system"), transcript, false, &images);
        let first = messages[1].content.as_str().unwrap();
        assert!(
            first.starts_with("look") && first.contains("2 images"),
            "{first}"
        );
        assert_eq!(messages[3].content[1]["image_url"]["url"], "c");
        assert_eq!(messages[5].content, "go on");
        assert_eq!(
            messages[7].content,
            "Done. The screenshot is no longer shown."
        );
        assert_eq!(messages[9].content, "Done. The screenshot is attached.");
    }

    #[test]
    fn context_surrounding_an_image_stays_in_one_user_turn() {
        let messages = request_messages(
            &json!("system"),
            [
                json!({"role":"system","text":"before"}),
                json!({"role":"user","text":"inspect","images":["photo"]}),
                json!({"role":"system","text":"after"}),
            ],
            false,
            &HashMap::new(),
        );
        assert_eq!(messages.len(), 2);
        let parts = &messages[1].content;
        assert_eq!(parts[0]["text"], "[context] before");
        assert_eq!(parts[1]["text"], "inspect");
        assert_eq!(parts[2]["image_url"]["url"], "photo");
        assert_eq!(parts[3]["text"], "[context] after");
    }

    #[test]
    fn summary_uses_observed_actions_and_deduplicates_paths_and_commands() {
        let mut summary = RunSummary::default();
        for _ in 0..2 {
            summary.observe(
                "tool-started",
                &json!({"tool":"shell_run","args":{"command":"ls"}}),
            );
            summary.observe(
                "tool-completed",
                &json!({"tool":"write","changedPaths":["a"],"environment":"host"}),
            );
        }
        summary.observe(
            "tool-failed",
            &json!({"tool":"read","denied":true,"error":"not allowed"}),
        );
        assert_eq!(summary.commands_run, ["ls"]);
        assert_eq!(summary.files_changed, ["a"]);
        assert_eq!(summary.host_actions, ["write (host)", "write (host)"]);
        assert_eq!(summary.failures, ["read: refused"]);
        let finished = summary.finish();
        let fields = finished.event_fields();
        assert_eq!(fields["tool_call_count"], 1);
        assert_eq!(fields["files_changed"], json!(["a"]));
        assert_eq!(fields["commands_run"], json!(["ls"]));
        assert_eq!(fields["host_actions"].as_array().unwrap().len(), 2);
        assert_eq!(fields["failures"], json!(["read: refused"]));
        assert!(
            fields["summary"]
                .as_str()
                .unwrap()
                .contains("Changed 1 file")
        );
    }

    #[test]
    fn summary_tracks_tool_calls_and_auto_approvals() {
        let mut summary = RunSummary::default();
        summary.observe(
            "tool-call-proposed",
            &json!({"toolCallId":"c1","tool":"bash","args":{"command":"ls"},"environment":"sandbox"}),
        );
        summary.observe(
            "tool-started",
            &json!({"toolCallId":"c1","tool":"bash","args":{"command":"ls"},"environment":"sandbox"}),
        );
        summary.observe(
            "approval-required",
            &json!({"toolCallId":"c1","approval":{"id":"a1","tool":"bash"}}),
        );
        summary.observe(
            "approval-reviewed",
            &json!({"toolCallId":"c1","approvalId":"a1","phase":"approved","decision":"auto_approved","autoApproved":true,"reason":"safe"}),
        );
        summary.observe(
            "approval-resolved",
            &json!({"toolCallId":"c1","approvalId":"a1","status":"approved","decidedBy":"model-review"}),
        );
        summary.observe(
            "tool-completed",
            &json!({"toolCallId":"c1","tool":"bash","environment":"host","changedPaths":["x"]}),
        );
        let fields = summary.finish().event_fields();
        assert_eq!(fields["tool_call_count"], 1);
        assert_eq!(fields["tool_calls"][0]["status"], "completed");
        assert_eq!(fields["approvals_requested"], 1);
        assert_eq!(fields["approvals_auto_approved"], 1);
        assert_eq!(fields["approvals"][1]["auto_approved"], true);
        assert_eq!(fields["approvals"][1]["reason"], "safe");
    }

    #[test]
    fn summary_merges_proposed_and_started_tool_calls_without_call_id() {
        let mut summary = RunSummary::default();
        summary.observe(
            "tool-call-proposed",
            &json!({"tool":"bash","args":{"command":"pwd"}}),
        );
        summary.observe(
            "tool-started",
            &json!({"tool":"bash","args":{"command":"pwd"}}),
        );
        summary.observe("tool-completed", &json!({"tool":"bash"}));
        let fields = summary.finish().event_fields();
        assert_eq!(fields["tool_call_count"], 1);
        assert_eq!(fields["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(fields["tool_calls"][0]["status"], "completed");
    }
}
