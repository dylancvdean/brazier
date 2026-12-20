//! Durable parent-owned child state, follow-up inboxes and shared inference budgets.
use super::{
    AgentRunRecord, AppendAgentMessage, Database, Sqlite, Transaction, Value, append_event, json,
};
use anyhow::{Result, ensure};

pub(crate) async fn migrate(tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
    sqlx::raw_sql(
        "CREATE TABLE agent_delegations (
            parent_run_id TEXT NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
            child_session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
            state TEXT NOT NULL,
            pending TEXT NOT NULL DEFAULT '[]',
            PRIMARY KEY(parent_run_id,child_session_id)
        );
        CREATE INDEX agent_delegations_by_child ON agent_delegations(child_session_id);
        CREATE TABLE agent_delegation_budgets (
            parent_run_id TEXT PRIMARY KEY REFERENCES agent_runs(id) ON DELETE CASCADE,
            turns INTEGER NOT NULL CHECK(turns >= 0),
            bytes INTEGER NOT NULL CHECK(bytes >= 0)
        );",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Database {
    /// Public session history excludes private actor IDs, authorization inputs
    /// and undelivered messages. Read all runs in a single snapshot.
    pub async fn session_delegations(&self, session: &str) -> Result<Vec<Value>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT json_remove(d.state,'$.actor','$.user','$.writer','$.source','$.allPaths','$.patchPaths')
             FROM agent_runs r JOIN agent_delegations d ON r.id=d.parent_run_id
             WHERE r.session_id=? ORDER BY d.rowid",
        ).bind(session).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| Ok(serde_json::from_str(&row)?))
            .collect()
    }

    pub async fn stop_delegation(&self, parent: &str, child: &str) -> Result<()> {
        let changed = sqlx::query(
            "UPDATE agent_delegations SET pending='[]', state=json_set(state,'$.stopped',json('true'))
             WHERE parent_run_id=? AND child_session_id=?",
        )
        .bind(parent)
        .bind(child)
        .execute(&self.pool)
        .await?;
        ensure!(changed.rows_affected() == 1, "Unknown child");
        Ok(())
    }

    pub async fn stop_delegations(&self, parent: &str) -> Result<()> {
        sqlx::query(
            "UPDATE agent_delegations SET pending='[]',
             state=json_set(state,'$.stopped',json('true'),'$.status','cancelled',
                 '$.approvalId',NULL,'$.approvals',json('[]'),
                 '$.recoveryState',CASE WHEN json_extract(state,'$.worktreePath') IS NOT NULL
                    THEN 'needs-review' ELSE 'cancelled' END)
             WHERE parent_run_id=? AND (json_extract(state,'$.status') IN ('queued','running','awaiting-approval')
                OR json_array_length(pending)>0)"
        ).bind(parent).execute(&self.pool).await?;
        Ok(())
    }

    /// Merge only the supplied fields. The initial task is queued on insertion
    /// only, so retrying registration after a crash cannot enqueue it twice.
    pub async fn patch_delegation(
        &self,
        parent: &str,
        child: &str,
        mut patch: Value,
    ) -> Result<()> {
        let fields = patch
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("Expected delegation object"))?;
        let initial = fields.get("initialTask").cloned();
        ensure!(
            initial.as_ref().is_none_or(Value::is_string),
            "Expected initial task text"
        );
        fields.remove("agent_id");
        fields.remove("pending");
        let pending: Vec<_> = initial.into_iter().collect();
        let changed = sqlx::query(
            "INSERT INTO agent_delegations(parent_run_id,child_session_id,state,pending)
             SELECT ?1,?2,?3,?4 FROM agent_runs r
             JOIN agent_sessions p ON p.id=r.session_id
             JOIN agent_sessions c ON c.user_id=p.user_id AND c.id<>p.id
             WHERE r.id=?1 AND c.id=?2
             ON CONFLICT(parent_run_id,child_session_id) DO UPDATE SET state=json_patch(state, excluded.state)",
        )
        .bind(parent)
        .bind(child)
        .bind(patch.to_string())
        .bind(serde_json::to_string(&pending)?)
        .execute(&self.pool)
        .await?;
        ensure!(changed.rows_affected() == 1, "Invalid delegation");
        Ok(())
    }

    pub async fn delegations(&self, parent: &str) -> Result<Vec<Value>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT child_session_id,state,pending FROM agent_delegations
             WHERE parent_run_id=? ORDER BY rowid",
        )
        .bind(parent)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(child, state, pending)| {
                let mut value: Value = serde_json::from_str(&state)?;
                value["agent_id"] = json!(child);
                value["pending"] = serde_json::from_str(&pending)?;
                Ok(value)
            })
            .collect()
    }

    pub async fn enqueue_delegation(&self, parent: &str, child: &str, message: &str) -> Result<()> {
        ensure!(
            !message.trim().is_empty() && message.len() <= 65536,
            "Invalid child message"
        );
        let changed = sqlx::query(
            "UPDATE agent_delegations SET pending=json_insert(pending,'$[#]',?)
             WHERE parent_run_id=? AND child_session_id=? AND json_array_length(pending)<8",
        )
        .bind(message)
        .bind(parent)
        .bind(child)
        .execute(&self.pool)
        .await?;
        ensure!(changed.rows_affected() == 1, "Unknown child or inbox full");
        Ok(())
    }

    /// The run, its first message, and the queue acknowledgement commit together.
    pub async fn create_delegated_run(
        &self,
        parent: &str,
        child: &str,
        user: &str,
        id: &str,
    ) -> Result<Option<AgentRunRecord>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(text) = pending_text(&mut tx, parent, child).await? else {
            return Ok(None);
        };
        let message = user_message(&text);
        let Some(run) = Self::insert_run(&mut tx, child, user, id, Some(&message), None).await?
        else {
            return Ok(None);
        };
        sqlx::query(
            "UPDATE agent_delegations SET pending='[]',
             state=json_set(state,'$.childRunId',?,'$.status','running')
             WHERE parent_run_id=? AND child_session_id=?",
        )
        .bind(id)
        .bind(parent)
        .bind(child)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(run))
    }

    pub async fn consume_delegation(
        &self,
        parent: &str,
        run: &AgentRunRecord,
    ) -> Result<Option<String>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(text) = pending_text(&mut tx, parent, &run.session_id).await? else {
            return Ok(None);
        };
        let changed = sqlx::query(
            "UPDATE agent_delegations SET pending='[]' WHERE parent_run_id=?1 AND child_session_id=?2
             AND json_extract(state,'$.childRunId')=?3 AND EXISTS (
                 SELECT 1 FROM agent_runs WHERE id=?3 AND session_id=?2 AND status='running'
             )",
        )
        .bind(parent)
        .bind(&run.session_id)
        .bind(&run.id)
        .execute(&mut *tx)
        .await?;
        ensure!(changed.rows_affected() == 1, "Child run is not active");
        append_event(
            &mut tx,
            &run.id,
            &run.session_id,
            "message-committed",
            json!({}),
            Some(&user_message(&text)),
        )
        .await?;
        tx.commit().await?;
        Ok(Some(text))
    }

    pub async fn delegation_budget(&self, parent: &str) -> Result<Option<(usize, usize)>> {
        let row: Option<(i64, i64)> = sqlx::query_as(
            "SELECT turns,bytes FROM agent_delegation_budgets WHERE parent_run_id=?",
        )
        .bind(parent)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(turns, bytes)| (turns as usize, bytes as usize)))
    }

    pub async fn charge_delegation(
        &self,
        parent: &str,
        initial: (usize, usize),
        input_bytes: usize,
    ) -> Result<(usize, usize)> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO agent_delegation_budgets(parent_run_id,turns,bytes)
             VALUES (?,?,?) ON CONFLICT DO NOTHING",
        )
        .bind(parent)
        .bind(i64::try_from(initial.0)?)
        .bind(i64::try_from(initial.1)?)
        .execute(&mut *tx)
        .await?;
        let row: Option<(i64, i64)> = sqlx::query_as(
            "UPDATE agent_delegation_budgets SET turns=turns-1,bytes=bytes-?1
             WHERE parent_run_id=?2 AND turns>0 AND bytes>=?1 RETURNING turns,bytes",
        )
        .bind(i64::try_from(input_bytes)?)
        .bind(parent)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let (turns, bytes) = row.ok_or_else(|| {
            anyhow::anyhow!("Shared subagent model turn or input byte budget exhausted.")
        })?;
        Ok((turns as usize, bytes as usize))
    }

    pub async fn interrupted_delegation_parents(&self) -> Result<Vec<AgentRunRecord>> {
        Ok(sqlx::query_as(
            "SELECT * FROM agent_runs WHERE status='interrupted' AND EXISTS
            (SELECT 1 FROM agent_delegations WHERE parent_run_id=agent_runs.id)",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn allow_delegation_resume(&self, run: &AgentRunRecord) -> Result<()> {
        let changed = sqlx::query(
            "UPDATE agent_runs SET can_resume=1
            WHERE id=? AND session_id=? AND status='interrupted'
            AND EXISTS (SELECT 1 FROM agent_delegations WHERE parent_run_id=agent_runs.id)",
        )
        .bind(&run.id)
        .bind(&run.session_id)
        .execute(&self.pool)
        .await?;
        ensure!(
            changed.rows_affected() == 1,
            "Expected interrupted delegation parent"
        );
        Ok(())
    }

    pub async fn set_delegation_workspace(
        &self,
        child: &str,
        path: &str,
        metadata: Value,
    ) -> Result<()> {
        ensure!(
            metadata["kind"] == "subagent" && !path.is_empty(),
            "Expected subagent workspace"
        );
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE agent_sessions SET workspace_path=?,runtime_metadata_json=?,updated_at=datetime('now')
             WHERE id=? AND json_extract(runtime_metadata_json,'$.kind')='subagent'
             AND NOT EXISTS (SELECT 1 FROM agent_runs WHERE session_id=agent_sessions.id
                             AND status IN ('running','awaiting-approval','interrupted'))",
        )
        .bind(path)
        .bind(metadata.to_string())
        .bind(child)
        .execute(&mut *tx)
        .await?;
        ensure!(changed.rows_affected() == 1, "Expected inactive subagent");
        Self::invalidate_agent_authorization(&mut tx, child).await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn pending_text(
    tx: &mut Transaction<'_, Sqlite>,
    parent: &str,
    child: &str,
) -> Result<Option<String>> {
    let raw: String = sqlx::query_scalar(
        "SELECT pending FROM agent_delegations WHERE parent_run_id=? AND child_session_id=?",
    )
    .bind(parent)
    .bind(child)
    .fetch_one(&mut **tx)
    .await?;
    let messages: Vec<String> = serde_json::from_str(&raw)?;
    Ok((!messages.is_empty()).then(|| messages.join("\n\n")))
}

fn user_message(text: &str) -> AppendAgentMessage {
    AppendAgentMessage {
        role: "user".into(),
        payload: json!({"role":"user","text":text}),
    }
}
