//! The knowledge registry: a JSON index listing the packs a host publishes,
//! with the version, checksum and licence of each.
//!
//! Brazier ships with no registry address. Whoever runs one configures its URL;
//! everything a pack downloads from is derived from that URL.

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::pack::{LOCAL_ID_PREFIX, PackCounts, PackMeta, SPEC_VERSION, valid_id, valid_version};

/// The downloadable file of one pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackFile {
    /// Relative to the registry index, or absolute.
    pub url: String,
    /// Size of the download.
    pub bytes: u64,
    /// SHA-256 of the download, lowercase hex.
    pub sha256: String,
    /// `zstd`, or `none` when the pack is served as is.
    #[serde(default = "default_compression")]
    pub compression: String,
    /// Size on disk once installed.
    pub unpacked_bytes: u64,
    /// SHA-256 of the installed pack.
    pub unpacked_sha256: String,
}

fn default_compression() -> String {
    "zstd".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryPack {
    #[serde(flatten)]
    pub meta: PackMeta,
    #[serde(flatten)]
    pub counts: PackCounts,
    pub file: PackFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryIndex {
    pub spec_version: u32,
    /// When the index was written, RFC 3339.
    #[serde(default)]
    pub generated_at: String,
    pub packs: Vec<RegistryPack>,
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl RegistryIndex {
    /// Parse an index, dropping nothing: one bad entry fails the whole index
    /// so a damaged registry is noticed rather than half-shown.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let index: Self = serde_json::from_str(text).context("the registry index is not valid")?;
        ensure!(
            index.spec_version == SPEC_VERSION,
            "the registry uses spec version {}; this Brazier reads version {SPEC_VERSION}",
            index.spec_version
        );
        let mut seen = std::collections::HashSet::new();
        for pack in &index.packs {
            let id = &pack.meta.id;
            ensure!(valid_id(id), "the registry lists an invalid pack id `{id}`");
            ensure!(seen.insert(id.clone()), "the registry lists `{id}` twice");
            ensure!(
                !id.starts_with(LOCAL_ID_PREFIX),
                "`{id}`: ids starting `{LOCAL_ID_PREFIX}` are reserved for local imports"
            );
            ensure!(
                valid_version(&pack.meta.version),
                "`{id}` has an invalid version `{}`",
                pack.meta.version
            );
            ensure!(!pack.meta.title.is_empty(), "`{id}` has no title");
            ensure!(
                is_sha256(&pack.file.sha256) && is_sha256(&pack.file.unpacked_sha256),
                "`{id}` has a malformed checksum"
            );
            ensure!(
                pack.file.bytes > 0 && pack.file.unpacked_bytes > 0,
                "`{id}` has no size"
            );
            ensure!(
                matches!(pack.file.compression.as_str(), "zstd" | "none"),
                "`{id}` uses unsupported compression `{}`",
                pack.file.compression
            );
        }
        Ok(index)
    }

    pub fn pack(&self, id: &str) -> Option<&RegistryPack> {
        self.packs.iter().find(|pack| pack.meta.id == id)
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

/// Check a registry address the user typed. HTTPS is required except for a
/// registry on this machine.
pub fn parse_registry_url(text: &str) -> anyhow::Result<Url> {
    let url = Url::parse(text.trim()).context("the registry address is not a URL")?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "the registry address must not contain credentials"
    );
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(&url) => {}
        _ => bail!("the registry address must use https"),
    }
    ensure!(url.host().is_some(), "the registry address has no host");
    Ok(url)
}

/// Where a pack file is fetched from.
///
/// A path in the index resolves against the index's own address. An absolute
/// URL is accepted only on the registry's own origin or on a host the user
/// listed, so an index cannot send the downloader somewhere unexpected.
pub fn resolve_file_url(
    registry: &Url,
    file: &str,
    download_hosts: &[String],
) -> anyhow::Result<Url> {
    let url = registry
        .join(file)
        .with_context(|| format!("pack file address `{file}` is not valid"))?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "a pack file address must not contain credentials"
    );
    let same_origin = url.origin() == registry.origin();
    let listed = url.host_str().is_some_and(|host| {
        download_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    });
    ensure!(
        same_origin || listed,
        "pack file host `{}` is neither the registry's nor in the allowed download hosts",
        url.host_str().unwrap_or_default()
    );
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && same_origin && is_loopback(&url)),
        "pack files must be served over https"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_json(file_url: &str) -> String {
        serde_json::json!({
            "spec_version": 1,
            "generated_at": "2026-11-01T00:00:00Z",
            "packs": [{
                "id": "us-case-law-ca9", "version": "2026.10", "title": "Ninth Circuit opinions",
                "category": "federal-law", "group": "us-case-law",
                "partition_kind": "court", "partition": "ca9",
                "snapshot": "2026-10-01", "license": "Public domain",
                "documents": 10, "tables": 0, "entities": 0,
                "file": {
                    "url": file_url, "bytes": 100, "sha256": "a".repeat(64),
                    "unpacked_bytes": 400, "unpacked_sha256": "b".repeat(64)
                }
            }]
        })
        .to_string()
    }

    #[test]
    fn parses_an_index_and_rejects_damaged_ones() {
        let index = RegistryIndex::parse(&index_json("packs/ca9.bkp.zst")).unwrap();
        let pack = index.pack("us-case-law-ca9").unwrap();
        assert_eq!(pack.meta.partition_kind, "court");
        assert_eq!(pack.counts.documents, 10);
        assert_eq!(pack.file.compression, "zstd");

        let good = index_json("packs/ca9.bkp.zst");
        for (from, to) in [
            ("\"spec_version\":1", "\"spec_version\":2"),
            ("us-case-law-ca9", "../etc"),
            ("us-case-law-ca9", "import-notes"),
            ("2026.10", "../../2026"),
            (&"a".repeat(64), "abc"),
            ("\"bytes\":100", "\"bytes\":0"),
        ] {
            let bad = good.replace(from, to);
            assert_ne!(bad, good, "{from}");
            assert!(RegistryIndex::parse(&bad).is_err(), "{from} -> {to}");
        }
    }

    #[test]
    fn registry_addresses_need_https_unless_local() {
        assert!(parse_registry_url("https://packs.example.org/index.json").is_ok());
        assert!(parse_registry_url("http://127.0.0.1:8080/index.json").is_ok());
        assert!(parse_registry_url("http://localhost:8080/index.json").is_ok());
        assert!(parse_registry_url("http://packs.example.org/index.json").is_err());
        assert!(parse_registry_url("https://user:pw@packs.example.org/index.json").is_err());
        assert!(parse_registry_url("file:///etc/passwd").is_err());
        assert!(parse_registry_url("nonsense").is_err());
    }

    #[test]
    fn pack_files_stay_on_the_registry_or_a_listed_host() {
        let registry = parse_registry_url("https://packs.example.org/v1/index.json").unwrap();
        let hosts = vec!["cdn.example.net".to_owned()];
        assert_eq!(
            resolve_file_url(&registry, "packs/a.bkp.zst", &[])
                .unwrap()
                .as_str(),
            "https://packs.example.org/v1/packs/a.bkp.zst"
        );
        assert!(resolve_file_url(&registry, "https://cdn.example.net/a.bkp.zst", &hosts).is_ok());
        assert!(resolve_file_url(&registry, "https://cdn.example.net/a.bkp.zst", &[]).is_err());
        assert!(resolve_file_url(&registry, "//evil.example/a.bkp.zst", &hosts).is_err());
        assert!(resolve_file_url(&registry, "http://packs.example.org/a.bkp.zst", &[]).is_err());
        assert!(resolve_file_url(&registry, "http://cdn.example.net/a.bkp.zst", &hosts).is_err());
        assert!(resolve_file_url(&registry, "file:///etc/passwd", &hosts).is_err());

        let local = parse_registry_url("http://127.0.0.1:9000/index.json").unwrap();
        assert!(resolve_file_url(&local, "a.bkp.zst", &[]).is_ok());
        assert!(resolve_file_url(&local, "http://127.0.0.1:9001/a.bkp.zst", &[]).is_err());
    }
}
