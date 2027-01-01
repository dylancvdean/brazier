//! SQLite persistence for the chat memory system.
//!
//! Memories are durable facts the model saves across conversations, edited in
//! the Settings Chat section, and consolidated by dreaming. Each user
//! has their own: a memory does not belong to a conversation, though the row records
//! which turn produced it so it can be traced and pruned.

use anyhow::Context;
use sqlx::FromRow;
use uuid::Uuid;

use crate::db::Database;
use brazier_protocol::types::{CreateMemory, Memory, UpdateMemory};

#[derive(FromRow)]
struct MemoryRow {
    id: String,
    text: String,
    kind: String,
    pinned: i64,
    tags_json: String,
    source: String,
    source_conversation_id: Option<String>,
    source_message_id: Option<String>,
    created_at: String,
    updated_at: String,
}

/// Filters shared by the memory list/search endpoint.
#[derive(Debug, Clone, Default)]
pub struct MemoryFilter {
    pub query: Option<String>,
    pub kind: Option<String>,
    pub tag: Option<String>,
    pub source: Option<String>,
    pub pinned: Option<bool>,
}

impl TryFrom<MemoryRow> for Memory {
    type Error = anyhow::Error;

    fn try_from(row: MemoryRow) -> Result<Self, Self::Error> {
        let tags: Vec<String> = serde_json::from_str(&row.tags_json)
            .with_context(|| format!("decode memory {} tags", row.id))?;
        Ok(Self {
            id: row.id,
            text: row.text,
            kind: row.kind,
            pinned: row.pinned != 0,
            tags,
            source: row.source,
            source_conversation_id: row.source_conversation_id,
            source_message_id: row.source_message_id,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

const MEMORY_COLUMNS: &str = "id, text, kind, pinned, tags_json, source,
     source_conversation_id, source_message_id, created_at, updated_at";

impl Database {
    /// All memories, pinned first then most recently updated, bounded to a sane
    /// editor payload. Use [`Self::search_memories`] for recall.
    #[cfg(test)]
    pub(crate) async fn list_memories(&self) -> anyhow::Result<Vec<Memory>> {
        self.list_memories_of(crate::users::ADMIN_USER_ID).await
    }

    pub(crate) async fn list_memories_of(&self, user_id: &str) -> anyhow::Result<Vec<Memory>> {
        let rows = sqlx::query_as::<_, MemoryRow>(&format!(
            "SELECT {MEMORY_COLUMNS} FROM memories WHERE user_id = ?
             ORDER BY pinned DESC, updated_at DESC LIMIT 2000"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// Keyword search for recall injection. Matches are bounded to `limit` so
    /// the renderer can fit them into a context budget without loading the
    /// whole store. Pinned memories are returned first.
    #[cfg(test)]
    pub(crate) async fn search_memories(
        &self,
        query: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<Memory>> {
        self.search_memories_of(crate::users::ADMIN_USER_ID, query, limit)
            .await
    }

    pub(crate) async fn search_memories_of(
        &self,
        user_id: &str,
        query: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<Memory>> {
        let Some(raw) = query.map(str::trim).filter(|value| !value.is_empty()) else {
            return self.query_memories_limit(user_id, limit).await;
        };
        let pattern = format!("%{}%", Database::escape_like(raw));
        let rows = sqlx::query_as::<_, MemoryRow>(&format!(
            r#"SELECT {MEMORY_COLUMNS} FROM memories
               WHERE user_id = ?
                 AND (text LIKE ? ESCAPE '\' OR tags_json LIKE ? ESCAPE '\')
               ORDER BY pinned DESC, updated_at DESC LIMIT ?"#
        ))
        .bind(user_id)
        .bind(&pattern)
        .bind(&pattern)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// Filtered, paginated editor/search list. Returns the page and the total
    /// number of matching memories before limit/offset.
    pub(crate) async fn list_memories_page_of(
        &self,
        user_id: &str,
        filter: &MemoryFilter,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<Memory>, i64)> {
        let query = filter
            .query
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let kind = filter
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let tag = filter
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let source = filter
            .source
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let pinned = filter.pinned.map(i64::from);
        let pattern = query.map(|raw| format!("%{}%", Database::escape_like(raw)));
        let where_clause = "user_id = ?1
            AND (?2 IS NULL OR kind = ?2)
            AND (?3 IS NULL OR pinned = ?3)
            AND (?4 IS NULL OR source = ?4)
            AND (?5 IS NULL OR text LIKE ?5 ESCAPE '\\' OR tags_json LIKE ?5 ESCAPE '\\')
            AND (?6 IS NULL OR EXISTS (
                SELECT 1 FROM json_each(memories.tags_json) WHERE value = ?6
            ))";
        let total: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM memories WHERE {where_clause}"
        ))
        .bind(user_id)
        .bind(kind)
        .bind(pinned)
        .bind(source)
        .bind(&pattern)
        .bind(tag)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query_as::<_, MemoryRow>(&format!(
            "SELECT {MEMORY_COLUMNS} FROM memories WHERE {where_clause}
             ORDER BY pinned DESC, updated_at DESC, rowid DESC LIMIT ?7 OFFSET ?8"
        ))
        .bind(user_id)
        .bind(kind)
        .bind(pinned)
        .bind(source)
        .bind(&pattern)
        .bind(tag)
        .bind(limit.clamp(1, 500))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        let memories: Vec<Memory> = rows
            .into_iter()
            .map(TryInto::try_into)
            .collect::<anyhow::Result<_>>()?;
        Ok((memories, total))
    }

    pub(crate) async fn list_memories_for_conversation_of(
        &self,
        user_id: &str,
        conversation_id: &str,
    ) -> anyhow::Result<Vec<Memory>> {
        let rows = sqlx::query_as::<_, MemoryRow>(&format!(
            "SELECT {MEMORY_COLUMNS} FROM memories
             WHERE user_id = ? AND source_conversation_id = ?
             ORDER BY created_at ASC"
        ))
        .bind(user_id)
        .bind(conversation_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// A memory by id, for its owner only.
    pub(crate) async fn get_memory_of(&self, user_id: &str, id: &str) -> anyhow::Result<Memory> {
        let owner: Option<String> = sqlx::query_scalar("SELECT user_id FROM memories WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        anyhow::ensure!(owner.as_deref() == Some(user_id), "memory {id} not found");
        self.get_memory(id).await
    }

    pub(crate) async fn get_memory(&self, id: &str) -> anyhow::Result<Memory> {
        let row = sqlx::query_as::<_, MemoryRow>(&format!(
            "SELECT {MEMORY_COLUMNS} FROM memories WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            anyhow::bail!("memory {id} not found");
        };
        row.try_into()
    }

    /// Insert a memory. An empty or whitespace-only body is rejected so the
    /// model cannot litter the store with blanks.
    #[cfg(test)]
    pub(crate) async fn create_memory(&self, input: CreateMemory) -> anyhow::Result<Memory> {
        self.create_memory_of(crate::users::ADMIN_USER_ID, input)
            .await
    }

    pub(crate) async fn create_memory_of(
        &self,
        user_id: &str,
        input: CreateMemory,
    ) -> anyhow::Result<Memory> {
        let text = input.text.trim().to_owned();
        anyhow::ensure!(!text.is_empty(), "memory text must not be empty");
        let id = Uuid::new_v4().to_string();
        let kind = input
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
            .unwrap_or("fact");
        let tags = input.tags.unwrap_or_default();
        let tags_json = serde_json::to_string(&tags)?;
        let source = input
            .source
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                if input.source_conversation_id.is_some() || input.source_message_id.is_some() {
                    "conversation"
                } else {
                    "manual"
                }
            })
            .to_owned();
        // Only for a user the host still has: a turn that outlives its
        // user's removal must not leave a memory behind.
        let inserted = sqlx::query(
            r#"INSERT INTO memories(id, text, kind, pinned, tags_json, source,
                                    source_conversation_id, source_message_id, user_id)
               SELECT ?, ?, ?, ?, ?, ?, ?, ?, id FROM users WHERE id = ?"#,
        )
        .bind(&id)
        .bind(&text)
        .bind(kind)
        .bind(i64::from(input.pinned.unwrap_or(false)))
        .bind(tags_json)
        .bind(&source)
        .bind(&input.source_conversation_id)
        .bind(&input.source_message_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        anyhow::ensure!(inserted.rows_affected() == 1, "user {user_id} not found");
        let _ = self.bump_memory_revision(user_id).await;
        self.get_memory(&id).await
    }

    /// Apply a partial update to a memory. Absent fields are left alone.
    ///
    /// Only the supplied columns are written, in one transaction with the
    /// revision bump, so an edit racing another (a pin from the editor while
    /// dreaming rewrites the text) cannot write back a stale copy of the
    /// other's field.
    pub(crate) async fn update_memory(
        &self,
        id: &str,
        update: UpdateMemory,
    ) -> anyhow::Result<Memory> {
        let text = update
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let kind = update
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty());
        let source = update
            .source
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let tags_json = update
            .tags
            .map(|tags| {
                serde_json::to_string(
                    &tags
                        .into_iter()
                        .map(|tag| tag.trim().to_owned())
                        .filter(|tag| !tag.is_empty())
                        .collect::<Vec<_>>(),
                )
            })
            .transpose()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let owner: Option<String> = sqlx::query_scalar(
            r#"UPDATE memories SET text = COALESCE(?, text), kind = COALESCE(?, kind),
                   pinned = COALESCE(?, pinned), tags_json = COALESCE(?, tags_json),
                   source = COALESCE(?, source), updated_at = datetime('now')
               WHERE id = ?
               RETURNING user_id"#,
        )
        .bind(text)
        .bind(kind)
        .bind(update.pinned.map(i64::from))
        .bind(tags_json)
        .bind(source)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(owner) = owner else {
            anyhow::bail!("memory {id} not found");
        };
        Self::bump_memory_revision_in(&mut tx, &owner).await?;
        tx.commit().await?;
        self.get_memory(id).await
    }

    /// Delete a memory, returning whether a row was actually removed.
    pub(crate) async fn delete_memory(&self, id: &str) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let owner: Option<String> =
            sqlx::query_scalar("DELETE FROM memories WHERE id = ? RETURNING user_id")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(owner) = owner else {
            return Ok(false);
        };
        Self::bump_memory_revision_in(&mut tx, &owner).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// The most recently updated `limit` memories, for recall when there is no
    /// search query.
    async fn query_memories_limit(&self, user_id: &str, limit: i64) -> anyhow::Result<Vec<Memory>> {
        let rows = sqlx::query_as::<_, MemoryRow>(&format!(
            "SELECT {MEMORY_COLUMNS} FROM memories WHERE user_id = ?
             ORDER BY pinned DESC, updated_at DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }
}

#[cfg(test)]
mod tests {
    use brazier_protocol::types::{CreateMemory, UpdateMemory};
    use tempfile::tempdir;

    use super::*;

    fn memory(text: &str) -> CreateMemory {
        CreateMemory {
            text: text.to_owned(),
            kind: None,
            pinned: None,
            tags: None,
            source: None,
            source_conversation_id: None,
            source_message_id: None,
        }
    }

    async fn open() -> (tempfile::TempDir, Database) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("memories.sqlite");
        let db = Database::open(&path).await.unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn creates_lists_and_searches_memories() {
        let (_dir, db) = open().await;
        db.create_memory(memory("User prefers concise answers over verbosity."))
            .await
            .unwrap();
        db.create_memory(memory("User is allergic to peanuts."))
            .await
            .unwrap();
        db.create_memory(memory("User works at a weather startup."))
            .await
            .unwrap();

        let all = db.list_memories().await.unwrap();
        assert_eq!(all.len(), 3);

        let hits = db.search_memories(Some("peanuts"), 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].text.contains("allergic"));

        let capped = db.search_memories(None, 2).await.unwrap();
        assert_eq!(capped.len(), 2);
    }

    #[tokio::test]
    async fn rejects_blank_memories() {
        let (_dir, db) = open().await;
        assert!(db.create_memory(memory("   ")).await.is_err());
        assert!(db.create_memory(memory("")).await.is_err());
    }

    #[tokio::test]
    async fn updates_and_deletes_memories() {
        let (_dir, db) = open().await;
        let created = db.create_memory(memory("User likes tea.")).await.unwrap();

        let updated = db
            .update_memory(
                &created.id,
                UpdateMemory {
                    text: Some("User prefers coffee now.".to_owned()),
                    pinned: Some(true),
                    tags: Some(vec!["drinks".to_owned()]),
                    ..UpdateMemory::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.text, "User prefers coffee now.");
        assert!(updated.pinned);
        assert_eq!(updated.tags, vec!["drinks"]);

        assert!(db.delete_memory(&created.id).await.unwrap());
        assert!(!db.delete_memory(&created.id).await.unwrap());
        assert!(db.get_memory(&created.id).await.is_err());
    }

    // Pinning in the editor while dreaming rewrites the text must keep both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_edits_to_different_fields_both_survive() {
        let (_dir, db) = open().await;
        for round in 0..50 {
            let created = db.create_memory(memory("User likes tea.")).await.unwrap();
            let text = format!("User prefers coffee now ({round}).");
            let (pinned, edited) = tokio::join!(
                db.update_memory(
                    &created.id,
                    UpdateMemory {
                        pinned: Some(true),
                        ..UpdateMemory::default()
                    },
                ),
                db.update_memory(
                    &created.id,
                    UpdateMemory {
                        text: Some(text.clone()),
                        ..UpdateMemory::default()
                    },
                ),
            );
            pinned.unwrap();
            edited.unwrap();
            let kept = db.get_memory(&created.id).await.unwrap();
            assert!(kept.pinned, "round {round}: the pin was lost");
            assert_eq!(kept.text, text, "round {round}: the edit was lost");
        }
    }

    #[tokio::test]
    async fn search_matches_tags_too() {
        let (_dir, db) = open().await;
        db.create_memory(CreateMemory {
            text: "User runs a marathon every spring.".to_owned(),
            kind: None,
            pinned: None,
            tags: Some(vec!["health".to_owned()]),
            source: None,
            source_conversation_id: None,
            source_message_id: None,
        })
        .await
        .unwrap();
        let hits = db.search_memories(Some("health"), 10).await.unwrap();
        assert_eq!(hits.len(), 1);
    }
}
