//! The people who use a host, and the per-user view of its private data.
//!
//! A paired device belongs to one user. Conversations, messages, attachments,
//! memories, generations and agent sessions belong to a user; models, runtimes
//! and their settings belong to the host. [`Database::user`] is the only way
//! other crates reach the private tables, so a route cannot forget to say
//! whose data it is touching: another user's id reads as "not found".

use std::path::Path;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;

use brazier_protocol::types::{
    Conversation, CreateMemory, CreateMessage, Memory, Message, UpdateConversation, UpdateMemory,
    UpdateMessage,
};

use crate::{
    blob_store,
    db::{ConversationExport, ConversationSearchMatch, CreateRunSnapshot, Database, RunSnapshot},
    memory_store::MemoryFilter,
};

/// The host's owner. Everything stored before users existed is theirs, and
/// the bootstrap/owner API key acts as this user.
pub const ADMIN_USER_ID: &str = "admin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    Admin,
    Member,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub name: String,
    pub role: UserRole,
    /// Whether this user's devices may hold the `agent` scope. Agent and
    /// Computer Use run as the host's operating-system account, so this is
    /// off for a new member until the admin turns it on.
    pub agent_allowed: bool,
    /// Whether this user's paired devices may drive this host's screen and
    /// browser through Computer Use. Off for everyone, the admin included,
    /// until the admin turns it on.
    pub remote_computer_use: bool,
    pub created_at: String,
}

impl User {
    pub fn is_admin(&self) -> bool {
        self.role == UserRole::Admin
    }
}

#[derive(FromRow)]
struct UserRow {
    id: String,
    name: String,
    role: String,
    agent_allowed: i64,
    remote_computer_use: i64,
    created_at: String,
}

impl From<UserRow> for User {
    fn from(row: UserRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            role: if row.role == "admin" {
                UserRole::Admin
            } else {
                UserRole::Member
            },
            agent_allowed: row.agent_allowed != 0,
            remote_computer_use: row.remote_computer_use != 0,
            created_at: row.created_at,
        }
    }
}

#[derive(Debug)]
pub struct UserNotFound;

impl std::fmt::Display for UserNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("user does not exist")
    }
}

impl std::error::Error for UserNotFound {}

/// What removing a user left behind for the caller to clean up.
#[derive(Debug, Default)]
pub struct DeletedUser {
    /// Blobs no remaining user or message refers to.
    pub orphaned_blobs: Vec<String>,
    /// Agent sessions that were removed, for workspace and artifact cleanup.
    pub agent_session_ids: Vec<String>,
    /// Files the removed sessions' artifact records pointed at.
    pub artifact_paths: Vec<String>,
}

fn valid_user_name(name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    anyhow::ensure!(!name.is_empty(), "user name must not be empty");
    anyhow::ensure!(name.chars().count() <= 80, "user name is too long");
    anyhow::ensure!(
        !name.chars().any(char::is_control),
        "user name contains control characters"
    );
    Ok(name.to_owned())
}

const USER_COLUMNS: &str = "id, name, role, agent_allowed, remote_computer_use, created_at";

impl Database {
    pub async fn list_users(&self) -> anyhow::Result<Vec<User>> {
        Ok(sqlx::query_as::<_, UserRow>(&format!(
            "SELECT {USER_COLUMNS} FROM users ORDER BY role = 'admin' DESC, created_at, rowid"
        ))
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(User::from)
        .collect())
    }

    pub async fn get_user(&self, id: &str) -> anyhow::Result<Option<User>> {
        Ok(
            sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
                .map(User::from),
        )
    }

    /// The host owner's user. It always exists.
    pub async fn admin_user(&self) -> anyhow::Result<User> {
        self.get_user(ADMIN_USER_ID)
            .await?
            .context("the admin user is missing")
    }

    /// Add a member. Names are unique so an invite's "as <user>" is unambiguous.
    pub async fn create_user(&self, name: &str, agent_allowed: bool) -> anyhow::Result<User> {
        let name = valid_user_name(name)?;
        self.ensure_user_name_is_free(&name, None).await?;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO users(id, name, role, agent_allowed) VALUES(?, ?, 'member', ?)")
            .bind(&id)
            .bind(&name)
            .bind(i64::from(agent_allowed))
            .execute(&self.pool)
            .await?;
        self.get_user(&id)
            .await?
            .context("created user disappeared")
    }

    async fn ensure_user_name_is_free(
        &self,
        name: &str,
        except: Option<&str>,
    ) -> anyhow::Result<()> {
        let taken: Option<String> =
            sqlx::query_scalar("SELECT id FROM users WHERE name = ? COLLATE NOCASE")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        anyhow::ensure!(
            taken.is_none() || taken.as_deref() == except,
            "another user already has that name"
        );
        Ok(())
    }

    /// Rename a user or change whether its devices may use Agent. The admin
    /// always may, so `agent_allowed` is ignored for it.
    pub async fn update_user(
        &self,
        id: &str,
        name: Option<&str>,
        agent_allowed: Option<bool>,
    ) -> anyhow::Result<User> {
        let user = self.get_user(id).await?.ok_or(UserNotFound)?;
        if let Some(name) = name {
            let name = valid_user_name(name)?;
            self.ensure_user_name_is_free(&name, Some(id)).await?;
            sqlx::query("UPDATE users SET name = ? WHERE id = ?")
                .bind(name)
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        if let Some(allowed) = agent_allowed
            && !user.is_admin()
        {
            sqlx::query("UPDATE users SET agent_allowed = ? WHERE id = ?")
                .bind(i64::from(allowed))
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        self.get_user(id).await?.ok_or(UserNotFound.into())
    }

    /// Allow or stop Computer Use on this host from a user's paired devices.
    pub async fn set_remote_computer_use(&self, id: &str, allowed: bool) -> anyhow::Result<User> {
        let changed = sqlx::query("UPDATE users SET remote_computer_use = ? WHERE id = ?")
            .bind(i64::from(allowed))
            .bind(id)
            .execute(&self.pool)
            .await?;
        anyhow::ensure!(changed.rows_affected() > 0, UserNotFound);
        self.get_user(id).await?.ok_or(UserNotFound.into())
    }

    /// Remove a member with their devices, invites and private data. The
    /// admin cannot be removed.
    pub async fn delete_user(&self, id: &str) -> anyhow::Result<DeletedUser> {
        let user = self.get_user(id).await?.ok_or(UserNotFound)?;
        anyhow::ensure!(!user.is_admin(), "the host's owner cannot be removed");
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let agent_session_ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM agent_sessions WHERE user_id = ?")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        let artifact_paths: Vec<String> = sqlx::query_scalar(
            "SELECT path FROM agent_artifacts WHERE session_id IN \
                (SELECT id FROM agent_sessions WHERE user_id = ?)",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let owned_blobs: Vec<String> =
            sqlx::query_scalar("SELECT sha256 FROM attachment_owners WHERE user_id = ?1
                UNION SELECT sha256 FROM attachment_draft_leases WHERE user_id = ?1 AND preserve = 0")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        for statement in [
            // Devices first, so nothing of this user's can write while the
            // rest goes.
            "DELETE FROM api_clients WHERE user_id = ?",
            "DELETE FROM api_pairing_requests WHERE user_id = ?",
            "DELETE FROM memories WHERE user_id = ?",
            "DELETE FROM conversations WHERE user_id = ?",
            "DELETE FROM agent_sessions WHERE user_id = ?",
            "DELETE FROM agent_workspaces WHERE user_id = ?",
            "DELETE FROM attachment_owners WHERE user_id = ?",
            "DELETE FROM attachment_draft_leases WHERE user_id = ?",
            "DELETE FROM user_preferences WHERE user_id = ?",
            "DELETE FROM users WHERE id = ?",
        ] {
            sqlx::query(statement).bind(id).execute(&mut *tx).await?;
        }
        let mut orphaned_blobs = Vec::new();
        for sha256 in owned_blobs {
            let still_used: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM attachment_owners WHERE sha256 = ?1) \
                    OR EXISTS(SELECT 1 FROM attachment_draft_leases WHERE sha256 = ?1) \
                    OR EXISTS(SELECT 1 FROM message_attachments WHERE sha256 = ?1)",
            )
            .bind(&sha256)
            .fetch_one(&mut *tx)
            .await?;
            if still_used == 0 {
                sqlx::query("DELETE FROM attachments WHERE sha256 = ?")
                    .bind(&sha256)
                    .execute(&mut *tx)
                    .await?;
                orphaned_blobs.push(sha256);
            }
        }
        tx.commit().await?;
        Ok(DeletedUser {
            orphaned_blobs,
            agent_session_ids,
            artifact_paths,
        })
    }

    /// Whether any user holds a blob or any message names it.
    pub async fn blob_is_referenced(&self, sha256: &str) -> anyhow::Result<bool> {
        let sha256 = &sha256.to_ascii_lowercase();
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM attachment_owners WHERE sha256 = ?1) \
                OR EXISTS(SELECT 1 FROM attachment_draft_leases WHERE sha256 = ?1) \
                OR EXISTS(SELECT 1 FROM message_attachments WHERE sha256 = ?1)",
        )
        .bind(sha256)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Record that a user may use a blob.
    pub(crate) async fn grant_blob(&self, user_id: &str, sha256: &str) -> anyhow::Result<()> {
        blob_store::validate_sha256(sha256)?;
        // One key per file, whatever case the digest was written in.
        let sha256 = &sha256.to_ascii_lowercase();
        // A job that outlives its user must not leave anything in their name.
        anyhow::ensure!(self.get_user(user_id).await?.is_some(), UserNotFound);
        sqlx::query("INSERT OR IGNORE INTO attachment_owners(user_id, sha256) VALUES(?, ?)")
            .bind(user_id)
            .bind(sha256)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Whether a user may use a blob, taking it when nobody has yet.
    ///
    /// A blob is stored once by its content. One a user uploaded, or that was
    /// made for them, is theirs. One the host made that no user holds yet (a
    /// tool's output, known only to the turn that produced it) becomes the
    /// first user's to name it. A blob another user holds is refused.
    pub(crate) async fn claim_blob(&self, user_id: &str, sha256: &str) -> anyhow::Result<bool> {
        self.access_blob(user_id, sha256, true).await
    }

    async fn access_blob(
        &self,
        user_id: &str,
        sha256: &str,
        permanent: bool,
    ) -> anyhow::Result<bool> {
        blob_store::validate_sha256(sha256)?;
        let sha256 = &sha256.to_ascii_lowercase();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let owners: Vec<String> =
            sqlx::query_scalar("SELECT user_id FROM attachment_owners WHERE sha256 = ?")
                .bind(sha256)
                .fetch_all(&mut *tx)
                .await?;
        if owners.iter().any(|owner| owner == user_id) {
            return Ok(true);
        }
        let leases: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT user_id FROM attachment_draft_leases WHERE sha256 = ?",
        )
        .bind(sha256)
        .fetch_all(&mut *tx)
        .await?;
        if leases.iter().any(|owner| owner == user_id) {
            if !permanent {
                return Ok(true);
            }
        } else if !owners.is_empty() || !leases.is_empty() {
            return Ok(false);
        }
        sqlx::query("INSERT INTO attachment_owners(user_id, sha256) VALUES(?, ?)")
            .bind(user_id)
            .bind(sha256)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Give up a user's hold on a blob they no longer want, such as a file
    /// attached to a chat that was never saved. Their hold stays while one of
    /// their saved messages names the blob. The blob's record goes with the
    /// last hold on it, and then its file can go too.
    pub(crate) async fn release_blob(
        &self,
        user_id: &str,
        sha256: &str,
    ) -> anyhow::Result<ReleasedBlob> {
        blob_store::validate_sha256(sha256)?;
        let sha256 = &sha256.to_ascii_lowercase();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let held: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM attachment_owners WHERE user_id = ? AND sha256 = ?)",
        )
        .bind(user_id)
        .bind(sha256)
        .fetch_one(&mut *tx)
        .await?;
        if held == 0 {
            return Ok(ReleasedBlob::NotHeld);
        }
        let saved: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM message_attachments                 JOIN messages ON messages.id = message_attachments.message_id                 JOIN conversations ON conversations.id = messages.conversation_id                 WHERE message_attachments.sha256 = ? AND conversations.user_id = ?)",
        )
        .bind(sha256)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        if saved != 0 {
            return Ok(ReleasedBlob::Kept);
        }
        sqlx::query("DELETE FROM attachment_owners WHERE user_id = ? AND sha256 = ?")
            .bind(user_id)
            .bind(sha256)
            .execute(&mut *tx)
            .await?;
        let still_used: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM attachment_owners WHERE sha256 = ?1) \
                OR EXISTS(SELECT 1 FROM attachment_draft_leases WHERE sha256 = ?1) \
                OR EXISTS(SELECT 1 FROM message_attachments WHERE sha256 = ?1)",
        )
        .bind(sha256)
        .fetch_one(&mut *tx)
        .await?;
        if still_used == 0 {
            sqlx::query("DELETE FROM attachments WHERE sha256 = ?")
                .bind(sha256)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(ReleasedBlob::Released {
            orphaned: still_used == 0,
        })
    }

    /// Whether a user holds a blob, without taking one nobody holds.
    pub(crate) async fn holds_blob(&self, user_id: &str, sha256: &str) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM attachment_owners WHERE user_id = ? AND sha256 = ?)",
        )
        .bind(user_id)
        .bind(sha256.to_ascii_lowercase())
        .fetch_one(&self.pool)
        .await?)
    }

    pub(crate) async fn claim_blobs(&self, user_id: &str, blobs: &[String]) -> anyhow::Result<()> {
        for sha256 in blobs {
            anyhow::ensure!(
                self.claim_blob(user_id, sha256).await?,
                "blob not found: {sha256}"
            );
        }
        Ok(())
    }

    async fn conversation_user(&self, conversation_id: &str) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT user_id FROM conversations WHERE id = ?")
                .bind(conversation_id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// One user's view of the private tables.
    pub fn user<'a>(&'a self, user_id: &'a str) -> UserStore<'a> {
        UserStore { db: self, user_id }
    }
}

/// What became of a user's hold on a blob they asked to give up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleasedBlob {
    /// The user does not hold it.
    NotHeld,
    /// One of the user's saved messages names it, so the hold stays.
    Kept,
    /// The hold is gone. `orphaned` when nothing else refers to the blob.
    Released { orphaned: bool },
}

/// The private data of one user. Every id is checked against that user first.
#[derive(Clone, Copy)]
pub struct UserStore<'a> {
    db: &'a Database,
    user_id: &'a str,
}

impl UserStore<'_> {
    pub fn user_id(&self) -> &str {
        self.user_id
    }

    async fn own_conversation(&self, id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.db.conversation_user(id).await?.as_deref() == Some(self.user_id),
            "conversation not found"
        );
        Ok(())
    }

    pub async fn list_conversations(
        &self,
        query: Option<&str>,
    ) -> anyhow::Result<Vec<Conversation>> {
        self.db.list_conversations_of(self.user_id, query).await
    }

    pub async fn search_conversation_matches(
        &self,
        query: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<ConversationSearchMatch>> {
        self.db
            .search_conversation_matches_of(self.user_id, query, limit)
            .await
    }

    /// A title and the newest matching message for each saved chat.
    pub async fn chat_message_previews(
        &self,
        query: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<(String, ConversationSearchMatch)>> {
        self.db
            .search_message_rows_of(self.user_id, query, limit, true)
            .await
    }

    pub async fn create_conversation(&self, title: &str) -> anyhow::Result<Conversation> {
        self.db.create_conversation_of(self.user_id, title).await
    }

    pub async fn get_conversation(&self, id: &str) -> anyhow::Result<Conversation> {
        self.own_conversation(id).await?;
        self.db.get_conversation(id).await
    }

    pub async fn delete_conversation(&self, id: &str) -> anyhow::Result<()> {
        self.own_conversation(id).await?;
        self.db.delete_conversation(id).await
    }

    /// An agent session the conversation is bound to must be this user's too.
    pub async fn update_conversation(
        &self,
        id: &str,
        update: UpdateConversation,
    ) -> anyhow::Result<Conversation> {
        self.own_conversation(id).await?;
        if let Some(Some(session_id)) = update.agent_session_id.as_ref() {
            let owner: Option<String> =
                sqlx::query_scalar("SELECT user_id FROM agent_sessions WHERE id = ?")
                    .bind(session_id)
                    .fetch_optional(&self.db.pool)
                    .await?;
            // The session may live on another daemon: a desktop that runs
            // Agent on its own computer binds its local session to a
            // conversation kept here. Only one of this host's sessions that
            // belongs to someone else is refused.
            anyhow::ensure!(
                owner.is_none() || owner.as_deref() == Some(self.user_id),
                "agent session does not exist"
            );
        }
        self.db.update_conversation(id, update).await
    }

    pub async fn list_messages(&self, conversation_id: &str) -> anyhow::Result<Vec<Message>> {
        self.own_conversation(conversation_id).await?;
        self.db.list_messages(conversation_id).await
    }

    /// Blobs the message names must be ones this user may use.
    pub async fn create_message(
        &self,
        conversation_id: &str,
        message: CreateMessage,
    ) -> anyhow::Result<Message> {
        self.own_conversation(conversation_id).await?;
        self.db
            .claim_blobs(
                self.user_id,
                &blob_store::blob_refs_in_content(&message.content),
            )
            .await?;
        self.db.create_message(conversation_id, message).await
    }

    pub async fn update_message(
        &self,
        conversation_id: &str,
        message_id: &str,
        update: UpdateMessage,
    ) -> anyhow::Result<Message> {
        self.own_conversation(conversation_id).await?;
        if let Some(content) = update.content.as_ref() {
            self.db
                .claim_blobs(self.user_id, &blob_store::blob_refs_in_content(content))
                .await?;
        }
        self.db
            .update_message(conversation_id, message_id, update)
            .await
    }

    pub async fn create_run_snapshot(
        &self,
        conversation_id: &str,
        snapshot: CreateRunSnapshot,
    ) -> anyhow::Result<RunSnapshot> {
        self.own_conversation(conversation_id).await?;
        // A run names messages of its own conversation. Another user's
        // message id answers as one that does not exist.
        for message_id in snapshot
            .parent_message_id
            .iter()
            .chain(&snapshot.assistant_message_id)
        {
            let found: Option<String> =
                sqlx::query_scalar("SELECT conversation_id FROM messages WHERE id = ?")
                    .bind(message_id)
                    .fetch_optional(&self.db.pool)
                    .await?;
            anyhow::ensure!(
                found.as_deref() == Some(conversation_id),
                "message not found"
            );
        }
        self.db.create_run_snapshot(conversation_id, snapshot).await
    }

    pub async fn list_run_snapshots(
        &self,
        conversation_id: &str,
    ) -> anyhow::Result<Vec<RunSnapshot>> {
        self.own_conversation(conversation_id).await?;
        self.db.list_run_snapshots(conversation_id).await
    }

    pub async fn export_conversation(
        &self,
        data_dir: &Path,
        id: &str,
    ) -> anyhow::Result<ConversationExport> {
        self.own_conversation(id).await?;
        self.db.export_conversation(data_dir, id).await
    }

    pub async fn import_conversation(
        &self,
        data_dir: &Path,
        export: ConversationExport,
    ) -> anyhow::Result<Conversation> {
        self.db
            .import_conversation_of(self.user_id, data_dir, export)
            .await
    }

    /// Index a stored blob and make it this user's. False when another user
    /// holds it and this one does not.
    pub async fn register_blob(
        &self,
        sha256: &str,
        mime_type: &str,
        size_bytes: i64,
        original_name: Option<&str>,
    ) -> anyhow::Result<bool> {
        if !self.db.claim_blob(self.user_id, sha256).await? {
            return Ok(false);
        }
        self.db
            .upsert_attachment(sha256, mime_type, size_bytes, original_name)
            .await?;
        Ok(true)
    }

    /// Make a blob this user's because they supplied its bytes or the host
    /// made it for them.
    pub async fn grant_blob(&self, sha256: &str) -> anyhow::Result<()> {
        self.db.grant_blob(self.user_id, sha256).await
    }

    /// See [`Database::release_blob`].
    pub async fn release_blob(&self, sha256: &str) -> anyhow::Result<ReleasedBlob> {
        self.db.release_blob(self.user_id, sha256).await
    }

    /// See [`Database::holds_blob`].
    pub async fn holds_blob(&self, sha256: &str) -> anyhow::Result<bool> {
        self.db.holds_blob(self.user_id, sha256).await
    }

    pub async fn lease_blob(
        &self,
        blob: &blob_store::StoredBlob,
        draft: &str,
        preserve: bool,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.db.get_user(self.user_id).await?.is_some(),
            UserNotFound
        );
        let sha256 = &blob.sha256;
        self.db
            .upsert_attachment(
                sha256,
                &blob.mime_type,
                blob.size_bytes as i64,
                blob.original_name.as_deref(),
            )
            .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO attachment_draft_leases(user_id, draft_id, sha256, preserve)
             SELECT ?1, ?2, ?3, ?4 OR EXISTS(
                SELECT 1 FROM attachment_draft_leases WHERE sha256 = ?3 AND preserve = 1)",
        )
        .bind(self.user_id)
        .bind(draft)
        .bind(sha256)
        .bind(preserve)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn release_draft_blobs(
        &self,
        draft: &str,
        sha256: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        let mut tx = self.db.pool.begin_with("BEGIN IMMEDIATE").await?;
        let deleted: Vec<(String, bool)> = sqlx::query_as(
            "DELETE FROM attachment_draft_leases
             WHERE user_id = ?1 AND draft_id = ?2 AND (?3 IS NULL OR sha256 = ?3)
             RETURNING sha256, preserve",
        )
        .bind(self.user_id)
        .bind(draft)
        .bind(sha256)
        .fetch_all(&mut *tx)
        .await?;
        let mut orphaned = Vec::new();
        for (sha256, preserve) in deleted {
            if !preserve
                && sqlx::query(
                    "DELETE FROM attachments WHERE sha256 = ?1
                 AND NOT EXISTS(SELECT 1 FROM attachment_owners WHERE sha256 = ?1)
                 AND NOT EXISTS(SELECT 1 FROM attachment_draft_leases WHERE sha256 = ?1)
                 AND NOT EXISTS(SELECT 1 FROM message_attachments WHERE sha256 = ?1)",
                )
                .bind(&sha256)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    != 0
            {
                orphaned.push(sha256);
            }
        }
        tx.commit().await?;
        Ok(orphaned)
    }

    /// See [`Database::claim_blob`].
    pub async fn may_use_blob(&self, sha256: &str) -> anyhow::Result<bool> {
        self.db.access_blob(self.user_id, sha256, false).await
    }

    pub async fn list_memories(&self) -> anyhow::Result<Vec<Memory>> {
        self.db.list_memories_of(self.user_id).await
    }

    pub async fn search_memories(
        &self,
        query: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<Memory>> {
        self.db.search_memories_of(self.user_id, query, limit).await
    }

    pub async fn list_memories_page(
        &self,
        filter: &MemoryFilter,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<Memory>, i64)> {
        self.db
            .list_memories_page_of(self.user_id, filter, limit, offset)
            .await
    }

    pub async fn list_memories_for_conversation(
        &self,
        conversation_id: &str,
    ) -> anyhow::Result<Vec<Memory>> {
        self.db
            .list_memories_for_conversation_of(self.user_id, conversation_id)
            .await
    }

    pub async fn get_memory(&self, id: &str) -> anyhow::Result<Memory> {
        self.db.get_memory_of(self.user_id, id).await
    }

    /// A source conversation that is not this user's is dropped from the
    /// memory's provenance rather than recorded.
    pub async fn create_memory(&self, mut input: CreateMemory) -> anyhow::Result<Memory> {
        if let Some(conversation_id) = input.source_conversation_id.as_deref()
            && self.own_conversation(conversation_id).await.is_err()
        {
            input.source_conversation_id = None;
            input.source_message_id = None;
        }
        self.db.create_memory_of(self.user_id, input).await
    }

    pub async fn update_memory(&self, id: &str, update: UpdateMemory) -> anyhow::Result<Memory> {
        self.db.get_memory_of(self.user_id, id).await?;
        self.db.update_memory(id, update).await
    }

    pub async fn delete_memory(&self, id: &str) -> anyhow::Result<bool> {
        if self.db.get_memory_of(self.user_id, id).await.is_err() {
            return Ok(false);
        }
        self.db.delete_memory(id).await
    }

    /// A small per-user setting. The admin's falls back to the host-wide
    /// preference of the same key, which is where it lived before users.
    pub async fn preference(&self, key: &str) -> anyhow::Result<Option<Value>> {
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT value_json FROM user_preferences WHERE user_id = ? AND key = ?",
        )
        .bind(self.user_id)
        .bind(key)
        .fetch_optional(&self.db.pool)
        .await?;
        match stored {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None if self.user_id == ADMIN_USER_ID => self.db.application_preference(key).await,
            None => Ok(None),
        }
    }

    pub async fn set_preference(&self, key: &str, value: &Value) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO user_preferences(user_id, key, value_json) VALUES(?, ?, ?)
               ON CONFLICT(user_id, key) DO UPDATE SET
                   value_json = excluded.value_json,
                   updated_at = datetime('now')"#,
        )
        .bind(self.user_id)
        .bind(key)
        .bind(serde_json::to_string(value)?)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }
}
