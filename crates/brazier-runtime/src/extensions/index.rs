//! A release can opt into a community feed by embedding its URL and public keys.
//! Clients select a published recipe id; the daemon owns feed trust and caching.
use super::{Manifest, catalog::digest_bytes};
use anyhow::{Context, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize)]
struct Envelope {
    payload: String,
    signature: String,
}
#[derive(Deserialize)]
struct Index {
    version: u32,
    recipes: Vec<Entry>,
}
#[derive(Deserialize, Serialize)]
pub struct Entry {
    pub id: String,
    pub manifest: String,
    pub sha256: String,
}

const MAX_BYTES: usize = 8 * 1024 * 1024;
const KEYS: Option<&str> = option_env!("BRAZIER_ENGINE_INDEX_PUBLIC_KEYS");
const FEED: Option<&str> = option_env!("BRAZIER_ENGINE_INDEX_URL");
static FETCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn decode(bytes: &[u8], keys: &str) -> anyhow::Result<Vec<Manifest>> {
    ensure!(bytes.len() <= MAX_BYTES, "engine index exceeds size limit");
    let envelope: Envelope = serde_json::from_slice(bytes)?;
    let payload = STANDARD.decode(envelope.payload)?;
    let signature = STANDARD.decode(envelope.signature)?;
    let verified = keys
        .split(',')
        .filter_map(|key| hex::decode(key.trim()).ok())
        .any(|key| {
            ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
                .verify(&payload, &signature)
                .is_ok()
        });
    ensure!(verified, "untrusted engine index signature");
    let index: Index = serde_json::from_slice(&payload)?;
    ensure!(index.version == 1, "unsupported engine index version");
    let mut ids = BTreeSet::new();
    let mut recipes = Vec::new();
    for entry in index.recipes {
        ensure!(ids.insert(entry.id.clone()), "duplicate index entry");
        ensure!(
            digest_bytes(entry.manifest.as_bytes()) == entry.sha256,
            "manifest digest differs from index"
        );
        let manifest: Manifest = serde_json::from_str(&entry.manifest)?;
        ensure!(manifest.id == entry.id, "index id differs from manifest");
        manifest.validate()?;
        recipes.push(manifest);
    }
    Ok(recipes)
}

fn cache(data_dir: &Path) -> PathBuf {
    data_dir.join("engines/signed-index.json")
}

pub(super) fn known(data_dir: &Path) -> anyhow::Result<Vec<Manifest>> {
    let mut entries = super::bundled()?;
    let Some(keys) = KEYS else { return Ok(entries) };
    match std::fs::read(cache(data_dir)) {
        Ok(bytes) => {
            for entry in decode(&bytes, keys)? {
                ensure!(
                    !entries.iter().any(|m| m.id == entry.id),
                    "listed engine collides with bundled recipe"
                );
                entries.push(entry);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(entries)
}

pub async fn browse(client: &reqwest::Client, data_dir: &Path) -> anyhow::Result<Vec<Manifest>> {
    let (Some(keys), Some(url)) = (KEYS, FEED) else {
        return known(data_dir);
    };
    let _guard = FETCH.lock().await;
    let path = cache(data_dir);
    let fresh = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(86400));
    if !fresh {
        ensure!(
            reqwest::Url::parse(url)?.scheme() == "https",
            "index URL must use HTTPS"
        );
        let response = client
            .get(url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        match response {
            Ok(mut response) => {
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    ensure!(
                        bytes.len().saturating_add(chunk.len()) <= MAX_BYTES,
                        "engine index exceeds size limit"
                    );
                    bytes.extend_from_slice(&chunk);
                }
                let entries = decode(&bytes, keys)?;
                let bundled = super::bundled()?;
                ensure!(
                    entries
                        .iter()
                        .all(|entry| !bundled.iter().any(|b| b.id == entry.id)),
                    "listed id collides with bundled recipe"
                );
                crate::persistence::write(&path, &bytes, "signed engine index").await?;
            }
            Err(error) if path.is_file() => {
                tracing::warn!(%error,"using cached signed engine index")
            }
            Err(error) => return Err(error).context("fetch engine index"),
        }
    }
    known(data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    #[test]
    fn verifies_exact_index_bytes_and_pins_each_manifest() {
        let key = Ed25519KeyPair::from_seed_unchecked(&[12u8; 32]).unwrap();
        let manifest = include_str!("../../../../engine-extensions/rapid-mlx/engine.json");
        let mut index = serde_json::json!({"version":1,"recipes":[{"id":"brazier.rapid-mlx","sha256":digest_bytes(manifest.as_bytes()),"manifest":manifest}]});
        let encode = |v: &serde_json::Value| {
            let payload = serde_json::to_vec(v).unwrap();
            serde_json::to_vec(&serde_json::json!({"payload":STANDARD.encode(&payload),"signature":STANDARD.encode(key.sign(&payload).as_ref())})).unwrap()
        };
        let trusted = hex::encode(key.public_key().as_ref());
        assert_eq!(decode(&encode(&index), &trusted).unwrap().len(), 1);
        assert!(decode(&encode(&index), &"00".repeat(32)).is_err());
        index["recipes"][0]["sha256"] = serde_json::json!("00".repeat(32));
        assert!(decode(&encode(&index), &trusted).is_err());
    }
}
