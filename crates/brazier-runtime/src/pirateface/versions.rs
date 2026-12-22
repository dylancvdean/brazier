//! Turn a repository's torrents into the versions a person can choose between.
//!
//! Pirate Face names a repository's torrents with opaque ids, and one torrent
//! may hold many quantizations or only some shards of one. Nothing here should
//! ever offer a build that would not run once downloaded.
use super::{Client, Entry, Listing, ranking};
use crate::{hardware::HardwareInfo, models_store, recommendations};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Torrents to ask about for file sizes and seeders. Repositories rarely have
/// more, and each costs Pirate Face two small requests.
const MAX_TORRENTS: usize = 12;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Version {
    /// Quantization name, or the file name when the publisher uses none.
    pub label: String,
    /// Which of the repository's torrents holds it; None is the default one.
    pub torrent: Option<String>,
    pub files: Vec<String>,
    /// Lets the model read images. In the same torrent as the weights.
    pub projector: Option<String>,
    pub size: Option<u64>,
    pub seeders: Option<u64>,
    pub recommended: bool,
    /// The smallest build, offered although it is over the memory budget.
    pub tight: bool,
}

/// How a finished download is installed, so nobody has to know the format.
pub fn install_engine(repo: &str, paths: &[String]) -> &'static str {
    let has = |suffix: &str| {
        paths
            .iter()
            .any(|path| path.to_ascii_lowercase().ends_with(suffix))
    };
    if paths.iter().any(|path| is_weight(path)) {
        "llama.cpp"
    } else if repo.to_ascii_lowercase().contains("mlx") && has(".safetensors") && has("config.json")
    {
        // The library tells text from vision snapshots by their configuration.
        "mlx-lm"
    } else {
        "files"
    }
}

fn is_weight(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".gguf") && !models_store::is_companion_filename(path)
}

/// Shards named `…-00001-of-00003.gguf` only run when all three are present.
fn complete(files: &[String]) -> bool {
    let expected = files.first().and_then(|path| {
        path.strip_suffix(".gguf")?
            .rsplit_once("-of-")?
            .1
            .parse::<usize>()
            .ok()
    });
    expected.is_none_or(|count| count == files.len())
}

fn projector(paths: &[String]) -> Option<String> {
    let mut found: Vec<_> = paths
        .iter()
        .filter(|path| {
            let lower = path.to_ascii_lowercase();
            lower.ends_with(".gguf") && lower.contains("mmproj")
        })
        .collect();
    found.sort_by_key(|path| (!path.to_ascii_lowercase().contains("q8"), *path));
    found.first().map(|path| (*path).clone())
}

/// Drop the part of a file name that only repeats the model's name.
fn label(repo: &str, group: &str) -> String {
    let name = repo.rsplit('/').next().unwrap_or(repo);
    let base = match name.to_ascii_lowercase().strip_suffix("-gguf") {
        Some(short) => &name[..short.len()],
        None => name,
    };
    let tail = group
        .get(..base.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(base))
        .map_or(group, |_| {
            group[base.len()..].trim_start_matches(['-', '_', '.'])
        });
    if tail.is_empty() { "Standard" } else { tail }.replace('-', " ")
}

/// Every complete GGUF build, taken from the torrent best suited to hold it.
pub fn plan(listing: &Listing) -> Vec<Version> {
    let paths = |files: &Value| -> Vec<String> {
        files
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file["path"].as_str().map(str::to_owned))
            .collect()
    };
    let mut torrents = vec![(
        None,
        true,
        listing
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>(),
    )];
    for quant in &listing.quants {
        let Some(torrent) = quant["quant"].as_str() else {
            continue;
        };
        if listing.quant.as_deref() != Some(torrent) {
            torrents.push((
                Some(torrent.to_owned()),
                quant["revision"] == listing.revision,
                paths(&quant["files"]),
            ));
        }
    }
    // Current revision first, then torrents that also carry the projector. The
    // sort is stable, so the default torrent wins when it is just as good.
    torrents.sort_by_key(|(_, current, files)| (!current, projector(files).is_none()));
    let mut versions = BTreeMap::new();
    for (torrent, _, files) in torrents {
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        for path in files.iter().filter(|path| is_weight(path)) {
            groups
                .entry(models_store::shard_group(path))
                .or_default()
                .push(path.clone());
        }
        for (group, mut parts) in groups {
            parts.sort();
            if !complete(&parts) || versions.contains_key(&group) {
                continue;
            }
            versions.insert(
                group.clone(),
                Version {
                    label: label(&listing.repo, &group),
                    torrent: torrent.clone(),
                    files: parts,
                    projector: projector(&files),
                    size: None,
                    seeders: None,
                    recommended: false,
                    tight: false,
                },
            );
        }
    }
    versions.into_values().collect()
}

/// Mark the build Brazier would pick for this computer and list it first, then
/// the rest from largest to smallest.
pub fn recommend(versions: &mut [Version], pinned: Option<&str>, memory: Option<u64>) {
    let files: Vec<_> = versions
        .iter()
        .filter_map(|version| Some((version.files.first()?.clone(), Some(version.size?))))
        .collect();
    let choice = pinned
        .and_then(|quant| recommendations::find_quant(&files, quant))
        .or_else(|| recommendations::choose_quant(&files, memory?));
    if let Some(choice) = choice {
        for version in versions.iter_mut() {
            if version.files.first() == choice.files.first() {
                version.recommended = !choice.tight;
                version.tight = choice.tight;
            }
        }
    }
    versions
        .sort_by(|a, b| (b.recommended, b.size, &a.label).cmp(&(a.recommended, a.size, &b.label)));
}

impl Client {
    /// A preview plus the versions to choose from and how they install.
    pub async fn details(
        &self,
        listing: &Listing,
        hardware: &HardwareInfo,
    ) -> anyhow::Result<Value> {
        use futures::StreamExt;
        let sizes = |preview: &Value| -> HashMap<String, u64> {
            preview["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|file| {
                    Some((file["path"].as_str()?.to_owned(), file["size"].as_u64()?))
                })
                .collect()
        };
        let mut versions = plan(listing);
        let wanted: BTreeSet<_> = versions
            .iter()
            .filter_map(|version| version.torrent.clone())
            .collect();
        let mut known = HashMap::new();
        let mut others = futures::stream::iter(wanted.into_iter().take(MAX_TORRENTS))
            .map(|torrent| async move {
                let other = self.lookup(&listing.repo, Some(&torrent)).await?;
                let preview = self.preview(&other).await?;
                anyhow::Ok((torrent, preview, other.seeders))
            })
            .buffer_unordered(4);
        let (main, ()) = tokio::join!(self.preview(listing), async {
            while let Some(result) = others.next().await {
                match result {
                    Ok((torrent, preview, seeders)) => {
                        known.insert(Some(torrent), (sizes(&preview), seeders));
                    }
                    // One unavailable torrent must not hide the versions that work.
                    Err(error) => tracing::debug!(%error, "read Pirate Face torrent variant"),
                }
            }
        });
        let mut value = match main {
            Ok(value) => {
                known.insert(None, (sizes(&value), listing.seeders));
                value
            }
            Err(error) => {
                versions.retain(|version| known.contains_key(&version.torrent));
                if versions.is_empty() {
                    return Err(error);
                }
                serde_json::json!({ "listing": listing, "files": [] })
            }
        };
        for version in &mut versions {
            if let Some((sizes, seeders)) = known.get(&version.torrent) {
                version.size = version.files.iter().map(|path| sizes.get(path)).sum();
                version.seeders = *seeders;
            }
        }
        let entry = Entry {
            repo: listing.repo.clone(),
            revision: listing.revision.clone(),
            infohash: listing.infohash.clone(),
            magnet: listing.magnet.clone(),
            build: String::new(),
        };
        let pinned = ranking::rank(
            std::iter::once(&entry),
            hardware,
            self.root.parent().unwrap_or(&self.root),
        )
        .pop()
        .and_then(|ranked| ranked.recommended_quant);
        recommend(
            &mut versions,
            pinned.as_deref(),
            crate::hardware::recommendation_memory_bytes(hardware),
        );
        let paths: Vec<String> = sizes(&value).into_keys().collect();
        value["engine"] = install_engine(
            &listing.repo,
            &versions
                .iter()
                .flat_map(|version| version.files.clone())
                .chain(paths)
                .collect::<Vec<_>>(),
        )
        .into();
        value["versions"] = serde_json::to_value(versions)?;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pirateface::ManifestFile;
    use serde_json::json;

    fn listing(files: &[&str], quants: Value) -> Listing {
        Listing {
            repo: "unsloth/Qwen4-35B-A3B-GGUF".into(),
            revision: "a".repeat(40),
            infohash: "b".repeat(40),
            magnet: String::new(),
            torrent: None,
            files: files
                .iter()
                .map(|path| ManifestFile {
                    path: (*path).into(),
                    sha256: "0".repeat(64),
                })
                .collect(),
            quants: serde_json::from_value(quants).unwrap(),
            seeders: None,
            leechers: None,
            hf: None,
            quant: Some("default".into()),
        }
    }

    #[test]
    fn versions_are_named_complete_and_free_of_helpers() {
        let current = "a".repeat(40);
        let file = |path: &str| json!({ "path": path });
        let versions = plan(&listing(
            &[
                "README.md",
                "MTP/mtp-Qwen4-35B-A3B-Q8_0.gguf",
                "UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf",
                "UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00002-of-00002.gguf",
                "mmproj-BF16.gguf",
            ],
            json!([
                {"quant": "default", "revision": current, "files": []},
                // One shard of three can never run.
                {"quant": "part", "revision": current, "files": [
                    file("BF16/Qwen4-35B-A3B-BF16-00002-of-00003.gguf")]},
                {"quant": "small", "revision": current, "files": [
                    file("Qwen4-35B-A3B-Q2_K.gguf"),
                    file("UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf"),
                    file("UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00002-of-00002.gguf")]},
                {"quant": "old", "revision": "c".repeat(40), "files": [
                    file("Qwen4-35B-A3B-Q2_K.gguf"), file("mmproj-F16.gguf")]},
            ]),
        ));
        let summary: Vec<_> = versions
            .iter()
            .map(|v| (v.label.as_str(), v.torrent.as_deref(), v.files.len()))
            .collect();
        assert_eq!(
            summary,
            [("Q2_K", Some("small"), 1), ("UD Q4_K_XL", None, 2)]
        );
        assert_eq!(versions[1].projector.as_deref(), Some("mmproj-BF16.gguf"));
    }

    #[test]
    fn recommendation_fits_memory_and_leads_the_list() {
        let mut versions = plan(&listing(
            &[
                "Qwen4-35B-A3B-Q2_K.gguf",
                "Qwen4-35B-A3B-Q4_K_M.gguf",
                "Qwen4-35B-A3B-Q8_0.gguf",
            ],
            json!([]),
        ));
        for (version, size) in versions.iter_mut().zip([12, 21, 37]) {
            version.size = Some(size * 1_000_000_000);
        }
        let mut pinned = versions.clone();
        recommend(&mut versions, None, Some(48_000_000_000));
        assert_eq!(versions[0].label, "Q4_K_M");
        assert!(versions[0].recommended);
        assert_eq!(versions.iter().filter(|v| v.recommended).count(), 1);
        assert_eq!(versions[1].label, "Q8_0");
        recommend(&mut pinned, Some("Q2_K"), Some(48_000_000_000));
        assert_eq!(pinned[0].label, "Q2_K");
        // Nothing fits: point at the smallest without calling it a good choice.
        recommend(&mut pinned, None, Some(4_000_000_000));
        assert!(pinned.iter().any(|v| v.tight && v.label == "Q2_K"));
    }

    #[test]
    fn install_type_follows_the_files() {
        let files = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            install_engine("a/Model-GGUF", &files(&["m-Q4_K_M.gguf"])),
            "llama.cpp"
        );
        assert_eq!(
            install_engine(
                "mlx-community/Model-4bit",
                &files(&["config.json", "model.safetensors"])
            ),
            "mlx-lm"
        );
        assert_eq!(
            install_engine("a/Model", &files(&["config.json", "model.safetensors"])),
            "files"
        );
        assert_eq!(
            install_engine("a/Model", &files(&["mmproj-F16.gguf"])),
            "files"
        );
    }
}
