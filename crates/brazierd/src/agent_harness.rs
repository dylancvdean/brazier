use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{agent_types::ToolImage, types::OpenAiMessage};

pub(crate) mod compaction;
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
        "qwq",
        "devstral",
        "glm-4",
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
        "llama-3.3",
        "llama-4",
        "minimax",
        "nemotron",
        "phi-4",
        "smollm3",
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

#[cfg(test)]
#[test]
fn parallel_tools_are_bounded_by_model_capability_and_effect_barriers() {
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
    outcomes: HashMap<(String, bool, u64), u32>,
    latest: HashMap<String, u32>,
    error_streak: Option<((String, bool, u64), u32)>,
    blocked: HashSet<String>,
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
        let count = self.outcomes.entry(outcome.clone()).or_default();
        *count += 1;
        self.latest.insert(key, *count);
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
        if *count < 3 {
            output.to_owned()
        } else {
            format!(
                "{output}\n\n[harness notice: `{tool}` has returned the same {} {count} times. Do not repeat this call.]",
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
    let mut messages = vec![message("system", system.clone())];
    let mut outstanding: Vec<(String, String)> = Vec::new();
    let mut deferred_images = Vec::new();
    for (index, entry) in transcript.into_iter().enumerate() {
        let role = entry["role"].as_str().unwrap_or_default();
        if role != "tool" {
            settle_outstanding(&mut messages, &mut outstanding);
            messages.append(&mut deferred_images);
        }
        match role {
            "user" => {
                let text = entry["text"].as_str().unwrap_or_default();
                if Some(index) == last_user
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
                    messages.push(message("user", json!(parts)));
                } else {
                    push_user_text(&mut messages, text);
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
                    let mut tool = message("tool", entry["output"].clone());
                    tool.tool_call_id = Some(id.to_owned());
                    messages.push(tool);
                    if let Some(images) = tool_images.get(id).filter(|images| !images.is_empty()) {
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
                        deferred_images.push(message("user", json!(parts)));
                    }
                } else {
                    settle_outstanding(&mut messages, &mut outstanding);
                    messages.append(&mut deferred_images);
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
    messages.append(&mut deferred_images);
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

fn push_user_text(messages: &mut Vec<OpenAiMessage>, text: &str) {
    if let Some(previous) = messages.last_mut()
        && previous.role == "user"
        && let Some(prior) = previous.content.as_str()
    {
        previous.content = json!(format!("{prior}\n\n{text}"));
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
    files_changed: Vec<String>,
    commands_run: Vec<String>,
    tool_calls: usize,
    failures: Vec<String>,
    host_actions: Vec<String>,
    approvals_requested: usize,
    approvals_auto_approved: usize,
    text: String,
}

impl RunSummary {
    pub fn observe(&mut self, kind: &str, event: &Value) {
        let tool = event["tool"].as_str().unwrap_or_default();
        match kind {
            "tool-call-proposed" => self.tool_calls += 1,
            "approval-required" => self.approvals_requested += 1,
            "approval-reviewed" if event["phase"] == "approved" => {
                self.approvals_auto_approved += 1
            }
            "tool-started" if matches!(tool, "bash" | "shell_run" | "shell_start") => {
                if let Some(command) = event["args"]["command"].as_str()
                    && !command.is_empty()
                    && !self.commands_run.iter().any(|prior| prior == command)
                {
                    self.commands_run.push(command.to_owned());
                }
            }
            "tool-completed" => {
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
        if !self.files_changed.is_empty() {
            parts.push(format!(
                "Changed {} file(s): {}{}",
                self.files_changed.len(),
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
            parts.push(format!("Ran {} command(s)", self.commands_run.len()));
        }
        if !self.host_actions.is_empty() {
            parts.push(format!(
                "{} action(s) ran outside the sandbox",
                self.host_actions.len()
            ));
        }
        if !self.failures.is_empty() {
            parts.push(format!(
                "{} failure(s): {}",
                self.failures.len(),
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(messages[4].content, "second\n\nthird");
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
            messages[5].content[1]["image_url"]["url"],
            "data:image/jpeg;base64,BBBB"
        );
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
    }
}
