//! Moshi-protocol and PersonaPlex full-duplex realtime voice engine.
//!
//! Manages the isolated Python environment and `moshi.server` process. The
//! WebSocket itself is proxied from the HTTP layer, not here.
//!
//! ## Moshi WebSocket wire protocol
//!
//! Once connected to `/api/chat`, every message is a binary WebSocket frame
//! whose first byte is a tag identifying the frame kind:
//!
//! | tag    | direction         | payload                                        |
//! |--------|-------------------|-------------------------------------------------|
//! | `0x00` | server -> client  | handshake, sent once as the first frame         |
//! | `0x01` | bidirectional     | Opus-encoded audio                              |
//! | `0x02` | server -> client  | UTF-8 text (inner monologue / transcript delta) |
//!
//! See [`protocol`] for the tag constants.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use tokio::{process::Child, sync::Mutex};
use uuid::Uuid;

use crate::{
    builds, models_store,
    types::{ModelCapabilities, ModelDescriptor},
};

pub const ENGINE: &str = "personaplex";
/// Apple Silicon MLX port (`mu-hashmi/personaplex-mlx`); same Moshi wire protocol.
pub const ENGINE_MLX: &str = "personaplex-mlx";
/// vLLM-Omni full-duplex realtime voice server (e.g. Fish Realtime1-Mini).
pub const ENGINE_VLLM_OMNI: &str = "vllm-omni";
/// Experimental Apple Silicon MLX realtime voice server for Fish Realtime1-Mini.
pub const ENGINE_FISH_MLX: &str = "fish-mlx";

/// Default Hugging Face checkpoints for Fish Realtime1-Mini on vLLM-Omni.
pub const FISH_REALTIME_THINKER_REPO: &str = "fishaudio/realtime1-mini-thinker";
pub const FISH_REALTIME_ATD_REPO: &str = "fishaudio/realtime1-mini-atd";
pub const FISH_REALTIME_TALKER_REPO: &str = "fishaudio/s2-pro";
/// Experimental community 4-bit MLX Thinker and 8-bit MLX S2-Pro checkpoints.
pub const FISH_REALTIME_MLX_THINKER_REPO: &str = "pratikgx/realtime1-mini-thinker-mlx-4bit";
pub const FISH_REALTIME_MLX_TALKER_REPO: &str = "mlx-community/fish-audio-s2-pro-8bit";
pub const FISH_REALTIME_DEPLOY_CONFIG: &str = "fish_realtime_duplex_s2_pro.yaml";
pub const FISH_LICENSE_ID: &str = "fish-audio-realtime1-mini-s2-pro";
pub const FISH_LICENSE_VERSION: &str = "community-1.1+research-2026-03-07";

pub fn is_fish_model_repo(repo_id: &str) -> bool {
    let lower = repo_id.trim().to_ascii_lowercase();
    lower.starts_with("fishaudio/")
        || lower == FISH_REALTIME_THINKER_REPO
        || lower == FISH_REALTIME_ATD_REPO
        || lower == FISH_REALTIME_TALKER_REPO
        || lower == FISH_REALTIME_MLX_THINKER_REPO
        || lower == FISH_REALTIME_MLX_TALKER_REPO
        || lower.starts_with("mlx-community/fish-audio-s2-pro")
}

/// Weight quantization the MLX backend runs at; 4-bit is the practical
/// default for on-device Apple Silicon.
const MLX_QUANTIZATION: u8 = 4;

/// Which Python package backs a given voice interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceBackend {
    /// NVIDIA PersonaPlex / Kyutai `moshi.server` (Linux CUDA).
    Moshi,
    /// `personaplex_mlx.local_web` (macOS Apple Silicon).
    Mlx,
    /// `vllm_omni` full-duplex OpenAI Realtime server (`vllm serve --omni`).
    VllmOmni,
    /// Experimental `brazier_fish_mlx` Apple Silicon MLX OpenAI Realtime server.
    FishMlx,
}

impl VoiceBackend {
    pub fn engine_name(self) -> &'static str {
        match self {
            Self::Moshi => ENGINE,
            Self::Mlx => ENGINE_MLX,
            Self::VllmOmni => ENGINE_VLLM_OMNI,
            Self::FishMlx => ENGINE_FISH_MLX,
        }
    }

    pub fn wire_protocol(self) -> &'static str {
        match self {
            Self::Moshi | Self::Mlx => "moshi",
            Self::VllmOmni | Self::FishMlx => "openai-realtime-duplex",
        }
    }

    pub fn supports_native_tools(self) -> bool {
        matches!(self, Self::VllmOmni | Self::FishMlx)
    }

    pub fn is_openai_realtime_duplex(self) -> bool {
        matches!(self, Self::VllmOmni | Self::FishMlx)
    }
}

/// Moshi WebSocket wire protocol frame type tags (first byte of every frame).
pub mod protocol {
    /// Server -> client handshake, sent once as the first frame after connect.
    pub const HANDSHAKE: u8 = 0x00;
    /// Bidirectional Opus-encoded audio frame.
    pub const AUDIO: u8 = 0x01;
    /// Server -> client UTF-8 text frame (inner monologue / transcript delta).
    pub const TEXT: u8 = 0x02;
}

// ---------------------------------------------------------------------------
// Model store: `personaplex:{owner}/{name}` snapshots under
// `data_dir/models/personaplex/`.
// ---------------------------------------------------------------------------

pub fn models_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("personaplex")
}

pub fn vllm_omni_models_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("vllm-omni")
}

pub fn fish_mlx_models_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("fish-mlx")
}

/// Stable model id for a downloaded PersonaPlex/Moshi snapshot.
///
/// Format: `personaplex:{owner}/{name}`.
pub fn model_id_for_repo(repo_id: &str) -> anyhow::Result<String> {
    models_store::validate_repo_id(repo_id)?;
    Ok(format!("{ENGINE}:{repo_id}"))
}

/// Stable model id for a vLLM-Omni voice model (e.g. Fish Realtime1-Mini).
///
/// Format: `vllm-omni:{owner}/{name}`.
pub fn vllm_omni_model_id_for_repo(repo_id: &str) -> anyhow::Result<String> {
    models_store::validate_repo_id(repo_id)?;
    Ok(format!("{ENGINE_VLLM_OMNI}:{repo_id}"))
}

pub fn is_vllm_omni_model_id(model_id: &str) -> bool {
    model_id.starts_with(&format!("{ENGINE_VLLM_OMNI}:"))
}

pub fn repo_id_for_vllm_omni_model_id(model_id: &str) -> anyhow::Result<&str> {
    let repo_id = model_id
        .strip_prefix(&format!("{ENGINE_VLLM_OMNI}:"))
        .ok_or_else(|| anyhow::anyhow!("not a vLLM-Omni model id: {model_id}"))?;
    models_store::validate_repo_id(repo_id)?;
    Ok(repo_id)
}

/// Stable model id for an experimental Fish MLX voice snapshot.
///
/// Format: `fish-mlx:{owner}/{name}`.
pub fn fish_mlx_model_id_for_repo(repo_id: &str) -> anyhow::Result<String> {
    models_store::validate_repo_id(repo_id)?;
    Ok(format!("{ENGINE_FISH_MLX}:{repo_id}"))
}

pub fn is_fish_mlx_model_id(model_id: &str) -> bool {
    model_id.starts_with(&format!("{ENGINE_FISH_MLX}:"))
}

pub fn repo_id_for_fish_mlx_model_id(model_id: &str) -> anyhow::Result<&str> {
    let repo_id = model_id
        .strip_prefix(&format!("{ENGINE_FISH_MLX}:"))
        .ok_or_else(|| anyhow::anyhow!("not a Fish MLX model id: {model_id}"))?;
    models_store::validate_repo_id(repo_id)?;
    Ok(repo_id)
}

/// Resolve a `personaplex:...`, `vllm-omni:...`, or `fish-mlx:...` model id to an on-disk snapshot directory.
pub fn path_for_model_id(data_dir: &Path, model_id: &str) -> anyhow::Result<PathBuf> {
    if let Some(repo_id) = model_id.strip_prefix(&format!("{ENGINE_VLLM_OMNI}:")) {
        models_store::validate_repo_id(repo_id)?;
        let path = vllm_omni_models_root(data_dir).join(repo_id);
        anyhow::ensure!(
            path.is_dir() && directory_is_personaplex_model(&path),
            "vLLM-Omni model not found: {model_id}"
        );
        return Ok(path);
    }
    if let Some(repo_id) = model_id.strip_prefix(&format!("{ENGINE_FISH_MLX}:")) {
        models_store::validate_repo_id(repo_id)?;
        let path = fish_mlx_models_root(data_dir).join(repo_id);
        anyhow::ensure!(
            path.is_dir() && directory_is_personaplex_model(&path),
            "Fish MLX model not found: {model_id}"
        );
        return Ok(path);
    }
    let repo_id = model_id
        .strip_prefix(&format!("{ENGINE}:"))
        .ok_or_else(|| anyhow::anyhow!("not a voice model id: {model_id}"))?;
    models_store::validate_repo_id(repo_id)?;
    let path = models_root(data_dir).join(repo_id);
    anyhow::ensure!(
        path.is_dir() && directory_is_personaplex_model(&path),
        "PersonaPlex model not found: {model_id}"
    );
    Ok(path)
}

pub fn download_root(data_dir: &Path, repo_id: &str) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    Ok(models_root(data_dir).join(repo_id))
}

pub fn vllm_omni_download_root(data_dir: &Path, repo_id: &str) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    Ok(vllm_omni_models_root(data_dir).join(repo_id))
}

pub fn fish_mlx_download_root(data_dir: &Path, repo_id: &str) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    Ok(fish_mlx_models_root(data_dir).join(repo_id))
}

/// Destination path for one file inside a PersonaPlex/Moshi snapshot.
///
/// Unlike the GGUF store, Moshi checkpoints ship `config.json`, tokenizer,
/// and `.safetensors`/`.pt` weight files, so filenames are validated as
/// plain relative paths rather than requiring a specific extension.
pub fn download_destination(
    data_dir: &Path,
    repo_id: &str,
    filename: &str,
) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    models_store::validate_relative_path(filename)?;
    Ok(models_root(data_dir).join(repo_id).join(filename))
}

pub fn vllm_omni_download_destination(
    data_dir: &Path,
    repo_id: &str,
    filename: &str,
) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    models_store::validate_relative_path(filename)?;
    Ok(vllm_omni_models_root(data_dir).join(repo_id).join(filename))
}

pub fn fish_mlx_download_destination(
    data_dir: &Path,
    repo_id: &str,
    filename: &str,
) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    models_store::validate_relative_path(filename)?;
    Ok(fish_mlx_models_root(data_dir).join(repo_id).join(filename))
}

fn is_vllm_omni_companion_repo(repo_id: &str) -> bool {
    repo_id.eq_ignore_ascii_case(FISH_REALTIME_ATD_REPO)
        || repo_id.eq_ignore_ascii_case(FISH_REALTIME_TALKER_REPO)
}

fn is_fish_mlx_companion_repo(repo_id: &str) -> bool {
    let lower = repo_id.trim().to_ascii_lowercase();
    lower == FISH_REALTIME_MLX_TALKER_REPO || lower.starts_with("mlx-community/fish-audio-s2-pro")
}

/// Heuristic check that a directory holds a usable Moshi/PersonaPlex checkpoint.
pub fn directory_is_personaplex_model(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    dir.read_dir()
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.ends_with(".safetensors") || name.ends_with(".pt") || name.ends_with(".bin")
        })
}

/// List on-disk PersonaPlex/Moshi and vLLM-Omni voice snapshots.
pub fn list_models(data_dir: &Path) -> anyhow::Result<Vec<ModelDescriptor>> {
    let mut models = Vec::new();

    for (root, engine, native_tools, skip_companions) in [
        (models_root(data_dir), ENGINE, false, false),
        (
            vllm_omni_models_root(data_dir),
            ENGINE_VLLM_OMNI,
            true,
            true,
        ),
        (fish_mlx_models_root(data_dir), ENGINE_FISH_MLX, true, true),
    ] {
        if !root.exists() {
            continue;
        }
        for org in std::fs::read_dir(&root).with_context(|| format!("read {}", root.display()))? {
            let org = org?;
            if !org.path().is_dir() {
                continue;
            }
            let org_name = org.file_name().to_string_lossy().into_owned();
            for model_dir in std::fs::read_dir(org.path())
                .with_context(|| format!("read {}", org.path().display()))?
            {
                let model_dir = model_dir?;
                if !model_dir.path().is_dir() {
                    continue;
                }
                if !directory_is_personaplex_model(&model_dir.path()) {
                    continue;
                }
                let name = model_dir.file_name().to_string_lossy().into_owned();
                let repo_id = format!("{org_name}/{name}");
                if skip_companions
                    && ((engine == ENGINE_VLLM_OMNI && is_vllm_omni_companion_repo(&repo_id))
                        || (engine == ENGINE_FISH_MLX && is_fish_mlx_companion_repo(&repo_id)))
                {
                    continue;
                }
                let id = if engine == ENGINE_VLLM_OMNI {
                    vllm_omni_model_id_for_repo(&repo_id)?
                } else if engine == ENGINE_FISH_MLX {
                    fish_mlx_model_id_for_repo(&repo_id)?
                } else {
                    model_id_for_repo(&repo_id)?
                };
                let size = dir_size(&model_dir.path()).unwrap_or(0);
                models.push(ModelDescriptor {
                    operations: vec!["realtime-voice".into()],
                    id,
                    name: repo_id,
                    engine: engine.to_owned(),
                    capabilities: ModelCapabilities {
                        input_modalities: vec!["audio".into()],
                        output_modalities: vec!["audio".into(), "text".into()],
                        streaming: true,
                        tools: native_tools,
                        reasoning: native_tools,
                        max_context_length: None,
                        reasoning_modes: Vec::new(),
                        harmony: false,
                        audio_input: Some("native".into()),
                        computer_use: false,
                    },
                    size_bytes: Some(size),
                    read_only: false,
                    library_label: None,
                });
            }
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

fn dir_size(path: &Path) -> anyhow::Result<u64> {
    let mut total = 0_u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_file() {
            total += meta.len();
        } else if meta.is_dir() {
            total += dir_size(&entry.path())?;
        }
    }
    Ok(total)
}

// ---------------------------------------------------------------------------
// Local snapshot -> PersonaPlex-MLX launch flags.
//
// `personaplex_mlx.local_web` treats `--hf-repo` strictly as a Hugging Face
// repo id (it is handed to `huggingface_hub.hf_hub_download`), so a local
// snapshot directory cannot be passed there. Instead the repo id the snapshot
// came from is passed as `--hf-repo` and every asset already on disk is wired
// up through the explicit per-file flags.
// ---------------------------------------------------------------------------

/// Hugging Face repo id implied by a snapshot directory laid out as
/// `.../{owner}/{name}` (how [`download_root`] stores them).
fn repo_id_from_snapshot_dir(dir: &Path) -> Option<String> {
    let name = dir.file_name()?.to_str()?;
    let owner = dir.parent()?.file_name()?.to_str()?;
    let repo_id = format!("{owner}/{name}");
    models_store::validate_repo_id(&repo_id).ok()?;
    Some(repo_id)
}

/// Language-model weight file to load, preferring a pre-quantized variant
/// matching `quantized` so MLX skips the quantize-after-load pass.
fn snapshot_lm_weight(dir: &Path, quantized: u8) -> Option<PathBuf> {
    let prequantized = dir.join(format!("model.q{quantized}.safetensors"));
    if prequantized.is_file() {
        return Some(prequantized);
    }
    let full = dir.join("model.safetensors");
    full.is_file().then_some(full)
}

/// Mimi audio-tokenizer checkpoint (`tokenizer-{hash}-checkpoint{n}.safetensors`).
fn snapshot_mimi_weight(dir: &Path) -> Option<PathBuf> {
    dir.read_dir()
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            name.starts_with("tokenizer-") && name.ends_with(".safetensors")
        })
}

/// Directory of built-in voice prompts, extracting `voices.tgz` on first use.
///
/// Returns `None` when the snapshot has no voices archive, in which case the
/// server falls back to downloading it from `--hf-repo`.
fn snapshot_voice_prompt_dir(dir: &Path) -> Option<PathBuf> {
    let voices = dir.join("voices");
    if voices.is_dir() {
        return Some(voices);
    }
    let archive = dir.join("voices.tgz");
    if !archive.is_file() {
        return None;
    }
    let file = std::fs::File::open(&archive).ok()?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    // The archive already contains a single top-level `voices/` directory.
    tar.unpack(dir).ok()?;
    voices.is_dir().then_some(voices)
}

/// Resolve a preferred model id/path, falling back to the first on-disk snapshot.
pub fn resolve_model_path(data_dir: &Path, preferred: Option<&str>) -> Option<PathBuf> {
    if let Some(id) = preferred {
        if let Ok(path) = path_for_model_id(data_dir, id) {
            return Some(path);
        }
        let as_path = PathBuf::from(id);
        if as_path.is_dir() && directory_is_personaplex_model(&as_path) {
            return Some(as_path);
        }
    }
    list_models(data_dir)
        .ok()?
        .into_iter()
        .next()
        .and_then(|model| path_for_model_id(data_dir, &model.id).ok())
}

// ---------------------------------------------------------------------------
// Python resolution (mirrors `streaming_asr::resolve_python`).
// ---------------------------------------------------------------------------

/// Resolve the Python interpreter to use for realtime voice.
///
/// Prefers an explicit override, then the most recent completed source build
/// for `vllm-omni`, `personaplex`, or `personaplex-mlx`.
pub fn resolve_python(data_dir: &Path, override_path: Option<&str>) -> Option<PathBuf> {
    resolve_python_for_model(data_dir, override_path, None)
}

/// Resolve the Python interpreter matching a requested voice model id.
///
/// When `model_id` is a `vllm-omni:...` model, prefer an interpreter that
/// provides `vllm_omni`; when it is a `personaplex:...` model, prefer Moshi or
/// PersonaPlex-MLX.
pub fn resolve_python_for_model(
    data_dir: &Path,
    override_path: Option<&str>,
    model_id: Option<&str>,
) -> Option<PathBuf> {
    let want_vllm_omni = model_id.is_some_and(is_vllm_omni_model_id);
    let want_fish_mlx = model_id.is_some_and(is_fish_mlx_model_id);
    let want_personaplex = model_id.is_some_and(|id| id.starts_with(&format!("{ENGINE}:")));

    if let Some(path) = override_path
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        if !want_vllm_omni && !want_fish_mlx && !want_personaplex {
            return Some(path);
        }
        let backend = detect_backend(&path);
        if (want_vllm_omni && backend == Some(VoiceBackend::VllmOmni))
            || (want_fish_mlx && backend == Some(VoiceBackend::FishMlx))
            || (want_personaplex
                && matches!(backend, Some(VoiceBackend::Moshi | VoiceBackend::Mlx)))
        {
            return Some(path);
        }
    }

    let engines: &[&str] = if want_vllm_omni {
        &[ENGINE_VLLM_OMNI]
    } else if want_fish_mlx {
        &[ENGINE_FISH_MLX]
    } else if want_personaplex {
        &[ENGINE, ENGINE_MLX]
    } else {
        &[ENGINE_VLLM_OMNI, ENGINE_FISH_MLX, ENGINE, ENGINE_MLX]
    };

    for engine in engines {
        for (_, record) in builds::list_builds(data_dir, engine) {
            let path = PathBuf::from(&record.binary);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    // Fall back to the explicit override if no matching engine build exists yet
    // so callers get a clear backend mismatch error rather than "missing".
    override_path
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

fn python_has_module(python: &Path, module: &str) -> bool {
    if !python.is_file() {
        return false;
    }
    crate::runtime_process::std_command(python)
        .args(["-c", &format!("import {module}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Detect whether a Python env provides Moshi, PersonaPlex-MLX, vLLM-Omni, or Fish-MLX.
pub fn detect_backend(python: &Path) -> Option<VoiceBackend> {
    if python_has_module(python, "moshi") {
        Some(VoiceBackend::Moshi)
    } else if python_has_module(python, "personaplex_mlx") {
        Some(VoiceBackend::Mlx)
    } else if python_has_module(python, "vllm_omni") {
        Some(VoiceBackend::VllmOmni)
    } else if python_has_module(python, "brazier_fish_mlx") {
        Some(VoiceBackend::FishMlx)
    } else {
        None
    }
}

/// Verify that a Python interpreter can import a supported voice package.
pub fn python_appears_runnable(python: &Path) -> bool {
    detect_backend(python).is_some()
}

/// Whether realtime speech-to-speech looks usable with the given (already
/// resolved) Python interpreter and, optionally, a local model snapshot.
///
/// A model is not strictly required: both Moshi and PersonaPlex-MLX can fetch
/// a default checkpoint via Hugging Face when no local snapshot is selected.
pub fn realtime_voice_available(python: Option<&Path>, model: Option<&Path>) -> bool {
    let Some(python) = python else {
        return false;
    };
    if !python_appears_runnable(python) {
        return false;
    }
    model.is_none_or(Path::is_dir)
}

// ---------------------------------------------------------------------------
// Server lifecycle.
// ---------------------------------------------------------------------------

/// Build the client-facing WebSocket proxy URL for a running Moshi/MLX server.
pub fn proxy_ws_url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}/api/chat")
}

/// Build the client-facing WebSocket proxy URL for a running vLLM-Omni duplex server.
pub fn vllm_omni_proxy_ws_url(port: u16, model_ref: Option<&str>) -> String {
    let mut url = format!("ws://127.0.0.1:{port}/v1/realtime?duplex=1");
    if let Some(model) = model_ref.filter(|value| !value.trim().is_empty()) {
        url.push_str("&model=");
        for byte in model.as_bytes() {
            match *byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    url.push(*byte as char);
                }
                other => url.push_str(&format!("%{other:02X}")),
            }
        }
    }
    url
}

/// Options for launching a realtime voice server process.
#[derive(Debug, Clone, Default)]
pub struct VoiceLaunchOptions {
    /// Model reference passed to vLLM-Omni when no local snapshot path is used
    /// (for example `fishaudio/realtime1-mini-thinker`).
    pub model_ref: Option<String>,
    /// vLLM-Omni deployment config filename or path (defaults to Fish S2-Pro duplex).
    pub deploy_config: Option<String>,
    /// Persona / system-style text prompt (MLX `--text-prompt`; ignored by Moshi CLI).
    pub persona_text: Option<String>,
    /// Optional reference voice clip path (MLX `--voice-prompt`).
    pub voice_prompt: Option<PathBuf>,
    /// Built-in voice id when no clip is provided (MLX `--voice`, default NATF2).
    pub voice_id: Option<String>,
    /// Hugging Face token for gated model downloads on first run.
    pub hf_token: Option<String>,
    /// Weight quantisation in bits (MLX `-q`); 4 is the on-device default.
    pub quantization: Option<u8>,
    /// Arguments appended to the server's command line verbatim.
    pub extra_args: Vec<String>,
}

impl VoiceLaunchOptions {
    /// Lay a model's configured voice settings under whatever the session asked
    /// for, so a session that names nothing still starts the model the way it
    /// was configured.
    pub fn with_profile(mut self, profile: Option<&crate::model_settings::VoiceProfile>) -> Self {
        let Some(profile) = profile else { return self };
        if self
            .persona_text
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            self.persona_text = profile.persona_text.clone();
        }
        if self.voice_prompt.is_none() {
            self.voice_prompt = profile
                .voice_prompt_path
                .as_deref()
                .map(PathBuf::from)
                .filter(|path| path.is_file());
        }
        if self.voice_id.is_none() {
            self.voice_id = profile.voice_id.clone();
        }
        self.quantization = self.quantization.or(profile.quantization);
        self.extra_args.extend(profile.extra_args.iter().cloned());
        self
    }
}

/// A running Moshi, PersonaPlex-MLX, or vLLM-Omni voice process bound to loopback.
pub struct VoiceServer {
    child: Child,
    pub base_url: String,
    pub python: PathBuf,
    pub model_path: Option<PathBuf>,
    pub model_ref: Option<String>,
    pub backend: VoiceBackend,
}

fn has_cli_flag(args: &[String], flag: &str) -> bool {
    args.iter()
        .any(|arg| arg == flag || arg.starts_with(&format!("{flag}=")))
}

impl VoiceServer {
    /// Spawn the appropriate voice server on an ephemeral loopback port and
    /// wait for it to start accepting connections.
    pub async fn start(
        python: &Path,
        model_path: Option<&Path>,
        options: VoiceLaunchOptions,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            python.is_file(),
            "Voice Python interpreter missing: {}",
            python.display()
        );
        let backend = detect_backend(python).ok_or_else(|| {
            anyhow::anyhow!(
                "{} does not provide `vllm_omni`, `brazier_fish_mlx`, `moshi`, or `personaplex_mlx`",
                python.display()
            )
        })?;
        if let Some(path) = model_path {
            anyhow::ensure!(
                path.is_dir(),
                "Voice model directory missing: {}",
                path.display()
            );
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("reserve port for voice server")?;
        let port = listener.local_addr()?.port();
        drop(listener);

        let mut command = crate::runtime_process::command(python);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(token) = options.hf_token.as_deref() {
            command.env("HF_TOKEN", token);
            command.env("HUGGING_FACE_HUB_TOKEN", token);
        }

        let mut served_model_ref = options.model_ref.clone();

        match backend {
            VoiceBackend::Moshi => {
                command
                    .arg("-m")
                    .arg("moshi.server")
                    .arg("--host")
                    .arg("127.0.0.1")
                    .arg("--port")
                    .arg(port.to_string());
                if let Some(path) = model_path {
                    command.arg("--hf-repo").arg(path);
                }
            }
            VoiceBackend::Mlx => {
                let persona = options
                    .persona_text
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or("You are a helpful assistant.");
                command
                    .arg("-m")
                    .arg("personaplex_mlx.local_web")
                    .arg("--host")
                    .arg("127.0.0.1")
                    .arg("--port")
                    .arg(port.to_string())
                    .arg("--no-browser")
                    .arg("--text-prompt")
                    .arg(persona)
                    // 4-bit is the practical default for on-device Apple Silicon.
                    .arg("-q")
                    .arg(options.quantization.unwrap_or(MLX_QUANTIZATION).to_string())
                    // Clients talk to the WS proxy, never the bundled web UI;
                    // skipping it also avoids a `dist.tgz` download on startup.
                    .arg("--static")
                    .arg("none");
                if let Some(path) = options.voice_prompt.as_ref() {
                    command.arg("--voice-prompt").arg(path);
                } else {
                    let voice = options
                        .voice_id
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or("NATF2");
                    command.arg("--voice").arg(voice);
                }
                if let Some(dir) = model_path {
                    // `--hf-repo` must stay a repo id (the server downloads
                    // through it, and the 7B config fallback keys off its
                    // exact value); local files are passed file by file.
                    if let Some(repo_id) = repo_id_from_snapshot_dir(dir) {
                        command.arg("--hf-repo").arg(repo_id);
                    }
                    let config = dir.join("config.json");
                    if config.is_file() {
                        command.arg("--lm-config").arg(config);
                    }
                    let tokenizer = dir.join("tokenizer_spm_32k_3.model");
                    if tokenizer.is_file() {
                        command.arg("--tokenizer").arg(tokenizer);
                    }
                    // The weight file has to match the quantisation asked for,
                    // or the server loads one precision and is told another.
                    if let Some(weight) =
                        snapshot_lm_weight(dir, options.quantization.unwrap_or(MLX_QUANTIZATION))
                    {
                        command.arg("--moshi-weight").arg(weight);
                    }
                    if let Some(weight) = snapshot_mimi_weight(dir) {
                        command.arg("--mimi-weight").arg(weight);
                    }
                    if let Some(voices) = snapshot_voice_prompt_dir(dir) {
                        command.arg("--voice-prompt-dir").arg(voices);
                    }
                }
            }
            VoiceBackend::VllmOmni => {
                let model_arg = model_path
                    .map(|path| path.to_string_lossy().into_owned())
                    .or_else(|| {
                        options
                            .model_ref
                            .as_deref()
                            .filter(|value| !value.trim().is_empty())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| FISH_REALTIME_THINKER_REPO.to_owned());
                served_model_ref = Some(model_arg.clone());
                command
                    .arg("-m")
                    .arg("vllm.entrypoints.cli.main")
                    .arg("serve")
                    .arg(&model_arg)
                    .arg("--omni")
                    .arg("--host")
                    .arg("127.0.0.1")
                    .arg("--port")
                    .arg(port.to_string());
                if !has_cli_flag(&options.extra_args, "--deploy-config") {
                    let deploy_config = options
                        .deploy_config
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or(FISH_REALTIME_DEPLOY_CONFIG);
                    command.arg("--deploy-config").arg(deploy_config);
                }
                if !has_cli_flag(&options.extra_args, "--stage-init-timeout") {
                    command.arg("--stage-init-timeout").arg("900");
                }
                if !has_cli_flag(&options.extra_args, "--init-timeout") {
                    command.arg("--init-timeout").arg("1200");
                }
            }
            VoiceBackend::FishMlx => {
                let model_dir = model_path.ok_or_else(|| {
                    anyhow::anyhow!(
                        "Fish Realtime1-Mini (MLX) requires a downloaded local snapshot directory"
                    )
                })?;
                served_model_ref = Some(
                    options
                        .model_ref
                        .clone()
                        .unwrap_or_else(|| FISH_REALTIME_MLX_THINKER_REPO.to_owned()),
                );
                command
                    .arg("-m")
                    .arg("brazier_fish_mlx")
                    .arg("--model")
                    .arg(model_dir)
                    .arg("--host")
                    .arg("127.0.0.1")
                    .arg("--port")
                    .arg(port.to_string());
                if !has_cli_flag(&options.extra_args, "--talker")
                    && let Some(talker_dir) = model_dir
                        .parent()
                        .and_then(Path::parent)
                        .map(|root| root.join(FISH_REALTIME_MLX_TALKER_REPO))
                        .filter(|path| directory_is_personaplex_model(path))
                {
                    command.arg("--talker").arg(talker_dir);
                }
            }
        }

        for arg in &options.extra_args {
            command.arg(arg);
        }

        let module = match backend {
            VoiceBackend::Moshi => "moshi.server",
            VoiceBackend::Mlx => "personaplex_mlx.local_web",
            VoiceBackend::VllmOmni => "vllm.entrypoints.cli.main serve --omni",
            VoiceBackend::FishMlx => "brazier_fish_mlx",
        };
        let mut child = command
            .spawn()
            .with_context(|| format!("spawn {} -m {module}", python.display()))?;
        let stderr_pipe = child.stderr.take().context("capture voice server stderr")?;
        let (stderr_output, stderr_task) = crate::llama::spawn_stderr_drain(stderr_pipe);

        let base_url = format!("http://127.0.0.1:{port}");
        let timeout_secs = match backend {
            VoiceBackend::Moshi => 180,
            VoiceBackend::Mlx | VoiceBackend::FishMlx => 600,
            VoiceBackend::VllmOmni => 900,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        if backend.is_openai_realtime_duplex() {
            wait_until_http_healthy(&mut child, &base_url, deadline, &stderr_output, stderr_task)
                .await?;
        } else {
            wait_until_listening(
                &mut child,
                port,
                &base_url,
                deadline,
                &stderr_output,
                stderr_task,
            )
            .await?;
        }

        Ok(Self {
            child,
            base_url,
            python: python.to_path_buf(),
            model_path: model_path.map(Path::to_path_buf),
            model_ref: served_model_ref,
            backend,
        })
    }

    fn port(&self) -> u16 {
        self.base_url
            .rsplit(':')
            .next()
            .and_then(|value| value.parse().ok())
            .unwrap_or_default()
    }

    /// WebSocket URL clients should be proxied to for realtime chat.
    pub fn proxy_url(&self) -> String {
        match self.backend {
            VoiceBackend::Moshi | VoiceBackend::Mlx => proxy_ws_url(self.port()),
            VoiceBackend::VllmOmni | VoiceBackend::FishMlx => {
                vllm_omni_proxy_ws_url(self.port(), self.model_ref.as_deref())
            }
        }
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn stop(&mut self) -> anyhow::Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.start_kill().context("kill PersonaPlex server")?;
            let _ = self.child.wait().await;
        }
        Ok(())
    }
}

impl Drop for VoiceServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Poll `GET /health` until the vLLM-Omni server reports ready (or exits/times out).
async fn wait_until_http_healthy(
    child: &mut Child,
    base_url: &str,
    deadline: tokio::time::Instant,
    stderr_output: &Arc<std::sync::Mutex<Vec<u8>>>,
    stderr_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .context("build vLLM-Omni health client")?;
    let health_url = format!("{base_url}/health");
    loop {
        if let Some(status) = child.try_wait().context("poll vLLM-Omni voice server")? {
            let _ = stderr_task.await;
            let bytes = stderr_output
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let stderr = String::from_utf8_lossy(&bytes).into_owned();
            anyhow::bail!("vLLM-Omni voice server exited during startup with {status}: {stderr}");
        }
        if let Ok(response) = client.get(&health_url).send().await
            && response.status().is_success()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() > deadline {
            let _ = child.start_kill();
            let _ = child.wait().await;
            anyhow::bail!("vLLM-Omni voice server health check timed out at {health_url}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Poll until the server accepts a loopback TCP connection (or exits/times out).
///
/// A bare TCP connect is used rather than an HTTP health endpoint because
/// Moshi does not define one; the same port also answers plain HTTP for the
/// bundled web UI, so a GET to `base_url` would work equally well once the
/// process is listening.
async fn wait_until_listening(
    child: &mut Child,
    port: u16,
    base_url: &str,
    deadline: tokio::time::Instant,
    stderr_output: &Arc<std::sync::Mutex<Vec<u8>>>,
    stderr_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
) -> anyhow::Result<()> {
    loop {
        if let Some(status) = child.try_wait().context("poll PersonaPlex server")? {
            let _ = stderr_task.await;
            let bytes = stderr_output
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let stderr = String::from_utf8_lossy(&bytes).into_owned();
            anyhow::bail!("PersonaPlex server exited during startup with {status}: {stderr}");
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() > deadline {
            let _ = child.start_kill();
            let _ = child.wait().await;
            anyhow::bail!("PersonaPlex server health check timed out at {base_url}");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

// ---------------------------------------------------------------------------
// Session layer: a single active full-duplex voice session (v1).
// ---------------------------------------------------------------------------

/// One realtime voice conversation bound to a running [`VoiceServer`].
#[derive(Clone)]
pub struct VoiceSession {
    pub id: String,
    /// Authenticated daemon client that created this session. The HTTP layer
    /// uses this binding to keep another inference client from acquiring the
    /// stream capability or terminating the session.
    owner_client_id: String,
    /// Browser WebSocket clients cannot attach an Authorization header.
    stream_tickets: Arc<VoiceStreamTickets>,
    /// System-prompt-like description of the persona/character to speak as.
    pub persona_text: String,
    /// Optional reference audio clip used to condition the voice.
    pub voice_prompt: Option<PathBuf>,
    /// Handle to the underlying `moshi.server` process backing this session.
    pub server: Arc<Mutex<VoiceServer>>,
}

impl VoiceSession {
    /// Stable authenticated client identity that owns this live session.
    pub fn owner_client_id(&self) -> &str {
        &self.owner_client_id
    }

    /// Base HTTP URL of the backing server (`http://127.0.0.1:{port}`).
    pub async fn base_url(&self) -> String {
        self.server.lock().await.base_url.clone()
    }

    /// WebSocket URL clients should be proxied to for this session.
    pub async fn proxy_url(&self) -> String {
        self.server.lock().await.proxy_url()
    }

    pub async fn backend(&self) -> VoiceBackend {
        self.server.lock().await.backend
    }

    pub async fn model_ref(&self) -> Option<String> {
        self.server.lock().await.model_ref.clone()
    }

    pub fn stream_tickets(&self) -> &VoiceStreamTickets {
        &self.stream_tickets
    }
}

/// In-memory browser WebSocket capabilities scoped to a session and to the
/// authenticated client that received them.
#[derive(Default)]
pub struct VoiceStreamTickets(std::sync::Mutex<HashMap<String, String>>);

impl VoiceStreamTickets {
    pub fn issue(&self, holder: &str) -> String {
        self.0
            .lock()
            .unwrap()
            .entry(holder.to_owned())
            .or_insert_with(|| format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()))
            .clone()
    }

    pub fn holder(&self, supplied: &str) -> Option<String> {
        self.0.lock().unwrap().iter().find_map(|(holder, ticket)| {
            valid_voice_ws_ticket(ticket, supplied).then(|| holder.clone())
        })
    }
}

fn valid_voice_ws_ticket(expected: &str, supplied: &str) -> bool {
    use subtle::ConstantTimeEq as _;

    expected.len() == supplied.len() && bool::from(expected.as_bytes().ct_eq(supplied.as_bytes()))
}

/// Tracks at most one active realtime voice session (v1 limitation).
pub struct SessionManager {
    session: Mutex<Option<VoiceSession>>,
}

/// Inputs needed to start a realtime voice session. Keeping the authenticated
/// owner beside the launch options makes the session boundary harder to call
/// without recording who owns its stream capability.
pub struct VoiceSessionRequest<'a> {
    pub owner_client_id: String,
    pub python: &'a Path,
    pub model_path: Option<&'a Path>,
    pub model_ref: Option<String>,
    pub persona_text: String,
    pub voice_prompt: Option<PathBuf>,
    pub hf_token: Option<String>,
    pub profile: Option<&'a crate::model_settings::VoiceProfile>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            session: Mutex::new(None),
        }
    }

    /// Start a new realtime voice server and session. Fails if a session is
    /// already active — end it first.
    pub async fn create_session(
        &self,
        request: VoiceSessionRequest<'_>,
    ) -> anyhow::Result<VoiceSession> {
        let mut guard = self.session.lock().await;
        if let Some(existing) = guard.as_ref()
            && !existing.server.lock().await.is_running()
        {
            *guard = None;
        }
        anyhow::ensure!(
            guard.is_none(),
            "a realtime voice session is already active; end it before starting another"
        );
        let server = VoiceServer::start(
            request.python,
            request.model_path,
            VoiceLaunchOptions {
                model_ref: request.model_ref,
                deploy_config: None,
                persona_text: Some(request.persona_text.clone()),
                voice_prompt: request.voice_prompt.clone(),
                voice_id: None,
                hf_token: request.hf_token,
                quantization: None,
                extra_args: Vec::new(),
            }
            .with_profile(request.profile),
        )
        .await?;
        let session = VoiceSession {
            id: Uuid::new_v4().to_string(),
            owner_client_id: request.owner_client_id,
            stream_tickets: Arc::default(),
            persona_text: request.persona_text,
            voice_prompt: request.voice_prompt,
            server: Arc::new(Mutex::new(server)),
        };
        *guard = Some(session.clone());
        Ok(session)
    }

    pub async fn get_session(&self, id: &str) -> Option<VoiceSession> {
        self.session
            .lock()
            .await
            .as_ref()
            .filter(|session| session.id == id)
            .cloned()
    }

    pub async fn active_session(&self) -> Option<VoiceSession> {
        let mut guard = self.session.lock().await;
        if let Some(existing) = guard.as_ref()
            && !existing.server.lock().await.is_running()
        {
            *guard = None;
        }
        guard.clone()
    }

    /// Stop the backing server and clear the active session.
    pub async fn end_session(&self, id: &str) -> anyhow::Result<()> {
        let mut guard = self.session.lock().await;
        let session = match guard.as_ref() {
            Some(session) if session.id == id => session.clone(),
            Some(_) => anyhow::bail!("session id does not match the active realtime voice session"),
            None => anyhow::bail!("no active realtime voice session"),
        };
        // Keep the session reachable until shutdown succeeds. Clearing it
        // first would orphan a server when stop reports an error, leaving no
        // handle for status reporting or a retry.
        session.server.lock().await.stop().await?;
        guard.take();
        Ok(())
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_snapshot(root: &Path, repo_id: &str) -> PathBuf {
        let dir = root.join(repo_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"model_type":"moshi"}"#).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"weights").unwrap();
        dir
    }

    #[test]
    fn model_ids_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let root = models_root(dir.path());
        write_snapshot(&root, "kyutai/moshika-pytorch-bf16");

        let id = model_id_for_repo("kyutai/moshika-pytorch-bf16").unwrap();
        assert_eq!(id, "personaplex:kyutai/moshika-pytorch-bf16");

        let resolved = path_for_model_id(dir.path(), &id).unwrap();
        assert_eq!(resolved, root.join("kyutai/moshika-pytorch-bf16"));

        let models = list_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].engine, ENGINE);
        assert!(models[0].capabilities.streaming);
        assert_eq!(
            models[0].capabilities.audio_input.as_deref(),
            Some("native")
        );
    }

    #[test]
    fn rejects_ids_from_other_engines() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "streaming-asr:kyutai/moshika").is_err());
        assert!(path_for_model_id(dir.path(), "kyutai/moshika").is_err());
    }

    #[test]
    fn rejects_path_traversal_in_model_id() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "personaplex:/abs/path").is_err());
        assert!(path_for_model_id(dir.path(), "personaplex:owner/name/extra").is_err());
        assert!(model_id_for_repo("just-a-name").is_err());
        assert!(model_id_for_repo("owner/name/extra").is_err());
    }

    #[test]
    fn rejects_invalid_download_filenames() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            download_destination(dir.path(), "kyutai/moshika", "../escape.safetensors").is_err()
        );
        assert!(download_destination(dir.path(), "kyutai/moshika", "/abs.safetensors").is_err());
        assert!(download_destination(dir.path(), "kyutai/moshika", "config.json").is_ok());
        assert!(download_destination(dir.path(), "kyutai/moshika", "model.safetensors").is_ok());
    }

    #[test]
    fn missing_model_id_does_not_resolve() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "personaplex:kyutai/does-not-exist").is_err());
        assert!(
            resolve_model_path(dir.path(), Some("personaplex:kyutai/does-not-exist")).is_none()
        );
    }

    #[test]
    fn resolve_model_path_falls_back_to_first_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = models_root(dir.path());
        let snapshot = write_snapshot(&root, "kyutai/moshiko-pytorch-bf16");
        assert_eq!(resolve_model_path(dir.path(), None), Some(snapshot));
    }

    #[test]
    fn snapshot_dir_yields_its_repo_id() {
        let dir = tempfile::tempdir().unwrap();
        let root = models_root(dir.path());
        let snapshot = write_snapshot(&root, "nvidia/personaplex-7b-v1");
        assert_eq!(
            repo_id_from_snapshot_dir(&snapshot).as_deref(),
            Some("nvidia/personaplex-7b-v1")
        );
        assert!(repo_id_from_snapshot_dir(Path::new("/")).is_none());
    }

    #[test]
    fn snapshot_weights_prefer_prequantized() {
        let dir = tempfile::tempdir().unwrap();
        let root = models_root(dir.path());
        let snapshot = write_snapshot(&root, "nvidia/personaplex-7b-v1");
        assert_eq!(
            snapshot_lm_weight(&snapshot, 4),
            Some(snapshot.join("model.safetensors"))
        );

        std::fs::write(snapshot.join("model.q4.safetensors"), b"quantized").unwrap();
        assert_eq!(
            snapshot_lm_weight(&snapshot, 4),
            Some(snapshot.join("model.q4.safetensors"))
        );
        // A different bit width must not pick up the q4 file.
        assert_eq!(
            snapshot_lm_weight(&snapshot, 8),
            Some(snapshot.join("model.safetensors"))
        );

        assert!(snapshot_mimi_weight(&snapshot).is_none());
        let mimi = snapshot.join("tokenizer-e351c8d8-checkpoint125.safetensors");
        std::fs::write(&mimi, b"mimi").unwrap();
        assert_eq!(snapshot_mimi_weight(&snapshot), Some(mimi));
    }

    #[test]
    fn voice_prompt_dir_is_absent_without_an_archive() {
        let dir = tempfile::tempdir().unwrap();
        let root = models_root(dir.path());
        let snapshot = write_snapshot(&root, "nvidia/personaplex-7b-v1");
        assert!(snapshot_voice_prompt_dir(&snapshot).is_none());

        let voices = snapshot.join("voices");
        std::fs::create_dir_all(&voices).unwrap();
        assert_eq!(snapshot_voice_prompt_dir(&snapshot), Some(voices));
    }

    #[test]
    fn python_appears_runnable_rejects_missing_interpreter() {
        assert!(!python_appears_runnable(Path::new("/nonexistent/python")));
    }

    #[test]
    fn realtime_voice_available_requires_python() {
        assert!(!realtime_voice_available(None, None));
        assert!(!realtime_voice_available(
            Some(Path::new("/nonexistent/python")),
            None
        ));
    }

    #[test]
    fn builds_moshi_proxy_ws_url() {
        assert_eq!(proxy_ws_url(8998), "ws://127.0.0.1:8998/api/chat");
    }

    #[test]
    fn builds_vllm_omni_proxy_ws_url() {
        assert_eq!(
            vllm_omni_proxy_ws_url(8091, Some(FISH_REALTIME_THINKER_REPO)),
            "ws://127.0.0.1:8091/v1/realtime?duplex=1&model=fishaudio%2Frealtime1-mini-thinker"
        );
        assert_eq!(
            vllm_omni_proxy_ws_url(8091, None),
            "ws://127.0.0.1:8091/v1/realtime?duplex=1"
        );
    }

    #[test]
    fn fish_mlx_model_ids_round_trip_and_hide_companions() {
        let dir = tempfile::tempdir().unwrap();
        let root = fish_mlx_models_root(dir.path());
        write_snapshot(&root, FISH_REALTIME_MLX_THINKER_REPO);
        write_snapshot(&root, FISH_REALTIME_MLX_TALKER_REPO);

        assert!(is_fish_model_repo(FISH_REALTIME_MLX_THINKER_REPO));
        assert!(is_fish_model_repo(FISH_REALTIME_MLX_TALKER_REPO));

        let id = fish_mlx_model_id_for_repo(FISH_REALTIME_MLX_THINKER_REPO).unwrap();
        assert_eq!(id, "fish-mlx:pratikgx/realtime1-mini-thinker-mlx-4bit");
        assert!(is_fish_mlx_model_id(&id));
        assert_eq!(
            repo_id_for_fish_mlx_model_id(&id).unwrap(),
            FISH_REALTIME_MLX_THINKER_REPO
        );
        assert!(path_for_model_id(dir.path(), &id).unwrap().is_dir());

        let models = list_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, id);
        assert_eq!(models[0].engine, ENGINE_FISH_MLX);
        assert!(models[0].capabilities.tools);
    }

    #[test]
    fn vllm_omni_model_ids_round_trip_and_hide_companions() {
        let dir = tempfile::tempdir().unwrap();
        let root = vllm_omni_models_root(dir.path());
        write_snapshot(&root, FISH_REALTIME_THINKER_REPO);
        write_snapshot(&root, FISH_REALTIME_ATD_REPO);
        write_snapshot(&root, FISH_REALTIME_TALKER_REPO);

        let id = vllm_omni_model_id_for_repo(FISH_REALTIME_THINKER_REPO).unwrap();
        assert_eq!(id, "vllm-omni:fishaudio/realtime1-mini-thinker");
        assert!(is_vllm_omni_model_id(&id));
        assert_eq!(
            path_for_model_id(dir.path(), &id).unwrap(),
            root.join(FISH_REALTIME_THINKER_REPO)
        );

        let models = list_models(dir.path()).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, id);
        assert_eq!(models[0].engine, ENGINE_VLLM_OMNI);
        assert!(models[0].capabilities.tools);
        assert!(models[0].capabilities.reasoning);
    }

    #[test]
    fn voice_ws_tickets_require_the_exact_secret() {
        let ticket = "a".repeat(64);
        assert!(valid_voice_ws_ticket(&ticket, &ticket));
        assert!(!valid_voice_ws_ticket(&ticket, &"b".repeat(64)));
        assert!(!valid_voice_ws_ticket(&ticket, &ticket[..63]));
    }

    #[test]
    fn protocol_tags_match_moshi_wire_format() {
        assert_eq!(protocol::HANDSHAKE, 0x00);
        assert_eq!(protocol::AUDIO, 0x01);
        assert_eq!(protocol::TEXT, 0x02);
    }
}
