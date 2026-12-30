//! SQLite persistence for Agent mode.
//!
//! The application owns this state, not the runtime. A session restored here
//! must be resumable after the app restarts, after a runtime upgrade, and
//! without replaying any command.

use anyhow::Context;
use serde_json::Value;
use sqlx::{FromRow, Row};
use uuid::Uuid;

use crate::db::Database;
use brazier_protocol::agent_types::{
    AgentApproval, AgentElevationRequest, AgentEnvironment, AgentMessageRecord,
    AgentPermissionMode, AgentPermissionSettings, AgentSessionRecord, AppendAgentMessage,
    ApprovalScope, ApprovalStatus, CreateAgentSession, SandboxDescription, ToolExecutionRecord,
    ToolRiskLevel, UpdateAgentSession, grant_key,
};

/// How long a pending approval stays answerable.
pub const APPROVAL_TTL_SECONDS: i64 = 900;

fn canonical_workspace_key(workspace_path: &str) -> String {
    std::fs::canonicalize(workspace_path)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| workspace_path.to_owned())
}

#[derive(FromRow)]
struct SessionRow {
    id: String,
    owner_client_id: String,
    user_id: String,
    title: String,
    workspace_path: Option<String>,
    model: String,
    runtime_id: String,
    permission_mode: String,
    permission_settings_json: String,
    enabled_tools_json: Option<String>,
    last_run_status: String,
    compaction_json: Option<String>,
    runtime_metadata_json: Option<String>,
    created_at: String,
    updated_at: String,
}

impl TryFrom<SessionRow> for AgentSessionRecord {
    type Error = anyhow::Error;

    fn try_from(row: SessionRow) -> anyhow::Result<Self> {
        let permission_settings: AgentPermissionSettings =
            serde_json::from_str(&row.permission_settings_json)
                .context("decode agent permission settings")?;
        // A selection stored before the pi-shaped tool names is read under
        // the current ones, so an old session offers the tools it always did.
        let enabled_tools = row
            .enabled_tools_json
            .as_deref()
            .map(serde_json::from_str::<Vec<String>>)
            .transpose()
            .context("decode enabled agent tools")?
            .map(|names| brazier_protocol::agent_types::canonical_tool_selection(&names));
        let compaction = row
            .compaction_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .context("decode agent compaction state")?;
        let runtime_metadata = row
            .runtime_metadata_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .context("decode agent runtime metadata")?;
        Ok(Self {
            id: row.id,
            owner_client_id: row.owner_client_id,
            user_id: row.user_id,
            title: row.title,
            workspace_path: row.workspace_path,
            model: row.model,
            runtime_id: row.runtime_id,
            permission_mode: parse_permission_mode(
                &row.permission_mode,
                permission_settings.approve_for_me,
            ),
            permission_settings,
            enabled_tools,
            last_run_status: row.last_run_status,
            compaction,
            runtime_metadata,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// Approve-for-me is stored as `ask` plus the settings flag, so the column's
/// CHECK constraint and older rows need no migration.
fn parse_permission_mode(value: &str, approve_for_me: bool) -> AgentPermissionMode {
    match value {
        "sandbox-only" => AgentPermissionMode::SandboxOnly,
        "skip-permissions" => AgentPermissionMode::SkipPermissions,
        _ if approve_for_me => AgentPermissionMode::ApproveForMe,
        _ => AgentPermissionMode::Ask,
    }
}

fn stored_permission_mode(mode: AgentPermissionMode) -> &'static str {
    match mode {
        AgentPermissionMode::ApproveForMe => AgentPermissionMode::Ask.as_str(),
        other => other.as_str(),
    }
}

fn parse_environment(value: &str) -> AgentEnvironment {
    match value {
        "host" => AgentEnvironment::Host,
        _ => AgentEnvironment::Sandbox,
    }
}

fn parse_risk(value: &str) -> ToolRiskLevel {
    match value {
        "safe" => ToolRiskLevel::Safe,
        "write" => ToolRiskLevel::Write,
        "execute" => ToolRiskLevel::Execute,
        "destructive" => ToolRiskLevel::Destructive,
        _ => ToolRiskLevel::Read,
    }
}

/// A new tool execution row.
pub struct NewToolExecution {
    pub session_id: String,
    pub run_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool: String,
    pub arguments: Value,
    pub environment: AgentEnvironment,
    pub risk: ToolRiskLevel,
    pub status: String,
    pub exit_code: Option<i32>,
    pub output_preview: Option<String>,
    pub artifact_id: Option<String>,
    pub truncated: bool,
    pub changed_paths: Vec<String>,
    pub sandbox: Option<SandboxDescription>,
    pub approval_id: Option<String>,
    pub error: Option<String>,
    pub duration_ms: Option<u64>,
}

/// A new approval request awaiting the user.
pub struct NewApproval {
    pub session_id: String,
    pub tool: String,
    pub arguments: Value,
    pub arguments_hash: String,
    pub environment: AgentEnvironment,
    pub risk: ToolRiskLevel,
    pub scope_key: String,
    pub allow_session_scope: bool,
    pub elevation: AgentElevationRequest,
    pub sandbox: SandboxDescription,
    pub summary: String,
}

impl Database {
    pub async fn remember_agent_workspace(
        &self,
        user_id: &str,
        workspace_path: &str,
    ) -> anyhow::Result<()> {
        let workspace_path = canonical_workspace_key(workspace_path);
        sqlx::query(
            "INSERT OR IGNORE INTO agent_workspaces(user_id, workspace_path) VALUES (?, ?)",
        )
        .bind(user_id)
        .bind(workspace_path)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Paths only. Never expose another user's workspace prompts to a client.
    pub async fn agent_workspace_paths(&self, user_id: &str) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT workspace_path FROM agent_workspaces WHERE user_id = ? ORDER BY updated_at DESC, workspace_path",
        ).bind(user_id).fetch_all(&self.pool).await?)
    }

    pub async fn member_workspace_paths(&self) -> anyhow::Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT user_id, workspace_path FROM agent_workspaces WHERE user_id != ? ORDER BY workspace_path",
        ).bind(crate::users::ADMIN_USER_ID).fetch_all(&self.pool).await?)
    }

    /// Remove only the exact member grant the owner reviewed, even if the
    /// folder has since moved. This must never delete workspace settings.
    pub async fn unshare_member_workspace(
        &self,
        user_id: &str,
        path: &str,
    ) -> anyhow::Result<bool> {
        let changed = sqlx::query(
            "DELETE FROM agent_workspaces WHERE user_id = ? AND user_id != ? AND workspace_path = ? AND system_prompt IS NULL",
        ).bind(user_id).bind(crate::users::ADMIN_USER_ID).bind(path).execute(&self.pool).await?;
        Ok(changed.rows_affected() == 1)
    }

    /// Session paths and managed worktree sources have already been resolved.
    pub async fn has_agent_workspace(&self, user_id: &str, path: &str) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_workspaces WHERE user_id = ? AND workspace_path = ?)",
        ).bind(user_id).bind(path).fetch_one(&self.pool).await?)
    }

    pub async fn agent_workspace_is_remembered(
        &self,
        user_id: &str,
        workspace_path: &str,
    ) -> anyhow::Result<bool> {
        let key = canonical_workspace_key(workspace_path);
        if self.has_agent_workspace(user_id, &key).await? {
            return Ok(true);
        }
        let stored = self.agent_workspace_paths(user_id).await?;
        Ok(stored
            .iter()
            .any(|path| path == workspace_path || canonical_workspace_key(path) == key))
    }

    pub async fn agent_workspace_system_prompt(
        &self,
        user_id: &str,
        workspace_path: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT system_prompt FROM agent_workspaces WHERE user_id = ? AND workspace_path = ?",
        )
        .bind(user_id)
        .bind(canonical_workspace_key(workspace_path))
        .fetch_optional(&self.pool)
        .await?
        .flatten())
    }

    pub async fn set_agent_workspace_system_prompt(
        &self,
        user_id: &str,
        workspace_path: &str,
        system_prompt: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO agent_workspaces(user_id, workspace_path, system_prompt)
               VALUES (?, ?, ?)
               ON CONFLICT(user_id, workspace_path) DO UPDATE SET
                   system_prompt = excluded.system_prompt,
                   updated_at = datetime('now')"#,
        )
        .bind(user_id)
        .bind(canonical_workspace_key(workspace_path))
        .bind(system_prompt)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_agent_session(
        &self,
        request: CreateAgentSession,
    ) -> anyhow::Result<AgentSessionRecord> {
        self.create_agent_session_owned(request, "owner", crate::users::ADMIN_USER_ID)
            .await
    }

    /// `owner_client_id` records the device that started the session; the
    /// session belongs to `user_id`, whose other devices share it.
    pub async fn create_agent_session_owned(
        &self,
        request: CreateAgentSession,
        owner_client_id: &str,
        user_id: &str,
    ) -> anyhow::Result<AgentSessionRecord> {
        anyhow::ensure!(
            !owner_client_id.trim().is_empty(),
            "agent session owner is required"
        );
        let id = Uuid::new_v4().to_string();
        let mut settings = request.permission_settings.unwrap_or_default();
        let mode = request.permission_mode.unwrap_or(AgentPermissionMode::Ask);
        settings.approve_for_me = mode == AgentPermissionMode::ApproveForMe;
        let runtime_id = request
            .runtime_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "light".to_owned());
        if let Some(workspace) = request.workspace_path.as_deref() {
            self.remember_agent_workspace(user_id, workspace).await?;
        }
        sqlx::query(
            r#"INSERT INTO agent_sessions(
                   id, owner_client_id, user_id, title, workspace_path, model, runtime_id,
                   permission_mode, permission_settings_json, enabled_tools_json, last_run_status)
               VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'idle')"#,
        )
        .bind(&id)
        .bind(owner_client_id)
        .bind(user_id)
        .bind(request.title.unwrap_or_else(|| "Agent task".to_owned()))
        .bind(&request.workspace_path)
        .bind(&request.model)
        .bind(&runtime_id)
        .bind(stored_permission_mode(mode))
        .bind(serde_json::to_string(&settings)?)
        .bind(
            request
                .enabled_tools
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .execute(&self.pool)
        .await?;
        self.agent_session(&id).await
    }

    /// Copies a session with its transcript up to and including `through`, or
    /// all of it. Runs, approvals and a worktree stay with the original, and a
    /// tool call that has no result yet is left out.
    pub async fn fork_agent_session(
        &self,
        id: &str,
        owner_client_id: &str,
        workspace_path: Option<&str>,
        through: Option<&str>,
    ) -> anyhow::Result<AgentSessionRecord> {
        let mut messages = self.agent_messages(id).await?;
        if let Some(through) = through {
            let at = messages
                .iter()
                .position(|message| message.id == through)
                .context("that message is not in this session")?;
            let end = messages[at + 1..]
                .iter()
                .position(|message| message.role != "tool")
                .map_or(messages.len(), |next| at + 1 + next);
            messages.truncate(end);
        }
        let answered: std::collections::HashSet<String> = messages
            .iter()
            .filter_map(|message| message.payload["toolCallId"].as_str().map(str::to_owned))
            .collect();
        if let Some(open) = messages.iter().position(|message| {
            message.payload["toolCalls"]
                .as_array()
                .is_some_and(|calls| {
                    calls
                        .iter()
                        .any(|call| call["id"].as_str().is_some_and(|id| !answered.contains(id)))
                })
        }) {
            messages.truncate(open);
        }
        let fork = Uuid::new_v4().to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let copied = sqlx::query(
            r#"INSERT INTO agent_sessions(
                   id, owner_client_id, user_id, title, workspace_path, model, runtime_id,
                   permission_mode, permission_settings_json, enabled_tools_json, compaction_json,
                   last_run_status)
               SELECT ?, ?, user_id, title || ' (fork)', ?, model, runtime_id,
                   permission_mode, permission_settings_json, enabled_tools_json, compaction_json,
                   'idle'
               FROM agent_sessions WHERE id = ?"#,
        )
        .bind(&fork)
        .bind(owner_client_id)
        .bind(workspace_path)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(
            copied.rows_affected() == 1,
            "agent session {id} does not exist"
        );
        for (index, message) in messages.iter().enumerate() {
            sqlx::query(
                "INSERT INTO agent_messages(id, session_id, seq, role, payload_json, created_at)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&fork)
            .bind(index as i64 + 1)
            .bind(&message.role)
            .bind(message.payload.to_string())
            .bind(&message.created_at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.agent_session(&fork).await
    }

    pub async fn agent_session(&self, id: &str) -> anyhow::Result<AgentSessionRecord> {
        let row = sqlx::query_as::<_, SessionRow>(
            r#"SELECT id, owner_client_id, user_id, title, workspace_path, model, runtime_id, permission_mode,
                      permission_settings_json, enabled_tools_json, last_run_status,
                      compaction_json, runtime_metadata_json, created_at, updated_at
               FROM agent_sessions WHERE id = ?"#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .with_context(|| format!("agent session {id} does not exist"))?;
        row.try_into()
    }

    pub async fn list_agent_sessions(&self) -> anyhow::Result<Vec<AgentSessionRecord>> {
        let rows = sqlx::query_as::<_, SessionRow>(
            r#"SELECT id, owner_client_id, user_id, title, workspace_path, model, runtime_id, permission_mode,
                      permission_settings_json, enabled_tools_json, last_run_status,
                      compaction_json, runtime_metadata_json, created_at, updated_at
               FROM agent_sessions ORDER BY updated_at DESC LIMIT 100"#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// Every agent session of one user, newest first.
    pub async fn list_agent_sessions_of(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<AgentSessionRecord>> {
        self.load_agent_sessions_of(user_id, -1, false).await
    }

    /// The original list API returns at most 100 full records. The sidebar
    /// requests compact records so it can search the user's entire history.
    pub async fn agent_history_of(
        &self,
        user_id: &str,
        summary: bool,
    ) -> anyhow::Result<Vec<AgentSessionRecord>> {
        self.load_agent_sessions_of(user_id, if summary { -1 } else { 100 }, summary)
            .await
    }

    async fn load_agent_sessions_of(
        &self,
        user_id: &str,
        limit: i64,
        summary: bool,
    ) -> anyhow::Result<Vec<AgentSessionRecord>> {
        // Omit turn snapshots and compaction text before decoding into Rust.
        // Keep worktree and parent metadata for grouping and subagent filtering.
        let rows = sqlx::query_as::<_, SessionRow>(
            r#"SELECT id, owner_client_id, user_id, title, workspace_path, model, runtime_id,
                      permission_mode, permission_settings_json, enabled_tools_json,
                      last_run_status,
                      CASE WHEN ? THEN NULL ELSE compaction_json END AS compaction_json,
                      CASE WHEN ? THEN json_remove(runtime_metadata_json, '$.undo', '$.redo')
                           ELSE runtime_metadata_json END AS runtime_metadata_json,
                      created_at, updated_at
               FROM agent_sessions WHERE user_id = ?
               ORDER BY updated_at DESC, rowid DESC LIMIT ?"#,
        )
        .bind(summary)
        .bind(summary)
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub(crate) async fn invalidate_agent_authorization(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
    ) -> anyhow::Result<()> {
        // Session grants describe one exact model/workspace/policy/tool context.
        // A mutation of that context invalidates both durable grants and
        // approvals that may still be open in another client window.
        sqlx::query("DELETE FROM agent_grants WHERE session_id = ?")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "UPDATE agent_approvals SET status = 'expired' \
                 WHERE session_id = ? AND status IN ('pending', 'approved')",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    pub async fn update_agent_session(
        &self,
        id: &str,
        update: UpdateAgentSession,
    ) -> anyhow::Result<AgentSessionRecord> {
        if let Some(status) = update.last_run_status.as_deref() {
            anyhow::ensure!(
                matches!(
                    status,
                    "idle" | "running" | "awaiting-approval" | "completed" | "cancelled" | "failed"
                ),
                "invalid agent run status `{status}`"
            );
        }
        let invalidate_authorization = update.workspace_path.is_some()
            || update.model.is_some()
            || update.permission_mode.is_some()
            || update.permission_settings.is_some()
            || update.enabled_tools.is_some();

        // Serialize before opening the transaction. A malformed value must not
        // leave earlier fields committed while a later field fails to encode.
        let enabled_tools = update
            .enabled_tools
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let compaction = update
            .compaction
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let runtime_metadata = update
            .runtime_metadata
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;

        // One statement per supplied field keeps the absent-versus-null
        // distinction that a single dynamic UPDATE would lose. They share a
        // transaction so a failed patch is all-or-nothing.
        let mut tx = self.pool.begin().await?;
        if invalidate_authorization {
            Self::invalidate_agent_authorization(&mut tx, id).await?;
        }
        if let Some(title) = update.title {
            sqlx::query("UPDATE agent_sessions SET title = ? WHERE id = ?")
                .bind(title)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(workspace) = update.workspace_path {
            sqlx::query("UPDATE agent_sessions SET workspace_path = ? WHERE id = ?")
                .bind(workspace)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(model) = update.model {
            sqlx::query("UPDATE agent_sessions SET model = ? WHERE id = ?")
                .bind(model)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if update.permission_mode.is_some() || update.permission_settings.is_some() {
            // The mode owns the approve-for-me flag: a settings patch keeps the
            // current mode, and a mode patch rewrites the flag.
            let current: Option<(String, String)> = sqlx::query_as(
                "SELECT permission_mode, permission_settings_json FROM agent_sessions WHERE id = ?",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((stored_mode, stored_settings)) = current {
                let current_settings: AgentPermissionSettings =
                    serde_json::from_str(&stored_settings)
                        .context("decode agent permission settings")?;
                let mode = update.permission_mode.unwrap_or_else(|| {
                    parse_permission_mode(&stored_mode, current_settings.approve_for_me)
                });
                let mut settings = update.permission_settings.unwrap_or(current_settings);
                settings.approve_for_me = mode == AgentPermissionMode::ApproveForMe;
                sqlx::query(
                    "UPDATE agent_sessions SET permission_mode = ?, permission_settings_json = ? \
                     WHERE id = ?",
                )
                .bind(stored_permission_mode(mode))
                .bind(serde_json::to_string(&settings)?)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
        }
        if let Some(tools) = enabled_tools {
            sqlx::query("UPDATE agent_sessions SET enabled_tools_json = ? WHERE id = ?")
                .bind(tools)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(status) = update.last_run_status {
            sqlx::query("UPDATE agent_sessions SET last_run_status = ? WHERE id = ?")
                .bind(status)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(compaction) = compaction {
            sqlx::query("UPDATE agent_sessions SET compaction_json = ? WHERE id = ?")
                .bind(compaction)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(metadata) = runtime_metadata {
            sqlx::query("UPDATE agent_sessions SET runtime_metadata_json = ? WHERE id = ?")
                .bind(metadata)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let result =
            sqlx::query("UPDATE agent_sessions SET updated_at = datetime('now') WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "agent session {id} does not exist"
        );
        tx.commit().await?;
        self.agent_session(id).await
    }

    pub async fn delete_agent_session(&self, id: &str) -> anyhow::Result<()> {
        let result = sqlx::query("DELETE FROM agent_sessions WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "agent session {id} does not exist"
        );
        Ok(())
    }

    pub async fn agent_messages(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<AgentMessageRecord>> {
        let mut connection = self.pool.acquire().await?;
        Self::read_agent_messages(&mut connection, session_id).await
    }

    /// Read the replay boundary and messages in the same SQLite snapshot.
    /// Only events after the last persisted message or compaction belong to
    /// the live part of the transcript.
    pub async fn agent_transcript(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(Vec<AgentMessageRecord>, Option<Value>)> {
        let mut tx = self.pool.begin().await?;
        let cursor: Option<(String,i64,i64)> = sqlx::query_as(
            "SELECT r.id, r.next_sequence, COALESCE((
                SELECT e.sequence FROM agent_run_events e WHERE e.run_id=r.id
                AND json_extract(e.payload,'$.type') IN ('message-committed','compacted')
                ORDER BY e.sequence DESC LIMIT 1
             ),0) FROM agent_runs r WHERE r.session_id=? AND r.status IN ('running','awaiting-approval')"
        ).bind(session_id).fetch_optional(&mut *tx).await?;
        let messages = Self::read_agent_messages(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok((messages, cursor.map(|(run,through,after)| serde_json::json!({"run":run,"after":after,"through":through}))))
    }

    async fn read_agent_messages(
        connection: &mut sqlx::SqliteConnection,
        session_id: &str,
    ) -> anyhow::Result<Vec<AgentMessageRecord>> {
        let rows = sqlx::query(
            r#"SELECT id, session_id, seq, role, payload_json, created_at
               FROM agent_messages WHERE session_id = ? ORDER BY seq"#,
        )
        .bind(session_id)
        .fetch_all(connection)
        .await?;
        rows.into_iter()
            .map(|row| {
                let payload_json: String = row.try_get("payload_json")?;
                Ok(AgentMessageRecord {
                    id: row.try_get("id")?,
                    session_id: row.try_get("session_id")?,
                    seq: row.try_get("seq")?,
                    role: row.try_get("role")?,
                    payload: serde_json::from_str(&payload_json)?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Append transcript entries, or replace the transcript wholesale when
    /// compaction rewrites history.
    pub async fn append_agent_messages(
        &self,
        session_id: &str,
        messages: &[AppendAgentMessage],
        replace: bool,
    ) -> anyhow::Result<Vec<AgentMessageRecord>> {
        let mut tx = self.pool.begin().await?;
        // Acquire SQLite's write reservation before reading MAX(seq). A
        // deferred transaction that reads first can deadlock with another
        // append when both try to upgrade their shared locks.
        let result =
            sqlx::query("UPDATE agent_sessions SET updated_at = datetime('now') WHERE id = ?")
                .bind(session_id)
                .execute(&mut *tx)
                .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "agent session {session_id} does not exist"
        );
        if replace {
            sqlx::query("DELETE FROM agent_messages WHERE session_id = ?")
                .bind(session_id)
                .execute(&mut *tx)
                .await?;
        }
        let mut seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) FROM agent_messages WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_one(&mut *tx)
        .await?;
        for message in messages {
            seq += 1;
            sqlx::query(
                r#"INSERT INTO agent_messages(id, session_id, seq, role, payload_json)
                   VALUES(?, ?, ?, ?, ?)"#,
            )
            .bind(Uuid::new_v4().to_string())
            .bind(session_id)
            .bind(seq)
            .bind(&message.role)
            .bind(serde_json::to_string(&message.payload)?)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.agent_messages(session_id).await
    }

    pub async fn record_tool_execution(
        &self,
        execution: NewToolExecution,
    ) -> anyhow::Result<ToolExecutionRecord> {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO agent_tool_executions(
                   id, session_id, run_id, tool_call_id, tool, arguments_json, environment,
                   risk, status, exit_code, output_preview, artifact_id, truncated,
                   changed_paths_json, sandbox_json, approval_id, error, duration_ms)
               VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&id)
        .bind(&execution.session_id)
        .bind(&execution.run_id)
        .bind(&execution.tool_call_id)
        .bind(&execution.tool)
        .bind(serde_json::to_string(&execution.arguments)?)
        .bind(execution.environment.as_str())
        .bind(execution.risk.as_str())
        .bind(&execution.status)
        .bind(execution.exit_code)
        .bind(&execution.output_preview)
        .bind(&execution.artifact_id)
        .bind(i64::from(execution.truncated))
        .bind(serde_json::to_string(&execution.changed_paths)?)
        .bind(
            execution
                .sandbox
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(&execution.approval_id)
        .bind(&execution.error)
        .bind(execution.duration_ms.map(|value| value as i64))
        .execute(&self.pool)
        .await?;
        self.agent_tool_execution(&id).await
    }

    async fn agent_tool_execution(&self, id: &str) -> anyhow::Result<ToolExecutionRecord> {
        let row = sqlx::query(
            r#"SELECT e.id, e.session_id, e.run_id, e.tool_call_id, e.tool, e.arguments_json,
                      e.environment, e.risk, e.status, e.exit_code, e.output_preview,
                      e.artifact_id, e.truncated, e.changed_paths_json, e.sandbox_json,
                      e.approval_id, e.error, e.duration_ms, e.created_at,
                      a.execution_location_json AS approval_execution_location_json,
                      a.decided_by_client_id AS approval_decided_by_client_id
               FROM agent_tool_executions e
               LEFT JOIN agent_approvals a ON a.id = e.approval_id
               WHERE e.id = ?"#,
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        tool_execution_from_row(&row)
    }

    pub async fn list_tool_executions(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<ToolExecutionRecord>> {
        let rows = sqlx::query(
            r#"SELECT e.id, e.session_id, e.run_id, e.tool_call_id, e.tool, e.arguments_json,
                      e.environment, e.risk, e.status, e.exit_code, e.output_preview,
                      e.artifact_id, e.truncated, e.changed_paths_json, e.sandbox_json,
                      e.approval_id, e.error, e.duration_ms, e.created_at,
                      a.execution_location_json AS approval_execution_location_json,
                      a.decided_by_client_id AS approval_decided_by_client_id
               FROM agent_tool_executions e
               LEFT JOIN agent_approvals a ON a.id = e.approval_id
               WHERE e.session_id = ?
               ORDER BY e.created_at, e.rowid"#,
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(tool_execution_from_row).collect()
    }

    pub async fn create_approval(&self, approval: NewApproval) -> anyhow::Result<AgentApproval> {
        let id = Uuid::new_v4().to_string();
        let execution_location = self.execution_location().await?;
        sqlx::query(
            r#"INSERT INTO agent_approvals(
                   id, session_id, tool, arguments_json, arguments_hash, environment, risk,
                   scope_key, allow_session_scope, elevation_json, sandbox_json, summary,
                   execution_location_json, status)
               VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending')"#,
        )
        .bind(&id)
        .bind(&approval.session_id)
        .bind(&approval.tool)
        .bind(serde_json::to_string(&approval.arguments)?)
        .bind(&approval.arguments_hash)
        .bind(approval.environment.as_str())
        .bind(approval.risk.as_str())
        .bind(&approval.scope_key)
        .bind(i64::from(approval.allow_session_scope))
        .bind(serde_json::to_string(&approval.elevation)?)
        .bind(serde_json::to_string(&approval.sandbox)?)
        .bind(&approval.summary)
        .bind(serde_json::to_string(&execution_location)?)
        .execute(&self.pool)
        .await?;
        self.approval(&id).await
    }

    pub async fn approval(&self, id: &str) -> anyhow::Result<AgentApproval> {
        let row = sqlx::query(
            r#"SELECT id, session_id, tool, arguments_json, arguments_hash, environment, risk,
                      scope_key, allow_session_scope, elevation_json, sandbox_json, summary,
                      execution_location_json, status, scope, note, decided_at,
                      decided_by_client_id, created_at
               FROM agent_approvals WHERE id = ?"#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .with_context(|| format!("approval {id} does not exist"))?;
        approval_from_row(&row)
    }

    /// Whether a session-scope grant may be created for this approval.
    pub async fn approval_allows_session_scope(&self, id: &str) -> anyhow::Result<bool> {
        let flag: i64 =
            sqlx::query_scalar("SELECT allow_session_scope FROM agent_approvals WHERE id = ?")
                .bind(id)
                .fetch_one(&self.pool)
                .await?;
        Ok(flag != 0)
    }

    pub async fn pending_approvals(&self, session_id: &str) -> anyhow::Result<Vec<AgentApproval>> {
        self.expire_pending_approvals(None).await?;
        let rows = sqlx::query(
            r#"SELECT id, session_id, tool, arguments_json, arguments_hash, environment, risk,
                      scope_key, allow_session_scope, elevation_json, sandbox_json, summary,
                      execution_location_json, status, scope, note, decided_at,
                      decided_by_client_id, created_at
               FROM agent_approvals WHERE session_id = ? AND status = 'pending'
               ORDER BY created_at"#,
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(approval_from_row).collect()
    }

    /// Record the user's decision. Returns the updated approval, or an error if
    /// it was already decided or has expired.
    pub async fn decide_approval(
        &self,
        id: &str,
        approved: bool,
        scope: Option<ApprovalScope>,
        note: Option<String>,
        decided_by_client_id: Option<&str>,
    ) -> anyhow::Result<AgentApproval> {
        self.expire_pending_approvals(None).await?;
        let current = self.approval(id).await?;
        anyhow::ensure!(
            current.status == ApprovalStatus::Pending,
            "approval {id} was already {}",
            current.status.as_str()
        );
        let mut effective_scope = scope.unwrap_or(ApprovalScope::Once);
        if effective_scope == ApprovalScope::Session && !current.allow_session_scope {
            // Destructive and host actions never carry a standing grant, even
            // if the UI asks for one.
            effective_scope = ApprovalScope::Once;
        }
        let status = if approved {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Denied
        };
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"UPDATE agent_approvals
               SET status = ?, scope = ?, note = ?, decided_at = datetime('now'),
                   decided_by_client_id = ?
               WHERE id = ? AND status = 'pending'"#,
        )
        .bind(status.as_str())
        .bind(effective_scope.as_str())
        .bind(&note)
        .bind(decided_by_client_id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "approval {id} was decided concurrently"
        );

        if approved && effective_scope == ApprovalScope::Session && !current.scope_key.is_empty() {
            let key = grant_key(current.environment, &current.scope_key);
            sqlx::query(
                r#"INSERT OR IGNORE INTO agent_grants(session_id, grant_key, approval_id)
                   VALUES(?, ?, ?)"#,
            )
            .bind(&current.session_id)
            .bind(&key)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.approval(id).await
    }

    /// Spend a one-shot approval so it cannot authorize a second call.
    pub async fn consume_approval(&self, id: &str) -> anyhow::Result<()> {
        let result = sqlx::query(
            "UPDATE agent_approvals SET status = 'consumed' WHERE id = ? AND status = 'approved'",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "approval {id} is not available to consume"
        );
        Ok(())
    }

    /// Mark in-flight agent runs failed and expire every pending or unconsumed approval.
    ///
    /// A process restart cannot still be executing those runs; leaving
    /// `last_run_status = running` blocks worktree ops and keeps approvals live.
    pub async fn interrupt_running_agent_sessions(&self) -> anyhow::Result<u64> {
        let result = sqlx::query(
            r#"UPDATE agent_sessions SET last_run_status = 'failed', updated_at = datetime('now')
               WHERE last_run_status IN ('running', 'awaiting-approval')"#,
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            r#"UPDATE agent_approvals SET status = 'expired', decided_at = datetime('now')
               WHERE status IN ('pending', 'approved')"#,
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            r#"UPDATE agent_tool_executions
               SET status = 'failed',
                   error = COALESCE(error, 'Interrupted by daemon restart')
               WHERE status = 'awaiting-approval'"#,
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Return active subagents owned by the same client as the parent.
    pub async fn list_active_child_agent_sessions(
        &self,
        parent_id: &str,
        user_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        let rows = sqlx::query_scalar::<_, String>(
            r#"SELECT id FROM agent_sessions
               WHERE user_id = ?
                 AND id != ?
                 AND last_run_status IN ('running', 'awaiting-approval')
                 AND json_extract(runtime_metadata_json, '$.kind') = 'subagent'
                 AND json_extract(runtime_metadata_json, '$.parent_session_id') = ?"#,
        )
        .bind(user_id)
        .bind(parent_id)
        .bind(parent_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Expire stale pending approvals, and deny everything still pending for a
    /// session when the run is cancelled.
    pub async fn expire_pending_approvals(&self, session_id: Option<&str>) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let result =
            match session_id {
                Some(session_id) => sqlx::query(
                    r#"UPDATE agent_approvals SET status = 'expired', decided_at = datetime('now')
                       WHERE session_id = ? AND status = 'pending'"#,
                )
                .bind(session_id)
                .execute(&mut *tx)
                .await?,
                None => sqlx::query(
                    r#"UPDATE agent_approvals SET status = 'expired', decided_at = datetime('now')
                       WHERE status = 'pending'
                         AND created_at <= datetime('now', ?)"#,
                )
                .bind(format!("-{APPROVAL_TTL_SECONDS} seconds"))
                .execute(&mut *tx)
                .await?,
            };
        if result.rows_affected() > 0 {
            sqlx::query(
                r#"UPDATE agent_tool_executions
                   SET status = 'failed',
                       error = COALESCE(error, 'Approval expired')
                   WHERE status = 'awaiting-approval'
                     AND approval_id IN (
                         SELECT id FROM agent_approvals WHERE status = 'expired'
                     )"#,
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"UPDATE agent_sessions
                   SET last_run_status = 'idle', updated_at = datetime('now')
                   WHERE last_run_status = 'awaiting-approval'
                     AND NOT EXISTS (
                         SELECT 1 FROM agent_approvals
                         WHERE agent_approvals.session_id = agent_sessions.id
                           AND agent_approvals.status = 'pending'
                     )"#,
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(result.rows_affected())
    }

    pub async fn session_grants(&self, session_id: &str) -> anyhow::Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT grant_key FROM agent_grants WHERE session_id = ?")
                .bind(session_id)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn clear_session_grants(&self, session_id: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM agent_grants WHERE session_id = ?")
            .bind(session_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_artifact(
        &self,
        session_id: &str,
        kind: &str,
        path: &str,
        size_bytes: u64,
        mime_type: Option<&str>,
    ) -> anyhow::Result<String> {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO agent_artifacts(id, session_id, kind, path, size_bytes, mime_type)
               VALUES(?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&id)
        .bind(session_id)
        .bind(kind)
        .bind(path)
        .bind(size_bytes as i64)
        .bind(mime_type)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Filesystem path and size of a stored artifact.
    pub async fn artifact(&self, id: &str) -> anyhow::Result<(String, String, i64)> {
        let row =
            sqlx::query("SELECT session_id, path, size_bytes FROM agent_artifacts WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
                .with_context(|| format!("artifact {id} does not exist"))?;
        Ok((
            row.try_get("session_id")?,
            row.try_get("path")?,
            row.try_get("size_bytes")?,
        ))
    }
}

fn tool_execution_from_row(row: &sqlx::sqlite::SqliteRow) -> anyhow::Result<ToolExecutionRecord> {
    let arguments_json: String = row.try_get("arguments_json")?;
    let changed_paths_json: Option<String> = row.try_get("changed_paths_json")?;
    let sandbox_json: Option<String> = row.try_get("sandbox_json")?;
    let execution_location_json: Option<String> =
        row.try_get("approval_execution_location_json")?;
    let truncated: i64 = row.try_get("truncated")?;
    Ok(ToolExecutionRecord {
        id: row.try_get("id")?,
        session_id: row.try_get("session_id")?,
        run_id: row.try_get("run_id")?,
        tool_call_id: row.try_get("tool_call_id")?,
        tool: row.try_get("tool")?,
        arguments: serde_json::from_str(&arguments_json).unwrap_or(Value::Null),
        environment: row.try_get("environment")?,
        risk: row.try_get("risk")?,
        status: row.try_get("status")?,
        exit_code: row.try_get("exit_code")?,
        output_preview: row.try_get("output_preview")?,
        artifact_id: row.try_get("artifact_id")?,
        truncated: truncated != 0,
        changed_paths: changed_paths_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default(),
        sandbox: sandbox_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok()),
        approval_id: row.try_get("approval_id")?,
        execution_location: execution_location_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
        decided_by_client_id: row.try_get("approval_decided_by_client_id")?,
        error: row.try_get("error")?,
        duration_ms: row.try_get("duration_ms")?,
        created_at: row.try_get("created_at")?,
    })
}

fn approval_from_row(row: &sqlx::sqlite::SqliteRow) -> anyhow::Result<AgentApproval> {
    let arguments_json: String = row.try_get("arguments_json")?;
    let elevation_json: String = row.try_get("elevation_json")?;
    let sandbox_json: String = row.try_get("sandbox_json")?;
    let status: String = row.try_get("status")?;
    let environment: String = row.try_get("environment")?;
    let risk: String = row.try_get("risk")?;
    let scope: Option<String> = row.try_get("scope")?;
    let allow_session_scope: i64 = row.try_get("allow_session_scope")?;
    let execution_location_json: String = row.try_get("execution_location_json")?;
    Ok(AgentApproval {
        id: row.try_get("id")?,
        session_id: row.try_get("session_id")?,
        tool: row.try_get("tool")?,
        arguments: serde_json::from_str(&arguments_json).unwrap_or(Value::Null),
        arguments_hash: row.try_get("arguments_hash")?,
        environment: parse_environment(&environment),
        risk: parse_risk(&risk),
        scope_key: row.try_get("scope_key")?,
        allow_session_scope: allow_session_scope != 0,
        elevation: serde_json::from_str(&elevation_json)?,
        summary: row.try_get("summary")?,
        sandbox: serde_json::from_str(&sandbox_json)?,
        execution_location: serde_json::from_str(&execution_location_json)?,
        status: ApprovalStatus::parse(&status),
        scope: scope.as_deref().and_then(|value| match value {
            "session" => Some(ApprovalScope::Session),
            "once" => Some(ApprovalScope::Once),
            _ => None,
        }),
        note: row.try_get("note")?,
        decided_at: row.try_get("decided_at")?,
        decided_by_client_id: row.try_get("decided_by_client_id")?,
        created_at: row.try_get("created_at")?,
    })
}

/// Default sandbox description used when a row predates one.
pub fn unknown_sandbox() -> SandboxDescription {
    SandboxDescription {
        backend: "none".to_owned(),
        profile: "workspace".to_owned(),
        isolated: false,
        network: false,
        workspace_path: None,
        detail: "Sandbox state was not recorded for this call.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use brazier_protocol::agent_types::{RequestedPathAccess, arguments_hash};
    use serde_json::json;
    use tempfile::tempdir;

    async fn database() -> (tempfile::TempDir, Database) {
        let dir = tempdir().expect("temp dir");
        let db = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .expect("open database");
        (dir, db)
    }

    fn session_request(workspace: Option<&str>) -> CreateAgentSession {
        CreateAgentSession {
            title: Some("Test task".to_owned()),
            workspace_path: workspace.map(str::to_owned),
            model: "gguf:test".to_owned(),
            runtime_id: Some("light".to_owned()),
            permission_mode: None,
            permission_settings: None,
            enabled_tools: None,
            confine_to_worktree: false,
            confirm_elevated_permissions: false,
            computer_use_targets: None,
        }
    }

    #[tokio::test]
    async fn delegation_workspace_only_changes_for_inactive_children() -> anyhow::Result<()> {
        let (_dir, db) = database().await;
        let session = db.create_agent_session(session_request(None)).await?;
        let metadata = json!({"kind":"subagent","parent_session_id":"parent"});
        assert!(
            db.set_delegation_workspace(&session.id, "first", metadata.clone())
                .await
                .is_err()
        );
        db.update_agent_session(
            &session.id,
            UpdateAgentSession {
                runtime_metadata: Some(metadata.clone()),
                ..Default::default()
            },
        )
        .await?;
        db.set_delegation_workspace(&session.id, "first", metadata.clone())
            .await?;
        db.create_agent_run(&session.id, &session.user_id, "active", None, None)
            .await?
            .unwrap();
        assert!(
            db.set_delegation_workspace(&session.id, "second", metadata)
                .await
                .is_err()
        );
        assert_eq!(
            db.agent_session(&session.id)
                .await?
                .workspace_path
                .as_deref(),
            Some("first")
        );
        Ok(())
    }

    #[tokio::test]
    async fn delegation_inbox_and_recovery_do_not_replay_messages() -> anyhow::Result<()> {
        let (dir, db) = database().await;
        let parent = db.create_agent_session(session_request(None)).await?;
        let child = db.create_agent_session(session_request(None)).await?;
        let run = db
            .create_agent_run(&parent.id, &parent.user_id, "parent", None, None)
            .await?
            .unwrap();
        let registration = json!({"initialTask":"inspect","role":"reviewer"});
        db.patch_delegation(&run.id, &child.id, registration.clone())
            .await?;
        db.patch_delegation(&run.id, &child.id, json!({"model":"remote"}))
            .await?;
        assert!(
            db.create_delegated_run(&run.id, &child.id, "wrong-user", "child")
                .await?
                .is_none()
        );
        let child_run = db
            .create_delegated_run(&run.id, &child.id, &child.user_id, "child")
            .await?
            .unwrap();
        db.patch_delegation(&run.id, &child.id, registration)
            .await?;
        db.enqueue_delegation(&run.id, &child.id, "one").await?;
        db.enqueue_delegation(&run.id, &child.id, "two").await?;
        let (a, b) = tokio::join!(
            db.consume_delegation(&run.id, &child_run),
            db.consume_delegation(&run.id, &child_run)
        );
        let delivered = [a?, b?].into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(delivered, ["one\n\ntwo"]);
        db.enqueue_delegation(&run.id, &child.id, "after restart")
            .await?;
        drop(db);
        let db = Database::open(&dir.path().join("brazier.sqlite")).await?;
        db.recover_agent_runs().await?;
        let parents = db.interrupted_delegation_parents().await?;
        assert_eq!(parents.len(), 1);
        assert!(!parents[0].can_resume);
        db.allow_delegation_resume(&parents[0]).await?;
        assert!(db.interrupted_delegation_parents().await?[0].can_resume);
        assert!(db.allow_delegation_resume(&child_run).await.is_err());
        assert!(db.consume_delegation(&run.id, &child_run).await.is_err());
        let state = &db.delegations(&run.id).await?[0];
        assert_eq!(state["agent_id"], child.id);
        assert_eq!(state["childRunId"], child_run.id);
        assert_eq!(state["model"], "remote");
        assert_eq!(state["pending"], json!(["after restart"]));
        let messages = db.agent_messages(&child.id).await?;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].payload["text"], "inspect");
        assert_eq!(messages[1].payload["text"], "one\n\ntwo");
        Ok(())
    }

    #[tokio::test]
    async fn the_recent_report_survives_pruning_but_never_replaces_a_newer_run()
    -> anyhow::Result<()> {
        use crate::agent_run_store::RunUpdate;
        let (_dir, db) = database().await;
        let session = db.create_agent_session(session_request(None)).await?;
        let id = &session.id;
        assert!(db.latest_agent_run_completion(id).await?.is_none());
        let first = db
            .create_agent_run(id, &session.user_id, "a", None, None)
            .await?
            .unwrap();
        db.append_agent_run_event(&first, "text-delta", json!({}), None, RunUpdate::Event)
            .await?;
        db.append_agent_run_event(
            &first,
            "run-completed",
            json!({"summary":"Done","tool_call_count":2,"tool_calls":[{"args":{"text":"large edit"}}]}),
            None,
            RunUpdate::Terminal {
                status: "completed",
                error: None,
            },
        )
        .await?;
        assert_eq!(db.prune_completed_run_streams().await?, 1);
        let report = db.latest_agent_run_completion(id).await?.unwrap();
        assert_eq!(report["runId"], "a");
        assert_eq!(report["tool_call_count"], 2);
        assert!(report.get("tool_calls").is_none());
        let second = db
            .create_agent_run(id, &session.user_id, "b", None, None)
            .await?
            .unwrap();
        // Equal creation timestamps are possible with a fast local tool.
        sqlx::query("UPDATE agent_runs SET created_at = ? WHERE session_id = ?")
            .bind(&first.created_at)
            .bind(id)
            .execute(&db.pool)
            .await?;
        assert_eq!(db.list_agent_runs(id).await?[0].id, "b");
        assert!(db.latest_agent_run_completion(id).await?.is_none());
        db.append_agent_run_event(
            &second,
            "run-failed",
            json!({}),
            None,
            RunUpdate::Terminal {
                status: "failed",
                error: Some("failed"),
            },
        )
        .await?;
        assert!(db.latest_agent_run_completion(id).await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn pruning_only_touches_fragments_of_completed_runs() {
        use crate::agent_run_store::RunUpdate;
        let (_dir, db) = database().await;
        for (id, status) in [("done", "completed"), ("stopped", "cancelled")] {
            let session = db
                .create_agent_session(session_request(None))
                .await
                .unwrap();
            let run = db
                .create_agent_run(&session.id, &session.user_id, id, None, None)
                .await
                .unwrap()
                .unwrap();
            for kind in ["text-delta", "tool-completed", "prefill-progress"] {
                db.append_agent_run_event(&run, kind, json!({}), None, RunUpdate::Event)
                    .await
                    .unwrap();
            }
            let update = RunUpdate::Terminal {
                status,
                error: None,
            };
            db.append_agent_run_event(&run, "run-ended", json!({}), None, update)
                .await
                .unwrap();
        }
        let stopped = db.agent_run_events("stopped", 0).await.unwrap().len();
        assert_eq!(db.prune_completed_run_streams().await.unwrap(), 2);
        let kinds: Vec<_> = db
            .agent_run_events("done", 0)
            .await
            .unwrap()
            .iter()
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, ["run-started", "tool-completed", "run-ended"]);
        assert_eq!(
            db.agent_run_events("stopped", 0).await.unwrap().len(),
            stopped
        );
        assert_eq!(db.prune_completed_run_streams().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn agent_compaction_waits_for_another_writer() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(None))
            .await
            .unwrap();
        let run = db
            .create_agent_run(&session.id, &session.user_id, "compact", None, None)
            .await
            .unwrap()
            .unwrap();
        let mut writer = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("UPDATE agent_sessions SET title = 'Concurrent write' WHERE id = ?")
            .bind(&session.id)
            .execute(&mut *writer)
            .await
            .unwrap();
        let compact = db.compact_agent_run(
            &run,
            json!({"summary":"Earlier request","removedMessages":1}),
            Vec::new(),
        );
        tokio::pin!(compact);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut compact)
                .await
                .is_err()
        );
        writer.commit().await.unwrap();
        compact.await.unwrap();
        db.append_agent_run_event(
            &run,
            "text-delta",
            json!({"delta":"partial"}),
            None,
            crate::agent_run_store::RunUpdate::Event,
        )
        .await
        .unwrap();
        let (messages, replay) = db.agent_transcript(&session.id).await.unwrap();
        assert_eq!(messages[0].payload["text"], "Earlier request");
        assert_eq!(replay, Some(json!({"run":"compact","after":2,"through":3})));
        assert_eq!(
            db.agent_run_events(&run.id, 1).await.unwrap()[0]["type"],
            "compacted"
        );
    }

    fn elevation() -> AgentElevationRequest {
        AgentElevationRequest {
            reason: "Needs to build".to_owned(),
            proposed_command: Some("cargo test".to_owned()),
            requested_filesystem_paths: vec![RequestedPathAccess {
                path: "/etc/hosts".to_owned(),
                write: false,
            }],
            requested_network_access: false,
            requested_host_execution: false,
        }
    }

    fn new_approval(session_id: &str, allow_session_scope: bool) -> NewApproval {
        let arguments = json!({ "command": "cargo test" });
        NewApproval {
            session_id: session_id.to_owned(),
            tool: "shell_run".to_owned(),
            arguments_hash: arguments_hash("shell_run", &arguments),
            arguments,
            environment: AgentEnvironment::Sandbox,
            risk: ToolRiskLevel::Execute,
            scope_key: "run:cargo".to_owned(),
            allow_session_scope,
            elevation: elevation(),
            sandbox: unknown_sandbox(),
            summary: "Run `cargo test` in the sandbox".to_owned(),
        }
    }

    #[tokio::test]
    async fn sessions_round_trip_with_defaults() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        assert_eq!(session.permission_mode, AgentPermissionMode::Ask);
        assert!(session.permission_settings.auto_approve_sandboxed_actions);
        assert!(!session.permission_settings.auto_approve_host_actions);
        assert_eq!(session.last_run_status, "idle");

        let listed = db.list_agent_sessions().await.expect("list");
        assert_eq!(listed.len(), 1);

        let updated = db
            .update_agent_session(
                &session.id,
                UpdateAgentSession {
                    permission_mode: Some(AgentPermissionMode::SandboxOnly),
                    last_run_status: Some("completed".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .expect("update");
        assert_eq!(updated.permission_mode, AgentPermissionMode::SandboxOnly);
        assert_eq!(updated.last_run_status, "completed");
        // Untouched fields survive a partial update.
        assert_eq!(updated.model, "gguf:test");
        assert_eq!(updated.workspace_path.as_deref(), Some("/ws"));
    }

    #[tokio::test]
    async fn approve_for_me_is_a_permission_mode_that_round_trips() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(CreateAgentSession {
                permission_mode: Some(AgentPermissionMode::ApproveForMe),
                ..session_request(Some("/ws"))
            })
            .await
            .expect("create session");
        assert_eq!(session.permission_mode, AgentPermissionMode::ApproveForMe);
        let loaded = db.agent_session(&session.id).await.expect("get");
        assert_eq!(loaded.permission_mode, AgentPermissionMode::ApproveForMe);

        // Changing settings alone keeps the mode.
        let kept = db
            .update_agent_session(
                &session.id,
                UpdateAgentSession {
                    permission_settings: Some(AgentPermissionSettings {
                        approve_for_me: false,
                        ..loaded.permission_settings
                    }),
                    ..Default::default()
                },
            )
            .await
            .expect("update settings");
        assert_eq!(kept.permission_mode, AgentPermissionMode::ApproveForMe);

        let switched = db
            .update_agent_session(
                &session.id,
                UpdateAgentSession {
                    permission_mode: Some(AgentPermissionMode::Ask),
                    ..Default::default()
                },
            )
            .await
            .expect("switch mode");
        assert_eq!(switched.permission_mode, AgentPermissionMode::Ask);
        assert!(!switched.permission_settings.approve_for_me);
    }

    #[tokio::test]
    async fn interrupt_running_sessions_fails_them_and_expires_approvals() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        db.update_agent_session(
            &session.id,
            UpdateAgentSession {
                last_run_status: Some("running".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("mark running");
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .expect("hold");
        assert_eq!(approval.status, ApprovalStatus::Pending);

        let interrupted = db
            .interrupt_running_agent_sessions()
            .await
            .expect("interrupt");
        assert_eq!(interrupted, 1);
        let reloaded = db.agent_session(&session.id).await.expect("reload");
        assert_eq!(reloaded.last_run_status, "failed");
        let expired = db.approval(&approval.id).await.expect("approval");
        assert_eq!(expired.status, ApprovalStatus::Expired);
    }

    #[tokio::test]
    async fn workspace_system_prompt_is_shared_and_resettable() {
        let (_dir, db) = database().await;
        db.create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create first session");
        db.create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create second session");
        assert_eq!(
            db.agent_workspace_system_prompt(crate::users::ADMIN_USER_ID, "/ws")
                .await
                .unwrap(),
            None
        );

        db.set_agent_workspace_system_prompt(
            crate::users::ADMIN_USER_ID,
            "/ws",
            Some("Use snapshot tests."),
        )
        .await
        .unwrap();
        assert_eq!(
            db.agent_workspace_system_prompt(crate::users::ADMIN_USER_ID, "/ws")
                .await
                .unwrap(),
            Some("Use snapshot tests.".to_owned())
        );

        db.set_agent_workspace_system_prompt(crate::users::ADMIN_USER_ID, "/ws", None)
            .await
            .unwrap();
        assert_eq!(
            db.agent_workspace_system_prompt(crate::users::ADMIN_USER_ID, "/ws")
                .await
                .unwrap(),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remembered_workspaces_match_across_directory_symlinks() {
        let (dir, db) = database().await;
        let real = dir.path().join("project");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("alias");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        db.remember_agent_workspace(crate::users::ADMIN_USER_ID, link.to_str().unwrap())
            .await
            .unwrap();
        assert!(
            db.agent_workspace_is_remembered(crate::users::ADMIN_USER_ID, real.to_str().unwrap())
                .await
                .unwrap()
        );
        assert!(
            db.agent_workspace_is_remembered(crate::users::ADMIN_USER_ID, link.to_str().unwrap())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn clearing_a_workspace_is_distinct_from_leaving_it_alone() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let untouched = db
            .update_agent_session(
                &session.id,
                UpdateAgentSession {
                    title: Some("Renamed".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .expect("update");
        assert_eq!(untouched.workspace_path.as_deref(), Some("/ws"));

        let cleared = db
            .update_agent_session(
                &session.id,
                UpdateAgentSession {
                    workspace_path: Some(None),
                    ..Default::default()
                },
            )
            .await
            .expect("update");
        assert_eq!(cleared.workspace_path, None);
    }

    #[tokio::test]
    async fn invalid_session_patch_is_atomic() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");

        let error = db
            .update_agent_session(
                &session.id,
                UpdateAgentSession {
                    title: Some("Must not persist".to_owned()),
                    last_run_status: Some("surprising".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .expect_err("invalid status must fail");
        assert!(error.to_string().contains("invalid agent run status"));

        let unchanged = db.agent_session(&session.id).await.expect("reload");
        assert_eq!(unchanged.title, "Test task");
        assert_eq!(unchanged.last_run_status, "idle");
    }

    #[tokio::test]
    async fn missing_session_mutations_do_not_report_success() {
        let (_dir, db) = database().await;
        assert!(
            db.update_agent_session(
                "missing",
                UpdateAgentSession {
                    title: Some("No row".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .is_err()
        );
        assert!(db.delete_agent_session("missing").await.is_err());
        assert!(
            db.append_agent_messages("missing", &[], false)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn corrupt_restricted_tool_state_fails_closed() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(None))
            .await
            .expect("create session");
        sqlx::query("UPDATE agent_sessions SET enabled_tools_json = 'not-json' WHERE id = ?")
            .bind(&session.id)
            .execute(&db.pool)
            .await
            .expect("corrupt fixture");

        let error = db
            .agent_session(&session.id)
            .await
            .expect_err("corrupt restrictions must not become unrestricted");
        assert!(error.to_string().contains("decode enabled agent tools"));
    }

    #[tokio::test]
    async fn tool_selections_stored_under_old_names_are_read_under_the_current_ones() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(None))
            .await
            .expect("create session");
        sqlx::query("UPDATE agent_sessions SET enabled_tools_json = ? WHERE id = ?")
            .bind(r#"["fs_read","fs_patch","shell_run","git_status","fs_search","fs_find","fs_list","fs_write"]"#)
            .bind(&session.id)
            .execute(&db.pool)
            .await
            .expect("old fixture");

        let restored = db.agent_session(&session.id).await.expect("session");
        assert_eq!(
            restored.enabled_tools.expect("selection"),
            vec![
                "read",
                "edit",
                "bash",
                "git_status",
                "grep",
                "find",
                "ls",
                "write"
            ]
        );
    }

    #[tokio::test]
    async fn messages_append_in_order_and_can_be_replaced_by_compaction() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(None))
            .await
            .expect("create session");
        db.append_agent_messages(
            &session.id,
            &[
                AppendAgentMessage {
                    role: "user".to_owned(),
                    payload: json!({ "text": "one" }),
                },
                AppendAgentMessage {
                    role: "assistant".to_owned(),
                    payload: json!({ "text": "two" }),
                },
            ],
            false,
        )
        .await
        .expect("append");
        let more = db
            .append_agent_messages(
                &session.id,
                &[AppendAgentMessage {
                    role: "user".to_owned(),
                    payload: json!({ "text": "three" }),
                }],
                false,
            )
            .await
            .expect("append");
        assert_eq!(more.len(), 3);
        assert_eq!(
            more.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        let compacted = db
            .append_agent_messages(
                &session.id,
                &[AppendAgentMessage {
                    role: "user".to_owned(),
                    payload: json!({ "text": "summary" }),
                }],
                true,
            )
            .await
            .expect("replace");
        assert_eq!(compacted.len(), 1);
        assert_eq!(compacted[0].seq, 1);
    }

    #[tokio::test]
    async fn approving_with_session_scope_creates_a_grant() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .expect("create approval");
        assert_eq!(approval.status, ApprovalStatus::Pending);

        let decided = db
            .decide_approval(
                &approval.id,
                true,
                Some(ApprovalScope::Session),
                None,
                Some("test-client"),
            )
            .await
            .expect("decide");
        assert_eq!(decided.status, ApprovalStatus::Approved);
        assert_eq!(decided.scope, Some(ApprovalScope::Session));
        let grants = db.session_grants(&session.id).await.expect("grants");
        assert_eq!(grants, vec!["sandbox:run:cargo".to_owned()]);
    }

    #[tokio::test]
    async fn changing_the_session_authorization_context_revokes_grants_and_pending_approvals() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .unwrap();
        let granted = db
            .create_approval(new_approval(&session.id, true))
            .await
            .unwrap();
        db.decide_approval(
            &granted.id,
            true,
            Some(ApprovalScope::Session),
            None,
            Some("owner"),
        )
        .await
        .unwrap();
        let pending = db
            .create_approval(new_approval(&session.id, true))
            .await
            .unwrap();

        db.update_agent_session(
            &session.id,
            UpdateAgentSession {
                workspace_path: Some(Some("/different".to_owned())),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert!(db.session_grants(&session.id).await.unwrap().is_empty());
        assert_eq!(
            db.approval(&granted.id).await.unwrap().status,
            ApprovalStatus::Expired
        );
        assert_eq!(
            db.approval(&pending.id).await.unwrap().status,
            ApprovalStatus::Expired
        );
    }

    #[tokio::test]
    async fn changing_the_session_model_revokes_grants() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .unwrap();
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .unwrap();
        db.decide_approval(
            &approval.id,
            true,
            Some(ApprovalScope::Session),
            None,
            Some("owner"),
        )
        .await
        .unwrap();

        db.update_agent_session(
            &session.id,
            UpdateAgentSession {
                model: Some("different-model".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert!(db.session_grants(&session.id).await.unwrap().is_empty());
        assert_eq!(
            db.approval(&approval.id).await.unwrap().status,
            ApprovalStatus::Expired
        );
    }

    #[tokio::test]
    async fn approval_location_and_decision_actor_survive_recovery() {
        let (dir, db) = database().await;
        let identity = db.daemon_identity(Some("Studio Mac")).await.unwrap();
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .expect("create approval");
        assert_eq!(
            approval.execution_location.daemon_instance_id,
            identity.instance_id
        );
        assert_eq!(
            approval.execution_location.daemon_display_name,
            "Studio Mac"
        );

        // A location is a point-in-time audit snapshot, not a live label.
        db.daemon_identity(Some("Renamed daemon")).await.unwrap();
        db.decide_approval(
            &approval.id,
            false,
            Some(ApprovalScope::Once),
            Some("reviewed remotely".to_owned()),
            Some("client-42"),
        )
        .await
        .expect("decide approval");
        drop(db);

        let reopened = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .expect("reopen database");
        let recovered = reopened
            .approval(&approval.id)
            .await
            .expect("recover approval");
        assert_eq!(
            recovered.execution_location.daemon_instance_id,
            identity.instance_id
        );
        assert_eq!(
            recovered.execution_location.daemon_display_name,
            "Studio Mac"
        );
        assert_eq!(recovered.decided_by_client_id.as_deref(), Some("client-42"));
        assert_eq!(recovered.status, ApprovalStatus::Denied);
    }

    #[tokio::test]
    async fn concurrent_appends_allocate_distinct_sequence_numbers() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let first_db = db.clone();
        let first_session = session.id.clone();
        let second_db = db.clone();
        let second_session = session.id.clone();

        let (first, second) = tokio::join!(
            async move {
                first_db
                    .append_agent_messages(
                        &first_session,
                        &[AppendAgentMessage {
                            role: "user".to_owned(),
                            payload: json!({ "text": "first" }),
                        }],
                        false,
                    )
                    .await
            },
            async move {
                second_db
                    .append_agent_messages(
                        &second_session,
                        &[AppendAgentMessage {
                            role: "user".to_owned(),
                            payload: json!({ "text": "second" }),
                        }],
                        false,
                    )
                    .await
            }
        );
        first.expect("first append");
        second.expect("second append");

        let messages = db.agent_messages(&session.id).await.expect("messages");
        assert_eq!(
            messages
                .iter()
                .map(|message| message.seq)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        let mut texts = messages
            .iter()
            .map(|message| message.payload["text"].as_str().expect("text"))
            .collect::<Vec<_>>();
        texts.sort_unstable();
        assert_eq!(texts, vec!["first", "second"]);
    }

    #[tokio::test]
    async fn session_scope_is_downgraded_when_the_policy_forbids_it() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let approval = db
            .create_approval(new_approval(&session.id, false))
            .await
            .expect("create approval");
        let decided = db
            .decide_approval(
                &approval.id,
                true,
                Some(ApprovalScope::Session),
                None,
                Some("test-client"),
            )
            .await
            .expect("decide");
        assert_eq!(decided.scope, Some(ApprovalScope::Once));
        assert!(
            db.session_grants(&session.id)
                .await
                .expect("grants")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn an_approval_cannot_be_decided_twice_or_reused() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .expect("create approval");
        db.decide_approval(
            &approval.id,
            true,
            Some(ApprovalScope::Once),
            None,
            Some("test-client"),
        )
        .await
        .expect("first decision");
        assert!(
            db.decide_approval(
                &approval.id,
                true,
                Some(ApprovalScope::Once),
                None,
                Some("racing-client"),
            )
            .await
            .is_err(),
            "a decided approval must not be re-decided"
        );
        db.consume_approval(&approval.id).await.expect("consume");
        assert!(
            db.consume_approval(&approval.id).await.is_err(),
            "a consumed approval must not be claimed again"
        );
        let spent = db.approval(&approval.id).await.expect("read");
        assert_eq!(spent.status, ApprovalStatus::Consumed);
    }

    #[tokio::test]
    async fn concurrent_consumers_cannot_claim_the_same_approval() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .expect("create approval");
        db.decide_approval(
            &approval.id,
            true,
            Some(ApprovalScope::Once),
            None,
            Some("test-client"),
        )
        .await
        .expect("approve");

        let first_db = db.clone();
        let first_id = approval.id.clone();
        let second_db = db.clone();
        let second_id = approval.id.clone();
        let (first, second) = tokio::join!(
            async move { first_db.consume_approval(&first_id).await },
            async move { second_db.consume_approval(&second_id).await }
        );
        assert_ne!(
            first.is_ok(),
            second.is_ok(),
            "exactly one concurrent consumer must claim the approval"
        );
    }

    #[tokio::test]
    async fn cancelling_a_session_expires_pending_approvals() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        db.create_approval(new_approval(&session.id, true))
            .await
            .expect("create approval");
        let expired = db
            .expire_pending_approvals(Some(&session.id))
            .await
            .expect("expire");
        assert_eq!(expired, 1);
        assert!(
            db.pending_approvals(&session.id)
                .await
                .expect("pending")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn pending_approvals_expires_overdue_rows_automatically() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        let approval = db
            .create_approval(new_approval(&session.id, true))
            .await
            .expect("create approval");
        sqlx::query(
            "UPDATE agent_approvals SET created_at = datetime('now', '-1 hour') WHERE id = ?",
        )
        .bind(&approval.id)
        .execute(&db.pool)
        .await
        .expect("backdate approval");

        assert!(
            db.pending_approvals(&session.id)
                .await
                .expect("pending")
                .is_empty(),
            "overdue approval must not be returned as pending"
        );
        let stored = db.approval(&approval.id).await.expect("get approval");
        assert_eq!(stored.status, ApprovalStatus::Expired);
    }

    #[tokio::test]
    async fn tool_executions_are_recorded_for_the_timeline() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        db.record_tool_execution(NewToolExecution {
            session_id: session.id.clone(),
            run_id: Some("run-1".to_owned()),
            tool_call_id: Some("call-1".to_owned()),
            tool: "shell_run".to_owned(),
            arguments: json!({ "command": "ls" }),
            environment: AgentEnvironment::Sandbox,
            risk: ToolRiskLevel::Execute,
            status: "completed".to_owned(),
            exit_code: Some(0),
            output_preview: Some("Cargo.toml".to_owned()),
            artifact_id: None,
            truncated: true,
            changed_paths: vec!["src/main.rs".to_owned()],
            sandbox: Some(unknown_sandbox()),
            approval_id: None,
            error: None,
            duration_ms: Some(42),
        })
        .await
        .expect("record");
        let records = db.list_tool_executions(&session.id).await.expect("list");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].tool, "shell_run");
        assert!(records[0].truncated);
        assert_eq!(records[0].changed_paths, vec!["src/main.rs".to_owned()]);
        assert_eq!(records[0].duration_ms, Some(42));
    }

    #[tokio::test]
    async fn deleting_a_session_removes_its_children() {
        let (_dir, db) = database().await;
        let session = db
            .create_agent_session(session_request(Some("/ws")))
            .await
            .expect("create session");
        db.append_agent_messages(
            &session.id,
            &[AppendAgentMessage {
                role: "user".to_owned(),
                payload: json!({ "text": "hi" }),
            }],
            false,
        )
        .await
        .expect("append");
        db.delete_agent_session(&session.id).await.expect("delete");
        assert!(db.agent_session(&session.id).await.is_err());
        assert!(
            db.agent_messages(&session.id)
                .await
                .expect("messages")
                .is_empty()
        );
    }
}
