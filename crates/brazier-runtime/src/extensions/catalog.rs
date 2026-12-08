//! Author-defined file selections and immutable jobs for recipe-owned weights.

use super::{LocalModel, Package};
use crate::{active_downloads::StopFlag, db::Database, models_store};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Models {
    #[serde(default)]
    pub catalog: Vec<Entry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub sources: BTreeMap<String, Source>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub groups: Vec<Group>,
    #[serde(default)]
    pub presets: Vec<Preset>,
    /// File or directory within the bundle passed as the model path.
    pub entrypoint: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub label: String,
    pub choices: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub min_ram_gib: Option<u64>,
    #[serde(default)]
    pub min_vram_gib: Option<u64>,
    #[serde(default)]
    pub min_unified_gib: Option<u64>,
}

impl Preset {
    pub fn eligible(&self, host: &crate::hardware::HardwareInfo) -> bool {
        let fits = |required: Option<u64>, available: Option<u64>| {
            required.is_none_or(|gib| available.is_some_and(|bytes| bytes / (1 << 30) >= gib))
        };
        let unified =
            if host.integrated_gpu() || (host.os == "macos" && host.architecture == "aarch64") {
                host.memory_bytes
            } else {
                None
            };
        fits(self.min_ram_gib, host.memory_bytes)
            && fits(self.min_vram_gib, host.vram_bytes)
            && fits(self.min_unified_gib, unified)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub repo: String,
    pub revision: String,
    pub artifacts: BTreeMap<String, Artifact>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: String,
    pub label: String,
    pub min: usize,
    pub max: usize,
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub conflicts_with: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub model: String,
    #[serde(default)]
    pub choices: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct File {
    pub source: String,
    pub repo: String,
    pub revision: String,
    pub path: String,
    pub artifact: Artifact,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Bundle {
    pub engine: String,
    pub recipe_hash: String,
    pub selection: Selection,
    pub entrypoint: String,
    pub files: Vec<File>,
}

#[derive(Debug, Serialize)]
pub struct DownloadPlan {
    pub bundle: Bundle,
    pub plan_hash: String,
    pub bytes_local: u64,
    pub bytes_to_fetch: u64,
}

fn safe_path(path: &str) -> anyhow::Result<()> {
    models_store::validate_relative_path(path)?;
    for part in path.split('/') {
        ensure!(
            part.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b' '))
                && !part.ends_with(['.', ' ']),
            "invalid artifact path {path}"
        );
        let stem = part.split('.').next().unwrap().to_ascii_lowercase();
        ensure!(
            !matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
                && !["com", "lpt"].iter().any(|prefix| stem
                    .strip_prefix(prefix)
                    .is_some_and(|x| x.len() == 1 && x.as_bytes()[0].is_ascii_digit())),
            "reserved artifact path"
        );
    }
    Ok(())
}

fn lookup<'a>(
    entry: &'a Entry,
    reference: &str,
) -> anyhow::Result<(&'a str, &'a Source, &'a str, &'a Artifact)> {
    let (alias, path) = reference
        .split_once(':')
        .context("expected source:path file reference")?;
    let (alias, source) = entry
        .sources
        .get_key_value(alias)
        .context("unknown source")?;
    let (path, artifact) = source
        .artifacts
        .get_key_value(path)
        .with_context(|| format!("unlocked artifact {reference}"))?;
    Ok((alias, source, path, artifact))
}

impl Entry {
    pub fn recommended(&self, host: &crate::hardware::HardwareInfo) -> Option<&Preset> {
        self.presets.iter().find(|p| p.eligible(host))
    }
}
impl Models {
    pub fn validate(&self) -> anyhow::Result<()> {
        let mut ids = BTreeSet::new();
        for entry in &self.catalog {
            ensure!(
                super::segment(&entry.id) && ids.insert(&entry.id),
                "invalid or duplicate catalog id"
            );
            safe_path(&entry.entrypoint)?;
            let mut groups = BTreeSet::new();
            let mut options = BTreeSet::new();
            for (alias, source) in &entry.sources {
                ensure!(super::segment(alias), "invalid source name");
                models_store::validate_repo_id(&source.repo)?;
                ensure!(
                    source.revision.len() == 40
                        && source.revision.bytes().all(|b| b.is_ascii_hexdigit()),
                    "model revision must be an immutable commit"
                );
                let mut paths = BTreeSet::new();
                for (path, artifact) in &source.artifacts {
                    safe_path(path)?;
                    ensure!(
                        paths.insert(path.to_ascii_lowercase()),
                        "ambiguous artifact path"
                    );
                    ensure!(
                        artifact.sha256.len() == 64
                            && artifact
                                .sha256
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                        "invalid artifact SHA-256"
                    );
                }
            }
            for group in &entry.groups {
                ensure!(
                    super::segment(&group.id)
                        && groups.insert(&group.id)
                        && group.min <= group.max
                        && group.max <= group.options.len(),
                    "invalid selection group"
                );
                for option in &group.options {
                    ensure!(
                        super::segment(&option.id)
                            && options.insert(format!("{}.{}", group.id, option.id)),
                        "invalid or duplicate option"
                    );
                    for file in &option.files {
                        lookup(entry, file)?;
                    }
                }
            }
            for option in entry.groups.iter().flat_map(|g| &g.options) {
                for dependency in option.requires.iter().chain(&option.conflicts_with) {
                    ensure!(options.contains(dependency), "unknown option {dependency}");
                }
            }
            for file in &entry.files {
                lookup(entry, file)?;
            }
        }
        Ok(())
    }
}

pub(super) fn digest_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn digest(value: &impl Serialize) -> anyhow::Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}

impl Bundle {
    pub fn resolve(package: &Package, selection: Selection) -> anyhow::Result<Self> {
        Self::from_manifest(&package.request.manifest, selection)
    }
    pub fn from_manifest(manifest: &super::Manifest, selection: Selection) -> anyhow::Result<Self> {
        let entry = manifest
            .models
            .catalog
            .iter()
            .find(|e| e.id == selection.model)
            .context("unknown catalog model")?;
        for group in selection.choices.keys() {
            ensure!(
                entry.groups.iter().any(|g| &g.id == group),
                "unknown group {group}"
            );
        }
        let mut selected = BTreeSet::new();
        let mut options = Vec::new();
        for group in &entry.groups {
            let choices = selection.choices.get(&group.id);
            let count = choices.map_or(0, BTreeSet::len);
            ensure!(
                (group.min..=group.max).contains(&count),
                "invalid number of choices in {}",
                group.id
            );
            for id in choices.into_iter().flatten() {
                let choice = group
                    .options
                    .iter()
                    .find(|c| &c.id == id)
                    .context("unknown catalog option")?;
                selected.insert(format!("{}.{}", group.id, id));
                options.push(choice);
            }
        }
        let mut refs: BTreeSet<_> = entry.files.iter().collect();
        for option in options {
            ensure!(
                option.requires.iter().all(|r| selected.contains(r))
                    && option.conflicts_with.iter().all(|r| !selected.contains(r)),
                "incompatible selection for {}",
                option.id
            );
            refs.extend(&option.files);
        }
        let mut files = Vec::new();
        for reference in refs {
            let (alias, source, path, artifact) = lookup(entry, reference)?;
            files.push(File {
                source: alias.into(),
                repo: source.repo.clone(),
                revision: source.revision.clone(),
                path: path.into(),
                artifact: artifact.clone(),
            });
        }
        ensure!(
            files.iter().any(|f| {
                let path = Path::new(&f.source).join(&f.path);
                path.starts_with(&entry.entrypoint)
            }),
            "selection omits the model entrypoint"
        );
        Ok(Self {
            engine: manifest.id.clone(),
            recipe_hash: digest(manifest)?,
            selection,
            entrypoint: entry.entrypoint.clone(),
            files,
        })
    }

    fn selection_hash(&self) -> anyhow::Result<String> {
        digest(&(&self.selection, &self.entrypoint, &self.files))
    }

    fn bundle_dir(&self, data_dir: &Path) -> anyhow::Result<PathBuf> {
        Ok(model_root(data_dir, &self.engine).join(self.selection_hash()?))
    }

    pub fn plan(self, data_dir: &Path) -> anyhow::Result<DownloadPlan> {
        let mut local = 0u64;
        let mut missing = 0u64;
        let mut seen = BTreeSet::new();
        for file in &self.files {
            if !seen.insert(&file.artifact.sha256) {
                continue;
            }
            let path = cache(data_dir, &file.artifact);
            let tally = if path.is_file() && super::file_hash(&path)? == file.artifact.sha256 {
                &mut local
            } else {
                &mut missing
            };
            *tally = tally
                .checked_add(file.artifact.size)
                .context("catalog size overflow")?;
        }
        Ok(DownloadPlan {
            plan_hash: digest(&self)?,
            bundle: self,
            bytes_local: local,
            bytes_to_fetch: missing,
        })
    }
}

fn cache(data_dir: &Path, file: &Artifact) -> PathBuf {
    data_dir
        .join("models/extension-artifacts")
        .join(&file.sha256)
}
fn model_root(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("models/extensions").join(id)
}

pub(super) fn downloaded(data_dir: &Path, package: &Package) -> anyhow::Result<Vec<LocalModel>> {
    let root = model_root(data_dir, &package.request.manifest.id);
    let entries = match std::fs::read_dir(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        result => result?,
    };
    let mut models = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_none_or(|s| s.len() != 64)
        {
            continue;
        }
        let read_bundle = || -> anyhow::Result<Option<LocalModel>> {
            let bytes = std::fs::read(path.join("selection.json"))?;
            let bundle: Bundle = serde_json::from_slice(&bytes)?;
            let key = bundle.selection_hash()?;
            ensure!(path.ends_with(&key), "invalid bundle identity");
            let Ok(current) = Bundle::resolve(package, bundle.selection.clone()) else {
                return Ok(None);
            };
            if current.selection_hash()? != key {
                return Ok(None);
            }
            let root = path.join("files");
            for file in &current.files {
                let metadata = root.join(&file.source).join(&file.path).metadata()?;
                ensure!(
                    metadata.is_file() && metadata.len() == file.artifact.size,
                    "incomplete model file"
                );
            }
            Ok(Some(LocalModel {
                model_ref: format!("{}/{}", bundle.selection.model, key),
                path: root.join(current.entrypoint),
            }))
        };
        match read_bundle() {
            Ok(Some(model)) => models.push(model),
            Ok(None) => {}
            Err(error) => tracing::warn!(?path, %error, "skipping damaged model bundle"),
        }
    }
    Ok(models)
}

// The persistent queue may schedule two selections sharing an artifact simultaneously.
// Only one worker owns its resumable partial and publishes the bundle at a time.
static DOWNLOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn install(
    http: &reqwest::Client,
    data_dir: &Path,
    db: &Database,
    job: &str,
    cancel: &Arc<StopFlag>,
    bundle: &Bundle,
) -> anyhow::Result<()> {
    let _guard = tokio::select! { lock=DOWNLOAD.lock()=>lock,_=cancel.wait_stopped()=>anyhow::bail!("recipe download stopped") };
    let package = super::installed(data_dir, &bundle.engine)?;
    let expected = Bundle::resolve(&package, bundle.selection.clone())?;
    let hash = digest(bundle)?;
    ensure!(
        digest(&expected)? == hash,
        "recipe changed since this download was reviewed"
    );
    let dir = bundle.bundle_dir(data_dir)?;
    let parent = dir.parent().context("missing bundle parent")?;
    tokio::fs::create_dir_all(parent).await?;
    let mut total = 0u64;
    if !dir.exists() {
        let stage = tempfile::tempdir_in(parent)?;
        for file in &bundle.files {
            ensure!(cancel.reason().is_none(), "download stopped");
            let blob = cache(data_dir, &file.artifact);
            crate::download::download_recipe_file(http, data_dir, file, &blob, db, job, cancel)
                .await?;
            let dest = stage
                .path()
                .join("files")
                .join(&file.source)
                .join(&file.path);
            tokio::fs::create_dir_all(dest.parent().context("missing file parent")?).await?;
            tokio::fs::hard_link(&blob, &dest).await?;
            total = total
                .checked_add(file.artifact.size)
                .context("catalog size overflow")?;
        }
        ensure!(cancel.reason().is_none(), "download stopped");
        tokio::fs::write(
            stage.path().join("selection.json"),
            serde_json::to_vec_pretty(bundle)?,
        )
        .await?;
        tokio::fs::rename(stage.path(), &dir).await?;
    } else {
        let saved: Bundle =
            serde_json::from_slice(&tokio::fs::read(dir.join("selection.json")).await?)?;
        ensure!(
            saved.selection_hash()? == bundle.selection_hash()?,
            "stored selection mismatch"
        );
        for file in &bundle.files {
            ensure!(cancel.reason().is_none(), "download stopped");
            let path = dir.join("files").join(&file.source).join(&file.path);
            ensure!(
                crate::download::hash_file(&path).await? == file.artifact.sha256,
                "stored file checksum mismatch: {}",
                file.path
            );
            total = total
                .checked_add(file.artifact.size)
                .context("catalog size overflow")?;
        }
    }
    db.complete_download_job(job, &hash, total).await?;
    Ok(())
}
