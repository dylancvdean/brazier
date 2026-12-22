use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{llama::AccumulatedToolCall, tool_registry::parse_json_arguments};

const THINK_TAGS: &[(&str, &str)] = &[
    ("<think>", "</think>"),
    ("<thought>", "</thought>"),
    ("<|thought|>", "<|/thought|>"),
];
const TOOL_TAGS: &[&str] = &[
    "<tool_call>",
    "<function=",
    "[TOOL_CALLS]",
    "<|start|>assistant<|channel|>commentary",
    "<|channel|>commentary",
];

#[derive(Default)]
pub(crate) struct Splitter {
    backend_reasoning: bool,
    close: Option<&'static str>,
    strip_newlines: bool,
    saw_text: bool,
    pending: String,
    held: Option<String>,
}

impl Splitter {
    pub fn backend_reasoning(&mut self) {
        self.backend_reasoning = true;
    }

    pub fn push(&mut self, text: &str) -> Vec<(&'static str, String)> {
        if let Some(held) = &mut self.held {
            held.push_str(text);
            return Vec::new();
        }
        self.pending.push_str(text);
        let mut output = Vec::new();
        loop {
            if let Some(close) = self.close {
                if let Some(index) = self.pending.find(close) {
                    self.drain(index, "reasoning", &mut output);
                    self.pending.drain(..close.len());
                    self.close = None;
                    self.strip_newlines = !self.saw_text;
                    continue;
                }
                let hold = trailing_prefix(&self.pending, [close]);
                self.drain(self.pending.len() - hold, "reasoning", &mut output);
                break;
            }
            if self.strip_newlines {
                let skip = self.pending.len() - self.pending.trim_start_matches(['\r', '\n']).len();
                self.pending.drain(..skip);
                if self.pending.is_empty() {
                    break;
                }
                self.strip_newlines = false;
            }
            let markers = TOOL_TAGS.iter().map(|marker| (*marker, None)).chain(
                THINK_TAGS
                    .iter()
                    .filter(|_| !self.backend_reasoning)
                    .map(|(open, close)| (*open, Some(*close))),
            );
            if let Some((index, marker, close)) = markers
                .clone()
                .filter_map(|(marker, close)| self.pending.find(marker).map(|i| (i, marker, close)))
                .min_by_key(|&(index, _, _)| index)
            {
                self.drain(index, "text", &mut output);
                if close.is_some() {
                    self.pending.drain(..marker.len());
                    self.close = close;
                } else {
                    self.held = Some(std::mem::take(&mut self.pending));
                    break;
                }
            } else {
                let hold = trailing_prefix(&self.pending, markers.map(|(marker, _)| marker));
                self.drain(self.pending.len() - hold, "text", &mut output);
                break;
            }
        }
        output
    }

    fn drain(
        &mut self,
        len: usize,
        channel: &'static str,
        output: &mut Vec<(&'static str, String)>,
    ) {
        if len != 0 {
            self.saw_text |= channel == "text";
            output.push((channel, self.pending.drain(..len).collect()));
        }
    }

    pub fn finish(mut self) -> (Option<(&'static str, String)>, String) {
        let remaining = (!self.pending.is_empty()).then(|| {
            (
                if self.close.is_some() {
                    "reasoning"
                } else {
                    "text"
                },
                std::mem::take(&mut self.pending),
            )
        });
        (remaining, self.held.unwrap_or_default())
    }
}

fn trailing_prefix<'a>(text: &str, markers: impl IntoIterator<Item = &'a str>) -> usize {
    markers
        .into_iter()
        .flat_map(|marker| (1..marker.len()).filter(move |&len| text.ends_with(&marker[..len])))
        .max()
        .unwrap_or(0)
}

pub(crate) fn logical_name(raw: &str, enabled: &[&str]) -> String {
    let raw = raw.trim();
    if enabled.contains(&raw) {
        return raw.into();
    }
    let name = raw.strip_prefix("functions.").unwrap_or(raw);
    if enabled.contains(&name) {
        return name.into();
    }
    let lower = name.to_ascii_lowercase();
    let alias = match lower.as_str() {
        "read_file" | "view_file" => "read",
        "write_file" | "create_file" => "write",
        "edit_file" | "str_replace_editor" | "replace_in_file" => "edit",
        "list_dir" => "ls",
        "sh" | "run_command" | "execute_command" => "bash",
        "ripgrep" | "search_files" => "grep",
        "find_files" | "glob" => "find",
        "fs_edit" => "edit",
        "shell_run" | "fs_search" => return raw.into(),
        other => crate::agent_types::canonical_tool_name(other),
    };
    if enabled.contains(&alias) {
        alias.into()
    } else {
        name.into()
    }
}

pub(crate) fn repair_arguments(name: &str, arguments: &str, schema: &Value) -> Option<Value> {
    let raw = parse_json_arguments(arguments).ok()?;
    if name.starts_with("mcp/") {
        return raw.is_object().then_some(raw);
    }
    let raw = crate::tool_registry::unwrap_builtin_argument_wrappers(raw);
    let Some(properties) = schema["properties"].as_object() else {
        return raw.is_object().then_some(raw);
    };
    let mut arguments = raw.as_object()?.clone();
    if name == "edit" && !arguments.contains_key("edits") {
        let old = arguments
            .get("oldText")
            .or_else(|| arguments.get("old_string"))
            .or_else(|| arguments.get("old_text"));
        let new = arguments
            .get("newText")
            .or_else(|| arguments.get("new_string"))
            .or_else(|| arguments.get("new_text"));
        if let (Some(old), Some(new)) = (old.and_then(Value::as_str), new.and_then(Value::as_str)) {
            arguments.insert("edits".into(), json!([{ "oldText": old, "newText": new }]));
        }
    }
    for (key, shape) in properties {
        if !arguments.contains_key(key) {
            let aliases: &[&str] = match key.as_str() {
                "path" => &[
                    "file",
                    "file_path",
                    "filepath",
                    "filename",
                    "directory",
                    "dir",
                    "target",
                ],
                "content" => &["text", "contents", "data"],
                "command" => &["cmd", "script"],
                "pattern" => &["regex", "query", "glob"],
                "offset" => &["start_line", "startLine", "start"],
                "limit" => &["max_results", "max_lines", "maxResults", "maxLines"],
                _ => &[],
            };
            if let Some(value) = aliases
                .iter()
                .find_map(|alias| arguments.get(*alias))
                .cloned()
            {
                arguments.insert(key.clone(), value);
            }
        }
        let Some(value) = arguments.get_mut(key) else {
            continue;
        };
        if let Some(candidate) = value.as_str().and_then(|actual| {
            shape["enum"].as_array()?.iter().find(|item| {
                item.as_str()
                    .is_some_and(|item| item.eq_ignore_ascii_case(actual.trim()))
            })
        }) {
            *value = candidate.clone();
        }
        match shape["type"].as_str() {
            Some("boolean") => match (value.as_str(), value.as_i64()) {
                (Some("true" | "True"), _) | (_, Some(1)) => *value = json!(true),
                (Some("false" | "False"), _) | (_, Some(0)) => *value = json!(false),
                _ => {}
            },
            Some("integer" | "number") => {
                if let Some(number) = value
                    .as_str()
                    .and_then(|text| serde_json::from_str::<serde_json::Number>(text.trim()).ok())
                {
                    *value = Value::Number(number);
                }
            }
            // Models often send a nested value as a string of JSON.
            Some(kind @ ("array" | "object"))
                if value
                    .as_str()
                    .and_then(|text| serde_json::from_str::<Value>(text.trim()).ok())
                    .is_some_and(|nested| match kind {
                        "array" => nested.is_array(),
                        _ => nested.is_object(),
                    }) =>
            {
                *value = value
                    .as_str()
                    .and_then(|text| serde_json::from_str(text.trim()).ok())
                    .unwrap_or_default();
            }
            Some("array") if !value.is_array() && !value.is_null() => *value = json!([value]),
            Some("string") if value.is_boolean() || value.is_number() => {
                *value = json!(value.to_string())
            }
            _ => {}
        }
    }
    if schema["additionalProperties"] == false {
        arguments.retain(|key, _| properties.contains_key(key));
    }
    Some(Value::Object(arguments))
}

/// What the model is told when its arguments could not be read: what was wrong
/// with them, that nothing ran, and which fields the tool needs.
pub(crate) fn argument_error(name: &str, arguments: &str, schema: &Value) -> String {
    let problem = match serde_json::from_str::<Value>(arguments.trim()) {
        Ok(_) => "were not a JSON object".to_owned(),
        Err(_) if arguments.trim().is_empty() => "were empty".to_owned(),
        Err(error) if error.is_eof() => {
            "were cut off before the JSON ended. If they are long, do the work in smaller calls"
                .to_owned()
        }
        Err(error) => format!("were not valid JSON ({error})"),
    };
    let required: Vec<_> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|field| format!("`{field}`"))
        .collect();
    let fields = if required.is_empty() {
        String::new()
    } else {
        format!(" Required fields: {}.", required.join(", "))
    };
    format!(
        "The arguments for `{name}` {problem}. Nothing was run. Call the tool again with one JSON object.{fields}"
    )
}

pub(crate) fn extract(mut remaining: &str, enabled: &[&str]) -> (String, Vec<AccumulatedToolCall>) {
    let mut visible = String::new();
    let mut calls = Vec::new();
    while let Some((index, marker)) = TOOL_TAGS
        .iter()
        .chain(["\x60\x60\x60"].iter())
        .filter_map(|marker| remaining.find(marker).map(|i| (i, *marker)))
        .min_by_key(|&(index, _)| index)
    {
        visible.push_str(&remaining[..index]);
        remaining = &remaining[index + marker.len()..];
        let parsed = match marker {
            "<tool_call>" => remaining
                .split_once("</tool_call>")
                .and_then(|(body, tail)| {
                    if let Some((head, body)) = body
                        .trim()
                        .strip_prefix("<function=")
                        .and_then(|body| body.split_once('>'))
                    {
                        Some((tail, xml_call(head, body.split_once("</function>")?.0)))
                    } else {
                        Some((tail, json_calls(serde_json::from_str(body.trim()).ok()?)))
                    }
                }),
            "<function=" => xml_segment(remaining),
            "[TOOL_CALLS]" => mistral_segment(remaining),
            "\x60\x60\x60" => remaining
                .split_once("\x60\x60\x60")
                .and_then(|(body, tail)| {
                    let body = body.trim_start();
                    let body = ["json", "tool_call", "tool"]
                        .iter()
                        .find_map(|lang| body.strip_prefix(lang))
                        .unwrap_or(body);
                    let value: Value = serde_json::from_str(body.trim()).ok()?;
                    let items = value
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or(std::slice::from_ref(&value));
                    let allowed = [
                        "id",
                        "type",
                        "name",
                        "tool",
                        "function",
                        "arguments",
                        "parameters",
                        "args",
                    ];
                    if items.iter().any(|item| {
                        item.as_object().is_none_or(|map| {
                            map.keys().any(|key| !allowed.contains(&key.as_str()))
                        })
                    }) {
                        return None;
                    }
                    let values = json_calls(value);
                    values
                        .iter()
                        .all(|(name, _)| enabled.contains(&logical_name(name, enabled).as_str()))
                        .then_some((tail, values))
                }),
            _ => harmony_segment(remaining),
        };
        if let Some((tail, items)) = parsed.filter(|(_, items)| !items.is_empty()) {
            remaining = tail;
            for (name, args) in items {
                calls.push(AccumulatedToolCall {
                    id: format!("call_text_{}", Uuid::new_v4().simple()),
                    name,
                    arguments: args.to_string(),
                });
            }
        } else {
            visible.push_str(marker);
        }
    }
    visible.push_str(remaining);
    (visible, calls)
}

type TextCalls = Vec<(String, Value)>;

fn json_calls(value: Value) -> TextCalls {
    let items = match value {
        Value::Array(items) => items,
        item => vec![item],
    };
    // A malformed entry must not silently turn a batch into a different set of actions.
    items
        .into_iter()
        .map(|item| {
            let name = item
                .pointer("/function/name")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("tool"))?
                .as_str()?;
            let arguments = item
                .pointer("/function/arguments")
                .or_else(|| item.get("arguments"))
                .or_else(|| item.get("parameters"))
                .or_else(|| item.get("args"));
            let arguments = match arguments {
                Some(Value::String(value)) => parse_json_arguments(value).ok()?,
                Some(value) => value.clone(),
                None => json!({}),
            };
            (!name.trim().is_empty()).then(|| (name.to_owned(), arguments))
        })
        .collect::<Option<TextCalls>>()
        .unwrap_or_default()
}

fn xml_segment(text: &str) -> Option<(&str, TextCalls)> {
    let (name, body) = text.split_once('>')?;
    let (body, tail) = body.split_once("</function>")?;
    Some((tail, xml_call(name, body)))
}

fn xml_call(name: &str, mut body: &str) -> TextCalls {
    let mut arguments = Map::new();
    while let Some((_, rest)) = body.split_once("<parameter=") {
        let Some((key, tail)) = rest.split_once('>') else {
            return Vec::new();
        };
        let Some((value, remainder)) = tail.split_once("</parameter>") else {
            return Vec::new();
        };
        if value.contains("<parameter=") {
            return Vec::new();
        }
        let value = value
            .strip_prefix("\r\n")
            .or_else(|| value.strip_prefix('\n'))
            .unwrap_or(value);
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix('\n'))
            .unwrap_or(value);
        let parsed: Value = serde_json::from_str(value.trim()).unwrap_or(Value::Null);
        let value = if parsed.is_array() || parsed.is_object() {
            parsed
        } else {
            json!(value)
        };
        arguments.insert(key.trim().trim_matches(['\'', '"']).into(), value);
        body = remainder;
    }
    vec![(
        name.trim().trim_matches(['\'', '"']).into(),
        Value::Object(arguments),
    )]
}

fn mistral_segment(text: &str) -> Option<(&str, TextCalls)> {
    let text = text.trim_start();
    if text.starts_with('[') {
        let (value, tail) = read_json_prefix(text)?;
        Some((tail, json_calls(value)))
    } else {
        let (name, rest) = text.split_once("[ARGS]")?;
        let name = name.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
        {
            return None;
        }
        let (value, tail) = read_json_prefix(rest.trim_start())?;
        value
            .is_object()
            .then(|| (tail, vec![(name.into(), value)]))
    }
}

fn harmony_segment(text: &str) -> Option<(&str, TextCalls)> {
    let (target, payload) = text
        .trim_start()
        .strip_prefix("to=")?
        .split_once("<|message|>")?;
    let name = target.split_whitespace().next()?.split(':').next()?;
    let (value, tail) = read_json_prefix(payload.trim_start())?;
    let tail = ["<|call|>", "<|end|>", "<|return|>"]
        .iter()
        .find_map(|token| tail.trim_start().strip_prefix(token))
        .unwrap_or(tail);
    value
        .is_object()
        .then(|| (tail, vec![(name.into(), value)]))
}

fn read_json_prefix(text: &str) -> Option<(Value, &str)> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    Some((value, &text[stream.byte_offset()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_fragmented_reasoning_and_holds_raw_tool_markup() {
        for (open, close) in THINK_TAGS {
            let input = format!(
                "{open}a plan{close}\nVisible ✓<tool_call>{}</tool_call>",
                r#"{"name":"read_file","arguments":{"path":"a"}}"#
            );
            let mut split = Splitter::default();
            let mut visible = String::new();
            let mut reasoning = String::new();
            for ch in input.chars() {
                for (channel, delta) in split.push(&ch.to_string()) {
                    if channel == "text" {
                        visible.push_str(&delta);
                    } else {
                        reasoning.push_str(&delta);
                    }
                }
            }
            let (rest, held) = split.finish();
            assert!(rest.is_none());
            assert_eq!(visible, "Visible ✓");
            assert_eq!(reasoning, "a plan");
            assert_eq!(extract(&held, &["read"]).1[0].name, "read_file");
        }
        let mut structured = Splitter::default();
        structured.backend_reasoning();
        assert_eq!(
            structured.push("<think>literal</think>"),
            [("text", "<think>literal</think>".into())]
        );
    }

    #[test]
    fn malformed_tool_output_stays_visible_without_partial_calls() {
        for snippet in [
            r#"[TOOL_CALLS] [{"name":"read"}, {"arguments":{}}]"#,
            r#"<tool_call>[{"name":"read"},{"name":"write","arguments":"{"}]</tool_call>"#,
            "<function=read><parameter=path>a</parameter><parameter=limit>3</function>",
            "<function=read><parameter=path>a<parameter=limit>3</parameter></function>",
        ] {
            let (visible, calls) = extract(snippet, &["read", "write"]);
            assert!(calls.is_empty(), "{snippet}");
            assert_eq!(visible, snippet);
        }
    }

    #[test]
    fn text_tool_calls_get_distinct_ids_in_separate_rounds() {
        let snippet = r#"<tool_call>{"name":"read","arguments":{"path":"a"}}</tool_call>"#;
        let (_, first) = extract(snippet, &["read"]);
        let (_, second) = extract(snippet, &["read"]);
        assert_ne!(first[0].id, second[0].id);
    }

    #[test]
    fn supports_xml_harmony_mistral_and_fenced_dialects() {
        for snippet in [
            r#"<tool_call><function=read><parameter=path>a</parameter></function></tool_call>"#,
            r#"<function=read><parameter=path>a</parameter></function>"#,
            r#"<|start|>assistant<|channel|>commentary to=functions.read <|constrain|>json<|message|>{"path":"a"}<|call|>"#,
            r#"[TOOL_CALLS] [{"name":"read","arguments":{"path":"a","options":[[1],2]}}]"#,
            r#"[TOOL_CALLS]read[ARGS]{"path":"a"}"#,
            "\x60\x60\x60json\n{\"name\":\"read\",\"arguments\":{\"path\":\"a\"}}\n\x60\x60\x60",
        ] {
            let (visible, calls) = extract(snippet, &["read"]);
            assert!(visible.is_empty(), "{snippet}: {visible}");
            assert_eq!(calls.len(), 1, "{snippet}");
            assert_eq!(logical_name(&calls[0].name, &["read"]), "read");
            assert_eq!(
                serde_json::from_str::<Value>(&calls[0].arguments).unwrap()["path"],
                "a"
            );
        }
    }

    #[test]
    fn nested_json_sent_as_text_is_read_as_json() {
        let schema = json!({"properties":{
            "edits":{"type":"array"},"options":{"type":"object"},"tags":{"type":"array"}
        }});
        let input = json!({
            "edits": r#"[{"oldText":"a","newText":"b"}]"#,
            "options": r#"{"deep":true}"#,
            "tags": "one"
        });
        assert_eq!(
            repair_arguments("edit", &input.to_string(), &schema).unwrap(),
            json!({"edits":[{"oldText":"a","newText":"b"}],"options":{"deep":true},"tags":["one"]})
        );
    }

    #[test]
    fn an_argument_error_says_what_was_wrong_and_what_is_needed() {
        let schema = json!({"required":["path","edits"]});
        let cut = argument_error("edit", r#"{"path":"a","edits":[{"old"#, &schema);
        assert!(
            cut.contains("cut off") && cut.contains("`path`, `edits`"),
            "{cut}"
        );
        let empty = argument_error("edit", "", &schema);
        assert!(empty.contains("were empty"), "{empty}");
        let list = argument_error("edit", "[1]", &schema);
        assert!(list.contains("not a JSON object"), "{list}");
        let broken = argument_error("edit", "{path: a}", &schema);
        assert!(broken.contains("not valid JSON ("), "{broken}");
    }

    #[test]
    fn repairs_bundled_arguments_but_does_not_rewrite_mcp_inputs_or_disabled_names() {
        let schema = json!({"additionalProperties":false,"properties":{
            "path":{"type":"string"},"limit":{"type":"integer"},"flag":{"type":"boolean"}
        }});
        let input = r#"{"args":{"file_path":"a","max_results":"3","flag":"True","ignored":0}}"#;
        assert_eq!(
            repair_arguments("read", input, &schema).unwrap(),
            json!({"path":"a","limit":3,"flag":true})
        );
        assert_eq!(
            repair_arguments("mcp/demo/remote", input, &schema).unwrap(),
            serde_json::from_str::<Value>(input).unwrap()
        );
        assert_eq!(logical_name("functions.read_file", &["write"]), "read_file");
    }
}
