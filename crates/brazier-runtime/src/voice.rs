//! Full-duplex realtime voice engines with native tool calling.
//!
//! Brazier supports native tool-support duplex multimodal models only:
//! vLLM-Omni (Fish Realtime1-Mini) and the experimental Fish MLX worker. Both
//! speak the OpenAI Realtime duplex WebSocket protocol (`/v1/realtime?duplex=1`).
//! The HTTP layer proxies the WebSocket, not this module.
//!
//! Older PersonaPlex / Moshi checkpoints are no longer supported. Persisted
//! settings that still name them are ignored gracefully.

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

/// Which Python package backs a given voice interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceBackend {
    /// `vllm_omni` full-duplex OpenAI Realtime server (`vllm serve --omni`).
    VllmOmni,
    /// Experimental `brazier_fish_mlx` Apple Silicon MLX OpenAI Realtime server.
    FishMlx,
}

impl VoiceBackend {
    pub fn engine_name(self) -> &'static str {
        match self {
            Self::VllmOmni => ENGINE_VLLM_OMNI,
            Self::FishMlx => ENGINE_FISH_MLX,
        }
    }

    pub fn wire_protocol(self) -> &'static str {
        "openai-realtime-duplex"
    }

    pub fn supports_native_tools(self) -> bool {
        true
    }

    pub fn is_openai_realtime_duplex(self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Model store: `{engine}:{owner}/{name}` snapshots.
// ---------------------------------------------------------------------------

pub fn vllm_omni_models_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("vllm-omni")
}

pub fn fish_mlx_models_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("fish-mlx")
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

/// Resolve a `vllm-omni:...` or `fish-mlx:...` model id to an on-disk snapshot directory.
pub fn path_for_model_id(data_dir: &Path, model_id: &str) -> anyhow::Result<PathBuf> {
    if let Some(repo_id) = model_id.strip_prefix(&format!("{ENGINE_VLLM_OMNI}:")) {
        models_store::validate_repo_id(repo_id)?;
        let path = vllm_omni_models_root(data_dir).join(repo_id);
        anyhow::ensure!(
            path.is_dir() && directory_is_voice_model(&path),
            "vLLM-Omni model not found: {model_id}"
        );
        return Ok(path);
    }
    if let Some(repo_id) = model_id.strip_prefix(&format!("{ENGINE_FISH_MLX}:")) {
        models_store::validate_repo_id(repo_id)?;
        let path = fish_mlx_models_root(data_dir).join(repo_id);
        anyhow::ensure!(
            path.is_dir() && directory_is_voice_model(&path),
            "Fish MLX model not found: {model_id}"
        );
        return Ok(path);
    }
    anyhow::bail!("unsupported voice model id: {model_id}")
}

pub fn vllm_omni_download_root(data_dir: &Path, repo_id: &str) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    Ok(vllm_omni_models_root(data_dir).join(repo_id))
}

pub fn fish_mlx_download_root(data_dir: &Path, repo_id: &str) -> anyhow::Result<PathBuf> {
    models_store::validate_repo_id(repo_id)?;
    Ok(fish_mlx_models_root(data_dir).join(repo_id))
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

/// Whether a snapshot only serves a main voice model (turn detection, speech).
pub fn is_companion_repo(repo_id: &str) -> bool {
    is_vllm_omni_companion_repo(repo_id) || is_fish_mlx_companion_repo(repo_id)
}

/// Heuristic check that a directory holds a usable voice model snapshot.
pub fn directory_is_voice_model(dir: &Path) -> bool {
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

/// List on-disk vLLM-Omni and Fish MLX voice snapshots.
pub fn list_models(data_dir: &Path) -> anyhow::Result<Vec<ModelDescriptor>> {
    let mut models = Vec::new();

    for (root, engine, skip_companions) in [
        (vllm_omni_models_root(data_dir), ENGINE_VLLM_OMNI, true),
        (fish_mlx_models_root(data_dir), ENGINE_FISH_MLX, true),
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
                if !directory_is_voice_model(&model_dir.path()) {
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
                } else {
                    fish_mlx_model_id_for_repo(&repo_id)?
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
                        tools: true,
                        reasoning: true,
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

/// Resolve a preferred model id/path, falling back to the first on-disk snapshot.
pub fn resolve_model_path(data_dir: &Path, preferred: Option<&str>) -> Option<PathBuf> {
    if let Some(id) = preferred
        && let Ok(path) = path_for_model_id(data_dir, id)
    {
        return Some(path);
    }
    list_models(data_dir)
        .ok()?
        .into_iter()
        .next()
        .and_then(|model| path_for_model_id(data_dir, &model.id).ok())
}

/// Resolve a snapshot that belongs to the selected voice backend. In
/// particular, never feed a vLLM-Omni checkpoint to the Fish MLX worker (or
/// vice versa) merely because the preferred snapshot is missing.
pub fn resolve_model_path_for_backend(
    data_dir: &Path,
    preferred: Option<&str>,
    backend: VoiceBackend,
) -> Option<PathBuf> {
    let engine = backend.engine_name();
    if let Some(id) = preferred
        && id.starts_with(&format!("{engine}:"))
        && let Ok(path) = path_for_model_id(data_dir, id)
    {
        return Some(path);
    }
    list_models(data_dir)
        .ok()?
        .into_iter()
        .find(|model| model.engine == engine)
        .and_then(|model| path_for_model_id(data_dir, &model.id).ok())
}

// ---------------------------------------------------------------------------
// Python resolution (mirrors `streaming_asr::resolve_python`).
// ---------------------------------------------------------------------------

/// Resolve the Python interpreter to use for realtime voice.
///
/// Prefers an explicit override, then the most recent completed source build
/// for `vllm-omni` or `fish-mlx`.
pub fn resolve_python(data_dir: &Path, override_path: Option<&str>) -> Option<PathBuf> {
    resolve_python_for_model(data_dir, override_path, None)
}

/// Resolve the Python interpreter matching a requested voice model id.
///
/// When `model_id` is a `vllm-omni:...` model, prefer an interpreter that
/// provides `vllm_omni`; when it is a `fish-mlx:...` model, prefer
/// `brazier_fish_mlx`. Stale overrides (including removed PersonaPlex
/// interpreters) are ignored so persisted settings fail gracefully.
pub fn resolve_python_for_model(
    data_dir: &Path,
    override_path: Option<&str>,
    model_id: Option<&str>,
) -> Option<PathBuf> {
    let want_vllm_omni = model_id.is_some_and(is_vllm_omni_model_id);
    let want_fish_mlx = model_id.is_some_and(is_fish_mlx_model_id);

    if let Some(path) = override_path
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        let backend = detect_backend(&path);
        let matches = if want_vllm_omni {
            backend == Some(VoiceBackend::VllmOmni)
        } else if want_fish_mlx {
            backend == Some(VoiceBackend::FishMlx)
        } else {
            backend.is_some()
        };
        if matches {
            return Some(path);
        }
    }

    let engines: &[&str] = if want_vllm_omni {
        &[ENGINE_VLLM_OMNI]
    } else if want_fish_mlx {
        &[ENGINE_FISH_MLX]
    } else {
        &[ENGINE_VLLM_OMNI, ENGINE_FISH_MLX]
    };

    for engine in engines {
        for (_, record) in builds::list_builds(data_dir, engine) {
            let path = PathBuf::from(&record.binary);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

type ProbeEntry = (std::time::Instant, Option<std::time::SystemTime>, bool);
type PythonProbeMap = std::collections::HashMap<(PathBuf, &'static str), ProbeEntry>;

fn python_probe_cache() -> &'static std::sync::Mutex<PythonProbeMap> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<PythonProbeMap>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

const PYTHON_PROBE_TTL: Duration = Duration::from_secs(30);

/// Clear cached Python backend probe results (e.g. after installing or removing
/// a runtime or changing runtime settings).
pub fn invalidate_probe_cache() {
    if let Ok(mut cache) = python_probe_cache().lock() {
        cache.clear();
    }
}

fn python_has_module(python: &Path, module: &'static str) -> bool {
    let Ok(meta) = std::fs::metadata(python) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let mtime = meta.modified().ok();
    let key = (python.to_path_buf(), module);
    if let Ok(cache) = python_probe_cache().lock()
        && let Some((checked_at, cached_mtime, result)) = cache.get(&key)
        && checked_at.elapsed() < PYTHON_PROBE_TTL
        && *cached_mtime == mtime
    {
        return *result;
    }
    let result = crate::runtime_process::std_command(python)
        .args(["-c", &format!("import {module}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if let Ok(mut cache) = python_probe_cache().lock() {
        cache.insert(key, (std::time::Instant::now(), mtime, result));
    }
    result
}

/// Detect whether a Python env provides vLLM-Omni or Fish-MLX.
pub fn detect_backend(python: &Path) -> Option<VoiceBackend> {
    if python_has_module(python, "vllm_omni") {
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

/// Check realtime voice availability from an already-detected backend, avoiding
/// redundant interpreter probes.
pub fn realtime_voice_available_for_backend(
    backend: Option<VoiceBackend>,
    model: Option<&Path>,
) -> bool {
    match backend {
        Some(VoiceBackend::VllmOmni) => model.is_none_or(Path::is_dir),
        Some(VoiceBackend::FishMlx) => model.is_some_and(Path::is_dir),
        None => false,
    }
}

/// Whether realtime speech-to-speech looks usable with the given (already
/// resolved) Python interpreter and, optionally, a local model snapshot.
///
/// vLLM-Omni can fetch its default checkpoint on first launch; Fish MLX
/// requires a downloaded local snapshot.
pub fn realtime_voice_available(python: Option<&Path>, model: Option<&Path>) -> bool {
    let backend = python.and_then(detect_backend);
    realtime_voice_available_for_backend(backend, model)
}

// ---------------------------------------------------------------------------
// Server lifecycle.
// ---------------------------------------------------------------------------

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
    /// Hugging Face token for gated model downloads on first run.
    pub hf_token: Option<String>,
    /// Arguments appended to the server's command line verbatim.
    pub extra_args: Vec<String>,
}

/// A running vLLM-Omni or Fish-MLX voice process bound to loopback.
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

fn fish_mlx_talker(model_dir: &Path) -> anyhow::Result<PathBuf> {
    model_dir.parent().and_then(Path::parent)
        .map(|root| root.join(FISH_REALTIME_MLX_TALKER_REPO))
        .filter(|path| {
            // The codec downloads first and alone passes directory_is_voice_model.
            ["codec.safetensors", "model.safetensors", "config.json", "tokenizer.json"]
                .iter()
                .all(|file| path.join(file).is_file())
        })
        .context("Fish MLX needs Fish S2-Pro (8-bit MLX) for speech output. Download it from the voice recommendations and restart voice.")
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
                "{} does not provide `vllm_omni` or `brazier_fish_mlx`",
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

        let served_model_ref;

        match backend {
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
                if !has_cli_flag(&options.extra_args, "--talker") {
                    command.arg("--talker").arg(fish_mlx_talker(model_dir)?);
                }
            }
        }

        for arg in &options.extra_args {
            command.arg(arg);
        }

        let module = match backend {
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
            VoiceBackend::FishMlx => 600,
            VoiceBackend::VllmOmni => 900,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        wait_until_http_healthy(
            backend,
            &mut child,
            &base_url,
            deadline,
            &stderr_output,
            stderr_task,
        )
        .await?;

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
        vllm_omni_proxy_ws_url(self.port(), self.model_ref.as_deref())
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn stop(&mut self) -> anyhow::Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.start_kill().context("kill voice server")?;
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

/// Poll `GET /health` until the voice server reports ready (or exits/times out).
async fn wait_until_http_healthy(
    backend: VoiceBackend,
    child: &mut Child,
    base_url: &str,
    deadline: tokio::time::Instant,
    stderr_output: &Arc<std::sync::Mutex<Vec<u8>>>,
    stderr_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .context("build voice health client")?;
    let health_url = format!("{base_url}/health");
    loop {
        if let Some(status) = child.try_wait().context("poll voice server")? {
            let _ = stderr_task.await;
            let bytes = stderr_output
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let stderr = String::from_utf8_lossy(&bytes).into_owned();
            anyhow::bail!("voice server exited during startup with {status}: {stderr}");
        }
        if let Ok(response) = client.get(&health_url).send().await
            && response.status().is_success()
        {
            // Older bundled workers report HTTP 200 even when synthesis failed.
            if backend == VoiceBackend::FishMlx {
                let health = response
                    .json::<serde_json::Value>()
                    .await
                    .unwrap_or_default();
                if health["talker_loaded"] != true {
                    let _ = child.kill().await;
                    anyhow::bail!(
                        "Fish MLX could not load S2-Pro for speech output. Check the S2-Pro snapshot and Fish MLX runtime."
                    );
                }
            }
            return Ok(());
        }
        if tokio::time::Instant::now() > deadline {
            let _ = child.start_kill();
            let _ = child.wait().await;
            anyhow::bail!("voice server health check timed out at {health_url}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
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
    /// Handle to the underlying voice server process backing this session.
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
        let extra_args = request
            .profile
            .map(|profile| profile.extra_args.clone())
            .unwrap_or_default();
        let server = VoiceServer::start(
            request.python,
            request.model_path,
            VoiceLaunchOptions {
                model_ref: request.model_ref,
                deploy_config: None,
                hf_token: request.hf_token,
                extra_args,
            },
        )
        .await?;
        let session = VoiceSession {
            id: Uuid::new_v4().to_string(),
            owner_client_id: request.owner_client_id,
            stream_tickets: Arc::default(),
            persona_text: request.persona_text,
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
        std::fs::write(dir.join("config.json"), r#"{"model_type":"fish"}"#).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"weights").unwrap();
        dir
    }

    #[test]
    fn rejects_ids_from_other_engines_and_removed_personaplex() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "streaming-asr:kyutai/moshika").is_err());
        assert!(path_for_model_id(dir.path(), "personaplex:nvidia/personaplex-7b-v1").is_err());
        assert!(path_for_model_id(dir.path(), "personaplex-mlx:nvidia/personaplex-7b-v1").is_err());
        assert!(path_for_model_id(dir.path(), "kyutai/moshika").is_err());
        assert!(vllm_omni_model_id_for_repo("just-a-name").is_err());
    }

    #[test]
    fn rejects_path_traversal_in_model_id() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "vllm-omni:/abs/path").is_err());
        assert!(path_for_model_id(dir.path(), "vllm-omni:owner/name/extra").is_err());
        assert!(path_for_model_id(dir.path(), "fish-mlx:/abs/path").is_err());
        assert!(path_for_model_id(dir.path(), "fish-mlx:owner/name/extra").is_err());
        assert!(vllm_omni_model_id_for_repo("just-a-name").is_err());
    }

    #[test]
    fn rejects_invalid_download_filenames() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            vllm_omni_download_destination(
                dir.path(),
                "fishaudio/realtime1-mini-thinker",
                "../escape.safetensors"
            )
            .is_err()
        );
        assert!(
            fish_mlx_download_destination(dir.path(), "pratikgx/model", "/abs.safetensors")
                .is_err()
        );
        assert!(
            vllm_omni_download_destination(dir.path(), "fishaudio/model", "config.json").is_ok()
        );
        assert!(
            fish_mlx_download_destination(dir.path(), "pratikgx/model", "model.safetensors")
                .is_ok()
        );
    }

    #[test]
    fn missing_model_id_does_not_resolve() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_for_model_id(dir.path(), "vllm-omni:fishaudio/does-not-exist").is_err());
        assert!(
            resolve_model_path(dir.path(), Some("vllm-omni:fishaudio/does-not-exist")).is_none()
        );
        assert!(path_for_model_id(dir.path(), "personaplex:nvidia/personaplex-7b-v1").is_err());
        assert!(
            resolve_model_path(dir.path(), Some("personaplex:nvidia/personaplex-7b-v1")).is_none()
        );
    }

    #[test]
    fn resolve_model_path_falls_back_to_first_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = vllm_omni_models_root(dir.path());
        let snapshot = write_snapshot(&root, FISH_REALTIME_THINKER_REPO);
        assert_eq!(
            resolve_model_path(dir.path(), Some("personaplex:nvidia/personaplex-7b-v1")),
            Some(snapshot)
        );
    }

    #[test]
    fn backend_model_resolution_never_crosses_voice_engines() {
        let dir = tempfile::tempdir().unwrap();
        let vllm = write_snapshot(
            &vllm_omni_models_root(dir.path()),
            FISH_REALTIME_THINKER_REPO,
        );
        let fish = write_snapshot(
            &fish_mlx_models_root(dir.path()),
            FISH_REALTIME_MLX_THINKER_REPO,
        );
        let missing_fish = "fish-mlx:pratikgx/missing";

        assert_eq!(
            resolve_model_path_for_backend(dir.path(), Some(missing_fish), VoiceBackend::FishMlx),
            Some(fish)
        );
        assert_eq!(
            resolve_model_path_for_backend(dir.path(), Some(missing_fish), VoiceBackend::VllmOmni),
            Some(vllm)
        );
        std::fs::remove_dir_all(fish_mlx_models_root(dir.path())).unwrap();
        assert_eq!(
            resolve_model_path_for_backend(dir.path(), Some(missing_fish), VoiceBackend::FishMlx),
            None
        );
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
        let thinker = write_snapshot(&root, FISH_REALTIME_MLX_THINKER_REPO);
        assert!(
            fish_mlx_talker(&thinker)
                .unwrap_err()
                .to_string()
                .contains("S2-Pro")
        );
        let talker = write_snapshot(&root, FISH_REALTIME_MLX_TALKER_REPO);
        assert!(fish_mlx_talker(&thinker).is_err());
        std::fs::write(talker.join("codec.safetensors"), b"codec").unwrap();
        std::fs::write(talker.join("tokenizer.json"), b"{}").unwrap();
        assert_eq!(fish_mlx_talker(&thinker).unwrap(), talker);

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
}
