//! Durable, least-privilege credentials for remote daemon clients.
//!
//! Owner/bootstrap bearers remain process configuration in `brazierd`. Tokens
//! issued here belong to one named client, carry explicit scopes, can be
//! revoked without restarting the daemon, and are stored only as SHA-256
//! digests. Pairing codes have the same at-rest property and are short-lived,
//! single-use, and attempt-bounded.

use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Row as _};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

use brazier_protocol::execution_location::ExecutionLocation;

use crate::db::Database;

pub const DEFAULT_PAIRING_TTL_SECONDS: u64 = 5 * 60;
pub const MAX_PAIRING_TTL_SECONDS: u64 = 15 * 60;
pub const MAX_PAIRING_ATTEMPTS: u32 = 8;
const APP_CLIENT_PREFIX: &str = "app-";

#[derive(Debug)]
pub struct PairingUnavailable;

impl std::fmt::Display for PairingUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pairing request is invalid or unavailable")
    }
}

impl std::error::Error for PairingUnavailable {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientScope {
    Inference,
    Management,
    Agent,
}

impl ClientScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inference => "inference",
            Self::Management => "management",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiClient {
    pub id: String,
    /// The user this device belongs to.
    #[serde(default = "default_user_id")]
    pub user_id: String,
    pub name: String,
    pub scopes: Vec<ClientScope>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
}

impl ApiClient {
    pub fn is_app_key(&self) -> bool {
        self.id.starts_with(APP_CLIENT_PREFIX)
    }

    pub fn has_scope(&self, scope: ClientScope) -> bool {
        self.scopes.contains(&scope)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingRequest {
    pub id: String,
    /// The user the claiming device will belong to.
    #[serde(default = "default_user_id")]
    pub user_id: String,
    pub client_name: String,
    pub scopes: Vec<ClientScope>,
    pub expires_at: u64,
    pub attempts: u32,
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CreatedPairing {
    pub request: PairingRequest,
    /// Returned exactly once to the operator who starts pairing.
    pub code: String,
}

#[derive(Debug, Clone)]
pub struct IssuedClientCredential {
    pub client: ApiClient,
    /// Returned exactly once to the client claiming the pairing request.
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonIdentity {
    pub instance_id: String,
    pub display_name: String,
    /// The owner named this host; otherwise the name is the one it was started with.
    pub custom_name: bool,
    pub created_at: String,
}

impl DaemonIdentity {
    pub fn execution_location(&self) -> ExecutionLocation {
        ExecutionLocation::daemon(&self.instance_id, &self.display_name)
    }
}

fn default_user_id() -> String {
    crate::users::ADMIN_USER_ID.to_owned()
}

#[derive(FromRow)]
struct ApiClientRow {
    id: String,
    user_id: String,
    name: String,
    scopes_json: String,
    created_at: String,
    last_used_at: Option<String>,
    revoked_at: Option<String>,
}

#[derive(FromRow)]
struct AuthenticatedRow {
    #[sqlx(flatten)]
    client: ApiClientRow,
    last_used_recently: i64,
}

#[derive(FromRow)]
struct PairingRow {
    id: String,
    user_id: String,
    client_name: String,
    code_hash: String,
    scopes_json: String,
    expires_at: i64,
    attempts: i64,
    max_attempts: i64,
    consumed_at: Option<String>,
    created_at: String,
}

fn now_epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn digest(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

fn normalized_scopes(scopes: &[ClientScope]) -> anyhow::Result<Vec<ClientScope>> {
    let scopes: Vec<_> = scopes
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    anyhow::ensure!(
        !scopes.is_empty(),
        "at least one client scope must be granted"
    );
    Ok(scopes)
}

pub fn valid_client_name(name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    anyhow::ensure!(
        !name.is_empty(),
        "client name must be 1–80 characters (got an empty name)"
    );
    let count = name.chars().count();
    anyhow::ensure!(
        count <= 80,
        "client name must be 1–80 characters (got {count})"
    );
    anyhow::ensure!(
        !name.chars().any(char::is_control),
        "client name contains control characters"
    );
    Ok(name.to_owned())
}

fn client_from_row(row: ApiClientRow) -> anyhow::Result<ApiClient> {
    Ok(ApiClient {
        id: row.id,
        user_id: row.user_id,
        name: row.name,
        scopes: serde_json::from_str(&row.scopes_json).context("decode client scopes")?,
        created_at: row.created_at,
        last_used_at: row.last_used_at,
        revoked_at: row.revoked_at,
    })
}

fn pairing_from_row(row: &PairingRow) -> anyhow::Result<PairingRequest> {
    Ok(PairingRequest {
        id: row.id.clone(),
        user_id: row.user_id.clone(),
        client_name: row.client_name.clone(),
        scopes: serde_json::from_str(&row.scopes_json).context("decode pairing scopes")?,
        expires_at: row.expires_at.max(0) as u64,
        attempts: row.attempts.max(0) as u32,
        max_attempts: row.max_attempts.max(0) as u32,
        consumed_at: row.consumed_at.clone(),
        created_at: row.created_at.clone(),
    })
}

fn pairing_code() -> String {
    let raw = Uuid::new_v4().simple().to_string().to_uppercase();
    raw.as_bytes()
        .chunks(4)
        .map(|chunk| std::str::from_utf8(chunk).expect("UUID is ASCII"))
        .collect::<Vec<_>>()
        .join("-")
}

fn client_token(client_id: &str) -> String {
    format!(
        "brazier_client_{client_id}_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

impl Database {
    pub async fn create_app_key(&self, name: &str) -> anyhow::Result<IssuedClientCredential> {
        let name = valid_client_name(name)?;
        let client_id = format!("{APP_CLIENT_PREFIX}{}", Uuid::new_v4());
        let api_key = client_token(&client_id);
        let client = sqlx::query_as::<_, ApiClientRow>(
            r#"INSERT INTO api_clients(id, user_id, name, token_hash, scopes_json)
               VALUES(?, ?, ?, ?, ?)
               RETURNING id, user_id, name, scopes_json, created_at, last_used_at, revoked_at"#,
        )
        .bind(&client_id)
        .bind(crate::users::ADMIN_USER_ID)
        .bind(name)
        .bind(digest(&api_key))
        .bind(serde_json::to_string(&[ClientScope::Inference])?)
        .fetch_one(&self.pool)
        .await?;
        Ok(IssuedClientCredential {
            client: client_from_row(client)?,
            api_key,
        })
    }

    /// Current daemon identity rendered as a durable execution snapshot.
    pub async fn execution_location(&self) -> anyhow::Result<ExecutionLocation> {
        Ok(self.daemon_identity(None).await?.execution_location())
    }

    /// Return the stable identity of this data directory, creating it on first
    /// use. An explicitly configured display name updates only the human label;
    /// the instance UUID never changes.
    pub async fn daemon_identity(
        &self,
        configured_name: Option<&str>,
    ) -> anyhow::Result<DaemonIdentity> {
        let display_name = match configured_name {
            Some(name) => valid_client_name(name)?,
            None => "Brazier daemon".to_owned(),
        };
        sqlx::query(
            r#"INSERT OR IGNORE INTO daemon_identity(singleton, instance_id, display_name)
               VALUES(1, ?, ?)"#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&display_name)
        .execute(&self.pool)
        .await?;
        if configured_name.is_some() {
            sqlx::query("UPDATE daemon_identity SET display_name = ? WHERE singleton = 1")
                .bind(&display_name)
                .execute(&self.pool)
                .await?;
        }
        let row = sqlx::query(
            "SELECT instance_id, COALESCE(custom_display_name, display_name) AS display_name, \
             custom_display_name IS NOT NULL AS custom_name, created_at \
             FROM daemon_identity WHERE singleton = 1",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(DaemonIdentity {
            instance_id: row.try_get("instance_id")?,
            display_name: row.try_get("display_name")?,
            custom_name: row.try_get("custom_name")?,
            created_at: row.try_get("created_at")?,
        })
    }

    /// Name this host as its owner chose, or with `None` go back to the name
    /// it is started with.
    pub async fn set_daemon_display_name(
        &self,
        name: Option<&str>,
    ) -> anyhow::Result<DaemonIdentity> {
        let name = name.map(valid_client_name).transpose()?;
        self.daemon_identity(None).await?;
        sqlx::query("UPDATE daemon_identity SET custom_display_name = ? WHERE singleton = 1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        self.daemon_identity(None).await
    }

    /// Replace the host's non-custom base label (normally the computer name
    /// passed by the launcher) and clear any custom name.
    pub async fn reset_daemon_display_name(
        &self,
        base_name: Option<&str>,
    ) -> anyhow::Result<DaemonIdentity> {
        let base = base_name.map(valid_client_name).transpose()?;
        self.daemon_identity(None).await?;
        if let Some(base) = base {
            sqlx::query(
                "UPDATE daemon_identity SET display_name = ?, custom_display_name = NULL WHERE singleton = 1",
            )
            .bind(base)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query(
                "UPDATE daemon_identity SET custom_display_name = NULL WHERE singleton = 1",
            )
            .execute(&self.pool)
            .await?;
        }
        self.daemon_identity(None).await
    }

    /// Invite a device for the host's owner.
    pub async fn create_pairing_request(
        &self,
        client_name: &str,
        scopes: &[ClientScope],
        ttl_seconds: u64,
    ) -> anyhow::Result<CreatedPairing> {
        self.create_pairing_request_for(
            crate::users::ADMIN_USER_ID,
            client_name,
            scopes,
            ttl_seconds,
        )
        .await
    }

    /// Invite a device that will belong to `user_id`.
    pub async fn create_pairing_request_for(
        &self,
        user_id: &str,
        client_name: &str,
        scopes: &[ClientScope],
        ttl_seconds: u64,
    ) -> anyhow::Result<CreatedPairing> {
        anyhow::ensure!(
            self.get_user(user_id).await?.is_some(),
            crate::users::UserNotFound
        );
        let client_name = if client_name.trim().is_empty() {
            String::new()
        } else {
            valid_client_name(client_name)?
        };
        let scopes = normalized_scopes(scopes)?;
        let ttl_seconds = ttl_seconds.clamp(1, MAX_PAIRING_TTL_SECONDS);
        let id = Uuid::new_v4().to_string();
        let code = pairing_code();
        let expires_at = now_epoch_seconds().saturating_add(ttl_seconds);
        sqlx::query(
            r#"INSERT INTO api_pairing_requests(
                   id, user_id, client_name, code_hash, scopes_json, expires_at, max_attempts)
               VALUES(?, ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&id)
        .bind(user_id)
        .bind(&client_name)
        .bind(digest(&code))
        .bind(serde_json::to_string(&scopes)?)
        .bind(expires_at as i64)
        .bind(i64::from(MAX_PAIRING_ATTEMPTS))
        .execute(&self.pool)
        .await?;
        let request = self
            .pairing_request(&id)
            .await?
            .context("created pairing request disappeared")?;
        Ok(CreatedPairing { request, code })
    }

    pub async fn pairing_request(&self, id: &str) -> anyhow::Result<Option<PairingRequest>> {
        let row = sqlx::query_as::<_, PairingRow>(
            r#"SELECT id, user_id, client_name, code_hash, scopes_json, expires_at, attempts,
                      max_attempts, consumed_at, created_at
               FROM api_pairing_requests WHERE id = ?"#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(pairing_from_row).transpose()
    }

    pub async fn list_pairing_requests(&self) -> anyhow::Result<Vec<PairingRequest>> {
        let rows = sqlx::query_as::<_, PairingRow>(
            r#"SELECT id, user_id, client_name, code_hash, scopes_json, expires_at, attempts,
                      max_attempts, consumed_at, created_at
               FROM api_pairing_requests
               ORDER BY created_at DESC"#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(pairing_from_row).collect()
    }

    pub async fn cancel_pairing_request(&self, id: &str) -> anyhow::Result<bool> {
        Ok(
            sqlx::query("DELETE FROM api_pairing_requests WHERE id = ? AND consumed_at IS NULL")
                .bind(id)
                .execute(&self.pool)
                .await?
                .rows_affected()
                == 1,
        )
    }

    pub async fn cancel_pending_pairings(&self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM api_pairing_requests WHERE consumed_at IS NULL")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn claim_pairing_request(
        &self,
        id: &str,
        code: &str,
    ) -> anyhow::Result<IssuedClientCredential> {
        self.claim_pairing_request_named(id, code, None).await
    }

    /// An unnamed invitation takes the receiving device's system name without changing the
    /// invite's owner, scopes, expiry or single-use behavior.
    pub async fn claim_pairing_request_named(
        &self,
        id: &str,
        code: &str,
        client_name: Option<&str>,
    ) -> anyhow::Result<IssuedClientCredential> {
        let client_name = client_name
            .filter(|name| !name.trim().is_empty())
            .map(valid_client_name)
            .transpose()?;
        self.exchange_pairing_request(id, code, true, client_name.as_deref())
            .await?
            .1
            .context("claim did not issue a credential")
    }

    pub async fn preview_pairing_request(
        &self,
        id: &str,
        code: &str,
    ) -> anyhow::Result<PairingRequest> {
        Ok(self
            .exchange_pairing_request(id, code, false, None)
            .await?
            .0)
    }

    async fn exchange_pairing_request(
        &self,
        id: &str,
        code: &str,
        claim: bool,
        client_name: Option<&str>,
    ) -> anyhow::Result<(PairingRequest, Option<IssuedClientCredential>)> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query_as::<_, PairingRow>(
            r#"SELECT id, user_id, client_name, code_hash, scopes_json, expires_at, attempts,
                      max_attempts, consumed_at, created_at
               FROM api_pairing_requests WHERE id = ?"#,
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(PairingUnavailable)?;
        let now = now_epoch_seconds();
        anyhow::ensure!(
            row.consumed_at.is_none()
                && row.expires_at > now as i64
                && row.attempts < row.max_attempts,
            PairingUnavailable
        );

        let supplied_hash = digest(code.trim());
        if !bool::from(row.code_hash.as_bytes().ct_eq(supplied_hash.as_bytes())) {
            sqlx::query("UPDATE api_pairing_requests SET attempts = attempts + 1 WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            anyhow::bail!(PairingUnavailable);
        }

        let request = pairing_from_row(&row)?;
        if !claim {
            tx.commit().await?;
            return Ok((request, None));
        }
        // Older clients may omit a name when claiming an unnamed invitation.
        let client_name = if row.client_name.is_empty() {
            client_name.unwrap_or("Brazier device")
        } else {
            &row.client_name
        };

        let claimed = sqlx::query(
            r#"UPDATE api_pairing_requests
               SET consumed_at = datetime('now'), client_name = ?
               WHERE id = ? AND consumed_at IS NULL AND expires_at > ?
                     AND attempts < max_attempts"#,
        )
        .bind(client_name)
        .bind(id)
        .bind(now as i64)
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(claimed.rows_affected() == 1, PairingUnavailable);

        let client_id = Uuid::new_v4().to_string();
        let api_key = client_token(&client_id);
        let client = sqlx::query_as::<_, ApiClientRow>(
            r#"INSERT INTO api_clients(id, user_id, name, token_hash, scopes_json)
               VALUES(?, ?, ?, ?, ?)
               RETURNING id, user_id, name, scopes_json, created_at, last_used_at, revoked_at"#,
        )
        .bind(&client_id)
        .bind(&row.user_id)
        .bind(client_name)
        .bind(digest(&api_key))
        .bind(&row.scopes_json)
        .fetch_one(&mut *tx)
        .await?;
        let client = client_from_row(client)?;
        tx.commit().await?;

        Ok((request, Some(IssuedClientCredential { client, api_key })))
    }

    pub async fn api_client(&self, id: &str) -> anyhow::Result<Option<ApiClient>> {
        let row = sqlx::query_as::<_, ApiClientRow>(
            r#"SELECT id, user_id, name, scopes_json, created_at, last_used_at, revoked_at
               FROM api_clients WHERE id = ?"#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(client_from_row).transpose()
    }

    pub async fn list_api_clients(&self) -> anyhow::Result<Vec<ApiClient>> {
        let rows = sqlx::query_as::<_, ApiClientRow>(
            r#"SELECT id, user_id, name, scopes_json, created_at, last_used_at, revoked_at
               FROM api_clients ORDER BY created_at DESC"#,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(client_from_row).collect()
    }

    /// Authenticate against the current durable state on every request. This
    /// makes revocation effective immediately, without a daemon restart or an
    /// in-memory invalidation race.
    pub async fn authenticate_api_client(
        &self,
        api_key: &str,
    ) -> anyhow::Result<Option<ApiClient>> {
        let token_hash = digest(api_key);
        let row = sqlx::query_as::<_, AuthenticatedRow>(
            r#"SELECT id, user_id, name, scopes_json, created_at, last_used_at, revoked_at,
                      COALESCE(last_used_at BETWEEN datetime('now', '-60 seconds')
                                                AND datetime('now'), 0) AS last_used_recently
               FROM api_clients WHERE token_hash = ? AND revoked_at IS NULL"#,
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        // Every request authenticates, and a write takes the database's only
        // writer. Minutes are all anyone reads from this, so skip the write
        // entirely until the recorded time is a minute old.
        if row.last_used_recently == 0 {
            sqlx::query("UPDATE api_clients SET last_used_at = datetime('now') WHERE id = ?")
                .bind(&row.client.id)
                .execute(&self.pool)
                .await?;
        }
        client_from_row(row.client).map(Some)
    }

    pub async fn revoke_api_client(&self, id: &str) -> anyhow::Result<bool> {
        Ok(sqlx::query(
            "UPDATE api_clients SET revoked_at = datetime('now')
             WHERE id = ? AND revoked_at IS NULL",
        )
        .bind(id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Revokes every paired device, returning how many there were.
    pub async fn revoke_all_api_clients(&self) -> anyhow::Result<u64> {
        let result = sqlx::query(
            "UPDATE api_clients SET revoked_at = datetime('now') WHERE revoked_at IS NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    pub async fn reset_pairing(&self) -> anyhow::Result<Vec<String>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM api_pairing_requests WHERE consumed_at IS NULL")
            .execute(&mut *tx)
            .await?;
        let revoked = sqlx::query_scalar(
            "UPDATE api_clients SET revoked_at = datetime('now')
             WHERE revoked_at IS NULL AND substr(id, 1, length(?1)) != ?1 RETURNING id",
        )
        .bind(APP_CLIENT_PREFIX)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(revoked)
    }

    /// The user a device belongs to, revoked or not. `None` for an unknown id.
    pub async fn api_client_user_id(&self, id: &str) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT user_id FROM api_clients WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    pub async fn api_client_is_active(&self, id: &str) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM api_clients WHERE id = ? AND revoked_at IS NULL)",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?)
    }

    #[cfg(test)]
    async fn stored_client_hash(&self, id: &str) -> anyhow::Result<String> {
        Ok(
            sqlx::query("SELECT token_hash FROM api_clients WHERE id = ?")
                .bind(id)
                .fetch_one(&self.pool)
                .await?
                .try_get("token_hash")?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn database() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.sqlite"))
            .await
            .unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn a_busy_device_records_its_use_at_most_once_a_minute() {
        let (_dir, db) = database().await;
        let key = db.create_app_key("Script").await.unwrap();
        let id = &key.client.id;
        // What requests find recorded, and whether they should replace it.
        for (recorded, replaced) in [
            (None, true),
            (Some("-30 seconds"), false),
            (Some("-2 minutes"), true),
            // The clock was set back since.
            (Some("+1 day"), true),
        ] {
            sqlx::query("UPDATE api_clients SET last_used_at = datetime('now', ?) WHERE id = ?")
                .bind(recorded)
                .bind(id)
                .execute(&db.pool)
                .await
                .unwrap();
            let before = db.api_client(id).await.unwrap().unwrap().last_used_at;
            assert!(
                db.authenticate_api_client(&key.api_key)
                    .await
                    .unwrap()
                    .is_some()
            );
            let after = db.api_client(id).await.unwrap().unwrap().last_used_at;
            assert!(after.is_some());
            assert_eq!(before != after, replaced, "{recorded:?}");
        }
    }

    #[tokio::test]
    async fn unnamed_invites_take_the_receiving_device_name_without_changing_grants() {
        let (_dir, db) = database().await;
        let created = db
            .create_pairing_request("  ", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let preview = db
            .preview_pairing_request(&created.request.id, &created.code)
            .await
            .unwrap();
        assert!(preview.client_name.is_empty());
        let issued = db
            .claim_pairing_request_named(&created.request.id, &created.code, Some(" Studio Mac "))
            .await
            .unwrap();
        assert_eq!(issued.client.name, "Studio Mac");
        assert_eq!(issued.client.scopes, vec![ClientScope::Inference]);
        assert_eq!(issued.client.user_id, preview.user_id);
        assert_eq!(
            db.pairing_request(&created.request.id)
                .await
                .unwrap()
                .unwrap()
                .client_name,
            "Studio Mac"
        );
        assert!(
            db.claim_pairing_request_named(&created.request.id, &created.code, Some("Other"))
                .await
                .is_err()
        );
    }

    #[test]
    fn client_name_validation_explains_length_bounds() {
        let empty = valid_client_name("   ").unwrap_err().to_string();
        assert!(empty.contains("1–80"), "{empty}");
        let long = valid_client_name(&"x".repeat(81)).unwrap_err().to_string();
        assert!(long.contains("1–80") && long.contains("81"), "{long}");
        assert_eq!(valid_client_name("  Studio Mac  ").unwrap(), "Studio Mac");
    }

    #[tokio::test]
    async fn invalid_device_name_does_not_consume_invite_and_named_invites_keep_their_label() {
        let (_dir, db) = database().await;
        let unnamed = db
            .create_pairing_request("", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        for name in ["x".repeat(81), "bad\nname".into()] {
            assert!(
                db.claim_pairing_request_named(&unnamed.request.id, &unnamed.code, Some(&name))
                    .await
                    .is_err()
            );
        }
        assert!(
            db.preview_pairing_request(&unnamed.request.id, &unnamed.code)
                .await
                .is_ok()
        );
        let legacy = db
            .claim_pairing_request(&unnamed.request.id, &unnamed.code)
            .await
            .unwrap();
        assert_eq!(legacy.client.name, "Brazier device");
        let named = db
            .create_pairing_request("Work laptop", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let issued = db
            .claim_pairing_request_named(&named.request.id, &named.code, Some("OS device name"))
            .await
            .unwrap();
        assert_eq!(issued.client.name, "Work laptop");
    }

    #[tokio::test]
    async fn pairing_issues_a_hashed_scoped_credential_once() {
        let (_dir, db) = database().await;
        let created = db
            .create_pairing_request(
                "Dylan's laptop",
                &[
                    ClientScope::Agent,
                    ClientScope::Inference,
                    ClientScope::Agent,
                ],
                60,
            )
            .await
            .unwrap();
        assert_eq!(
            created.request.scopes,
            vec![ClientScope::Inference, ClientScope::Agent]
        );

        let issued = db
            .claim_pairing_request(&created.request.id, &created.code)
            .await
            .unwrap();
        assert_ne!(
            db.stored_client_hash(&issued.client.id).await.unwrap(),
            issued.api_key
        );
        assert!(
            db.authenticate_api_client(&issued.api_key)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.claim_pairing_request(&created.request.id, &created.code)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn wrong_pairing_codes_exhaust_the_attempt_budget() {
        let (_dir, db) = database().await;
        let created = db
            .create_pairing_request("Tablet", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        for _ in 0..MAX_PAIRING_ATTEMPTS {
            assert!(
                db.claim_pairing_request(&created.request.id, "wrong")
                    .await
                    .is_err()
            );
        }
        assert!(
            db.claim_pairing_request(&created.request.id, &created.code)
                .await
                .is_err()
        );
        assert_eq!(
            db.pairing_request(&created.request.id)
                .await
                .unwrap()
                .unwrap()
                .attempts,
            MAX_PAIRING_ATTEMPTS
        );
    }

    #[tokio::test]
    async fn concurrent_claims_issue_exactly_one_credential() {
        let (_dir, db) = database().await;
        let created = db
            .create_pairing_request("One client", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let first_db = db.clone();
        let first_id = created.request.id.clone();
        let first_code = created.code.clone();
        let second_db = db.clone();
        let second_id = created.request.id.clone();
        let second_code = created.code.clone();
        let (first, second) = tokio::join!(
            async move { first_db.claim_pairing_request(&first_id, &first_code).await },
            async move {
                second_db
                    .claim_pairing_request(&second_id, &second_code)
                    .await
            }
        );
        assert_ne!(
            first.is_ok(),
            second.is_ok(),
            "exactly one concurrent claimant must receive a credential"
        );
        assert_eq!(db.list_api_clients().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn concurrent_distinct_pairings_can_be_previewed_claimed_and_cancelled() {
        let (_dir, db) = database().await;
        let scopes = [ClientScope::Inference];
        let first = db
            .create_pairing_request("First", &scopes, 60)
            .await
            .unwrap();
        let second = db
            .create_pairing_request("Second", &scopes, 60)
            .await
            .unwrap();
        let cancelled = db
            .create_pairing_request("Third", &scopes, 60)
            .await
            .unwrap();
        let (preview, claim, cancel) = tokio::join!(
            db.preview_pairing_request(&first.request.id, &first.code),
            db.claim_pairing_request(&second.request.id, &second.code),
            db.cancel_pairing_request(&cancelled.request.id),
        );
        assert_eq!(preview.unwrap(), first.request);
        assert!(claim.is_ok());
        assert!(cancel.unwrap());
        assert!(
            db.claim_pairing_request(&first.request.id, &first.code)
                .await
                .is_ok()
        );
        assert!(
            db.claim_pairing_request(&cancelled.request.id, &cancelled.code)
                .await
                .unwrap_err()
                .is::<PairingUnavailable>()
        );
        assert_eq!(db.list_api_clients().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn expired_and_cancelled_pairings_cannot_be_claimed() {
        let (_dir, db) = database().await;
        let expired = db
            .create_pairing_request("Old client", &[ClientScope::Inference], 1)
            .await
            .unwrap();
        sqlx::query("UPDATE api_pairing_requests SET expires_at = 0 WHERE id = ?")
            .bind(&expired.request.id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            db.claim_pairing_request(&expired.request.id, &expired.code)
                .await
                .is_err()
        );

        let cancelled = db
            .create_pairing_request("Cancelled", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        assert!(
            db.cancel_pairing_request(&cancelled.request.id)
                .await
                .unwrap()
        );
        assert!(
            db.claim_pairing_request(&cancelled.request.id, &cancelled.code)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn revocation_is_immediate_and_survives_reopen() {
        let (dir, db) = database().await;
        let created = db
            .create_pairing_request("CLI", &[ClientScope::Management], 60)
            .await
            .unwrap();
        let issued = db
            .claim_pairing_request(&created.request.id, &created.code)
            .await
            .unwrap();
        assert!(db.revoke_api_client(&issued.client.id).await.unwrap());
        assert!(
            db.authenticate_api_client(&issued.api_key)
                .await
                .unwrap()
                .is_none()
        );
        drop(db);
        let reopened = Database::open(&dir.path().join("test.sqlite"))
            .await
            .unwrap();
        let client = reopened
            .api_client(&issued.client.id)
            .await
            .unwrap()
            .unwrap();
        assert!(client.revoked_at.is_some());
        assert!(
            reopened
                .authenticate_api_client(&issued.api_key)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn daemon_identity_is_stable_but_its_display_name_is_configurable() {
        let (dir, db) = database().await;
        let first = db.daemon_identity(Some("Studio Mac")).await.unwrap();
        drop(db);
        let reopened = Database::open(&dir.path().join("test.sqlite"))
            .await
            .unwrap();
        let same = reopened.daemon_identity(None).await.unwrap();
        assert_eq!(same.instance_id, first.instance_id);
        assert_eq!(same.display_name, "Studio Mac");
        let renamed = reopened
            .daemon_identity(Some("Basement GPU"))
            .await
            .unwrap();
        assert_eq!(renamed.instance_id, first.instance_id);
        assert_eq!(renamed.display_name, "Basement GPU");
    }

    #[tokio::test]
    async fn a_name_the_owner_chose_outranks_the_one_the_host_starts_with() {
        let (_dir, db) = database().await;
        db.daemon_identity(Some("studio-mac")).await.unwrap();
        let named = db.set_daemon_display_name(Some(" Studio ")).await.unwrap();
        assert_eq!(named.display_name, "Studio");
        assert!(named.custom_name);
        let restarted = db.daemon_identity(Some("studio-mac-2")).await.unwrap();
        assert_eq!(restarted.display_name, "Studio");
        let reset = db.set_daemon_display_name(None).await.unwrap();
        assert_eq!(reset.display_name, "studio-mac-2");
        assert!(!reset.custom_name);
        assert!(db.set_daemon_display_name(Some("  ")).await.is_err());
    }
}
