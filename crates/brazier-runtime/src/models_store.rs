//! On-disk model layout and listing for GGUF and MLX weights.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    mlx::MlxKind,
    model_library,
    types::{ModelCapabilities, ModelDescriptor},
};

/// Content-keyed root for downloaded GGUF weights.
pub fn gguf_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("gguf")
}

/// Root for downloaded MLX model snapshots (`owner/repo` directories).
pub fn mlx_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("mlx")
}

/// Temporary directory for partial downloads.
pub fn downloads_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("downloads")
}

/// Stable model id for a GGUF file under the models root.
///
/// Format: `gguf:{repo_relative_path}` where path uses `/` separators.
pub fn model_id_for_path(gguf_root: &Path, file: &Path) -> anyhow::Result<String> {
    let relative = file
        .strip_prefix(gguf_root)
        .map_err(|_| anyhow::anyhow!("model path is outside the GGUF store"))?;
    let key = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    anyhow::ensure!(!key.is_empty(), "empty model key");
    anyhow::ensure!(!key.contains(".."), "model key must not contain '..'");
    Ok(format!("gguf:{key}"))
}

/// Resolve a local model id to an on-disk path.
pub fn path_for_model_id(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<PathBuf> {
    if let Some(path) = model_id.strip_prefix("gguf-ext:") {
        return path_for_external_gguf_id(extra_library_paths, path);
    }
    if let Some(key) = model_id.strip_prefix("gguf:") {
        return path_for_gguf_id(data_dir, key);
    }
    if let Some(payload) = model_id.strip_prefix("mlx-vlm-ext:") {
        return path_for_external_mlx_id(extra_library_paths, payload);
    }
    if let Some(payload) = model_id.strip_prefix("mlx-ext:") {
        return path_for_external_mlx_id(extra_library_paths, payload);
    }
    if let Some(key) = model_id.strip_prefix("mlx-vlm:") {
        return path_for_mlx_id(data_dir, key);
    }
    if let Some(key) = model_id.strip_prefix("mlx:") {
        return path_for_mlx_id(data_dir, key);
    }
    if model_id.starts_with("streaming-asr:") {
        return crate::streaming_asr::path_for_model_id(data_dir, model_id);
    }
    if model_id.starts_with("sdcpp-image:") || model_id.starts_with("sdcpp-video:") {
        return crate::sdcpp::path_for_model_id(data_dir, model_id);
    }
    if model_id.starts_with("whisper:") {
        return crate::whisper::path_for_model_id(data_dir, model_id);
    }
    if model_id.starts_with("vllm-omni:") || model_id.starts_with("fish-mlx:") {
        return crate::voice::path_for_model_id(data_dir, model_id);
    }
    anyhow::bail!("unknown local model id: {model_id}");
}

fn validate_library_relative_key(key: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!key.is_empty(), "empty model key");
    anyhow::ensure!(
        !key.split('/')
            .any(|part| part.is_empty() || part == "." || part == ".."),
        "invalid model key"
    );
    // Keys are `/`-separated, but the path they are joined into is parsed by
    // the platform: on Windows `..\..\x.gguf` walks out of the store and
    // `C:/x.gguf` replaces it outright.
    anyhow::ensure!(
        Path::new(key)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_))),
        "invalid model key"
    );
    Ok(())
}

fn validate_gguf_key(key: &str) -> anyhow::Result<()> {
    validate_library_relative_key(key)
}

fn model_id_for_external_path(index: usize, root: &Path, file: &Path) -> anyhow::Result<String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let relative = file
        .strip_prefix(&root)
        .map_err(|_| anyhow::anyhow!("model path is outside the library root"))?;
    let key = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    validate_gguf_key(&key)?;
    Ok(format!("gguf-ext:{index}:{key}"))
}

pub fn path_for_external_gguf_id(
    extra_library_paths: &[PathBuf],
    payload: &str,
) -> anyhow::Result<PathBuf> {
    let (index_str, key) = payload
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid external GGUF model id"))?;
    let index: usize = index_str
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid external library index"))?;
    validate_gguf_key(key)?;
    let root = extra_library_paths
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("unknown external library index {index}"))?;
    let path = root.join(key);
    anyhow::ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf")),
        "model path must end in .gguf"
    );
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| anyhow::anyhow!("library root {}: {error}", root.display()))?;
    let canonical_path = std::fs::canonicalize(&path)
        .map_err(|_| anyhow::anyhow!("external model file not found for gguf-ext:{index}:{key}"))?;
    anyhow::ensure!(
        canonical_path.starts_with(&canonical_root),
        "external model path escapes its library root"
    );
    Ok(canonical_path)
}

fn model_id_for_external_mlx(
    kind: MlxKind,
    index: usize,
    root: &Path,
    dir: &Path,
) -> anyhow::Result<String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let relative = dir
        .strip_prefix(&root)
        .map_err(|_| anyhow::anyhow!("model path is outside the library root"))?;
    let key = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    validate_library_relative_key(&key)?;
    Ok(format!("{}-ext:{index}:{key}", engine_prefix(kind)))
}

pub fn path_for_external_mlx_id(
    extra_library_paths: &[PathBuf],
    payload: &str,
) -> anyhow::Result<PathBuf> {
    let (index_str, key) = payload
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid external MLX model id"))?;
    let index: usize = index_str
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid external library index"))?;
    validate_library_relative_key(key)?;
    let root = extra_library_paths
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("unknown external library index {index}"))?;
    let path = root.join(key);
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| anyhow::anyhow!("library root {}: {error}", root.display()))?;
    let canonical_path = std::fs::canonicalize(&path)
        .map_err(|_| anyhow::anyhow!("external MLX model directory not found for {payload}"))?;
    anyhow::ensure!(
        canonical_path.starts_with(&canonical_root),
        "external model path escapes its library root"
    );
    anyhow::ensure!(
        directory_is_mlx_model(&canonical_path),
        "external MLX model directory is missing config/weights"
    );
    Ok(canonical_path)
}

/// Resolve a `gguf:...` model id to an absolute path under the data directory.
pub fn path_for_gguf_id(data_dir: &Path, key: &str) -> anyhow::Result<PathBuf> {
    validate_gguf_key(key)?;
    let path = gguf_root(data_dir).join(key);
    anyhow::ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf")),
        "model path must end in .gguf"
    );
    Ok(path)
}

fn path_for_mlx_id(data_dir: &Path, key: &str) -> anyhow::Result<PathBuf> {
    validate_repo_id(key)?;
    Ok(mlx_root(data_dir).join(key))
}

pub fn mlx_model_id(engine: MlxKind, repo_id: &str) -> anyhow::Result<String> {
    validate_repo_id(repo_id)?;
    Ok(format!("{}:{repo_id}", engine_prefix(engine)))
}

fn engine_prefix(engine: MlxKind) -> &'static str {
    match engine {
        MlxKind::Lm => "mlx",
        MlxKind::Vlm => "mlx-vlm",
    }
}

pub fn mlx_kind_for_model_id(model_id: &str) -> Option<MlxKind> {
    MlxKind::from_model_id(model_id)
}

/// Best-effort Hugging Face repo id for a local model id.
pub fn managed_repo_id(model_id: &str) -> Option<String> {
    if model_id.starts_with("mlx-ext:")
        || model_id.starts_with("mlx-vlm-ext:")
        || model_id.starts_with("gguf-ext:")
    {
        let key = model_id
            .split_once(':')
            .and_then(|(_, rest)| rest.split_once(':').map(|(_, path)| path))?;
        if let Some(repo) = huggingface_cache_repo(key) {
            return Some(repo);
        }
        return repo_from_owner_name_path(key);
    }
    if let Ok(repo_id) = mlx_repo_id(model_id) {
        return Some(repo_id.to_owned());
    }
    if let Some(key) = model_id.strip_prefix("gguf:") {
        return repo_from_owner_name_path(key);
    }
    None
}

/// `models--org--name` folders in a Hugging Face hub cache.
fn huggingface_cache_repo(key: &str) -> Option<String> {
    for part in key.split(['/', '\\']) {
        let Some(rest) = part.strip_prefix("models--") else {
            continue;
        };
        let Some((org, name)) = rest.split_once("--") else {
            continue;
        };
        if org.is_empty() || name.is_empty() {
            continue;
        }
        return Some(format!("{org}/{name}"));
    }
    None
}

fn repo_from_owner_name_path(key: &str) -> Option<String> {
    let mut parts = key.split('/').filter(|part| !part.is_empty());
    let org = parts.next()?;
    let name = parts.next()?;
    Some(format!("{org}/{name}"))
}

pub fn mlx_repo_id(model_id: &str) -> anyhow::Result<&str> {
    if model_id.starts_with("mlx-ext:") || model_id.starts_with("mlx-vlm-ext:") {
        anyhow::bail!("not a managed MLX repo id: {model_id}");
    }
    let key = model_id
        .strip_prefix("mlx-vlm:")
        .or_else(|| model_id.strip_prefix("mlx:"))
        .ok_or_else(|| anyhow::anyhow!("not an MLX model id: {model_id}"))?;
    validate_repo_id(key)?;
    Ok(key)
}

/// Server argument for an MLX model (local directory or Hugging Face repo id).
pub fn mlx_server_model_ref(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<String> {
    if model_id.starts_with("mlx-ext:") || model_id.starts_with("mlx-vlm-ext:") {
        let local = path_for_model_id(data_dir, model_id, extra_library_paths)?;
        return Ok(local.display().to_string());
    }
    let repo_id = mlx_repo_id(model_id)?;
    let local = mlx_root(data_dir).join(repo_id);
    if local.is_dir() && directory_is_mlx_model(&local) {
        Ok(local.display().to_string())
    } else {
        Ok(repo_id.to_owned())
    }
}

/// Destination path for a Hugging Face GGUF artifact.
pub fn download_destination(
    data_dir: &Path,
    repo_id: &str,
    filename: &str,
) -> anyhow::Result<PathBuf> {
    validate_repo_id(repo_id)?;
    validate_filename(filename)?;
    Ok(gguf_root(data_dir).join(repo_id).join(filename))
}

/// Destination directory for an MLX model snapshot.
pub fn mlx_download_root(data_dir: &Path, repo_id: &str) -> anyhow::Result<PathBuf> {
    validate_repo_id(repo_id)?;
    Ok(mlx_root(data_dir).join(repo_id))
}

/// Destination path for one file inside an MLX snapshot.
pub fn mlx_download_destination(
    data_dir: &Path,
    repo_id: &str,
    filename: &str,
) -> anyhow::Result<PathBuf> {
    validate_repo_id(repo_id)?;
    validate_relative_path(filename)?;
    Ok(mlx_root(data_dir).join(repo_id).join(filename))
}

/// Path safety for a file inside a snapshot: relative, no traversal, no
/// extension rule.
///
/// Snapshot stores (MLX, voice, streaming ASR) keep configs, tokenizers,
/// and `.safetensors`, so this is the check they need. [`validate_filename`] is
/// the GGUF store's, and using it on a snapshot rejects every file in it.
pub fn validate_relative_path(path: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !path.is_empty() && path.len() <= 260,
        "invalid relative path"
    );
    anyhow::ensure!(
        !path.starts_with('/') && !path.contains('\\'),
        "path must be relative"
    );
    anyhow::ensure!(
        !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".."),
        "path must not contain empty or parent segments"
    );
    Ok(())
}

pub fn validate_repo_id(repo_id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !repo_id.is_empty() && repo_id.len() <= 200,
        "invalid repository id"
    );
    let mut parts = repo_id.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        anyhow::bail!("repository id must be owner/name");
    };
    for part in [owner, name] {
        anyhow::ensure!(
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
            "invalid repository id segment"
        );
        // Dots are legal inside a name (`model.v2`), but a segment of nothing
        // but dots is `.` or `..`, which walks out of the store when the id is
        // joined to it. No Hugging Face owner or name looks like that.
        anyhow::ensure!(
            part.chars().any(|c| c != '.'),
            "repository id segment must not be a path segment"
        );
    }
    Ok(())
}

pub fn validate_filename(filename: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !filename.is_empty() && filename.len() <= 260,
        "invalid filename"
    );
    anyhow::ensure!(
        !filename.starts_with('/') && !filename.contains('\\'),
        "filename must be a relative path"
    );
    anyhow::ensure!(
        !filename
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".."),
        "filename must not contain empty or parent path segments"
    );
    anyhow::ensure!(
        filename.to_ascii_lowercase().ends_with(".gguf"),
        "only GGUF artifacts are supported"
    );
    Ok(())
}

fn is_projector(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().contains("mmproj"))
}

/// Return the llama.cpp speculative-decoding mode encoded in a companion
/// filename. These files are deliberately kept out of the model library;
/// they are launch-time helpers, like an `mmproj`.
pub fn speculative_draft_type(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if !name.ends_with(".gguf") {
        return None;
    }
    if is_mtp_head_name(&name) {
        Some("draft-mtp")
    } else if name.contains("dspark") {
        Some("draft-dspark")
    } else if name.contains("dflash") {
        Some("draft-dflash")
    } else if name.contains("draft") {
        Some("draft-simple")
    } else {
        None
    }
}

pub fn is_speculative_draft_file(path: &Path) -> bool {
    speculative_draft_type(path).is_some()
}

/// Folder some publishers keep separate MTP heads in, beside the weights.
const MTP_HEAD_DIRECTORY: &str = "MTP";

/// A multi-token-prediction head published as its own file, such as
/// `mtp-Qwen3.8-27B-Q4_0.gguf`. Weights that embed the head only mention MTP
/// later in the name and are ordinary models.
fn is_mtp_head_name(lowercase_name: &str) -> bool {
    lowercase_name.starts_with("mtp-")
}

/// The model name an MTP head belongs to: its stem without the `mtp-` marker
/// and without a trailing precision such as `-Q4_0` or `-BF16`.
fn mtp_head_family(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    let family = stem.strip_prefix("mtp-")?;
    let is_precision = |part: &str| {
        part.trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .starts_with(|c: char| c.is_ascii_digit())
            && ["q", "f", "bf"].iter().any(|kind| {
                part.strip_prefix(kind)
                    .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            })
    };
    let family = match family.rsplit_once('-') {
        Some((model, last)) if is_precision(last) => model,
        _ => family,
    };
    (!family.is_empty()).then(|| family.to_owned())
}

/// Folders a model's companions can sit in: its own, and the repository
/// folder above when the model is in a per-quant folder named after its quant
/// (`UD-Q6_K_XL/Model-UD-Q6_K_XL-00001-of-00004.gguf`), which is how sharded
/// builds are published while the projector stays at the repository root.
fn companion_directories(model_path: &Path) -> Vec<PathBuf> {
    let Some(directory) = model_path.parent() else {
        return Vec::new();
    };
    let mut directories = vec![directory.to_path_buf()];
    let in_quant_folder = directory
        .file_name()
        .and_then(|name| name.to_str())
        .zip(model_path.file_stem().and_then(|stem| stem.to_str()))
        .is_some_and(|(folder, stem)| {
            // The name must end with the folder's name, shard suffix aside, so
            // a folder such as `Instruct` is not taken for a quant folder.
            shard_group(stem)
                .to_ascii_lowercase()
                .ends_with(&format!("-{}", folder.to_ascii_lowercase()))
        });
    if in_quant_folder && let Some(repository) = directory.parent() {
        directories.push(repository.to_path_buf());
    }
    directories
}

/// Where a model's drafters live: each companion folder, then the
/// publisher's MTP folder inside it.
fn draft_directories(model_path: &Path) -> Vec<PathBuf> {
    companion_directories(model_path)
        .into_iter()
        .flat_map(|directory| {
            let heads = directory.join(MTP_HEAD_DIRECTORY);
            [directory, heads]
        })
        .collect()
}

fn draft_family_prefix(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    let marker = ["dspark", "dflash", "draft", "mtp"]
        .iter()
        .filter_map(|marker| stem.find(marker).map(|position| (position, *marker)))
        .min_by_key(|(position, _)| *position)?;
    Some(
        stem[..marker.0]
            .trim_end_matches(['-', '_', ' '])
            .to_owned(),
    )
}

fn same_draft_family(model: &Path, draft: &Path) -> bool {
    let Some(model_stem) = model.file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    let is_mtp_head = draft
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| is_mtp_head_name(&name.to_ascii_lowercase()));
    let prefix = if is_mtp_head {
        mtp_head_family(draft)
    } else {
        draft_family_prefix(draft)
    };
    let Some(prefix) = prefix else {
        return false;
    };
    model_stem.to_ascii_lowercase().starts_with(&prefix)
}

/// Draft companions that mainline llama.cpp cannot load, identified by family.
///
/// PrismML ships a dspark drafter beside the Bonsai weights that embeds the
/// target's legacy group-128 embedding. Mainline llama.cpp's Q2_0 is a
/// group-64 layout (18 bytes per 64 weights), so reading the drafter's
/// group-128 tensor table always fails with "tensor data is inconsistent";
/// only PrismML's own llama.cpp fork can load it. The engine must never
/// auto-attach such a drafter to a mainline build.
pub fn is_mainline_incompatible_draft(path: &Path) -> bool {
    draft_family_prefix(path).is_some_and(|prefix| prefix.contains("bonsai-27b"))
}

// ---------------------------------------------------------------------------
// Draft-model configuration
// ---------------------------------------------------------------------------

/// Whole-word suffixes of a repo name that say what the model is for, not what
/// family it belongs to. Stripped so `Qwen3.5-27B-Instruct-GGUF` and
/// `Qwen3.5-27B-GGUF` share a family key.
const FAMILY_VARIANT_TOKENS: [&str; 13] = [
    "instruct",
    "it",
    "chat",
    "tool",
    "turbo",
    "agent",
    "thinking",
    "reasoning",
    "vl",
    "vlm",
    "vision",
    "omni",
    "audio",
];

/// A coarse family key for a model, used to find same-family draft models.
///
/// Speculative decoding needs a draft model with the same tokenizer, which is
/// exactly what shares a family key. Repo names encode the family, size, and
/// instruction variant — `Qwen3.5-27B-GGUF` and `Qwen3.5-0.8B-Instruct-GGUF`
/// both reduce to `qwen3.5`. This is deliberately a heuristic: it only needs
/// to agree between the installed models of one publisher, not to know what
/// every model in the world is.
pub fn family_key(model_id: &str) -> Option<String> {
    const ENGINE_PREFIXES: [&str; 5] = ["gguf:", "mlx:", "mlx-vlm:", "mlx-ext:", "gguf-ext:"];
    let key = ENGINE_PREFIXES
        .iter()
        .find_map(|prefix| model_id.strip_prefix(prefix))?;
    let repo = key.split('/').nth(1)?;
    let lower = repo.to_ascii_lowercase();
    let mut name = lower
        .strip_suffix("-gguf")
        .or_else(|| lower.strip_suffix("_gguf"))
        .unwrap_or(&lower)
        .to_owned();
    loop {
        let before = name.clone();
        let variant = FAMILY_VARIANT_TOKENS
            .iter()
            .find_map(|token| strip_word_suffix(&name, token));
        if let Some(stripped) = variant {
            name = stripped;
        } else if let Some(stripped) = strip_size_suffix(&name) {
            name = stripped;
        }
        name = name.trim_end_matches(['-', '_', ' ']).to_owned();
        if name == before {
            break;
        }
    }
    (!name.is_empty()).then_some(name)
}

/// Strip a whole-word suffix (`instruct`, `it`, …) only when it began at a
/// word boundary, so `reddit` is never clipped down to `redd`.
fn strip_word_suffix(name: &str, token: &str) -> Option<String> {
    let base = name.strip_suffix(token)?;
    if base.is_empty() || !base.ends_with(['-', '_', ' ']) {
        return None;
    }
    Some(base.trim_end_matches(['-', '_', ' ']).to_owned())
}

/// Strip a trailing size token like `27b`, `0.8b`, `400m`, or the MoE form
/// `a3b`/`x4b`, leaving the family name.
fn strip_size_suffix(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let n = bytes.len();
    if n < 2 || !matches!(bytes[n - 1], b'm' | b'b') {
        return None;
    }
    let mut start = n - 1;
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if start > 0 && bytes[start - 1] == b'.' && start > 1 && bytes[start - 2].is_ascii_digit() {
        start -= 2;
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
    }
    // MoE active/parameter size: `a3b`, `x4b`.
    if start > 0 && matches!(bytes[start - 1], b'a' | b'x') {
        start -= 1;
    }
    if start >= n - 1 {
        return None;
    }
    let base = name[..start].trim_end_matches(['-', '_', ' ']);
    if base.is_empty() {
        return None;
    }
    Some(base.to_owned())
}

/// One selectable draft model for a primary model.
#[derive(Debug, Clone, Serialize)]
pub struct DraftOption {
    /// What to store in `speculative_draft_model` to select this option. A
    /// bare filename for a companion beside the model; an absolute path for a
    /// model installed in another repository.
    pub value: String,
    pub label: String,
    /// `companion` (a dspark/dflash/draft GGUF beside the model) or `family`
    /// (another installed model sharing the tokenizer family).
    pub kind: String,
    /// Whether mainline llama.cpp can load it. A `false` drafter needs the
    /// publisher's own fork and is offered only so it can be chosen knowingly.
    pub loadable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The draft configuration a model library can offer for one model.
#[derive(Debug, Clone, Serialize)]
pub struct DraftOptions {
    /// `auto` (the default rule), `none` (explicitly off), or `custom`.
    pub current: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_label: Option<String>,
    /// What the auto rule would pick today, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<DraftOption>,
    pub options: Vec<DraftOption>,
}

/// What to store in a profile to select `path` for a model in `root`: relative
/// to the model's folder when it is inside, which is how the engine reads it.
fn companion_value(root: Option<&Path>, path: &Path) -> String {
    root.and_then(|root| path.strip_prefix(root).ok())
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// The vision projectors a model can load.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectorOptions {
    /// What the default rule picks, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<DraftOption>,
    pub options: Vec<DraftOption>,
}

/// The projectors installed beside a model, in the order the default rule
/// prefers them.
pub fn projector_options_for_model(
    data_dir: &Path,
    extra_paths: &[PathBuf],
    model_id: &str,
) -> ProjectorOptions {
    let options: Vec<DraftOption> = path_for_model_id(data_dir, model_id, extra_paths)
        .map(|model| {
            projectors_beside(&model)
                .into_iter()
                .map(|path| DraftOption {
                    value: companion_value(model.parent(), &path),
                    label: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    kind: "companion".into(),
                    loadable: true,
                    size_bytes: std::fs::metadata(&path).ok().map(|meta| meta.len()),
                    note: None,
                })
                .collect()
        })
        .unwrap_or_default();
    ProjectorOptions {
        auto: options.first().cloned(),
        options,
    }
}

/// The draft choices a model can attach to: same-directory drafter companions
/// plus smaller installed models of the same tokenizer family.
///
/// `current` is the stored `speculative_draft_model` value (or `None`), so the
/// response can show exactly what the engine will honour. The `auto` entry is
/// what the default rule selects right now — a compatible companion, nothing
/// else — so the library can label it without guessing.
pub fn draft_options_for_model(
    data_dir: &Path,
    extra_paths: &[PathBuf],
    model_id: &str,
    models: &[ModelDescriptor],
    current: Option<&str>,
) -> DraftOptions {
    let mut options = Vec::new();
    let primary_size = models
        .iter()
        .find(|model| model.id == model_id)
        .and_then(|model| model.size_bytes);
    let model_path = path_for_model_id(data_dir, model_id, extra_paths).ok();

    // Drafter companions published beside the model.
    let model_directory = model_path.as_ref().and_then(|path| path.parent());
    let directories = model_path
        .as_deref()
        .map(draft_directories)
        .unwrap_or_default();
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_speculative_draft_file(&path) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let value = companion_value(model_directory, &path);
            let loadable = !is_mainline_incompatible_draft(&path);
            options.push(DraftOption {
                value,
                label: name.to_owned(),
                kind: "companion".into(),
                loadable,
                size_bytes: std::fs::metadata(&path).ok().map(|meta| meta.len()),
                note: (!loadable).then(|| "Requires the publisher's llama.cpp fork".to_owned()),
            });
        }
    }
    options.sort_by(|left, right| {
        left.size_bytes
            .cmp(&right.size_bytes)
            .then_with(|| left.label.cmp(&right.label))
    });

    // Smaller installed models of the same tokenizer family.
    if let (Some(family), Some(primary_size)) = (family_key(model_id), primary_size) {
        let mut family_models: Vec<&ModelDescriptor> = models
            .iter()
            .filter(|candidate| {
                candidate.id != model_id
                    && candidate.engine == "llama.cpp"
                    && family_key(&candidate.id).as_deref() == Some(family.as_str())
                    && candidate.size_bytes.is_some_and(|size| size < primary_size)
            })
            .collect();
        family_models.sort_by(|left, right| {
            left.size_bytes
                .cmp(&right.size_bytes)
                .then_with(|| left.id.cmp(&right.id))
        });
        for candidate in family_models {
            let value = path_for_model_id(data_dir, &candidate.id, extra_paths)
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|_| candidate.id.clone());
            options.push(DraftOption {
                value,
                label: candidate.name.clone(),
                kind: "family".into(),
                loadable: true,
                size_bytes: candidate.size_bytes,
                note: Some(
                    "Smaller model with the same tokenizer, used for speculative decoding"
                        .to_owned(),
                ),
            });
        }
    }

    // The default rule only ever picks a compatible companion.
    let auto = model_path
        .as_deref()
        .and_then(crate::models_store::draft_model_for_model)
        .and_then(|draft| {
            let value = companion_value(model_directory, &draft);
            options.iter().find(|option| option.value == value)
        })
        .cloned();

    let current = current.map(str::trim).filter(|value| !value.is_empty());
    let (state, value, label) = match current {
        Some("none") => ("none".to_owned(), None, None),
        Some(path) => {
            let label = options
                .iter()
                .find(|option| option.value == path)
                .map(|option| option.label.clone())
                .unwrap_or_else(|| path.to_owned());
            ("custom".to_owned(), Some(path.to_owned()), Some(label))
        }
        None => ("auto".to_owned(), None, None),
    };

    DraftOptions {
        current: state,
        current_value: value,
        current_label: label,
        auto,
        options,
    }
}

/// Length of a `-00001-of-00003` shard suffix (llama.cpp split naming).
const SHARD_SUFFIX_LEN: usize = 15;

/// Filename markers for GGUF files in a model repository that are not the model
/// weights — a vision projector, a speculative-decoding drafter, or similar.
///
/// `dspark` covers PrismML's DSpark speculative-decoding drafter layer shipped
/// alongside the Bonsai weights; at ~7 GB the bf16 reference is large enough to
/// fool a size-based fallback otherwise.
pub const COMPANION_MARKERS: [&str; 6] =
    ["mmproj", "mtp-", "-draft", "projector", "dspark", "dflash"];

/// Whether a GGUF filename is a companion (projector, drafter, …) rather than
/// the model itself.
pub fn is_companion_filename(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    COMPANION_MARKERS
        .iter()
        .any(|marker| name.starts_with(marker) || name.contains(marker))
}

/// Strip a `-NNNNN-of-NNNNN` suffix from a GGUF filename stem so shards of one
/// quant group together.
pub fn shard_group(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.strip_suffix(".gguf").unwrap_or(name);
    if let Some(base) = strip_shard_suffix(stem) {
        return base.to_owned();
    }
    stem.to_owned()
}

fn strip_shard_suffix(stem: &str) -> Option<&str> {
    // Checked as bytes: a name with non-ASCII characters has no shard suffix
    // and must not be sliced inside a character.
    let split = stem
        .len()
        .checked_sub(SHARD_SUFFIX_LEN)
        .filter(|at| *at > 0)?;
    let tail = &stem.as_bytes()[split..];
    if tail[0] == b'-'
        && tail[1..6].iter().all(u8::is_ascii_digit)
        && &tail[6..10] == b"-of-"
        && tail[10..].iter().all(u8::is_ascii_digit)
    {
        stem.get(..split)
    } else {
        None
    }
}

fn is_gguf_shard_name(name: &str) -> bool {
    let stem = name.strip_suffix(".gguf").unwrap_or(name);
    strip_shard_suffix(stem).is_some()
}

/// Prefer the first shard (`-00001-of-…`) and sum sizes so split GGUFs appear
/// once in the library.
fn coalesce_gguf_shards(files: Vec<(PathBuf, u64)>) -> Vec<(PathBuf, u64)> {
    let mut groups: std::collections::BTreeMap<String, Vec<(PathBuf, u64)>> =
        std::collections::BTreeMap::new();
    for (path, size) in files {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let key = if is_gguf_shard_name(&name) {
            format!(
                "{}::{}",
                path.parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                shard_group(&name)
            )
        } else {
            // Unique key per unsharded file so they never merge.
            path.to_string_lossy().into_owned()
        };
        groups.entry(key).or_default().push((path, size));
    }
    let mut out = Vec::with_capacity(groups.len());
    for mut shards in groups.into_values() {
        shards.sort_by(|left, right| left.0.cmp(&right.0));
        let total = shards
            .iter()
            .fold(0u64, |sum, (_, size)| sum.saturating_add(*size));
        let (path, _) = shards.remove(0);
        out.push((path, total));
    }
    out.sort_by(|left, right| left.0.cmp(&right.0));
    out
}

/// Sibling shard files for a first-shard GGUF path (including itself).
pub(crate) fn sibling_gguf_shards(path: &Path) -> Vec<PathBuf> {
    let Some(directory) = path.parent() else {
        return vec![path.to_path_buf()];
    };
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return vec![path.to_path_buf()];
    };
    if !is_gguf_shard_name(name) {
        return vec![path.to_path_buf()];
    }
    let group = shard_group(name);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return vec![path.to_path_buf()];
    };
    let mut siblings: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
                && candidate
                    .file_name()
                    .and_then(|file| file.to_str())
                    .is_some_and(|file| shard_group(file) == group)
        })
        .collect();
    if siblings.is_empty() {
        siblings.push(path.to_path_buf());
    }
    siblings.sort();
    siblings
}

pub fn is_projector_file(path: &Path) -> bool {
    is_projector(path)
}

/// The projector a model loads by default: the smallest in the nearest folder.
pub fn projector_for_model(model_path: &Path) -> Option<PathBuf> {
    projectors_beside(model_path).into_iter().next()
}

/// Every projector a model could load, nearest folder first, then smallest.
fn projectors_beside(model_path: &Path) -> Vec<PathBuf> {
    companion_directories(model_path)
        .into_iter()
        .filter_map(|directory| std::fs::read_dir(directory).ok())
        .flat_map(|entries| {
            let mut projectors: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
                        && is_projector(path)
                })
                .collect();
            projectors.sort_by_cached_key(|path| {
                let size = std::fs::metadata(path).map_or(u64::MAX, |meta| meta.len());
                (size, path.clone())
            });
            projectors
        })
        .collect()
}

/// Find the smallest same-family speculative draft beside a GGUF model.
///
/// Repositories commonly publish several draft precisions. The smallest one
/// is the least surprising automatic choice because it consumes the least
/// memory; a model profile can override it when a repository publishes more
/// than one incompatible draft family.
pub fn draft_model_for_model(model_path: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = draft_directories(model_path)
        .into_iter()
        .filter_map(|directory| std::fs::read_dir(directory).ok())
        .flat_map(|entries| entries.flatten())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
                && !is_projector(path)
                && is_speculative_draft_file(path)
                && !is_mainline_incompatible_draft(path)
                && same_draft_family(model_path, path)
        })
        .collect();
    candidates.sort_by(|left, right| {
        let left_size = std::fs::metadata(left)
            .map(|meta| meta.len())
            .unwrap_or(u64::MAX);
        let right_size = std::fs::metadata(right)
            .map(|meta| meta.len())
            .unwrap_or(u64::MAX);
        left_size.cmp(&right_size).then_with(|| left.cmp(right))
    });
    candidates.into_iter().next()
}

fn gguf_capabilities(model_key: &str, model_path: &Path) -> ModelCapabilities {
    let mut input_modalities = vec!["text".into()];
    // The same rule the engine loads by, so a model is never called text-only
    // while its projector is in use.
    if projector_for_model(model_path).is_some() {
        // mmproj enables vision only unless the checkpoint is a known audio LLM.
        input_modalities.push("image".into());
    }
    let native_audio = looks_like_native_audio_model(model_key, None);
    if native_audio && !input_modalities.iter().any(|m| m == "audio") {
        input_modalities.push("audio".into());
    }
    let (reasoning, reasoning_modes) = gguf_reasoning(model_path);
    let computer_use =
        looks_like_computer_use_model(model_key) && input_modalities.iter().any(|m| m == "image");
    ModelCapabilities {
        input_modalities,
        output_modalities: vec!["text".into()],
        streaming: true,
        tools: true,
        reasoning,
        max_context_length: advertised_gguf_context_length(model_key, model_path),
        reasoning_modes,
        harmony: crate::harmony::is_harmony_model(model_key),
        audio_input: native_audio.then(|| "native".to_owned()),
        computer_use,
    }
}

/// The current Laguna S 2.1 GGUFs advertise their conservative 256K default,
/// although the checkpoint supports 1M with its documented YaRN launch
/// settings.  Expose the trained maximum so the inference control can offer
/// it; `llama::LaunchPlan` adds those settings when the user selects it.
fn advertised_gguf_context_length(model_key: &str, model_path: &Path) -> Option<u32> {
    if let Some(context) = advertised_laguna_s_2_1_context(model_key) {
        return Some(context);
    }
    gguf_context_length(model_path).or_else(|| infer_gguf_context_hint(model_key))
}

fn advertised_laguna_s_2_1_context(model_key: &str) -> Option<u32> {
    model_key
        .to_ascii_lowercase()
        .contains("laguna-s-2.1")
        .then_some(1_048_576)
}

fn gguf_context_length(model_path: &Path) -> Option<u32> {
    brazier_formats::gguf_meta::read_context_length(model_path)
        .ok()
        .flatten()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value >= 512)
}

/// True when the checkpoint is likely a chat model that consumes audio tokens
/// directly (not a Whisper-class ASR weight and not vision-only mmproj).
/// Fara1.5 and other screenshot→action specialists.
pub fn looks_like_computer_use_model(model_key: &str) -> bool {
    let lower = model_key.to_ascii_lowercase();
    lower.contains("fara")
        || lower.contains("computer-use")
        || lower.contains("computer_use")
        || lower.contains("cua-")
        || lower.contains("-cua")
}

pub fn looks_like_native_audio_model(model_key: &str, config_text: Option<&str>) -> bool {
    let lower = model_key.to_ascii_lowercase();
    // Exclude dedicated ASR / Whisper weights — those are batch ASR engines.
    if lower.contains("whisper")
        || lower.contains("parakeet")
        || lower.contains("nemotron-speech")
        || lower.contains("nemotron-3.5-asr")
        || lower.contains("nemotron_3.5_asr")
        || lower.contains("canary-") && !lower.contains("canary-qwen")
        || (lower.contains("asr") && !lower.contains("audio"))
    {
        return false;
    }
    const NEEDLES: &[&str] = &[
        "qwen2-audio",
        "qwen2_audio",
        "qwen-audio",
        "qwen_audio",
        "ultravox",
        "mini-omni",
        "mini_omni",
        "salmonn",
        "speech_llm",
        "speech-llm",
        "audio-llm",
        "audio_llm",
        "audioflamingo",
        "audio-flamingo",
        "gamaudio",
        "vita-audio",
    ];
    if NEEDLES.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    if let Some(config) = config_text {
        let config_lower = config.to_ascii_lowercase();
        if config_lower.contains("\"audio_config\"")
            || config_lower.contains("\"audio_encoder\"")
            || config_lower.contains("qwen2_audio")
            || config_lower.contains("qwen2audio")
            || config_lower.contains("ultravox")
        {
            return true;
        }
    }
    false
}

fn infer_gguf_context_hint(model_key: &str) -> Option<u32> {
    let lower = model_key.to_ascii_lowercase();
    for (needle, context) in [
        ("128k", 131_072),
        ("64k", 65_536),
        ("32k", 32_768),
        ("16k", 16_384),
        ("8k", 8_192),
        ("4k", 4_096),
    ] {
        if lower.contains(needle) {
            return Some(context);
        }
    }
    None
}

fn max_context_from_config(value: &serde_json::Value) -> Option<u32> {
    for pointer in [
        "/max_position_embeddings",
        "/text_config/max_position_embeddings",
        "/sliding_window",
        "/max_seq_len",
    ] {
        if let Some(number) = value.pointer(pointer).and_then(|entry| entry.as_u64())
            && number >= 512
        {
            return Some(number.min(u32::MAX as u64) as u32);
        }
    }
    None
}

fn gguf_reasoning(path: &Path) -> (bool, Vec<String>) {
    use std::sync::{LazyLock, Mutex};
    // Walking the tokenizer arrays is expensive. Cache only the inferred modes.
    type Entry = (std::time::SystemTime, u64, Vec<String>);
    static CACHE: LazyLock<Mutex<std::collections::HashMap<PathBuf, Entry>>> =
        LazyLock::new(Default::default);
    let Ok(meta) = path.metadata() else {
        return (false, vec![]);
    };
    let Ok(modified) = meta.modified() else {
        return (false, vec![]);
    };
    if let Ok(cache) = CACHE.lock()
        && let Some((stamp, size, modes)) = cache.get(path)
        && *stamp == modified
        && *size == meta.len()
    {
        return (!modes.is_empty(), modes.clone());
    }
    let Ok(template) = brazier_formats::gguf_meta::read_chat_template(path) else {
        return (false, vec![]);
    };
    let result = infer_reasoning_profile(template.as_deref().unwrap_or_default());
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(path.to_owned(), (modified, meta.len(), result.1.clone()));
    }
    result
}

fn mlx_template(dir: &Path) -> Option<String> {
    if let Ok(source) = std::fs::read_to_string(dir.join("chat_template.jinja")) {
        return Some(source);
    }
    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("tokenizer_config.json")).ok()?).ok()?;
    let template = &config["chat_template"];
    template
        .as_str()
        .or_else(|| template["default"].as_str())
        .or_else(|| {
            template
                .as_array()?
                .iter()
                .find(|t| t["name"] == "default")?["template"]
                .as_str()
        })
        .map(str::to_owned)
}

// Inspect Jinja declarations without executing downloaded templates.
fn infer_reasoning_profile(template: &str) -> (bool, Vec<String>) {
    use regex::Regex;
    use std::sync::LazyLock;
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)\{#.*?#\}|\{%(.+?)%\}|\{\{(.+?)\}\}").unwrap());
    static LEVELS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?s)\breasoning_effort\s+(?:not\s+)?in\s*[\[(]([^\])]+)[\])]\s*(?:else\s+["']([\w-]+)["'])?|\b\w*effort\w*\s*=\s*\{([^}]+)\}|\breasoning_effort\s*==\s*["']([\w-]+)["']"#
    ).unwrap()
    });
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"["']([\w-]{1,48})["']\s*(:)?"#).unwrap());
    let code = TAG
        .captures_iter(template)
        .filter_map(|c| c.get(1).or(c.get(2)).map(|m| m.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let mut modes = Vec::new();
    if code.contains("reasoning_effort") {
        let mut add = |level: &str| {
            let mode = format!("effort:{level}");
            if modes.len() < 64 && !modes.contains(&mode) {
                modes.push(mode);
            }
        };
        for c in LEVELS.captures_iter(&code) {
            if let Some(values) = c.get(1).or(c.get(3)) {
                for word in WORD.captures_iter(values.as_str()) {
                    if c.get(3).is_none() || word.get(2).is_some() {
                        add(&word[1]);
                    }
                }
            }
            if let Some(level) = c.get(2).or(c.get(4)) {
                add(level.as_str());
            }
        }
    }
    if modes.is_empty() || (modes.len() == 1 && code.contains("enable_thinking")) {
        modes.clear();
        if code.contains("enable_thinking") || code.contains("thinking_budget_tokens") {
            modes.extend(["off".into(), "on".into()]);
            if code.contains("thinking_budget_tokens") {
                modes.push("budget".into());
            }
        }
    }
    (!modes.is_empty(), modes)
}

/// Scan the GGUF store and return OpenAI-style model descriptors.
pub fn list_gguf_models(data_dir: &Path) -> anyhow::Result<Vec<ModelDescriptor>> {
    let root = gguf_root(data_dir);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut models = Vec::new();
    collect_gguf(&root, &root, &mut models)?;
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

/// Present in a snapshot directory while its download is unfinished.
pub const INCOMPLETE_SNAPSHOT_MARKER: &str = ".brazier-incomplete";

pub fn directory_is_mlx_model(dir: &Path) -> bool {
    if !dir.join("config.json").is_file() || dir.join(INCOMPLETE_SNAPSHOT_MARKER).exists() {
        return false;
    }
    // Snapshot files land in the model directory one at a time, so a sharded
    // model is whole only when every shard its index names is present.
    if let Some(shards) = indexed_safetensors_shards(dir) {
        return shards.iter().all(|shard| dir.join(shard).is_file());
    }
    std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.ends_with(".safetensors")
                || name.ends_with(".npz")
                || name == "model.safetensors.index.json"
        })
}

/// Shard files named by `model.safetensors.index.json`, when it exists and parses.
fn indexed_safetensors_shards(dir: &Path) -> Option<HashSet<String>> {
    let text = std::fs::read_to_string(dir.join("model.safetensors.index.json")).ok()?;
    let index: serde_json::Value = serde_json::from_str(&text).ok()?;
    let shards: HashSet<String> = index
        .get("weight_map")?
        .as_object()?
        .values()
        .filter_map(|file| file.as_str())
        .filter(|file| validate_relative_path(file).is_ok())
        .map(str::to_owned)
        .collect();
    (!shards.is_empty()).then_some(shards)
}

/// Classify a local MLX snapshot as text (mlx-lm) or vision (mlx-vlm).
pub fn detect_mlx_kind(dir: &Path) -> MlxKind {
    let Ok(text) = std::fs::read_to_string(dir.join("config.json")) else {
        return MlxKind::Lm;
    };
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && config_value_indicates_vlm(&value)
    {
        return MlxKind::Vlm;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("\"vision_config\"")
        || lower.contains("\"mm_projector\"")
        || lower.contains("\"multi_modal_projector\"")
        || lower.contains("\"image_processor_config\"")
        || lower.contains("\"model_type\": \"llava")
        || lower.contains("\"model_type\": \"paligemma")
        || lower.contains("\"model_type\": \"qwen2_vl")
        || lower.contains("\"model_type\": \"idefics")
        || lower.contains("\"model_type\": \"mllama")
    {
        MlxKind::Vlm
    } else {
        MlxKind::Lm
    }
}

/// Resolve which MLX server to launch for a model, preferring on-disk config over id prefix.
pub fn resolve_mlx_launch_kind(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<(MlxKind, Option<String>)> {
    let id_kind = MlxKind::from_model_id(model_id)
        .ok_or_else(|| anyhow::anyhow!("not an MLX model id: {model_id}"))?;
    let detected = match path_for_model_id(data_dir, model_id, extra_library_paths) {
        Ok(path) if path.is_dir() && directory_is_mlx_model(&path) => detect_mlx_kind(&path),
        _ => id_kind,
    };
    let notice = if detected != id_kind {
        Some(format!(
            "Model id says {} but config indicates {}; using {}.",
            id_kind.engine_id(),
            detected.engine_id(),
            detected.engine_id()
        ))
    } else {
        None
    };
    Ok((detected, notice))
}

fn config_value_indicates_vlm(value: &serde_json::Value) -> bool {
    if value.get("vision_config").is_some()
        || value.get("mm_projector").is_some()
        || value.get("multi_modal_projector").is_some()
        || value.get("image_processor_config").is_some()
    {
        return true;
    }
    if let Some(model_type) = value.get("model_type").and_then(|entry| entry.as_str()) {
        let model_type = model_type.to_ascii_lowercase();
        if model_type.contains("vl")
            || model_type.contains("vision")
            || model_type.contains("llava")
            || model_type.contains("paligemma")
            || model_type.contains("idefics")
            || model_type.contains("mllama")
        {
            return true;
        }
    }
    if let Some(architectures) = value
        .get("architectures")
        .and_then(|entry| entry.as_array())
        && architectures
            .iter()
            .filter_map(|entry| entry.as_str())
            .any(|name| {
                let name = name.to_ascii_lowercase();
                name.contains("vision") || name.contains("vl") || name.contains("llava")
            })
    {
        return true;
    }
    false
}

fn mlx_capabilities(kind: MlxKind, dir: &Path, model_key: &str) -> ModelCapabilities {
    let mut input_modalities = vec!["text".into()];
    if matches!(kind, MlxKind::Vlm) {
        input_modalities.push("image".into());
    }
    let config_text = std::fs::read_to_string(dir.join("config.json")).ok();
    let config_value = config_text
        .as_deref()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
    if config_text.as_deref().is_some_and(|text| {
        let lower = text.to_ascii_lowercase();
        lower.contains("vision") || lower.contains("image") || lower.contains("vl")
    }) && !input_modalities.iter().any(|value| value == "image")
    {
        input_modalities.push("image".into());
    }
    let native_audio = looks_like_native_audio_model(model_key, config_text.as_deref());
    if native_audio && !input_modalities.iter().any(|value| value == "audio") {
        input_modalities.push("audio".into());
    }
    let (reasoning, reasoning_modes) =
        infer_reasoning_profile(mlx_template(dir).as_deref().unwrap_or_default());
    let computer_use =
        looks_like_computer_use_model(model_key) && input_modalities.iter().any(|m| m == "image");
    ModelCapabilities {
        input_modalities,
        output_modalities: vec!["text".into()],
        streaming: true,
        tools: true,
        reasoning,
        max_context_length: advertised_laguna_s_2_1_context(model_key)
            .or_else(|| config_value.as_ref().and_then(max_context_from_config)),
        reasoning_modes,
        harmony: crate::harmony::is_harmony_model(model_key),
        audio_input: native_audio.then(|| "native".to_owned()),
        computer_use,
    }
}

fn directory_size_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            total += std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        }
    }
    total
}

pub fn list_mlx_models(data_dir: &Path) -> anyhow::Result<Vec<ModelDescriptor>> {
    let root = mlx_root(data_dir);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut models = Vec::new();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(models);
    };
    for owner_entry in entries.flatten() {
        let owner_path = owner_entry.path();
        if !owner_path.is_dir() {
            continue;
        }
        let owner = owner_entry.file_name().to_string_lossy().into_owned();
        let Ok(name_entries) = std::fs::read_dir(&owner_path) else {
            continue;
        };
        for name_entry in name_entries.flatten() {
            let model_dir = name_entry.path();
            if !model_dir.is_dir() || !directory_is_mlx_model(&model_dir) {
                continue;
            }
            let repo_id = format!("{}/{}", owner, name_entry.file_name().to_string_lossy());
            validate_repo_id(&repo_id).ok();
            let kind = detect_mlx_kind(&model_dir);
            let id = mlx_model_id(kind, &repo_id)
                .unwrap_or_else(|_| format!("{}:{repo_id}", engine_prefix(kind)));
            models.push(ModelDescriptor {
                operations: vec!["chat".into()],
                id,
                name: repo_id.clone(),
                engine: kind.engine_id().to_owned(),
                capabilities: mlx_capabilities(kind, &model_dir, &repo_id),
                size_bytes: Some(directory_size_bytes(&model_dir)),
                read_only: false,
                library_label: None,
            });
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

/// Scan all on-disk model stores.
pub fn list_local_models(
    data_dir: &Path,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<Vec<ModelDescriptor>> {
    let mut models = list_gguf_models(data_dir)?;
    let mut seen_paths = models
        .iter()
        .filter_map(|model| path_for_model_id(data_dir, &model.id, extra_library_paths).ok())
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .collect::<HashSet<_>>();
    for model in list_mlx_models(data_dir)? {
        if let Ok(path) = path_for_model_id(data_dir, &model.id, extra_library_paths)
            && let Ok(canonical) = std::fs::canonicalize(path)
        {
            seen_paths.insert(canonical);
        }
        models.push(model);
    }
    for model in crate::whisper::list_models(data_dir)? {
        if let Ok(path) = crate::whisper::path_for_model_id(data_dir, &model.id)
            && let Ok(canonical) = std::fs::canonicalize(path)
        {
            seen_paths.insert(canonical);
        }
        models.push(model);
    }
    for model in crate::streaming_asr::list_models(data_dir)? {
        if let Ok(path) = crate::streaming_asr::path_for_model_id(data_dir, &model.id)
            && let Ok(canonical) = std::fs::canonicalize(path)
        {
            seen_paths.insert(canonical);
        }
        models.push(model);
    }
    for model in crate::sdcpp::list_models(data_dir)? {
        if let Ok(path) = crate::sdcpp::path_for_model_id(data_dir, &model.id)
            && let Ok(canonical) = std::fs::canonicalize(path)
        {
            seen_paths.insert(canonical);
        }
        models.push(model);
    }
    for model in crate::voice::list_models(data_dir)? {
        if let Ok(path) = crate::voice::path_for_model_id(data_dir, &model.id)
            && let Ok(canonical) = std::fs::canonicalize(path)
        {
            seen_paths.insert(canonical);
        }
        models.push(model);
    }
    for (index, root) in extra_library_paths.iter().enumerate() {
        if !root.is_dir() {
            continue;
        }
        let label = model_library::label_for_library_path(&root.display().to_string());
        list_external_models_from_root(root, index, &label, &mut models, &mut seen_paths)?;
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

fn list_external_models_from_root(
    root: &Path,
    index: usize,
    label: &str,
    models: &mut Vec<ModelDescriptor>,
    seen_paths: &mut HashSet<PathBuf>,
) -> anyhow::Result<()> {
    collect_external_library(root, root, index, label, models, seen_paths)
}

fn collect_external_library(
    root: &Path,
    dir: &Path,
    index: usize,
    label: &str,
    models: &mut Vec<ModelDescriptor>,
    seen_paths: &mut HashSet<PathBuf>,
) -> anyhow::Result<()> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| anyhow::anyhow!("read model directory {}: {error}", dir.display()))?;
    let mut ggufs = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            if directory_is_mlx_model(&path) {
                let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !seen_paths.insert(canonical.clone()) {
                    continue;
                }
                let kind = detect_mlx_kind(&path);
                let id = model_id_for_external_mlx(kind, index, root, &canonical)?;
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| id.clone());
                models.push(ModelDescriptor {
                    operations: vec!["chat".into()],
                    id,
                    name: name.clone(),
                    engine: kind.engine_id().to_owned(),
                    capabilities: mlx_capabilities(kind, &path, &name),
                    size_bytes: Some(directory_size_bytes(&path)),
                    read_only: true,
                    library_label: Some(label.to_owned()),
                });
                continue;
            }
            collect_external_library(root, &path, index, label, models, seen_paths)?;
            continue;
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            continue;
        }
        if is_projector(&path) || is_speculative_draft_file(&path) {
            continue;
        }
        let size = std::fs::metadata(&path)
            .ok()
            .map(|meta| meta.len())
            .unwrap_or(0);
        ggufs.push((path, size));
    }
    for (path, size) in coalesce_gguf_shards(ggufs) {
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen_paths.insert(canonical.clone()) {
            continue;
        }
        let id = model_id_for_external_path(index, root, &canonical)?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());
        let key = id
            .strip_prefix("gguf-ext:")
            .and_then(|payload| payload.split_once(':').map(|(_, path)| path.to_owned()))
            .unwrap_or_else(|| name.clone());
        models.push(ModelDescriptor {
            operations: vec!["chat".into()],
            id,
            name,
            engine: "llama.cpp".to_owned(),
            capabilities: gguf_capabilities(&key, &path),
            size_bytes: Some(size),
            read_only: true,
            library_label: Some(label.to_owned()),
        });
    }
    Ok(())
}

fn collect_gguf(root: &Path, dir: &Path, models: &mut Vec<ModelDescriptor>) -> anyhow::Result<()> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| anyhow::anyhow!("read model directory {}: {error}", dir.display()))?;
    let mut ggufs = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_gguf(root, &path, models)?;
            continue;
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            continue;
        }
        if is_projector(&path) || is_speculative_draft_file(&path) {
            continue;
        }
        let size = std::fs::metadata(&path)
            .ok()
            .map(|meta| meta.len())
            .unwrap_or(0);
        ggufs.push((path, size));
    }
    for (path, size) in coalesce_gguf_shards(ggufs) {
        let id = model_id_for_path(root, &path)?;
        let key = id
            .strip_prefix("gguf:")
            .map(|value| value.to_owned())
            .unwrap_or_else(|| id.clone());
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());
        models.push(ModelDescriptor {
            operations: vec!["chat".into()],
            id,
            name,
            engine: "llama.cpp".to_owned(),
            capabilities: gguf_capabilities(&key, &path),
            size_bytes: Some(size),
            read_only: false,
            library_label: None,
        });
    }
    Ok(())
}

/// A vision projector sitting beside a GGUF model.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProjectorFile {
    pub name: String,
    pub size_bytes: u64,
}

/// Projectors in one directory, sorted by filename.
pub fn list_projectors(directory: &Path) -> Vec<ProjectorFile> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut projectors = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
            || !is_projector(&path)
        {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let size_bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        projectors.push(ProjectorFile {
            name: name.to_owned(),
            size_bytes,
        });
    }
    projectors.sort_by(|left, right| left.name.cmp(&right.name));
    projectors
}

/// Projectors beside a local GGUF model. Empty for every other kind of model.
pub fn projectors_for_model(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
) -> Vec<ProjectorFile> {
    if !model_id.starts_with("gguf:") && !model_id.starts_with("gguf-ext:") {
        return Vec::new();
    }
    let Ok(path) = path_for_model_id(data_dir, model_id, extra_library_paths) else {
        return Vec::new();
    };
    if !path.is_file() {
        return Vec::new();
    }
    // The one beside the weights wins over a same-named one above, which is
    // also the one removal picks.
    let mut projectors: Vec<ProjectorFile> = Vec::new();
    for projector in companion_directories(&path)
        .iter()
        .flat_map(|directory| list_projectors(directory))
    {
        if !projectors.iter().any(|seen| seen.name == projector.name) {
            projectors.push(projector);
        }
    }
    projectors
}

/// Where an mmproj download should land so llama.cpp finds it beside `model_id`.
///
/// The Hub path may include directories; only the file name is written, and only
/// into the model's own directory inside the managed store or an added library.
pub fn projector_destination(
    data_dir: &Path,
    model_id: &str,
    filename: &str,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        model_id.starts_with("gguf:") || model_id.starts_with("gguf-ext:"),
        "projectors can only be added beside a local GGUF model"
    );
    let name = Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("invalid projector filename"))?;
    anyhow::ensure!(
        is_projector(Path::new(name)),
        "only an mmproj GGUF can be placed beside a model"
    );
    let model_path = path_for_model_id(data_dir, model_id, extra_library_paths)?;
    anyhow::ensure!(model_path.is_file(), "model file not found for {model_id}");
    let directory = model_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("model has no directory"))?;
    ensure_directory_in_library(data_dir, directory, extra_library_paths)?;
    Ok(directory.join(name))
}

/// Copy a local mmproj GGUF next to a model. The original file is left in place.
pub fn attach_local_projector(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
    source: &Path,
) -> anyhow::Result<PathBuf> {
    let source = std::fs::canonicalize(source)
        .map_err(|_| anyhow::anyhow!("projector file not found: {}", source.display()))?;
    anyhow::ensure!(source.is_file(), "projector source is not a file");
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("projector file needs a name"))?;
    let destination = projector_destination(data_dir, model_id, name, extra_library_paths)?;
    if destination.is_file() {
        let existing = std::fs::canonicalize(&destination)?;
        if existing == source {
            return Ok(destination);
        }
        anyhow::bail!("a projector named {name} is already beside this model");
    }
    let temporary = destination.with_file_name(format!(".{name}.partial"));
    std::fs::copy(&source, &temporary)
        .map_err(|error| anyhow::anyhow!("copy projector: {error}"))?;
    std::fs::rename(&temporary, &destination).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        anyhow::anyhow!("place projector beside model: {error}")
    })?;
    Ok(destination)
}

/// Delete one projector beside a model, or every projector in that folder.
pub fn delete_projectors(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
    filename: Option<&str>,
) -> anyhow::Result<Vec<PathBuf>> {
    anyhow::ensure!(
        model_id.starts_with("gguf:") || model_id.starts_with("gguf-ext:"),
        "only a local GGUF model has a projector to remove"
    );
    let model_path = path_for_model_id(data_dir, model_id, extra_library_paths)?;
    anyhow::ensure!(model_path.is_file(), "model file not found for {model_id}");
    let mut directories = Vec::new();
    for (index, directory) in companion_directories(&model_path).iter().enumerate() {
        // The model's own folder must be in a library; the repository folder
        // above a quant folder is simply left out when it is not.
        match ensure_directory_in_library(data_dir, directory, extra_library_paths) {
            Ok(()) => directories.push(std::fs::canonicalize(directory)?),
            Err(error) if index == 0 => return Err(error),
            Err(_) => {}
        }
    }
    let targets: Vec<PathBuf> = match filename.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => {
            anyhow::ensure!(
                !name.contains('/') && !name.contains('\\'),
                "projector filename must not include a directory"
            );
            anyhow::ensure!(
                is_projector(Path::new(name)),
                "only an mmproj GGUF can be removed"
            );
            let path = directories
                .iter()
                .map(|directory| directory.join(name))
                .find(|path| path.is_file());
            vec![path.ok_or_else(|| anyhow::anyhow!("projector not found beside this model"))?]
        }
        None => directories
            .iter()
            .flat_map(|directory| {
                list_projectors(directory)
                    .into_iter()
                    .map(move |projector| directory.join(projector.name))
            })
            .collect(),
    };
    anyhow::ensure!(
        !targets.is_empty(),
        "no projector is installed beside this model"
    );
    for target in &targets {
        let canonical = std::fs::canonicalize(target)
            .map_err(|_| anyhow::anyhow!("projector not found: {}", target.display()))?;
        anyhow::ensure!(
            directories
                .iter()
                .any(|directory| canonical.starts_with(directory)),
            "refusing to delete {} outside the model directory",
            target.display()
        );
        // Unlink the directory entry. A symlink stays a symlink: the check
        // above already refused one whose target leaves the model folder.
        std::fs::remove_file(target)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", target.display()))?;
    }
    Ok(targets)
}

fn ensure_directory_in_library(
    data_dir: &Path,
    directory: &Path,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<()> {
    let directory = std::fs::canonicalize(directory)
        .map_err(|error| anyhow::anyhow!("model directory {}: {error}", directory.display()))?;
    if let Ok(root) = std::fs::canonicalize(gguf_root(data_dir))
        && directory.starts_with(&root)
    {
        return Ok(());
    }
    for root in extra_library_paths {
        if let Ok(root) = std::fs::canonicalize(root)
            && directory.starts_with(&root)
        {
            return Ok(());
        }
    }
    anyhow::bail!("projector destination is outside the model library");
}

fn external_library_root(
    extra_library_paths: &[PathBuf],
    model_id: &str,
) -> anyhow::Result<PathBuf> {
    let rest = model_id
        .split_once(':')
        .map(|(_, rest)| rest)
        .ok_or_else(|| anyhow::anyhow!("invalid external model id"))?;
    let (index_str, _) = rest
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid external model id"))?;
    let index: usize = index_str
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid external library index"))?;
    let root = extra_library_paths
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("unknown external library index {index}"))?;
    std::fs::canonicalize(root)
        .map_err(|error| anyhow::anyhow!("library root {}: {error}", root.display()))
}

/// Delete a downloaded model and prune empty parent directories.
///
/// External library files (folders the user added) are deleted too, but only
/// the model itself: the path has to stay inside that library root.
pub fn delete_model(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
) -> anyhow::Result<PathBuf> {
    delete_model_with(data_dir, model_id, extra_library_paths, false)
}

/// [`delete_model`], leaving projectors and drafters in place on request.
///
/// A build that is still downloading is not in its folder yet, so the last
/// finished one looks like the only user of the companions they share.
pub fn delete_model_with(
    data_dir: &Path,
    model_id: &str,
    extra_library_paths: &[PathBuf],
    keep_companions: bool,
) -> anyhow::Result<PathBuf> {
    if model_id.starts_with("remote:") {
        anyhow::bail!("remote models are not files on this machine");
    }
    if model_id.starts_with("gguf-ext:") || model_id.starts_with("gguf:") {
        let external = model_id.starts_with("gguf-ext:");
        let path = path_for_model_id(data_dir, model_id, extra_library_paths)?;
        anyhow::ensure!(path.is_file(), "model file not found for {model_id}");
        let library_root = if external {
            Some(external_library_root(extra_library_paths, model_id)?)
        } else {
            None
        };
        if let Some(root) = &library_root {
            let canonical = std::fs::canonicalize(&path)?;
            anyhow::ensure!(
                canonical.starts_with(root),
                "external model path escapes its library root"
            );
        }
        let siblings = sibling_gguf_shards(&path);
        for sibling in &siblings {
            if let Some(root) = &library_root {
                let canonical = std::fs::canonicalize(sibling).unwrap_or_else(|_| sibling.clone());
                anyhow::ensure!(
                    canonical.starts_with(root),
                    "refusing to delete {} outside its library",
                    sibling.display()
                );
            }
            std::fs::remove_file(sibling)
                .map_err(|error| anyhow::anyhow!("delete {}: {error}", sibling.display()))?;
        }
        if keep_companions {
            return Ok(path);
        }
        // Drop companion mmproj files only when no other weight GGUFs remain
        // in the directory (other quants may still need the projector).
        let prune_root = library_root.unwrap_or_else(|| gguf_root(data_dir));
        // The repository folder above a quant folder is only cleaned when it
        // is inside the same library.
        let boundary = std::fs::canonicalize(&prune_root).unwrap_or_else(|_| prune_root.clone());
        // Companions this model's folder links to, kept in the repository
        // folder for it, go once the folder's own links are gone.
        let linked: Vec<PathBuf> = path
            .parent()
            .and_then(|directory| std::fs::read_dir(directory).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|link| {
                link.is_symlink() && (is_projector(link) || is_speculative_draft_file(link))
            })
            .filter_map(|link| std::fs::canonicalize(link).ok())
            .filter(|target| target.starts_with(&boundary))
            .collect();
        for directory in companion_directories(&path) {
            let inside = std::fs::canonicalize(&directory)
                .is_ok_and(|directory| directory.starts_with(&boundary));
            if inside {
                remove_orphan_projector(&directory, None)?;
            }
        }
        for target in &linked {
            // A head in an `MTP` folder belongs to the folder above it.
            let owner = target.parent().and_then(|directory| {
                let in_heads = directory
                    .file_name()
                    .is_some_and(|name| name == MTP_HEAD_DIRECTORY);
                if in_heads {
                    directory.parent()
                } else {
                    Some(directory)
                }
            });
            if let Some(directory) = owner.filter(|directory| directory.starts_with(&boundary)) {
                remove_orphan_projector(directory, Some(target))?;
            }
        }
        prune_empty_parents(path.parent(), &prune_root);
        return Ok(path);
    }
    if model_id.starts_with("mlx-ext:") || model_id.starts_with("mlx-vlm-ext:") {
        let path = path_for_model_id(data_dir, model_id, extra_library_paths)?;
        anyhow::ensure!(path.is_dir(), "model directory not found for {model_id}");
        let root = external_library_root(extra_library_paths, model_id)?;
        let canonical = std::fs::canonicalize(&path)?;
        anyhow::ensure!(
            canonical.starts_with(&root),
            "external model path escapes its library root"
        );
        std::fs::remove_dir_all(&canonical)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", canonical.display()))?;
        prune_empty_parents(canonical.parent(), &root);
        return Ok(canonical);
    }
    if model_id.starts_with("mlx:") || model_id.starts_with("mlx-vlm:") {
        let path = path_for_model_id(data_dir, model_id, extra_library_paths)?;
        anyhow::ensure!(path.is_dir(), "model directory not found for {model_id}");
        std::fs::remove_dir_all(&path)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", path.display()))?;
        prune_empty_parents(path.parent(), &mlx_root(data_dir));
        return Ok(path);
    }
    if model_id.starts_with("streaming-asr:") {
        let path = crate::streaming_asr::path_for_model_id(data_dir, model_id)?;
        anyhow::ensure!(path.is_dir(), "model directory not found for {model_id}");
        std::fs::remove_dir_all(&path)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", path.display()))?;
        prune_empty_parents(path.parent(), &crate::streaming_asr::models_root(data_dir));
        return Ok(path);
    }
    if model_id.starts_with("sdcpp-image:") || model_id.starts_with("sdcpp-video:") {
        // Resolve first so a missing/invalid manifest cannot turn a malformed
        // id into a directory deletion.
        let _ = crate::sdcpp::path_for_model_id(data_dir, model_id)?;
        let (modality, key) = crate::sdcpp::parse_model_id(model_id)?;
        let path = crate::sdcpp::model_dir_for_key(data_dir, modality, key)?;
        anyhow::ensure!(path.is_dir(), "model directory not found for {model_id}");
        std::fs::remove_dir_all(&path)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", path.display()))?;
        let root = match modality {
            crate::sdcpp::Modality::Image => crate::sdcpp::image_root(data_dir),
            crate::sdcpp::Modality::Video => crate::sdcpp::video_root(data_dir),
        };
        prune_empty_parents(path.parent(), &root);
        return Ok(path);
    }
    if model_id.starts_with("whisper:") {
        let path = crate::whisper::path_for_model_id(data_dir, model_id)?;
        anyhow::ensure!(path.is_file(), "model file not found for {model_id}");
        std::fs::remove_file(&path)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", path.display()))?;
        prune_empty_parents(path.parent(), &crate::whisper::whisper_root(data_dir));
        return Ok(path);
    }
    if model_id.starts_with("vllm-omni:") || model_id.starts_with("fish-mlx:") {
        let path = crate::voice::path_for_model_id(data_dir, model_id)?;
        anyhow::ensure!(path.is_dir(), "model directory not found for {model_id}");
        std::fs::remove_dir_all(&path)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", path.display()))?;
        let root = if model_id.starts_with("vllm-omni:") {
            crate::voice::vllm_omni_models_root(data_dir)
        } else {
            crate::voice::fish_mlx_models_root(data_dir)
        };
        prune_empty_parents(path.parent(), &root);
        return Ok(path);
    }
    anyhow::bail!("unknown local model id: {model_id}");
}

/// Remove sibling mmproj files when the directory has no remaining weight GGUFs.
///
/// With `only`, nothing but that companion is removed.
fn remove_orphan_projector(directory: &Path, only: Option<&Path>) -> anyhow::Result<()> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Ok(());
    };
    // A linked MTP folder is someone else's: it may point outside the library.
    let heads = directory.join(MTP_HEAD_DIRECTORY);
    let heads_are_ours = std::fs::symlink_metadata(&heads).is_ok_and(|meta| meta.is_dir());
    let head_entries = heads_are_ours
        .then(|| std::fs::read_dir(&heads).ok())
        .flatten()
        .into_iter()
        .flatten();
    let mut companions = Vec::new();
    let mut linked = Vec::new();
    let mut has_weight = false;
    for entry in entries.chain(head_entries).flatten() {
        let path = entry.path();
        if path.is_dir() && path != heads {
            let mut links = Vec::new();
            let mut folder_has_weight = false;
            for path in std::fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
            {
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
                {
                    continue;
                }
                if is_projector(&path) || is_speculative_draft_file(&path) {
                    if path.is_symlink() {
                        links.extend(std::fs::canonicalize(&path));
                    }
                } else {
                    folder_has_weight = true;
                    // Builds kept in their own quant folders share this
                    // folder's companions, so weights in one keep them.
                    has_weight |= companion_directories(&path).len() > 1;
                }
            }
            // Weights in any other folder keep the companions they link to.
            if folder_has_weight {
                linked.append(&mut links);
            }
            continue;
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            continue;
        }
        // Drafters are hidden from the library, so they go with the last
        // weights too rather than staying behind where nothing can remove them.
        if is_projector(&path) || is_speculative_draft_file(&path) {
            companions.push(path);
        } else {
            has_weight = true;
        }
    }
    if has_weight {
        return Ok(());
    }
    for path in companions {
        let target = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if linked.contains(&target) || only.is_some_and(|only| only != target) {
            continue;
        }
        std::fs::remove_file(&path)
            .map_err(|error| anyhow::anyhow!("delete {}: {error}", path.display()))?;
    }
    let _ = std::fs::remove_dir(&heads);
    Ok(())
}

fn prune_empty_parents(mut directory: Option<&Path>, root: &Path) {
    while let Some(current) = directory {
        if current == root || !current.starts_with(root) {
            break;
        }
        let empty = std::fs::read_dir(current)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if !empty {
            break;
        }
        let _ = std::fs::remove_dir(current);
        directory = current.parent();
    }
}

/// Prefer a practical default quant from a list of GGUF filenames.
///
/// Companion files (projectors, speculative drafters) are never the model and
/// are skipped, so a repository that ships one does not get it pre-selected as
/// the download. `q1_0` and `q2_g64` name the mainline-compatible PrismML
/// Bonsai packs, whose ternary quants are otherwise unrecognised.
pub fn prefer_gguf_filename(filenames: &[String]) -> Option<String> {
    let ggufs: Vec<&String> = filenames
        .iter()
        .filter(|name| name.to_ascii_lowercase().ends_with(".gguf"))
        .filter(|name| !is_companion_filename(name))
        .collect();
    if ggufs.is_empty() {
        return None;
    }
    const PREFERRED: &[&str] = &[
        "q4_k_m", "q4_k_s", "q5_k_m", "q5_k_s", "q4_0", "q5_0", "q3_k_m", "q6_k", "q8_0", "q1_0",
        "q2_g64",
    ];
    for quant in PREFERRED {
        if let Some(name) = ggufs
            .iter()
            .find(|name| name.to_ascii_lowercase().contains(quant))
        {
            return Some((*name).clone());
        }
    }
    ggufs.into_iter().min_by_key(|name| name.len()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_key_cannot_leave_the_store() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_gguf_id(dir.path(), "acme/demo/model.gguf").is_ok());
        for key in ["../model.gguf", "/model.gguf", "acme/../../model.gguf"] {
            assert!(path_for_gguf_id(dir.path(), key).is_err(), "{key}");
        }
        // Separators and drive prefixes only Windows path parsing honours.
        #[cfg(windows)]
        for key in ["..\\..\\model.gguf", "C:/model.gguf", "C:model.gguf"] {
            assert!(path_for_gguf_id(dir.path(), key).is_err(), "{key}");
        }
    }

    use tempfile::tempdir;

    fn write_gguf_string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn gguf_with_context(architecture: &str, context_length: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GGUF");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&2u64.to_le_bytes());
        write_gguf_string(&mut out, "general.architecture");
        out.extend_from_slice(&8u32.to_le_bytes());
        write_gguf_string(&mut out, architecture);
        write_gguf_string(&mut out, &format!("{architecture}.context_length"));
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&context_length.to_le_bytes());
        out
    }

    #[test]
    fn model_id_round_trips_through_path() {
        let dir = tempdir().unwrap();
        let root = gguf_root(dir.path());
        let file = root
            .join("unsloth")
            .join("Tiny-GGUF")
            .join("model-Q4_K_M.gguf");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"gguf").unwrap();
        let id = model_id_for_path(&root, &file).unwrap();
        assert_eq!(id, "gguf:unsloth/Tiny-GGUF/model-Q4_K_M.gguf");
        let resolved = path_for_model_id(dir.path(), &id, &[]).unwrap();
        assert_eq!(resolved, file);
    }

    #[test]
    fn lists_nested_gguf_files() {
        let dir = tempdir().unwrap();
        let file = download_destination(dir.path(), "acme/demo", "demo-q4_k_m.gguf").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"gguf").unwrap();
        let models = list_gguf_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].engine, "llama.cpp");
        assert!(models[0].capabilities.streaming);
        assert_eq!(models[0].id, "gguf:acme/demo/demo-q4_k_m.gguf");
    }

    #[test]
    fn lists_context_length_from_gguf_metadata() {
        let dir = tempdir().unwrap();
        let file = download_destination(dir.path(), "acme/demo", "misleading-8k.gguf").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, gguf_with_context("llama", 98_304)).unwrap();
        let models = list_gguf_models(dir.path()).unwrap();
        assert_eq!(models[0].capabilities.max_context_length, Some(98_304));
    }

    #[test]
    fn advertises_laguna_s_2_1_full_context_with_a_256k_gguf_default() {
        let dir = tempdir().unwrap();
        let file = download_destination(
            dir.path(),
            "unsloth/Laguna-S-2.1-GGUF",
            "Laguna-S-2.1-UD-Q4_K_M.gguf",
        )
        .unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, gguf_with_context("laguna", 262_144)).unwrap();

        let models = list_gguf_models(dir.path()).unwrap();
        assert_eq!(models[0].capabilities.max_context_length, Some(1_048_576));
    }

    #[test]
    fn advertises_laguna_s_2_1_mlx_full_context_with_a_256k_default() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"max_position_embeddings":262144}"#,
        )
        .unwrap();

        let capabilities = mlx_capabilities(
            MlxKind::Lm,
            dir.path(),
            "mlx-community/Laguna-S-2.1-oQ4e-fast",
        );
        assert_eq!(capabilities.max_context_length, Some(1_048_576));
    }

    #[test]
    fn coalesces_split_gguf_shards_into_one_model() {
        let dir = tempdir().unwrap();
        let first =
            download_destination(dir.path(), "acme/big", "model-Q4_K_M-00001-of-00002.gguf")
                .unwrap();
        let second =
            download_destination(dir.path(), "acme/big", "model-Q4_K_M-00002-of-00002.gguf")
                .unwrap();
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        std::fs::write(&first, vec![0u8; 40]).unwrap();
        std::fs::write(&second, vec![0u8; 33]).unwrap();
        let models = list_gguf_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(
            models[0].id,
            "gguf:acme/big/model-Q4_K_M-00001-of-00002.gguf"
        );
        assert_eq!(models[0].size_bytes, Some(73));
    }

    #[test]
    fn deleting_first_shard_removes_the_whole_split_set() {
        let dir = tempdir().unwrap();
        let first =
            download_destination(dir.path(), "acme/big", "model-Q4_K_M-00001-of-00002.gguf")
                .unwrap();
        let second =
            download_destination(dir.path(), "acme/big", "model-Q4_K_M-00002-of-00002.gguf")
                .unwrap();
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        std::fs::write(&first, b"a").unwrap();
        std::fs::write(&second, b"b").unwrap();
        delete_model(
            dir.path(),
            "gguf:acme/big/model-Q4_K_M-00001-of-00002.gguf",
            &[],
        )
        .unwrap();
        assert!(!first.exists());
        assert!(!second.exists());
    }

    #[test]
    fn deleting_last_gguf_in_repo_removes_orphan_mmproj() {
        let dir = tempdir().unwrap();
        let model = download_destination(dir.path(), "acme/vision", "model-Q4_K_M.gguf").unwrap();
        let projector = download_destination(dir.path(), "acme/vision", "mmproj-f16.gguf").unwrap();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        std::fs::write(&projector, b"proj").unwrap();
        delete_model(dir.path(), "gguf:acme/vision/model-Q4_K_M.gguf", &[]).unwrap();
        assert!(!model.exists());
        assert!(!projector.exists());
    }

    #[test]
    fn deleting_the_last_weights_removes_a_separate_mtp_head() {
        let dir = tempdir().unwrap();
        let repo = "unsloth/Qwen3.8-27B-GGUF";
        let q4 = download_destination(dir.path(), repo, "Qwen3.8-27B-UD-Q4_K_XL.gguf").unwrap();
        let q8 = download_destination(dir.path(), repo, "Qwen3.8-27B-Q8_0.gguf").unwrap();
        let head = download_destination(dir.path(), repo, "MTP/mtp-Qwen3.8-27B-Q4_0.gguf").unwrap();
        std::fs::create_dir_all(head.parent().unwrap()).unwrap();
        for path in [&q4, &q8, &head] {
            std::fs::write(path, b"gguf").unwrap();
        }
        let id = |name: &str| format!("gguf:{repo}/{name}");
        delete_model(dir.path(), &id("Qwen3.8-27B-UD-Q4_K_XL.gguf"), &[]).unwrap();
        assert!(head.exists(), "the other quant still uses the head");
        delete_model(dir.path(), &id("Qwen3.8-27B-Q8_0.gguf"), &[]).unwrap();
        assert!(!head.exists());
        assert!(!q8.parent().unwrap().exists());
    }

    #[test]
    fn a_build_in_its_quant_folder_uses_the_repository_projector() {
        let dir = tempdir().unwrap();
        let folder = dir.path().join("UD-Q6_K_XL");
        std::fs::create_dir(&folder).unwrap();
        let model = folder.join("Ornith-1.5-122B-UD-Q6_K_XL-00001-of-00004.gguf");
        let projector = dir.path().join("mmproj-F16.gguf");
        std::fs::write(&model, b"weights").unwrap();
        std::fs::write(&projector, b"proj").unwrap();
        assert_eq!(projector_for_model(&model), Some(projector));

        // A folder that is not the model's quant folder is not looked above.
        for (folder, name) in [
            ("models", "gemma-Q4_K_M.gguf"),
            ("Instruct", "Qwen-Instruct-Q4_K_M.gguf"),
        ] {
            let other = dir.path().join(folder);
            std::fs::create_dir(&other).unwrap();
            let unrelated = other.join(name);
            std::fs::write(&unrelated, b"weights").unwrap();
            assert_eq!(projector_for_model(&unrelated), None);
        }
    }

    #[test]
    fn repository_companions_outlive_root_builds_while_a_quant_folder_build_remains() {
        let dir = tempdir().unwrap();
        let repo = "unsloth/Ornith-1.5-122B-GGUF";
        let root_build =
            download_destination(dir.path(), repo, "Ornith-1.5-122B-UD-Q2_K_XL.gguf").unwrap();
        let shard = "UD-Q6_K_XL/Ornith-1.5-122B-UD-Q6_K_XL-00001-of-00004.gguf";
        let foldered = download_destination(dir.path(), repo, shard).unwrap();
        let projector = download_destination(dir.path(), repo, "mmproj-F16.gguf").unwrap();
        std::fs::create_dir_all(foldered.parent().unwrap()).unwrap();
        for path in [&root_build, &foldered, &projector] {
            std::fs::write(path, b"gguf").unwrap();
        }
        let foldered_id = format!("gguf:{repo}/{shard}");
        assert_eq!(projectors_for_model(dir.path(), &foldered_id, &[]).len(), 1);

        let root_id = format!("gguf:{repo}/Ornith-1.5-122B-UD-Q2_K_XL.gguf");
        delete_model(dir.path(), &root_id, &[]).unwrap();
        assert!(projector.exists(), "the build in its quant folder uses it");
        delete_model(dir.path(), &foldered_id, &[]).unwrap();
        assert!(!projector.exists());
    }

    #[test]
    fn a_name_with_wide_characters_has_no_shard_suffix() {
        assert_eq!(shard_group("模型-Model-Q4_K_M.gguf"), "模型-Model-Q4_K_M");
        assert_eq!(
            shard_group("模型-Q4_K_M-00001-of-00002.gguf"),
            "模型-Q4_K_M"
        );
        let model = Path::new("/models/Q4_K_M/模型-模型-模型-Q4_K_M.gguf");
        assert_eq!(companion_directories(model).len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_projector_linked_from_a_surviving_model_is_kept() {
        let dir = tempdir().unwrap();
        let repo = "acme/model";
        let root_build = download_destination(dir.path(), repo, "model-Q4_K_M.gguf").unwrap();
        let nested =
            download_destination(dir.path(), repo, "tuned/model-tuned-Q4_K_M.gguf").unwrap();
        let projector = download_destination(dir.path(), repo, "mmproj-F16.gguf").unwrap();
        let unused = download_destination(dir.path(), repo, "mmproj-BF16.gguf").unwrap();
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        for path in [&root_build, &nested, &projector, &unused] {
            std::fs::write(path, b"gguf").unwrap();
        }
        let link = nested.parent().unwrap().join("mmproj-F16.gguf");
        std::os::unix::fs::symlink(&projector, &link).unwrap();

        delete_model(dir.path(), "gguf:acme/model/model-Q4_K_M.gguf", &[]).unwrap();
        assert!(projector.exists(), "the nested model still loads it");
        assert!(!unused.exists());
        assert_eq!(projector_for_model(&nested), Some(link));

        delete_model(
            dir.path(),
            "gguf:acme/model/tuned/model-tuned-Q4_K_M.gguf",
            &[],
        )
        .unwrap();
        assert!(!projector.exists(), "nothing is left to load it");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_mtp_head_stays_while_the_builds_beside_its_folder_remain() {
        let dir = tempdir().unwrap();
        let repo = "acme/model";
        let root_build = download_destination(dir.path(), repo, "model-Q4_K_M.gguf").unwrap();
        let nested =
            download_destination(dir.path(), repo, "tuned/model-tuned-Q4_K_M.gguf").unwrap();
        let head = download_destination(dir.path(), repo, "MTP/mtp-model-Q4_0.gguf").unwrap();
        for path in [&root_build, &nested, &head] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"gguf").unwrap();
        }
        let link = nested.parent().unwrap().join("mtp-model-Q4_0.gguf");
        std::os::unix::fs::symlink(&head, link).unwrap();

        delete_model(
            dir.path(),
            "gguf:acme/model/tuned/model-tuned-Q4_K_M.gguf",
            &[],
        )
        .unwrap();
        assert!(head.exists(), "the root build still drafts with it");
        delete_model(dir.path(), "gguf:acme/model/model-Q4_K_M.gguf", &[]).unwrap();
        assert!(!head.exists());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_model_leaves_a_linked_mtp_folder_alone() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let head = outside.path().join("mtp-model-Q4_0.gguf");
        std::fs::write(&head, b"head").unwrap();
        let model = download_destination(dir.path(), "acme/model", "model-Q4_K_M.gguf").unwrap();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        std::os::unix::fs::symlink(outside.path(), model.parent().unwrap().join("MTP")).unwrap();
        delete_model(dir.path(), "gguf:acme/model/model-Q4_K_M.gguf", &[]).unwrap();
        assert!(head.exists());
    }

    #[test]
    fn deleting_one_quant_keeps_shared_mmproj() {
        let dir = tempdir().unwrap();
        let q4 = download_destination(dir.path(), "acme/vision", "model-Q4_K_M.gguf").unwrap();
        let q8 = download_destination(dir.path(), "acme/vision", "model-Q8_0.gguf").unwrap();
        let projector = download_destination(dir.path(), "acme/vision", "mmproj-f16.gguf").unwrap();
        std::fs::create_dir_all(q4.parent().unwrap()).unwrap();
        std::fs::write(&q4, b"q4").unwrap();
        std::fs::write(&q8, b"q8").unwrap();
        std::fs::write(&projector, b"proj").unwrap();
        delete_model(dir.path(), "gguf:acme/vision/model-Q4_K_M.gguf", &[]).unwrap();
        assert!(!q4.exists());
        assert!(q8.exists());
        assert!(projector.exists());
    }

    #[test]
    fn deletes_whisper_weight_file() {
        let dir = tempdir().unwrap();
        let path = crate::whisper::whisper_root(dir.path())
            .join("ggerganov/whisper.cpp")
            .join("ggml-tiny.bin");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"whisper").unwrap();
        let removed = delete_model(
            dir.path(),
            "whisper:ggerganov/whisper.cpp/ggml-tiny.bin",
            &[],
        )
        .unwrap();
        assert_eq!(removed, path);
        assert!(!path.exists());
    }

    #[test]
    fn deletes_voice_snapshot_directory() {
        let dir = tempdir().unwrap();
        let path = crate::voice::vllm_omni_models_root(dir.path())
            .join("fishaudio/realtime1-mini-thinker");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("config.json"), b"{}").unwrap();
        std::fs::write(path.join("model.safetensors"), b"weights").unwrap();
        let removed = delete_model(
            dir.path(),
            "vllm-omni:fishaudio/realtime1-mini-thinker",
            &[],
        )
        .unwrap();
        assert_eq!(removed, path);
        assert!(!path.exists());
        assert!(delete_model(dir.path(), "personaplex:nvidia/personaplex-7b-v1", &[]).is_err());
    }

    #[test]
    fn deletes_installed_sdcpp_bundle_directory() {
        let dir = tempdir().unwrap();
        let model = crate::sdcpp::model_dir_for_key(
            dir.path(),
            crate::sdcpp::Modality::Image,
            "qwen/qwen-image",
        )
        .unwrap();
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("diffusion.gguf"), b"bad weights").unwrap();
        std::fs::write(
            model.join("manifest.json"),
            serde_json::to_vec(&crate::sdcpp::SdcppManifest {
                modality: crate::sdcpp::Modality::Image,
                args: std::collections::BTreeMap::from([(
                    "diffusion-model".to_owned(),
                    "diffusion.gguf".to_owned(),
                )]),
                component_sources: std::collections::BTreeMap::new(),
                single_file: None,
                supports_init_image: false,
                conditioning: None,
            })
            .unwrap(),
        )
        .unwrap();

        let removed = delete_model(dir.path(), "sdcpp-image:qwen/qwen-image", &[]).unwrap();
        assert_eq!(removed, model);
        assert!(!removed.exists());
    }

    #[test]
    fn projector_enables_multimodal_capabilities_without_becoming_a_model() {
        let dir = tempdir().unwrap();
        let model = download_destination(dir.path(), "acme/vision", "model-q4.gguf").unwrap();
        let projector = download_destination(dir.path(), "acme/vision", "mmproj-f16.gguf").unwrap();
        let draft =
            download_destination(dir.path(), "acme/vision", "model-dspark-q4.gguf").unwrap();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"model").unwrap();
        std::fs::write(&projector, b"projector").unwrap();
        std::fs::write(&draft, b"draft").unwrap();
        let models = list_gguf_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(projector_for_model(&model), Some(projector));
        assert_eq!(draft_model_for_model(&model), Some(draft));
        assert!(
            models[0]
                .capabilities
                .input_modalities
                .contains(&"image".to_owned())
        );
        assert!(
            !models[0]
                .capabilities
                .input_modalities
                .contains(&"audio".to_owned())
        );
        assert!(models[0].capabilities.audio_input.is_none());
    }

    #[test]
    fn auto_detects_the_smallest_same_family_speculative_draft() {
        let dir = tempdir().unwrap();
        let model = dir.path().join("Acme-27B-Q2_0.gguf");
        let dspark_bf16 = dir.path().join("Acme-27B-dspark-bf16.gguf");
        let dspark_q4 = dir.path().join("Acme-27B-dspark-Q4_1.gguf");
        let unrelated = dir.path().join("Other-Model-dflash-Q4.gguf");
        std::fs::write(&model, b"model").unwrap();
        std::fs::write(&dspark_bf16, vec![0_u8; 16]).unwrap();
        std::fs::write(&dspark_q4, vec![0_u8; 4]).unwrap();
        std::fs::write(&unrelated, vec![0_u8; 1]).unwrap();

        assert_eq!(speculative_draft_type(&dspark_q4), Some("draft-dspark"));
        assert_eq!(draft_model_for_model(&model), Some(dspark_q4));
        assert!(is_speculative_draft_file(&dspark_bf16));
        assert!(!is_speculative_draft_file(&model));
    }

    #[test]
    fn a_separate_mtp_head_is_found_beside_its_model_like_a_projector() {
        let dir = tempdir().unwrap();
        let model = dir.path().join("Qwen3.8-27B-UD-Q4_K_XL.gguf");
        let embedded = dir.path().join("Qwen3.6-27B-MTP-UD-Q4_K_XL.gguf");
        let other = dir.path().join("gemma-4-26B-A4B-it-Q4_K_M.gguf");
        let heads = dir.path().join("MTP");
        std::fs::create_dir(&heads).unwrap();
        let head = heads.join("mtp-Qwen3.8-27B-Q4_0.gguf");
        let reference = heads.join("mtp-Qwen3.8-27B-BF16.gguf");
        let unsuffixed = dir.path().join("mtp-gemma-4-12b-it.gguf");
        for path in [&model, &embedded, &other] {
            std::fs::write(path, b"model").unwrap();
        }
        std::fs::write(&head, vec![0_u8; 4]).unwrap();
        std::fs::write(&reference, vec![0_u8; 16]).unwrap();
        std::fs::write(&unsuffixed, vec![0_u8; 1]).unwrap();

        assert_eq!(speculative_draft_type(&head), Some("draft-mtp"));
        assert!(!is_speculative_draft_file(&embedded));
        assert_eq!(draft_model_for_model(&model), Some(head));
        assert_eq!(draft_model_for_model(&embedded), None);
        assert_eq!(draft_model_for_model(&other), None);
        assert_eq!(
            mtp_head_family(&unsuffixed).as_deref(),
            Some("gemma-4-12b-it")
        );
        assert_eq!(mtp_head_family(&reference).as_deref(), Some("qwen3.8-27b"));
    }

    /// PrismML's Bonsai dspark drafter embeds the target's legacy group-128
    /// embedding, which mainline llama.cpp cannot read. A leftover drafter in
    /// the model directory must not be auto-attached, or every load fails with
    /// "tensor data is inconsistent" before the server even starts.
    #[test]
    fn the_bonsai_dspark_drafter_is_never_auto_attached() {
        for (model_name, drafter_name) in [
            (
                "Ternary-Bonsai-27B-Q2_g64.gguf",
                "Ternary-Bonsai-27B-dspark-Q4_1.gguf",
            ),
            ("Bonsai-27B-Q1_0.gguf", "Bonsai-27B-dspark-Q4_1.gguf"),
        ] {
            let dir = tempdir().unwrap();
            let model = dir.path().join(model_name);
            let dspark_q4 = dir.path().join(drafter_name);
            let mmproj = dir.path().join("Ternary-Bonsai-27B-mmproj-Q8_0.gguf");
            std::fs::write(&model, b"model").unwrap();
            std::fs::write(&dspark_q4, b"draft").unwrap();
            std::fs::write(&mmproj, b"projector").unwrap();
            assert_eq!(
                draft_model_for_model(&model),
                None,
                "auto-attached incompatible drafter for {model_name}"
            );
        }
    }

    fn descriptor(id: &str, name: &str, size: u64) -> ModelDescriptor {
        ModelDescriptor {
            operations: vec!["chat".into()],
            id: id.to_owned(),
            name: name.to_owned(),
            engine: "llama.cpp".to_owned(),
            capabilities: ModelCapabilities::default(),
            size_bytes: Some(size),
            read_only: false,
            library_label: None,
        }
    }

    /// Repo names encode family, size, and instruction variant; a family key
    /// must agree between the installed models of one publisher without
    /// crossing into a different model family.
    #[test]
    fn family_keys_agree_within_a_publisher() {
        assert_eq!(
            family_key("gguf:unsloth/Qwen3.5-27B-GGUF/Qwen3.5-27B-UD-Q4_K_M.gguf").as_deref(),
            Some("qwen3.5")
        );
        assert_eq!(
            family_key("gguf:unsloth/Qwen3.5-0.8B-Instruct-GGUF/x.gguf").as_deref(),
            Some("qwen3.5")
        );
        assert_eq!(
            family_key("gguf:unsloth/Gemma-4-26B-A4B-it-GGUF/x.gguf").as_deref(),
            Some("gemma-4")
        );
        assert_eq!(
            family_key("gguf:unsloth/Gemma-4-4B-GGUF/x.gguf").as_deref(),
            Some("gemma-4")
        );
        // A different generation is a different family, not a draft.
        assert_ne!(
            family_key("gguf:unsloth/Gemma-4-4B-GGUF/x.gguf"),
            family_key("gguf:unsloth/Gemma-3-4B-GGUF/x.gguf")
        );
        // The ternary Bonsai keeps its own identity.
        assert_eq!(
            family_key("gguf:prism-ml/Ternary-Bonsai-27B-gguf/x.gguf").as_deref(),
            Some("ternary-bonsai")
        );
    }

    /// The library draft picker offers same-directory drafter companions and
    /// smaller same-family installed models, never unrelated ones, and the
    /// auto rule points at the compatible companion.
    #[test]
    fn draft_options_list_companions_and_same_family_models() {
        let dir = tempdir().unwrap();
        let root = gguf_root(dir.path());
        let primary = root
            .join("unsloth")
            .join("Qwen3.5-27B-GGUF")
            .join("Qwen3.5-27B-Q4_K_M.gguf");
        let drafter = root
            .join("unsloth")
            .join("Qwen3.5-27B-GGUF")
            .join("Qwen3.5-27B-dspark-Q4.gguf");
        let small = root
            .join("unsloth")
            .join("Qwen3.5-0.8B-GGUF")
            .join("Qwen3.5-0.8B-Q8_0.gguf");
        let unrelated = root
            .join("unsloth")
            .join("Llama-3-8B-GGUF")
            .join("Llama-3-8B-Q4_K_M.gguf");
        for file in [&primary, &drafter, &small, &unrelated] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"model").unwrap();
        }
        let primary_id = model_id_for_path(&root, &primary).unwrap();
        let models = vec![
            descriptor(&primary_id, "Qwen 3.5 27B", 16_000_000_000),
            descriptor(
                &model_id_for_path(&root, &small).unwrap(),
                "Qwen 3.5 0.8B",
                500_000_000,
            ),
            descriptor(
                &model_id_for_path(&root, &unrelated).unwrap(),
                "Llama 3 8B",
                5_000_000_000,
            ),
        ];

        let options = draft_options_for_model(dir.path(), &[], &primary_id, &models, None);
        let companion = options
            .options
            .iter()
            .find(|option| option.kind == "companion")
            .expect("companion drafter listed");
        assert_eq!(companion.value, "Qwen3.5-27B-dspark-Q4.gguf");
        assert!(companion.loadable);
        let family = options
            .options
            .iter()
            .find(|option| option.kind == "family")
            .expect("same-family model listed");
        assert!(family.value.contains("Qwen3.5-0.8B-Q8_0.gguf"));
        assert!(family.loadable);
        assert!(
            options
                .options
                .iter()
                .all(|option| !option.value.contains("Llama-3-8B")),
            "unrelated family must not be offered"
        );
        // The auto rule selects the compatible companion, and the library shows
        // that as the current (unconfigured) state.
        assert_eq!(
            options.auto.as_ref().map(|option| option.value.as_str()),
            Some("Qwen3.5-27B-dspark-Q4.gguf")
        );
        assert_eq!(options.current, "auto");

        // An explicit "none" is distinct from auto, and a picked companion is
        // shown as custom with its label.
        let none = draft_options_for_model(dir.path(), &[], &primary_id, &models, Some("none"));
        assert_eq!(none.current, "none");
        let picked = draft_options_for_model(
            dir.path(),
            &[],
            &primary_id,
            &models,
            Some("Qwen3.5-27B-dspark-Q4.gguf"),
        );
        assert_eq!(picked.current, "custom");
        assert_eq!(
            picked.current_label.as_deref(),
            Some("Qwen3.5-27B-dspark-Q4.gguf")
        );
    }

    /// A sharded build in its quant folder shares drafts and projectors with the
    /// repository folder above it.
    #[test]
    fn auto_companions_are_found_above_a_quant_folder() {
        let dir = tempdir().unwrap();
        let root = gguf_root(dir.path());
        let repo = root.join("unsloth").join("Qwen4-35B-A3B-GGUF");
        let model = repo.join("UD-IQ3_S/Qwen4-35B-A3B-UD-IQ3_S-00001-of-00002.gguf");
        let draft = repo.join("MTP/dflash-Qwen4-35B-A3B-Q4_K_M.gguf");
        let projector = repo.join("mmproj-BF16.gguf");
        for (path, bytes) in [
            (&model, 9),
            (&draft, 1),
            (&repo.join("MTP/mtp-Qwen4-35B-A3B-Q8_0.gguf"), 2),
            (&projector, 1),
            (&repo.join("mmproj-F32.gguf"), 2),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; bytes]).unwrap();
        }
        let id = model_id_for_path(&root, &model).unwrap();

        let drafts = draft_options_for_model(dir.path(), &[], &id, &[], None);
        assert_eq!(drafts.options.len(), 2);
        assert_eq!(Path::new(&drafts.auto.unwrap().value), draft);

        let projectors = projector_options_for_model(dir.path(), &[], &id);
        assert_eq!(projectors.options.len(), 2);
        assert_eq!(Path::new(&projectors.auto.unwrap().value), projector);

        // The projector makes it a vision model, in Brazier's own library and
        // in one the user added.
        let sees_images = |models: &[ModelDescriptor]| {
            assert_eq!(models.len(), 1);
            models[0].capabilities.input_modalities == ["text", "image"]
        };
        assert!(sees_images(&list_local_models(dir.path(), &[]).unwrap()));
        let elsewhere = tempdir().unwrap();
        assert!(sees_images(
            &list_local_models(elsewhere.path(), std::slice::from_ref(&root)).unwrap()
        ));
    }

    #[test]
    fn detects_native_audio_llms_not_whisper_asr() {
        assert!(looks_like_native_audio_model(
            "Qwen2-Audio-7B-Instruct",
            None
        ));
        assert!(looks_like_native_audio_model("ultravox-v0.5", None));
        assert!(!looks_like_native_audio_model(
            "ggml-whisper-large-v3",
            None
        ));
        assert!(!looks_like_native_audio_model(
            "nemotron-3.5-asr-streaming-0.6b",
            None
        ));
        assert!(!looks_like_native_audio_model("ordinary-chat-q4_k_m", None));
    }

    #[test]
    fn rejects_path_traversal_in_model_id() {
        let dir = tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "gguf:../escape.gguf", &[]).is_err());
        assert!(path_for_model_id(dir.path(), "gguf:/abs.gguf", &[]).is_err());
        assert!(validate_filename("../x.gguf").is_err());
        assert!(validate_filename("ok/nested-q4_k_m.gguf").is_ok());
        assert!(validate_repo_id("../evil/name").is_err());
        // Two segments passes the owner/name shape, and `.` matched the allowed
        // character set, so these walked out of the store when joined to it.
        assert!(validate_repo_id("../evil").is_err());
        assert!(validate_repo_id("../..").is_err());
        assert!(validate_repo_id("./x").is_err());
        // Dots inside a name are ordinary and stay allowed.
        assert!(validate_repo_id("owner/model.v2").is_ok());
        assert!(validate_repo_id("mlx-community/nemotron-3.5-asr-streaming-0.6b").is_ok());
    }

    #[test]
    fn snapshot_files_are_not_held_to_the_gguf_rule() {
        // The GGUF store's filename rule and the snapshot stores' path rule are
        // different checks; using the former on a snapshot rejects every file.
        assert!(validate_filename("config.json").is_err());
        assert!(validate_relative_path("config.json").is_ok());
        assert!(validate_relative_path("model.safetensors").is_ok());
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("/abs").is_err());
    }

    #[test]
    fn prefers_balanced_quants() {
        let names = vec![
            "model-f16.gguf".into(),
            "model-q8_0.gguf".into(),
            "model-q4_k_m.gguf".into(),
            "readme.md".into(),
        ];
        assert_eq!(
            prefer_gguf_filename(&names).as_deref(),
            Some("model-q4_k_m.gguf")
        );
    }

    /// A projector or drafter is not the model; the default download must never
    /// be one, even when its quant matches a preferred marker like `q8_0`.
    #[test]
    fn companions_are_never_the_preferred_download() {
        let names = vec![
            "Ternary-Bonsai-27B-mmproj-Q8_0.gguf".into(),
            "Ternary-Bonsai-27B-dspark-Q4_1.gguf".into(),
            "Ternary-Bonsai-27B-Q2_0.gguf".into(),
            "Ternary-Bonsai-27B-Q2_g64.gguf".into(),
            "Ternary-Bonsai-27B-F16.gguf".into(),
            "Ternary-Bonsai-27B-PQ2_0.gguf".into(),
        ];
        assert_eq!(
            prefer_gguf_filename(&names).as_deref(),
            Some("Ternary-Bonsai-27B-Q2_g64.gguf")
        );
    }

    /// The 1-bit Bonsai pack uses PrismML's `q1_0` name; without an entry in
    /// the preferred list the shortest-name fallback would pick the 53.8GB F16.
    #[test]
    fn one_bit_bonsai_prefers_the_mainline_pack() {
        let names = vec![
            "Bonsai-27B-mmproj-Q8_0.gguf".into(),
            "Bonsai-27B-dspark-Q4_1.gguf".into(),
            "Bonsai-27B-F16.gguf".into(),
            "Bonsai-27B-Q1_0.gguf".into(),
        ];
        assert_eq!(
            prefer_gguf_filename(&names).as_deref(),
            Some("Bonsai-27B-Q1_0.gguf")
        );
    }

    #[test]
    fn companion_markers_cover_projectors_and_drafters() {
        assert!(is_companion_filename("mmproj-F16.gguf"));
        assert!(is_companion_filename(
            "nested/path/Bonsai-27B-dspark-Q4_1.gguf"
        ));
        assert!(is_companion_filename("model-mtp-draft.gguf"));
        assert!(!is_companion_filename("model-Q2_g64.gguf"));
        assert!(!is_companion_filename("model-Q1_0.gguf"));
        assert!(!is_companion_filename("model-Q4_K_M.gguf"));
    }

    #[test]
    fn infers_thinking_model_reasoning_modes() {
        for (template, expected) in [
            (
                "{% if reasoning_effort not in ('fast','deep') %}",
                "effort:fast effort:deep",
            ),
            (
                "{% set effort_map = {'a': 2, 'b': 5} %}{{ reasoning_effort }}",
                "effort:a effort:b",
            ),
            (
                "{{ reasoning_effort if reasoning_effort in ['a','b'] else 'c' }}",
                "effort:a effort:b effort:c",
            ),
            ("{% if enable_thinking %}", "off on"),
            ("{{ thinking_budget_tokens }}", "off on budget"),
            ("{# enable_thinking #} reasoning_effort", ""),
        ] {
            let (enabled, modes) = infer_reasoning_profile(template);
            assert_eq!(enabled, !expected.is_empty());
            assert_eq!(modes.join(" "), expected);
        }
    }

    #[test]
    fn managed_repo_id_extracts_hf_repo() {
        assert_eq!(
            managed_repo_id("mlx:mlx-community/Qwen2.5-0.5B-Instruct"),
            Some("mlx-community/Qwen2.5-0.5B-Instruct".into())
        );
        assert_eq!(
            managed_repo_id("gguf:unsloth/Tiny-GGUF/model-Q4_K_M.gguf"),
            Some("unsloth/Tiny-GGUF".into())
        );
        assert_eq!(
            managed_repo_id("gguf-ext:0:owner/repo/file.gguf"),
            Some("owner/repo".into())
        );
        assert_eq!(
            managed_repo_id(
                "gguf-ext:0:models--unsloth--Tiny-GGUF/snapshots/abc/model-Q4_K_M.gguf"
            ),
            Some("unsloth/Tiny-GGUF".into())
        );
    }

    #[test]
    fn resolve_mlx_launch_kind_prefers_config() {
        let dir = tempdir().unwrap();
        let root = mlx_root(dir.path());
        let model = root.join("acme/vision");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(
            model.join("config.json"),
            r#"{"model_type":"llava","vision_config":{"hidden_size":1024}}"#,
        )
        .unwrap();
        std::fs::write(model.join("weights.safetensors"), b"mlx").unwrap();
        let (kind, notice) = resolve_mlx_launch_kind(dir.path(), "mlx:acme/vision", &[]).unwrap();
        assert_eq!(kind, MlxKind::Vlm);
        assert!(notice.is_some());
    }

    #[test]
    fn detect_mlx_kind_reads_config() {
        let dir = tempdir().unwrap();
        let text = dir.path().join("text");
        std::fs::create_dir_all(&text).unwrap();
        std::fs::write(text.join("config.json"), r#"{"model_type":"qwen2"}"#).unwrap();
        std::fs::write(text.join("weights.safetensors"), b"mlx").unwrap();
        assert_eq!(detect_mlx_kind(&text), MlxKind::Lm);

        let vision = dir.path().join("vision");
        std::fs::create_dir_all(&vision).unwrap();
        std::fs::write(
            vision.join("config.json"),
            r#"{"model_type":"llava","vision_config":{"hidden_size":1024}}"#,
        )
        .unwrap();
        std::fs::write(vision.join("weights.safetensors"), b"mlx").unwrap();
        assert_eq!(detect_mlx_kind(&vision), MlxKind::Vlm);
    }

    #[test]
    fn lists_mlx_models_with_correct_engine() {
        let dir = tempdir().unwrap();
        let root = mlx_root(dir.path());
        let text = root.join("acme/text");
        std::fs::create_dir_all(&text).unwrap();
        std::fs::write(text.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        std::fs::write(text.join("model.safetensors"), b"mlx").unwrap();
        let models = list_mlx_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "mlx:acme/text");
        assert_eq!(models[0].engine, "mlx-lm");
    }

    /// Snapshot files are promoted into the model directory as they land, so
    /// a half-downloaded sharded model has a config and some shards.
    #[test]
    fn a_sharded_mlx_model_is_installed_only_with_every_shard() {
        let dir = tempdir().unwrap();
        let model = mlx_root(dir.path()).join("acme/sharded");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        std::fs::write(
            model.join("model.safetensors.index.json"),
            r#"{"metadata":{},"weight_map":{
                "a.weight":"model-00001-of-00002.safetensors",
                "b.weight":"model-00002-of-00002.safetensors",
                "c.weight":"model-00002-of-00002.safetensors"}}"#,
        )
        .unwrap();
        std::fs::write(model.join("model-00001-of-00002.safetensors"), b"mlx").unwrap();
        assert!(!directory_is_mlx_model(&model));
        assert!(list_mlx_models(dir.path()).unwrap().is_empty());

        std::fs::write(model.join("model-00002-of-00002.safetensors"), b"mlx").unwrap();
        assert!(directory_is_mlx_model(&model));
    }

    #[test]
    fn an_mlx_snapshot_still_downloading_is_not_installed() {
        let dir = tempdir().unwrap();
        let model = mlx_root(dir.path()).join("acme/single");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        std::fs::write(model.join("model.safetensors"), b"mlx").unwrap();
        std::fs::write(model.join(INCOMPLETE_SNAPSHOT_MARKER), b"").unwrap();
        assert!(!directory_is_mlx_model(&model));
        assert!(list_mlx_models(dir.path()).unwrap().is_empty());

        std::fs::remove_file(model.join(INCOMPLETE_SNAPSHOT_MARKER)).unwrap();
        assert!(directory_is_mlx_model(&model));
    }

    #[test]
    fn lists_external_mlx_model_dirs() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        let model_dir = external.join("vendor/my-mlx");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        std::fs::write(model_dir.join("weights.safetensors"), b"mlx").unwrap();
        let extra = vec![external.clone()];
        let models = list_local_models(dir.path(), &extra).unwrap();
        assert_eq!(models.len(), 1);
        assert!(models[0].id.starts_with("mlx-ext:0:"));
        assert_eq!(models[0].engine, "mlx-lm");
        assert!(models[0].read_only);
    }

    #[test]
    fn lists_external_library_gguf_files() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        let file = external.join("vendor/model-q4_k_m.gguf");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"gguf").unwrap();
        let extra = vec![external.clone()];
        let models = list_local_models(dir.path(), &extra).unwrap();
        assert_eq!(models.len(), 1);
        assert!(models[0].id.starts_with("gguf-ext:0:"));
        assert!(models[0].read_only);
        assert_eq!(
            path_for_model_id(dir.path(), &models[0].id, &extra).unwrap(),
            std::fs::canonicalize(&file).unwrap()
        );
    }

    #[test]
    fn dedupes_when_library_path_overlaps_primary_store() {
        let dir = tempdir().unwrap();
        let root = gguf_root(dir.path());
        let file = root.join("shared/model.gguf");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"gguf").unwrap();
        let models = list_local_models(dir.path(), std::slice::from_ref(&root)).unwrap();
        assert_eq!(models.len(), 1);
        assert!(models[0].id.starts_with("gguf:"));
        assert!(!models[0].read_only);
    }

    #[test]
    fn deleting_external_gguf_removes_the_file_and_keeps_the_library_root() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        let file = external.join("vendor/model-q4.gguf");
        let projector = external.join("vendor/mmproj-f16.gguf");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"weights").unwrap();
        std::fs::write(&projector, b"proj").unwrap();
        let extra = vec![external.clone()];
        let id = model_id_for_external_path(0, &external, &file).unwrap();
        delete_model(dir.path(), &id, &extra).unwrap();
        assert!(!file.exists());
        assert!(!projector.exists());
        assert!(external.exists());
    }

    #[test]
    fn deleting_one_external_quant_keeps_a_shared_projector() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        let q4 = external.join("vendor/model-q4.gguf");
        let q8 = external.join("vendor/model-q8.gguf");
        let projector = external.join("vendor/mmproj-f16.gguf");
        std::fs::create_dir_all(q4.parent().unwrap()).unwrap();
        std::fs::write(&q4, b"q4").unwrap();
        std::fs::write(&q8, b"q8").unwrap();
        std::fs::write(&projector, b"proj").unwrap();
        let extra = vec![external.clone()];
        let id = model_id_for_external_path(0, &external, &q4).unwrap();
        delete_model(dir.path(), &id, &extra).unwrap();
        assert!(!q4.exists());
        assert!(q8.exists());
        assert!(projector.exists());
    }

    #[test]
    fn deleting_external_gguf_rejects_parent_segments() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        std::fs::create_dir_all(&external).unwrap();
        let error = delete_model(dir.path(), "gguf-ext:0:../secret.gguf", &[external])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("invalid model key") || error.contains("parent"),
            "{error}"
        );
    }

    #[test]
    fn deleting_external_mlx_removes_the_model_directory() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        let model_dir = external.join("vendor/my-mlx");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        std::fs::write(model_dir.join("weights.safetensors"), b"mlx").unwrap();
        let extra = vec![external.clone()];
        let id = model_id_for_external_mlx(MlxKind::Lm, 0, &external, &model_dir).unwrap();
        delete_model(dir.path(), &id, &extra).unwrap();
        assert!(!model_dir.exists());
        assert!(external.exists());
    }

    #[test]
    fn deleting_a_projector_keeps_the_weights() {
        let dir = tempdir().unwrap();
        let model = download_destination(dir.path(), "acme/vision", "model-q4.gguf").unwrap();
        let projector = download_destination(dir.path(), "acme/vision", "mmproj-f16.gguf").unwrap();
        let other = download_destination(dir.path(), "acme/vision", "mmproj-q8.gguf").unwrap();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        std::fs::write(&projector, b"proj").unwrap();
        std::fs::write(&other, b"other").unwrap();
        let id = "gguf:acme/vision/model-q4.gguf";
        delete_projectors(dir.path(), id, &[], Some("mmproj-f16.gguf")).unwrap();
        assert!(model.exists());
        assert!(!projector.exists());
        assert!(other.exists());
        delete_projectors(dir.path(), id, &[], None).unwrap();
        assert!(model.exists());
        assert!(!other.exists());
    }

    #[test]
    fn projector_destination_rejects_weights_and_stays_beside_an_external_model() {
        let dir = tempdir().unwrap();
        let external = dir.path().join("external");
        let model = external.join("org/repo/model-q4.gguf");
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        let extra = vec![external.clone()];
        let id = model_id_for_external_path(0, &external, &model).unwrap();
        let destination =
            projector_destination(dir.path(), &id, "nested/mmproj-f16.gguf", &extra).unwrap();
        assert_eq!(
            destination,
            std::fs::canonicalize(model.parent().unwrap())
                .unwrap()
                .join("mmproj-f16.gguf")
        );
        let error = projector_destination(dir.path(), &id, "model-q4.gguf", &extra)
            .unwrap_err()
            .to_string();
        assert!(error.contains("mmproj"), "{error}");
    }

    #[test]
    fn attach_local_projector_copies_beside_the_model() {
        let dir = tempdir().unwrap();
        let model = download_destination(dir.path(), "acme/vision", "model-q4.gguf").unwrap();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"weights").unwrap();
        let source = dir.path().join("incoming-mmproj-f16.gguf");
        std::fs::write(&source, b"projector").unwrap();
        let copied =
            attach_local_projector(dir.path(), "gguf:acme/vision/model-q4.gguf", &[], &source)
                .unwrap();
        assert_eq!(
            copied,
            model.parent().unwrap().join("incoming-mmproj-f16.gguf")
        );
        assert_eq!(std::fs::read(&copied).unwrap(), b"projector");
        assert!(source.exists());
        let projectors = projectors_for_model(dir.path(), "gguf:acme/vision/model-q4.gguf", &[]);
        assert_eq!(projectors.len(), 1);
        assert_eq!(projectors[0].name, "incoming-mmproj-f16.gguf");
        assert_eq!(projectors[0].size_bytes, b"projector".len() as u64);
    }
}
