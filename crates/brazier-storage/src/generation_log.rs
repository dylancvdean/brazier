//! A record of what the Generate endpoints produced, so any client of this
//! host can list past generations rather than only the ones it started.
//!
//! The media itself stays in the blob store; an entry holds the blob reference
//! and the settings the job ran with. Deleting an entry leaves the blob, which
//! a conversation may also reference.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::blob_store::StoredBlob;

/// Oldest entries are dropped beyond this.
pub const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerationBlob {
    pub sha256: String,
    pub mime_type: String,
    pub size_bytes: u64,
    /// The name the generated file was stored under, for download/export UIs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerationEntry {
    pub id: String,
    /// The user who asked for it. Entries from before users are the admin's.
    #[serde(default = "default_user_id")]
    pub user_id: String,
    /// `image` or `video`.
    pub modality: String,
    /// Seconds since the Unix epoch.
    pub created_at: u64,
    pub blob: GenerationBlob,
    /// What the engine reported for the job: prompt, model and settings.
    pub metadata: Value,
}

fn default_user_id() -> String {
    crate::users::ADMIN_USER_ID.to_owned()
}

// One process writes the file; this keeps its read-modify-write cycles apart.
static LOCK: Mutex<()> = Mutex::new(());

fn log_path(data_dir: &Path) -> PathBuf {
    data_dir.join("generations.json")
}

fn read(data_dir: &Path) -> Vec<GenerationEntry> {
    match std::fs::read(log_path(data_dir)) {
        Ok(raw) => parse(&raw).0,
        Err(_) => Vec::new(),
    }
}

/// The entries that can be read, and whether the file as a whole could not.
///
/// Entries are read one by one so a damaged one does not hide the rest, and a
/// file cut short (a crash mid-write, a full disk) still gives back every
/// entry before the cut.
fn parse(raw: &[u8]) -> (Vec<GenerationEntry>, bool) {
    let (values, damaged) = match serde_json::from_slice::<Vec<Value>>(raw) {
        Ok(values) => (values, false),
        Err(_) => (salvage(raw), true),
    };
    let entries = values
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect();
    (entries, damaged)
}

/// The complete values at the start of a JSON array that does not parse.
fn salvage(raw: &[u8]) -> Vec<Value> {
    let skip = |at: &mut usize, bytes: &[u8]| {
        while *at < raw.len() && bytes.contains(&raw[*at]) {
            *at += 1;
        }
    };
    let mut values = Vec::new();
    let mut at = 0;
    skip(&mut at, b" \t\r\n");
    if raw.get(at) != Some(&b'[') {
        return values;
    }
    at += 1;
    loop {
        skip(&mut at, b" \t\r\n,");
        let mut stream = serde_json::Deserializer::from_slice(&raw[at..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(value)) => {
                at += stream.byte_offset();
                values.push(value);
            }
            _ => return values,
        }
    }
}

/// Read the log for a change that writes it back. A file that exists but
/// cannot be read fails the change rather than being replaced. One that does
/// not parse is copied aside first, so the write that follows never destroys
/// the only copy of what it held.
fn read_for_update(data_dir: &Path) -> anyhow::Result<Vec<GenerationEntry>> {
    let path = log_path(data_dir);
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("read generation log"),
    };
    let (entries, damaged) = parse(&raw);
    if damaged {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        let aside = data_dir.join(format!("generations.json.damaged-{stamp}"));
        std::fs::copy(&path, &aside).context("keep a copy of the damaged generation log")?;
        tracing::warn!(
            path = %aside.display(),
            kept = entries.len(),
            "generation log was damaged; kept a copy and the entries that could be read"
        );
    }
    Ok(entries)
}

fn write(data_dir: &Path, entries: &[GenerationEntry]) -> anyhow::Result<()> {
    let path = log_path(data_dir);
    let partial = path.with_extension("json.part");
    {
        use std::io::Write as _;
        let mut file = std::fs::File::create(&partial).context("write generation log")?;
        file.write_all(&serde_json::to_vec(entries)?)
            .context("write generation log")?;
        // Flushed before the rename, so a crash cannot leave an empty log.
        file.sync_all().context("write generation log")?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&partial, &path).context("replace generation log")
}

/// Add a finished generation to a user's history, newest first. Each user
/// keeps up to [`MAX_ENTRIES`].
pub fn record(
    data_dir: &Path,
    user_id: &str,
    modality: &str,
    blob: &StoredBlob,
    metadata: &Value,
) -> anyhow::Result<GenerationEntry> {
    let entry = GenerationEntry {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: user_id.to_owned(),
        modality: modality.to_owned(),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0),
        blob: GenerationBlob {
            sha256: blob.sha256.clone(),
            mime_type: blob.mime_type.clone(),
            size_bytes: blob.size_bytes,
            original_name: blob.original_name.clone(),
        },
        metadata: metadata.clone(),
    };
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read_for_update(data_dir)?;
    entries.insert(0, entry.clone());
    let mut kept = 0;
    entries.retain(|existing| {
        if existing.user_id != user_id {
            return true;
        }
        kept += 1;
        kept <= MAX_ENTRIES
    });
    write(data_dir, &entries)?;
    Ok(entry)
}

/// One user's generations, newest first.
pub fn list(data_dir: &Path, user_id: &str) -> Vec<GenerationEntry> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read(data_dir);
    entries.retain(|entry| entry.user_id == user_id);
    entries
}

/// Every entry, for telling whose a blob is at startup.
pub fn list_all(data_dir: &Path) -> Vec<GenerationEntry> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    read(data_dir)
}

/// False when the user has no entry with this id.
pub fn delete(data_dir: &Path, user_id: &str, id: &str) -> anyhow::Result<bool> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read_for_update(data_dir)?;
    let before = entries.len();
    entries.retain(|entry| !(entry.id == id && entry.user_id == user_id));
    if entries.len() == before {
        return Ok(false);
    }
    write(data_dir, &entries)?;
    Ok(true)
}

/// Drop a removed user's history. Returns the blobs its entries pointed at.
pub fn delete_user(data_dir: &Path, user_id: &str) -> anyhow::Result<Vec<String>> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read_for_update(data_dir)?;
    let blobs: Vec<String> = entries
        .iter()
        .filter(|entry| entry.user_id == user_id)
        .map(|entry| entry.blob.sha256.clone())
        .collect();
    if blobs.is_empty() {
        return Ok(blobs);
    }
    entries.retain(|entry| entry.user_id != user_id);
    write(data_dir, &entries)?;
    Ok(blobs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ADMIN: &str = crate::users::ADMIN_USER_ID;

    fn blob(sha: char) -> StoredBlob {
        StoredBlob {
            sha256: sha.to_string().repeat(64),
            mime_type: "image/png".to_owned(),
            size_bytes: 12,
            original_name: Some("generated.png".to_owned()),
        }
    }

    #[test]
    fn records_newest_first_and_deletes_by_id() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list(dir.path(), ADMIN).is_empty());
        let first = record(
            dir.path(),
            ADMIN,
            "image",
            &blob('a'),
            &json!({ "prompt": "one" }),
        )
        .unwrap();
        let second = record(
            dir.path(),
            ADMIN,
            "video",
            &blob('b'),
            &json!({ "prompt": "two" }),
        )
        .unwrap();
        let listed = list(dir.path(), ADMIN);
        assert_eq!(listed, vec![second.clone(), first.clone()]);
        assert_eq!(listed[0].metadata["prompt"], "two");

        assert!(delete(dir.path(), ADMIN, &first.id).unwrap());
        assert!(!delete(dir.path(), ADMIN, &first.id).unwrap());
        assert_eq!(list(dir.path(), ADMIN), vec![second]);
    }

    #[test]
    fn keeps_readable_entries_from_a_damaged_log() {
        let dir = tempfile::tempdir().unwrap();
        let kept = record(dir.path(), ADMIN, "image", &blob('c'), &json!({})).unwrap();
        let mut raw: Vec<Value> =
            serde_json::from_slice(&std::fs::read(log_path(dir.path())).unwrap()).unwrap();
        raw.push(json!({ "id": 7 }));
        std::fs::write(log_path(dir.path()), serde_json::to_vec(&raw).unwrap()).unwrap();
        assert_eq!(list(dir.path(), ADMIN), vec![kept]);

        std::fs::write(log_path(dir.path()), b"not json").unwrap();
        assert!(list(dir.path(), ADMIN).is_empty());
    }

    // A log cut short by a crash or a full disk must not be replaced by a
    // one-entry log the next time something is generated.
    #[test]
    fn recording_after_a_truncated_log_keeps_the_earlier_entries() {
        let dir = tempfile::tempdir().unwrap();
        for sha in ['a', 'b', 'c'] {
            record(dir.path(), ADMIN, "image", &blob(sha), &json!({})).unwrap();
        }
        let mut raw = std::fs::read(log_path(dir.path())).unwrap();
        raw.truncate(raw.len() - 1);
        std::fs::write(log_path(dir.path()), &raw).unwrap();
        assert_eq!(list(dir.path(), ADMIN).len(), 3);

        record(dir.path(), ADMIN, "image", &blob('e'), &json!({})).unwrap();
        assert_eq!(list(dir.path(), ADMIN).len(), 4);
    }

    #[test]
    fn an_unreadable_log_is_kept_aside_before_it_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(log_path(dir.path()), b"not json").unwrap();
        record(dir.path(), ADMIN, "image", &blob('f'), &json!({})).unwrap();
        assert_eq!(list(dir.path(), ADMIN).len(), 1);
        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("damaged"))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(kept[0].path()).unwrap(), b"not json");
    }

    #[test]
    fn drops_the_oldest_beyond_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let entry = |index: usize| GenerationEntry {
            id: index.to_string(),
            user_id: ADMIN.to_owned(),
            modality: "image".to_owned(),
            created_at: index as u64,
            blob: GenerationBlob {
                sha256: "d".repeat(64),
                mime_type: "image/png".to_owned(),
                size_bytes: 1,
                original_name: None,
            },
            metadata: json!({}),
        };
        let full: Vec<_> = (0..MAX_ENTRIES).map(entry).collect();
        write(dir.path(), &full).unwrap();
        let newest = record(dir.path(), ADMIN, "image", &blob('e'), &json!({})).unwrap();
        let listed = list(dir.path(), ADMIN);
        assert_eq!(listed.len(), MAX_ENTRIES);
        assert_eq!(listed[0], newest);
        assert_eq!(listed.last().unwrap().id, (MAX_ENTRIES - 2).to_string());
    }

    #[test]
    fn a_user_lists_and_deletes_only_their_own_generations() {
        let dir = tempfile::tempdir().unwrap();
        let mine = record(dir.path(), "ana", "image", &blob('a'), &json!({})).unwrap();
        let theirs = record(dir.path(), "ben", "image", &blob('b'), &json!({})).unwrap();
        assert_eq!(list(dir.path(), "ana"), vec![mine.clone()]);
        assert_eq!(list(dir.path(), "ben"), vec![theirs.clone()]);
        assert!(list(dir.path(), ADMIN).is_empty());

        assert!(!delete(dir.path(), "ben", &mine.id).unwrap());
        assert_eq!(list(dir.path(), "ana"), vec![mine]);

        assert_eq!(
            delete_user(dir.path(), "ben").unwrap(),
            vec!["b".repeat(64)]
        );
        assert!(list(dir.path(), "ben").is_empty());
        assert_eq!(list_all(dir.path()).len(), 1);
    }

    #[test]
    fn entries_written_before_users_belong_to_the_admin() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            log_path(dir.path()),
            serde_json::to_vec(&json!([{
                "id": "old",
                "modality": "image",
                "created_at": 1,
                "blob": { "sha256": "f".repeat(64), "mime_type": "image/png", "size_bytes": 1 },
                "metadata": {}
            }]))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(list(dir.path(), ADMIN).len(), 1);
        assert!(list(dir.path(), "ben").is_empty());
    }
}
