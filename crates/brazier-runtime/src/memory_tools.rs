//! `save_memory` and `recall_memory`: the tools a model uses to keep and look
//! up facts about the user.
//!
//! They run on the host that owns the memory store, so every client of that
//! host gets them. A turn has them only when its request asks for memory
//! (`brazier_memory`) and the daemon agreed; nothing here decides that.

use brazier_storage::db::Database;
use serde_json::{Value, json};

use crate::{
    tool_registry,
    tools::ToolInvocation,
    types::{CreateMemory, MemoryTurn},
};

pub const SAVE_TOOL: &str = "save_memory";
pub const RECALL_TOOL: &str = "recall_memory";

/// Most memories one `recall_memory` call returns.
const RECALL_LIMIT: i64 = 10;

/// The memory store and the turn using it.
///
/// Memories are private to a user of the host: both tools work on the store
/// of the user the turn names (`turn.user_id`), and on nobody else's.
pub struct MemoryTools {
    pub db: Database,
    pub turn: MemoryTurn,
}

pub fn is_memory_tool(name: &str) -> bool {
    matches!(name, SAVE_TOOL | RECALL_TOOL)
}

pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": SAVE_TOOL,
                "description": "Save a durable fact, preference, or relationship about the user so it is \
                    remembered across future conversations. Use for information the user states \
                    about themselves or asks you to remember; do not use for one-off trivia of the \
                    current conversation. Prefer a specific, self-contained sentence. When the fact \
                    is time-sensitive, include the specific date or time frame it applies to so \
                    dreaming can judge how fresh it is later.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "memory": {
                            "type": "string",
                            "description": "The fact to remember, as a specific self-contained sentence about the user."
                        },
                        "tags": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Optional short tags to group related memories (e.g. work, family)."
                        }
                    },
                    "required": ["memory"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": RECALL_TOOL,
                "description": "Search the user's saved long-term memories for something relevant to the current \
                    question. Call this when the user refers to something from a past conversation, a \
                    preference, or a relationship that is not in the visible conversation.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Keywords to search the memory store for."
                        }
                    },
                    "required": ["query"]
                }
            }
        }),
    ]
}

pub async fn execute(
    memory: &MemoryTools,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> ToolInvocation {
    let (output, is_error) = match run(memory, name, arguments).await {
        Ok(output) => (output, false),
        Err(error) => (format!("Error: {error}"), true),
    };
    ToolInvocation {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        arguments: arguments.to_owned(),
        output,
        is_error,
        media: Vec::new(),
    }
}

async fn run(memory: &MemoryTools, name: &str, arguments: &str) -> anyhow::Result<String> {
    let arguments = tool_registry::unwrap_builtin_argument_wrappers(
        tool_registry::parse_json_arguments(arguments)?,
    );
    match name {
        SAVE_TOOL => {
            let text = arguments["memory"].as_str().map(str::trim).unwrap_or("");
            anyhow::ensure!(
                !text.is_empty(),
                "save_memory requires a non-empty \"memory\" string."
            );
            let tags = arguments["tags"].as_array().map(|tags| {
                tags.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
            let saved = memory
                .db
                .user(&memory.turn.user_id)
                .create_memory(CreateMemory {
                    text: text.to_owned(),
                    kind: Some("fact".to_owned()),
                    pinned: None,
                    tags,
                    source: Some("conversation".to_owned()),
                    source_conversation_id: memory.turn.source_conversation_id.clone(),
                    source_message_id: memory.turn.source_message_id.clone(),
                })
                .await
                .map_err(|error| anyhow::anyhow!("saving memory: {error}"))?;
            Ok(format!("Saved memory \"{}\".", saved.text))
        }
        RECALL_TOOL => {
            let memories = memory
                .db
                .user(&memory.turn.user_id)
                .search_memories(arguments["query"].as_str(), RECALL_LIMIT)
                .await
                .map_err(|error| anyhow::anyhow!("recalling memories: {error}"))?;
            if memories.is_empty() {
                return Ok("No memories matched that search.".to_owned());
            }
            let lines: Vec<String> = memories
                .iter()
                .map(|memory| {
                    format!(
                        "- {} (saved {}, updated {})",
                        memory.text,
                        day(&memory.created_at),
                        day(&memory.updated_at)
                    )
                })
                .collect();
            Ok(format!("Matching memories:\n{}", lines.join("\n")))
        }
        other => anyhow::bail!("unknown memory tool {other}."),
    }
}

/// The `YYYY-MM-DD` a stored timestamp starts with.
fn day(timestamp: &str) -> &str {
    let bytes = timestamp.trim_start().as_bytes();
    let dated = bytes.len() >= 10
        && bytes[..10].iter().enumerate().all(|(index, byte)| {
            if matches!(index, 4 | 7) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
    if dated {
        &timestamp.trim_start()[..10]
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store(dir: &std::path::Path) -> MemoryTools {
        MemoryTools {
            db: Database::open(&dir.join("brazier.sqlite")).await.unwrap(),
            turn: MemoryTurn {
                user_id: "admin".to_owned(),
                ..MemoryTurn::default()
            },
        }
    }

    #[tokio::test]
    async fn a_saved_memory_is_stored_with_its_tags_and_recalled() {
        let dir = tempfile::tempdir().unwrap();
        let mut memory = store(dir.path()).await;
        let conversation = memory
            .db
            .user("admin")
            .create_conversation("Trip")
            .await
            .unwrap();
        memory.turn = MemoryTurn {
            source_conversation_id: Some(conversation.id.clone()),
            source_message_id: Some("message-1".to_owned()),
            ..memory.turn
        };

        let saved = execute(
            &memory,
            "call-1",
            SAVE_TOOL,
            r#"{"memory":"  The user lives in Lisbon. ","tags":["home",3]}"#,
        )
        .await;
        assert!(!saved.is_error, "{}", saved.output);
        assert_eq!(saved.output, "Saved memory \"The user lives in Lisbon.\".");
        assert_eq!(saved.call_id, "call-1");

        let stored = memory.db.user("admin").list_memories().await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].kind, "fact");
        assert_eq!(stored[0].tags, ["home"]);
        assert_eq!(
            stored[0].source_conversation_id.as_deref(),
            Some(conversation.id.as_str())
        );
        assert_eq!(stored[0].source_message_id.as_deref(), Some("message-1"));

        let recalled = execute(&memory, "call-2", RECALL_TOOL, r#"{"query":"Lisbon"}"#).await;
        assert!(!recalled.is_error);
        let today = &stored[0].created_at[..10];
        assert_eq!(
            recalled.output,
            format!(
                "Matching memories:\n- The user lives in Lisbon. (saved {today}, updated {today})"
            )
        );

        let nothing = execute(&memory, "call-3", RECALL_TOOL, r#"{"query":"Porto"}"#).await;
        assert_eq!(nothing.output, "No memories matched that search.");
        assert!(!nothing.is_error);
    }

    #[tokio::test]
    async fn an_empty_memory_is_refused_and_nothing_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let memory = store(dir.path()).await;
        for arguments in [r#"{"memory":"   "}"#, "{}", r#"{"tags":["x"]}"#] {
            let refused = execute(&memory, "call", SAVE_TOOL, arguments).await;
            assert!(refused.is_error);
            assert_eq!(
                refused.output,
                "Error: save_memory requires a non-empty \"memory\" string."
            );
        }
        assert!(
            memory
                .db
                .user("admin")
                .list_memories()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn day_reads_the_date_of_a_timestamp() {
        assert_eq!(day("2026-06-03 10:11:12"), "2026-06-03");
        assert_eq!(day("yesterday"), "unknown");
        assert_eq!(day(""), "unknown");
    }
}
