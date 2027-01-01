//! Pirate Face's published magnet index and a persistent, embedded torrent client.
//! Index format follows pirateface_cli's index/shards.py: dated additions, then
//! removals for that date. An update is published only after every shard verifies.
use crate::{models_store, persistence};
use anyhow::{Context, ensure};
use librqbit::{AddTorrent, AddTorrentOptions, Api, Session, SessionOptions, api::TorrentIdOrHash};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const SITE: &str = "https://pirateface.co";
const INDEX: &str = "pirateface/magnet-index";
const MAX_METADATA: usize = 32 * 1024 * 1024;
/// Pirate Face publishes a new index about once a week.
const INDEX_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const INDEX_RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// A live torrent that gains nothing for this long has nobody useful to talk to.
const STALL_AFTER: Duration = Duration::from_secs(90);
/// How long to ask peers for a torrent file Pirate Face has not stored.
const PEER_METADATA_TIMEOUT: Duration = Duration::from_secs(10);
pub mod ranking;
pub mod versions;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub repo: String,
    pub revision: String,
    pub infohash: String,
    pub magnet: String,
    pub build: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Catalogue {
    pub build: Option<String>,
    pub updated_at: Option<u64>,
    pub models: Vec<Entry>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    /// None means neither UI has asked yet. Applies to models and the index.
    #[serde(default)]
    pub seeding_enabled: Option<bool>,
    /// Zero means unlimited, matching the UI. Limits apply to the whole session.
    pub download_kib: u32,
    pub upload_kib: u32,
    /// Stop a completed torrent at this upload/download ratio; zero seeds indefinitely.
    pub seed_ratio: f64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            seeding_enabled: None,
            download_kib: 0,
            upload_kib: 1024,
            seed_ratio: 1.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Listing {
    #[serde(rename = "repoId")]
    pub repo: String,
    pub revision: String,
    pub infohash: String,
    pub magnet: String,
    pub torrent: Option<String>,
    #[serde(default)]
    pub files: Vec<ManifestFile>,
    #[serde(default)]
    pub quants: Vec<Value>,
    pub seeders: Option<u64>,
    pub leechers: Option<u64>,
    pub hf: Option<bool>,
    /// Pirate Face's id for this torrent among the repository's `quants`.
    #[serde(default)]
    pub quant: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    listing: Listing,
    /// Selected paths are relative to the repository (torrent's root stripped).
    files: Vec<String>,
    engine: String,
    paused: bool,
    /// Automatic completion pause, distinct from a user's explicit Pause.
    #[serde(default)]
    seed_paused: bool,
    installed: bool,
    error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    settings: Settings,
    jobs: BTreeMap<String, Job>,
}

#[derive(Default)]
struct IndexState {
    /// A listing lookup or torrent start is in flight.
    starting: bool,
    error: Option<String>,
    checked_at: Option<u64>,
    /// Newest build Pirate Face advertises, whether or not it is downloaded.
    latest: Option<String>,
    next_check: Option<Instant>,
}

pub struct Client {
    root: PathBuf,
    reserve_bytes: u64,
    http: reqwest::Client,
    pub api: Api,
    saved: Mutex<Saved>,
    mutation: Mutex<()>,
    pub catalogue: Mutex<Catalogue>,
    index: Mutex<IndexState>,
    fallbacks: Mutex<HashMap<String, Arc<crate::active_downloads::StopFlag>>>,
    /// Bytes on disk and wanted while HTTP replaces the swarm for a torrent.
    fallback_progress: std::sync::Mutex<HashMap<String, (u64, u64)>>,
    /// Torrents already switched to HTTP automatically, so a failure is not retried in a loop.
    fallback_tried: Mutex<HashSet<String>>,
    /// Last byte count per unfinished torrent, and when it last changed.
    progress: Mutex<HashMap<String, (u64, Instant)>>,
}

type Clients = Mutex<HashMap<PathBuf, Arc<Client>>>;
static CLIENTS: OnceLock<Clients> = OnceLock::new();

/// librqbit binds its DHT and listener to `[::]` unless told otherwise, which
/// fails on a host with IPv6 turned off.
fn ipv6_available() -> bool {
    std::net::UdpSocket::bind((std::net::Ipv6Addr::UNSPECIFIED, 0)).is_ok()
}

fn session_options(settings: &Settings, ipv6: bool) -> SessionOptions {
    let mut options = SessionOptions {
        persistence: None,
        peer_limit: Some(80),
        ratelimits: limits(settings),
        ipv4_only: !ipv6,
        ..Default::default()
    };
    // No router/firewall changes. Keep every session file inside Brazier's data directory.
    if let Some(dht) = options.dht.as_mut() {
        dht.persistence = None;
    }
    if let Some(listen) = options.listen.as_mut() {
        listen.enable_upnp_port_forwarding = false;
    }
    options
}
pub async fn client(data_dir: &Path) -> anyhow::Result<Arc<Client>> {
    let mut clients = CLIENTS.get_or_init(Mutex::default).lock().await;
    if let Some(client) = clients.get(data_dir) {
        return Ok(client.clone());
    }
    let root = data_dir.join("pirateface");
    tokio::fs::create_dir_all(&root).await?;
    let saved: Saved = read_json(&root.join("state.json")).await?;
    let catalogue = read_json(&root.join("catalogue.json")).await?;
    let options = session_options(&saved.settings, ipv6_available());
    let session = Session::new_with_opts(root.join("data"), options).await?;
    let client = Arc::new(Client {
        root,
        reserve_bytes: 20 * 1024 * 1024 * 1024,
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()?,
        api: Api::new(session, None),
        saved: Mutex::new(saved),
        mutation: Mutex::new(()),
        catalogue: Mutex::new(catalogue),
        index: Mutex::new(IndexState {
            // Let restored torrents settle before asking for a newer index.
            next_check: Some(Instant::now() + Duration::from_secs(20)),
            ..Default::default()
        }),
        fallbacks: Mutex::default(),
        fallback_progress: Default::default(),
        fallback_tried: Mutex::default(),
        progress: Mutex::default(),
    });
    clients.insert(data_dir.to_owned(), client.clone());
    let worker = client.clone();
    tokio::spawn(async move {
        let jobs = worker.saved.lock().await.jobs.clone();
        for (hash, mut job) in jobs {
            let _guard = worker.mutation.lock().await;
            if !worker.saved.lock().await.jobs.contains_key(&hash) {
                continue;
            }
            if let Err(error) = worker.restore(&hash, &job).await {
                job.error = Some(format!("Restore failed: {error:#}"));
                worker.saved.lock().await.jobs.insert(hash, job);
            }
        }
        loop {
            if worker.api.session().cancellation_token().is_cancelled() {
                break;
            }
            if let Err(error) = worker.tick().await {
                tracing::warn!(%error, "Pirate Face maintenance");
            }
            worker.check_index_when_due().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    Ok(client)
}

pub async fn restore_if_configured(data_dir: &Path) -> anyhow::Result<()> {
    if data_dir.join("pirateface/state.json").is_file() {
        client(data_dir).await?;
    }
    Ok(())
}

pub async fn stop(data_dir: &Path) {
    let client = CLIENTS
        .get_or_init(Mutex::default)
        .lock()
        .await
        .remove(data_dir);
    if let Some(client) = client {
        for flag in client.fallbacks.lock().await.values() {
            flag.request(crate::active_downloads::StopReason::Pause);
        }
        client.api.session().stop().await;
    }
}

async fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> anyhow::Result<T> {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            Ok(serde_json::from_slice(&bytes)
                .with_context(|| format!("read {}", path.display()))?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

fn limits(settings: &Settings) -> librqbit::limits::LimitsConfig {
    librqbit::limits::LimitsConfig {
        download_bps: std::num::NonZeroU32::new(settings.download_kib.saturating_mul(1024)),
        upload_bps: std::num::NonZeroU32::new(settings.upload_kib.saturating_mul(1024)),
    }
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_path(path: &str) -> anyhow::Result<()> {
    models_store::validate_relative_path(path)?;
    ensure!(
        !path.contains(':') && !path.chars().any(char::is_control),
        "unsafe file path"
    );
    Ok(())
}

/// A torrent file's path with `/` on every system. The library's own `name`
/// uses the system separator, which on Windows is refused as unsafe.
fn file_name(file: &librqbit::api::TorrentDetailsResponseFile) -> String {
    file.components.join("/")
}

fn id(hash: &str) -> anyhow::Result<TorrentIdOrHash> {
    ensure!(is_hex(hash, 40), "invalid torrent hash");
    TorrentIdOrHash::parse(hash)
}

/// Only retain validated web seeds and Pirate Face's trackers from an index entry.
pub fn parse_magnet(line: &str, build: &str) -> Option<Entry> {
    let url = reqwest::Url::parse(line).ok()?;
    if url.scheme() != "magnet" {
        return None;
    }
    let pairs = url.query_pairs().collect::<Vec<_>>();
    let hash = pairs.iter().find_map(|(key, value)| {
        (key == "xt")
            .then(|| value.strip_prefix("urn:btih:"))
            .flatten()
            .filter(|s| is_hex(s, 40))
            .map(str::to_ascii_lowercase)
    })?;
    let seeds = pairs.iter().filter(|(k, _)| k == "ws").collect::<Vec<_>>();
    if seeds.len() != 1 {
        return None;
    }
    let seed = reqwest::Url::parse(&seeds[0].1).ok()?;
    if seed.scheme() != "https"
        || seed.host_str() != Some("pirateface.co")
        || seed.port().is_some()
        || !seed.username().is_empty()
        || seed.password().is_some()
    {
        return None;
    }
    let parts = seed.path().trim_matches('/').split('/').collect::<Vec<_>>();
    if parts.len() != 5 || parts[0..2] != ["api", "ws"] || !is_hex(parts[4], 40) {
        return None;
    }
    let repo = format!("{}/{}", parts[2], parts[3]);
    models_store::validate_repo_id(&repo).ok()?;
    let mut magnet = reqwest::Url::parse("magnet:?").ok()?;
    magnet
        .query_pairs_mut()
        .append_pair("xt", &format!("urn:btih:{hash}"))
        .append_pair("ws", seed.as_str())
        .append_pair("tr", "udp://tracker.pirateface.co:6969/announce")
        .append_pair("tr", "http://tracker.pirateface.co:6969/announce");
    Some(Entry {
        repo,
        revision: parts[4].to_owned(),
        infohash: hash,
        magnet: magnet.into(),
        build: build.to_owned(),
    })
}

fn shard_name(path: &str) -> Option<(&str, bool)> {
    let name = path.strip_prefix("shards/")?.strip_suffix(".txt")?;
    let (date, removed) = name
        .strip_prefix("removed-")
        .map(|date| (date, true))
        .unwrap_or((name, false));
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return None;
    }
    Some((date, removed))
}

pub fn parse_shards(shards: &BTreeMap<String, String>) -> anyhow::Result<Catalogue> {
    let mut dates = BTreeSet::new();
    for path in shards.keys() {
        if let Some((date, _)) = shard_name(path) {
            dates.insert(date);
        }
    }
    ensure!(!dates.is_empty(), "index contains no dated shards");
    let mut entries = BTreeMap::new();
    for date in &dates {
        if let Some(text) = shards.get(&format!("shards/{date}.txt")) {
            for line in text.lines() {
                if let Some(entry) = parse_magnet(line.trim(), date) {
                    entries.insert(entry.repo.clone(), entry);
                }
            }
        }
        if let Some(text) = shards.get(&format!("shards/removed-{date}.txt")) {
            let hashes = text
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            ensure!(
                hashes.iter().all(|s| is_hex(s, 40)),
                "invalid removal shard for {date}"
            );
            entries.retain(|_, entry| {
                !hashes
                    .iter()
                    .any(|hash| hash.eq_ignore_ascii_case(&entry.infohash))
            });
        }
    }
    Ok(Catalogue {
        build: dates.last().map(|s| (*s).to_owned()),
        updated_at: Some(now()),
        models: entries.into_values().collect(),
    })
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Client {
    async fn persist(&self, saved: &Saved) -> anyhow::Result<()> {
        persistence::write_json(&self.root.join("state.json"), saved, "Pirate Face state").await
    }

    pub async fn settings(&self) -> Settings {
        self.saved.lock().await.settings.clone()
    }

    pub async fn key_configured(&self) -> bool {
        self.root.join("key").is_file()
    }

    pub async fn save_key(&self, key: &str) -> anyhow::Result<()> {
        if key.is_empty() {
            match tokio::fs::remove_file(self.root.join("key")).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(
            key.starts_with("pfct_")
                && key.len() <= 512
                && key.bytes().all(|b| b.is_ascii_graphic()),
            "invalid Pirate Face community key"
        );
        persistence::write(&self.root.join("key"), key.as_bytes(), "Pirate Face key").await
    }

    async fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match tokio::fs::read_to_string(self.root.join("key")).await {
            Ok(key) if !key.trim().is_empty() => request.bearer_auth(key.trim()),
            _ => request,
        }
    }

    pub async fn save_settings(&self, mut settings: Settings) -> anyhow::Result<()> {
        ensure!(
            settings.download_kib <= 4_000_000 && settings.upload_kib <= 4_000_000,
            "bandwidth limit is too large"
        );
        ensure!(
            settings.seed_ratio.is_finite() && (0.0..=1000.0).contains(&settings.seed_ratio),
            "invalid seeding ratio"
        );
        let _guard = self.mutation.lock().await;
        let mut saved = self.saved.lock().await;
        settings.seeding_enabled = settings.seeding_enabled.or(saved.settings.seeding_enabled);
        let limits = limits(&settings);
        saved.settings = settings;
        self.persist(&saved).await?;
        self.api
            .session()
            .ratelimits
            .set_download_bps(limits.download_bps);
        self.api
            .session()
            .ratelimits
            .set_upload_bps(limits.upload_bps);
        drop(saved);
        self.apply_seeding_policy().await?;
        Ok(())
    }

    async fn require_seeding_choice(&self) -> anyhow::Result<()> {
        ensure!(
            self.saved.lock().await.settings.seeding_enabled.is_some(),
            "Choose whether to seed completed Pirate Face downloads before starting a transfer."
        );
        Ok(())
    }

    /// Caller holds mutation. Never resume a manually paused or ratio-limited job.
    async fn apply_seeding_policy(&self) -> anyhow::Result<()> {
        let mut saved = self.saved.lock().await;
        let enabled = saved.settings.seeding_enabled == Some(true);
        let chosen = saved.settings.seeding_enabled.is_some();
        let ratio = saved.settings.seed_ratio;
        let mut changed = false;
        for (hash, job) in &mut saved.jobs {
            let Ok(stats) = self.api.api_stats_v1(id(hash)?) else {
                continue;
            };
            let ratio_met = ratio > 0.0
                && stats.total_bytes > 0
                && stats.uploaded_bytes as f64 / stats.total_bytes as f64 >= ratio;
            if (!chosen || (!enabled && stats.finished)) && !job.paused && !job.seed_paused {
                self.api.api_torrent_action_pause(id(hash)?).await?;
                job.seed_paused = true;
                changed = true;
            } else if chosen
                && (enabled || !stats.finished)
                && job.seed_paused
                && !job.paused
                && !ratio_met
            {
                self.api.api_torrent_action_start(id(hash)?).await?;
                job.seed_paused = false;
                changed = true;
            }
        }
        if changed {
            self.persist(&saved).await?;
        }
        Ok(())
    }

    async fn bounded(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        use futures::StreamExt;
        let response = self
            .authorize(self.http.get(url))
            .await
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.content_length().unwrap_or(0) <= MAX_METADATA as u64,
            "metadata is too large"
        );
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            ensure!(
                bytes.len() + chunk.len() <= MAX_METADATA,
                "metadata is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub async fn lookup(&self, repo: &str, quant: Option<&str>) -> anyhow::Result<Listing> {
        models_store::validate_repo_id(repo)?;
        let mut url = reqwest::Url::parse(&format!("{SITE}/api/torrents"))?;
        url.query_pairs_mut().append_pair("repo", repo);
        if let Some(quant) = quant {
            url.query_pairs_mut().append_pair("quant", quant);
        }
        let response = self.authorize(self.http.get(url)).await.send().await?;
        ensure!(
            !matches!(response.status().as_u16(), 401 | 403),
            "Accept this model's license terms on https://pirateface.co/{repo} and save your Pirate Face community key. Its magnet is withheld until accepted."
        );
        let listing: Listing = response.error_for_status()?.json().await.context(
            "read Pirate Face listing (model may have no torrent or require license acceptance)",
        )?;
        ensure!(
            listing.repo == repo && is_hex(&listing.infohash, 40) && is_hex(&listing.revision, 40),
            "invalid Pirate Face listing"
        );
        for file in &listing.files {
            safe_path(&file.path)?;
            ensure!(is_hex(&file.sha256, 64), "invalid file checksum");
        }
        ensure!(
            listing.magnet.starts_with("magnet:"),
            "model has no published magnet; review its license on Pirate Face"
        );
        Ok(listing)
    }

    async fn metadata(&self, listing: &Listing) -> anyhow::Result<Vec<u8>> {
        let path = self
            .root
            .join("metadata")
            .join(format!("{}.torrent", listing.infohash));
        if let Ok(bytes) = tokio::fs::read(&path).await {
            return Ok(bytes);
        }
        let bytes = match listing.torrent.as_deref() {
            Some(route) => {
                ensure!(
                    route == format!("/api/torrents/{}.torrent", listing.infohash),
                    "untrusted torrent metadata URL"
                );
                self.bounded(&format!("{SITE}{route}")).await?
            }
            // Pirate Face does not hold every torrent file; anyone sharing the
            // model does. The hash below proves it is the right one.
            None => self.metadata_from_peers(listing).await?,
        };
        let parsed = librqbit::torrent_from_bytes(&bytes)?;
        ensure!(
            parsed.info_hash.as_string() == listing.infohash,
            "torrent hash differs from listing"
        );
        persistence::write(&path, &bytes, "torrent metadata").await?;
        Ok(bytes)
    }

    async fn metadata_from_peers(&self, listing: &Listing) -> anyhow::Result<Vec<u8>> {
        const NOBODY: &str = "Nobody is sharing this model right now.";
        let added = self.api.session().add_torrent(
            AddTorrent::from_url(&listing.magnet),
            Some(AddTorrentOptions {
                list_only: true,
                ..Default::default()
            }),
        );
        let response = tokio::time::timeout(PEER_METADATA_TIMEOUT, added)
            .await
            .context(NOBODY)?
            .context(NOBODY)?;
        let librqbit::AddTorrentResponse::ListOnly(found) = response else {
            anyhow::bail!("this model is already being downloaded");
        };
        ensure!(
            found.torrent_bytes.len() <= MAX_METADATA,
            "torrent metadata is too large"
        );
        Ok(found.torrent_bytes.to_vec())
    }

    /// Listing metadata only: does not download payload or expose incomplete models.
    pub async fn preview(&self, listing: &Listing) -> anyhow::Result<Value> {
        let bytes = self.metadata(listing).await?;
        let response = self
            .api
            .api_add_torrent(
                AddTorrent::from_bytes(bytes),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?;
        let mut files = Vec::new();
        for (index, file) in response
            .details
            .files
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let path = repo_path(&file_name(&file), listing);
            safe_path(&file_name(&file))?;
            if file.attributes.padding {
                continue;
            }
            ensure!(!file.attributes.symlink, "torrent symlinks are unsupported");
            files.push(json!({ "index": index, "path": path, "size": file.length }));
        }
        Ok(json!({ "listing": listing, "files": files }))
    }

    pub async fn add(
        self: &Arc<Self>,
        listing: Listing,
        files: Vec<String>,
        engine: String,
        seed_local: bool,
    ) -> anyhow::Result<String> {
        let _guard = self.mutation.lock().await;
        self.require_seeding_choice().await?;
        ensure!(
            !seed_local || self.saved.lock().await.settings.seeding_enabled == Some(true),
            "Enable seeding before adding existing HF files."
        );
        ensure!(
            matches!(
                engine.as_str(),
                "files" | "llama.cpp" | "mlx-lm" | "mlx-vlm"
            ),
            "unsupported install engine"
        );
        ensure!(!files.is_empty(), "select at least one file");
        let hash = listing.infohash.clone();
        ensure!(
            !self.saved.lock().await.jobs.contains_key(&hash),
            "torrent is already in the client"
        );
        let job = Job {
            listing,
            files,
            engine,
            paused: false,
            seed_paused: false,
            installed: false,
            error: None,
        };
        if seed_local {
            self.reuse_hf_files(&hash, &job).await?;
        }
        self.restore(&hash, &job).await?;
        let mut saved = self.saved.lock().await;
        saved.jobs.insert(hash.clone(), job);
        self.persist(&saved).await?;
        Ok(hash)
    }

    async fn reuse_hf_files(&self, hash: &str, job: &Job) -> anyhow::Result<()> {
        let bytes = self.metadata(&job.listing).await?;
        let preview = self
            .api
            .api_add_torrent(
                AddTorrent::from_bytes(bytes),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?;
        let data_dir = self.root.parent().context("missing data directory")?;
        let mut roots = vec![
            models_store::gguf_root(data_dir).join(&job.listing.repo),
            models_store::mlx_root(data_dir).join(&job.listing.repo),
        ];
        let hub = std::env::var_os("HF_HUB_CACHE")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HF_HOME").map(|p| PathBuf::from(p).join("hub")))
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|p| PathBuf::from(p).join(".cache/huggingface/hub"))
            });
        if let Some(hub) = hub {
            let snapshots = hub
                .join(format!("models--{}", job.listing.repo.replace('/', "--")))
                .join("snapshots");
            roots.push(snapshots.join(&job.listing.revision));
            if let Ok(mut entries) = tokio::fs::read_dir(snapshots).await {
                while let Some(entry) = entries.next_entry().await? {
                    if entry.file_type().await?.is_dir() {
                        roots.push(entry.path());
                    }
                }
            }
        }
        let mut copies = Vec::new();
        for file in preview.details.files.unwrap_or_default() {
            let path = repo_path(&file_name(&file), &job.listing);
            if !job.files.contains(&path) {
                continue;
            }
            safe_path(&file_name(&file))?;
            safe_path(&path)?;
            let expected = job
                .listing
                .files
                .iter()
                .find(|f| f.path == path)
                .context("cannot seed local files without a published SHA-256")?;
            let mut source = None;
            for root in &roots {
                let candidate = root.join(&path);
                if tokio::fs::metadata(&candidate)
                    .await
                    .is_ok_and(|m| m.is_file() && m.len() == file.length)
                    && digest_file(candidate.clone())
                        .await?
                        .eq_ignore_ascii_case(&expected.sha256)
                {
                    source = Some(candidate);
                    break;
                }
            }
            let source = source.with_context(|| format!("No matching local HF file for {path}. Download it first or deselect it; seeding existing files never downloads missing data."))?;
            copies.push((
                source,
                self.root.join("data").join(hash).join(file_name(&file)),
                file.length,
            ));
        }
        ensure!(
            copies.len() == job.files.len(),
            "selected file is missing from torrent"
        );
        let required = copies.iter().map(|(_, _, size)| size).sum::<u64>();
        ensure!(
            fs2::available_space(&self.root)? >= required.saturating_add(self.reserve_bytes),
            "not enough disk space for seed copies and 20 GiB reserve"
        );
        for (source, target, _) in copies {
            tokio::fs::create_dir_all(target.parent().context("seed file has no parent")?).await?;
            // Independent seed copies protect the original HF files from torrent writes.
            tokio::fs::copy(source, target).await?;
        }
        Ok(())
    }

    async fn restore(self: &Arc<Self>, hash: &str, job: &Job) -> anyhow::Result<()> {
        let bytes = self.metadata(&job.listing).await?;
        let preview = self
            .api
            .api_add_torrent(
                AddTorrent::from_bytes(bytes.clone()),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?;
        let files = preview.details.files.context("torrent contains no files")?;
        let mut selected = Vec::new();
        let mut size = 0u64;
        for (index, file) in files.iter().enumerate() {
            safe_path(&file_name(file))?;
            ensure!(!file.attributes.symlink, "torrent symlinks are unsupported");
            let path = repo_path(&file_name(file), &job.listing);
            if job.files.contains(&path) {
                selected.push(index);
                size = size.saturating_add(file.length);
            }
        }
        ensure!(
            !selected.is_empty() && selected.len() == job.files.len(),
            "selected file is missing from torrent"
        );
        let output = self.root.join("data").join(hash);
        tokio::fs::create_dir_all(&output).await?;
        // Existing partial files count toward the space already reserved by this job.
        let allocated = files
            .iter()
            .filter_map(|file| std::fs::metadata(output.join(file_name(file))).ok())
            .map(|m| m.len())
            .sum::<u64>();
        let available = fs2::available_space(&output)?;
        let install_space = if matches!(job.engine.as_str(), "files" | "index") {
            0
        } else {
            size
        };
        // The index is tens of megabytes; it does not need a model-sized reserve.
        let reserve = if job.engine == "index" {
            self.reserve_bytes.min(1024 * 1024 * 1024)
        } else {
            self.reserve_bytes
        };
        let needed = size
            .saturating_sub(allocated)
            .saturating_add(install_space)
            .saturating_add(reserve);
        ensure!(
            available >= needed,
            "Not enough free disk space: this needs {:.0} GB free, including the installed copy and a {:.0} GB reserve, and {:.0} GB is free.",
            needed as f64 / 1e9,
            reserve as f64 / 1e9,
            available as f64 / 1e9,
        );
        let seeding = self.saved.lock().await.settings.seeding_enabled;
        self.api
            .api_add_torrent(
                AddTorrent::from_bytes(bytes),
                Some(AddTorrentOptions {
                    only_files: Some(selected),
                    paused: job.paused
                        || job.seed_paused
                        || seeding.is_none()
                        || (job.installed && seeding != Some(true)),
                    overwrite: true,
                    output_folder: Some(output.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await?;
        // Stop at completion rather than waiting for the periodic install/ratio
        // maintenance pass. Installation still verifies the finished files.
        if let Some(handle) = self.api.session().get(id(hash)?) {
            let client = self.clone();
            tokio::spawn(async move {
                let token = client.api.session().cancellation_token();
                let completed = tokio::select! {
                    _ = token.cancelled() => false,
                    result = handle.wait_until_completed() => result.is_ok(),
                };
                if completed {
                    let _guard = client.mutation.lock().await;
                    if let Err(error) = client.apply_seeding_policy().await {
                        tracing::warn!(%error, "apply Pirate Face seeding choice at completion");
                    }
                }
            });
        }
        Ok(())
    }

    /// Look for a newer index now. Finding none is success, not an error.
    pub async fn update_index(self: &Arc<Self>) -> anyhow::Result<()> {
        self.require_seeding_choice().await?;
        self.check_index(true).await;
        Ok(())
    }

    /// Keep a list the user already downloaded current. Never fetches a first
    /// list, or joins a swarm, before the user has asked for it.
    async fn check_index_when_due(self: &Arc<Self>) {
        if self.saved.lock().await.settings.seeding_enabled.is_none()
            || self.catalogue.lock().await.build.is_none()
            || self
                .index
                .lock()
                .await
                .next_check
                .is_some_and(|at| at > Instant::now())
        {
            return;
        }
        self.check_index(false).await;
    }

    async fn check_index(self: &Arc<Self>, manual: bool) {
        {
            let mut index = self.index.lock().await;
            index.next_check = Some(Instant::now() + INDEX_CHECK_INTERVAL);
            if index.starting {
                return;
            }
            index.starting = true;
            if manual {
                index.error = None;
            }
        }
        let client = self.clone();
        tokio::spawn(async move {
            let result = match client.lookup(INDEX, None).await {
                Ok(listing) => client.adopt_index(listing, manual).await,
                Err(error) => Err(error),
            };
            let mut index = client.index.lock().await;
            index.starting = false;
            match result {
                Ok(()) => {
                    index.checked_at = Some(now());
                    index.error = None;
                }
                Err(error) if manual => index.error = Some(format!("{error:#}")),
                Err(error) => {
                    // Offline is normal for a background check: keep the list we have.
                    tracing::warn!(error = %format!("{error:#}"), "check for a newer Pirate Face index");
                    index.next_check = Some(Instant::now() + INDEX_RETRY_INTERVAL);
                }
            }
        });
    }

    /// Start downloading an advertised index unless it is already installed.
    /// `restart` reconnects one that is already in progress.
    async fn adopt_index(self: &Arc<Self>, listing: Listing, restart: bool) -> anyhow::Result<()> {
        let hash = listing.infohash.clone();
        let files = listing
            .files
            .iter()
            .map(|f| f.path.clone())
            .collect::<Vec<_>>();
        ensure!(
            files
                .iter()
                .all(|path| path == "LICENSE" || shard_name(path).is_some()),
            "unsupported index format"
        );
        let latest = files
            .iter()
            .filter_map(|path| shard_name(path).map(|(date, _)| date.to_owned()))
            .max();
        ensure!(latest.is_some(), "index contains no dated shards");
        self.index.lock().await.latest = latest.clone();
        let _guard = self.mutation.lock().await;
        let jobs = self.saved.lock().await.jobs.clone();
        if let Some(job) = jobs.get(&hash) {
            if job.installed && job.error.is_none() && self.catalogue.lock().await.build == latest {
                return Ok(());
            }
            let downloading = !job.installed && !job.paused && job.error.is_none();
            if downloading && !restart && self.api.session().get(id(&hash)?).is_some() {
                return Ok(());
            }
        }
        if self.api.session().get(id(&hash)?).is_some() {
            self.api.api_torrent_action_forget(id(&hash)?).await?;
        }
        let job = Job {
            listing,
            files,
            engine: "index".into(),
            paused: false,
            seed_paused: false,
            installed: false,
            error: None,
        };
        // Weekly shards never change, so most of a new index is already here.
        for old in jobs
            .iter()
            .filter(|(old, job)| job.engine == "index" && **old != hash)
            .map(|(old, _)| old)
        {
            if let Err(error) = self.reuse_index_shards(old, &hash, &job).await {
                tracing::warn!(%error, "reuse Pirate Face index shards");
            }
        }
        // A half-finished older build will never be wanted again.
        for (old, _) in jobs
            .iter()
            .filter(|(old, job)| job.engine == "index" && !job.installed && **old != hash)
        {
            self.discard_index(old).await?;
        }
        self.restore(&hash, &job).await?;
        self.progress.lock().await.remove(&hash);
        let mut saved = self.saved.lock().await;
        saved.jobs.insert(hash, job);
        self.persist(&saved).await
    }

    /// Copy shards whose published checksum matches from one index to another.
    async fn reuse_index_shards(&self, old: &str, new: &str, job: &Job) -> anyhow::Result<()> {
        let (from, to) = (
            self.root.join("data").join(old),
            self.root.join("data").join(new),
        );
        let listing = self
            .api
            .api_add_torrent(
                AddTorrent::from_bytes(self.metadata(&job.listing).await?),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?;
        for file in listing.details.files.unwrap_or_default() {
            safe_path(&file_name(&file))?;
            let path = repo_path(&file_name(&file), &job.listing);
            let Some(expected) = job.listing.files.iter().find(|f| f.path == path) else {
                continue;
            };
            let (source, target) = (from.join(file_name(&file)), to.join(file_name(&file)));
            if target.exists()
                || !tokio::fs::metadata(&source)
                    .await
                    .is_ok_and(|m| m.is_file() && m.len() == file.length)
                || !digest_file(source.clone())
                    .await?
                    .eq_ignore_ascii_case(&expected.sha256)
            {
                continue;
            }
            tokio::fs::create_dir_all(target.parent().context("shard has no parent")?).await?;
            tokio::fs::copy(source, target).await?;
        }
        Ok(())
    }

    /// Forget a superseded index and delete its shards. Caller holds mutation.
    async fn discard_index(&self, hash: &str) -> anyhow::Result<()> {
        let torrent = id(hash)?;
        if self.api.session().get(torrent).is_some() {
            self.api.api_torrent_action_forget(id(hash)?).await?;
        }
        {
            let mut saved = self.saved.lock().await;
            ensure!(
                saved.jobs.get(hash).is_none_or(|job| job.engine == "index"),
                "only an index can be discarded"
            );
            saved.jobs.remove(hash);
            self.persist(&saved).await?;
        }
        self.progress.lock().await.remove(hash);
        for result in [
            tokio::fs::remove_dir_all(self.root.join("data").join(hash)).await,
            tokio::fs::remove_file(self.root.join("metadata").join(format!("{hash}.torrent")))
                .await,
        ] {
            if let Err(error) = result
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error, "remove superseded Pirate Face index");
            }
        }
        Ok(())
    }

    pub async fn index_status(&self) -> anyhow::Result<Value> {
        let pending = self
            .saved
            .lock()
            .await
            .jobs
            .iter()
            .find(|(_, job)| {
                job.engine == "index" && !job.installed && !job.paused && job.error.is_none()
            })
            .map(|(hash, _)| hash.clone());
        let (mut done, mut total) = (0, 0);
        if let Some(hash) = &pending
            && let Ok(stats) = self.api.api_stats_v1(id(hash)?)
        {
            (done, total) = (stats.progress_bytes, stats.total_bytes);
        }
        let stalled = match &pending {
            Some(hash) => self.stalled(hash).await,
            None => false,
        };
        let index = self.index.lock().await;
        Ok(json!({
            "updating": index.starting || pending.is_some(),
            "stalled": stalled,
            "error": index.error,
            "checked_at": index.checked_at,
            "latest_build": index.latest,
            "progress_bytes": done,
            "total_bytes": total,
        }))
    }

    async fn stalled(&self, hash: &str) -> bool {
        self.progress
            .lock()
            .await
            .get(hash)
            .is_some_and(|(_, since)| since.elapsed() >= STALL_AFTER)
    }

    pub async fn snapshot(&self) -> anyhow::Result<Value> {
        let saved = self.saved.lock().await;
        let mut torrents = Vec::new();
        for (hash, job) in &saved.jobs {
            let fallback = self.fallbacks.lock().await.contains_key(hash);
            let http_progress = self
                .fallback_progress
                .lock()
                .expect("fallback progress lock")
                .get(hash)
                .copied()
                .filter(|_| fallback);
            let stats = self.api.api_stats_v1(id(hash)?).ok();
            let mut details = self.api.api_torrent_details(id(hash)?).ok();
            if let Some(details) = details.as_mut() {
                for file in details.files.iter_mut().flatten() {
                    file.name = repo_path(&file_name(file), &job.listing);
                }
            }
            torrents.push(
                json!({ "hash": hash, "repo": job.listing.repo, "revision": job.listing.revision,
                "engine": job.engine, "installed": job.installed, "error": job.error,
                "stats": stats, "details": details, "selected": job.files, "seed_paused": job.seed_paused,
                "paused": job.paused, "stalled": self.stalled(hash).await,
                "http_available": http_source(job),
                "http_progress": http_progress.map(|(done, total)| json!({"done": done, "total": total})),
                "http_fallback": fallback }),
            );
        }
        Ok(json!({ "torrents": torrents, "settings": saved.settings }))
    }

    pub async fn action(
        self: &Arc<Self>,
        hash: &str,
        action: &str,
        files: Option<Vec<String>>,
    ) -> anyhow::Result<()> {
        if action == "fallback" {
            return self.start_fallback(hash).await;
        }
        if let Some(flag) = self.fallbacks.lock().await.get(hash) {
            ensure!(
                matches!(action, "pause" | "remove"),
                "Pause the Hugging Face download first."
            );
            flag.request(crate::active_downloads::StopReason::Pause);
        }
        let _guard = self.mutation.lock().await;
        if matches!(action, "resume" | "recheck" | "files") {
            self.require_seeding_choice().await?;
        }
        let mut job = self
            .saved
            .lock()
            .await
            .jobs
            .get(hash)
            .cloned()
            .context("torrent not found")?;
        match action {
            "pause" => {
                if self.api.session().get(id(hash)?).is_some() {
                    self.api.api_torrent_action_pause(id(hash)?).await?;
                }
                job.paused = true;
                job.seed_paused = false;
            }
            "resume" => {
                ensure!(
                    !job.installed
                        || self.saved.lock().await.settings.seeding_enabled == Some(true),
                    "Enable seeding to resume a completed torrent."
                );
                job.seed_paused = false;
                if self.api.session().get(id(hash)?).is_none() {
                    self.restore(hash, &job).await?;
                }
                self.api.api_torrent_action_start(id(hash)?).await?;
                job.paused = false;
                job.error = None;
            }
            "recheck" | "files" => {
                if action == "files" {
                    ensure!(
                        job.engine != "index",
                        "the index requires every published shard"
                    );
                    let requested = files.context("files are required")?;
                    ensure!(!requested.is_empty(), "select at least one file");
                    let preview = self.preview(&job.listing).await?;
                    let available = preview["files"]
                        .as_array()
                        .context("missing torrent files")?;
                    ensure!(
                        requested
                            .iter()
                            .all(|path| available.iter().any(|f| f["path"].as_str() == Some(path))),
                        "selected file is missing from torrent"
                    );
                    ensure!(
                        requested.iter().collect::<BTreeSet<_>>().len() == requested.len(),
                        "duplicate file selection"
                    );
                    job.files = requested;
                }
                if self.api.session().get(id(hash)?).is_some() {
                    self.api.api_torrent_action_forget(id(hash)?).await?;
                }
                job.installed = false;
                job.error = None;
                job.seed_paused = false;
                self.restore(hash, &job).await?;
            }
            "remove" => {
                if self.api.session().get(id(hash)?).is_some() {
                    self.api.api_torrent_action_forget(id(hash)?).await?;
                }
                let mut saved = self.saved.lock().await;
                saved.jobs.remove(hash);
                self.persist(&saved).await?;
                self.progress.lock().await.remove(hash);
                return Ok(());
            }
            _ => anyhow::bail!("unknown torrent action"),
        }
        self.progress.lock().await.remove(hash);
        self.fallback_tried.lock().await.remove(hash);
        let mut saved = self.saved.lock().await;
        saved.jobs.insert(hash.into(), job);
        self.persist(&saved).await
    }

    async fn start_fallback(self: &Arc<Self>, hash: &str) -> anyhow::Result<()> {
        let _guard = self.mutation.lock().await;
        self.require_seeding_choice().await?;
        ensure!(
            !self.fallbacks.lock().await.contains_key(hash),
            "This is already downloading from Hugging Face."
        );
        let mut job = self
            .saved
            .lock()
            .await
            .jobs
            .get(hash)
            .cloned()
            .context("torrent not found")?;
        ensure!(
            http_source(&job),
            "This torrent has no verified Hugging Face copy to download instead."
        );
        // Forget before writing: the engine must recheck every piece after HTTP
        // fills missing files, and must not read or write those files concurrently.
        if self.api.session().get(id(hash)?).is_some() {
            self.api.api_torrent_action_forget(id(hash)?).await?;
        }
        job.paused = true;
        job.error = None;
        {
            let mut saved = self.saved.lock().await;
            saved.jobs.insert(hash.into(), job.clone());
            self.persist(&saved).await?;
        }
        let flag = Arc::new(crate::active_downloads::StopFlag::default());
        self.fallbacks
            .lock()
            .await
            .insert(hash.into(), flag.clone());
        let client = self.clone();
        let hash = hash.to_owned();
        tokio::spawn(async move {
            let result = client.fill_from_hf(&hash, &job, &flag).await;
            let _guard = client.mutation.lock().await;
            let current = client.saved.lock().await.jobs.get(&hash).cloned();
            if let Some(mut current) = current
                && !flag.should_stop()
            {
                current.error = result
                    .err()
                    .map(|e| format!("Hugging Face download: {e:#}"));
                current.paused = current.error.is_some();
                current.installed = false;
                if let Err(error) = client.restore(&hash, &current).await {
                    current.error = Some(format!("Recheck: {error:#}"));
                    current.paused = true;
                }
                let mut saved = client.saved.lock().await;
                saved.jobs.insert(hash.clone(), current);
                if let Err(error) = client.persist(&saved).await {
                    tracing::error!(%error, "persist HTTP fallback");
                }
            }
            client.fallbacks.lock().await.remove(&hash);
            client.progress.lock().await.remove(&hash);
            client
                .fallback_progress
                .lock()
                .expect("fallback progress lock")
                .remove(&hash);
        });
        Ok(())
    }

    async fn fill_from_hf(
        &self,
        hash: &str,
        job: &Job,
        flag: &crate::active_downloads::StopFlag,
    ) -> anyhow::Result<()> {
        let bytes = self.metadata(&job.listing).await?;
        let listing = self
            .api
            .api_add_torrent(
                AddTorrent::from_bytes(bytes),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(120))
            .build()?;
        let output = self.root.join("data").join(hash);
        let files = listing.details.files.unwrap_or_default();
        let total = files
            .iter()
            .filter(|file| {
                job.files
                    .contains(&repo_path(&file_name(file), &job.listing))
            })
            .map(|file| file.length)
            .sum::<u64>();
        let mut complete = 0u64;
        let report = |done: u64| {
            self.fallback_progress
                .lock()
                .expect("fallback progress lock")
                .insert(hash.to_owned(), (done, total));
        };
        report(0);
        for file in files {
            let path = repo_path(&file_name(&file), &job.listing);
            if !job.files.contains(&path) {
                continue;
            }
            safe_path(&file_name(&file))?;
            let expected = job
                .listing
                .files
                .iter()
                .find(|f| f.path == path)
                .context("missing source checksum")?;
            let target = output.join(file_name(&file));
            if tokio::fs::metadata(&target)
                .await
                .is_ok_and(|m| m.len() == file.length)
                && digest_file(target.clone())
                    .await?
                    .eq_ignore_ascii_case(&expected.sha256)
            {
                complete += file.length;
                report(complete);
                continue;
            }
            ensure!(
                fs2::available_space(&self.root)? >= file.length.saturating_add(self.reserve_bytes),
                "Not enough disk space to download this from Hugging Face."
            );
            let mut url = reqwest::Url::parse(&format!(
                "https://huggingface.co/{}/resolve/{}/",
                job.listing.repo, job.listing.revision
            ))?;
            url.path_segments_mut()
                .map_err(|_| anyhow::anyhow!("invalid source URL"))?
                .pop_if_empty()
                .extend(path.split('/'));
            let request = crate::hf_auth::apply_auth(
                http.get(url),
                self.root.parent().context("missing data directory")?,
            );
            let response = tokio::select! {
                _ = flag.wait_stopped() => anyhow::bail!("paused"),
                response = request.send() => response?.error_for_status()?,
            };
            let temporary = self.root.join(format!("http-{hash}.partial"));
            stream_verified_file(
                response,
                VerifiedFile {
                    temporary: &temporary,
                    target: &target,
                    path: &path,
                    length: file.length,
                    sha256: &expected.sha256,
                },
                flag,
                || {
                    self.api
                        .session()
                        .ratelimits
                        .get_download_bps()
                        .map(|bps| u64::from(bps.get()))
                },
                |written| report(complete + written),
            )
            .await?;
            complete += file.length;
        }
        Ok(())
    }

    async fn tick(self: &Arc<Self>) -> anyhow::Result<()> {
        let stalled = self.maintain().await?;
        // Nobody is sharing these. The same verified files are on Hugging Face.
        for hash in stalled {
            if self.fallback_tried.lock().await.insert(hash.clone())
                && let Err(error) = self.start_fallback(&hash).await
            {
                tracing::warn!(error = %format!("{error:#}"), "switch stalled torrent to HTTP");
            }
        }
        Ok(())
    }

    /// Install finished torrents and apply sharing rules. Returns the stalled
    /// model downloads that can be completed over HTTP.
    async fn maintain(self: &Arc<Self>) -> anyhow::Result<Vec<String>> {
        let mut stalled = Vec::new();
        let _guard = self.mutation.lock().await;
        let jobs = self.saved.lock().await.jobs.clone();
        for (hash, mut job) in jobs {
            let Ok(stats) = self.api.api_stats_v1(id(&hash)?) else {
                continue;
            };
            if let Some(error) = &stats.error {
                if job.error.as_ref() != Some(error) {
                    job.error = Some(error.clone());
                    if job.engine == "index" {
                        self.index.lock().await.error = Some(error.clone());
                    }
                    let mut saved = self.saved.lock().await;
                    saved.jobs.insert(hash.clone(), job);
                    self.persist(&saved).await?;
                }
                continue;
            }
            if !stats.finished {
                // Checking existing files is not a stall; only a live swarm counts.
                if job.paused || stats.state.to_string() != "live" {
                    self.progress.lock().await.remove(&hash);
                } else {
                    let since = {
                        let mut progress = self.progress.lock().await;
                        let seen = progress
                            .entry(hash.clone())
                            .or_insert((stats.progress_bytes, Instant::now()));
                        if seen.0 != stats.progress_bytes {
                            *seen = (stats.progress_bytes, Instant::now());
                        }
                        seen.1
                    };
                    if since.elapsed() >= STALL_AFTER && http_source(&job) {
                        stalled.push(hash);
                    }
                }
                continue;
            }
            self.progress.lock().await.remove(&hash);
            if job.paused {
                continue;
            }
            if !job.installed && job.error.is_none() {
                let result = self.finish(&hash, &job).await;
                match result {
                    Ok(()) => job.installed = true,
                    Err(error) => {
                        let message = format!("{error:#}");
                        job.error = Some(message.clone());
                        job.paused = true;
                        let _ = self.api.api_torrent_action_pause(id(&hash)?).await;
                        if job.engine == "index" {
                            self.index.lock().await.error = Some(message);
                        }
                    }
                }
                {
                    let mut saved = self.saved.lock().await;
                    saved.jobs.insert(hash.clone(), job.clone());
                    self.persist(&saved).await?;
                }
                if job.engine == "index" && job.installed {
                    self.index.lock().await.error = None;
                    let old = self
                        .saved
                        .lock()
                        .await
                        .jobs
                        .iter()
                        .filter(|(old, job)| job.engine == "index" && **old != hash)
                        .map(|(old, _)| old.clone())
                        .collect::<Vec<_>>();
                    for old in old {
                        self.discard_index(&old).await?;
                    }
                }
            }
            let ratio = self.saved.lock().await.settings.seed_ratio;
            if ratio > 0.0
                && stats.total_bytes > 0
                && stats.uploaded_bytes as f64 / stats.total_bytes as f64 >= ratio
            {
                self.api.api_torrent_action_pause(id(&hash)?).await?;
                let mut saved = self.saved.lock().await;
                if let Some(job) = saved.jobs.get_mut(&hash) {
                    job.paused = true;
                }
                self.persist(&saved).await?;
            }
        }
        self.apply_seeding_policy().await?;
        Ok(stalled)
    }

    async fn finish(&self, hash: &str, job: &Job) -> anyhow::Result<()> {
        let details = self.api.api_torrent_details(id(hash)?)?;
        let root = PathBuf::from(details.output_folder);
        let files = details.files.context("missing torrent files")?;
        let mut sources = Vec::new();
        for file in files.iter().filter(|f| f.included && !f.attributes.padding) {
            let path = repo_path(&file_name(file), &job.listing);
            safe_path(&file_name(file))?;
            let source = root.join(file_name(file));
            if let Some(expected) = job.listing.files.iter().find(|f| f.path == path) {
                let actual = digest_file(source.clone()).await?;
                ensure!(
                    actual.eq_ignore_ascii_case(&expected.sha256),
                    "SHA-256 mismatch for {path}; model was not installed"
                );
            }
            sources.push((path, source));
        }
        if job.engine == "index" {
            let mut shards = BTreeMap::new();
            for (path, source) in &sources {
                if shard_name(path).is_some() {
                    ensure!(
                        tokio::fs::metadata(source).await?.len() <= 128 * 1024 * 1024,
                        "index shard too large"
                    );
                    shards.insert(path.clone(), tokio::fs::read_to_string(source).await?);
                }
            }
            let catalogue = tokio::task::spawn_blocking(move || parse_shards(&shards)).await??;
            persistence::write_json(
                &self.root.join("catalogue.json"),
                &catalogue,
                "Pirate Face catalogue",
            )
            .await?;
            *self.catalogue.lock().await = catalogue;
        } else if job.engine != "files" {
            let data_dir = self.root.parent().context("missing data directory")?;
            // Hash-scoped install directories keep revisions and variants from overwriting each other.
            let mut selection = job.files.clone();
            selection.sort();
            let selection_hash = hex::encode(Sha256::digest(serde_json::to_vec(&selection)?));
            let install_id = format!("{hash}-{}", &selection_hash[..12]);
            let destination = match job.engine.as_str() {
                "llama.cpp" => models_store::gguf_root(data_dir)
                    .join("pirateface")
                    .join(&install_id),
                _ => models_store::mlx_root(data_dir)
                    .join("pirateface")
                    .join(&install_id),
            };
            let staging = self.root.join(format!("install-{hash}"));
            if staging.exists() {
                tokio::fs::remove_dir_all(&staging).await?;
            }
            tokio::fs::create_dir_all(&staging).await?;
            for (path, source) in sources {
                if job.engine == "llama.cpp" && !path.to_ascii_lowercase().ends_with(".gguf") {
                    continue;
                }
                safe_path(&path)?;
                let target = staging.join(path);
                tokio::fs::create_dir_all(target.parent().context("file has no parent")?).await?;
                // Copies isolate runnable models from a later torrent recheck or library deletion.
                tokio::fs::copy(source, target).await?;
            }
            tokio::fs::create_dir_all(destination.parent().context("install has no parent")?)
                .await?;
            if !destination.exists() {
                tokio::fs::rename(&staging, &destination).await?;
            } else {
                tokio::fs::remove_dir_all(staging).await?;
            }
        }
        Ok(())
    }
}

/// Whether every wanted file can be fetched from Hugging Face and verified.
fn http_source(job: &Job) -> bool {
    job.listing.hf != Some(false)
        && job.engine != "index"
        && job
            .files
            .iter()
            .all(|path| job.listing.files.iter().any(|f| &f.path == path))
}

async fn digest_file(input: PathBuf) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        use std::io::Read;
        let mut file = std::fs::File::open(input)?;
        let mut digest = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            digest.update(&buffer[..n]);
        }
        Ok(hex::encode(digest.finalize()))
    })
    .await?
}

fn repo_path(name: &str, listing: &Listing) -> String {
    // Community torrents normally contain a model-named root directory. Some
    // older torrents store the repo files directly; manifests disambiguate them.
    if listing.files.iter().any(|file| file.path == name) {
        return name.to_owned();
    }
    if let Some((_, rest)) = name.split_once('/')
        && listing.files.iter().any(|file| file.path == rest)
    {
        return rest.to_owned();
    }
    name.to_owned()
}

/// Where one HTTP fallback file goes and what it must hash to.
struct VerifiedFile<'a> {
    temporary: &'a Path,
    target: &'a Path,
    path: &'a str,
    length: u64,
    sha256: &'a str,
}

/// Stream one Hugging Face file into its temporary, check its size and
/// SHA-256 against the torrent listing, and move it into place.
async fn stream_verified_file(
    response: reqwest::Response,
    file: VerifiedFile<'_>,
    flag: &crate::active_downloads::StopFlag,
    download_bps: impl Fn() -> Option<u64>,
    mut report: impl FnMut(u64),
) -> anyhow::Result<()> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    let VerifiedFile {
        temporary,
        target,
        path,
        length,
        sha256,
    } = file;
    // The temporary is recreated from scratch on every attempt, so nothing is
    // lost by deleting it on a pause, a network error, or a bad checksum, and
    // keeping it would leave a model-sized file behind each time.
    let mut cleanup = RemoveOnDrop(Some(temporary));
    let mut dest = tokio::fs::File::create(temporary).await?;
    let mut stream = response.bytes_stream();
    let mut digest = Sha256::new();
    let mut written = 0u64;
    while let Some(chunk) = tokio::select! {
        _ = flag.wait_stopped() => anyhow::bail!("paused"),
        chunk = stream.next() => chunk,
    } {
        let chunk = chunk?;
        ensure!(
            written.saturating_add(chunk.len() as u64) <= length,
            "source exceeds torrent file size"
        );
        let started = tokio::time::Instant::now();
        dest.write_all(&chunk).await?;
        digest.update(&chunk);
        written += chunk.len() as u64;
        report(written);
        if let Some(bps) = download_bps() {
            let delay = Duration::from_secs_f64(chunk.len() as f64 / bps as f64);
            tokio::select! {
                _ = flag.wait_stopped() => anyhow::bail!("paused"),
                _ = tokio::time::sleep_until(started + delay) => {},
            }
        }
    }
    ensure!(
        written == length && hex::encode(digest.finalize()).eq_ignore_ascii_case(sha256),
        "HTTP source checksum or size mismatch for {path}"
    );
    dest.flush().await?;
    drop(dest);
    ensure!(!flag.should_stop(), "paused");
    tokio::fs::create_dir_all(target.parent().context("file has no parent")?).await?;
    tokio::fs::rename(temporary, target).await?;
    cleanup.0 = None;
    Ok(())
}

struct RemoveOnDrop<'a>(Option<&'a Path>);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn serve_body(body: &'static [u8]) -> reqwest::Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body).await;
            let _ = socket.shutdown().await;
        });
        reqwest::Client::new()
            .get(format!("http://{address}/file"))
            .send()
            .await
            .unwrap()
    }

    // Every early exit from the HTTP fallback used to leave its temporary.
    #[tokio::test]
    async fn a_rejected_http_fallback_file_leaves_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let temporary = dir.path().join("http-abc.partial");
        let target = dir.path().join("data").join("model.safetensors");
        let expected = hex::encode(Sha256::digest(b"good bytes"));
        for (body, length) in [(&b"bad! bytes"[..], 10), (&b"good bytes and more"[..], 10)] {
            let error = stream_verified_file(
                serve_body(body).await,
                VerifiedFile {
                    temporary: &temporary,
                    target: &target,
                    path: "model.safetensors",
                    length,
                    sha256: &expected,
                },
                &crate::active_downloads::StopFlag::default(),
                || None,
                |_| {},
            )
            .await
            .unwrap_err();
            assert!(!temporary.exists(), "{error:#} left its temporary");
            assert!(!target.exists());
        }

        let stopped = crate::active_downloads::StopFlag::default();
        stopped.request(crate::active_downloads::StopReason::Pause);
        let error = stream_verified_file(
            serve_body(b"good bytes").await,
            VerifiedFile {
                temporary: &temporary,
                target: &target,
                path: "model.safetensors",
                length: 10,
                sha256: &expected,
            },
            &stopped,
            || None,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(!temporary.exists(), "{error:#} left its temporary");

        stream_verified_file(
            serve_body(b"good bytes").await,
            VerifiedFile {
                temporary: &temporary,
                target: &target,
                path: "model.safetensors",
                length: 10,
                sha256: &expected,
            },
            &crate::active_downloads::StopFlag::default(),
            || None,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"good bytes");
        assert!(!temporary.exists());
    }

    // The session Pirate Face really starts, with its DHT and listener, must
    // come up on a host whatever its IPv6 support.
    #[tokio::test]
    async fn the_production_session_starts_with_or_without_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        let options = session_options(&Settings::default(), ipv6_available());
        assert_eq!(options.ipv4_only, !ipv6_available());
        let session = Session::new_with_opts(dir.path().join("data"), options)
            .await
            .unwrap();
        session.stop().await;
    }

    async fn test_client(data_dir: &Path) -> Arc<Client> {
        let root = data_dir.join("pirateface");
        tokio::fs::create_dir_all(&root).await.unwrap();
        let options = SessionOptions {
            dht: None,
            listen: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            ..Default::default()
        };
        let session = Session::new_with_opts(root.join("data"), options)
            .await
            .unwrap();
        Arc::new(Client {
            reserve_bytes: 0,
            saved: Mutex::new(read_json(&root.join("state.json")).await.unwrap()),
            catalogue: Mutex::new(read_json(&root.join("catalogue.json")).await.unwrap()),
            root,
            http: reqwest::Client::new(),
            api: Api::new(session, None),
            mutation: Mutex::new(()),
            index: Mutex::default(),
            fallbacks: Mutex::default(),
            fallback_progress: Default::default(),
            fallback_tried: Mutex::default(),
            progress: Mutex::default(),
        })
    }

    async fn fixture() -> (tempfile::TempDir, Arc<Client>, Listing) {
        let dir = tempfile::tempdir().unwrap();
        let source = models_store::gguf_root(dir.path()).join("owner/model");
        tokio::fs::create_dir_all(&source).await.unwrap();
        tokio::fs::write(source.join("weights.gguf"), b"GGUF-test-model")
            .await
            .unwrap();
        let torrent = librqbit::create_torrent(
            &source,
            Default::default(),
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .unwrap();
        let hash = torrent.info_hash().as_string();
        let client = test_client(dir.path()).await;
        client
            .save_settings(Settings {
                seeding_enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        persistence::write(
            &client.root.join("metadata").join(format!("{hash}.torrent")),
            &torrent.as_bytes().unwrap(),
            "fixture",
        )
        .await
        .unwrap();
        let listing = Listing {
            repo: "owner/model".into(),
            revision: "a".repeat(40),
            infohash: hash.clone(),
            magnet: magnet(&hash),
            torrent: None,
            files: vec![ManifestFile {
                path: "weights.gguf".into(),
                sha256: hex::encode(Sha256::digest(b"GGUF-test-model")),
            }],
            quants: vec![],
            seeders: None,
            leechers: None,
            hf: Some(true),
            quant: None,
        };
        (dir, client, listing)
    }

    #[tokio::test]
    async fn seeds_hf_files_installs_verified_copies_and_restores_paused_jobs() {
        let (dir, client, listing) = fixture().await;
        let preview = client.preview(&listing).await.unwrap();
        assert_eq!(preview["files"][0]["path"], "weights.gguf");
        let hash = client
            .add(
                listing.clone(),
                vec!["weights.gguf".into()],
                "llama.cpp".into(),
                true,
            )
            .await
            .unwrap();
        let handle = client.api.session().get(id(&hash).unwrap()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), handle.wait_until_completed())
            .await
            .unwrap()
            .unwrap();
        client.tick().await.unwrap();
        assert!(client.saved.lock().await.jobs[&hash].installed);
        let library = models_store::gguf_root(dir.path()).join("pirateface");
        let mut installed = tokio::fs::read_dir(library).await.unwrap();
        let path = installed
            .next_entry()
            .await
            .unwrap()
            .unwrap()
            .path()
            .join("weights.gguf");
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"GGUF-test-model");
        // Installed copies do not share writable storage with the swarm.
        tokio::fs::write(&path, b"changed").await.unwrap();
        let original = models_store::gguf_root(dir.path()).join("owner/model/weights.gguf");
        assert_eq!(tokio::fs::read(original).await.unwrap(), b"GGUF-test-model");
        assert!(
            client
                .action(&hash, "files", Some(vec!["missing.gguf".into()]))
                .await
                .is_err()
        );
        assert!(client.api.session().get(id(&hash).unwrap()).is_some());
        client.action(&hash, "pause", None).await.unwrap();
        client.api.session().stop().await;
        let restored = test_client(dir.path()).await;
        let job = restored.saved.lock().await.jobs[&hash].clone();
        assert!(job.paused);
        restored.restore(&hash, &job).await.unwrap();
        assert!(restored.api.session().get(id(&hash).unwrap()).is_some());
        restored.action(&hash, "remove", None).await.unwrap();
        assert!(path.exists());
        restored.api.session().stop().await;
    }

    #[tokio::test]
    async fn transfers_require_a_choice_even_for_the_index() {
        let (dir, client, listing) = fixture().await;
        client.saved.lock().await.settings.seeding_enabled = None;
        assert!(
            client
                .update_index()
                .await
                .unwrap_err()
                .to_string()
                .contains("Choose whether")
        );
        assert!(
            client
                .add(listing, vec!["weights.gguf".into()], "files".into(), false)
                .await
                .unwrap_err()
                .to_string()
                .contains("Choose whether")
        );
        assert!(client.saved.lock().await.jobs.is_empty());
        client
            .save_settings(Settings {
                seeding_enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let saved: Saved = read_json(&dir.path().join("pirateface/state.json"))
            .await
            .unwrap();
        assert_eq!(saved.settings.seeding_enabled, Some(false));
        client.api.session().stop().await;
    }

    #[tokio::test]
    async fn opting_out_still_allows_incomplete_downloads_but_rejects_seed_only_jobs() {
        let (_dir, client, listing) = fixture().await;
        let mut settings = client.settings().await;
        settings.seeding_enabled = Some(false);
        settings.seed_ratio = 0.0;
        client.save_settings(settings.clone()).await.unwrap();
        assert!(
            client
                .add(
                    listing.clone(),
                    vec!["weights.gguf".into()],
                    "files".into(),
                    true
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("Enable seeding")
        );
        let hash = client
            .add(listing, vec!["weights.gguf".into()], "files".into(), false)
            .await
            .unwrap();
        client.save_settings(settings).await.unwrap();
        assert!(!client.saved.lock().await.jobs[&hash].seed_paused);
        assert!(!client.saved.lock().await.jobs[&hash].paused);
        assert_ne!(
            client
                .api
                .api_stats_v1(id(&hash).unwrap())
                .unwrap()
                .state
                .to_string(),
            "paused"
        );
        client.api.session().stop().await;
    }

    #[tokio::test]
    async fn completed_models_and_index_obey_toggle_without_resuming_manual_pauses() {
        for engine in ["files", "index"] {
            let (_dir, client, listing) = fixture().await;
            let hash = client
                .add(listing, vec!["weights.gguf".into()], "files".into(), true)
                .await
                .unwrap();
            let handle = client.api.session().get(id(&hash).unwrap()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), handle.wait_until_completed())
                .await
                .unwrap()
                .unwrap();
            client.tick().await.unwrap();
            client
                .saved
                .lock()
                .await
                .jobs
                .get_mut(&hash)
                .unwrap()
                .engine = engine.into();
            let mut settings = client.settings().await;
            settings.seeding_enabled = Some(false);
            client.save_settings(settings.clone()).await.unwrap();
            assert!(client.saved.lock().await.jobs[&hash].seed_paused);
            assert!(!client.saved.lock().await.jobs[&hash].paused);
            assert!(client.action(&hash, "resume", None).await.is_err());
            settings.seeding_enabled = Some(true);
            client.save_settings(settings.clone()).await.unwrap();
            assert!(!client.saved.lock().await.jobs[&hash].seed_paused);
            client.action(&hash, "pause", None).await.unwrap();
            settings.seeding_enabled = Some(false);
            client.save_settings(settings.clone()).await.unwrap();
            settings.seeding_enabled = Some(true);
            client.save_settings(settings).await.unwrap();
            assert!(client.saved.lock().await.jobs[&hash].paused);
            client.api.session().stop().await;
        }
    }

    #[tokio::test]
    async fn mismatched_hf_files_are_not_added_to_the_swarm() {
        let (_dir, client, mut listing) = fixture().await;
        listing.files[0].sha256 = "0".repeat(64);
        assert!(
            client
                .add(listing, vec!["weights.gguf".into()], "files".into(), true)
                .await
                .unwrap_err()
                .to_string()
                .contains("No matching local HF file")
        );
        assert!(client.saved.lock().await.jobs.is_empty());
        client.api.session().stop().await;
    }

    async fn index_fixture(client: &Client, shards: &[(&str, String)]) -> Listing {
        let source = client.root.join("published").join("magnet-index");
        let _ = tokio::fs::remove_dir_all(&source).await;
        tokio::fs::create_dir_all(source.join("shards"))
            .await
            .unwrap();
        for (path, text) in shards {
            tokio::fs::write(source.join(path), text).await.unwrap();
        }
        let torrent = librqbit::create_torrent(
            &source,
            Default::default(),
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .unwrap();
        let hash = torrent.info_hash().as_string();
        persistence::write(
            &client.root.join("metadata").join(format!("{hash}.torrent")),
            &torrent.as_bytes().unwrap(),
            "fixture",
        )
        .await
        .unwrap();
        Listing {
            repo: INDEX.into(),
            revision: "a".repeat(40),
            infohash: hash.clone(),
            magnet: magnet(&hash),
            torrent: None,
            files: shards
                .iter()
                .map(|(path, text)| ManifestFile {
                    path: (*path).into(),
                    sha256: hex::encode(Sha256::digest(text)),
                })
                .collect(),
            quants: vec![],
            seeders: Some(0),
            leechers: None,
            hf: Some(false),
            quant: None,
        }
    }

    #[tokio::test]
    async fn index_updates_reuse_shards_replace_old_builds_and_accept_no_change() {
        let (_dir, client, _) = fixture().await;
        let first = ("shards/2026-11-09.txt", magnet(&"b".repeat(40)));
        let old = index_fixture(&client, std::slice::from_ref(&first)).await;
        let old_data = client.root.join("data").join(&old.infohash);
        // Everything needed is already on disk, as after a finished download.
        tokio::fs::create_dir_all(old_data.join("shards"))
            .await
            .unwrap();
        tokio::fs::write(old_data.join(first.0), &first.1)
            .await
            .unwrap();
        let finish = async |hash: &str| {
            let handle = client.api.session().get(id(hash).unwrap()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), handle.wait_until_completed())
                .await
                .unwrap()
                .unwrap();
            client.tick().await.unwrap();
        };
        client.adopt_index(old.clone(), true).await.unwrap();
        finish(&old.infohash).await;
        assert_eq!(
            client.catalogue.lock().await.build.as_deref(),
            Some("2026-11-09")
        );
        // The same build again is "up to date", even while it is being shared.
        client.adopt_index(old.clone(), true).await.unwrap();
        let status = client.index_status().await.unwrap();
        assert_eq!(status["updating"], false);
        assert_eq!(status["error"], Value::Null);

        let second = ("shards/2026-11-16.txt", magnet(&"c".repeat(40)));
        let new = index_fixture(&client, &[first.clone(), second.clone()]).await;
        client.adopt_index(new.clone(), false).await.unwrap();
        let new_data = client.root.join("data").join(&new.infohash);
        assert_eq!(
            tokio::fs::read_to_string(new_data.join(first.0))
                .await
                .unwrap(),
            first.1
        );
        // The old list stays usable, and is still shared, until the new one is complete.
        let status = client.index_status().await.unwrap();
        assert_eq!(status["updating"], true);
        assert_eq!(status["latest_build"], "2026-11-16");
        assert!(old_data.exists());
        assert!(client.saved.lock().await.jobs[&old.infohash].installed);

        client
            .api
            .api_torrent_action_forget(id(&new.infohash).unwrap())
            .await
            .unwrap();
        tokio::fs::write(new_data.join(second.0), &second.1)
            .await
            .unwrap();
        client.adopt_index(new.clone(), true).await.unwrap();
        finish(&new.infohash).await;
        assert_eq!(client.catalogue.lock().await.models.len(), 1);
        assert_eq!(
            client.catalogue.lock().await.build.as_deref(),
            Some("2026-11-16")
        );
        assert!(!old_data.exists());
        assert!(!client.saved.lock().await.jobs.contains_key(&old.infohash));
        client.api.session().stop().await;
    }

    #[tokio::test]
    async fn a_swarm_without_progress_is_reported_as_stalled() {
        let (_dir, client, _) = fixture().await;
        let shard = ("shards/2026-11-09.txt", magnet(&"b".repeat(40)));
        let listing = index_fixture(&client, &[shard]).await;
        client.adopt_index(listing.clone(), true).await.unwrap();
        let handle = client
            .api
            .session()
            .get(id(&listing.infohash).unwrap())
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), handle.wait_until_initialized())
            .await
            .unwrap()
            .unwrap();
        client.tick().await.unwrap();
        assert_eq!(client.index_status().await.unwrap()["stalled"], false);
        let long_ago = Instant::now().checked_sub(STALL_AFTER).unwrap();
        client
            .progress
            .lock()
            .await
            .get_mut(&listing.infohash)
            .unwrap()
            .1 = long_ago;
        client.tick().await.unwrap();
        let status = client.index_status().await.unwrap();
        assert_eq!(status["stalled"], true);
        assert_eq!(status["updating"], true);
        // The index has no HTTP copy, so it keeps waiting rather than switching.
        assert!(client.fallbacks.lock().await.is_empty());
        client.api.session().stop().await;
    }

    fn magnet(hash: &str) -> String {
        format!(
            "magnet:?xt=urn:btih:{hash}&ws=https%3A%2F%2Fpirateface.co%2Fapi%2Fws%2Fowner%2Fmodel%2F{}%2F",
            "a".repeat(40)
        )
    }
    #[test]
    fn removals_are_applied_in_date_order_and_readds_survive() {
        let hash = "b".repeat(40);
        let mut shards = BTreeMap::from([
            ("shards/2026-11-09.txt".into(), magnet(&hash)),
            ("shards/removed-2026-11-16.txt".into(), hash.clone()),
        ]);
        assert!(parse_shards(&shards).unwrap().models.is_empty());
        shards.insert("shards/2026-11-23.txt".into(), magnet(&hash));
        assert_eq!(parse_shards(&shards).unwrap().models.len(), 1);
        shards.insert("shards/removed-2026-11-23.txt".into(), format!("9{hash}"));
        assert!(parse_shards(&shards).is_err());
    }
    #[test]
    fn untrusted_seeds_and_paths_are_rejected_and_trackers_sanitized() {
        let magnet = magnet(&"b".repeat(40));
        assert!(
            parse_magnet(
                &magnet.replace("pirateface.co", "evil.example"),
                "2026-11-09"
            )
            .is_none()
        );
        assert!(parse_magnet(&format!("{magnet}&ws=https://evil.example"), "2026-11-09").is_none());
        let entry =
            parse_magnet(&format!("{magnet}&tr=http://evil.example"), "2026-11-09").unwrap();
        assert!(!entry.magnet.contains("evil"));
        for path in ["../x", "C:/x", "a\\b", "/x", "a/./x"] {
            assert!(safe_path(path).is_err());
        }
    }
}
