//! Unified tool definitions and execution for bundled and MCP tools.

use std::path::Path;

use reqwest::Client;
use serde_json::{Value, json};

use crate::{harmony, mcp, memory_tools, memory_tools::MemoryTools, tools::ToolInvocation};

pub struct ToolContext<'a> {
    pub data_dir: &'a Path,
    pub http: &'a Client,
    /// Image blobs already in this conversation, newest last. Generation tools
    /// use these for image-to-video and image-to-image, so a user can attach a
    /// photo and ask the model to animate it.
    pub images: Vec<ConversationImage>,
    /// Document blobs the model may pass to `doc_read`, oldest first.
    pub documents: Vec<ConversationDocument>,
    /// Every blob the conversation names or a tool of this turn produced. A
    /// tool resolves an explicit blob hash only against these, so a model
    /// cannot be talked into reading a blob the conversation never held.
    pub known_blobs: Vec<String>,
    /// The host's memory store, when this turn uses memory.
    pub memory: Option<MemoryTools>,
}

/// An image the model can refer to when calling a generation tool.
#[derive(Debug, Clone)]
pub struct ConversationImage {
    pub sha256: String,
    pub mime_type: String,
}

/// A document attachment available to `doc_read`.
#[derive(Debug, Clone)]
pub struct ConversationDocument {
    pub sha256: String,
    pub mime_type: String,
    pub name: String,
}

/// Collect image attachments from a request's messages, oldest first.
pub fn conversation_images(
    request: &crate::types::ChatCompletionRequest,
) -> Vec<ConversationImage> {
    let mut images = Vec::new();
    for message in &request.messages {
        let serde_json::Value::Array(parts) = &message.content else {
            continue;
        };
        for part in parts {
            let Some(blob) = part.get("brazier_blob") else {
                continue;
            };
            let mime = blob
                .get("mime_type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if !mime.starts_with("image/") {
                continue;
            }
            if let Some(sha256) = blob.get("sha256").and_then(serde_json::Value::as_str) {
                images.push(ConversationImage {
                    sha256: sha256.to_owned(),
                    mime_type: mime.to_owned(),
                });
            }
        }
    }
    images
}

/// Collect every blob a request names: attachment parts, and the
/// `brazier_blob:<sha256>` form tool results and notices are written in.
pub fn conversation_blob_ids(request: &crate::types::ChatCompletionRequest) -> Vec<String> {
    const MARKER: &str = "brazier_blob:";
    let mut ids = Vec::new();
    for message in &request.messages {
        if let serde_json::Value::Array(parts) = &message.content {
            ids.extend(parts.iter().filter_map(|part| {
                part.pointer("/brazier_blob/sha256")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_ascii_lowercase)
            }));
        }
        let mut text = message.content.to_string();
        if let Some(calls) = &message.tool_calls {
            text.push_str(&calls.to_string());
        }
        let mut rest = text.as_str();
        while let Some(index) = rest.find(MARKER) {
            rest = &rest[index + MARKER.len()..];
            let digest: String = rest
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .take(64)
                .collect();
            if digest.len() == 64 {
                ids.push(digest.to_ascii_lowercase());
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// Collect PDF / Office attachments the model can read with `doc_read`.
pub fn conversation_documents(
    request: &crate::types::ChatCompletionRequest,
) -> Vec<ConversationDocument> {
    let mut documents = Vec::new();
    for message in &request.messages {
        let serde_json::Value::Array(parts) = &message.content else {
            continue;
        };
        for part in parts {
            let Some(blob) = part.get("brazier_blob") else {
                continue;
            };
            let mime = blob
                .get("mime_type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let name = blob
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("document");
            if !crate::documents::is_supported_document(mime, name) {
                continue;
            }
            if let Some(sha256) = blob.get("sha256").and_then(serde_json::Value::as_str) {
                documents.push(ConversationDocument {
                    sha256: sha256.to_owned(),
                    mime_type: mime.to_owned(),
                    name: name.to_owned(),
                });
            }
        }
    }
    documents
}

/// Merge bundled, request, and MCP tool definitions into one OpenAI-style array.
pub fn merge_definitions(
    data_dir: &Path,
    request: &crate::types::ChatCompletionRequest,
    harmony: bool,
) -> Option<Value> {
    if !request.tools_active() {
        return None;
    }

    let mut defs: Vec<Value> = Vec::new();
    let tools_on = request.builtin_tools.unwrap_or(false);

    if tools_on {
        let def_name = |def: &Value| {
            def.pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        if let Some(items) = crate::tools::definitions_for(data_dir).as_array() {
            for item in items {
                if request.tool_name_allowed(&def_name(item)) {
                    defs.push(item.clone());
                }
            }
        }
        for server in mcp::enabled_servers(data_dir) {
            for tool in &server.tools {
                let def = mcp::tool_to_openai(&server.id, tool);
                if request.tool_name_allowed(&def_name(&def)) {
                    defs.push(def);
                }
            }
        }
    }

    if request.brazier_memory.is_some() {
        // Governed by the memory setting, not by the tool choices.
        defs.extend(memory_tools::definitions());
    }

    if let Some(custom) = &request.tools {
        match custom {
            Value::Array(items) => defs.extend(items.iter().cloned()),
            other => defs.push(other.clone()),
        }
    }

    if defs.is_empty() {
        None
    } else {
        Some(Value::Array(
            defs.iter()
                .map(|def| harmony::adapt_tool_definition(def, harmony))
                .collect(),
        ))
    }
}

pub fn tools_enabled(
    data_dir: &Path,
    request: &crate::types::ChatCompletionRequest,
    harmony: bool,
) -> bool {
    merge_definitions(data_dir, request, harmony).is_some()
}

pub fn can_execute(ctx: &ToolContext<'_>, name: &str) -> bool {
    let logical = harmony::logical_tool_name(name);
    crate::tools::is_builtin(&logical)
        || mcp::parse_tool_name(&logical).is_some()
        // Without memory a client may still declare tools of these names and run them itself.
        || (ctx.memory.is_some() && memory_tools::is_memory_tool(&logical))
}

const THINK_TAG_PAIRS: &[(&str, &[&str])] = &[
    ("<think>", &["</think>"]),
    ("<thought>", &["</thought>"]),
    ("<|thought|>", &["<|/thought|>", "</|thought|>"]),
];

/// Strip inline reasoning blocks (`<think>...</think>`, `<thought>...</thought>`,
/// `<|thought|>...</|thought|>` / `<|/thought|>`) from model output, including
/// an unclosed trailing reasoning block when generation stopped mid-thought.
pub fn strip_think_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let next = THINK_TAG_PAIRS
            .iter()
            .filter_map(|&(open, closes)| lower.find(open).map(|idx| (idx, open.len(), closes)))
            .min_by_key(|&(idx, _, _)| idx);
        let Some((start, open_len, closes)) = next else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open_len..];
        let after_open_lower = &lower[start + open_len..];
        let close = closes
            .iter()
            .filter_map(|&c| after_open_lower.find(c).map(|idx| (idx, c.len())))
            .min_by_key(|&(idx, _)| idx);
        match close {
            Some((close_idx, close_len)) => {
                rest = &after_open[close_idx + close_len..];
            }
            None => {
                // Unclosed trailing reasoning block: drop the remainder.
                break;
            }
        }
    }
    out
}

/// Parse a tool-call arguments payload into JSON.
///
/// Models wrap objects in Markdown fences, prepend `<think>` blocks, append
/// commentary, double-encode a JSON string, or send a one-element array.
/// Repairing that here keeps the executor from treating the call as `null` and
/// then failing for a missing required field.
pub fn parse_json_arguments(arguments: &str) -> anyhow::Result<Value> {
    let stripped = strip_think_tags(arguments);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    let cleaned = strip_markdown_fences(trimmed);
    if let Some(value) = decode_json_value(cleaned) {
        return Ok(unwrap_encoding(value));
    }
    anyhow::bail!(
        "tool arguments were not valid JSON. Resend the call with a JSON object matching the tool schema"
    )
}

const ARGUMENT_WRAPPER_KEYS: &[&str] = &[
    "input",
    "arguments",
    "args",
    "parameters",
    "params",
    "tool_input",
    "kwargs",
];

fn decode_json_value(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Some(value);
    }
    if let Some(object) = outermost_json_object(text)
        && let Ok(value) = serde_json::from_str::<Value>(object)
    {
        return Some(value);
    }
    None
}

/// Unwrap JSON-encoding mistakes (a string of JSON, a 1-element array).
fn unwrap_encoding(value: Value) -> Value {
    let mut current = value;
    for _ in 0..3 {
        current = match current {
            Value::String(text) => match decode_json_value(text.trim()) {
                Some(parsed) => parsed,
                None => return Value::String(text),
            },
            Value::Array(mut items) if items.len() == 1 && items[0].is_object() => items.remove(0),
            other => return other,
        };
    }
    current
}

/// Unwrap `{ "parameters": { ... } }` style envelopes common from small models.
///
/// Only the bundled tools use this: an MCP server may declare `input` as a real
/// property, so the MCP client leaves the object alone.
pub fn unwrap_builtin_argument_wrappers(value: Value) -> Value {
    let Value::Object(map) = &value else {
        return value;
    };
    if map.len() == 1
        && let Some((key, inner)) = map.iter().next()
        && ARGUMENT_WRAPPER_KEYS.contains(&key.as_str())
        && inner.is_object()
    {
        return inner.clone();
    }
    value
}

fn strip_markdown_fences(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let rest = rest.trim_start();
    rest.strip_suffix("```").map(str::trim_end).unwrap_or(rest)
}

fn outermost_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then_some(&text[start..=end])
}

/// Longest a single tool call may run before the model is told it timed out.
/// Image and video generation legitimately take much longer and bound
/// themselves.
const TOOL_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

fn tool_timeout(logical_name: &str) -> Option<std::time::Duration> {
    (!matches!(logical_name, "generate_image" | "generate_video")).then_some(TOOL_CALL_TIMEOUT)
}

fn failed_invocation(
    call_id: &str,
    name: &str,
    arguments: &str,
    message: String,
) -> ToolInvocation {
    ToolInvocation {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        arguments: arguments.to_owned(),
        output: format!("Error: {message}"),
        is_error: true,
        media: Vec::new(),
    }
}

/// Run one tool call. Whatever happens inside it (an error, a panic, a hang)
/// comes back as an invocation the model can read, so the turn continues.
pub async fn execute(
    ctx: &ToolContext<'_>,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> ToolInvocation {
    let limit = tool_timeout(&harmony::logical_tool_name(name));
    guarded(
        call_id,
        name,
        arguments,
        limit,
        execute_unguarded(ctx, call_id, name, arguments),
    )
    .await
}

async fn guarded(
    call_id: &str,
    name: &str,
    arguments: &str,
    limit: Option<std::time::Duration>,
    call: impl Future<Output = ToolInvocation>,
) -> ToolInvocation {
    use futures::FutureExt;
    let call = std::panic::AssertUnwindSafe(call).catch_unwind();
    let outcome = match limit {
        Some(limit) => match tokio::time::timeout(limit, call).await {
            Ok(outcome) => outcome,
            Err(_) => {
                return failed_invocation(
                    call_id,
                    name,
                    arguments,
                    format!(
                        "the tool `{name}` did not finish within {} seconds and was stopped. \
                         Try a narrower request or continue without it.",
                        limit.as_secs()
                    ),
                );
            }
        },
        None => call.await,
    };
    outcome.unwrap_or_else(|_| {
        tracing::error!(tool = name, "tool call panicked");
        failed_invocation(
            call_id,
            name,
            arguments,
            format!("the tool `{name}` failed unexpectedly. Continue without it or try again."),
        )
    })
}

/// The tool result for a call to a name nobody offered: neither a tool this
/// daemon runs nor one the client declared in the request.
pub fn unknown_tool(
    call_id: &str,
    name: &str,
    arguments: &str,
    offered: &[String],
) -> ToolInvocation {
    let names = if offered.is_empty() {
        "Answer directly.".to_owned()
    } else {
        format!(
            "Use one of the tools you have ({}), or answer directly.",
            offered.join(", ")
        )
    };
    failed_invocation(
        call_id,
        name,
        arguments,
        format!("there is no tool named `{name}`. {names}"),
    )
}

/// Where a tool call the model made is answered.
#[derive(Debug, PartialEq, Eq)]
pub enum CallRoute {
    /// This daemon runs it.
    Host,
    /// The client declared tools of its own and answers the call.
    Client,
    /// Nobody offered that name, and no client tool could be meant.
    Unknown,
}

/// Route one call, given the names of every tool the turn offered the model.
///
/// The host runs only what was offered: a tool it could run but that the
/// turn left out (one switched off in the chat) is not run because the model
/// named it anyway.
pub fn route_call(ctx: &ToolContext<'_>, offered: &[String], name: &str) -> CallRoute {
    let logical = harmony::logical_tool_name(name);
    let was_offered = offered
        .iter()
        .any(|offered| harmony::logical_tool_name(offered) == logical);
    if was_offered && can_execute(ctx, name) {
        CallRoute::Host
    } else if offered.iter().any(|offered| !can_execute(ctx, offered)) {
        CallRoute::Client
    } else {
        CallRoute::Unknown
    }
}

/// Names of the tools a request declares. For a prepared request these are
/// all the tools the turn offers; for a client's own request, the ones it runs.
pub fn client_tool_names(request: &crate::types::ChatCompletionRequest) -> Vec<String> {
    let name = |def: &Value| {
        def.pointer("/function/name")
            .or_else(|| def.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    match &request.tools {
        Some(Value::Array(items)) => items.iter().filter_map(name).collect(),
        Some(other) => name(other).into_iter().collect(),
        None => Vec::new(),
    }
}

async fn execute_unguarded(
    ctx: &ToolContext<'_>,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> ToolInvocation {
    let logical = harmony::logical_tool_name(name);
    if let Some(memory) = &ctx.memory
        && memory_tools::is_memory_tool(&logical)
    {
        return memory_tools::execute(memory, call_id, name, arguments).await;
    }
    if crate::tools::is_builtin(&logical) {
        return crate::tools::execute_with_context(
            ctx.http,
            Some(ctx.data_dir),
            &ctx.images,
            &ctx.documents,
            &ctx.known_blobs,
            call_id,
            &logical,
            arguments,
        )
        .await;
    }
    if let Some((server_id, tool_name)) = mcp::parse_tool_name(&logical) {
        let mut invocation = mcp::call_tool(ctx.data_dir, &server_id, &tool_name, arguments).await;
        invocation.call_id = call_id.to_owned();
        invocation.name = name.to_owned();
        return invocation;
    }
    ToolInvocation {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        arguments: arguments.to_owned(),
        output: format!("Error: no server-side handler for tool `{name}`"),
        is_error: true,
        media: Vec::new(),
    }
}

pub fn combined_catalog(data_dir: &Path) -> Value {
    let mut entries: Vec<Value> = Vec::new();
    if let Some(builtin) = crate::tools::catalog_for(data_dir)
        .get("data")
        .and_then(Value::as_array)
    {
        entries.extend(builtin.iter().cloned());
    }
    if let Some(mcp_items) = mcp::catalog(data_dir).get("data").and_then(Value::as_array) {
        for server in mcp_items {
            // A turned-off server's tools are never offered to a model, so a
            // client must not list them as choices.
            if server.get("enabled").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            if let Some(tools) = server.get("tools").and_then(Value::as_array) {
                entries.extend(tools.iter().cloned());
            }
        }
    }
    json!({ "data": entries })
}

#[cfg(test)]
mod context_tests {
    use super::*;
    use crate::types::ChatCompletionRequest;

    fn request_with(parts: serde_json::Value) -> ChatCompletionRequest {
        serde_json::from_value(serde_json::json!({
            "model": "test",
            "messages": [{ "role": "user", "content": parts }]
        }))
        .expect("valid request")
    }

    fn offered(request: &ChatCompletionRequest) -> Vec<String> {
        merge_definitions(std::path::Path::new("/nonexistent"), request, false)
            .and_then(|tools| tools.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn a_memory_turn_is_offered_the_memory_tools_whatever_its_tool_choices() {
        let mut request = request_with(serde_json::json!("hi"));
        assert!(offered(&request).is_empty());

        request.brazier_memory = Some(Default::default());
        assert_eq!(offered(&request), ["save_memory", "recall_memory"]);

        request.builtin_tools = Some(true);
        request.builtin_tool_names = Some(vec!["calculator".to_owned()]);
        let names = offered(&request);
        assert!(names.contains(&"calculator".to_owned()));
        assert!(names.contains(&"save_memory".to_owned()));
        assert!(names.contains(&"recall_memory".to_owned()));
    }

    #[test]
    fn a_call_is_run_here_only_when_the_turn_offered_that_tool() {
        let http = Client::new();
        let ctx = ToolContext {
            data_dir: std::path::Path::new("/nonexistent"),
            http: &http,
            images: Vec::new(),
            documents: Vec::new(),
            known_blobs: Vec::new(),
            memory: None,
        };
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };

        let host_only = names(&["calculator"]);
        assert_eq!(route_call(&ctx, &host_only, "calculator"), CallRoute::Host);
        assert_eq!(
            route_call(&ctx, &host_only, "functions.calculator"),
            CallRoute::Host
        );
        // Switched off for this turn, or made up: answered, not run or handed on.
        assert_eq!(
            route_call(&ctx, &host_only, "web_search"),
            CallRoute::Unknown
        );
        assert_eq!(
            route_call(&ctx, &host_only, "open_file"),
            CallRoute::Unknown
        );
        assert_eq!(route_call(&ctx, &[], "web_search"), CallRoute::Unknown);

        let mixed = names(&["calculator", "open_file"]);
        assert_eq!(route_call(&ctx, &mixed, "calculator"), CallRoute::Host);
        assert_eq!(route_call(&ctx, &mixed, "open_file"), CallRoute::Client);
        assert_eq!(route_call(&ctx, &mixed, "web_search"), CallRoute::Client);
        assert_eq!(route_call(&ctx, &mixed, "made_up"), CallRoute::Client);
    }

    #[tokio::test]
    async fn memory_tools_run_on_the_host_only_in_a_memory_turn() {
        let dir = tempfile::tempdir().unwrap();
        let http = Client::new();
        let mut ctx = ToolContext {
            data_dir: dir.path(),
            http: &http,
            images: Vec::new(),
            documents: Vec::new(),
            known_blobs: Vec::new(),
            memory: None,
        };
        assert!(!can_execute(&ctx, "save_memory"));
        assert!(!can_execute(&ctx, "recall_memory"));

        let db = brazier_storage::db::Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .unwrap();
        let turn_of = |user_id: &str| crate::types::MemoryTurn {
            user_id: user_id.to_owned(),
            ..Default::default()
        };
        let ben = db.create_user("Ben", false).await.unwrap();
        ctx.memory = Some(MemoryTools {
            db: db.clone(),
            turn: turn_of("admin"),
        });
        assert!(can_execute(&ctx, "save_memory"));
        assert!(can_execute(&ctx, "recall_memory"));

        let saved = execute(&ctx, "c1", "save_memory", r#"{"memory":"Likes tea."}"#).await;
        assert!(!saved.is_error, "{}", saved.output);
        let owners = db.user("admin").list_memories().await.unwrap();
        assert_eq!(owners[0].text, "Likes tea.");

        // Another user's turn neither finds that memory nor adds to it.
        ctx.memory = Some(MemoryTools {
            db: db.clone(),
            turn: turn_of(&ben.id),
        });
        let recalled = execute(&ctx, "c2", "recall_memory", r#"{"query":"tea"}"#).await;
        assert_eq!(recalled.output, "No memories matched that search.");
        let saved = execute(&ctx, "c3", "save_memory", r#"{"memory":"Likes coffee."}"#).await;
        assert!(!saved.is_error, "{}", saved.output);
        let bens = db.user(&ben.id).list_memories().await.unwrap();
        assert_eq!(bens.len(), 1);
        assert_eq!(bens[0].text, "Likes coffee.");
        assert_eq!(db.user("admin").list_memories().await.unwrap().len(), 1);
        ctx.memory = Some(MemoryTools {
            db: db.clone(),
            turn: turn_of("admin"),
        });
        let recalled = execute(&ctx, "c4", "recall_memory", r#"{"query":"coffee"}"#).await;
        assert_eq!(recalled.output, "No memories matched that search.");

        // A turn that outlives its user's removal saves nothing.
        ctx.memory = Some(MemoryTools {
            db: db.clone(),
            turn: turn_of(&ben.id),
        });
        db.delete_user(&ben.id).await.unwrap();
        let saved = execute(&ctx, "c5", "save_memory", r#"{"memory":"Likes cocoa."}"#).await;
        assert!(saved.is_error, "{}", saved.output);
        assert!(db.user(&ben.id).list_memories().await.unwrap().is_empty());
    }

    #[test]
    fn conversation_images_are_collected_in_order_and_filtered_by_type() {
        let request = request_with(serde_json::json!([
            { "type": "text", "text": "animate this" },
            { "type": "brazier_blob", "brazier_blob": { "sha256": "aaa", "mime_type": "image/png" } },
            { "type": "brazier_blob", "brazier_blob": { "sha256": "bbb", "mime_type": "audio/wav" } },
            { "type": "brazier_blob", "brazier_blob": { "sha256": "ccc", "mime_type": "image/jpeg" } }
        ]));
        let images = conversation_images(&request);
        assert_eq!(
            images.iter().map(|i| i.sha256.as_str()).collect::<Vec<_>>(),
            ["aaa", "ccc"],
            "only images, oldest first"
        );
        // `latest` resolves to the most recent image, which is what a user
        // means by "animate the photo I just sent".
        assert_eq!(images.last().unwrap().sha256, "ccc");
    }

    #[test]
    fn a_text_only_conversation_offers_no_images() {
        let request = request_with(serde_json::json!([{ "type": "text", "text": "hello" }]));
        assert!(conversation_images(&request).is_empty());
    }

    #[test]
    fn parse_json_arguments_repairs_fences_and_trailing_prose() {
        assert_eq!(parse_json_arguments("").unwrap(), json!({}));
        assert_eq!(
            parse_json_arguments("```json\n{\"expression\":\"6*7\"}\n```").unwrap(),
            json!({ "expression": "6*7" })
        );
        assert_eq!(
            parse_json_arguments("{\"expression\":\"1+1\"} — done").unwrap(),
            json!({ "expression": "1+1" })
        );
        assert_eq!(
            parse_json_arguments("{\"parameters\":{\"expression\":\"6*7\"}}").unwrap(),
            json!({ "parameters": { "expression": "6*7" } })
        );
        assert_eq!(
            unwrap_builtin_argument_wrappers(
                parse_json_arguments("{\"parameters\":{\"expression\":\"6*7\"}}").unwrap()
            ),
            json!({ "expression": "6*7" })
        );
        assert_eq!(
            parse_json_arguments("\"{\\\"expression\\\":\\\"1+1\\\"}\"").unwrap(),
            json!({ "expression": "1+1" })
        );
        assert_eq!(
            parse_json_arguments("[{\"expression\":\"3\"}]").unwrap(),
            json!({ "expression": "3" })
        );
        assert!(parse_json_arguments("not json at all").is_err());
    }

    #[test]
    fn strip_think_tags_removes_closed_and_unclosed_reasoning_blocks() {
        assert_eq!(
            strip_think_tags("<think>{\"wrong\":1}</think>\n{\"right\":2}").trim(),
            "{\"right\":2}"
        );
        assert_eq!(
            strip_think_tags("<thought>plan {brace}</thought> answer <THINK>extra</THINK>"),
            " answer "
        );
        assert_eq!(
            strip_think_tags("<|thought|>draft</|thought|>{\"ok\":true}"),
            "{\"ok\":true}"
        );
        assert_eq!(
            strip_think_tags("<|thought|>draft<|/thought|>{\"ok\":true}"),
            "{\"ok\":true}"
        );
        assert_eq!(
            strip_think_tags("prefix <think>truncated mid-sentence {\"a\":1}"),
            "prefix "
        );
        assert_eq!(
            parse_json_arguments("<think>{\"wrong\":true}</think>\n```json\n{\"ok\":true}\n```")
                .unwrap(),
            json!({ "ok": true })
        );
    }

    #[test]
    fn conversation_documents_collect_supported_formats_only() {
        let request = request_with(serde_json::json!([
            { "type": "text", "text": "summarize" },
            { "type": "brazier_blob", "brazier_blob": {
                "sha256": "aaa", "mime_type": "application/pdf", "name": "a.pdf"
            }},
            { "type": "brazier_blob", "brazier_blob": {
                "sha256": "bbb", "mime_type": "text/plain", "name": "notes.txt"
            }},
            { "type": "brazier_blob", "brazier_blob": {
                "sha256": "ccc", "mime_type": "application/octet-stream", "name": "letter.docx"
            }}
        ]));
        let documents = conversation_documents(&request);
        assert_eq!(
            documents
                .iter()
                .map(|doc| doc.sha256.as_str())
                .collect::<Vec<_>>(),
            ["aaa", "ccc"]
        );
        assert_eq!(documents[1].name, "letter.docx");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn ok_invocation() -> ToolInvocation {
        ToolInvocation {
            call_id: "c1".into(),
            name: "t".into(),
            arguments: "{}".into(),
            output: "fine".into(),
            is_error: false,
            media: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_panicking_tool_comes_back_as_an_error_result() {
        let call = async {
            if true {
                panic!("boom");
            }
            ok_invocation()
        };
        let invocation = guarded("c1", "t", "{}", Some(TOOL_CALL_TIMEOUT), call).await;
        assert!(invocation.is_error);
        assert_eq!(invocation.call_id, "c1");
        assert!(invocation.output.contains("failed unexpectedly"));
    }

    #[tokio::test]
    async fn a_hung_tool_comes_back_as_a_timeout_result() {
        let call = async {
            std::future::pending::<()>().await;
            ok_invocation()
        };
        let limit = std::time::Duration::from_millis(50);
        let invocation = guarded("c1", "t", "{}", Some(limit), call).await;
        assert!(invocation.is_error);
        assert!(invocation.output.contains("did not finish within"));
        let passed = guarded("c1", "t", "{}", Some(limit), async { ok_invocation() }).await;
        assert!(!passed.is_error);
    }

    #[test]
    fn generation_tools_have_no_call_timeout() {
        assert_eq!(tool_timeout("generate_video"), None);
        assert_eq!(tool_timeout("web_search"), Some(TOOL_CALL_TIMEOUT));
    }

    #[test]
    fn client_tool_names_reads_both_definition_shapes() {
        let request: crate::types::ChatCompletionRequest = serde_json::from_value(json!({
            "model": "m",
            "messages": [],
            "tools": [
                { "type": "function", "function": { "name": "open_file" } },
                { "name": "flat" }
            ]
        }))
        .unwrap();
        assert_eq!(client_tool_names(&request), ["open_file", "flat"]);
        let unknown = unknown_tool("c9", "made_up", "{}", &["open_file".to_owned()]);
        assert!(unknown.is_error && unknown.output.contains("no tool named `made_up`"));
        assert!(unknown.output.contains("(open_file)"));
    }

    #[test]
    fn merge_requires_tools_active() {
        let dir = tempdir().unwrap();
        let request = crate::types::ChatCompletionRequest {
            model: "gguf:test".into(),
            messages: Vec::new(),
            stream: false,
            tools: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            seed: None,
            enable_reasoning: None,
            reasoning_budget_tokens: None,
            reasoning_effort: None,
            tool_choice: None,
            builtin_tools: None,
            builtin_tool_names: None,
            llama_slot: None,
            brazier_mode: None,
            brazier_memory: None,
            skip_profile_system_prompt: false,
            stream_options: None,
            prompt_cache_user: None,
        };
        assert!(merge_definitions(dir.path(), &request, false).is_none());
    }

    #[test]
    fn the_catalog_lists_mcp_tools_of_enabled_servers_only() {
        let dir = tempdir().unwrap();
        let server = |id: &str, enabled: bool| crate::mcp::McpServerConfig {
            id: id.into(),
            name: id.into(),
            command: "true".into(),
            url: None,
            args: Vec::new(),
            env: Default::default(),
            enabled,
            tools: vec![crate::mcp::McpToolEntry {
                name: "lookup".into(),
                description: None,
                input_schema: Value::Null,
            }],
        };
        let config = crate::mcp::McpConfig {
            servers: vec![server("on", true), server("off", false)],
        };
        std::fs::write(
            crate::mcp::config_path(dir.path()),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let catalog = combined_catalog(dir.path());
        let names: Vec<&str> = catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"mcp/on/lookup"), "{names:?}");
        assert!(!names.contains(&"mcp/off/lookup"), "{names:?}");
    }

    #[test]
    fn merge_includes_builtin_and_mcp_when_enabled() {
        let dir = tempdir().unwrap();
        let config = crate::mcp::McpConfig {
            servers: vec![crate::mcp::McpServerConfig {
                id: "demo".into(),
                name: "Demo".into(),
                command: "echo".into(),
                url: None,
                args: Vec::new(),
                env: Default::default(),
                enabled: true,
                tools: vec![crate::mcp::McpToolEntry {
                    name: "ping".into(),
                    description: Some("Ping".into()),
                    input_schema: json!({ "type": "object" }),
                }],
            }],
        };
        std::fs::write(
            crate::mcp::config_path(dir.path()),
            serde_json::to_vec_pretty(&config).unwrap(),
        )
        .unwrap();
        let request = crate::types::ChatCompletionRequest {
            model: "gguf:test".into(),
            messages: Vec::new(),
            stream: false,
            tools: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            seed: None,
            enable_reasoning: None,
            reasoning_budget_tokens: None,
            reasoning_effort: None,
            tool_choice: None,
            builtin_tools: Some(true),
            builtin_tool_names: None,
            llama_slot: None,
            brazier_mode: None,
            brazier_memory: None,
            skip_profile_system_prompt: false,
            stream_options: None,
            prompt_cache_user: None,
        };
        let merged = merge_definitions(dir.path(), &request, false).unwrap();
        let names: Vec<_> = merged
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry.pointer("/function/name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"get_current_time"));
        assert!(names.contains(&"mcp/demo/ping"));
    }

    #[test]
    fn whitelist_restricts_builtin_tools() {
        let dir = tempdir().unwrap();
        let request = crate::types::ChatCompletionRequest {
            model: "gguf:test".into(),
            messages: Vec::new(),
            stream: false,
            tools: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            seed: None,
            enable_reasoning: None,
            reasoning_budget_tokens: None,
            reasoning_effort: None,
            tool_choice: None,
            builtin_tools: Some(true),
            builtin_tool_names: Some(vec!["calculator".into()]),
            llama_slot: None,
            brazier_mode: None,
            brazier_memory: None,
            skip_profile_system_prompt: false,
            stream_options: None,
            prompt_cache_user: None,
        };
        let merged = merge_definitions(dir.path(), &request, false).unwrap();
        let names: Vec<_> = merged
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry.pointer("/function/name").and_then(Value::as_str))
            .collect();
        assert_eq!(names, vec!["calculator"]);
    }

    #[test]
    fn mcp_excluded_when_tools_toggle_off() {
        let dir = tempdir().unwrap();
        let config = crate::mcp::McpConfig {
            servers: vec![crate::mcp::McpServerConfig {
                id: "demo".into(),
                name: "Demo".into(),
                command: "echo".into(),
                url: None,
                args: Vec::new(),
                env: Default::default(),
                enabled: true,
                tools: vec![crate::mcp::McpToolEntry {
                    name: "ping".into(),
                    description: None,
                    input_schema: json!({ "type": "object" }),
                }],
            }],
        };
        std::fs::write(
            crate::mcp::config_path(dir.path()),
            serde_json::to_vec_pretty(&config).unwrap(),
        )
        .unwrap();
        let request = crate::types::ChatCompletionRequest {
            model: "gguf:test".into(),
            messages: Vec::new(),
            stream: false,
            tools: Some(json!([{
                "type": "function",
                "function": { "name": "custom_tool", "parameters": { "type": "object" } }
            }])),
            temperature: None,
            top_p: None,
            max_tokens: None,
            seed: None,
            enable_reasoning: None,
            reasoning_budget_tokens: None,
            reasoning_effort: None,
            tool_choice: None,
            builtin_tools: None,
            builtin_tool_names: None,
            llama_slot: None,
            brazier_mode: None,
            brazier_memory: None,
            skip_profile_system_prompt: false,
            stream_options: None,
            prompt_cache_user: None,
        };
        let merged = merge_definitions(dir.path(), &request, false).unwrap();
        let names: Vec<_> = merged
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry.pointer("/function/name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"custom_tool"));
        assert!(!names.iter().any(|name| name.contains("mcp/")));
    }
}
