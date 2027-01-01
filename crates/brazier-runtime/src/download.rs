//! Hugging Face artifact download with resume, integrity hashing, and progress.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    fs::OpenOptions,
    io::{AsyncSeekExt, AsyncWriteExt},
};

use crate::{
    active_downloads::{StopFlag, StopReason},
    db::Database,
    hf_auth,
    mlx::MlxKind,
    models_store::{
        self, download_destination, downloads_dir, mlx_download_destination, mlx_model_id,
        model_id_for_path, validate_filename, validate_repo_id,
    },
    progress::{ProgressCallback, ProgressEvent},
    streaming_asr,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadRequest {
    pub repo_id: String,
    pub filename: String,
    #[serde(default = "default_revision")]
    pub revision: String,
    /// `llama.cpp` (default) or `whisper.cpp`.
    #[serde(default = "default_download_engine")]
    pub engine: String,
    /// When set, write the file beside this local GGUF instead of the managed
    /// store. Only an mmproj filename is accepted, and only into that model's
    /// own directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beside_model_id: Option<String>,
    /// Files selected together in one model download. Preserved across resumes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_group: Option<uuid::Uuid>,
}

fn default_revision() -> String {
    "main".to_owned()
}

fn default_download_engine() -> String {
    "llama.cpp".to_owned()
}

fn gguf_download_destination(
    data_dir: &Path,
    request: &DownloadRequest,
) -> anyhow::Result<PathBuf> {
    if let Some(model_id) = request.beside_model_id.as_deref() {
        anyhow::ensure!(
            request.engine != "whisper.cpp",
            "projectors are only attached to llama.cpp GGUF models"
        );
        let settings = crate::runtime_settings::load(data_dir);
        let extra: Vec<PathBuf> = settings
            .extra_model_library_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        return models_store::projector_destination(data_dir, model_id, &request.filename, &extra);
    }
    if request.engine == "whisper.cpp" {
        crate::whisper::download_destination(data_dir, &request.repo_id, &request.filename)
    } else {
        download_destination(data_dir, &request.repo_id, &request.filename)
    }
}

fn installed_download_model_id(
    data_dir: &Path,
    destination: &Path,
    request: &DownloadRequest,
) -> anyhow::Result<String> {
    if let Some(model_id) = request.beside_model_id.as_deref() {
        return Ok(model_id.to_owned());
    }
    if request.engine == "whisper.cpp" {
        crate::whisper::model_id_for_path(&crate::whisper::whisper_root(data_dir), destination)
    } else {
        model_id_for_path(&models_store::gguf_root(data_dir), destination)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MlxDownloadRequest {
    pub repo_id: String,
    pub engine: String,
    #[serde(default = "default_revision")]
    pub revision: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadResult {
    pub model_id: String,
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub resumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Content-addressed partial file for resumable downloads.
pub fn partial_path(data_dir: &Path, repo_id: &str, filename: &str) -> PathBuf {
    let safe_repo = repo_id.replace('/', "__");
    let safe_file = filename.replace('/', "__");
    downloads_dir(data_dir).join(format!("{safe_repo}__{safe_file}.partial"))
}

/// Delete the per-file partials a snapshot download of `repo_id` left behind.
///
/// Snapshot files are fetched one at a time under [`partial_path`], so every
/// partial for the repository shares its prefix. GGUF partials are left alone:
/// no snapshot store downloads a `.gguf`, and a single-file download from the
/// same repository may still be paused.
pub async fn discard_snapshot_partials(data_dir: &Path, repo_id: &str) {
    let prefix = format!("{}__", repo_id.replace('/', "__"));
    let Ok(mut entries) = tokio::fs::read_dir(downloads_dir(data_dir)).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let lower = name.to_ascii_lowercase();
        if name.starts_with(&prefix)
            && lower.ends_with(".partial")
            && !lower.ends_with(".gguf.partial")
        {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Build the Hugging Face resolve URL for a repository file.
pub fn resolve_url(repo_id: &str, revision: &str, filename: &str) -> String {
    format!("https://huggingface.co/{repo_id}/resolve/{revision}/{filename}")
}

fn noop_progress() -> ProgressCallback {
    Box::new(|_| {})
}

/// How long to wait for the response headers before giving up on a transfer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a transfer may receive nothing before it is called stalled.
///
/// This is deliberately an *idle* timeout rather than a deadline on the whole
/// request. A multi-gigabyte model legitimately takes hours on a slow link, and
/// a total timeout kills it mid-stream — which surfaced as a download that
/// stalled with "read download chunk" and could only be nudged along by
/// starting it again.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

fn parse_content_range_total(response: &reqwest::Response) -> Option<u64> {
    let header = response.headers().get(reqwest::header::CONTENT_RANGE)?;
    let value = header.to_str().ok()?.trim();
    let (_, total) = value.rsplit_once('/')?;
    total.trim().parse::<u64>().ok()
}

/// Await the response headers, failing with a clear message on a hung connect
/// or returning immediately if the transfer is paused/cancelled.
async fn send_with_connect_timeout(
    builder: reqwest::RequestBuilder,
    what: &str,
    cancel: Option<&StopFlag>,
) -> anyhow::Result<reqwest::Response> {
    if let Some(reason) = cancel.and_then(StopFlag::reason) {
        anyhow::bail!(match reason {
            StopReason::Cancel => "download cancelled",
            StopReason::Pause => "download paused",
        });
    }
    let send_fut = tokio::time::timeout(CONNECT_TIMEOUT, builder.send());
    let outcome = match cancel {
        Some(flag) => tokio::select! {
            reason = flag.wait_stopped() => {
                anyhow::bail!(match reason {
                    StopReason::Cancel => "download cancelled",
                    StopReason::Pause => "download paused",
                });
            }
            result = send_fut => result,
        },
        None => send_fut.await,
    };
    match outcome {
        Ok(result) => result.with_context(|| what.to_owned()),
        Err(_) => anyhow::bail!(
            "{what}: no response after {}s. Check your network connection and retry.",
            CONNECT_TIMEOUT.as_secs()
        ),
    }
}

/// Pull the next chunk of a body, failing when the connection goes quiet or
/// waking immediately when the transfer is paused/cancelled.
///
/// Returning `Ok(None)` means the body ended normally.
async fn next_chunk<S, B>(
    stream: &mut S,
    downloaded: u64,
    cancel: Option<&StopFlag>,
) -> anyhow::Result<Option<B>>
where
    S: futures::Stream<Item = reqwest::Result<B>> + Unpin,
{
    if let Some(reason) = cancel.and_then(StopFlag::reason) {
        anyhow::bail!(match reason {
            StopReason::Cancel => "download cancelled",
            StopReason::Pause => "download paused",
        });
    }
    let read_fut = tokio::time::timeout(IDLE_TIMEOUT, stream.next());
    let outcome = match cancel {
        Some(flag) => tokio::select! {
            reason = flag.wait_stopped() => {
                anyhow::bail!(match reason {
                    StopReason::Cancel => "download cancelled",
                    StopReason::Pause => "download paused",
                });
            }
            result = read_fut => result,
        },
        None => read_fut.await,
    };
    match outcome {
        Ok(Some(chunk)) => Ok(Some(chunk.context("read download chunk")?)),
        Ok(None) => Ok(None),
        Err(_) => anyhow::bail!(
            "download stalled: nothing received for {}s after {}. It can be resumed from here.",
            IDLE_TIMEOUT.as_secs(),
            format_bytes_short(downloaded)
        ),
    }
}

/// Download a GGUF file into the models store, resuming partial files when present.
pub async fn download_gguf(
    client: &reqwest::Client,
    data_dir: &Path,
    request: DownloadRequest,
) -> anyhow::Result<DownloadResult> {
    download_gguf_with_progress(client, data_dir, request, noop_progress(), None, None).await
}

pub async fn download_gguf_with_progress(
    client: &reqwest::Client,
    data_dir: &Path,
    request: DownloadRequest,
    mut progress: ProgressCallback,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<DownloadResult> {
    validate_repo_id(&request.repo_id)?;
    // A Whisper weight is checked by its own store when the destination is resolved below.
    if request.engine != "whisper.cpp" {
        validate_filename(&request.filename)?;
    }
    anyhow::ensure!(
        !request.revision.is_empty()
            && request.revision.len() <= 200
            && request
                .revision
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')),
        "invalid revision"
    );

    let whisper = request.engine == "whisper.cpp";
    let destination = gguf_download_destination(data_dir, &request)?;
    let engine_label = if whisper { "whisper.cpp" } else { "llama.cpp" };
    if destination.is_file() {
        let bytes = tokio::fs::metadata(&destination).await?.len();
        if looks_like_lfs_pointer(&destination).await {
            let _ = tokio::fs::remove_file(&destination).await;
        } else {
            progress(ProgressEvent::phase(
                "skip",
                "Model already present on disk",
            ));
            progress(ProgressEvent::download(bytes, Some(bytes)));
            let sha256 = hash_file(&destination).await?;
            let model_id = installed_download_model_id(data_dir, &destination, &request)?;
            let result = DownloadResult {
                model_id,
                path: destination.display().to_string(),
                bytes,
                sha256,
                resumed: false,
                engine: Some(engine_label.to_owned()),
                notice: None,
            };
            if let Some((db, job_id)) = &job {
                db.complete_download_job(job_id, &result.sha256, result.bytes)
                    .await?;
            }
            progress(ProgressEvent::done(serde_json::to_value(&result)?));
            return Ok(result);
        }
    }

    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .context("create model directory")?;
    }
    tokio::fs::create_dir_all(downloads_dir(data_dir))
        .await
        .context("create downloads directory")?;

    let partial = partial_path(data_dir, &request.repo_id, &request.filename);
    let existing = if partial.is_file() {
        tokio::fs::metadata(&partial).await?.len()
    } else {
        0
    };
    if existing > 0 && looks_like_lfs_pointer(&partial).await {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    let existing = if partial.is_file() {
        tokio::fs::metadata(&partial).await?.len()
    } else {
        0
    };
    let resumed = existing > 0;
    progress(ProgressEvent::phase(
        "start",
        if resumed {
            format!("Resuming download of {}", request.filename)
        } else {
            format!("Downloading {}", request.filename)
        },
    ));
    if let Some((db, job_id)) = &job {
        db.start_download_job(job_id).await?;
    }
    let url = resolve_url(&request.repo_id, &request.revision, &request.filename);
    let make_gguf_request = |range_from: u64| {
        let mut builder = hf_auth::apply_auth(
            client.get(&url).header(
                "user-agent",
                format!("brazier/{}", env!("CARGO_PKG_VERSION")),
            ),
            data_dir,
        );
        if range_from > 0 {
            builder = builder.header("range", format!("bytes={range_from}-"));
        }
        builder
    };

    let mut existing = existing;
    let mut already_complete = false;
    let mut response = send_with_connect_timeout(
        make_gguf_request(existing),
        "start Hugging Face download",
        cancel.as_deref(),
    )
    .await?;
    if response.status().as_u16() == 416 && existing > 0 {
        if parse_content_range_total(&response) == Some(existing)
            && !looks_like_lfs_pointer(&partial).await
        {
            already_complete = true;
        } else {
            let _ = tokio::fs::remove_file(&partial).await;
            existing = 0;
            response = send_with_connect_timeout(
                make_gguf_request(0),
                "restart Hugging Face download",
                cancel.as_deref(),
            )
            .await?;
        }
    }
    let written = if already_complete {
        progress(ProgressEvent::download(existing, Some(existing)));
        existing
    } else {
        let status = response.status();
        if status.as_u16() == 416 {
            anyhow::bail!("server rejected resume range; delete the partial and retry");
        }
        if !(status.is_success() || status.as_u16() == 206) {
            let body = response.text().await.unwrap_or_default();
            if status.as_u16() == 401 || status.as_u16() == 403 {
                if hf_auth::load_token(data_dir).is_none() {
                    anyhow::bail!(
                        "Hugging Face rejected the download ({status}). This model may be gated — add a Hugging Face token in Manage → Download models, accept the model license on the Hub, and retry."
                    );
                }
                anyhow::bail!(
                    "Hugging Face rejected the download ({status}). Confirm your token can access {} and that you accepted the model license on the Hub.",
                    request.repo_id
                );
            }
            anyhow::bail!("Hugging Face download failed ({status}): {body}");
        }

        let total = content_length_total(&response, existing, status.as_u16() == 206);
        let append = status.as_u16() == 206 && existing > 0;
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&partial)
            .await
            .context("open partial download")?;
        if append {
            file.seek(std::io::SeekFrom::End(0)).await?;
        }

        let mut stream = response.bytes_stream();
        let mut written = if append { existing } else { 0 };
        let mut last_emit = 0_u64;
        progress(ProgressEvent::download(written, total));
        loop {
            let chunk = match next_chunk(&mut stream, written, cancel.as_deref()).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    let _ = file.flush().await;
                    drop(file);
                    if cancel.as_deref().and_then(StopFlag::reason) == Some(StopReason::Cancel) {
                        let _ = tokio::fs::remove_file(&partial).await;
                    }
                    return Err(error);
                }
            };
            if let Some(reason) = cancel.as_ref().and_then(|flag| flag.reason()) {
                // Flush before letting go so a paused transfer resumes from every
                // byte it actually received; only a cancel discards the partial.
                let _ = file.flush().await;
                drop(file);
                if reason == StopReason::Cancel {
                    let _ = tokio::fs::remove_file(&partial).await;
                    anyhow::bail!("download cancelled");
                }
                anyhow::bail!("download paused");
            }
            file.write_all(&chunk)
                .await
                .context("write download chunk")?;
            written += chunk.len() as u64;
            if written.saturating_sub(last_emit) >= 256 * 1024 || total == Some(written) {
                progress(ProgressEvent::download(written, total));
                if let Some((db, job_id)) = &job {
                    let _ = db
                        .update_download_job_progress(job_id, written, total)
                        .await;
                }
                last_emit = written;
            }
        }
        progress(ProgressEvent::download(written, total.or(Some(written))));
        file.flush().await?;
        drop(file);

        if looks_like_lfs_pointer(&partial).await {
            let _ = tokio::fs::remove_file(&partial).await;
            anyhow::bail!(
                "downloaded an LFS pointer for {} instead of the real file. Authenticate with a Hugging Face token that has access to {}.",
                request.filename,
                request.repo_id
            );
        }
        if let Some(expected) = total
            && written != expected
        {
            anyhow::bail!(
                "download of {} ended prematurely at {} of {} bytes — resume to finish",
                request.filename,
                written,
                expected
            );
        }
        ensure_partial_is_ours(&partial, &request.filename, written).await?;
        written
    };

    progress(ProgressEvent::phase("hash", "Verifying SHA-256"));
    let sha256 = hash_file(&partial).await?;
    if let Some(expected) = expected_file_sha256(client, data_dir, &request).await
        && expected != sha256
    {
        let _ = tokio::fs::remove_file(&partial).await;
        anyhow::bail!(
            "{} failed its checksum (expected SHA-256 {expected}, got {sha256}). The corrupt copy was removed; retry to download it again.",
            request.filename
        );
    }
    match cancel.as_deref().and_then(StopFlag::reason) {
        Some(StopReason::Cancel) => {
            let _ = tokio::fs::remove_file(&partial).await;
            anyhow::bail!("download cancelled");
        }
        Some(StopReason::Pause) => anyhow::bail!("download paused"),
        None => {}
    }
    promote_partial(&partial, &destination)
        .await
        .context("promote partial download")?;
    let model_id = installed_download_model_id(data_dir, &destination, &request)?;
    let result = DownloadResult {
        model_id,
        path: destination.display().to_string(),
        bytes: written,
        sha256,
        resumed,
        engine: Some(engine_label.to_owned()),
        notice: None,
    };
    if let Some((db, job_id)) = &job {
        db.complete_download_job(job_id, &result.sha256, result.bytes)
            .await?;
    }
    progress(ProgressEvent::done(serde_json::to_value(&result)?));
    Ok(result)
}

/// Fail when the partial holds other bytes than this transfer wrote.
///
/// Two downloads of one file share its partial. Without a checksum from the
/// Hub only the byte counter would be checked, and a file both wrote to would
/// be promoted as a model.
async fn ensure_partial_is_ours(
    partial: &Path,
    filename: &str,
    written: u64,
) -> anyhow::Result<()> {
    let on_disk = tokio::fs::metadata(partial)
        .await
        .context("read partial download size")?
        .len();
    if on_disk != written {
        let _ = tokio::fs::remove_file(partial).await;
        anyhow::bail!(
            "{filename} changed on disk while it downloaded ({on_disk} bytes on disk, {written} received); another download of the same file may have been running. The partial was removed; retry to download it again."
        );
    }
    Ok(())
}

/// The Hub's LFS SHA-256 for a single file. `None` when the Hub has no LFS
/// hash for it or cannot be reached, in which case only the size was checked.
async fn expected_file_sha256(
    client: &reqwest::Client,
    data_dir: &Path,
    request: &DownloadRequest,
) -> Option<String> {
    let paths = [request.filename.clone()];
    let lookup = crate::hf::paths_info(
        client,
        data_dir,
        &request.repo_id,
        &request.revision,
        &paths,
    );
    match tokio::time::timeout(Duration::from_secs(45), lookup)
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("checksum lookup timed out")))
    {
        Ok(files) => files
            .into_iter()
            .find(|file| file.path == request.filename)
            .and_then(|file| file.sha256),
        Err(error) => {
            tracing::warn!(%error, repo = %request.repo_id, file = %request.filename, "could not fetch expected checksum");
            None
        }
    }
}

fn content_length_total(
    response: &reqwest::Response,
    existing: u64,
    is_partial: bool,
) -> Option<u64> {
    if is_partial
        && let Some(range) = response.headers().get(reqwest::header::CONTENT_RANGE)
        && let Ok(value) = range.to_str()
        && let Some(total) = value.rsplit('/').next()
        && let Ok(total) = total.parse::<u64>()
    {
        return Some(total);
    }
    response.content_length().map(|length| {
        if is_partial {
            existing + length
        } else {
            length
        }
    })
}

pub(crate) async fn hash_file(path: &Path) -> anyhow::Result<String> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path)
        .await
        .context("open file for hashing")?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .context("read file for hashing")?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn sha256_matches(path: &Path, expected: Option<&str>) -> anyhow::Result<bool> {
    match expected {
        Some(expected) => Ok(hash_file(path).await? == expected),
        None => Ok(true),
    }
}

/// Hash bytes (used by tests and small fixture writes).
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// True when a file looks like a Git LFS pointer (tiny text) rather than real weights.
async fn looks_like_lfs_pointer(path: &Path) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let mut buf = vec![0_u8; 80];
    let Ok(read) = file.read(&mut buf).await else {
        return false;
    };
    std::str::from_utf8(&buf[..read])
        .map(|text| text.starts_with("version https://git-lfs.github.com/spec/v1"))
        .unwrap_or(false)
}

/// Whether an on-disk file matches the Hub's expected size, when available.
fn size_matches_expected(actual: u64, expected: Option<u64>) -> bool {
    // A known size of zero is a real empty file (snapshots carry empty
    // `.json`/`.txt` placeholders); only an unknown size falls back to
    // "received something".
    let Some(expected) = expected else {
        return actual > 0;
    };
    // The Hub tree API reports the exact byte count. Do not accept a partially
    // downloaded file as complete just because it is close in size.
    actual == expected
}

/// Optional multi-file progress context so UI shows overall snapshot progress,
/// not 100% of the current small file only.
#[derive(Clone, Copy)]
struct SnapshotProgressCtx<'a> {
    completed_before: u64,
    overall_total: Option<u64>,
    file_index: usize,
    file_count: usize,
    file_path: &'a str,
}

struct FileDownload<'a> {
    client: &'a reqwest::Client,
    data_dir: &'a Path,
    repo_id: &'a str,
    revision: &'a str,
    filename: &'a str,
    source_url: Option<&'a str>,
    destination: &'a Path,
    job: Option<(&'a Database, &'a str)>,
    cancel: Option<&'a Arc<StopFlag>>,
    expected_size: Option<u64>,
    expected_sha256: Option<&'a str>,
    snapshot: Option<SnapshotProgressCtx<'a>>,
}

fn emit_file_download_progress(
    progress: &mut ProgressCallback,
    snapshot: Option<SnapshotProgressCtx<'_>>,
    file_bytes: u64,
    file_total: Option<u64>,
    job: Option<(&Database, &str)>,
) {
    if let Some(ctx) = snapshot {
        let overall_bytes = ctx.completed_before.saturating_add(file_bytes);
        let mut event = ProgressEvent::download(overall_bytes, ctx.overall_total.or(file_total));
        let file_pct = file_total
            .filter(|total| *total > 0)
            .map(|total| ((file_bytes as f64 / total as f64) * 100.0).round() as u64)
            .unwrap_or(0);
        event.message = Some(format!(
            "File {}/{} · {} · {}{}",
            ctx.file_index + 1,
            ctx.file_count,
            ctx.file_path,
            format_bytes_short(file_bytes),
            file_total
                .map(|total| format!(" / {} (file {file_pct}%)", format_bytes_short(total)))
                .unwrap_or_default()
        ));
        progress(event);
        if let Some((db, job_id)) = job {
            // Fire-and-forget progress for queue jobs (best-effort).
            let db = db.clone();
            let job_id = job_id.to_owned();
            tokio::spawn(async move {
                let _ = db
                    .update_download_job_progress(&job_id, overall_bytes, ctx.overall_total)
                    .await;
            });
        }
    } else {
        progress(ProgressEvent::download(file_bytes, file_total));
        if let Some((db, job_id)) = job {
            let db = db.clone();
            let job_id = job_id.to_owned();
            tokio::spawn(async move {
                let _ = db
                    .update_download_job_progress(&job_id, file_bytes, file_total)
                    .await;
            });
        }
    }
}

fn format_bytes_short(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.2} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

async fn download_file_to_with_opts(
    request: FileDownload<'_>,
    progress: &mut ProgressCallback,
) -> anyhow::Result<u64> {
    let partial = partial_path(request.data_dir, request.repo_id, request.filename);
    download_file_to_partial(request, progress, partial).await
}

pub(crate) fn recipe_partial_path(data_dir: &Path, sha256: &str) -> PathBuf {
    downloads_dir(data_dir).join(format!("catalog-{sha256}.partial"))
}

pub(crate) async fn download_recipe_file(
    client: &reqwest::Client,
    data_dir: &Path,
    file: &crate::extensions::catalog::File,
    destination: &Path,
    db: &Database,
    job: &str,
    cancel: &Arc<StopFlag>,
) -> anyhow::Result<u64> {
    let partial = recipe_partial_path(data_dir, &file.artifact.sha256);
    download_file_to_partial(
        FileDownload {
            client,
            data_dir,
            repo_id: &file.repo,
            revision: &file.revision,
            filename: &file.path,
            source_url: None,
            destination,
            job: Some((db, job)),
            cancel: Some(cancel),
            expected_size: Some(file.artifact.size),
            expected_sha256: Some(&file.artifact.sha256),
            snapshot: None,
        },
        &mut noop_progress(),
        partial,
    )
    .await
}

async fn download_file_to_partial(
    request: FileDownload<'_>,
    progress: &mut ProgressCallback,
    partial: PathBuf,
) -> anyhow::Result<u64> {
    let FileDownload {
        client,
        data_dir,
        repo_id,
        revision,
        filename,
        source_url,
        destination,
        job,
        cancel,
        expected_size,
        expected_sha256,
        snapshot,
    } = request;
    if destination.is_file() {
        let len = tokio::fs::metadata(destination).await?.len();
        let pointer = looks_like_lfs_pointer(destination).await;
        if !pointer && size_matches_expected(len, expected_size) {
            let checksum_matches = if expected_sha256.is_some() {
                let message = format!("Verifying {filename}");
                progress(ProgressEvent::phase("hash", message.clone()));
                note_job_message(job, &message);
                sha256_matches(destination, expected_sha256).await?
            } else {
                true
            };
            if checksum_matches {
                if let Some(ctx) = snapshot {
                    emit_file_download_progress(
                        progress,
                        Some(ctx),
                        len,
                        expected_size.or(Some(len)),
                        job,
                    );
                }
                return Ok(len);
            }
        }
        // Stale LFS pointer, truncated copy, or complete-but-corrupt file.
        let _ = tokio::fs::remove_file(destination).await;
    }
    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .context("create model directory")?;
    }
    tokio::fs::create_dir_all(downloads_dir(data_dir))
        .await
        .context("create downloads directory")?;

    let existing = if partial.is_file() {
        tokio::fs::metadata(&partial).await?.len()
    } else {
        0
    };
    // Partial that is already "complete" for expected size may still be an LFS pointer.
    if existing > 0 && looks_like_lfs_pointer(&partial).await {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    let existing = if partial.is_file() {
        tokio::fs::metadata(&partial).await?.len()
    } else {
        0
    };
    if let Some(expected) = expected_size.filter(|size| *size > 0) {
        if existing == expected && !looks_like_lfs_pointer(&partial).await {
            let checksum_matches = if expected_sha256.is_some() {
                let message = format!("Verifying {filename}");
                progress(ProgressEvent::phase("hash", message.clone()));
                note_job_message(job, &message);
                sha256_matches(&partial, expected_sha256).await?
            } else {
                true
            };
            if checksum_matches {
                // A previous attempt may have finished writing this file but
                // been interrupted before the final rename.
                promote_partial(&partial, destination)
                    .await
                    .context("promote completed partial download")?;
                emit_file_download_progress(progress, snapshot, existing, Some(expected), job);
                return Ok(existing);
            }
            let _ = tokio::fs::remove_file(&partial).await;
        }
        if existing > expected {
            // A partial from a different revision cannot be safely resumed.
            let _ = tokio::fs::remove_file(&partial).await;
        }
    }
    let existing = if partial.is_file() {
        tokio::fs::metadata(&partial).await?.len()
    } else {
        0
    };
    progress(ProgressEvent::phase(
        "start",
        if existing > 0 {
            format!("Resuming download of {filename}")
        } else {
            format!("Downloading {filename}")
        },
    ));
    let url = source_url
        .map(str::to_owned)
        .unwrap_or_else(|| resolve_url(repo_id, revision, filename));
    let make_file_request = |range_from: u64| {
        let request = client.get(&url).header(
            "user-agent",
            format!("brazier/{}", env!("CARGO_PKG_VERSION")),
        );
        // Hugging Face credentials must never accompany an explicitly configured
        // third-party source (such as an upstream GitHub release).
        let mut builder = if source_url.is_some() {
            request
        } else {
            hf_auth::apply_auth(request, data_dir)
        };
        if range_from > 0 {
            builder = builder.header("range", format!("bytes={range_from}-"));
        }
        builder
    };

    let cancel_flag = cancel.map(Arc::as_ref);
    let mut existing = existing;
    let mut already_complete = false;
    let start_what = if source_url.is_some() {
        "start download"
    } else {
        "start Hugging Face download"
    };
    let restart_what = if source_url.is_some() {
        "restart download"
    } else {
        "restart Hugging Face download"
    };
    let mut response =
        send_with_connect_timeout(make_file_request(existing), start_what, cancel_flag).await?;
    if response.status().as_u16() == 416 && existing > 0 {
        if parse_content_range_total(&response) == Some(existing)
            && !looks_like_lfs_pointer(&partial).await
        {
            already_complete = true;
        } else {
            let _ = tokio::fs::remove_file(&partial).await;
            existing = 0;
            response =
                send_with_connect_timeout(make_file_request(0), restart_what, cancel_flag).await?;
        }
    }

    let (written, total) = if already_complete {
        emit_file_download_progress(progress, snapshot, existing, Some(existing), job);
        (existing, Some(existing))
    } else {
        let status = response.status();
        if status.as_u16() == 416 {
            anyhow::bail!("server rejected resume range; delete the partial and retry");
        }
        if !(status.is_success() || status.as_u16() == 206) {
            let body = response.text().await.unwrap_or_default();
            if source_url.is_some() {
                anyhow::bail!("download failed ({status}): {body}");
            }
            if status.as_u16() == 401 || status.as_u16() == 403 {
                if hf_auth::load_token(data_dir).is_none() {
                    anyhow::bail!(
                        "Hugging Face rejected the download ({status}). This model may be gated — add a Hugging Face token in Manage → Download models, accept the model license on the Hub, and retry."
                    );
                }
                anyhow::bail!(
                    "Hugging Face rejected the download ({status}). Confirm your token can access {repo_id} and that you accepted the model license on the Hub."
                );
            }
            anyhow::bail!("Hugging Face download failed ({status}): {body}");
        }

        let total =
            content_length_total(&response, existing, status.as_u16() == 206).or(expected_size);
        let append = status.as_u16() == 206 && existing > 0;
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&partial)
            .await
            .context("open partial download")?;
        if append {
            file.seek(std::io::SeekFrom::End(0)).await?;
        }

        let mut stream = response.bytes_stream();
        let mut written = if append { existing } else { 0 };
        let mut last_emit = 0_u64;
        emit_file_download_progress(progress, snapshot, written, total, job);
        loop {
            let chunk = match next_chunk(&mut stream, written, cancel_flag).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    let _ = file.flush().await;
                    drop(file);
                    if cancel_flag.and_then(StopFlag::reason) == Some(StopReason::Cancel) {
                        let _ = tokio::fs::remove_file(&partial).await;
                    }
                    return Err(error);
                }
            };
            if let Some(reason) = cancel.and_then(|flag| flag.reason()) {
                let _ = file.flush().await;
                drop(file);
                if reason == StopReason::Cancel {
                    let _ = tokio::fs::remove_file(&partial).await;
                    anyhow::bail!("download cancelled");
                }
                anyhow::bail!("download paused");
            }
            file.write_all(&chunk)
                .await
                .context("write download chunk")?;
            written += chunk.len() as u64;
            if written.saturating_sub(last_emit) >= 256 * 1024 || total == Some(written) {
                emit_file_download_progress(progress, snapshot, written, total, job);
                last_emit = written;
            }
        }
        emit_file_download_progress(progress, snapshot, written, total.or(Some(written)), job);
        file.flush().await?;
        drop(file);
        ensure_partial_is_ours(&partial, filename, written).await?;
        (written, total)
    };

    if looks_like_lfs_pointer(&partial).await {
        let _ = tokio::fs::remove_file(&partial).await;
        anyhow::bail!(
            "downloaded an LFS pointer for {filename} instead of the real file. \
             Authenticate with a Hugging Face token that has access to {repo_id}."
        );
    }
    let expected = expected_size.or(total);
    if !size_matches_expected(written, expected) {
        if expected.is_some_and(|exp| written > exp) {
            // Only discard oversized partials; keep truncated partials so resume continues.
            let _ = tokio::fs::remove_file(&partial).await;
        }
        anyhow::bail!(
            "download of {filename} finished at {} bytes but ~{} were expected — resume to finish",
            written,
            expected.unwrap_or(0)
        );
    }
    if let Some(expected) = expected_sha256 {
        let message = format!("Verifying {filename}");
        progress(ProgressEvent::phase("hash", message.clone()));
        note_job_message(job, &message);
        let actual = hash_file(&partial).await?;
        if actual != expected {
            let _ = tokio::fs::remove_file(&partial).await;
            anyhow::bail!(
                "download of {filename} failed SHA-256 verification (expected {expected}, got {actual})"
            );
        }
    }

    promote_partial(&partial, destination)
        .await
        .context("promote partial download")?;
    Ok(written)
}

/// Move a finished partial into place.
///
/// Partials live in the data directory, but a destination can be on another
/// filesystem (a projector beside a model in an extra library folder), where
/// `rename` fails with EXDEV every time and a retry only reaches the same
/// rename again. Across devices the bytes are copied to a temporary file in the
/// destination directory and renamed there, so a reader never sees half a file.
pub(crate) async fn promote_partial(from: &Path, to: &Path) -> std::io::Result<()> {
    match tokio::fs::rename(from, to).await {
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
        other => return other,
    }
    let (Some(directory), Some(name)) = (to.parent(), to.file_name()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "download destination has no parent directory",
        ));
    };
    let mut staging_name = std::ffi::OsString::from(".");
    staging_name.push(name);
    staging_name.push(".brazier-promote");
    let staging = directory.join(staging_name);
    let copied = async {
        tokio::fs::copy(from, &staging).await?;
        OpenOptions::new()
            .write(true)
            .open(&staging)
            .await?
            .sync_all()
            .await?;
        tokio::fs::rename(&staging, to).await
    }
    .await;
    if let Err(error) = copied {
        let _ = tokio::fs::remove_file(&staging).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::remove_file(from).await {
        // The file is installed; a stale partial only costs disk space.
        tracing::warn!(%error, partial = %from.display(), "could not remove promoted partial");
    }
    Ok(())
}

fn note_job_message(job: Option<(&Database, &str)>, message: &str) {
    let Some((db, job_id)) = job else {
        return;
    };
    let db = db.clone();
    let job_id = job_id.to_owned();
    let message = message.to_owned();
    tokio::spawn(async move {
        let _ = db.update_download_job_message(&job_id, &message).await;
    });
}

/// Download one file from an already-resolved https URL.
///
/// Hugging Face credentials are not sent. The caller owns the URL allowlist;
/// this only fetches, resumes, and checks the expected size and SHA-256.
#[allow(clippy::too_many_arguments)]
pub async fn download_external_file(
    client: &reqwest::Client,
    data_dir: &Path,
    partial_id: &str,
    filename: &str,
    url: &str,
    destination: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<u64> {
    let job_ref = job.as_ref().map(|(db, id)| (db, id.as_str()));
    let mut progress: crate::progress::ProgressCallback = Box::new(|_| {});
    download_file_to_with_opts(
        FileDownload {
            client,
            data_dir,
            repo_id: partial_id,
            revision: "managed",
            filename,
            source_url: Some(url),
            destination,
            job: job_ref,
            cancel: cancel.as_ref(),
            expected_size,
            expected_sha256,
            snapshot: None,
        },
        &mut progress,
    )
    .await
}

/// Mark a snapshot directory unfinished before its first file lands.
///
/// Files are promoted into the model directory as each one completes, so
/// without the marker a half-downloaded snapshot is listed as installed. A
/// directory that already holds a complete model is left unmarked: it stays
/// usable while it is refreshed, and a cancel must not delete it.
pub(crate) async fn begin_mlx_snapshot(root: &Path) -> anyhow::Result<()> {
    if models_store::directory_is_mlx_model(root) {
        return Ok(());
    }
    tokio::fs::create_dir_all(root)
        .await
        .context("create model directory")?;
    tokio::fs::write(root.join(models_store::INCOMPLETE_SNAPSHOT_MARKER), b"")
        .await
        .context("mark model directory incomplete")
}

/// Download the files required for a local MLX model snapshot.
pub async fn download_mlx_snapshot_with_progress(
    client: &reqwest::Client,
    data_dir: &Path,
    request: MlxDownloadRequest,
    mut progress: ProgressCallback,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<DownloadResult> {
    validate_repo_id(&request.repo_id)?;
    anyhow::ensure!(
        !request.revision.is_empty()
            && request.revision.len() <= 200
            && request
                .revision
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')),
        "invalid revision"
    );
    let requested = MlxKind::from_engine_id(&request.engine)
        .ok_or_else(|| anyhow::anyhow!("unsupported MLX engine `{}`", request.engine))?;
    let files =
        crate::hf::list_mlx_snapshot_files(client, data_dir, &request.repo_id, &request.revision)
            .await?;
    anyhow::ensure!(
        !files.is_empty(),
        "no MLX snapshot files were found for {}",
        request.repo_id
    );
    progress(ProgressEvent::phase(
        "start",
        format!(
            "Downloading {} MLX files for {}",
            files.len(),
            request.repo_id
        ),
    ));
    if let Some((db, job_id)) = &job {
        db.start_download_job(job_id).await?;
    }
    let root = models_store::mlx_download_root(data_dir, &request.repo_id)?;
    begin_mlx_snapshot(&root).await?;
    let overall_total = files.iter().try_fold(0_u64, |total, file| {
        file.size.and_then(|size| total.checked_add(size))
    });
    let mut total_bytes = 0_u64;
    for (index, file) in files.iter().enumerate() {
        if cancel.as_ref().is_some_and(|flag| flag.should_stop()) {
            anyhow::bail!("download cancelled");
        }
        progress(ProgressEvent::phase(
            "download",
            format!("Fetching {} ({}/{})", file.path, index + 1, files.len()),
        ));
        let destination = mlx_download_destination(data_dir, &request.repo_id, &file.path)?;
        let bytes = download_file_to_with_opts(
            FileDownload {
                client,
                data_dir,
                repo_id: &request.repo_id,
                revision: &request.revision,
                filename: &file.path,
                source_url: None,
                destination: &destination,
                job: job.as_ref().map(|(db, id)| (db, id.as_str())),
                cancel: cancel.as_ref(),
                expected_size: file.size,
                expected_sha256: file.sha256.as_deref(),
                snapshot: Some(SnapshotProgressCtx {
                    completed_before: total_bytes,
                    overall_total,
                    file_index: index,
                    file_count: files.len(),
                    file_path: &file.path,
                }),
            },
            &mut progress,
        )
        .await?;
        total_bytes += bytes;
    }
    match tokio::fs::remove_file(root.join(models_store::INCOMPLETE_SNAPSHOT_MARKER)).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).context("mark model directory complete");
        }
        _ => {}
    }
    let detected = models_store::detect_mlx_kind(&root);
    let notice = if detected != requested {
        Some(format!(
            "This model is {} (you selected {}). It was saved for {}.",
            detected.engine_id(),
            requested.engine_id(),
            detected.engine_id()
        ))
    } else {
        None
    };
    if let Some(message) = &notice {
        progress(ProgressEvent::phase("warning", message.clone()));
    }
    let model_id = mlx_model_id(detected, &request.repo_id)?;
    let sha256 = snapshot_manifest_sha256(&files);
    let result = DownloadResult {
        model_id: model_id.clone(),
        path: root.display().to_string(),
        bytes: total_bytes,
        sha256,
        resumed: false,
        engine: Some(detected.engine_id().to_owned()),
        notice,
    };
    if let Some((db, job_id)) = &job {
        db.complete_download_job(job_id, &result.sha256, result.bytes)
            .await?;
    }
    progress(ProgressEvent::done(serde_json::to_value(&result)?));
    Ok(result)
}

/// Download a Hugging Face transformers snapshot for streaming ASR.
pub async fn download_streaming_asr_snapshot_with_progress(
    client: &reqwest::Client,
    data_dir: &Path,
    request: MlxDownloadRequest,
    mut progress: ProgressCallback,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<DownloadResult> {
    validate_repo_id(&request.repo_id)?;
    anyhow::ensure!(
        request.engine == streaming_asr::ENGINE,
        "unsupported streaming ASR engine `{}`",
        request.engine
    );
    anyhow::ensure!(
        !request.revision.is_empty()
            && request.revision.len() <= 200
            && request
                .revision
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')),
        "invalid revision"
    );
    let files =
        crate::hf::list_mlx_snapshot_files(client, data_dir, &request.repo_id, &request.revision)
            .await?;
    anyhow::ensure!(
        !files.is_empty(),
        "no streaming ASR snapshot files were found for {}",
        request.repo_id
    );
    progress(ProgressEvent::phase(
        "start",
        format!(
            "Downloading {} streaming ASR files for {}",
            files.len(),
            request.repo_id
        ),
    ));
    if let Some((db, job_id)) = &job {
        db.start_download_job(job_id).await?;
    }
    let overall_total = files.iter().try_fold(0_u64, |total, file| {
        file.size.and_then(|size| total.checked_add(size))
    });
    let mut total_bytes = 0_u64;
    for (index, file) in files.iter().enumerate() {
        if cancel.as_ref().is_some_and(|flag| flag.should_stop()) {
            anyhow::bail!("download cancelled");
        }
        progress(ProgressEvent::phase(
            "download",
            format!("Fetching {} ({}/{})", file.path, index + 1, files.len()),
        ));
        let destination =
            streaming_asr::download_destination(data_dir, &request.repo_id, &file.path)?;
        let bytes = download_file_to_with_opts(
            FileDownload {
                client,
                data_dir,
                repo_id: &request.repo_id,
                revision: &request.revision,
                filename: &file.path,
                source_url: None,
                destination: &destination,
                job: job.as_ref().map(|(db, id)| (db, id.as_str())),
                cancel: cancel.as_ref(),
                expected_size: file.size,
                expected_sha256: file.sha256.as_deref(),
                snapshot: Some(SnapshotProgressCtx {
                    completed_before: total_bytes,
                    overall_total,
                    file_index: index,
                    file_count: files.len(),
                    file_path: &file.path,
                }),
            },
            &mut progress,
        )
        .await?;
        total_bytes += bytes;
    }
    let root = streaming_asr::download_root(data_dir, &request.repo_id)?;
    anyhow::ensure!(
        streaming_asr::directory_is_streaming_asr_model(&root),
        "downloaded snapshot does not look like a streaming ASR model"
    );
    let model_id = streaming_asr::model_id_for_repo(&request.repo_id)?;
    let sha256 = snapshot_manifest_sha256(&files);
    let result = DownloadResult {
        model_id: model_id.clone(),
        path: root.display().to_string(),
        bytes: total_bytes,
        sha256,
        resumed: false,
        engine: Some(streaming_asr::ENGINE.to_owned()),
        notice: None,
    };
    if let Some((db, job_id)) = &job {
        db.complete_download_job(job_id, &result.sha256, result.bytes)
            .await?;
    }
    progress(ProgressEvent::done(serde_json::to_value(&result)?));
    Ok(result)
}

/// Install a curated stable-diffusion.cpp bundle: every component file plus
/// the manifest that binds them to sd-cli flags.
///
/// Components come from several repositories — a Flux install pulls its VAE
/// and both text encoders from two other repos — so files are fetched
/// individually rather than as one snapshot, and the manifest is written last
/// so a cancelled install leaves nothing the model list would pick up.
/// Download one LoRA or ControlNet file into the adapter library.
///
/// A single file rather than a snapshot: adapters are published one weight file
/// per variant, and pulling the whole repository would fetch every variant of
/// something meant to be a few hundred megabytes.
pub struct AdapterDownload<'a> {
    pub data_dir: &'a Path,
    pub kind: crate::adapters::AdapterKind,
    pub repo_id: &'a str,
    pub revision: &'a str,
    pub filename: &'a str,
    pub cancel: Option<Arc<StopFlag>>,
}

pub async fn download_adapter_with_progress(
    client: &reqwest::Client,
    request: AdapterDownload<'_>,
    mut progress: ProgressCallback,
) -> anyhow::Result<DownloadResult> {
    let AdapterDownload {
        data_dir,
        kind,
        repo_id,
        revision,
        filename,
        cancel,
    } = request;
    validate_repo_id(repo_id)?;
    anyhow::ensure!(
        !revision.is_empty()
            && revision.len() <= 200
            && revision
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')),
        "invalid revision"
    );
    let destination = crate::adapters::download_destination(data_dir, kind, repo_id, filename)?;
    progress(ProgressEvent::phase(
        "start",
        format!("Downloading {filename} from {repo_id}"),
    ));
    let expected =
        crate::hf::paths_info(client, data_dir, repo_id, revision, &[filename.to_owned()])
            .await
            .ok()
            .and_then(|infos| infos.into_iter().next());
    let bytes = download_file_to_with_opts(
        FileDownload {
            client,
            data_dir,
            repo_id,
            revision,
            filename,
            source_url: None,
            destination: &destination,
            job: None,
            cancel: cancel.as_ref(),
            expected_size: expected.as_ref().and_then(|info| info.size),
            expected_sha256: expected.as_ref().and_then(|info| info.sha256.as_deref()),
            snapshot: None,
        },
        &mut progress,
    )
    .await?;
    let sha256 = hash_file(&destination).await?;
    let result = DownloadResult {
        model_id: format!(
            "{}:{repo_id}/{}",
            kind.as_str(),
            destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
        path: destination.display().to_string(),
        bytes,
        sha256,
        resumed: false,
        engine: None,
        notice: None,
    };
    progress(ProgressEvent::done(serde_json::to_value(&result)?));
    Ok(result)
}

pub async fn install_sdcpp_bundle_with_progress(
    client: &reqwest::Client,
    data_dir: &Path,
    bundle: &crate::sdcpp_catalog::Bundle,
    mut progress: ProgressCallback,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<DownloadResult> {
    let dir = bundle.install_dir(data_dir)?;
    progress(ProgressEvent::phase(
        "start",
        format!(
            "Installing {} — {} files including text encoders",
            bundle.label,
            bundle.components.len()
        ),
    ));
    if let Some((db, job_id)) = &job {
        db.start_download_job(job_id).await?;
    }

    // Resolve real sizes from the Hub: the catalog's figures are estimates for
    // the install summary. LFS checksums catch complete files whose bytes are
    // wrong even when their length happens to match.
    let mut sizes: HashMap<(String, String), Option<u64>> = HashMap::new();
    let mut hashes: HashMap<(String, String), Option<String>> = HashMap::new();
    let mut metadata_repositories = HashSet::new();
    for component in &bundle.components {
        if let Some(source_url) = &component.source_url {
            let url = reqwest::Url::parse(source_url)
                .with_context(|| format!("invalid direct component URL for {}", component.role))?;
            anyhow::ensure!(
                url.scheme() == "https",
                "direct component URL must use HTTPS"
            );
            anyhow::ensure!(
                component.source_size.is_some() && component.source_sha256.is_some(),
                "direct component {} must pin its size and SHA-256",
                component.role
            );
            let key = (component.repo_id.clone(), component.path.clone());
            sizes.insert(key.clone(), component.source_size);
            hashes.insert(key, component.source_sha256.clone());
            continue;
        }
        validate_repo_id(&component.repo_id)?;
        // All paths in a repository are requested together. Apart from
        // avoiding duplicate API calls, this means a partial paths-info
        // response is handled consistently for every component.
        if !metadata_repositories.insert(component.repo_id.clone()) {
            continue;
        }
        let paths: Vec<String> = bundle
            .components
            .iter()
            .filter(|other| other.repo_id == component.repo_id)
            .map(|other| other.path.clone())
            .collect();
        // Metadata is useful for progress and integrity checks, but it must
        // not make an otherwise downloadable gated component impossible to
        // install. Some Hub repositories permit `resolve` with an accepted
        // token while refusing the paths-info endpoint. The actual download
        // below still verifies any metadata we were able to obtain and
        // surfaces the precise resolve error if the file is unavailable.
        let infos =
            match crate::hf::paths_info(client, data_dir, &component.repo_id, "main", &paths).await
            {
                Ok(infos) => infos,
                Err(error) => {
                    tracing::warn!(
                        repository = %component.repo_id,
                        error = %error,
                        "could not fetch Hugging Face file metadata; downloading without it"
                    );
                    continue;
                }
            };
        let missing: Vec<_> = paths
            .iter()
            .filter(|path| !infos.iter().any(|info| &info.path == *path))
            .collect();
        if !missing.is_empty() {
            // Gated repositories sometimes omit files from paths-info even
            // though an authenticated resolve request can download them. The
            // metadata is optional, so do not turn that into an install
            // failure; the actual transfer below reports access errors.
            tracing::warn!(
                repository = %component.repo_id,
                paths = ?missing,
                "Hugging Face metadata omitted bundle files; downloading without metadata"
            );
            continue;
        }
        for path in &paths {
            let info = infos
                .iter()
                .find(|info| &info.path == path)
                .expect("missing paths were checked above");
            let key = (component.repo_id.clone(), path.clone());
            sizes.insert(key.clone(), info.size);
            hashes.insert(key, info.sha256.clone());
        }
    }

    let overall_total = bundle
        .components
        .iter()
        .try_fold(0_u64, |total, component| {
            sizes
                .get(&(component.repo_id.clone(), component.path.clone()))
                .copied()
                .flatten()
                .and_then(|size| total.checked_add(size))
        });
    let mut total_bytes = 0_u64;
    let count = bundle.components.len();
    for (index, component) in bundle.components.iter().enumerate() {
        if cancel.as_ref().is_some_and(|flag| flag.should_stop()) {
            anyhow::bail!("install cancelled");
        }
        progress(ProgressEvent::phase(
            "download",
            format!("{} ({}/{})", component.role, index + 1, count),
        ));
        let destination = crate::sdcpp::component_destination(
            data_dir,
            bundle.modality,
            &bundle.key,
            component.file_name(),
        )?;
        let bytes = download_file_to_with_opts(
            FileDownload {
                client,
                data_dir,
                repo_id: &component.repo_id,
                revision: "main",
                filename: &component.path,
                source_url: component.source_url.as_deref(),
                destination: &destination,
                job: job.as_ref().map(|(db, id)| (db, id.as_str())),
                cancel: cancel.as_ref(),
                expected_size: sizes
                    .get(&(component.repo_id.clone(), component.path.clone()))
                    .copied()
                    .flatten(),
                expected_sha256: hashes
                    .get(&(component.repo_id.clone(), component.path.clone()))
                    .and_then(|hash| hash.as_deref()),
                snapshot: Some(SnapshotProgressCtx {
                    completed_before: total_bytes,
                    overall_total,
                    file_index: index,
                    file_count: count,
                    file_path: &component.path,
                }),
            },
            &mut progress,
        )
        .await?;
        total_bytes += bytes;
    }

    progress(ProgressEvent::phase(
        "verify",
        "Writing the sd-cli manifest",
    ));
    crate::sdcpp::write_manifest(&dir, &bundle.manifest()).await?;

    let result = DownloadResult {
        model_id: bundle.model_id(),
        path: dir.display().to_string(),
        bytes: total_bytes,
        sha256: bundle_manifest_sha256(bundle),
        resumed: false,
        engine: Some("stable-diffusion.cpp".to_owned()),
        notice: None,
    };
    if let Some((db, job_id)) = &job {
        db.complete_download_job(job_id, &result.sha256, result.bytes)
            .await?;
    }
    progress(ProgressEvent::done(serde_json::to_value(&result)?));
    Ok(result)
}

/// Stable identity for an installed bundle, derived from the exact component
/// list it was built from rather than from the downloaded bytes.
fn bundle_manifest_sha256(bundle: &crate::sdcpp_catalog::Bundle) -> String {
    let mut digest = Sha256::new();
    digest.update(b"brazier-sdcpp-bundle-v1\0");
    digest.update(bundle.id.as_bytes());
    for component in &bundle.components {
        digest.update(b"\0");
        digest.update(component.repo_id.as_bytes());
        digest.update(b"\0");
        digest.update(component.path.as_bytes());
    }
    hex::encode(digest.finalize())
}

/// Download a Hugging Face snapshot for a vLLM-Omni or Fish MLX voice model.
pub async fn download_voice_snapshot_with_progress(
    client: &reqwest::Client,
    data_dir: &Path,
    request: MlxDownloadRequest,
    mut progress: ProgressCallback,
    job: Option<(Database, String)>,
    cancel: Option<Arc<StopFlag>>,
) -> anyhow::Result<DownloadResult> {
    validate_repo_id(&request.repo_id)?;
    let is_vllm_omni = request.engine == crate::voice::ENGINE_VLLM_OMNI;
    let is_fish_mlx = request.engine == crate::voice::ENGINE_FISH_MLX;
    anyhow::ensure!(
        is_vllm_omni || is_fish_mlx,
        "unsupported voice snapshot engine `{}`",
        request.engine
    );
    anyhow::ensure!(
        !request.revision.is_empty()
            && request.revision.len() <= 200
            && request
                .revision
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')),
        "invalid revision"
    );
    let files = if is_fish_mlx {
        crate::hf::list_fish_mlx_snapshot_files(
            client,
            data_dir,
            &request.repo_id,
            &request.revision,
        )
        .await?
    } else {
        crate::hf::list_voice_snapshot_files(client, data_dir, &request.repo_id, &request.revision)
            .await?
    };
    anyhow::ensure!(
        !files.is_empty(),
        "no voice snapshot files were found for {}",
        request.repo_id
    );
    progress(ProgressEvent::phase(
        "start",
        format!(
            "Downloading {} voice files for {}",
            files.len(),
            request.repo_id
        ),
    ));
    if let Some((db, job_id)) = &job {
        db.start_download_job(job_id).await?;
    }
    let overall_total = files.iter().try_fold(0_u64, |total, file| {
        file.size.and_then(|size| total.checked_add(size))
    });
    let mut total_bytes = 0_u64;
    for (index, file) in files.iter().enumerate() {
        if cancel.as_ref().is_some_and(|flag| flag.should_stop()) {
            anyhow::bail!("download cancelled");
        }
        progress(ProgressEvent::phase(
            "download",
            format!("Fetching {} ({}/{})", file.path, index + 1, files.len()),
        ));
        let destination = if is_vllm_omni {
            crate::voice::vllm_omni_download_destination(data_dir, &request.repo_id, &file.path)?
        } else {
            crate::voice::fish_mlx_download_destination(data_dir, &request.repo_id, &file.path)?
        };
        let bytes = download_file_to_with_opts(
            FileDownload {
                client,
                data_dir,
                repo_id: &request.repo_id,
                revision: &request.revision,
                filename: &file.path,
                source_url: None,
                destination: &destination,
                job: job.as_ref().map(|(db, id)| (db, id.as_str())),
                cancel: cancel.as_ref(),
                expected_size: file.size,
                expected_sha256: file.sha256.as_deref(),
                snapshot: Some(SnapshotProgressCtx {
                    completed_before: total_bytes,
                    overall_total,
                    file_index: index,
                    file_count: files.len(),
                    file_path: &file.path,
                }),
            },
            &mut progress,
        )
        .await?;
        total_bytes += bytes;
    }
    let (root, model_id, engine) = if is_vllm_omni {
        (
            crate::voice::vllm_omni_download_root(data_dir, &request.repo_id)?,
            crate::voice::vllm_omni_model_id_for_repo(&request.repo_id)?,
            crate::voice::ENGINE_VLLM_OMNI,
        )
    } else {
        (
            crate::voice::fish_mlx_download_root(data_dir, &request.repo_id)?,
            crate::voice::fish_mlx_model_id_for_repo(&request.repo_id)?,
            crate::voice::ENGINE_FISH_MLX,
        )
    };
    progress(ProgressEvent::phase(
        "verify",
        format!("Finalizing verified {engine} snapshot"),
    ));
    let sha256 = snapshot_manifest_sha256(&files);
    let result = DownloadResult {
        model_id: model_id.clone(),
        path: root.display().to_string(),
        bytes: total_bytes,
        sha256,
        resumed: false,
        engine: Some(engine.to_owned()),
        notice: None,
    };
    if let Some((db, job_id)) = &job {
        db.complete_download_job(job_id, &result.sha256, result.bytes)
            .await?;
    }
    progress(ProgressEvent::done(serde_json::to_value(&result)?));
    Ok(result)
}

/// Stable identity for a verified snapshot without reading every model byte a
/// second time. Each LFS-backed file was checked against its Hub SHA-256 during
/// download, and the manifest binds the record to those exact objects.
fn snapshot_manifest_sha256(files: &[crate::hf::RepoFile]) -> String {
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_unstable_by(|left, right| left.path.cmp(&right.path));

    let mut digest = Sha256::new();
    digest.update(b"brazier-snapshot-manifest-v2\0");
    for file in ordered {
        digest.update(file.path.as_bytes());
        digest.update([0]);
        match file.size {
            Some(size) => {
                digest.update([1]);
                digest.update(size.to_le_bytes());
            }
            None => digest.update([0]),
        }
        match &file.sha256 {
            Some(sha256) => {
                digest.update([1]);
                digest.update(sha256.as_bytes());
            }
            None => digest.update([0]),
        }
    }
    hex::encode(digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolve_url_is_stable() {
        assert_eq!(
            resolve_url("unsloth/Tiny", "main", "model.gguf"),
            "https://huggingface.co/unsloth/Tiny/resolve/main/model.gguf"
        );
    }

    #[test]
    fn partial_path_is_flat_and_safe() {
        let dir = tempdir().unwrap();
        let path = partial_path(dir.path(), "acme/demo", "x.gguf");
        assert!(path.starts_with(downloads_dir(dir.path())));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains("acme__demo")
        );
    }

    /// Serve one canned HTTP response on a loopback port.
    async fn serve_once(response: &'static [u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let _ = socket.write_all(response).await;
            let _ = socket.shutdown().await;
        });
        format!("http://{address}/file")
    }

    /// When the Hub has no checksum only the byte counter was checked, so a
    /// partial that another transfer also wrote to was promoted as is.
    #[tokio::test]
    async fn a_partial_another_writer_touched_is_not_promoted() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempdir().unwrap();
        let destination = dir.path().join("model").join("weights.safetensors");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 8\r\nconnection: close\r\n\r\nfirst",
                )
                .await
                .unwrap();
            socket.flush().await.unwrap();
            let _ = resume_rx.await;
            let _ = socket.write_all(b"end").await;
            let _ = socket.shutdown().await;
        });
        let client = reqwest::Client::new();
        let partial = partial_path(dir.path(), "acme/demo", "weights.safetensors");
        let download = {
            let partial = partial.clone();
            async move {
                let mut progress: ProgressCallback = Box::new(|_| {});
                download_file_to_with_opts(
                    FileDownload {
                        client: &client,
                        data_dir: dir.path(),
                        repo_id: "acme/demo",
                        revision: "main",
                        filename: "weights.safetensors",
                        source_url: Some(&url),
                        destination: &destination,
                        job: None,
                        cancel: None,
                        expected_size: None,
                        expected_sha256: None,
                        snapshot: None,
                    },
                    &mut progress,
                )
                .await
                .map(|written| (written, destination.is_file(), partial.exists(), dir))
            }
        };
        let interfere = async {
            while std::fs::metadata(&partial)
                .map(|meta| meta.len())
                .unwrap_or(0)
                < 5
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let mut other = std::fs::OpenOptions::new()
                .append(true)
                .open(&partial)
                .unwrap();
            std::io::Write::write_all(&mut other, b"another writer's bytes").unwrap();
            resume_tx.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(download, interfere);
        let error =
            result.expect_err("a partial with bytes this transfer did not write was promoted");
        assert!(
            format!("{error:#}").contains("changed on disk"),
            "{error:#}"
        );
        assert!(!partial.exists(), "the corrupt partial was kept");
    }

    #[tokio::test]
    async fn an_empty_snapshot_file_installs_instead_of_failing_forever() {
        let dir = tempdir().unwrap();
        let destination = dir.path().join("model").join("added_tokens.txt");
        let url =
            serve_once(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
        let client = reqwest::Client::new();
        let request = || FileDownload {
            client: &client,
            data_dir: dir.path(),
            repo_id: "acme/demo",
            revision: "main",
            filename: "added_tokens.txt",
            source_url: Some(&url),
            destination: &destination,
            job: None,
            cancel: None,
            expected_size: Some(0),
            expected_sha256: None,
            snapshot: None,
        };
        let mut progress: ProgressCallback = Box::new(|_| {});
        let written = download_file_to_with_opts(request(), &mut progress)
            .await
            .expect("an empty file is a complete download");
        assert_eq!(written, 0);
        assert!(destination.is_file());

        // The listener is gone: a second pass must accept the file on disk.
        let again = download_file_to_with_opts(request(), &mut progress)
            .await
            .expect("an installed empty file is not re-downloaded");
        assert_eq!(again, 0);
    }

    #[test]
    fn snapshot_manifest_is_order_independent() {
        let files = vec![
            crate::hf::RepoFile {
                path: "weights/model.safetensors".into(),
                size: Some(42),
                sha256: Some("a".repeat(64)),
            },
            crate::hf::RepoFile {
                path: "config.json".into(),
                size: Some(7),
                sha256: None,
            },
        ];
        let reversed = vec![files[1].clone(), files[0].clone()];
        assert_eq!(
            snapshot_manifest_sha256(&files),
            snapshot_manifest_sha256(&reversed)
        );
    }

    #[tokio::test]
    async fn skips_redownload_when_file_exists() {
        let dir = tempdir().unwrap();
        let dest = download_destination(dir.path(), "acme/demo", "model.gguf").unwrap();
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"fixture-weights").unwrap();
        let client = reqwest::Client::new();
        let result = download_gguf(
            &client,
            dir.path(),
            DownloadRequest {
                repo_id: "acme/demo".into(),
                filename: "model.gguf".into(),
                revision: "main".into(),
                engine: "llama.cpp".into(),
                download_group: None,
                beside_model_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(result.model_id, "gguf:acme/demo/model.gguf");
        assert_eq!(result.bytes, 15);
        assert_eq!(result.sha256, sha256_hex(b"fixture-weights"));
        assert!(!result.resumed);
    }

    #[tokio::test]
    async fn beside_model_places_an_existing_projector_on_that_model() {
        let dir = tempdir().unwrap();
        let model = download_destination(dir.path(), "acme/vision", "model-q4.gguf").unwrap();
        let projector = model.parent().unwrap().join("mmproj-f16.gguf");
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        std::fs::write(&projector, b"projector-bytes").unwrap();
        let result = download_gguf(
            &reqwest::Client::new(),
            dir.path(),
            DownloadRequest {
                repo_id: "acme/vision".into(),
                filename: "mmproj-f16.gguf".into(),
                revision: "main".into(),
                engine: "llama.cpp".into(),
                download_group: None,
                beside_model_id: Some("gguf:acme/vision/model-q4.gguf".into()),
            },
        )
        .await
        .unwrap();
        assert_eq!(result.model_id, "gguf:acme/vision/model-q4.gguf");
        assert_eq!(result.bytes, b"projector-bytes".len() as u64);
        assert!(projector.is_file());
    }

    #[tokio::test]
    async fn beside_model_rejects_a_weight_file_before_any_download() {
        let dir = tempdir().unwrap();
        let model = download_destination(dir.path(), "acme/vision", "model-q4.gguf").unwrap();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        let error = download_gguf(
            &reqwest::Client::new(),
            dir.path(),
            DownloadRequest {
                repo_id: "acme/vision".into(),
                filename: "model-q8.gguf".into(),
                revision: "main".into(),
                engine: "llama.cpp".into(),
                download_group: None,
                beside_model_id: Some("gguf:acme/vision/model-q4.gguf".into()),
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("mmproj"), "{error}");
    }

    #[tokio::test]
    async fn a_cancelled_job_never_reaches_the_network() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .unwrap();
        let job = db
            .create_download_job("acme/demo", "model.gguf", "main")
            .await
            .unwrap();
        db.cancel_download_job(&job.id).await.unwrap();

        let error = download_gguf_with_progress(
            &reqwest::Client::new(),
            dir.path(),
            DownloadRequest {
                repo_id: "acme/demo".into(),
                filename: "model.gguf".into(),
                revision: "main".into(),
                engine: "llama.cpp".into(),
                download_group: None,
                beside_model_id: None,
            },
            noop_progress(),
            Some((db, job.id)),
            None,
        )
        .await
        .unwrap_err();

        assert!(
            error.to_string().contains("no longer queued or running"),
            "{error:#}"
        );
    }

    /// Partials live in the data directory, but a projector lands beside its
    /// model, which may be in a library folder on another disk.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_partial_is_promoted_onto_another_filesystem() {
        use std::os::unix::fs::MetadataExt;
        let source = tempdir().unwrap();
        let Ok(target) = tempfile::tempdir_in("/dev/shm") else {
            eprintln!("skipped: /dev/shm is not available");
            return;
        };
        let source_dev = std::fs::metadata(source.path()).unwrap().dev();
        if source_dev == std::fs::metadata(target.path()).unwrap().dev() {
            eprintln!("skipped: /dev/shm is on the same filesystem as the temp dir");
            return;
        }
        let partial = source.path().join("mmproj.gguf.partial");
        let destination = target.path().join("mmproj-f16.gguf");
        std::fs::write(&partial, b"projector-bytes").unwrap();

        promote_partial(&partial, &destination).await.unwrap();

        assert_eq!(std::fs::read(&destination).unwrap(), b"projector-bytes");
        assert!(!partial.exists(), "the source partial was left behind");
        let leftovers: Vec<_> = std::fs::read_dir(target.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name != "mmproj-f16.gguf")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn checksum_rejects_complete_file_with_wrong_bytes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        std::fs::write(&path, b"same-length-bad").unwrap();
        assert!(
            !sha256_matches(&path, Some(&sha256_hex(b"same-length-ok!")))
                .await
                .unwrap()
        );
        assert!(
            sha256_matches(&path, Some(&sha256_hex(b"same-length-bad")))
                .await
                .unwrap()
        );
    }
}
