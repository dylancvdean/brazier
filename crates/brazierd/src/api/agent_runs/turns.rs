//! What Heavy adds around a turn: planning and review turns that cannot
//! change anything, the host owner's hooks and command rules, and undo.
use std::path::Path as FilePath;

use super::*;
use crate::{
    agent_hooks::{self, Hook, HookEvent},
    agent_rules::{self, CommandRule},
    agent_types::{AGENT_RUNTIME_HEAVY, AgentMessageRecord},
};

const MAX_UNDO_TURNS: usize = 20;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnMode {
    Plan,
    Review,
}

impl TurnMode {
    fn command(text: &str) -> Option<(Self, &str)> {
        let text = text.trim();
        let (command, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let mode = match command.to_ascii_lowercase().as_str() {
            "/plan" => Self::Plan,
            "/review" => Self::Review,
            _ => return None,
        };
        Some((mode, rest.trim()))
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Review => "review",
        }
    }

    pub(super) fn guide(self) -> &'static str {
        match self {
            Self::Plan => {
                "The user started this turn with /plan. Only tools that change nothing are \
                 available. Read what you need, and use ask_user for choices that are theirs. \
                 Then answer with a plan: the steps in order, the files each one touches, how to \
                 check the result, and what could go wrong. Do not say that anything was changed. \
                 The user starts the work with their next message."
            }
            Self::Review => {
                "The user started this turn with /review. Only tools that change nothing are \
                 available. The text after /review says what to review or look for. Without it, \
                 review the uncommitted changes with git_status and git_diff, or the latest commit \
                 with git_show if there are none. Read the code around each change before judging \
                 it. Report only problems you confirmed, most serious first, each with the file \
                 and line, what goes wrong and when, and how to fix it. If you find none, say so. \
                 Do not list style preferences."
            }
        }
    }

    pub(super) fn allows(tool: &str) -> bool {
        delegation::read_only_tool(tool) || tool == interaction::ASK_TOOL
    }
}

/// Mark a message that starts a planning or review turn.
pub(super) fn annotate(payload: &mut Value, session: &AgentSessionRecord) -> ApiResult<()> {
    let text = payload["text"].as_str().unwrap_or_default();
    let Some((mode, rest)) = TurnMode::command(text) else {
        return Ok(());
    };
    if session.runtime_id != AGENT_RUNTIME_HEAVY {
        return Err(ApiError::bad_request(format!(
            "/{} needs a Heavy agent. Start a new Heavy task to use it.",
            mode.as_str()
        )));
    }
    if mode == TurnMode::Plan && rest.is_empty() {
        return Err(ApiError::bad_request("Write /plan followed by the task."));
    }
    payload["turnMode"] = json!(mode.as_str());
    Ok(())
}

pub(super) fn is_command(text: &str) -> bool {
    TurnMode::command(text).is_some()
}

/// The mode of the turn the last new message started. Messages added while a
/// turn runs, and summaries of older ones, keep it.
pub(super) fn mode(transcript: &[AgentMessageRecord]) -> Option<TurnMode> {
    let start = transcript.iter().rev().find(|message| {
        message.payload.get("turnMode").is_some()
            || (message.role == "user" && message.payload.get("steerId").is_none())
    })?;
    match start.payload["turnMode"].as_str()? {
        "plan" => Some(TurnMode::Plan),
        "review" => Some(TurnMode::Review),
        _ => None,
    }
}

async fn preference_text(state: &AppState, key: &str) -> ApiResult<String> {
    Ok(state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?
        .and_then(|value| value[key].as_str().map(str::to_owned))
        .unwrap_or_default())
}

/// The rules for this session's shell commands. Rules that cannot be read stop
/// the command: a deny rule must not disappear quietly.
pub(in crate::api) async fn command_rules(
    state: &AppState,
    session: &AgentSessionRecord,
) -> ApiResult<Vec<CommandRule>> {
    if session.runtime_id != AGENT_RUNTIME_HEAVY {
        return Ok(Vec::new());
    }
    agent_rules::parse(&preference_text(state, "command_rules").await?).map_err(ApiError::internal)
}

async fn hooks(state: &AppState, session: &AgentSessionRecord) -> ApiResult<Vec<Hook>> {
    if session.runtime_id != AGENT_RUNTIME_HEAVY {
        return Ok(Vec::new());
    }
    agent_hooks::parse(&preference_text(state, "hooks").await?).map_err(ApiError::internal)
}

fn workspace(session: &AgentSessionRecord) -> PathBuf {
    session
        .workspace_path
        .as_ref()
        .map_or_else(std::env::temp_dir, PathBuf::from)
}

impl Runner<'_> {
    /// Why a hook refuses this call, if one does.
    pub(super) async fn before_hooks(
        &self,
        session: &AgentSessionRecord,
        call: &Call,
    ) -> ApiResult<Option<String>> {
        let hooks = hooks(self.state, session).await?;
        let input = json!({"event":"before","session_id":session.id,"tool":call.name,"arguments":call.arguments});
        let folder = workspace(session);
        Ok(
            agent_hooks::run(&hooks, HookEvent::Before, Some(&call.name), &folder, &input)
                .await
                .err(),
        )
    }

    /// Add hook output, and the instructions of folders seen for the first
    /// time, to a tool result.
    pub(super) async fn after_tool(&mut self, call: &Call, output: String) -> ApiResult<String> {
        let session =
            authorized_agent_session(self.state, &self.auth, &self.run.session_id).await?;
        if session.runtime_id != AGENT_RUNTIME_HEAVY {
            return Ok(output);
        }
        let mut output = output;
        let hooks = hooks(self.state, &session).await?;
        let input = json!({"event":"after","session_id":session.id,"tool":call.name,"arguments":call.arguments,"output":output});
        let folder = workspace(&session);
        let added = agent_hooks::run(&hooks, HookEvent::After, Some(&call.name), &folder, &input)
            .await
            .unwrap_or_else(|problem| problem);
        if !added.is_empty() {
            output.push_str(&format!("\n\n[Hook output]\n{added}"));
        }
        if session.workspace_path.is_some()
            && matches!(
                call.name.as_str(),
                "read" | "edit" | "write" | "ls" | "grep" | "find"
            )
            && let Some(path) = call.arguments["path"].as_str()
        {
            for (path, text) in
                crate::agent_tools::nested_context_files(&folder, FilePath::new(path))
            {
                if self.seen_context.insert(path.clone()) {
                    output.push_str(&format!(
                        "\n\nInstructions for files under this folder:\n<project_instructions path=\"{path}\">\n{text}\n</project_instructions>"
                    ));
                }
            }
        }
        Ok(output)
    }

    /// Record the files as they are before this turn first changes any.
    pub(super) async fn remember_files(&self, session: &AgentSessionRecord) {
        if self.delegation.is_some() || session.runtime_id != AGENT_RUNTIME_HEAVY {
            return;
        }
        let Some(path) = session.workspace_path.as_deref() else {
            return;
        };
        self.files_before
            .get_or_init(|| snapshot(FilePath::new(path)))
            .await;
    }

    /// Store what this turn changed so it can be undone, then run the hooks
    /// for the end of a turn.
    pub(super) async fn finish_turn(&mut self, status: &str) {
        if self.delegation.is_some() {
            return;
        }
        let session = match self.state.db.agent_session(&self.run.session_id).await {
            Ok(session) => session,
            Err(error) => {
                tracing::warn!(%error, "could not read a finished agent session");
                return;
            }
        };
        if let Some(Some((root, before))) = self.files_before.take()
            && let Some((_, after)) = snapshot(&root).await
            && after != before
        {
            let mut metadata = session
                .runtime_metadata
                .clone()
                .unwrap_or_else(|| json!({}));
            push(
                &mut metadata,
                "undo",
                json!({"run_id":self.run.id,"root":root,"before":before,"after":after}),
            );
            metadata["redo"] = json!([]);
            if let Err(error) = save_metadata(self.state, &session.id, metadata).await {
                tracing::warn!(message = %error.message, "could not record a turn's file changes");
            }
        }
        match hooks(self.state, &session).await {
            Ok(hooks) if !hooks.is_empty() => {
                let folder = workspace(&session);
                let input = json!({"event":"finish","session_id":session.id,"run_id":self.run.id,"status":status});
                tokio::spawn(async move {
                    match agent_hooks::run(&hooks, HookEvent::Finish, None, &folder, &input).await {
                        Ok(report) | Err(report) if !report.is_empty() => {
                            tracing::info!(%report, "agent finish hook");
                        }
                        _ => {}
                    }
                });
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(message = %error.message, "could not read agent hooks"),
        }
    }
}

/// `None` when the folder is not in a Git repository or is too large to
/// record in time. The turn then simply cannot be undone.
async fn snapshot(path: &FilePath) -> Option<(PathBuf, String)> {
    match tokio::time::timeout(SNAPSHOT_TIMEOUT, crate::agent_worktree::snapshot(path)).await {
        Ok(Ok(snapshot)) => Some(snapshot),
        Ok(Err(error)) => {
            tracing::debug!(%error, "an agent turn cannot be undone");
            None
        }
        Err(_) => {
            tracing::warn!("recording files for undo took too long");
            None
        }
    }
}

fn push(metadata: &mut Value, stack: &str, entry: Value) {
    if !metadata[stack].is_array() {
        metadata[stack] = json!([]);
    }
    if let Some(entries) = metadata[stack].as_array_mut() {
        entries.push(entry);
        let excess = entries.len().saturating_sub(MAX_UNDO_TURNS);
        entries.drain(..excess);
    }
}

async fn save_metadata(
    state: &AppState,
    session_id: &str,
    metadata: Value,
) -> ApiResult<AgentSessionRecord> {
    state
        .db
        .update_agent_session(
            session_id,
            crate::agent_types::UpdateAgentSession {
                runtime_metadata: Some(metadata),
                ..Default::default()
            },
        )
        .await
        .map_err(ApiError::internal)
}

pub(super) async fn undo(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    step(&state, &auth, &session_id, true).await
}

pub(super) async fn redo(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    step(&state, &auth, &session_id, false).await
}

async fn step(
    state: &AppState,
    auth: &AuthContext,
    session_id: &str,
    undo: bool,
) -> ApiResult<Json<Value>> {
    require_inference(auth)?;
    let session = authorized_agent_session(state, auth, session_id).await?;
    let (from_stack, to_stack) = if undo {
        ("undo", "redo")
    } else {
        ("redo", "undo")
    };
    let mut metadata = session
        .runtime_metadata
        .clone()
        .unwrap_or_else(|| json!({}));
    let entry = metadata[from_stack]
        .as_array_mut()
        .and_then(Vec::pop)
        .ok_or_else(|| ApiError::conflict(format!("There is nothing to {from_stack}.")))?;
    let (Some(root), Some(before), Some(after)) = (
        entry["root"].as_str().map(PathBuf::from),
        entry["before"].as_str(),
        entry["after"].as_str(),
    ) else {
        return Err(ApiError::internal("a recorded turn is incomplete"));
    };
    let folder = std::fs::canonicalize(workspace(&session)).unwrap_or_default();
    if !folder.starts_with(std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone())) {
        return Err(ApiError::conflict(
            "This task now uses a different workspace, so those changes cannot be reached.",
        ));
    }
    // Acquire the per-workspace lock before checking `active` so we never hold
    // the global `active` map across blocking Git operations or workspace waits.
    let lock = state
        .agent_runs
        .workspace_lock(&folder.display().to_string());
    let _workspace = lock.lock_owned().await;
    if state
        .agent_runs
        .active
        .lock()
        .await
        .contains_key(session_id)
    {
        return Err(ApiError::conflict(
            "Stop the current run before changing its files.",
        ));
    }
    let (from, to) = if undo {
        (after, before)
    } else {
        (before, after)
    };
    let changed = crate::agent_worktree::restore(&root, from, to)
        .await
        .map_err(|error| {
            ApiError::conflict(format!(
                "Nothing was changed, because the files no longer match that turn: {error}"
            ))
        })?;
    push(&mut metadata, to_stack, entry);
    let session = save_metadata(state, session_id, metadata).await?;
    let mut files = changed
        .iter()
        .take(50)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if changed.len() > 50 {
        files.push_str(&format!(" and {} more", changed.len() - 50));
    }
    let text = if undo {
        format!(
            "The user undid the file changes of a turn. These files are as they were before it: {files}"
        )
    } else {
        format!("The user restored the file changes they had undone. These files changed: {files}")
    };
    state
        .db
        .append_agent_messages(
            session_id,
            &[AppendAgentMessage {
                role: "system".into(),
                payload: json!({"role":"system","text":text}),
            }],
            false,
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        json!({"session":present_agent_session(session),"changed_paths":changed}),
    ))
}
