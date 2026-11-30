//! Brazier knowledge packs on this machine: the configured registry, installs
//! through the download queue, and packs built locally from the user's files.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail, ensure};
use brazier_knowledge::KnowledgeProvider;
use brazier_knowledge::pack::{self, PackCounts, PackMeta, PackProvider, PackWriter};
use brazier_knowledge::registry::{self, RegistryIndex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::render;
use crate::active_downloads::StopFlag;
use crate::db::Database;
use crate::wikipedia::unix_now;

/// Environment variable naming a registry when none is saved in settings.
pub use brazier_protocol::knowledge_packs::PackFlag;

pub const REGISTRY_ENV: &str = "BRAZIER_KNOWLEDGE_REGISTRY";
const REGISTRY_TTL_SECS: u64 = 12 * 60 * 60;
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMPORT_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_IMPORT_FILES: usize = 50_000;

pub fn packs_root(data_dir: &Path) -> PathBuf {
    data_dir.join("knowledge").join("packs")
}

pub fn imports_root(data_dir: &Path) -> PathBuf {
    data_dir.join("knowledge").join("imports")
}

/// Ids starting `import-` are reserved for collections built on this
/// machine, so an id names exactly one file.
const IMPORT_PREFIX: &str = "import-";

fn root_for(data_dir: &Path, id: &str) -> PathBuf {
    if id.starts_with(IMPORT_PREFIX) {
        imports_root(data_dir)
    } else {
        packs_root(data_dir)
    }
}

/// True when `id` belongs in the other directory than `root`.
fn root_for_is_other(root: &Path, id: &str) -> bool {
    id.starts_with(IMPORT_PREFIX) != root.ends_with("imports")
}

fn not_an_import(id: &str) -> anyhow::Result<()> {
    ensure!(
        !id.starts_with(IMPORT_PREFIX),
        "pack ids starting `{IMPORT_PREFIX}` are reserved for local imports"
    );
    Ok(())
}

fn pack_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}.{}", pack::EXTENSION))
}

/// Write JSON through a temporary file so a crash never leaves half a file.
fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let staging = path.with_extension("json.tmp");
    std::fs::write(&staging, serde_json::to_vec_pretty(value)?)
        .with_context(|| format!("write {}", staging.display()))?;
    std::fs::rename(&staging, path).with_context(|| format!("write {}", path.display()))
}

fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("knowledge").join("registry.json")
}

/// Where packs come from. Brazier ships with neither field set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrySettings {
    /// Address of the registry index.
    #[serde(default)]
    pub url: Option<String>,
    /// Hosts other than the registry's own that pack files may come from.
    #[serde(default)]
    pub download_hosts: Vec<String>,
}

pub fn settings(data_dir: &Path) -> RegistrySettings {
    std::fs::read(settings_path(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_settings(data_dir: &Path, new: &RegistrySettings) -> anyhow::Result<RegistrySettings> {
    let url = match new
        .url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        Some(url) => Some(registry::parse_registry_url(url)?.to_string()),
        None => None,
    };
    let mut download_hosts = Vec::new();
    for host in &new.download_hosts {
        let host = host.trim().to_ascii_lowercase();
        if host.is_empty() {
            continue;
        }
        ensure!(
            host.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')),
            "`{host}` is not a host name"
        );
        if !download_hosts.contains(&host) {
            download_hosts.push(host);
        }
    }
    let saved = RegistrySettings {
        url,
        download_hosts,
    };
    std::fs::create_dir_all(data_dir.join("knowledge")).context("create knowledge directory")?;
    write_json(&settings_path(data_dir), &saved)?;
    let _ = std::fs::remove_file(cache_path(data_dir));
    Ok(saved)
}

/// The registry in effect and whether it comes from settings or the environment.
fn effective_registry(settings: &RegistrySettings) -> Option<(String, &'static str)> {
    if let Some(url) = settings.url.clone() {
        return Some((url, "settings"));
    }
    std::env::var(REGISTRY_ENV)
        .ok()
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty())
        .map(|url| (url, "environment"))
}

/// Registry and pack addresses are checked before the request, so a redirect
/// would carry it somewhere unchecked: none is followed.
static DIRECT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build HTTP client")
});

async fn fetch_index(url: &str) -> anyhow::Result<String> {
    let mut response = DIRECT
        .get(url)
        .timeout(std::time::Duration::from_secs(60))
        .header(
            "user-agent",
            format!("brazier/{}", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .with_context(|| format!("request {url}"))?;
    let status = response.status();
    ensure!(status.is_success(), "{url} returned {status}");
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("read {url}"))?
    {
        ensure!(
            body.len() + chunk.len() <= MAX_INDEX_BYTES,
            "the registry index is larger than {} MB",
            MAX_INDEX_BYTES / (1024 * 1024)
        );
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).context("the registry index is not UTF-8")
}

fn cache_path(data_dir: &Path) -> PathBuf {
    packs_root(data_dir).join("registry-cache.json")
}

#[derive(Serialize, Deserialize)]
struct CachedIndex {
    url: String,
    fetched_at: u64,
    text: String,
}

struct LoadedIndex {
    index: Option<RegistryIndex>,
    fetched_at: Option<u64>,
    error: Option<String>,
}

async fn load_index(data_dir: &Path, url: &str, refresh: bool) -> LoadedIndex {
    let cached: Option<CachedIndex> = std::fs::read(cache_path(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|cached: &CachedIndex| cached.url == url);
    let from_cache = |cached: &CachedIndex, error: Option<String>| LoadedIndex {
        index: RegistryIndex::parse(&cached.text).ok(),
        fetched_at: Some(cached.fetched_at),
        error,
    };
    if let Some(cached) = &cached
        && !refresh
        && unix_now().saturating_sub(cached.fetched_at) < REGISTRY_TTL_SECS
    {
        return from_cache(cached, None);
    }
    let fetched = async {
        registry::parse_registry_url(url)?;
        let text = fetch_index(url).await?;
        let index = RegistryIndex::parse(&text)?;
        Ok::<_, anyhow::Error>((text, index))
    }
    .await;
    match fetched {
        Ok((text, index)) => {
            let now = unix_now();
            let _ = std::fs::create_dir_all(packs_root(data_dir));
            let _ = write_json(
                &cache_path(data_dir),
                &CachedIndex {
                    url: url.to_owned(),
                    fetched_at: now,
                    text,
                },
            );
            LoadedIndex {
                index: Some(index),
                fetched_at: Some(now),
                error: None,
            }
        }
        // A registry that is down must not hide what is already installed.
        Err(error) => match &cached {
            Some(cached) => from_cache(cached, Some(error.to_string())),
            None => LoadedIndex {
                index: None,
                fetched_at: None,
                error: Some(error.to_string()),
            },
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPack {
    pub version: String,
    pub snapshot: String,
    pub bytes: u64,
    pub installed_at: u64,
}

/// One pack as the settings page shows it.
#[derive(Debug, Clone, Serialize)]
pub struct PackView {
    #[serde(flatten)]
    pub meta: PackMeta,
    #[serde(flatten)]
    pub counts: PackCounts,
    /// Size of the download; zero for a pack that is not in the registry.
    pub download_bytes: u64,
    /// Size on disk once installed.
    pub size_bytes: u64,
    pub in_registry: bool,
    pub installed: Option<InstalledPack>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackLibrary {
    /// Whether the knowledge packs feature is on for this host. When it is
    /// not, every other field is empty.
    pub enabled: bool,
    /// The registry in effect, if any.
    pub registry_url: Option<String>,
    /// `settings`, `environment`, or empty when no registry is configured.
    pub registry_source: String,
    pub download_hosts: Vec<String>,
    pub packs: Vec<PackView>,
    /// Packs built on this machine from the user's own files.
    pub imports: Vec<PackView>,
    pub fetched_at: Option<u64>,
    pub registry_error: Option<String>,
}

fn installed_in(root: &Path) -> Vec<(PathBuf, PackMeta, PackCounts, InstalledPack)> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some(pack::EXTENSION) {
            continue;
        }
        let (Ok(meta), Ok(counts)) = (pack::read_meta(&path), pack::read_counts(&path)) else {
            continue;
        };
        // The file name is what tools address; a pack renamed on disk is ignored.
        if path.file_stem().and_then(|stem| stem.to_str()) != Some(meta.id.as_str())
            || root_for_is_other(root, &meta.id)
        {
            continue;
        }
        let file = entry.metadata().ok();
        let installed = InstalledPack {
            version: meta.version.clone(),
            snapshot: meta.snapshot.clone(),
            bytes: file.as_ref().map_or(0, |file| file.len()),
            installed_at: file
                .and_then(|file| file.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_secs()),
        };
        found.push((path, meta, counts, installed));
    }
    found.sort_by(|left, right| left.1.id.cmp(&right.1.id));
    found
}

fn local_view(
    (_, meta, counts, installed): (PathBuf, PackMeta, PackCounts, InstalledPack),
) -> PackView {
    PackView {
        meta,
        counts,
        download_bytes: 0,
        size_bytes: installed.bytes,
        in_registry: false,
        installed: Some(installed),
    }
}

pub async fn library(data_dir: &Path, refresh: bool) -> anyhow::Result<PackLibrary> {
    library_with(data_dir, refresh, &PackFlag::current()).await
}

pub async fn library_with(
    data_dir: &Path,
    refresh: bool,
    flag: &PackFlag,
) -> anyhow::Result<PackLibrary> {
    if !flag.enabled() {
        return Ok(PackLibrary {
            enabled: false,
            registry_url: None,
            registry_source: String::new(),
            download_hosts: Vec::new(),
            packs: Vec::new(),
            imports: Vec::new(),
            fetched_at: None,
            registry_error: None,
        });
    }
    let settings = settings(data_dir);
    let registry = effective_registry(&settings);
    let loaded = match &registry {
        Some((url, _)) => load_index(data_dir, url, refresh).await,
        None => LoadedIndex {
            index: None,
            fetched_at: None,
            error: None,
        },
    };
    let mut installed = installed_in(&packs_root(data_dir));
    let mut packs = Vec::new();
    installed.retain(|(_, meta, _, _)| flag.allows(&meta.id));
    for listed in loaded.index.iter().flat_map(|index| &index.packs) {
        if !flag.allows(&listed.meta.id) {
            continue;
        }
        let position = installed
            .iter()
            .position(|(_, meta, _, _)| meta.id == listed.meta.id);
        packs.push(PackView {
            meta: listed.meta.clone(),
            counts: listed.counts,
            download_bytes: listed.file.bytes,
            size_bytes: listed.file.unpacked_bytes,
            in_registry: true,
            installed: position.map(|position| installed.remove(position).3),
        });
    }
    packs.extend(installed.into_iter().map(local_view));
    Ok(PackLibrary {
        enabled: true,
        registry_url: registry.as_ref().map(|(url, _)| url.clone()),
        registry_source: registry.map_or("", |(_, source)| source).to_owned(),
        download_hosts: settings.download_hosts,
        packs,
        imports: installed_in(&imports_root(data_dir))
            .into_iter()
            .map(local_view)
            .collect(),
        fetched_at: loaded.fetched_at,
        registry_error: loaded.error,
    })
}

/// Work stored on a download-queue row. The address is checked against the
/// configured registry again before any byte is fetched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackRequest {
    pub id: String,
    pub version: String,
    pub title: String,
    pub snapshot: String,
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
    pub compression: String,
    pub unpacked_bytes: u64,
    pub unpacked_sha256: String,
}

impl PackRequest {
    pub fn filename(&self) -> String {
        format!("{}-{}.{}", self.id, self.version, pack::EXTENSION)
    }

    pub fn label(&self) -> String {
        format!("{} · {}", self.title, self.version)
    }
}

fn check_download_url(data_dir: &Path, url: &str) -> anyhow::Result<()> {
    let settings = settings(data_dir);
    let (registry_url, _) =
        effective_registry(&settings).context("no knowledge registry is configured")?;
    let registry_url = registry::parse_registry_url(&registry_url)?;
    let resolved = registry::resolve_file_url(&registry_url, url, &settings.download_hosts)?;
    ensure!(
        resolved.as_str() == url,
        "the pack address does not belong to the configured registry"
    );
    Ok(())
}

pub async fn resolve_install(data_dir: &Path, id: &str) -> anyhow::Result<PackRequest> {
    ensure!(pack::valid_id(id), "`{id}` is not a pack id");
    ensure!(
        PackFlag::current().allows(id),
        "the knowledge pack `{id}` is not enabled on this host"
    );
    let settings = settings(data_dir);
    let (registry_url, _) = effective_registry(&settings).context(
        "No knowledge registry is configured. Set its address in Manage → Knowledge bases.",
    )?;
    let loaded = load_index(data_dir, &registry_url, false).await;
    let index = match (loaded.index, loaded.error) {
        (Some(index), _) => index,
        (None, error) => bail!(
            "the knowledge registry could not be read: {}",
            error.unwrap_or_else(|| "the cached index is damaged".to_owned())
        ),
    };
    let listed = index
        .pack(id)
        .with_context(|| format!("the registry does not list a pack `{id}`"))?;
    let url = registry::resolve_file_url(
        &registry::parse_registry_url(&registry_url)?,
        &listed.file.url,
        &settings.download_hosts,
    )?;
    Ok(PackRequest {
        id: listed.meta.id.clone(),
        version: listed.meta.version.clone(),
        title: listed.meta.title.clone(),
        snapshot: listed.meta.snapshot.clone(),
        url: url.to_string(),
        bytes: listed.file.bytes,
        sha256: listed.file.sha256.clone(),
        compression: listed.file.compression.clone(),
        unpacked_bytes: listed.file.unpacked_bytes,
        unpacked_sha256: listed.file.unpacked_sha256.clone(),
    })
}

pub async fn download(
    data_dir: &Path,
    request: &PackRequest,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<()> {
    ensure!(
        pack::valid_id(&request.id),
        "`{}` is not a pack id",
        request.id
    );
    not_an_import(&request.id)?;
    check_download_url(data_dir, &request.url)?;
    let root = packs_root(data_dir);
    tokio::fs::create_dir_all(&root)
        .await
        .context("create packs directory")?;
    let downloaded = root.join(format!("{}.download", request.id));
    if let Some((db, job_id)) = &job {
        let _ = db.start_download_job(job_id).await;
    }
    crate::download::download_external_file(
        &DIRECT,
        data_dir,
        "knowledge-packs",
        &request.filename(),
        &request.url,
        &downloaded,
        Some(request.bytes),
        Some(&request.sha256),
        job.clone(),
        cancel.clone(),
    )
    .await?;
    if let Some((db, job_id)) = &job {
        let _ = db.update_download_job_message(job_id, "Unpacking").await;
    }
    let unpack_request = request.clone();
    let unpack_root = root.clone();
    let unpack_source = downloaded.clone();
    let unpack_stop = cancel.clone();
    let result = tokio::task::spawn_blocking(move || {
        unpack(&unpack_source, &unpack_root, &unpack_request, &|| {
            unpack_stop.as_ref().is_some_and(|stop| stop.should_stop())
        })
    })
    .await
    .context("unpack task failed")?;
    // Removed even on a pause: a paused job cancelled later has no worker
    // left to clean up, and unpacking is the short part to repeat.
    let _ = tokio::fs::remove_file(&downloaded).await;
    result?;
    if let Some((db, job_id)) = &job {
        db.complete_download_job(job_id, &request.sha256, request.bytes)
            .await?;
    }
    Ok(())
}

/// Decompress a download, check it is the pack the registry promised, and
/// only then put it where providers look.
fn unpack(
    downloaded: &Path,
    root: &Path,
    request: &PackRequest,
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<()> {
    let staging = root.join(format!("{}.unpacking", request.id));
    let outcome = (|| {
        let source = std::fs::File::open(downloaded).context("open downloaded pack")?;
        let mut reader: Box<dyn Read> = match request.compression.as_str() {
            "zstd" => Box::new(zstd::stream::read::Decoder::new(source)?),
            "none" => Box::new(source),
            other => bail!("unsupported pack compression `{other}`"),
        };
        let mut output = std::fs::File::create(&staging).context("create pack file")?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 1 << 20];
        let mut written = 0u64;
        loop {
            let read = reader.read(&mut buffer).context("decompress pack")?;
            if read == 0 {
                break;
            }
            ensure!(!stopped(), "the install was stopped");
            written += read as u64;
            // The registry states the size, so a decompression bomb stops here.
            ensure!(
                written <= request.unpacked_bytes,
                "the pack is larger than the registry says"
            );
            hasher.update(&buffer[..read]);
            output.write_all(&buffer[..read]).context("write pack")?;
        }
        output.sync_all().ok();
        let digest = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        ensure!(
            digest == request.unpacked_sha256,
            "the unpacked pack does not match the registry checksum"
        );
        let meta = pack::read_meta(&staging)?;
        ensure!(
            meta.id == request.id && meta.version == request.version,
            "the file is pack `{}` {} but the registry listed `{}` {}",
            meta.id,
            meta.version,
            request.id,
            request.version
        );
        // Nothing is installed once a pause or cancel has been accepted.
        ensure!(!stopped(), "the install was stopped");
        std::fs::rename(&staging, pack_path(root, &request.id)).context("install pack")
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    outcome
}

/// Install a pack file already on this machine, such as one built with
/// `brazier-pack` (https://github.com/dylancvdean/brazier-knowledge).
pub fn install_local_file(data_dir: &Path, file: &Path) -> anyhow::Result<PackMeta> {
    let meta = pack::read_meta(file)?;
    not_an_import(&meta.id)?;
    let root = packs_root(data_dir);
    std::fs::create_dir_all(&root).context("create packs directory")?;
    let staging = root.join(format!("{}.unpacking", meta.id));
    std::fs::copy(file, &staging).context("copy pack")?;
    std::fs::rename(&staging, pack_path(&root, &meta.id)).context("install pack")?;
    Ok(meta)
}

pub fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    ensure!(pack::valid_id(id), "`{id}` is not a pack id");
    let path = pack_path(&root_for(data_dir, id), id);
    ensure!(path.is_file(), "pack `{id}` is not installed");
    std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))
}

pub fn providers(data_dir: &Path) -> Vec<Box<dyn KnowledgeProvider>> {
    providers_with(data_dir, &PackFlag::current())
}

/// Installed packs the flag offers. Imports are the user's own files, so
/// they are offered whenever the feature is on at all.
pub fn providers_with(data_dir: &Path, flag: &PackFlag) -> Vec<Box<dyn KnowledgeProvider>> {
    let mut providers: Vec<Box<dyn KnowledgeProvider>> = Vec::new();
    if !flag.enabled() {
        return providers;
    }
    for (root, backend) in [
        (packs_root(data_dir), "pack"),
        (imports_root(data_dir), "import"),
    ] {
        for (path, meta, ..) in installed_in(&root) {
            if backend == "pack" && !flag.allows(&meta.id) {
                continue;
            }
            if let Ok(provider) = PackProvider::open(&path, backend) {
                providers.push(Box::new(provider));
            }
        }
    }
    providers
}

/// A folder or file of the user's own documents to make searchable.
#[derive(Debug, Clone, Deserialize)]
pub struct ImportRequest {
    /// What to call the collection, such as `Stanford Encyclopedia of Philosophy`.
    pub name: String,
    /// A directory (read recursively) or a single file on this machine.
    pub path: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub attribution: String,
    #[serde(default)]
    pub homepage: String,
}

/// The id of an imported collection. A name with no ASCII letters or digits
/// (`読書メモ`) still gets a stable id, from a hash of the name.
fn import_id(name: &str) -> String {
    let slug = slug(name);
    if !slug.is_empty() {
        return format!("import-{slug}");
    }
    let digest = Sha256::digest(name.as_bytes());
    let hex: String = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("import-{hex}")
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').chars().take(60).collect()
}

/// `YYYY-MM-DD` for a Unix time, in UTC.
pub(crate) fn date_of(unix: u64) -> String {
    let days = (unix / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(root)
        .with_context(|| format!("read {}", root.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        // Symlinks are skipped so an import stays inside the folder chosen.
        if kind.is_dir() {
            collect_files(&path, out)?;
        } else if kind.is_file() && import_kind(&path).is_some() {
            out.push(path);
            ensure!(
                out.len() <= MAX_IMPORT_FILES,
                "that folder has more than {MAX_IMPORT_FILES} documents"
            );
        }
    }
    Ok(())
}

fn import_kind(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "html" | "htm" | "xhtml" => Some("html"),
        "md" | "markdown" | "txt" | "text" | "rst" => Some("text"),
        _ => None,
    }
}

/// Rewrite `[label](target)` links in a text file so targets relative to
/// that file become document ids, which are relative to the collection.
fn relink(document: &str, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // The character and length of the fence that opened the current block.
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        // Outside a fence, an indented line is code and cannot open one.
        let indented = line.starts_with("    ") || line.starts_with('\t');
        if fence.is_none() && indented {
            out.push_str(line);
            continue;
        }
        let marker = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~'));
        let run = marker.map_or(0, |ch| {
            trimmed.chars().take_while(|next| *next == ch).count()
        });
        match (fence, marker) {
            // Only the same character, at least as long, closes a block.
            (Some((open, length)), Some(ch)) if ch == open && run >= length => {
                fence = None;
                out.push_str(line);
            }
            (None, Some(ch)) if run >= 3 => {
                fence = Some((ch, run));
                out.push_str(line);
            }
            // Code is quoted as written, link examples included.
            (Some(_), _) => out.push_str(line),
            _ => relink_line(document, line, &mut out),
        }
    }
    out
}

/// One line of prose: text between unescaped backticks is inline code.
fn relink_line(document: &str, line: &str, out: &mut String) {
    let mut code = false;
    let mut start = 0;
    let bytes = line.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        let escaped = index > 0 && bytes[index - 1] == b'\\' && !code;
        if *byte != b'`' || escaped {
            continue;
        }
        if code {
            out.push_str(&line[start..index]);
        } else {
            relink_span(document, &line[start..index], out);
        }
        out.push('`');
        code = !code;
        start = index + 1;
    }
    // An unclosed backtick does not start code.
    relink_span(document, &line[start..], out);
}

fn relink_span(document: &str, text: &str, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find("](") {
        let (before, after) = rest.split_at(at + 2);
        out.push_str(before);
        // `<target with spaces>` or a bare target, optionally followed by a title.
        let (target, tail) = match after.strip_prefix('<') {
            Some(angled) => match angled.find('>') {
                Some(end) => (&angled[..end], &angled[end + 1..]),
                None => {
                    rest = after;
                    continue;
                }
            },
            None => {
                let end = after.find([')', ' ']).unwrap_or(after.len());
                (&after[..end], &after[end..])
            }
        };
        match render::resolve(document, target) {
            Some((resolved, false)) if resolved.contains([' ', ')']) => {
                out.push('<');
                out.push_str(&resolved);
                out.push('>');
            }
            Some((resolved, false)) => out.push_str(&resolved),
            _ => out.push_str(&after[..after.len() - tail.len()]),
        }
        rest = tail;
    }
    out.push_str(rest);
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = start + lower[start..].find('>')? + 1;
    let end = open_end + lower[open_end..].find("</title")?;
    let title = html[open_end..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!title.is_empty()).then_some(title)
}

/// Build a searchable pack from files the user already has. Nothing is
/// fetched: this is how sources Brazier may not redistribute are added.
pub fn import_documents(data_dir: &Path, request: &ImportRequest) -> anyhow::Result<PackView> {
    let name = request.name.trim();
    ensure!(!name.is_empty(), "give the collection a name");
    let id = import_id(name);
    let source = PathBuf::from(request.path.trim());
    ensure!(
        source.is_absolute(),
        "give the full path of the folder or file"
    );
    let mut files = Vec::new();
    let base = if source.is_dir() {
        collect_files(&source, &mut files)?;
        source.clone()
    } else if source.is_file() {
        ensure!(
            import_kind(&source).is_some(),
            "only HTML, Markdown and plain text files can be imported"
        );
        files.push(source.clone());
        source.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        bail!("{} does not exist", source.display());
    };
    ensure!(
        !files.is_empty(),
        "no HTML, Markdown or plain text files were found in {}",
        source.display()
    );
    let root = imports_root(data_dir);
    let meta = PackMeta {
        id: id.clone(),
        version: date_of(unix_now()),
        title: name.to_owned(),
        summary: format!("Imported from {}", source.display()),
        category: if request.category.trim().is_empty() {
            "personal".to_owned()
        } else {
            request.category.trim().to_lowercase()
        },
        snapshot: date_of(unix_now()),
        license: request.license.trim().to_owned(),
        attribution: request.attribution.trim().to_owned(),
        homepage: request.homepage.trim().to_owned(),
        builder: format!("brazier {} import", env!("CARGO_PKG_VERSION")),
        ..PackMeta::default()
    };
    let destination = pack_path(&root, &id);
    // Importing under the same name again replaces that collection. A
    // different name that happens to share its id must not.
    if let Ok(existing) = pack::read_meta(&destination) {
        ensure!(
            existing.title == name,
            "the collection `{}` already uses the id `{id}`; remove it or choose another name",
            existing.title
        );
    }
    let mut writer = PackWriter::create(&destination, &meta)?;
    let mut added = 0usize;
    for file in &files {
        let size = std::fs::metadata(file).map_or(0, |metadata| metadata.len());
        if size == 0 || size > MAX_IMPORT_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        let document = file
            .strip_prefix(&base)
            .unwrap_or(file)
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let stem = file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| document.clone());
        let (title, body) = if import_kind(file) == Some("html") {
            let html = String::from_utf8_lossy(&bytes);
            let rendered = render::render(&bytes, "text/html", &document);
            (html_title(&html).unwrap_or(stem), rendered.text)
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let heading = text
                .lines()
                .find_map(|line| line.strip_prefix("# "))
                .map(|heading| heading.trim().to_owned())
                .filter(|heading| !heading.is_empty());
            (heading.unwrap_or(stem), relink(&document, &text))
        };
        if body.trim().is_empty() {
            continue;
        }
        writer.add_document(&document, &title, "", &body)?;
        added += 1;
    }
    // Checked before `finish`, which is what replaces an earlier import.
    ensure!(added > 0, "none of those files had any text");
    writer.finish()?;
    installed_in(&root)
        .into_iter()
        .find(|(_, meta, _, _)| meta.id == id)
        .map(local_view)
        .context("the import was not written")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::active_downloads::StopReason;
    use brazier_knowledge::pack::{ColumnSpec, TableSpec};
    use serde_json::json;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub(crate) fn sample_meta(id: &str) -> PackMeta {
        PackMeta {
            id: id.to_owned(),
            version: "2026.10".to_owned(),
            title: "World cities".to_owned(),
            category: "geography".to_owned(),
            snapshot: "2026-10-01".to_owned(),
            license: "CC BY 4.0".to_owned(),
            attribution: "GeoNames".to_owned(),
            ..PackMeta::default()
        }
    }

    pub(crate) fn write_sample(path: &Path, id: &str) {
        let mut writer = PackWriter::create(path, &sample_meta(id)).unwrap();
        writer
            .add_document(
                "paris",
                "Paris",
                "",
                "Paris is the capital of [France](france).",
            )
            .unwrap();
        writer
            .create_table(&TableSpec {
                name: "cities".to_owned(),
                description: "Cities with population.".to_owned(),
                columns: vec![
                    ColumnSpec::new("name", "text", "City name"),
                    ColumnSpec::new("population", "integer", "Residents").unit("people"),
                ],
                indexes: vec![],
            })
            .unwrap();
        writer
            .insert_row("cities", &[json!("Paris"), json!(2_102_650)])
            .unwrap();
        writer
            .insert_row("cities", &[json!("Lyon"), json!(522_969)])
            .unwrap();
        writer
            .add_entity("Q90", "Paris", "capital of France", &[])
            .unwrap();
        writer.add_property("P1082", "population").unwrap();
        writer
            .add_claim("Q90", "P1082", "2102650", false, "people", "2023")
            .unwrap();
        writer.finish().unwrap();
    }

    fn sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// A registry served from this machine: the index and one compressed pack.
    async fn fixture_registry(pack: &[u8], claimed_unpacked_sha: Option<String>) -> String {
        let compressed = zstd::encode_all(pack, 3).unwrap();
        let index = json!({
            "spec_version": 1,
            "generated_at": "2026-11-01T00:00:00Z",
            "packs": [{
                "id": "world-cities", "version": "2026.10", "title": "World cities",
                "category": "geography", "snapshot": "2026-10-01", "license": "CC BY 4.0",
                "documents": 1, "tables": 1, "entities": 1,
                "file": {
                    "url": "packs/world-cities-2026.10.bkp.zst",
                    "bytes": compressed.len(), "sha256": sha256(&compressed),
                    "compression": "zstd", "unpacked_bytes": pack.len(),
                    "unpacked_sha256": claimed_unpacked_sha.unwrap_or_else(|| sha256(pack)),
                }
            }]
        });
        let mut files = HashMap::new();
        files.insert("/index.json".to_owned(), index.to_string().into_bytes());
        files.insert("/packs/world-cities-2026.10.bkp.zst".to_owned(), compressed);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let files = files.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 2048];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request);
                    let path = text.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = match files.get(path) {
                        Some(body) => ("200 OK", body.clone()),
                        None => ("404 Not Found", Vec::new()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{address}/index.json")
    }

    fn sample_bytes() -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("world-cities.bkp");
        write_sample(&path, "world-cities");
        std::fs::read(path).unwrap()
    }

    #[tokio::test]
    async fn installs_a_pack_from_a_configured_registry_and_removes_it() {
        PackFlag::set_for_process(PackFlag::All);
        let data = tempfile::tempdir().unwrap();
        let empty = library(data.path(), false).await.unwrap();
        assert!(empty.registry_url.is_none() && empty.packs.is_empty());
        assert!(resolve_install(data.path(), "world-cities").await.is_err());

        let url = fixture_registry(&sample_bytes(), None).await;
        save_settings(
            data.path(),
            &RegistrySettings {
                url: Some(url.clone()),
                download_hosts: vec![],
            },
        )
        .unwrap();
        let listed = library(data.path(), false).await.unwrap();
        assert_eq!(listed.registry_source, "settings");
        assert_eq!(listed.registry_error, None);
        assert_eq!(listed.packs.len(), 1);
        assert!(listed.packs[0].in_registry && listed.packs[0].installed.is_none());

        assert!(resolve_install(data.path(), "missing").await.is_err());
        let request = resolve_install(data.path(), "world-cities").await.unwrap();
        assert!(request.url.ends_with("/packs/world-cities-2026.10.bkp.zst"));
        download(data.path(), &request, None, None).await.unwrap();

        let installed = library(data.path(), false).await.unwrap();
        assert_eq!(
            installed.packs[0].installed.as_ref().unwrap().version,
            "2026.10"
        );
        let found = providers(data.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].info().backend, "pack");

        // With the flag off, or naming another pack, the installed pack is
        // neither listed nor served.
        let other = PackFlag::parse(Some("some-other-pack"));
        assert!(providers_with(data.path(), &PackFlag::Off).is_empty());
        assert!(providers_with(data.path(), &other).is_empty());
        let off = library_with(data.path(), false, &PackFlag::Off)
            .await
            .unwrap();
        assert!(!off.enabled && off.packs.is_empty() && off.registry_url.is_none());
        let narrowed = library_with(data.path(), false, &other).await.unwrap();
        assert!(narrowed.enabled && narrowed.packs.is_empty());
        let named = PackFlag::parse(Some("world-cities"));
        assert_eq!(providers_with(data.path(), &named).len(), 1);
        assert_eq!(
            library_with(data.path(), false, &named)
                .await
                .unwrap()
                .packs
                .len(),
            1
        );
        assert_eq!(
            found[0]
                .query("SELECT count(*) FROM cities", 5)
                .unwrap()
                .rows[0][0],
            json!(2)
        );
        assert_eq!(
            std::fs::read_dir(packs_root(data.path())).unwrap().count(),
            2,
            "only the pack and the cached index remain"
        );

        // A stop accepted while unpacking leaves the installed pack alone.
        let stop = Arc::new(StopFlag::default());
        stop.request(StopReason::Cancel);
        let before = std::fs::read(pack_path(&packs_root(data.path()), "world-cities")).unwrap();
        std::fs::write(pack_path(&packs_root(data.path()), "world-cities"), b"old").unwrap();
        assert!(
            download(data.path(), &request, None, Some(stop))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read(pack_path(&packs_root(data.path()), "world-cities")).unwrap(),
            b"old"
        );
        std::fs::write(pack_path(&packs_root(data.path()), "world-cities"), before).unwrap();

        // A queue row rewritten to point elsewhere is refused before fetching.
        let mut elsewhere = request.clone();
        elsewhere.url = "https://other.example/pack.bkp.zst".to_owned();
        assert!(download(data.path(), &elsewhere, None, None).await.is_err());

        remove(data.path(), "world-cities").unwrap();
        assert!(providers(data.path()).is_empty());
        assert!(remove(data.path(), "world-cities").is_err());
    }

    #[tokio::test]
    async fn a_pack_that_does_not_match_its_checksum_is_not_installed() {
        PackFlag::set_for_process(PackFlag::All);
        let data = tempfile::tempdir().unwrap();
        let url = fixture_registry(&sample_bytes(), Some("0".repeat(64))).await;
        save_settings(
            data.path(),
            &RegistrySettings {
                url: Some(url),
                download_hosts: vec![],
            },
        )
        .unwrap();
        let request = resolve_install(data.path(), "world-cities").await.unwrap();
        let error = download(data.path(), &request, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("checksum"), "{error}");
        assert!(providers(data.path()).is_empty());
    }

    #[tokio::test]
    async fn an_unreachable_registry_keeps_installed_packs_listed() {
        PackFlag::set_for_process(PackFlag::All);
        let data = tempfile::tempdir().unwrap();
        let built = data.path().join("built.bkp");
        write_sample(&built, "local-pack");
        assert_eq!(
            install_local_file(data.path(), &built).unwrap().id,
            "local-pack"
        );
        save_settings(
            data.path(),
            &RegistrySettings {
                url: Some("http://127.0.0.1:9/index.json".to_owned()),
                download_hosts: vec![],
            },
        )
        .unwrap();
        let listed = library(data.path(), true).await.unwrap();
        assert!(listed.registry_error.is_some());
        assert_eq!(listed.packs.len(), 1);
        assert!(!listed.packs[0].in_registry);
        assert!(
            save_settings(
                data.path(),
                &RegistrySettings {
                    url: Some("http://packs.example.org/i.json".to_owned()),
                    download_hosts: vec![]
                }
            )
            .is_err()
        );
    }

    #[test]
    fn imports_a_folder_of_the_users_documents() {
        PackFlag::set_for_process(PackFlag::All);
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join("entries/kant")).unwrap();
        std::fs::write(
            source.path().join("entries/kant/index.html"),
            "<html><head><title>Immanuel Kant</title></head><body><div id=\"content\">\
             <h1>Immanuel Kant</h1><p>Kant wrote the Critique of Pure Reason. See \
             <a href=\"../hume/index.html\">Hume</a>.</p></div></body></html>",
        )
        .unwrap();
        std::fs::create_dir_all(source.path().join("entries/hume")).unwrap();
        std::fs::write(
            source.path().join("entries/hume/index.html"),
            "<html><head><title>David Hume</title></head><body><p>Hume was an empiricist.</p></body></html>",
        )
        .unwrap();
        std::fs::write(
            source.path().join("notes.md"),
            "# Reading notes\n\nCompare Kant and Hume on causation.\n",
        )
        .unwrap();
        std::fs::write(source.path().join("photo.jpg"), b"\xff\xd8").unwrap();
        std::fs::create_dir_all(source.path().join("notes/ethics")).unwrap();
        std::fs::write(
            source.path().join("notes/ethics/duty.md"),
            "# Duty\n\nSee [virtue](../virtue.md), [the web](https://example.org/a) and [here](#top).\n\
             Also [my notes](<../my notes.md>) and `[code](../virtue.md)`.\n\
             ```\n[example](../virtue.md)\n```\n\
             A tick \\` then [after](../virtue.md).\n\
             ~~~\n```\n[inner](../virtue.md)\n~~~\n[last](../virtue.md)\n",
        )
        .unwrap();
        std::fs::write(
            source.path().join("notes/virtue.md"),
            "# Virtue\n\nHabit.\n",
        )
        .unwrap();
        std::fs::write(source.path().join("notes/my notes.md"), "Scratch.\n").unwrap();

        let view = import_documents(
            data.path(),
            &ImportRequest {
                name: "Philosophy notes".to_owned(),
                path: source.path().display().to_string(),
                category: String::new(),
                license: "Personal copy, not for redistribution".to_owned(),
                attribution: String::new(),
                homepage: String::new(),
            },
        )
        .unwrap();
        assert_eq!(view.meta.id, "import-philosophy-notes");
        assert_eq!(view.counts.documents, 6);
        let found = providers(data.path());
        assert_eq!(found[0].info().backend, "import");
        let hits = found[0].search("empiricist", 5).unwrap();
        assert_eq!(hits[0].title, "David Hume");
        let kant = found[0].read("entries/kant/index.html").unwrap().unwrap();
        assert!(
            kant.text.contains("[Hume](entries/hume/index.html)"),
            "{}",
            kant.text
        );
        assert!(found[0].read(&kant.links[0].target).unwrap().is_some());
        let duty = found[0].read("notes/ethics/duty.md").unwrap().unwrap();
        assert!(
            duty.text.contains(
                "[virtue](notes/virtue.md), [the web](https://example.org/a) and [here](#top)"
            ),
            "{}",
            duty.text
        );
        assert!(found[0].read("notes/virtue.md").unwrap().is_some());
        assert!(
            duty.text.contains(
                "A tick \\` then [after](notes/virtue.md).\n~~~\n```\n[inner](../virtue.md)\n~~~\n[last](notes/virtue.md)"
            ),
            "{}",
            duty.text
        );
        assert!(
            duty.text.contains(
                "[my notes](<notes/my notes.md>) and `[code](../virtue.md)`.\n```\n[example](../virtue.md)\n```"
            ),
            "{}",
            duty.text
        );
        let spaced = duty
            .links
            .iter()
            .find(|link| link.label == "my notes")
            .unwrap();
        assert!(found[0].read(&spaced.target).unwrap().is_some());
        assert_eq!(
            found[0].read("Reading notes").unwrap().unwrap().document,
            "notes.md"
        );

        let missing = ImportRequest {
            name: "x".to_owned(),
            path: "/nonexistent/brazier".to_owned(),
            category: String::new(),
            license: String::new(),
            attribution: String::new(),
            homepage: String::new(),
        };
        assert!(import_documents(data.path(), &missing).is_err());

        let request = |name: &str, path: &Path| ImportRequest {
            name: name.to_owned(),
            path: path.display().to_string(),
            category: String::new(),
            license: String::new(),
            attribution: String::new(),
            homepage: String::new(),
        };
        // A name that maps to the same id belongs to another collection.
        let clash = import_documents(data.path(), &request("Philosophy-notes", source.path()));
        assert!(
            clash
                .unwrap_err()
                .to_string()
                .contains("already uses the id")
        );
        // Re-importing a folder with no text keeps the earlier import.
        let empty = tempfile::tempdir().unwrap();
        std::fs::write(empty.path().join("blank.md"), "  \n").unwrap();
        assert!(import_documents(data.path(), &request("Philosophy notes", empty.path())).is_err());
        assert_eq!(
            providers(data.path())[0]
                .search("empiricist", 5)
                .unwrap()
                .len(),
            1
        );
        // A name without ASCII letters still gets an id.
        let japanese = import_documents(data.path(), &request("読書メモ", source.path())).unwrap();
        assert!(japanese.meta.id.starts_with("import-") && japanese.meta.id.len() == 23);
        remove(data.path(), &japanese.meta.id).unwrap();
        remove(data.path(), "import-philosophy-notes").unwrap();
    }

    #[test]
    fn dates_are_civil_utc() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(1_709_164_800), "2024-02-29");
        assert_eq!(date_of(1_798_761_599), "2026-12-31");
    }
}
