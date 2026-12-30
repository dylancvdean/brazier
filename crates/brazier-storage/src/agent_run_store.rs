use brazier_protocol::agent_types::AppendAgentMessage;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, Sqlite, Transaction};
use uuid::Uuid;

use crate::db::Database;

pub(crate) mod delegation;

pub(crate) async fn migrate(tx: &mut Transaction<'_, Sqlite>) -> anyhow::Result<()> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE agent_runs (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
            model TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN (
                'running', 'awaiting-approval', 'completed', 'failed', 'cancelled', 'interrupted'
            )),
            can_resume INTEGER NOT NULL DEFAULT 1,
            next_sequence INTEGER NOT NULL DEFAULT 0,
            approval_id TEXT,
            error TEXT,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
            updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
        );
        CREATE INDEX agent_runs_by_session ON agent_runs(session_id, created_at, id);
        CREATE UNIQUE INDEX agent_runs_one_active ON agent_runs(session_id)
            WHERE status IN ('running', 'awaiting-approval', 'interrupted');
        CREATE TABLE agent_run_events (
            run_id TEXT NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
            sequence INTEGER NOT NULL,
            payload TEXT NOT NULL,
            PRIMARY KEY(run_id, sequence)
        );
        "#,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunRecord {
    pub id: String,
    pub session_id: String,
    pub model: String,
    pub status: String,
    pub can_resume: bool,
    pub approval_id: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl AgentRunRecord {
    pub fn is_live(&self) -> bool {
        matches!(self.status.as_str(), "running" | "awaiting-approval")
    }
}

#[derive(Debug)]
pub enum RunUpdate<'a> {
    Event,
    ToolsPending,
    Checkpoint,
    AwaitingApproval(&'a str),
    ApprovalResolved,
    Terminal {
        status: &'static str,
        error: Option<&'a str>,
    },
}

async fn append_event(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: &str,
    session_id: &str,
    event_type: &str,
    mut fields: Value,
    message: Option<&AppendAgentMessage>,
) -> anyhow::Result<()> {
    let (sequence, timestamp): (i64, String) = sqlx::query_as(
        "UPDATE agent_runs SET next_sequence = next_sequence + 1,
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?
         RETURNING next_sequence, updated_at",
    )
    .bind(run_id)
    .fetch_one(&mut **tx)
    .await?;
    if let Some(message) = message {
        let mut payload = message.payload.clone();
        payload["timestamp"] = json!(timestamp);
        sqlx::query(
            "INSERT INTO agent_messages (id, session_id, seq, role, payload_json)
             SELECT ?, ?, COALESCE(MAX(seq), 0) + 1, ?, ?
             FROM agent_messages WHERE session_id = ?",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(session_id)
        .bind(&message.role)
        .bind(payload.to_string())
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
        fields["message"] = payload;
    }
    fields["type"] = json!(event_type);
    fields["sessionId"] = json!(session_id);
    fields["runId"] = json!(run_id);
    fields["timestamp"] = json!(timestamp);
    fields["sequence"] = json!(sequence);
    sqlx::query("INSERT INTO agent_run_events(run_id, sequence, payload) VALUES(?, ?, ?)")
        .bind(run_id)
        .bind(sequence)
        .bind(fields.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn update_session_status(
    tx: &mut Transaction<'_, Sqlite>,
    session_id: &str,
    status: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE agent_sessions SET last_run_status = ?, updated_at = datetime('now') WHERE id = ?",
    )
    .bind(if status == "interrupted" {
        "failed"
    } else {
        status
    })
    .bind(session_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Database {
    pub async fn compact_agent_run(
        &self,
        run: &AgentRunRecord,
        mut state: Value,
        mut kept: Vec<Value>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let timestamp: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')")
            .fetch_one(&mut *tx)
            .await?;
        state["compactedAt"] = json!(timestamp);
        let removed = state["removedMessages"]
            .as_u64()
            .is_some_and(|count| count > 0);
        let previously_removed: bool = sqlx::query_scalar(
            "SELECT COALESCE(json_extract(compaction_json, '$.instructionsCompacted'), 0)
                 OR COALESCE(json_extract(compaction_json, '$.removedMessages'), 0) > 0
             FROM agent_sessions WHERE id = ?",
        )
        .bind(&run.session_id)
        .fetch_one(&mut *tx)
        .await?;
        state["instructionsCompacted"] = json!(removed || previously_removed);
        if removed {
            kept.insert(
                0,
                json!({"role":"system","text":state["summary"],"timestamp":timestamp,"activeGoal":state["activeGoal"],"turnMode":state["turnMode"],
                    "narrative":state["narrative"],"carriedRequests":state["carriedRequests"]}),
            );
        }
        let changed = sqlx::query(
            "UPDATE agent_sessions SET compaction_json = ?, updated_at = datetime('now')
             WHERE id = ? AND EXISTS (
                 SELECT 1 FROM agent_runs WHERE id = ? AND session_id = ? AND status = 'running'
             )",
        )
        .bind(state.to_string())
        .bind(&run.session_id)
        .bind(&run.id)
        .bind(&run.session_id)
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(changed.rows_affected() == 1, "agent run is not active");
        sqlx::query("DELETE FROM agent_messages WHERE session_id = ?")
            .bind(&run.session_id)
            .execute(&mut *tx)
            .await?;
        for (index, payload) in kept.iter().enumerate() {
            let role = payload["role"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("message missing role"))?;
            sqlx::query(
                "INSERT INTO agent_messages (id, session_id, seq, role, payload_json)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&run.session_id)
            .bind(index as i64 + 1)
            .bind(role)
            .bind(payload.to_string())
            .execute(&mut *tx)
            .await?;
        }
        append_event(
            &mut tx,
            &run.id,
            &run.session_id,
            "compacted",
            json!({
                "state": state, "keptMessages": kept,
            }),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Drop the streaming fragments of completed runs. Their text is already in
    /// committed messages, yet the fragments made up most of the database.
    /// Unfinished runs keep theirs: that can be the only copy.
    pub async fn prune_completed_run_streams(&self) -> anyhow::Result<u64> {
        // An untouched run still has every sequence it ever allocated.
        let runs: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM agent_runs r WHERE status = 'completed' AND next_sequence = (
                 SELECT COUNT(*) FROM agent_run_events e WHERE e.run_id = r.id
             )",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut removed = 0;
        for run in runs {
            // One run per transaction, so live agents are never blocked for long.
            removed += sqlx::query(
                "DELETE FROM agent_run_events WHERE run_id = ?
                 AND json_extract(payload, '$.type')
                     IN ('text-delta', 'prefill-progress', 'model-loading')",
            )
            .bind(run)
            .execute(&self.pool)
            .await?
            .rows_affected();
        }
        Ok(removed)
    }

    pub async fn create_agent_run(
        &self,
        session_id: &str,
        user_id: &str,
        run_id: &str,
        message: Option<&AppendAgentMessage>,
        model_override: Option<&str>,
    ) -> anyhow::Result<Option<AgentRunRecord>> {
        let mut tx = self.pool.begin().await?;
        let run = Self::insert_run(
            &mut tx,
            session_id,
            user_id,
            run_id,
            message,
            model_override,
        )
        .await?;
        tx.commit().await?;
        Ok(run)
    }

    async fn insert_run(
        tx: &mut Transaction<'_, Sqlite>,
        session_id: &str,
        user_id: &str,
        run_id: &str,
        message: Option<&AppendAgentMessage>,
        model_override: Option<&str>,
    ) -> anyhow::Result<Option<AgentRunRecord>> {
        let mut run: Option<AgentRunRecord> = sqlx::query_as(
            "INSERT INTO agent_runs(id, session_id, model, status, can_resume)
             SELECT ?, id, COALESCE(?, model), 'running', ? FROM agent_sessions
             WHERE id = ? AND user_id = ? AND last_run_status NOT IN ('running', 'awaiting-approval')
             ON CONFLICT DO NOTHING RETURNING *",
        )
        .bind(run_id)
        .bind(model_override)
        .bind(message.is_some())
        .bind(session_id)
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(run) = &mut run {
            update_session_status(tx, session_id, "running").await?;
            append_event(tx, run_id, session_id, "run-started", json!({}), None).await?;
            if let Some(message) = message {
                append_event(
                    tx,
                    run_id,
                    session_id,
                    "message-committed",
                    json!({}),
                    Some(message),
                )
                .await?;
            }
            run.updated_at = sqlx::query_scalar("SELECT updated_at FROM agent_runs WHERE id = ?")
                .bind(run_id)
                .fetch_one(&mut **tx)
                .await?;
        }
        Ok(run)
    }

    pub async fn agent_run(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> anyhow::Result<Option<AgentRunRecord>> {
        Ok(
            sqlx::query_as("SELECT * FROM agent_runs WHERE session_id = ? AND id = ?")
                .bind(session_id)
                .bind(run_id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// The run that already read this steered message, if one did.
    pub async fn run_steered_by(
        &self,
        session_id: &str,
        steer_id: &str,
    ) -> anyhow::Result<Option<AgentRunRecord>> {
        Ok(sqlx::query_as(
            "SELECT r.* FROM agent_runs r WHERE r.session_id = ? AND EXISTS (
                 SELECT 1 FROM agent_run_events e WHERE e.run_id = r.id
                 AND json_extract(e.payload, '$.message.steerId') = ?
             ) LIMIT 1",
        )
        .bind(session_id)
        .bind(steer_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn list_agent_runs(&self, session_id: &str) -> anyhow::Result<Vec<AgentRunRecord>> {
        Ok(sqlx::query_as(
            "SELECT * FROM agent_runs WHERE session_id = ? ORDER BY created_at DESC, rowid DESC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Retrieve only the last run's terminal event. A newer unfinished or
    /// failed run must hide the older report. Ties within a millisecond use
    /// insertion order, just like list_agent_runs. Stream pruning keeps the
    /// original sequence numbers, so this is a single indexed event lookup.
    /// Omit duplicate tool arguments and results, which can contain large edits.
    pub async fn latest_agent_run_completion(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<Value>> {
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT json_remove(e.payload, '$.tool_calls') FROM (
                SELECT id, next_sequence, status FROM agent_runs
                WHERE session_id = ? ORDER BY created_at DESC, rowid DESC LIMIT 1
             ) r JOIN agent_run_events e ON e.run_id = r.id AND e.sequence = r.next_sequence
             WHERE r.status = 'completed'",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        let event = payload
            .map(|raw| serde_json::from_str::<Value>(&raw))
            .transpose()?;
        Ok(event.filter(|e| e["type"] == "run-completed" && e["sessionId"] == session_id))
    }

    pub async fn agent_run_events(&self, run_id: &str, after: i64) -> anyhow::Result<Vec<Value>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT payload FROM agent_run_events WHERE run_id = ? AND sequence > ?
             ORDER BY sequence LIMIT 128",
        )
        .bind(run_id)
        .bind(after)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| serde_json::from_str(&row).map_err(Into::into))
            .collect()
    }

    pub async fn append_agent_run_event(
        &self,
        run: &AgentRunRecord,
        event_type: &str,
        fields: Value,
        message: Option<&AppendAgentMessage>,
        update: RunUpdate<'_>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let terminal = matches!(update, RunUpdate::Terminal { .. });
        let (status, resumable, approval, error) = match update {
            RunUpdate::Event => (None, None, None, None),
            RunUpdate::ToolsPending => (None, Some(false), None, None),
            RunUpdate::Checkpoint => (None, Some(true), None, None),
            RunUpdate::AwaitingApproval(id) => (Some("awaiting-approval"), None, Some(id), None),
            RunUpdate::ApprovalResolved => (Some("running"), None, None, None),
            RunUpdate::Terminal { status, error } => (Some(status), Some(false), None, error),
        };
        let changed = sqlx::query(
            "UPDATE agent_runs SET status = COALESCE(?1, status),
             can_resume = COALESCE(?2, can_resume),
             approval_id = CASE WHEN ?1 IS NULL THEN approval_id ELSE ?3 END, error = ?4
             WHERE id = ?5 AND status IN ('running', 'awaiting-approval', 'interrupted')",
        )
        .bind(status)
        .bind(resumable)
        .bind(approval)
        .bind(error)
        .bind(&run.id)
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(changed.rows_affected() == 1, "agent run is not active");
        if let Some(status) = status {
            update_session_status(&mut tx, &run.session_id, status).await?;
        }
        if terminal && let Some(message) = message {
            append_event(
                &mut tx,
                &run.id,
                &run.session_id,
                "message-committed",
                json!({}),
                Some(message),
            )
            .await?;
        }
        append_event(
            &mut tx,
            &run.id,
            &run.session_id,
            event_type,
            fields,
            if terminal { None } else { message },
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn resume_agent_run(
        &self,
        run: &AgentRunRecord,
    ) -> anyhow::Result<Option<AgentRunRecord>> {
        let mut tx = self.pool.begin().await?;
        let mut resumed: Option<AgentRunRecord> = sqlx::query_as(
            "UPDATE agent_runs SET status = 'running' WHERE id = ?
             AND status = 'interrupted' AND can_resume RETURNING *",
        )
        .bind(&run.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(resumed) = &mut resumed {
            update_session_status(&mut tx, &run.session_id, "running").await?;
            append_event(
                &mut tx,
                &run.id,
                &run.session_id,
                "run-resumed",
                json!({}),
                None,
            )
            .await?;
            resumed.updated_at =
                sqlx::query_scalar("SELECT updated_at FROM agent_runs WHERE id = ?")
                    .bind(&run.id)
                    .fetch_one(&mut *tx)
                    .await?;
        }
        tx.commit().await?;
        Ok(resumed)
    }

    pub async fn recover_agent_runs(&self) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let interrupted: Vec<AgentRunRecord> = sqlx::query_as(
            "UPDATE agent_runs SET status = 'interrupted', approval_id = NULL
             WHERE status IN ('running', 'awaiting-approval') RETURNING *",
        )
        .fetch_all(&mut *tx)
        .await?;
        for run in interrupted {
            sqlx::query(
                "UPDATE agent_approvals SET status = 'expired', decided_at = datetime('now')
                 WHERE session_id = ? AND status = 'pending'",
            )
            .bind(&run.session_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE agent_tool_executions SET status = 'failed', error = 'Approval expired'
                 WHERE session_id = ? AND status = 'awaiting-approval' AND approval_id IN (
                     SELECT id FROM agent_approvals WHERE session_id = ? AND status = 'expired'
                 )",
            )
            .bind(&run.session_id)
            .bind(&run.session_id)
            .execute(&mut *tx)
            .await?;
            update_session_status(&mut tx, &run.session_id, "interrupted").await?;
            append_event(
                &mut tx,
                &run.id,
                &run.session_id,
                "run-interrupted",
                json!({ "canResume": run.can_resume }),
                None,
            )
            .await?;
        }
        sqlx::query(
            "UPDATE agent_sessions SET last_run_status = 'interrupted', updated_at = datetime('now')
             WHERE last_run_status IN ('running', 'awaiting-approval')
             AND NOT EXISTS (SELECT 1 FROM agent_runs WHERE session_id = agent_sessions.id)",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
