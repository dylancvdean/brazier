//! Engine adapters and model execution orchestration.

use std::{path::PathBuf, sync::Arc, time::Instant};

use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::Mutex;

use crate::{
    engine_registry::{RuntimeSlot, runtime_slot},
    fork_hints::{self, ModelLoadError},
    hardware,
    llama::{self, LlamaServer},
    media::{self, MediaContext},
    mlx::{self, MlxKind, MlxServer},
    model_bindings, models_store,
    progress::{ProgressCallback, ProgressEvent},
    remote, rocm,
    runtime_settings::{self, RuntimeSettings, RuntimeTarget},
    runtimes, sdcpp, streaming_asr,
    tool_registry::{self, ToolContext},
    tools,
    types::{ChatCompletionRequest, ModelCapabilities, ModelDescriptor, OpenAiMessage},
    vllm, voice, whisper,
};

#[derive(Debug, Clone)]
pub struct Generation {
    pub text: String,
    pub reasoning: Option<String>,
    pub tool_invocations: Vec<tools::ToolInvocation>,
    /// Tool calls the client should execute (no server-side handler).
    pub client_tool_calls: Vec<llama::AccumulatedToolCall>,
    /// Assistant/tool messages produced during server-side tool rounds.
    pub transcript: Vec<OpenAiMessage>,
    /// Why the model stopped, in the engine's own words (`stop`, `length`, …).
    pub finish_reason: Option<String>,
    /// Tokens the engine counted, over every tool round.
    pub usage: llama::StreamUsage,
}

/// The request names a model this host does not have.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ModelNotFound(pub String);

/// The OpenAI `finish_reason` for a turn that ended in an answer. A call
/// written in a round that offered no tools is not run, so it is not reported.
pub fn answer_finish_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("length" | "max_tokens") => "length",
        Some("content_filter") => "content_filter",
        _ => "stop",
    }
}

/// One item in a streamed generation.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Model/server preparation progress.
    Load { phase: String, message: String },
    /// Prompt evaluation reported by a local llama.cpp server.
    PrefillProgress {
        total: u64,
        cached: u64,
        processed: u64,
        elapsed_ms: u64,
        context_total: Option<u32>,
    },
    /// Assistant content delta.
    Content(String),
    /// Interleaved thinking / reasoning delta (`reasoning_content`).
    Reasoning(String),
    /// A bundled or MCP tool was executed server-side.
    Tool(tools::ToolInvocation),
    /// Tool calls returned to the client for execution.
    ClientToolCalls(Vec<llama::AccumulatedToolCall>),
    /// Partial tool-call delta while the model is streaming.
    ToolCallDelta(llama::ToolCallFragment),
    /// A message added to context during a tool round (for faithful persistence).
    TranscriptMessage(OpenAiMessage),
    /// Decode timing measured from the local engine's token stream. Remote
    /// OpenAI-compatible servers do not promise an equivalent metric.
    GenerationStats {
        prompt_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        completion_tokens: u64,
        decode_duration_ms: u64,
    },
    /// Why the model stopped writing its answer. Precedes `End`.
    FinishReason(String),
    /// Generation finished.
    End,
}

/// Backend-neutral placement of a prepared chat model.
///
/// The desktop consumes this instead of interpreting backend-specific settings.
/// A backend whose memory placement is controlled elsewhere reports
/// `Unavailable` rather than pretending that a local GPU/CPU decision was made.
#[derive(Debug, Clone, Serialize)]
pub struct ModelResidency {
    pub placement: ModelResidencyPlacement,
    pub backend: &'static str,
    pub description: String,
    pub gpu_bytes: Option<u64>,
    pub cpu_bytes: Option<u64>,
    pub ssd_bytes: Option<u64>,
    pub warning: Option<String>,
    pub gpu_kv_bytes: Option<u64>,
    pub cpu_kv_bytes: Option<u64>,
    pub gpu_capacity_bytes: Option<u64>,
    pub aggregate_context_tokens: Option<u64>,
    pub parallel_slots: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelResidencyPlacement {
    Gpu,
    CpuOffload,
    SsdStreaming,
    Unavailable,
}

fn residency_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", bytes as f64 / GIB)
    } else {
        format!("{:.0} MiB", bytes as f64 / MIB)
    }
}

fn exceeds_gpu_capacity(gpu_bytes: u64, capacity: Option<u64>) -> bool {
    capacity.is_some_and(|capacity| gpu_bytes > capacity)
}

fn uses_apple_unified_memory(os: &str, gpu_layers: i32) -> bool {
    os == "macos" && gpu_layers != 0
}

type LoadNotifier = Option<tokio::sync::mpsc::Sender<anyhow::Result<StreamEvent>>>;

/// Rounds in which every tool call failed do not count toward the round
/// limit in the settings, so a model that fixes a bad call still gets its
/// rounds. This bounds how many such rounds a limited turn may have.
const MAX_FAILED_TOOL_ROUNDS: usize = 2;

/// Whether a turn has had the rounds of tool calls the limit in the settings
/// allows, so this round is asked without tools to end in an answer. A turn
/// without a limit has no last round.
fn is_last_round(limit: Option<u32>, spent_rounds: usize, round: usize) -> bool {
    limit.is_some_and(|limit| {
        let limit = limit as usize;
        spent_rounds >= limit || round >= limit + MAX_FAILED_TOOL_ROUNDS
    })
}

const LAST_ROUND_NOTICE: &str = "[No more tool calls are available in this turn. Answer now from what you have, and say if something is missing.]";

/// Tell the model its tools are gone before asking it to answer without them;
/// otherwise it may write a call as text. The notice rides on the last tool
/// result because strict chat templates refuse a system message there.
fn announce_last_round(messages: &mut [OpenAiMessage]) {
    if let Some(last) = messages.last_mut()
        && last.role == "tool"
        && let Some(text) = last.content.as_str()
        && !text.ends_with(LAST_ROUND_NOTICE)
    {
        last.content = serde_json::Value::String(format!("{text}\n\n{LAST_ROUND_NOTICE}"));
    }
}

/// Whether a tool round counts toward the round limit: one whose calls all
/// failed gave the model nothing to answer from.
fn round_spent(invocations: &[tools::ToolInvocation]) -> bool {
    invocations.is_empty() || invocations.iter().any(|invocation| !invocation.is_error)
}

#[async_trait]
pub trait Engine: Send + Sync {
    fn id(&self) -> &'static str;
    async fn models(&self) -> anyhow::Result<Vec<ModelDescriptor>>;
    async fn generate(&self, request: &ChatCompletionRequest) -> anyhow::Result<Generation>;
}

struct LlamaState {
    binary: Option<PathBuf>,
    server: Option<LlamaServer>,
    generation: u64,
    last_model_id: Option<String>,
    last_profile: Option<crate::model_settings::TextProfile>,
}

struct MlxState {
    lm_python: Option<PathBuf>,
    vlm_python: Option<PathBuf>,
    server: Option<MlxServer>,
    generation: u64,
    last_model_id: Option<String>,
}

struct VllmState {
    python: Option<PathBuf>,
    server: Option<vllm::Server>,
    generation: u64,
    last_model_id: Option<String>,
}

struct WhisperState {
    binary: Option<PathBuf>,
}

struct StreamingAsrState {
    python: Option<PathBuf>,
    /// Loaded model, kept across requests. See `streaming_asr::Worker`.
    worker: Option<streaming_asr::Worker>,
}

struct SdCppState {
    binary: Option<PathBuf>,
}

pub struct VoiceState {
    pub python: Option<PathBuf>,
    pub server: Option<voice::VoiceServer>,
    pub sessions: voice::SessionManager,
}

#[derive(Debug)]
enum ActiveBackend {
    Llama {
        path: String,
        cache_root: Option<PathBuf>,
    },
    Mlx,
    Vllm,
    Extension(String),
    /// A server someone else is running. Nothing is started or loaded here —
    /// the model is already up, or the request fails and says so.
    Remote {
        base_url: String,
        api_key: Option<String>,
        certificate_sha256: Option<String>,
        /// The name the remote knows this model by, which is not our model id.
        model: String,
        llama_cpp_compatible: bool,
    },
}

/// Everything settled before a request can be sent: which backend holds the
/// model, the settings it was loaded under, the model's own overrides, and the
/// request once its media has been prepared.
struct Prepared {
    backend: ActiveBackend,
    settings: RuntimeSettings,
    /// The selected model's advanced configuration, when it has any.
    profile: Option<crate::model_settings::TextProfile>,
    request: ChatCompletionRequest,
    /// Image attachments collected before media hydration rewrites blob parts.
    images: Vec<tool_registry::ConversationImage>,
    /// Document attachments collected before media hydration replaces them
    /// with `doc_read` notices (so the tool can still resolve those ids).
    documents: Vec<tool_registry::ConversationDocument>,
    /// Every blob the request names, for tools that take an explicit hash.
    known_blobs: Vec<String>,
}

/// Where a prepared request is sent, and what it authenticates with.
struct Endpoint {
    base_url: String,
    api_key: Option<String>,
    /// What to call the model in the request body.
    ///
    /// llama.cpp accepts `local` for its single loaded model. MLX servers use
    /// the request's model field to resolve a repo or local snapshot path, so
    /// they need the same model reference used at launch. Remote servers hold
    /// several models and likewise need their own name, not Brazier's id.
    model_alias: String,
    /// Which sampler names this server understands. Someone else's server gets
    /// the standard fields alone.
    dialect: llama::SamplerDialect,
    http: reqwest::Client,
}

/// What a locally launched server calls whichever model it has loaded.
const LOCAL_MODEL_ALIAS: &str = "local";

/// Outcome of pre-generation memory arbitration, returned so the caller can
/// restore the evicted chat model after the generation finishes.
pub struct GenerationMemoryPlan {
    /// Whether a chat model was evicted to make room.
    pub ejected: bool,
    /// Human-readable explanation of the decision (for logs/telemetry).
    pub reason: String,
    reload_llama_path: Option<PathBuf>,
    reload_cache_root: Option<PathBuf>,
    reload_llama_model_id: Option<String>,
    reload_llama_profile: Option<crate::model_settings::TextProfile>,
}

impl GenerationMemoryPlan {
    fn noop(reason: impl Into<String>) -> Self {
        Self {
            ejected: false,
            reason: reason.into(),
            reload_llama_path: None,
            reload_cache_root: None,
            reload_llama_model_id: None,
            reload_llama_profile: None,
        }
    }
}

fn file_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// A local server can batch only compatible streams, each on its own KV slot.
/// Hold the lease across preparation and generation, never across agent tool calls.
#[derive(Default)]
struct LlamaStreams {
    profile: tokio::sync::RwLock<(String, Vec<Arc<Mutex<()>>>)>,
}

type SlotLease<'a> = (
    tokio::sync::RwLockReadGuard<'a, (String, Vec<Arc<Mutex<()>>>)>,
    tokio::sync::OwnedMutexGuard<()>,
    u32,
);

impl LlamaStreams {
    /// Conversations ask for the slot holding their cached prompt. One-shot
    /// internal requests pass `None` and search from the far end: taking slot 0
    /// would evict the main agent's prompt, which can take minutes to re-read.
    async fn acquire(&self, model: &str, count: u32, preferred: Option<u32>) -> SlotLease<'_> {
        let count = count.max(1) as usize;
        let profile = self.profile.read().await;
        let profile = if profile.0 == model && profile.1.len() == count {
            profile
        } else {
            drop(profile);
            let mut next = self.profile.write().await;
            *next = (
                model.to_owned(),
                (0..count).map(|_| Arc::new(Mutex::new(()))).collect(),
            );
            tokio::sync::RwLockWriteGuard::downgrade(next)
        };
        // Poll the preferred KV cache first. Each Tokio mutex queues in FIFO
        // order. Dropping the losing futures cancels their places in line.
        let order: Vec<usize> = match preferred {
            Some(slot) => (0..count).map(|i| (slot as usize + i) % count).collect(),
            None => (0..count).rev().collect(),
        };
        let locks = order
            .iter()
            .map(|&slot| Box::pin(profile.1[slot].clone().lock_owned()));
        let (lease, index, _) = futures::future::select_all(locks).await;
        (profile, lease, order[index] as u32)
    }
}

/// How many llama.cpp slots a request needs. Each reserves a whole context, so
/// only Agent mode asks for the ones its subagents generate on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotUse {
    /// One conversation. More slots are kept if they are already loaded.
    Chat,
    /// The parent agent and its subagents together.
    Agent,
    /// An API client that did not say: never worth a reload.
    Unspecified,
}

impl SlotUse {
    fn from_mode(mode: Option<&str>) -> Self {
        match mode {
            Some("chat") => Self::Chat,
            Some("agent") => Self::Agent,
            _ => Self::Unspecified,
        }
    }

    /// The slots to run with, given what this model already has loaded. Never
    /// shrinks a server, so returning to chat does not reload it.
    fn slots(
        self,
        profile: Option<&crate::model_settings::TextProfile>,
        loaded: Option<u32>,
    ) -> u32 {
        let full = crate::model_settings::llama_parallel_slots(profile);
        let least = if self == Self::Agent { full } else { 1 };
        loaded
            .filter(|slots| (least..=full).contains(slots))
            .unwrap_or(if self == Self::Chat { 1 } else { full })
    }
}

/// Runtime that lists on-disk GGUF models and serves them through llama-server.
pub struct Runtime {
    data_dir: PathBuf,
    http: reqwest::Client,
    remote_http: reqwest::Client,
    llama: Mutex<LlamaState>,
    mlx: Mutex<MlxState>,
    vllm: Mutex<VllmState>,
    extension: Mutex<Option<crate::extensions::Server>>,
    whisper: Mutex<WhisperState>,
    streaming_asr: Mutex<StreamingAsrState>,
    sdcpp: Mutex<SdCppState>,
    voice: Mutex<VoiceState>,
    settings: Mutex<RuntimeSettings>,
    models_cache: Mutex<Option<Vec<ModelDescriptor>>>,
    llama_op: Mutex<()>,
    llama_streams: LlamaStreams,
    mlx_op: Mutex<()>,
    vllm_op: Mutex<()>,
    /// The daemon's database, for the tools that read and write it.
    database: std::sync::OnceLock<brazier_storage::db::Database>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EngineStatusOptions {
    pub probe: bool,
}

impl Runtime {
    /// Give the tool loop the daemon's database. Until then a turn has no memory tools.
    pub fn attach_database(&self, database: brazier_storage::db::Database) {
        let _ = self.database.set(database);
    }

    fn memory_tools(
        &self,
        request: &ChatCompletionRequest,
    ) -> Option<crate::memory_tools::MemoryTools> {
        // No user, no memory: the daemon names the user when it agrees to
        // the turn, and a turn that did not pass through it has none.
        let turn = request
            .brazier_memory
            .clone()
            .filter(|turn| !turn.user_id.is_empty())?;
        Some(crate::memory_tools::MemoryTools {
            db: self.database.get()?.clone(),
            turn,
        })
    }

    pub fn new(data_dir: PathBuf, http: reqwest::Client) -> Arc<Self> {
        let remote_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build no-redirect remote HTTP client");
        let settings = runtime_settings::load(&data_dir);
        let path_env = std::env::var_os("PATH");
        let effective_target = if settings.target == crate::runtime_settings::RuntimeTarget::Auto {
            crate::hardware::detect().recommended_target
        } else {
            settings.target
        };
        // `runtime_settings::load` has already discarded an override that does
        // not name llama-server.
        let pinned = settings
            .binary_override
            .as_ref()
            .map(PathBuf::from)
            .filter(|path| path.is_file());
        let managed = llama::managed_binary_path_for_target(&data_dir, effective_target);
        let discovered = pinned
            .or_else(|| managed.is_file().then_some(managed))
            .or_else(|| {
                llama::discovery_candidates(
                    &data_dir,
                    path_env.as_deref().and_then(|value| value.to_str()),
                )
                .into_iter()
                .skip(1)
                .find(|path| path.is_file())
            });
        let whisper_binary = whisper::resolve_binary(&data_dir, settings.whisper_binary.as_deref());
        let streaming_asr_python =
            streaming_asr::resolve_python(&data_dir, settings.streaming_asr_python.as_deref());
        let sdcpp_binary = sdcpp::resolve_binary(&data_dir, settings.sdcpp_binary.as_deref());
        let voice_python = voice::resolve_python(&data_dir, settings.voice_python.as_deref());
        Arc::new(Self {
            data_dir,
            http,
            remote_http,
            llama: Mutex::new(LlamaState {
                binary: discovered,
                server: None,
                generation: 0,
                last_model_id: None,
                last_profile: None,
            }),
            mlx: Mutex::new(MlxState {
                lm_python: settings.mlx_lm_python.as_ref().map(PathBuf::from),
                vlm_python: settings.mlx_vlm_python.as_ref().map(PathBuf::from),
                server: None,
                generation: 0,
                last_model_id: None,
            }),
            extension: Mutex::new(None),
            vllm: Mutex::new(VllmState {
                python: settings.vllm_python.as_ref().map(PathBuf::from),
                server: None,
                generation: 0,
                last_model_id: None,
            }),
            whisper: Mutex::new(WhisperState {
                binary: whisper_binary,
            }),
            streaming_asr: Mutex::new(StreamingAsrState {
                python: streaming_asr_python,
                worker: None,
            }),
            sdcpp: Mutex::new(SdCppState {
                binary: sdcpp_binary,
            }),
            voice: Mutex::new(VoiceState {
                python: voice_python,
                server: None,
                sessions: voice::SessionManager::new(),
            }),
            settings: Mutex::new(settings),
            models_cache: Mutex::new(None),
            llama_op: Mutex::new(()),
            llama_streams: LlamaStreams::default(),
            mlx_op: Mutex::new(()),
            vllm_op: Mutex::new(()),
            database: std::sync::OnceLock::new(),
        })
    }

    pub async fn invalidate_models_cache(&self) {
        *self.models_cache.lock().await = None;
    }

    /// Capabilities for a model id, falling back to text-only when unknown.
    pub async fn model_capabilities(&self, model_id: &str) -> ModelCapabilities {
        let listed = self.cached_models().await.ok().and_then(|models| {
            models
                .into_iter()
                .find(|model| model.id == model_id)
                .map(|model| model.capabilities)
        });
        if let Some(capabilities) = listed {
            return capabilities;
        }
        // A remote that was asleep when models were listed, or that serves a
        // model it does not list, still has the settings saved for it.
        let mut capabilities = remote::capabilities();
        if let Some(profile) = crate::model_settings::load(&self.data_dir).text(model_id) {
            profile.apply_capabilities(&mut capabilities);
        }
        capabilities
    }

    /// Every model, with the capabilities the user has set for it.
    ///
    /// Applied on each read rather than cached, so a changed setting takes
    /// effect at once without asking every remote server for its list again.
    pub async fn cached_models(&self) -> anyhow::Result<Vec<ModelDescriptor>> {
        let mut models = self.detected_models().await?;
        let settings = crate::model_settings::load(&self.data_dir);
        for model in &mut models {
            if let Some(profile) = settings.text(&model.id) {
                profile.apply_capabilities(&mut model.capabilities);
            }
        }
        Ok(models)
    }

    /// Every model, with the capabilities Brazier worked out for itself.
    pub async fn detected_models(&self) -> anyhow::Result<Vec<ModelDescriptor>> {
        let mut cache = self.models_cache.lock().await;
        if let Some(models) = cache.clone() {
            return Ok(models);
        }
        let settings = self.settings.lock().await.clone();
        let extra_paths: Vec<PathBuf> = settings
            .extra_model_library_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        let data_dir = self.data_dir.clone();
        let mut models = tokio::task::spawn_blocking(move || {
            let mut models = models_store::list_local_models(&data_dir, &extra_paths)?;
            for package in crate::extensions::list(&data_dir)? {
                models.extend(
                    package
                        .models(&data_dir)?
                        .iter()
                        .map(|m| package.descriptor(m)),
                );
            }
            anyhow::Ok(models)
        })
        .await??;
        // Remote listings are network calls, so they ride the same cache as the
        // local scan: one round of requests per invalidation, not per page load.
        // A server that is asleep contributes nothing and costs nothing else.
        models.extend(remote::list_models(&self.http, &self.data_dir).await);
        let vllm_models: Vec<String> = if settings.vllm_models.is_empty() {
            settings.vllm_model.iter().cloned().collect()
        } else {
            settings
                .vllm_models
                .iter()
                .map(|entry| entry.repository.clone())
                .collect()
        };
        for model in vllm_models {
            let Ok(id) = vllm::model_id(&model) else {
                continue;
            };
            models.push(ModelDescriptor {
                operations: vec!["chat".into()],
                id,
                name: model,
                engine: vllm::ENGINE.to_owned(),
                capabilities: ModelCapabilities {
                    input_modalities: vec!["text".into()],
                    output_modalities: vec!["text".into()],
                    streaming: true,
                    tools: true,
                    reasoning: false,
                    max_context_length: Some(settings.context_size),
                    reasoning_modes: Vec::new(),
                    harmony: false,
                    audio_input: None,
                    computer_use: false,
                },
                size_bytes: None,
                read_only: false,
                library_label: None,
            });
        }
        *cache = Some(models.clone());
        Ok(models)
    }

    async fn extra_library_paths(&self) -> Vec<PathBuf> {
        self.settings
            .lock()
            .await
            .extra_model_library_paths
            .iter()
            .map(PathBuf::from)
            .collect()
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    pub async fn engine_status(&self, options: EngineStatusOptions) -> serde_json::Value {
        let settings = self.settings.lock().await.clone();
        let guard = self.llama.lock().await;
        let binary = guard.binary.as_ref().map(|path| path.display().to_string());
        let running = guard.server.as_ref().map(|server| {
            serde_json::json!({
                "base_url": server.base_url,
                "model_path": server.model_path.display().to_string(),
                "projector_path": server.projector_path.as_ref().map(|path| path.display().to_string()),
            })
        });
        drop(guard);
        let llama_probe = if options.probe {
            self.llama_diagnostics().await
        } else {
            None
        };
        let mut status = serde_json::Map::new();
        status.insert("id".to_owned(), serde_json::json!(self.id()));
        status.insert("llama_binary".to_owned(), serde_json::json!(binary));
        status.insert("llama_server".to_owned(), serde_json::json!(running));
        status.insert("llama_probe".to_owned(), serde_json::json!(llama_probe));
        status.insert(
            "managed_binary_path".to_owned(),
            serde_json::json!(
                llama::managed_binary_path(&self.data_dir)
                    .display()
                    .to_string()
            ),
        );
        status.insert(
            "platform_asset_tag".to_owned(),
            serde_json::json!(llama::platform_asset_tag()),
        );
        status.insert("settings".to_owned(), serde_json::json!(settings));
        status.insert(
            "hardware".to_owned(),
            serde_json::json!(crate::hardware::detect()),
        );
        #[cfg(target_os = "macos")]
        {
            let mlx_probe = if options.probe {
                self.mlx_diagnostics().await
            } else {
                None
            };
            status.insert(
                "mlx_lm_python".to_owned(),
                serde_json::json!(
                    self.mlx
                        .lock()
                        .await
                        .lm_python
                        .as_ref()
                        .map(|path| path.display().to_string())
                ),
            );
            status.insert(
                "mlx_vlm_python".to_owned(),
                serde_json::json!(
                    self.mlx
                        .lock()
                        .await
                        .vlm_python
                        .as_ref()
                        .map(|path| path.display().to_string())
                ),
            );
            status.insert(
                "mlx_server".to_owned(),
                serde_json::json!(self.mlx_server_summary().await),
            );
            status.insert("mlx_probe".to_owned(), serde_json::json!(mlx_probe));
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            status.insert(
                "vllm_python".to_owned(),
                serde_json::json!(
                    self.vllm
                        .lock()
                        .await
                        .python
                        .as_ref()
                        .map(|path| path.display().to_string())
                ),
            );
            status.insert(
                "vllm_server".to_owned(),
                serde_json::json!(self.vllm.lock().await.server.as_ref().map(
                    |server| serde_json::json!({
                        "base_url": server.base_url,
                        "model": server.model_ref,
                    })
                )),
            );
        }
        serde_json::Value::Object(status)
    }

    /// Lightweight server summary without an HTTP probe (for frequent health checks).
    pub async fn llama_server_summary(&self) -> Option<serde_json::Value> {
        let guard = self.llama.lock().await;
        guard.server.as_ref().map(|server| {
            serde_json::json!({
                "base_url": server.base_url,
                "model_path": server.model_path.display().to_string(),
                "projector_path": server.projector_path.as_ref().map(|path| path.display().to_string()),
            })
        })
    }

    /// Live capability probe against a running llama-server, if any.
    pub async fn llama_diagnostics(&self) -> Option<serde_json::Value> {
        let guard = self.llama.lock().await;
        let server = guard.server.as_ref()?;
        let base_url = server.base_url.clone();
        drop(guard);
        Some(llama::probe_server(&self.http, &base_url).await)
    }

    pub async fn mlx_server_summary(&self) -> Option<serde_json::Value> {
        let guard = self.mlx.lock().await;
        guard.server.as_ref().map(|server| {
            serde_json::json!({
                "base_url": server.base_url,
                "model_ref": server.model_ref,
                "engine": server.kind.engine_id(),
                "python": server.python.display().to_string(),
            })
        })
    }

    pub async fn mlx_diagnostics(&self) -> Option<serde_json::Value> {
        let guard = self.mlx.lock().await;
        let server = guard.server.as_ref()?;
        let base_url = server.base_url.clone();
        drop(guard);
        Some(mlx::probe_server(&self.http, &base_url).await)
    }

    /// Describe the effective placement of the currently prepared model.
    ///
    /// llama.cpp exposes the resolved layer placement used to launch its
    /// process. MLX uses Metal with unified memory, so its weights are directly
    /// GPU-addressable without a CPU-offload mode. Remote servers intentionally
    /// remain unknown because their placement is outside Brazier's control.
    pub async fn loaded_model_residency(&self, model_id: &str) -> ModelResidency {
        if runtimes::engine_for_model_id(model_id) == Some(runtimes::ENGINE) {
            let guard = self.llama.lock().await;
            return match guard.server.as_ref().filter(|_| {
                guard
                    .last_model_id
                    .as_deref()
                    .is_none_or(|id| id == model_id)
            }) {
                Some(server) => {
                    let report = &server.memory_report;
                    let weights_on_gpu = match (report.offloaded_layers, report.total_layers) {
                        (Some(offloaded), Some(total)) => offloaded >= total,
                        _ => server.gpu_layers == -1,
                    } && server.cpu_moe_layers.unwrap_or_default() == 0;
                    let reported_kv = report.gpu_kv_bytes.saturating_add(report.cpu_kv_bytes);
                    let kv_on_gpu = if reported_kv > 0 {
                        report.gpu_kv_bytes > 0 && report.cpu_kv_bytes == 0
                    } else {
                        server.kv_offload
                    };
                    let gpu_bytes = report.gpu_bytes();
                    let cpu_bytes = report.cpu_bytes();
                    let hardware = crate::hardware::detect();
                    let gpu_capacity = hardware.gpu_offload_memory_bytes.or(hardware.vram_bytes);
                    let system_backed_gpu_spill = exceeds_gpu_capacity(gpu_bytes, gpu_capacity);
                    // Metal on Apple Silicon uses unified memory: Metal can
                    // directly address buffers that llama.cpp labels CPU or
                    // CPU_Mapped.  That is not CPU offload in the discrete-GPU
                    // sense, so show green whenever Metal is enabled.  A
                    // deliberate CPU-only launch remains CPU resident.
                    let apple_unified_memory =
                        uses_apple_unified_memory(hardware.os, server.gpu_layers);
                    let fully_gpu = apple_unified_memory
                        || (weights_on_gpu && kv_on_gpu && !system_backed_gpu_spill);
                    let allocation_detail = if gpu_bytes > 0 || cpu_bytes > 0 {
                        format!(
                            " Reported allocations: {} GPU ({} KV) and {} CPU ({} KV).",
                            residency_bytes(gpu_bytes),
                            residency_bytes(report.gpu_kv_bytes),
                            residency_bytes(cpu_bytes),
                            residency_bytes(report.cpu_kv_bytes),
                        )
                    } else {
                        String::new()
                    };
                    let per_slot_context =
                        server.aggregate_context_size / u64::from(server.parallel_slots.max(1));
                    let reservation = format!(
                        " KV reservation: {} tokens across {} slot{} ({} per slot).",
                        server.aggregate_context_size,
                        server.parallel_slots,
                        if server.parallel_slots == 1 { "" } else { "s" },
                        per_slot_context,
                    );
                    let ssd_bytes = server.placement_plan.ssd_bytes.filter(|bytes| *bytes > 0);
                    let description = if let Some(bytes) = ssd_bytes {
                        format!(
                            "SSD streaming — about {} of weights are read from the SSD as needed.{reservation}{allocation_detail}",
                            residency_bytes(bytes),
                        )
                    } else if apple_unified_memory {
                        format!(
                            "GPU-addressable unified memory — Metal can directly access model weights and KV cache without CPU offload.{reservation}{allocation_detail}"
                        )
                    } else if system_backed_gpu_spill {
                        format!(
                            "System-memory spill active — llama.cpp reported {} of GPU buffers, above the {} dedicated GPU-memory budget, so the excess is system-backed.{reservation}{allocation_detail}",
                            residency_bytes(gpu_bytes),
                            residency_bytes(gpu_capacity.unwrap_or_default()),
                        )
                    } else if fully_gpu {
                        format!(
                            "Fully GPU resident — model weights and KV cache are on the GPU.{reservation}{allocation_detail}"
                        )
                    } else if server.gpu_layers == 0 {
                        format!(
                            "CPU resident — model weights and KV cache use CPU memory.{reservation}{allocation_detail}"
                        )
                    } else {
                        format!(
                            "CPU offload active — model weights or KV cache use CPU memory.{reservation}{allocation_detail}"
                        )
                    };
                    ModelResidency {
                        placement: if ssd_bytes.is_some() {
                            ModelResidencyPlacement::SsdStreaming
                        } else if fully_gpu {
                            ModelResidencyPlacement::Gpu
                        } else {
                            ModelResidencyPlacement::CpuOffload
                        },
                        backend: "llama.cpp",
                        description,
                        gpu_bytes: (gpu_bytes > 0).then_some(gpu_bytes),
                        cpu_bytes: (cpu_bytes > 0).then_some(cpu_bytes),
                        ssd_bytes,
                        warning: server.placement_plan.warning.clone(),
                        gpu_kv_bytes: (reported_kv > 0).then_some(report.gpu_kv_bytes),
                        cpu_kv_bytes: (reported_kv > 0).then_some(report.cpu_kv_bytes),
                        gpu_capacity_bytes: gpu_capacity,
                        aggregate_context_tokens: Some(server.aggregate_context_size),
                        parallel_slots: Some(server.parallel_slots),
                    }
                }
                None => ModelResidency {
                    placement: ModelResidencyPlacement::Unavailable,
                    backend: "llama.cpp",
                    description:
                        "Model placement is unavailable because no llama.cpp server is running."
                            .to_owned(),
                    gpu_bytes: None,
                    cpu_bytes: None,
                    ssd_bytes: None,
                    warning: None,
                    gpu_kv_bytes: None,
                    cpu_kv_bytes: None,
                    gpu_capacity_bytes: None,
                    aggregate_context_tokens: None,
                    parallel_slots: None,
                },
            };
        }

        if MlxKind::from_model_id(model_id).is_some() {
            let guard = self.mlx.lock().await;
            return if let Some(server) = guard.server.as_ref().filter(|_| {
                guard
                    .last_model_id
                    .as_deref()
                    .is_none_or(|id| id == model_id)
            }) {
                let model_path = std::path::Path::new(&server.model_ref);
                let model_bytes = if model_path.exists() {
                    sdcpp::path_disk_bytes(model_path)
                } else {
                    0
                };
                let memory_budget_bytes = hardware::detect()
                    .memory_bytes
                    .map(|bytes| bytes.saturating_mul(3) / 4)
                    .unwrap_or_default();
                ModelResidency {
                    placement: ModelResidencyPlacement::Gpu,
                    backend: "MLX",
                    description:
                        "GPU resident — MLX uses Apple unified memory, so the model is directly available to the GPU without CPU offload."
                            .to_owned(),
                    gpu_bytes: None,
                    cpu_bytes: None,
                    ssd_bytes: None,
                    warning: crate::placement::mlx_memory_warning(
                        model_bytes,
                        memory_budget_bytes,
                    ),
                    gpu_kv_bytes: None,
                    cpu_kv_bytes: None,
                    gpu_capacity_bytes: None,
                    aggregate_context_tokens: None,
                    parallel_slots: None,
                }
            } else {
                ModelResidency {
                    placement: ModelResidencyPlacement::Unavailable,
                    backend: "MLX",
                    description: "Model placement is unavailable because no MLX server is running."
                        .to_owned(),
                    gpu_bytes: None,
                    cpu_bytes: None,
                    ssd_bytes: None,
                    warning: None,
                    gpu_kv_bytes: None,
                    cpu_kv_bytes: None,
                    gpu_capacity_bytes: None,
                    aggregate_context_tokens: None,
                    parallel_slots: None,
                }
            };
        }

        if model_id.starts_with("ext:") {
            return ModelResidency {
                placement: ModelResidencyPlacement::Unavailable,
                backend: "extension",
                description: "The extension engine manages model placement.".into(),
                cpu_kv_bytes: None,
                gpu_bytes: None,
                cpu_bytes: None,
                ssd_bytes: None,
                warning: None,
                gpu_kv_bytes: None,
                gpu_capacity_bytes: None,
                aggregate_context_tokens: None,
                parallel_slots: None,
            };
        }
        ModelResidency {
            placement: ModelResidencyPlacement::Unavailable,
            backend: if model_id.starts_with("vllm:") {
                "vllm"
            } else {
                "remote"
            },
            description: if model_id.starts_with("vllm:") {
                "The vLLM engine manages model placement."
            } else {
                "Residency is managed by the remote backend and is not visible to Brazier."
            }
            .to_owned(),
            gpu_bytes: None,
            cpu_bytes: None,
            ssd_bytes: None,
            warning: None,
            gpu_kv_bytes: None,
            cpu_kv_bytes: None,
            gpu_capacity_bytes: None,
            aggregate_context_tokens: None,
            parallel_slots: None,
        }
    }

    pub async fn active_runtimes(&self) -> runtimes::ActiveRuntimes {
        let llama = self.llama.lock().await.binary.clone();
        let mlx = self.mlx.lock().await;
        let whisper = self.whisper.lock().await.binary.clone();
        let streaming_asr = self.streaming_asr.lock().await.python.clone();
        let sdcpp = self.sdcpp.lock().await.binary.clone();
        let voice = self.voice.lock().await.python.clone();
        runtimes::ActiveRuntimes {
            llama,
            mlx_lm: mlx.lm_python.clone(),
            mlx_vlm: mlx.vlm_python.clone(),
            vllm: self.vllm.lock().await.python.clone(),
            whisper,
            streaming_asr,
            sdcpp,
            voice,
        }
    }

    pub async fn settings(&self) -> RuntimeSettings {
        self.settings.lock().await.clone()
    }

    /// Point a mode default at a recommendation install. Persisted and applied
    /// to the in-memory copy without the server restarts `update_settings`
    /// performs — only the default pointers change.
    pub async fn apply_recommended_default(
        &self,
        category: &str,
        model_id: Option<&str>,
    ) -> anyhow::Result<bool> {
        let Some(model_id) = model_id else {
            return Ok(false);
        };
        let mut settings = self.settings.lock().await.clone();
        if !settings.set_recommended_default(category, model_id) {
            return Ok(false);
        }
        settings.validate()?;
        runtime_settings::save(&self.data_dir, &settings).await?;
        *self.settings.lock().await = settings;
        self.invalidate_models_cache().await;
        Ok(true)
    }

    /// Lock the voice runtime state (realtime voice sessions).
    pub async fn voice_state(&self) -> tokio::sync::MutexGuard<'_, VoiceState> {
        self.voice.lock().await
    }

    pub async fn update_settings(
        &self,
        mut settings: RuntimeSettings,
    ) -> anyhow::Result<RuntimeSettings> {
        settings.extra_model_library_paths = crate::model_library::normalize_library_paths(
            &settings.extra_model_library_paths,
            &self.settings.lock().await.extra_model_library_paths,
        )?;
        settings.validate()?;
        runtime_settings::save(&self.data_dir, &settings).await?;
        let (
            target_changed,
            library_paths_changed,
            llama_needs_restart,
            mlx_needs_restart,
            vllm_needs_restart,
            any_changed,
        ) = {
            let current = self.settings.lock().await;
            let llama_changed = current.persist_prompt_cache != settings.persist_prompt_cache
                || current.target != settings.target
                || current.context_size != settings.context_size
                || current.batch_size != settings.batch_size
                || current.threads != settings.threads
                || current.gpu_layers != settings.gpu_layers
                || current.flash_attention != settings.flash_attention
                || current.kv_cache_type_k != settings.kv_cache_type_k
                || current.kv_cache_type_v != settings.kv_cache_type_v
                || current.jinja != settings.jinja
                || current.binary_override != settings.binary_override;
            let mlx_changed = current.mlx_lm_python != settings.mlx_lm_python
                || current.mlx_vlm_python != settings.mlx_vlm_python
                || current.context_size != settings.context_size
                || current.kv_cache_type_k != settings.kv_cache_type_k
                || current.kv_cache_type_v != settings.kv_cache_type_v;
            let vllm_changed = current.vllm_python != settings.vllm_python
                || current.vllm_model != settings.vllm_model
                || current.vllm_models != settings.vllm_models
                || current.context_size != settings.context_size;
            (
                current.target != settings.target,
                current.extra_model_library_paths != settings.extra_model_library_paths,
                llama_changed,
                mlx_changed,
                vllm_changed,
                *current != settings,
            )
        };
        if any_changed {
            if llama_needs_restart {
                let old_server = {
                    let mut llama = self.llama.lock().await;
                    llama.generation = llama.generation.wrapping_add(1);
                    if target_changed && settings.binary_override.is_none() {
                        llama.binary = None;
                    }
                    llama.server.take()
                };
                if let Some(mut server) = old_server {
                    let _ = server.stop().await;
                }
            }
            if mlx_needs_restart {
                let old_server = {
                    let mut mlx = self.mlx.lock().await;
                    mlx.generation = mlx.generation.wrapping_add(1);
                    mlx.lm_python = settings.mlx_lm_python.as_ref().map(PathBuf::from);
                    mlx.vlm_python = settings.mlx_vlm_python.as_ref().map(PathBuf::from);
                    mlx.server.take()
                };
                if let Some(mut server) = old_server {
                    let _ = server.stop().await;
                }
            }
            if vllm_needs_restart {
                let old_server = {
                    let mut vllm_state = self.vllm.lock().await;
                    vllm_state.generation = vllm_state.generation.wrapping_add(1);
                    vllm_state.python = settings.vllm_python.as_ref().map(PathBuf::from);
                    vllm_state.server.take()
                };
                if let Some(mut server) = old_server {
                    let _ = server.stop().await;
                }
            }
            {
                let mut whisper = self.whisper.lock().await;
                whisper.binary = settings
                    .whisper_binary
                    .as_ref()
                    .map(PathBuf::from)
                    .or_else(|| whisper::resolve_binary(&self.data_dir, None));
            }
            {
                let mut streaming_asr = self.streaming_asr.lock().await;
                let next_python = settings
                    .streaming_asr_python
                    .as_ref()
                    .map(PathBuf::from)
                    .or_else(|| streaming_asr::resolve_python(&self.data_dir, None));
                if streaming_asr.python != next_python {
                    streaming_asr.worker = None;
                }
                streaming_asr.python = next_python;
            }
            {
                let mut sdcpp_state = self.sdcpp.lock().await;
                sdcpp_state.binary = settings
                    .sdcpp_binary
                    .as_ref()
                    .map(PathBuf::from)
                    .or_else(|| sdcpp::resolve_binary(&self.data_dir, None));
            }
            {
                let mut voice_state = self.voice.lock().await;
                voice_state.python = settings
                    .voice_python
                    .as_ref()
                    .map(PathBuf::from)
                    .or_else(|| voice::resolve_python(&self.data_dir, None));
            }
        }
        {
            let mut current = self.settings.lock().await;
            *current = settings.clone();
        }
        if library_paths_changed || vllm_needs_restart {
            self.invalidate_models_cache().await;
        }
        Ok(settings)
    }

    /// Currently selected llama-server binary, if any.
    pub async fn active_binary(&self) -> Option<PathBuf> {
        self.llama.lock().await.binary.clone()
    }

    /// Pin a specific llama-server binary and persist the choice. Stops any
    /// running server so the next generation uses the new binary.
    pub async fn activate_binary(&self, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "runtime binary not found: {}",
            path.display()
        );
        anyhow::ensure!(
            llama::is_llama_server_path(&path),
            "{} is not a {} binary",
            path.display(),
            llama::binary_name()
        );
        let runnable = {
            let candidate = path.clone();
            tokio::task::spawn_blocking(move || llama::binary_appears_runnable(&candidate))
                .await
                .unwrap_or(false)
        };
        anyhow::ensure!(
            runnable,
            "{} failed a smoke test (missing shared libraries or incompatible build)",
            path.display()
        );
        let _op_guard = self.llama_op.lock().await;
        let mut settings = self.settings.lock().await;
        settings.binary_override = Some(path.display().to_string());
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        let mut guard = self.llama.lock().await;
        if let Some(mut server) = guard.server.take() {
            let _ = server.stop().await;
        }
        guard.binary = Some(path.clone());
        Ok(path)
    }

    /// Pin a MLX Python interpreter and persist the choice.
    pub async fn activate_python(&self, kind: MlxKind, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "runtime Python interpreter not found: {}",
            path.display()
        );
        anyhow::ensure!(
            mlx::python_appears_runnable(&path, kind),
            "{} failed an import check for {}",
            path.display(),
            kind.engine_id()
        );
        let mut settings = self.settings.lock().await;
        match kind {
            MlxKind::Lm => settings.mlx_lm_python = Some(path.display().to_string()),
            MlxKind::Vlm => settings.mlx_vlm_python = Some(path.display().to_string()),
        }
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        let mut mlx = self.mlx.lock().await;
        if let Some(mut server) = mlx.server.take() {
            let _ = server.stop().await;
        }
        match kind {
            MlxKind::Lm => mlx.lm_python = Some(path.clone()),
            MlxKind::Vlm => mlx.vlm_python = Some(path.clone()),
        }
        Ok(path)
    }

    /// Pin a vLLM interpreter. A model remains an explicit setting because vLLM
    /// loads Hugging Face repositories itself instead of Brazier's GGUF store.
    pub async fn activate_vllm(&self, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "vLLM Python interpreter not found: {}",
            path.display()
        );
        anyhow::ensure!(
            vllm::python_provides_vllm(&path).await,
            "{} failed an import check for vLLM",
            path.display()
        );
        let mut settings = self.settings.lock().await;
        settings.vllm_python = Some(path.display().to_string());
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        let mut state = self.vllm.lock().await;
        if let Some(mut server) = state.server.take() {
            let _ = server.stop().await;
        }
        state.python = Some(path.clone());
        Ok(path)
    }

    /// Pin a whisper-cli / whisperkit-cli binary and persist the choice.
    pub async fn activate_whisper(&self, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "whisper binary not found: {}",
            path.display()
        );
        let runnable = {
            let candidate = path.clone();
            tokio::task::spawn_blocking(move || {
                if crate::whisperkit::is_whisperkit_binary(&candidate) {
                    crate::whisperkit::binary_appears_runnable(&candidate)
                } else {
                    whisper::binary_appears_runnable(&candidate)
                }
            })
            .await
            .unwrap_or(false)
        };
        anyhow::ensure!(
            runnable,
            "{} failed a smoke test (missing shared libraries or incompatible build)",
            path.display()
        );
        let mut settings = self.settings.lock().await;
        settings.whisper_binary = Some(path.display().to_string());
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        self.whisper.lock().await.binary = Some(path.clone());
        Ok(path)
    }

    /// Pin an sd-cli binary and persist the choice.
    pub async fn activate_sdcpp(&self, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "sd-cli binary not found: {}",
            path.display()
        );
        let runnable = {
            let candidate = path.clone();
            tokio::task::spawn_blocking(move || sdcpp::binary_appears_runnable(&candidate))
                .await
                .unwrap_or(false)
        };
        anyhow::ensure!(
            runnable,
            "{} failed a smoke test (missing shared libraries or incompatible build)",
            path.display()
        );
        let mut settings = self.settings.lock().await;
        settings.sdcpp_binary = Some(path.display().to_string());
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        self.sdcpp.lock().await.binary = Some(path.clone());
        Ok(path)
    }

    /// Pin a vLLM-Omni / Fish MLX voice Python interpreter and persist the choice.
    pub async fn activate_voice(&self, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "Voice Python interpreter not found: {}",
            path.display()
        );
        let runnable = {
            let candidate = path.clone();
            tokio::task::spawn_blocking(move || voice::python_appears_runnable(&candidate))
                .await
                .unwrap_or(false)
        };
        anyhow::ensure!(
            runnable,
            "{} failed an import check for vLLM-Omni or Fish MLX",
            path.display()
        );
        let mut settings = self.settings.lock().await;
        settings.voice_python = Some(path.display().to_string());
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        let mut voice_state = self.voice.lock().await;
        if let Some(mut server) = voice_state.server.take() {
            let _ = server.stop().await;
        }
        voice_state.python = Some(path.clone());
        Ok(path)
    }

    /// Pin a streaming ASR Python interpreter and persist the choice.
    pub async fn activate_streaming_asr(&self, path: PathBuf) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            path.is_file(),
            "streaming ASR Python not found: {}",
            path.display()
        );
        let runnable = {
            let candidate = path.clone();
            tokio::task::spawn_blocking(move || streaming_asr::python_appears_runnable(&candidate))
                .await
                .unwrap_or(false)
        };
        anyhow::ensure!(
            runnable,
            "{} failed an import check for streaming ASR",
            path.display()
        );
        let mut settings = self.settings.lock().await;
        settings.streaming_asr_python = Some(path.display().to_string());
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        self.streaming_asr.lock().await.python = Some(path.clone());
        Ok(path)
    }

    /// Forget a runtime that was removed from disk.
    pub async fn release_runtime(&self, path: &std::path::Path) -> anyhow::Result<()> {
        self.release_binary(path).await?;
        {
            let mut whisper = self.whisper.lock().await;
            if whisper.binary.as_deref() == Some(path) {
                whisper.binary = None;
            }
        }
        {
            let mut streaming_asr = self.streaming_asr.lock().await;
            if streaming_asr.python.as_deref() == Some(path) {
                streaming_asr.python = None;
            }
        }
        {
            let mut sdcpp = self.sdcpp.lock().await;
            if sdcpp.binary.as_deref() == Some(path) {
                sdcpp.binary = None;
            }
        }
        {
            let mut voice_state = self.voice.lock().await;
            let served_from_deleted = voice_state
                .server
                .as_ref()
                .is_some_and(|server| server.python == path);
            if served_from_deleted && let Some(mut server) = voice_state.server.take() {
                let _ = server.stop().await;
            }
            if voice_state.python.as_deref() == Some(path) {
                voice_state.python = None;
            }
        }
        {
            let mut vllm_state = self.vllm.lock().await;
            let served_from_deleted = vllm_state
                .server
                .as_ref()
                .is_some_and(|server| server.python == path);
            if served_from_deleted && let Some(mut server) = vllm_state.server.take() {
                let _ = server.stop().await;
            }
            if vllm_state.python.as_deref() == Some(path) {
                vllm_state.python = None;
            }
        }
        let mut mlx = self.mlx.lock().await;
        let served_from_deleted = mlx
            .server
            .as_ref()
            .is_some_and(|server| server.python == path);
        if served_from_deleted && let Some(mut server) = mlx.server.take() {
            let _ = server.stop().await;
        }
        if mlx.lm_python.as_deref() == Some(path) {
            mlx.lm_python = None;
        }
        if mlx.vlm_python.as_deref() == Some(path) {
            mlx.vlm_python = None;
        }
        drop(mlx);
        let mut settings = self.settings.lock().await;
        let mut changed = false;
        if settings.mlx_lm_python.as_deref() == Some(&path.display().to_string()) {
            settings.mlx_lm_python = None;
            changed = true;
        }
        if settings.mlx_vlm_python.as_deref() == Some(&path.display().to_string()) {
            settings.mlx_vlm_python = None;
            changed = true;
        }
        if settings.vllm_python.as_deref() == Some(&path.display().to_string()) {
            settings.vllm_python = None;
            changed = true;
        }
        if settings.whisper_binary.as_deref() == Some(&path.display().to_string()) {
            settings.whisper_binary = None;
            changed = true;
        }
        if settings.streaming_asr_python.as_deref() == Some(&path.display().to_string()) {
            settings.streaming_asr_python = None;
            changed = true;
        }
        if settings.sdcpp_binary.as_deref() == Some(&path.display().to_string()) {
            settings.sdcpp_binary = None;
            changed = true;
        }
        if settings.voice_python.as_deref() == Some(&path.display().to_string()) {
            settings.voice_python = None;
            changed = true;
        }
        if changed {
            runtime_settings::save(&self.data_dir, &settings).await?;
        }
        Ok(())
    }

    /// Forget a binary that was removed from disk. Clears the pin if it pointed
    /// at the deleted path and stops any server running from it.
    pub async fn release_binary(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let mut guard = self.llama.lock().await;
        let served_from_deleted = guard
            .server
            .as_ref()
            .is_some_and(|server| server.binary == path);
        if served_from_deleted && let Some(mut server) = guard.server.take() {
            let _ = server.stop().await;
        }
        if guard.binary.as_deref() == Some(path) {
            guard.binary = None;
        }
        drop(guard);
        let mut settings = self.settings.lock().await;
        if settings.binary_override.as_deref() == Some(&path.display().to_string()) {
            settings.binary_override = None;
            runtime_settings::save(&self.data_dir, &settings).await?;
        }
        Ok(())
    }

    /// Stop the server if it is serving the given model (used before deletion).
    pub async fn release_model(&self, model_id: &str) {
        if model_id.starts_with("ext:") {
            let mut slot = self.extension.lock().await;
            if slot.as_ref().is_some_and(|s| s.model_id == model_id)
                && let Some(mut server) = slot.take()
            {
                server.stop().await;
            }
            return;
        }
        if runtimes::engine_for_model_id(model_id) == Some(runtimes::ENGINE) {
            let extra = self.extra_library_paths().await;
            if let Ok(model_path) =
                models_store::path_for_model_id(&self.data_dir, model_id, &extra)
            {
                let old = {
                    let mut guard = self.llama.lock().await;
                    if guard
                        .server
                        .as_ref()
                        .is_some_and(|server| server.model_path == model_path)
                    {
                        guard.generation = guard.generation.wrapping_add(1);
                        guard.server.take()
                    } else {
                        None
                    }
                };
                if let Some(mut server) = old {
                    let _ = server.stop().await;
                }
            }
            return;
        }
        if MlxKind::from_model_id(model_id).is_some()
            && let Ok(model_ref) = models_store::mlx_server_model_ref(
                &self.data_dir,
                model_id,
                &self.extra_library_paths().await,
            )
        {
            let old = {
                let mut guard = self.mlx.lock().await;
                if guard
                    .server
                    .as_ref()
                    .is_some_and(|server| server.model_ref == model_ref)
                {
                    guard.generation = guard.generation.wrapping_add(1);
                    guard.server.take()
                } else {
                    None
                }
            };
            if let Some(mut server) = old {
                let _ = server.stop().await;
            }
            return;
        }
        if let Some(model_ref) = model_id.strip_prefix("vllm:") {
            let old = {
                let mut guard = self.vllm.lock().await;
                if guard
                    .server
                    .as_ref()
                    .is_some_and(|server| server.model_ref == model_ref)
                {
                    guard.generation = guard.generation.wrapping_add(1);
                    guard.server.take()
                } else {
                    None
                }
            };
            if let Some(mut server) = old {
                let _ = server.stop().await;
            }
        }
    }

    /// Decide whether resident chat servers must be evicted to fit a generation
    /// model of `gen_bytes`, act on the configured policy, and return a plan the
    /// caller passes to [`Runtime::restore_after_generation`] once done.
    pub async fn prepare_generation_memory(&self, gen_bytes: u64) -> GenerationMemoryPlan {
        use crate::runtime_settings::GenerationMemoryPolicy;
        let settings = self.settings.lock().await.clone();
        let policy = settings.generation_memory_policy;
        if matches!(policy, GenerationMemoryPolicy::Coresident) {
            return GenerationMemoryPlan::noop("policy: keep chat and generation models resident");
        }

        let (llama_path, llama_model_id, llama_profile, llama_bytes, reload_cache_root) = {
            let guard = self.llama.lock().await;
            match guard.server.as_ref() {
                Some(server) => {
                    let path = server.model_path.clone();
                    let bytes = file_size(&path);
                    (
                        Some(path),
                        guard.last_model_id.clone(),
                        guard.last_profile.clone(),
                        bytes,
                        server.cache_root.clone(),
                    )
                }
                None => (None, None, None, 0, None),
            }
        };
        let (mlx_resident, mlx_bytes) = {
            let guard = self.mlx.lock().await;
            match guard.server.as_ref() {
                Some(server) => {
                    let path = std::path::Path::new(&server.model_ref);
                    let bytes = if path.exists() {
                        crate::sdcpp::path_disk_bytes(path)
                    } else {
                        0
                    };
                    (true, bytes)
                }
                None => (false, 0),
            }
        };
        let vllm_resident = self.vllm.lock().await.server.is_some();
        let resident_bytes = llama_bytes.saturating_add(mlx_bytes);
        if llama_path.is_none() && !mlx_resident && !vllm_resident {
            return GenerationMemoryPlan::noop("no chat model resident");
        }

        let must_evict = match policy {
            GenerationMemoryPolicy::Exclusive => true,
            GenerationMemoryPolicy::Coresident => false,
            GenerationMemoryPolicy::Auto => {
                if vllm_resident {
                    // vLLM reserves GPU memory aggressively via gpu_memory_utilization.
                    true
                } else {
                    const MAX_PLAUSIBLE_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024 * 1024;
                    let hw = crate::hardware::detect();
                    let detected = hw
                        .usable_model_memory_bytes
                        .or(hw.memory_bytes)
                        .unwrap_or(0);
                    let total = if detected == 0 || detected > MAX_PLAUSIBLE_MEMORY_BYTES {
                        0
                    } else {
                        detected
                    };
                    if total == 0 {
                        // Unknown system memory: keep the chat model to avoid churn.
                        false
                    } else {
                        let headroom = (settings.generation_memory_headroom_mb as u64)
                            .saturating_mul(1024 * 1024);
                        let budget = (total as u128 * 85 / 100) as u64;
                        resident_bytes
                            .saturating_add(gen_bytes)
                            .saturating_add(headroom)
                            > budget
                    }
                }
            }
        };
        if !must_evict {
            return GenerationMemoryPlan::noop("chat and generation models fit together");
        }

        let reason = if matches!(policy, GenerationMemoryPolicy::Exclusive) {
            "policy: exclusive generation — evicted chat model".to_owned()
        } else {
            "evicted chat model so the generation model fits in memory".to_owned()
        };
        let (reload_llama_path, reload_llama_model_id, reload_llama_profile) =
            if settings.reload_llm_after_generation {
                (llama_path.clone(), llama_model_id, llama_profile)
            } else {
                (None, None, None)
            };
        self.unload_chat_model().await;
        tracing::info!(reason = %reason, "pre-generation memory arbitration evicted chat model");
        GenerationMemoryPlan {
            ejected: true,
            reason,
            reload_llama_path,
            reload_cache_root,
            reload_llama_model_id,
            reload_llama_profile,
        }
    }

    /// Reload a chat model evicted by [`Runtime::prepare_generation_memory`].
    /// MLX and vLLM servers are left to reload lazily on the next chat request.
    pub async fn restore_after_generation(&self, plan: GenerationMemoryPlan) {
        if let Some(path) = plan.reload_llama_path
            && let Err(error) = self
                .ensure_server_for_model_with_profile(
                    &path,
                    plan.reload_llama_profile.as_ref(),
                    plan.reload_llama_model_id.as_deref(),
                    plan.reload_cache_root.as_deref(),
                    // The remembered profile holds the slot count it had.
                    SlotUse::Agent,
                )
                .await
        {
            tracing::warn!(%error, "failed to reload chat model after generation");
        }
    }

    /// Refuse a ROCm build that has no device code for this machine's GPU.
    ///
    /// This is the point where the check can be made against the thing that
    /// actually knows. Selecting an uncovered build does not fail cleanly later:
    /// llama.cpp commits to the HIP backend, dispatches a kernel that has no code
    /// object, and the GPU hangs.
    fn verify_rocm_target(&self, binary: &std::path::Path) -> anyhow::Result<()> {
        let bin_dir = binary.parent().unwrap_or(binary);
        let support = rocm::support(&hardware::amd_gfx_arches(), &rocm::install_arches(bin_dir));
        match support.rejection() {
            Some(message) => Err(anyhow::anyhow!(message)),
            None => Ok(()),
        }
    }

    /// Activate a runtime inventory entry. This makes it the default for every model without a pairing of its own.
    pub async fn activate_runtime_entry(
        &self,
        entry: &runtimes::RuntimeEntry,
    ) -> anyhow::Result<PathBuf> {
        let path = self.switch_runtime(entry).await?;
        self.forget_default_runtime(&entry.engine).await;
        Ok(path)
    }

    /// Switch to the runtime a model is paired with, remembering the default.
    async fn activate_for_model(
        &self,
        entry: &runtimes::RuntimeEntry,
        entries: &[runtimes::RuntimeEntry],
    ) -> anyhow::Result<()> {
        let default = entries
            .iter()
            .find(|other| other.engine == entry.engine && other.active)
            .filter(|other| other.id != entry.id)
            .map(|other| other.id.clone());
        self.switch_runtime(entry).await?;
        if let Some(default) = default {
            let mut bindings = model_bindings::load(&self.data_dir);
            if !bindings.defaults.contains_key(&entry.engine) {
                bindings.defaults.insert(entry.engine.clone(), default);
                model_bindings::save(&self.data_dir, &bindings).await?;
            }
        }
        Ok(())
    }

    async fn forget_default_runtime(&self, engine: &str) {
        let mut bindings = model_bindings::load(&self.data_dir);
        if bindings.defaults.remove(engine).is_some()
            && let Err(error) = model_bindings::save(&self.data_dir, &bindings).await
        {
            tracing::warn!(engine, %error, "could not clear the remembered default runtime");
        }
    }

    /// Undo a paired model's switch before a model without a pairing runs.
    async fn restore_default_runtime(&self, model_id: &str) {
        let Some(engine) = runtimes::engine_for_model_id(model_id) else {
            return;
        };
        let bindings = model_bindings::load(&self.data_dir);
        let Some(default) = bindings.defaults.get(engine) else {
            return;
        };
        let path_env = std::env::var("PATH").ok();
        let active = self.active_runtimes().await;
        let entries = runtimes::list(&self.data_dir, &active, path_env.as_deref(), false);
        if let Some(entry) = entries.iter().find(|entry| entry.id == *default)
            && !entry.active
            && let Err(error) = self.switch_runtime(entry).await
        {
            tracing::warn!(model_id, runtime_id = %entry.id, %error, "could not restore the default runtime");
            return;
        }
        self.forget_default_runtime(engine).await;
    }

    /// Put a runtime into the slot its engine belongs to.
    ///
    /// The only dispatch point: an entry's engine decides which slot it fills,
    /// and an engine with no slot is refused rather than falling through. A
    /// missing arm here previously pinned a voice virtualenv interpreter as the
    /// llama-server binary, which then failed on the next chat request.
    async fn switch_runtime(&self, entry: &runtimes::RuntimeEntry) -> anyhow::Result<PathBuf> {
        let path = PathBuf::from(&entry.path);
        if entry.target.as_deref() == Some(RuntimeTarget::Rocm.as_str()) {
            self.verify_rocm_target(&path)?;
        }
        let slot = runtime_slot(&entry.engine)
            .ok_or_else(|| anyhow::anyhow!("`{}` runtimes cannot be activated", entry.engine))?;
        match slot {
            RuntimeSlot::Llama => self.activate_binary(path).await,
            RuntimeSlot::MlxLm => self.activate_python(MlxKind::Lm, path).await,
            RuntimeSlot::MlxVlm => self.activate_python(MlxKind::Vlm, path).await,
            RuntimeSlot::Vllm => self.activate_vllm(path).await,
            RuntimeSlot::Whisper => self.activate_whisper(path).await,
            RuntimeSlot::StreamingAsr => self.activate_streaming_asr(path).await,
            RuntimeSlot::SdCpp => self.activate_sdcpp(path).await,
            RuntimeSlot::Voice => self.activate_voice(path).await,
        }
    }

    /// Pair a model with a runtime and switch to it now. Models without a
    /// pairing keep the default they had.
    pub async fn pair_model(
        &self,
        model_id: &str,
        runtime_id: &str,
    ) -> anyhow::Result<model_bindings::ModelRuntimeBindings> {
        let path_env = std::env::var("PATH").ok();
        let active = self.active_runtimes().await;
        let entries = runtimes::list(&self.data_dir, &active, path_env.as_deref(), false);
        let entry = entries
            .iter()
            .find(|entry| entry.id == runtime_id)
            .ok_or_else(|| anyhow::anyhow!("unknown runtime `{runtime_id}`"))?;
        self.activate_for_model(entry, &entries).await?;
        model_bindings::set_binding(&self.data_dir, model_id, runtime_id).await
    }

    /// Clear a runtime's explicit activation and stop its resident server.
    pub async fn deactivate_runtime_entry(
        &self,
        entry: &runtimes::RuntimeEntry,
    ) -> anyhow::Result<()> {
        let mut settings = self.settings.lock().await;
        let slot = runtime_slot(&entry.engine)
            .ok_or_else(|| anyhow::anyhow!("`{}` runtimes cannot be deactivated", entry.engine))?;
        match slot {
            RuntimeSlot::Llama => settings.binary_override = None,
            RuntimeSlot::MlxLm => settings.mlx_lm_python = None,
            RuntimeSlot::MlxVlm => settings.mlx_vlm_python = None,
            RuntimeSlot::Vllm => settings.vllm_python = None,
            RuntimeSlot::Whisper => settings.whisper_binary = None,
            RuntimeSlot::StreamingAsr => settings.streaming_asr_python = None,
            RuntimeSlot::SdCpp => settings.sdcpp_binary = None,
            RuntimeSlot::Voice => settings.voice_python = None,
        }
        runtime_settings::save(&self.data_dir, &settings).await?;
        drop(settings);
        match slot {
            RuntimeSlot::Llama => {
                let mut state = self.llama.lock().await;
                if let Some(mut server) = state.server.take() {
                    let _ = server.stop().await;
                }
                state.binary = None;
            }
            RuntimeSlot::MlxLm => {
                let mut state = self.mlx.lock().await;
                if let Some(mut server) = state.server.take() {
                    let _ = server.stop().await;
                }
                state.lm_python = None;
            }
            RuntimeSlot::MlxVlm => {
                let mut state = self.mlx.lock().await;
                if let Some(mut server) = state.server.take() {
                    let _ = server.stop().await;
                }
                state.vlm_python = None;
            }
            RuntimeSlot::Vllm => {
                let mut state = self.vllm.lock().await;
                if let Some(mut server) = state.server.take() {
                    let _ = server.stop().await;
                }
                state.python = None;
            }
            RuntimeSlot::Whisper => {
                self.whisper.lock().await.binary = None;
            }
            RuntimeSlot::StreamingAsr => {
                let mut state = self.streaming_asr.lock().await;
                state.worker = None;
                state.python = None;
            }
            RuntimeSlot::SdCpp => {
                self.sdcpp.lock().await.binary = None;
            }
            RuntimeSlot::Voice => {
                let mut state = self.voice.lock().await;
                if let Some(mut server) = state.server.take() {
                    let _ = server.stop().await;
                }
                state.python = None;
            }
        }
        Ok(())
    }

    /// Activate the runtime this model is paired with.
    ///
    /// A deleted, renamed, or broken runtime must not fail the next request:
    /// try another runtime of the same engine (or a related voice backend) and
    /// persist that so the pairing does not keep pointing at a ghost. If the
    /// paired runtime is already active, do nothing — re-pinning would bounce
    /// a live llama-server on every message.
    async fn apply_model_binding(&self, model_id: &str) -> anyhow::Result<()> {
        let bindings = model_bindings::load(&self.data_dir);
        let Some(runtime_id) = bindings.get(model_id).map(str::to_owned) else {
            self.restore_default_runtime(model_id).await;
            return Ok(());
        };
        let path_env = std::env::var("PATH").ok();
        let active = self.active_runtimes().await;
        let entries = runtimes::list(&self.data_dir, &active, path_env.as_deref(), false);

        if let Some(entry) = entries.iter().find(|entry| entry.id == runtime_id) {
            if entry.active {
                return Ok(());
            }
            match self.activate_for_model(entry, &entries).await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    tracing::warn!(
                        model_id,
                        runtime_id = %runtime_id,
                        %error,
                        "paired runtime failed to activate; trying another"
                    );
                }
            }
        } else {
            tracing::info!(
                model_id,
                from = %runtime_id,
                "paired runtime is gone; falling back"
            );
        }

        let fallbacks = runtimes::engine_for_model_id(model_id)
            .map(|engine| runtimes::fallbacks_for_engine(&entries, engine))
            .unwrap_or_default();
        for entry in fallbacks {
            if entry.id == runtime_id {
                continue;
            }
            if entry.active {
                let _ = model_bindings::set_binding(&self.data_dir, model_id, &entry.id).await;
                return Ok(());
            }
            match self.activate_for_model(entry, &entries).await {
                Ok(()) => {
                    let _ = model_bindings::set_binding(&self.data_dir, model_id, &entry.id).await;
                    return Ok(());
                }
                Err(error) => {
                    tracing::warn!(
                        model_id,
                        runtime_id = %entry.id,
                        %error,
                        "fallback runtime failed to activate"
                    );
                }
            }
        }
        tracing::info!(
            model_id,
            from = %runtime_id,
            "paired runtime is gone; using the active engine runtime"
        );
        let _ = model_bindings::clear_binding(&self.data_dir, model_id).await;
        Ok(())
    }

    async fn prepare_with_recovery(
        &self,
        request: &ChatCompletionRequest,
        load_tx: LoadNotifier,
        explicitly_loading: bool,
    ) -> anyhow::Result<Prepared> {
        self.apply_model_binding(&request.model).await?;
        match self
            .prepare_generation(request, load_tx.clone(), explicitly_loading)
            .await
        {
            Ok(value) => Ok(value),
            Err(error) => {
                let Some(load_err) = error.downcast_ref::<ModelLoadError>() else {
                    return Err(error);
                };
                for hint in &load_err.fork_hints {
                    let active = self.active_runtimes().await;
                    let Some(entry) = runtimes::find_for_fork(&self.data_dir, &active, hint) else {
                        continue;
                    };
                    self.pair_model(&request.model, &entry.id).await?;
                    if let Some(tx) = &load_tx {
                        let _ = tx
                            .send(Ok(StreamEvent::Load {
                                phase: "fork".to_owned(),
                                message: format!("Paired with {} — retrying load…", entry.label),
                            }))
                            .await;
                    }
                    return self
                        .prepare_generation(request, load_tx, explicitly_loading)
                        .await;
                }
                Err(ModelLoadError {
                    cause: load_err.cause.clone(),
                    fork_hints: load_err.fork_hints.clone(),
                }
                .into())
            }
        }
    }

    /// Transcribe audio through the resident streaming ASR worker.
    ///
    /// The worker holds a loaded model, so the cost of a request is decoding
    /// rather than decoding plus a model load. Requests serialise on the state
    /// lock, which is what the worker's line protocol requires anyway.
    ///
    /// A worker that has died, or that loaded a different model, is replaced.
    pub async fn transcribe_streaming(
        &self,
        model: &std::path::Path,
        audio: &std::path::Path,
        lookahead: Option<u32>,
        events: tokio::sync::mpsc::Sender<anyhow::Result<streaming_asr::WorkerEvent>>,
    ) -> anyhow::Result<String> {
        // The package directory itself, not the recipe directory that holds it:
        // pointing one level too high leaves Python to fall back to whatever
        // copy was installed into the virtualenv, which is the stale one.
        let package_dir =
            crate::build_recipe::ensure_recipe_files(&self.data_dir)?.join("streaming_asr_pkg");
        let mut state = self.streaming_asr.lock().await;
        let python = state
            .python
            .clone()
            .ok_or_else(|| anyhow::anyhow!("streaming ASR interpreter is not installed"))?;
        let reusable = state
            .worker
            .as_mut()
            .is_some_and(|worker| worker.serves(&python, model));
        if !reusable {
            state.worker = Some(
                streaming_asr::Worker::start(
                    &python,
                    model,
                    &package_dir,
                    lookahead.unwrap_or(streaming_asr::DEFAULT_LOOKAHEAD),
                )
                .await?,
            );
        }
        let worker = state.worker.as_mut().expect("worker present above");
        match worker.transcribe(audio, lookahead, &events).await {
            Ok(text) => Ok(text),
            Err(error) => {
                // A request error leaves the worker serving; a broken pipe does
                // not, and the distinction is whether it is still alive.
                if !worker.serves(&python, model) {
                    state.worker = None;
                }
                Err(error)
            }
        }
    }

    /// Feed live PCM into the resident streaming ASR worker.
    ///
    /// Unlike `transcribe_streaming`, the receiver is consumed concurrently
    /// with decoder output. This is the input-streaming path used by voice mode;
    /// no temporary WAV or repeated snapshot is involved.
    pub async fn transcribe_streaming_pcm(
        &self,
        model: &std::path::Path,
        sample_rate: u32,
        lookahead: Option<u32>,
        audio: tokio::sync::mpsc::Receiver<Vec<u8>>,
        events: tokio::sync::mpsc::Sender<anyhow::Result<streaming_asr::WorkerEvent>>,
    ) -> anyhow::Result<String> {
        let package_dir =
            crate::build_recipe::ensure_recipe_files(&self.data_dir)?.join("streaming_asr_pkg");
        let mut state = self.streaming_asr.lock().await;
        let python = state
            .python
            .clone()
            .ok_or_else(|| anyhow::anyhow!("streaming ASR interpreter is not installed"))?;
        let reusable = state
            .worker
            .as_mut()
            .is_some_and(|worker| worker.serves(&python, model));
        if !reusable {
            state.worker = Some(
                streaming_asr::Worker::start(
                    &python,
                    model,
                    &package_dir,
                    lookahead.unwrap_or(streaming_asr::DEFAULT_LOOKAHEAD),
                )
                .await?,
            );
        }
        let worker = state.worker.as_mut().expect("worker present above");
        match worker
            .transcribe_pcm(sample_rate, lookahead, audio, &events)
            .await
        {
            Ok(text) => Ok(text),
            Err(error) => {
                // A live decoder may still own a generation thread even when
                // Python managed to report an error. Replace it after any live
                // failure so the next utterance never inherits a busy source.
                state.worker = None;
                Err(error)
            }
        }
    }

    /// Discover an existing binary or download a managed release.
    pub async fn ensure_llama_binary(&self) -> anyhow::Result<PathBuf> {
        self.ensure_llama_binary_with_progress(None, false, Box::new(|_| {}))
            .await
    }

    pub async fn ensure_whisper_binary_with_progress(
        &self,
        target_override: Option<crate::runtime_settings::RuntimeTarget>,
        force: bool,
        mut progress: ProgressCallback,
    ) -> anyhow::Result<PathBuf> {
        let target = if let Some(target) = target_override {
            target
        } else {
            self.settings.lock().await.target
        };
        if target_override.is_none() && !force {
            let guard = self.whisper.lock().await;
            if let Some(path) = &guard.binary
                && path.is_file()
                && whisper::binary_appears_runnable(path)
            {
                progress(ProgressEvent::phase(
                    "skip",
                    "Using the active whisper-cli binary",
                ));
                progress(ProgressEvent::done(serde_json::json!({
                    "binary": path.display().to_string(),
                    "status": "ready",
                    "source": "active"
                })));
                return Ok(path.clone());
            }
        }
        let channel = self.settings.lock().await.whisper_release_channel;
        let path = whisper::ensure_binary_with_progress(
            &self.http,
            &self.data_dir,
            target,
            channel,
            force,
            progress,
        )
        .await?;
        if target_override.is_none() {
            let mut guard = self.whisper.lock().await;
            guard.binary = Some(path.clone());
        }
        Ok(path)
    }

    pub async fn ensure_sdcpp_binary_with_progress(
        &self,
        target_override: Option<crate::runtime_settings::RuntimeTarget>,
        force: bool,
        mut progress: ProgressCallback,
    ) -> anyhow::Result<PathBuf> {
        let target = if let Some(target) = target_override {
            target
        } else {
            self.settings.lock().await.target
        };
        if target_override.is_none() && !force {
            let guard = self.sdcpp.lock().await;
            if let Some(path) = &guard.binary
                && path.is_file()
                && sdcpp::binary_appears_runnable(path)
            {
                progress(ProgressEvent::phase(
                    "skip",
                    "Using the active sd-cli binary",
                ));
                progress(ProgressEvent::done(serde_json::json!({
                    "binary": path.display().to_string(),
                    "status": "ready",
                    "source": "active"
                })));
                return Ok(path.clone());
            }
        }
        let channel = self.settings.lock().await.sdcpp_release_channel;
        let path = sdcpp::ensure_binary_with_progress(
            &self.http,
            &self.data_dir,
            target,
            channel,
            force,
            progress,
        )
        .await?;
        if target_override.is_none() {
            let mut guard = self.sdcpp.lock().await;
            guard.binary = Some(path.clone());
        }
        Ok(path)
    }

    pub async fn ensure_llama_binary_with_progress(
        &self,
        target_override: Option<crate::runtime_settings::RuntimeTarget>,
        force: bool,
        mut progress: ProgressCallback,
    ) -> anyhow::Result<PathBuf> {
        let target = if let Some(target) = target_override {
            target
        } else {
            self.settings.lock().await.target
        };
        if target_override.is_none() && !force {
            let guard = self.llama.lock().await;
            if let Some(path) = &guard.binary
                && path.is_file()
                && llama::binary_appears_runnable(path)
            {
                progress(ProgressEvent::phase(
                    "skip",
                    "Using the active llama-server binary",
                ));
                progress(ProgressEvent::done(serde_json::json!({
                    "binary": path.display().to_string(),
                    "status": "ready",
                    "source": "active"
                })));
                return Ok(path.clone());
            }
        }
        let channel = self.settings.lock().await.llama_release_channel;
        let path = llama::ensure_binary_with_progress(
            &self.http,
            &self.data_dir,
            target,
            channel,
            force,
            progress,
        )
        .await?;
        // Check the build that just landed rather than the machine's GPU list:
        // an uncovered pairing hangs the GPU instead of erroring.
        if target == RuntimeTarget::Rocm {
            self.verify_rocm_target(&path)?;
        }
        if force {
            // Replacing files under a running llama-server leaves the old
            // binary mapped. Stop it so the next request starts the new build.
            let mut guard = self.llama.lock().await;
            let serving = guard
                .server
                .as_ref()
                .is_some_and(|server| server.binary == path);
            if serving && let Some(mut server) = guard.server.take() {
                let _ = server.stop().await;
            }
            if serving || guard.binary.as_deref() == Some(path.as_path()) {
                guard.binary = Some(path.clone());
            }
        }
        if target_override.is_none() {
            let mut guard = self.llama.lock().await;
            guard.binary = Some(path.clone());
        }
        Ok(path)
    }

    /// Start llama-server for a model, or confirm the running one was started
    /// the way that model is configured now.
    ///
    /// Context size, KV cache type, and LoRAs are all fixed when the process
    /// starts, so a model whose configuration changed since it loaded has to be
    /// reloaded — otherwise the settings say one thing and the server does
    /// another until something else happens to restart it.
    async fn ensure_server_for_model_with_profile(
        &self,
        model_path: &std::path::Path,
        profile: Option<&crate::model_settings::TextProfile>,
        model_id: Option<&str>,
        cache_root: Option<&std::path::Path>,
        slot_use: SlotUse,
    ) -> anyhow::Result<()> {
        let _op_guard = self.llama_op.lock().await;
        let settings = self.settings.lock().await.clone();
        let loaded = {
            let guard = self.llama.lock().await;
            guard
                .server
                .as_ref()
                .filter(|server| server.model_path == model_path)
                .map(|server| server.parallel_slots)
        };
        let slots = slot_use.slots(profile, loaded);
        let can_grow = crate::model_settings::llama_parallel_slots(profile) > 1;
        let single = crate::model_settings::with_parallel_slots(profile, 1);
        let pinned = crate::model_settings::with_parallel_slots(profile, slots);
        let profile = Some(&pinned);
        let harmony = self.is_harmony(model_id, model_path);
        let loras = self.llama_loras(profile);
        let wanted_key = self.llama_launch_key(&settings, profile, model_id, model_path);
        // Hold the llama mutex across binary resolution + the start decision so
        // a concurrent `activate_binary` cannot swap `guard.binary` or stop
        // `guard.server` between the two locked regions. Binary download is the
        // only phase that releases the lock (a download would otherwise
        // serialize every chat request); after it returns we re-acquire and use
        // whatever binary is now pinned rather than the stale local copy.
        let (binary, old_server, start_gen) = {
            let mut guard = self.llama.lock().await;
            let binary = match guard.binary.as_ref().filter(|path| path.is_file()) {
                Some(path) => path.clone(),
                None => {
                    drop(guard);
                    self.ensure_llama_binary().await?;
                    guard = self.llama.lock().await;
                    guard
                        .binary
                        .clone()
                        .filter(|path| path.is_file())
                        .ok_or_else(|| anyhow::anyhow!("llama-server binary is not available"))?
                }
            };

            if let Some(server) = guard.server.as_mut()
                && server.model_path == model_path
                && server.projector_path == crate::llama::projector_for_profile(profile, model_path)
                && server.accepts_cache_scope(cache_root)
                && server.launch_key == wanted_key
                && server.is_running()
            {
                guard.last_model_id = model_id.map(str::to_owned);
                guard.last_profile = profile.cloned();
                return Ok(());
            }
            let old_server = guard.server.take();
            (binary, old_server, guard.generation)
        };

        // The state is conversation content on disk, however briefly.
        let handoff_dir = settings
            .persist_prompt_cache
            .then(|| llama::handoff_dir(&self.data_dir));
        if let Some(dir) = &handoff_dir {
            llama::clear_handoff(dir);
        }
        let mut carried = false;
        if let Some(mut server) = old_server {
            if let Some(dir) = &handoff_dir
                && server.handoff_enabled
                && server.parallel_slots == 1
                && slots > 1
                && server.binary == binary
                && server.model_path == model_path
                && server.projector_path == llama::projector_for_profile(profile, model_path)
                && server.accepts_cache_scope(cache_root)
                && server.launch_key
                    == self.llama_launch_key(&settings, Some(&single), model_id, model_path)
                && server.is_running()
            {
                carried = server.save_handoff(&self.http, dir).await;
            }
            let _ = server.stop().await;
        }

        let handoff = handoff_dir
            .as_deref()
            .filter(|_| carried || (slots == 1 && can_grow))
            .map(|dir| llama::Handoff {
                dir,
                receive: carried,
            });
        let mut started = LlamaServer::start_scoped(
            &binary,
            model_path,
            &settings,
            harmony,
            profile,
            loras.clone(),
            cache_root,
            handoff,
        )
        .await;
        if carried {
            match &started {
                Ok(server) if server.handoff_enabled => server.restore_handoff(&self.http).await,
                Ok(_) => {}
                Err(error) => {
                    // Losing the conversation's cache beats losing the model.
                    tracing::warn!(%error, "reload with a carried conversation failed; loading without it");
                    started = LlamaServer::start_scoped(
                        &binary, model_path, &settings, harmony, profile, loras, cache_root, None,
                    )
                    .await;
                }
            }
            if let Some(dir) = &handoff_dir {
                llama::clear_handoff(dir);
            }
        }
        let mut server = started?;
        let mut guard = self.llama.lock().await;
        if guard.generation != start_gen {
            drop(guard);
            let _ = server.stop().await;
            anyhow::bail!("model load was interrupted by an unload or configuration change");
        }
        guard.server = Some(server);
        guard.binary = Some(binary);
        guard.last_model_id = model_id.map(str::to_owned);
        guard.last_profile = profile.cloned();
        Ok(())
    }

    async fn ensure_mlx_server_for_model(
        &self,
        model_id: &str,
        kind: MlxKind,
        profile: Option<&crate::model_settings::TextProfile>,
    ) -> anyhow::Result<()> {
        let _op_guard = self.mlx_op.lock().await;
        let settings = self.settings.lock().await.clone();
        // mlx-lm loads one adapter directory, so the first LoRA it can read is
        // the one served and the rest are left to the interface to explain.
        let adapter = profile.and_then(|profile| {
            crate::model_settings::resolve_loras(&self.data_dir, &profile.loras, kind.engine_id())
                .into_iter()
                .next()
                .map(|lora| lora.path)
        });
        let python = {
            let guard = self.mlx.lock().await;
            let selected = match kind {
                MlxKind::Lm => guard.lm_python.clone(),
                MlxKind::Vlm => guard.vlm_python.clone(),
            };
            if let Some(path) = selected.filter(|path| path.is_file()) {
                path
            } else {
                drop(guard);
                anyhow::bail!(
                    "no active {} runtime; build and activate one in Runtimes first",
                    kind.engine_id()
                );
            }
        };
        let extra = self.extra_library_paths().await;
        let model_ref = models_store::mlx_server_model_ref(&self.data_dir, model_id, &extra)?;
        crate::placement::ensure_mlx_model_fits(
            std::path::Path::new(&model_ref),
            crate::hardware::detect().memory_bytes,
        )?;

        let wanted_key = mlx::launch_key(kind, &settings, profile, adapter.as_deref());
        let (old_server, start_gen) = {
            let mut guard = self.mlx.lock().await;
            if let Some(server) = guard.server.as_mut()
                && server.kind == kind
                && server.model_ref == model_ref
                && server.python == python
                && server.launch_key == wanted_key
                && server.is_running()
            {
                return Ok(());
            }
            (guard.server.take(), guard.generation)
        };
        if let Some(mut server) = old_server {
            let _ = server.stop().await;
        }

        let mut server = MlxServer::start_with_profile(
            &python,
            kind,
            &model_ref,
            &settings,
            profile,
            adapter.as_deref(),
        )
        .await?;
        let mut guard = self.mlx.lock().await;
        if guard.generation != start_gen {
            drop(guard);
            let _ = server.stop().await;
            anyhow::bail!("MLX model load was interrupted by an unload or configuration change");
        }
        guard.server = Some(server);
        guard.last_model_id = Some(model_id.to_owned());
        match kind {
            MlxKind::Lm => guard.lm_python = Some(python),
            MlxKind::Vlm => guard.vlm_python = Some(python),
        }
        Ok(())
    }

    async fn ensure_vllm_server_for_model(
        &self,
        model_ref: &str,
        profile: Option<&crate::model_settings::TextProfile>,
    ) -> anyhow::Result<()> {
        let _op_guard = self.vllm_op.lock().await;
        let settings = self.settings.lock().await.clone();
        let python = self
            .vllm
            .lock()
            .await
            .python
            .clone()
            .filter(|path| path.is_file())
            .ok_or_else(|| {
                anyhow::anyhow!("no active vLLM runtime; build and activate one in Runtimes first")
            })?;
        let wanted_key = vllm::launch_key(&settings, model_ref, profile);
        let (old_server, start_gen) = {
            let mut state = self.vllm.lock().await;
            if state.server.as_mut().is_some_and(|server| {
                server.model_ref == model_ref
                    && server.python == python
                    && server.launch_key == wanted_key
                    && server.is_running()
            }) {
                return Ok(());
            }
            (state.server.take(), state.generation)
        };
        if let Some(mut server) = old_server {
            let _ = server.stop().await;
        }
        let hf_token = crate::hf_auth::load_token(&self.data_dir);
        let mut server =
            vllm::Server::start(&python, model_ref, &settings, profile, hf_token.as_deref())
                .await?;
        let mut state = self.vllm.lock().await;
        if state.generation != start_gen {
            drop(state);
            let _ = server.stop().await;
            anyhow::bail!("vLLM model load was interrupted by an unload or configuration change");
        }
        state.server = Some(server);
        state.last_model_id = Some(format!("vllm:{model_ref}"));
        state.python = Some(python);
        Ok(())
    }

    /// Serialize registry changes with model startup. A resident engine can be
    /// unloaded using the normal chat unload operation before switching versions.
    pub async fn while_extension_idle<T>(
        &self,
        id: &str,
        change: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        crate::extensions::validate_id(id)?;
        let mut slot = self.extension.lock().await;
        let prefix = format!("ext:{id}/");
        anyhow::ensure!(
            !slot
                .as_mut()
                .is_some_and(|s| s.model_id.starts_with(&prefix) && s.running()),
            "unload this engine before changing it"
        );
        change.await
    }

    pub async fn embeddings(
        &self,
        req: &crate::extensions::embeddings::Request,
    ) -> anyhow::Result<serde_json::Value> {
        req.batch_size()?;
        let (package, _) = crate::extensions::resolve(&self.data_dir, &req.model)?;
        anyhow::ensure!(
            package
                .request
                .manifest
                .kinds
                .iter()
                .any(|k| k == "embeddings"),
            "the selected recipe does not serve embeddings"
        );
        let backend = ActiveBackend::Extension(req.model.clone());
        if !self.settings.lock().await.jit_loading
            && !self.model_is_resident(&backend, &req.model, &[]).await
        {
            anyhow::bail!("JIT loading is disabled and the embedding model is not resident");
        }
        let profiles = crate::model_settings::load(&self.data_dir);
        self.ensure_extension(&req.model, profiles.text(&req.model))
            .await?;
        let endpoint = self.backend_endpoint(&backend).await?;
        crate::extensions::embeddings::generate(
            &endpoint.http,
            &endpoint.base_url,
            &endpoint.model_alias,
            req,
        )
        .await
    }

    async fn ensure_extension(
        &self,
        model_id: &str,
        profile: Option<&crate::model_settings::TextProfile>,
    ) -> anyhow::Result<()> {
        let settings = self.settings.lock().await.clone();
        let mut slot = self.extension.lock().await;
        let (package, model) = crate::extensions::resolve(&self.data_dir, model_id)?;
        let values =
            crate::extensions::settings::load(&self.data_dir, &package.request.manifest.id)?;
        let key = crate::extensions::Server::launch_key(&settings, profile, &values)?;
        if slot
            .as_mut()
            .is_some_and(|s| s.model_id == model_id && s.launch_key == key && s.running())
        {
            return Ok(());
        }
        if let Some(mut old) = slot.take() {
            old.stop().await;
        }
        *slot = Some(
            crate::extensions::Server::start(&self.data_dir, &package, &model, &settings, profile)
                .await?,
        );
        Ok(())
    }

    fn resolve_model(
        &self,
        model: &str,
        extra_library_paths: &[PathBuf],
    ) -> anyhow::Result<(ActiveBackend, String)> {
        self.find_model(model, extra_library_paths)
            .map_err(|error| ModelNotFound(error.to_string()).into())
    }

    fn find_model(
        &self,
        model: &str,
        extra_library_paths: &[PathBuf],
    ) -> anyhow::Result<(ActiveBackend, String)> {
        if model.starts_with("ext:") {
            let (package, _) = crate::extensions::resolve(&self.data_dir, model)?;
            anyhow::ensure!(
                package.request.manifest.kinds.iter().any(|k| k == "chat"),
                "the selected recipe does not serve chat"
            );
            return Ok((ActiveBackend::Extension(model.to_owned()), model.to_owned()));
        }
        if model.is_empty() {
            anyhow::bail!("a model id is required; download a model and select it first");
        }
        if runtimes::engine_for_model_id(model) == Some(runtimes::ENGINE) {
            let model_path =
                models_store::path_for_model_id(&self.data_dir, model, extra_library_paths)?;
            anyhow::ensure!(model_path.is_file(), "model file not found for {model}");
            return Ok((
                ActiveBackend::Llama {
                    path: model_path.display().to_string(),
                    cache_root: None,
                },
                model.to_owned(),
            ));
        }
        if let Some((connection_id, remote_model)) = remote::parse_model_id(model) {
            let connection = remote::find(&self.data_dir, &connection_id).ok_or_else(|| {
                anyhow::anyhow!(
                    "no remote connection `{connection_id}` — it may have been removed since this conversation last used it"
                )
            })?;
            anyhow::ensure!(
                connection.enabled,
                "the remote connection `{connection_id}` is switched off"
            );
            return Ok((
                ActiveBackend::Remote {
                    base_url: connection.base_url,
                    api_key: connection.api_key,
                    certificate_sha256: connection.certificate_sha256,
                    model: remote_model,
                    llama_cpp_compatible: connection.llama_cpp_compatible,
                },
                model.to_owned(),
            ));
        }
        if MlxKind::from_model_id(model).is_some() {
            if model.starts_with("mlx-ext:") || model.starts_with("mlx-vlm-ext:") {
                let model_path =
                    models_store::path_for_model_id(&self.data_dir, model, extra_library_paths)?;
                anyhow::ensure!(
                    model_path.is_dir(),
                    "MLX model directory not found for {model}"
                );
            } else {
                models_store::mlx_repo_id(model)?;
            }
            return Ok((ActiveBackend::Mlx, model.to_owned()));
        }
        if let Ok(model_ref) = vllm::model_ref(model) {
            let _ = model_ref;
            return Ok((ActiveBackend::Vllm, model.to_owned()));
        }
        anyhow::bail!(
            "unknown model `{model}`; select a GGUF, MLX, configured vLLM, or remote model"
        );
    }

    async fn prepare_generation(
        &self,
        request: &ChatCompletionRequest,
        load_tx: LoadNotifier,
        explicitly_loading: bool,
    ) -> anyhow::Result<Prepared> {
        async fn emit(load_tx: &LoadNotifier, phase: &str, message: &str) {
            if let Some(tx) = load_tx {
                let _ = tx
                    .send(Ok(StreamEvent::Load {
                        phase: phase.to_owned(),
                        message: message.to_owned(),
                    }))
                    .await;
            }
        }

        emit(&load_tx, "resolve", "Locating model files…").await;
        let extra = self.extra_library_paths().await;
        let (mut backend, model_id) = self.resolve_model(&request.model, &extra)?;
        if let ActiveBackend::Llama { cache_root, .. } = &mut backend
            && let Some(user) = request.prompt_cache_user.as_deref()
            && self.settings.lock().await.persist_prompt_cache
        {
            *cache_root = Some(llama::prompt_cache_root(&self.data_dir, user));
        }
        let profile = crate::model_settings::load(&self.data_dir)
            .text(&model_id)
            .cloned();
        // Chat and agent turns share the server's launch-time KV reservation.
        let effective_profile = profile.clone();
        // Computer-use agents hold long screenshot trajectories, so they
        // default to the large context the recommendation tier chose for this
        // machine (Fara1.5 trains for 262k) unless a per-model setting says
        // otherwise. This stays data-driven and never overrides an explicit
        // context_size.
        let effective_profile = if crate::models_store::looks_like_computer_use_model(&model_id)
            && effective_profile
                .as_ref()
                .is_none_or(|profile| profile.context_size.is_none())
        {
            let memory = crate::hardware::recommendation_memory_bytes(&crate::hardware::detect())
                .unwrap_or(u64::MAX);
            let mut profile = effective_profile.unwrap_or_default();
            profile.context_size = Some(crate::recommendations::computer_use_context_for_memory(
                &self.data_dir,
                memory,
            ));
            Some(profile)
        } else {
            effective_profile
        };
        let jit_loading = self.settings.lock().await.jit_loading;
        if !explicitly_loading
            && !jit_loading
            && !self.model_is_resident(&backend, &model_id, &extra).await
        {
            anyhow::bail!(
                "JIT model loading is disabled and `{model_id}` is not resident; load it in Brazier before sending API requests"
            );
        }
        match &backend {
            ActiveBackend::Extension(id) => {
                emit(&load_tx, "server", "Starting extension engine…").await;
                self.ensure_extension(id, effective_profile.as_ref())
                    .await?;
            }
            // Nothing to start: the server is someone else's, already running or
            // not, and the request will say which.
            ActiveBackend::Remote { base_url, .. } => {
                emit(&load_tx, "server", &format!("Using {base_url}…")).await;
            }
            ActiveBackend::Llama {
                path: model_path,
                cache_root,
            } => {
                emit(&load_tx, "server", "Starting llama.cpp server…").await;
                emit(&load_tx, "load", "Loading GGUF weights into memory…").await;
                if let Err(error) = self
                    .ensure_server_for_model_with_profile(
                        std::path::Path::new(model_path),
                        effective_profile.as_ref(),
                        Some(&model_id),
                        cache_root.as_deref(),
                        SlotUse::from_mode(request.brazier_mode.as_deref()),
                    )
                    .await
                {
                    return Err(fork_hints::load_error_with_hints(
                        &self.http,
                        &self.data_dir,
                        &model_id,
                        error,
                    )
                    .await
                    .into());
                }
            }
            ActiveBackend::Mlx => {
                emit(&load_tx, "server", "Starting MLX server…").await;
                emit(&load_tx, "load", "Loading MLX model weights…").await;
                let (kind, mismatch) =
                    models_store::resolve_mlx_launch_kind(&self.data_dir, &model_id, &extra)?;
                if let Some(notice) = mismatch {
                    tracing::warn!("{notice}");
                }
                if let Err(error) = self
                    .ensure_mlx_server_for_model(&model_id, kind, effective_profile.as_ref())
                    .await
                {
                    return Err(fork_hints::load_error_with_hints(
                        &self.http,
                        &self.data_dir,
                        &model_id,
                        error,
                    )
                    .await
                    .into());
                }
            }
            ActiveBackend::Vllm => {
                emit(&load_tx, "server", "Starting vLLM server…").await;
                emit(&load_tx, "load", "Loading vLLM model weights…").await;
                self.ensure_vllm_server_for_model(
                    model_id.strip_prefix("vllm:").unwrap_or(&model_id),
                    effective_profile.as_ref(),
                )
                .await?;
            }
        }
        emit(&load_tx, "ready", "Model ready — preparing media…").await;
        let settings = self.settings.lock().await.clone();
        let mut request = request.clone();
        let model_caps = self.model_capabilities(&model_id).await;
        let whisper_binary = self.whisper.lock().await.binary.clone().or_else(|| {
            whisper::resolve_binary(&self.data_dir, settings.whisper_binary.as_deref())
        });
        let whisper_model =
            whisper::resolve_model_path(&self.data_dir, settings.whisper_model.as_deref());
        let features = media::detect_pipeline_features(
            &self.data_dir,
            settings.whisper_binary.as_deref(),
            settings.whisper_model.as_deref(),
        );
        let media_ctx = MediaContext {
            model_id: &model_id,
            data_dir: &self.data_dir,
            model_caps: &model_caps,
            features,
            whisper_binary,
            whisper_model,
            whisper_model_pref: settings.whisper_model.as_deref(),
            whisper_profile: self.transcription_profile(&settings),
        };
        let progress = if load_tx.is_some() {
            let tx = load_tx.clone();
            Some(Box::new(move |phase: String, message: String| {
                if let Some(tx) = &tx {
                    let _ = tx.try_send(Ok(StreamEvent::Load { phase, message }));
                }
            }) as media::ProgressFn)
        } else {
            None
        };
        // Collect blob references before hydration rewrites them into notices /
        // inline media. Tools like `doc_read` and `latest` image init need the
        // original ids even though the model only sees the rewritten parts.
        let images = tool_registry::conversation_images(&request);
        let documents = tool_registry::conversation_documents(&request);
        let known_blobs = tool_registry::conversation_blob_ids(&request);
        media::prepare_messages(&media_ctx, &mut request.messages, progress).await?;
        emit(&load_tx, "ready", "Model ready — generating…").await;
        let harmony = crate::harmony::is_harmony_model(&model_id);
        if self.database.get().is_none() {
            request.brazier_memory = None;
        }
        if let Some(merged) = tool_registry::merge_definitions(&self.data_dir, &request, harmony) {
            request.tools = Some(merged);
        }
        // The server may have been replaced by a smaller one since the lease.
        if matches!(backend, ActiveBackend::Llama { .. })
            && let Some(slot) = request.llama_slot
            && let Some(server) = self.llama.lock().await.server.as_ref()
        {
            request.llama_slot = Some(slot.min(server.parallel_slots.saturating_sub(1)));
        }
        Ok(Prepared {
            backend,
            settings,
            profile,
            request,
            images,
            documents,
            known_blobs,
        })
    }

    /// A disabled JIT policy must not quietly replace a different resident
    /// model. Remote connections are already independently managed.
    async fn model_is_resident(
        &self,
        backend: &ActiveBackend,
        model_id: &str,
        extra: &[PathBuf],
    ) -> bool {
        match backend {
            ActiveBackend::Extension(id) => self
                .extension
                .lock()
                .await
                .as_mut()
                .is_some_and(|s| s.model_id == *id && s.running()),
            ActiveBackend::Remote { .. } => true,
            ActiveBackend::Llama { path, .. } => self
                .llama
                .lock()
                .await
                .server
                .as_mut()
                .is_some_and(|server| {
                    server.model_path.display().to_string() == *path && server.is_running()
                }),
            ActiveBackend::Mlx => {
                let Some(kind) = MlxKind::from_model_id(model_id) else {
                    return false;
                };
                let Ok(reference) =
                    models_store::mlx_server_model_ref(&self.data_dir, model_id, extra)
                else {
                    return false;
                };
                self.mlx.lock().await.server.as_mut().is_some_and(|server| {
                    server.kind == kind && server.model_ref == reference && server.is_running()
                })
            }
            ActiveBackend::Vllm => self
                .vllm
                .lock()
                .await
                .server
                .as_mut()
                .is_some_and(|server| {
                    server.model_ref == model_id.strip_prefix("vllm:").unwrap_or(model_id)
                        && server.is_running()
                }),
        }
    }

    /// Decoding options for whichever ASR model transcription will use.
    ///
    /// Looked up by the preference when one is set, and otherwise by the id of
    /// the model that resolution actually lands on — a profile attached to the
    /// model Brazier picks automatically should still be the one applied.
    fn transcription_profile(
        &self,
        settings: &RuntimeSettings,
    ) -> Option<crate::model_settings::TranscriptionProfile> {
        let store = crate::model_settings::load(&self.data_dir);
        if let Some(preferred) = settings.whisper_model.as_deref()
            && let Some(profile) = store.transcription(preferred)
        {
            return Some(profile.clone());
        }
        let path = whisper::resolve_model_path(&self.data_dir, settings.whisper_model.as_deref())?;
        let id = whisper::model_id_for_path(&whisper::whisper_root(&self.data_dir), &path).ok()?;
        store.transcription(&id).cloned()
    }

    /// When the chat engine rejects native `input_audio`, rewrite to Whisper
    /// transcripts and return true so the caller can retry once.
    async fn fallback_native_audio_with_asr(
        &self,
        request: &mut ChatCompletionRequest,
        load_tx: LoadNotifier,
    ) -> anyhow::Result<bool> {
        let settings = self.settings.lock().await.clone();
        let model_caps = self.model_capabilities(&request.model).await;
        let whisper_binary = self.whisper.lock().await.binary.clone().or_else(|| {
            whisper::resolve_binary(&self.data_dir, settings.whisper_binary.as_deref())
        });
        let whisper_model =
            whisper::resolve_model_path(&self.data_dir, settings.whisper_model.as_deref());
        let features = media::detect_pipeline_features(
            &self.data_dir,
            settings.whisper_binary.as_deref(),
            settings.whisper_model.as_deref(),
        );
        let media_ctx = MediaContext {
            model_id: &request.model,
            data_dir: &self.data_dir,
            model_caps: &model_caps,
            features,
            whisper_binary,
            whisper_model,
            whisper_model_pref: settings.whisper_model.as_deref(),
            whisper_profile: self.transcription_profile(&settings),
        };
        let progress = if load_tx.is_some() {
            let tx = load_tx.clone();
            Some(Box::new(move |phase: String, message: String| {
                if let Some(tx) = &tx {
                    let _ = tx.try_send(Ok(StreamEvent::Load { phase, message }));
                }
            }) as media::ProgressFn)
        } else {
            None
        };
        let converted = media::fallback_native_audio_to_asr(
            &media_ctx,
            &mut request.messages,
            progress.as_ref(),
        )
        .await?;
        Ok(converted > 0)
    }

    /// Where to send the request, and what to authenticate with.
    async fn backend_endpoint(&self, backend: &ActiveBackend) -> anyhow::Result<Endpoint> {
        match backend {
            ActiveBackend::Extension(id) => {
                let state = self.extension.lock().await;
                let server = state
                    .as_ref()
                    .filter(|s| s.model_id == *id)
                    .ok_or_else(|| anyhow::anyhow!("extension model unloaded"))?;
                Ok(Endpoint {
                    base_url: server.base_url.clone(),
                    api_key: None,
                    model_alias: server.model_ref.clone(),
                    dialect: llama::SamplerDialect::OpenAi,
                    http: server.client.clone(),
                })
            }
            ActiveBackend::Llama { path, cache_root } => {
                let guard = self.llama.lock().await;
                let Some(server) = guard.server.as_ref() else {
                    anyhow::bail!("llama-server is not running");
                };
                anyhow::ensure!(
                    server.model_path == std::path::Path::new(path)
                        && server.accepts_cache_scope(cache_root.as_deref()),
                    "llama-server model or prompt cache owner changed during turn"
                );
                Ok(Endpoint {
                    base_url: server.base_url.clone(),
                    api_key: None,
                    model_alias: LOCAL_MODEL_ALIAS.to_owned(),
                    dialect: llama::SamplerDialect::LlamaCpp,
                    http: self.http.clone(),
                })
            }
            ActiveBackend::Mlx => {
                let guard = self.mlx.lock().await;
                let Some(server) = guard.server.as_ref() else {
                    anyhow::bail!("MLX server is not running");
                };
                Ok(Endpoint {
                    base_url: server.base_url.clone(),
                    api_key: None,
                    model_alias: server.model_ref.clone(),
                    dialect: llama::SamplerDialect::Mlx,
                    http: self.http.clone(),
                })
            }
            ActiveBackend::Vllm => {
                let state = self.vllm.lock().await;
                let server = state
                    .server
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("vLLM server is not running"))?;
                Ok(Endpoint {
                    base_url: server.base_url.clone(),
                    api_key: None,
                    model_alias: server.model_ref.clone(),
                    dialect: llama::SamplerDialect::OpenAi,
                    http: self.http.clone(),
                })
            }
            ActiveBackend::Remote {
                base_url,
                api_key,
                certificate_sha256,
                model,
                llama_cpp_compatible,
            } => Ok(Endpoint {
                base_url: base_url.clone(),
                api_key: api_key.clone(),
                model_alias: model.clone(),
                dialect: if *llama_cpp_compatible {
                    llama::SamplerDialect::LlamaCpp
                } else {
                    llama::SamplerDialect::OpenAi
                },
                http: match certificate_sha256 {
                    Some(pin) => remote::client(Some(pin))?,
                    None => self.remote_http.clone(),
                },
            }),
        }
    }

    async fn reap_dead_server(&self) {
        let mut guard = self.llama.lock().await;
        if let Some(server) = guard.server.as_mut()
            && !server.is_running()
        {
            guard.server = None;
        }
        drop(guard);
        let mut guard = self.mlx.lock().await;
        if let Some(server) = guard.server.as_mut()
            && !server.is_running()
        {
            guard.server = None;
        }
        drop(guard);
        let mut guard = self.vllm.lock().await;
        if let Some(server) = guard.server.as_mut()
            && !server.is_running()
        {
            guard.server = None;
        }
    }

    /// Stream content deltas from llama-server (true token streaming, not fake
    /// chunking). When bundled tools are enabled, tool calls are executed
    /// server-side and generation continues in additional rounds.
    /// Ensure the local backend is still alive before a follow-up tool round
    /// and return a fresh endpoint (reloading if the server exited or was
    /// evicted during a slow tool call while JIT loading is enabled).
    async fn ensure_round_endpoint(
        &self,
        backend: &ActiveBackend,
        model_id: &str,
        profile: Option<&crate::model_settings::TextProfile>,
        slot_use: SlotUse,
        load_tx: &LoadNotifier,
    ) -> anyhow::Result<Endpoint> {
        let alive =
            match backend {
                ActiveBackend::Extension(id) => self
                    .extension
                    .lock()
                    .await
                    .as_mut()
                    .is_some_and(|s| s.model_id == *id && s.running()),
                ActiveBackend::Remote { .. } => true,
                ActiveBackend::Llama { cache_root, .. } => {
                    self.llama.lock().await.server.as_mut().is_some_and(|s| {
                        s.accepts_cache_scope(cache_root.as_deref()) && s.is_running()
                    })
                }
                ActiveBackend::Mlx => self
                    .mlx
                    .lock()
                    .await
                    .server
                    .as_mut()
                    .is_some_and(MlxServer::is_running),
                ActiveBackend::Vllm => self
                    .vllm
                    .lock()
                    .await
                    .server
                    .as_mut()
                    .is_some_and(vllm::Server::is_running),
            };
        if !alive {
            let jit_loading = self.settings.lock().await.jit_loading;
            if !jit_loading {
                anyhow::bail!(
                    "model `{model_id}` was unloaded mid-turn and JIT loading is disabled"
                );
            }
            if let Some(tx) = load_tx {
                let _ = tx
                    .send(Ok(StreamEvent::Load {
                        phase: "load".to_owned(),
                        message: "Reloading model to continue turn…".to_owned(),
                    }))
                    .await;
            }
            match backend {
                ActiveBackend::Llama {
                    path: model_path,
                    cache_root,
                } => {
                    self.ensure_server_for_model_with_profile(
                        std::path::Path::new(model_path),
                        profile,
                        Some(model_id),
                        cache_root.as_deref(),
                        slot_use,
                    )
                    .await?;
                }
                ActiveBackend::Mlx => {
                    let extra = self.extra_library_paths().await;
                    let (kind, _) =
                        models_store::resolve_mlx_launch_kind(&self.data_dir, model_id, &extra)?;
                    self.ensure_mlx_server_for_model(model_id, kind, profile)
                        .await?;
                }
                ActiveBackend::Vllm => {
                    self.ensure_vllm_server_for_model(
                        model_id.strip_prefix("vllm:").unwrap_or(model_id),
                        profile,
                    )
                    .await?;
                }
                ActiveBackend::Extension(id) => self.ensure_extension(id, profile).await?,
                ActiveBackend::Remote { .. } => {}
            }
        }
        self.backend_endpoint(backend).await
    }

    pub async fn generate_stream(
        self: &Arc<Self>,
        request: &ChatCompletionRequest,
    ) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<StreamEvent>>> {
        self.generate_stream_with_agent_broker(request, false).await
    }

    pub async fn generate_agent_stream(
        self: &Arc<Self>,
        request: &ChatCompletionRequest,
    ) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<StreamEvent>>> {
        self.generate_stream_with_agent_broker(request, true).await
    }

    async fn lease_slot(&self, request: &mut ChatCompletionRequest) -> Option<SlotLease<'_>> {
        let count = if MlxKind::from_model_id(&request.model).is_some() {
            1
        } else if runtimes::engine_for_model_id(&request.model) == Some(runtimes::ENGINE) {
            let loaded = {
                let mut guard = self.llama.lock().await;
                let same = guard.last_model_id.as_deref() == Some(request.model.as_str());
                guard
                    .server
                    .as_mut()
                    .filter(|_| same)
                    .and_then(|server| server.is_running().then_some(server.parallel_slots))
            };
            SlotUse::from_mode(request.brazier_mode.as_deref()).slots(
                crate::model_settings::load(&self.data_dir).text(&request.model),
                loaded,
            )
        } else {
            return None;
        };
        let preferred = if request.skip_profile_system_prompt {
            request.llama_slot
        } else {
            Some(request.llama_slot.unwrap_or(0))
        };
        let lease = self
            .llama_streams
            .acquire(&request.model, count, preferred)
            .await;
        request.llama_slot = Some(lease.2);
        Some(lease)
    }

    async fn generate_stream_with_agent_broker(
        self: &Arc<Self>,
        request: &ChatCompletionRequest,
        agent_broker_owns_tools: bool,
    ) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<StreamEvent>>> {
        let runtime = Arc::clone(self);
        let mut request = request.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            let _lease = tokio::select! {
                biased;
                _ = tx.closed() => return,
                lease = runtime.lease_slot(&mut request) => lease,
            };
            let prepared = tokio::select! {
                biased;
                _ = tx.closed() => return,
                result = runtime.prepare_with_recovery(&request, Some(tx.clone()), false) => result,
            };
            let Prepared {
                backend,
                settings,
                profile,
                request,
                images,
                documents,
                known_blobs,
            } = match prepared {
                Ok(value) => value,
                Err(error) => {
                    let _ = tx.send(Err(error)).await;
                    return;
                }
            };
            let endpoint = match runtime.backend_endpoint(&backend).await {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    let _ = tx.send(Err(error)).await;
                    return;
                }
            };
            let local_generation = !matches!(backend, ActiveBackend::Remote { .. });
            let tools_active = tool_registry::tools_enabled(
                &runtime.data_dir,
                &request,
                crate::harmony::is_harmony_model(&request.model),
            );
            tokio::select! {
                biased;
                _ = tx.closed() => {}
                result = stream_tool_rounds(
                    &runtime,
                    &backend,
                    endpoint,
                    request,
                    settings,
                    profile,
                    tools_active,
                    local_generation,
                    agent_broker_owns_tools,
                    images,
                    documents,
                    known_blobs,
                    &tx,
                ) => {
                    if let Err(error) = result {
                        let _ = tx.send(Err(error)).await;
                    }
                }
            }
        });
        Ok(rx)
    }

    /// Load a model and its runtime without generating tokens (warmup on select).
    pub async fn prepare_model_stream(
        self: &Arc<Self>,
        model_id: &str,
        agent_mode: bool,
    ) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<StreamEvent>>> {
        self.prepare_model_stream_for_user(model_id, agent_mode, None)
            .await
    }

    pub async fn prepare_model_stream_for_user(
        self: &Arc<Self>,
        model_id: &str,
        agent_mode: bool,
        prompt_cache_user: Option<String>,
    ) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<StreamEvent>>> {
        let runtime = Arc::clone(self);
        let request = ChatCompletionRequest {
            model: model_id.to_owned(),
            messages: vec![OpenAiMessage {
                role: "user".to_owned(),
                content: serde_json::json!(""),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            stream: false,
            tools: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            seed: None,
            enable_reasoning: None,
            reasoning_budget_tokens: None,
            reasoning_effort: None,
            tool_choice: None,
            builtin_tools: None,
            builtin_tool_names: None,
            llama_slot: None,
            brazier_mode: Some(if agent_mode { "agent" } else { "chat" }.to_owned()),
            brazier_memory: None,
            skip_profile_system_prompt: false,
            stream_options: None,
            prompt_cache_user,
        };
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            // Dropping the receiver stops the load, as it does for a reply.
            let result = tokio::select! {
                biased;
                () = tx.closed() => return,
                result = runtime.prepare_with_recovery(&request, Some(tx.clone()), true) => result,
            };
            if let Err(error) = result {
                let _ = tx.send(Err(error)).await;
            }
        });
        Ok(rx)
    }

    /// Whether preparing this model would stop or replace the engine now
    /// serving. Answers `true` when unsure, and never waits for a load.
    pub async fn prepare_would_reload(&self, model_id: &str, agent_mode: bool) -> bool {
        let extra = self.extra_library_paths().await;
        let (path, model_id) = match self.resolve_model(model_id, &extra) {
            Ok((ActiveBackend::Remote { .. }, _)) => return false,
            Ok((ActiveBackend::Llama { path, .. }, id)) => (PathBuf::from(path), id),
            _ => return true,
        };
        let profile = crate::model_settings::load(&self.data_dir)
            .text(&model_id)
            .cloned();
        let settings = self.settings.lock().await.clone();
        let Ok(mut guard) = self.llama.try_lock() else {
            return true;
        };
        let slot_use = SlotUse::from_mode(Some(if agent_mode { "agent" } else { "chat" }));
        let loaded = guard.server.as_ref().map(|server| server.parallel_slots);
        let pinned = crate::model_settings::with_parallel_slots(
            profile.as_ref(),
            slot_use.slots(profile.as_ref(), loaded),
        );
        let wanted = self.llama_launch_key(&settings, Some(&pinned), Some(&model_id), &path);
        !guard.server.as_mut().is_some_and(|server| {
            server.model_path == path && server.launch_key == wanted && server.is_running()
        })
    }

    fn llama_launch_key(
        &self,
        settings: &crate::runtime_settings::RuntimeSettings,
        profile: Option<&crate::model_settings::TextProfile>,
        model_id: Option<&str>,
        model_path: &std::path::Path,
    ) -> String {
        llama::launch_key(
            settings,
            profile,
            self.llama_loras(profile),
            self.is_harmony(model_id, model_path),
            Some(model_path),
        )
    }

    fn llama_loras(
        &self,
        profile: Option<&crate::model_settings::TextProfile>,
    ) -> Vec<(PathBuf, f32)> {
        profile
            .map(|profile| {
                crate::model_settings::resolve_loras(
                    &self.data_dir,
                    &profile.loras,
                    runtimes::ENGINE,
                )
                .into_iter()
                .map(|lora| (lora.path, lora.scale))
                .collect()
            })
            .unwrap_or_default()
    }

    fn is_harmony(&self, model_id: Option<&str>, model_path: &std::path::Path) -> bool {
        model_id
            .map(crate::harmony::is_harmony_model)
            .unwrap_or_else(|| {
                crate::harmony::is_harmony_model(&model_path.to_string_lossy())
                    || models_store::model_id_for_path(
                        &models_store::gguf_root(&self.data_dir),
                        model_path,
                    )
                    .is_ok_and(|id| crate::harmony::is_harmony_model(&id))
            })
    }

    /// Stop the resident local chat model without shutting down the daemon or
    /// any media/voice runtimes.
    /// Returns the currently resident local chat model ID and estimated weight
    /// footprint in bytes, if a local chat engine process is running.
    pub async fn loaded_chat_model(&self) -> Option<(String, Option<u64>)> {
        self.find_loaded_chat_model(None).await
    }

    pub async fn find_loaded_chat_model(
        &self,
        model_id: Option<&str>,
    ) -> Option<(String, Option<u64>)> {
        {
            let mut guard = self.llama.lock().await;
            if guard.server.as_mut().is_some_and(LlamaServer::is_running)
                && let Some(server) = guard.server.as_ref()
            {
                let bytes = file_size(&server.model_path);
                let id = guard
                    .last_model_id
                    .clone()
                    .unwrap_or_else(|| server.model_path.to_string_lossy().into_owned());
                if model_id.is_none_or(|model_id| model_id == id) {
                    return Some((id, (bytes > 0).then_some(bytes)));
                }
            }
        }
        {
            let mut guard = self.mlx.lock().await;
            if guard.server.as_mut().is_some_and(MlxServer::is_running)
                && let Some(server) = guard.server.as_ref()
            {
                let path = std::path::Path::new(&server.model_ref);
                let bytes = if path.exists() {
                    crate::sdcpp::path_disk_bytes(path)
                } else {
                    0
                };
                let id = guard
                    .last_model_id
                    .clone()
                    .unwrap_or_else(|| server.model_ref.clone());
                if model_id.is_none_or(|model_id| model_id == id) {
                    return Some((id, (bytes > 0).then_some(bytes)));
                }
            }
        }
        {
            let mut guard = self.vllm.lock().await;
            if guard.server.as_mut().is_some_and(vllm::Server::is_running)
                && let Some(server) = guard.server.as_ref()
            {
                let id = guard
                    .last_model_id
                    .clone()
                    .unwrap_or_else(|| format!("vllm:{}", server.model_ref));
                if model_id.is_none_or(|model_id| model_id == id) {
                    return Some((id, None));
                }
            }
        }
        let mut extension = self.extension.lock().await;
        if let Some(server) = extension.as_mut()
            && model_id.is_none_or(|id| id == server.model_id)
            && server.running()
            && self.resolve_model(&server.model_id, &[]).is_ok()
        {
            return Some((server.model_id.clone(), None));
        }
        None
    }

    pub async fn unload_chat_model(&self) {
        if let Some(mut server) = self.extension.lock().await.take() {
            server.stop().await;
        }
        let llama_server = {
            let mut guard = self.llama.lock().await;
            guard.generation = guard.generation.wrapping_add(1);
            guard.server.take()
        };
        if let Some(mut server) = llama_server {
            let _ = server.stop().await;
        }
        let mlx_server = {
            let mut guard = self.mlx.lock().await;
            guard.generation = guard.generation.wrapping_add(1);
            guard.server.take()
        };
        if let Some(mut server) = mlx_server {
            let _ = server.stop().await;
        }
        let vllm_server = {
            let mut guard = self.vllm.lock().await;
            guard.generation = guard.generation.wrapping_add(1);
            guard.server.take()
        };
        if let Some(mut server) = vllm_server {
            let _ = server.stop().await;
        }
    }

    /// Give llama.cpp a bounded window to save KV state before watchdog cleanup.
    #[cfg(unix)]
    pub async fn flush_prompt_cache(&self) {
        let Ok(mut guard) = self.llama.try_lock() else {
            return;
        };
        if let Some(server) = guard.server.as_mut().filter(|s| s.disk_cache_enabled) {
            // `stop` already bounds the save with its own grace and then kills
            // the server. A shorter limit here cut the save off mid-write, and
            // the children are killed outright right after this returns.
            let limit = crate::llama::PROMPT_CACHE_SAVE_GRACE + std::time::Duration::from_secs(5);
            let _ = tokio::time::timeout(limit, server.stop()).await;
        }
    }

    /// Stop any child inference servers (called on daemon shutdown).
    pub async fn shutdown(&self) {
        self.unload_chat_model().await;
        let voice_server = {
            let mut voice = self.voice.lock().await;
            if let Some(active) = voice.sessions.active_session().await {
                let id = active.id.clone();
                let _ = voice.sessions.end_session(&id).await;
            }
            voice.server.take()
        };
        if let Some(mut server) = voice_server {
            let _ = server.stop().await;
        }
        self.streaming_asr.lock().await.worker = None;
    }
}

#[async_trait]
impl Engine for Runtime {
    fn id(&self) -> &'static str {
        "brazier"
    }

    async fn models(&self) -> anyhow::Result<Vec<ModelDescriptor>> {
        self.cached_models().await
    }

    async fn generate(&self, request: &ChatCompletionRequest) -> anyhow::Result<Generation> {
        let mut request = request.clone();
        let _lease = self.lease_slot(&mut request).await;
        let Prepared {
            backend,
            settings,
            profile,
            mut request,
            images,
            documents,
            known_blobs,
        } = self.prepare_generation(&request, None, false).await?;
        let mut endpoint = self.backend_endpoint(&backend).await?;
        let tools_active = tool_registry::tools_enabled(
            &self.data_dir,
            &request,
            crate::harmony::is_harmony_model(&request.model),
        );
        let mut invocations = Vec::new();
        let mut transcript = Vec::new();
        let model_caps = self.model_capabilities(&request.model).await;
        let mut ctx = ToolContext {
            data_dir: &self.data_dir,
            http: &self.http,
            images,
            documents,
            known_blobs,
            memory: self.memory_tools(&request),
        };
        let client_tools = tool_registry::client_tool_names(&request);
        let mut usage = llama::StreamUsage::default();
        let mut audio_fallback_attempted = false;
        let mut spent_rounds = 0;
        for round in 0.. {
            if round > 0 {
                endpoint = self
                    .ensure_round_endpoint(
                        &backend,
                        &request.model,
                        profile.as_ref(),
                        SlotUse::from_mode(request.brazier_mode.as_deref()),
                        &None,
                    )
                    .await?;
            }
            let last_round = is_last_round(settings.max_tool_rounds, spent_rounds, round);
            if last_round {
                announce_last_round(&mut request.messages);
            }
            let mut body = llama::translate_chat_request(
                &request,
                llama::ChatContext {
                    settings: &settings,
                    profile: profile.as_ref(),
                    dialect: endpoint.dialect,
                    model_alias: &endpoint.model_alias,
                    stream: false,
                    harmony: crate::harmony::is_harmony_model(&request.model),
                },
            );
            if last_round && let Some(object) = body.as_object_mut() {
                object.remove("tools");
            }
            let response = match llama::chat_once(
                &endpoint.http,
                &endpoint.base_url,
                endpoint.api_key.as_deref(),
                &body,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    if !audio_fallback_attempted
                        && media::messages_contain_input_audio(&request.messages)
                        && media::looks_like_audio_rejection(&error.to_string())
                    {
                        audio_fallback_attempted = true;
                        if self
                            .fallback_native_audio_with_asr(&mut request, None)
                            .await
                            .unwrap_or(false)
                        {
                            continue;
                        }
                    }
                    self.reap_dead_server().await;
                    return Err(error);
                }
            };
            let calls = llama::extract_tool_calls(&response);
            let finish_reason = response
                .pointer("/choices/0/finish_reason")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(round) = llama::response_usage(&response) {
                usage.prompt_tokens = round.prompt_tokens.or(usage.prompt_tokens);
                usage.cached_tokens = round.cached_tokens.or(usage.cached_tokens);
                usage.completion_tokens = match (usage.completion_tokens, round.completion_tokens) {
                    (Some(before), Some(now)) => Some(before + now),
                    (before, now) => now.or(before),
                };
            }
            let round_reasoning = llama::extract_reasoning(&response);
            let round_text = llama::extract_assistant_text(&response).unwrap_or_default();
            // The last round is asked without tools so it ends in an answer;
            // a call it writes anyway is not run.
            if !tools_active || calls.is_empty() || last_round {
                return Ok(Generation {
                    text: round_text,
                    reasoning: round_reasoning,
                    tool_invocations: invocations,
                    client_tool_calls: Vec::new(),
                    transcript,
                    finish_reason,
                    usage,
                });
            }
            let round_start = invocations.len();
            match append_tool_round(ToolRound {
                messages: &mut request.messages,
                round_text,
                round_reasoning,
                calls: &calls,
                client_tools: &client_tools,
                context: &mut ctx,
                model_caps: &model_caps,
                settings: &settings,
                invocations: &mut invocations,
                transcript: &mut transcript,
                events: None,
            })
            .await
            {
                AppendRoundOutcome::Continue => {
                    if round_spent(&invocations[round_start..]) {
                        spent_rounds += 1;
                    }
                }
                AppendRoundOutcome::Stop { client_tool_calls } => {
                    return Ok(Generation {
                        text: String::new(),
                        reasoning: None,
                        tool_invocations: invocations,
                        client_tool_calls,
                        transcript,
                        finish_reason,
                        usage,
                    });
                }
                AppendRoundOutcome::ChannelClosed => {
                    return Ok(Generation {
                        text: String::new(),
                        reasoning: None,
                        tool_invocations: invocations,
                        client_tool_calls: Vec::new(),
                        transcript,
                        finish_reason,
                        usage,
                    });
                }
            }
        }
        unreachable!("a turn ends from within its rounds")
    }
}

/// Execute one round of tool calls: append the assistant tool-call message and
/// one `tool` message per executed call. Streams invocations to `events` when
/// provided.
enum AppendRoundOutcome {
    Continue,
    Stop {
        client_tool_calls: Vec<llama::AccumulatedToolCall>,
    },
    ChannelClosed,
}

struct ToolRound<'a, 'ctx> {
    messages: &'a mut Vec<OpenAiMessage>,
    round_text: String,
    round_reasoning: Option<String>,
    calls: &'a [llama::AccumulatedToolCall],
    /// Tools the client declared and runs itself. When there are none, a call
    /// this daemon cannot run is answered with an error result.
    client_tools: &'a [String],
    context: &'a mut ToolContext<'ctx>,
    model_caps: &'a crate::types::ModelCapabilities,
    settings: &'a RuntimeSettings,
    invocations: &'a mut Vec<tools::ToolInvocation>,
    transcript: &'a mut Vec<OpenAiMessage>,
    events: Option<&'a tokio::sync::mpsc::Sender<anyhow::Result<StreamEvent>>>,
}

async fn append_tool_round(round: ToolRound<'_, '_>) -> AppendRoundOutcome {
    let ToolRound {
        messages,
        round_text,
        round_reasoning,
        calls,
        client_tools,
        context: ctx,
        model_caps,
        settings,
        invocations,
        transcript,
        events,
    } = round;
    let assistant = OpenAiMessage {
        role: "assistant".to_owned(),
        content: serde_json::Value::String(round_text),
        tool_calls: Some(llama::tool_calls_to_json(calls)),
        tool_call_id: None,
        reasoning_content: round_reasoning.filter(|text| !text.is_empty()),
    };
    messages.push(assistant.clone());
    transcript.push(assistant.clone());
    if let Some(tx) = events
        && tx
            .send(Ok(StreamEvent::TranscriptMessage(assistant)))
            .await
            .is_err()
    {
        return AppendRoundOutcome::ChannelClosed;
    }
    let mut client_calls = Vec::new();
    for call in calls {
        let invocation = match tool_registry::route_call(ctx, client_tools, &call.name) {
            tool_registry::CallRoute::Host => {
                let run = tool_registry::execute(ctx, &call.id, &call.name, &call.arguments);
                match while_read(events, run).await {
                    Some(invocation) => invocation,
                    None => return AppendRoundOutcome::ChannelClosed,
                }
            }
            // The client runs no tools of its own, so handing it this call
            // would end the turn with a call nothing can answer.
            tool_registry::CallRoute::Unknown => {
                tool_registry::unknown_tool(&call.id, &call.name, &call.arguments, client_tools)
            }
            // A client that runs its own tools also resolves their aliases
            // and answers unknown names itself.
            tool_registry::CallRoute::Client => {
                client_calls.push(call.clone());
                continue;
            }
        };
        // A fetch_url that ingested a PDF produces document media. Register it
        // in the conversation's document list right away so a later round's
        // doc_read can resolve it: the persisted message that carries the blob
        // only reaches the transcript and the next request, never the
        // in-flight `request.messages`, so scanning messages here would miss it.
        register_invocation_documents(ctx, &invocation);
        let tool_message = OpenAiMessage {
            role: "tool".to_owned(),
            content: serde_json::Value::String(invocation.output.clone()),
            tool_calls: None,
            tool_call_id: Some(invocation.call_id.clone()),
            reasoning_content: None,
        };
        messages.push(tool_message.clone());
        transcript.push(tool_message.clone());
        invocations.push(invocation.clone());

        // Give a vision model the generated media in the same tool round so it
        // knows the result is complete and has already been shown. Persist a
        // blob-backed equivalent rather than putting base64 into the transcript.
        let generated_context =
            generated_media_context_messages(ctx.data_dir, model_caps, settings, &invocation).await;
        if let Some(context) = &generated_context {
            messages.push(context.live.clone());
            transcript.push(context.persisted.clone());
        }
        if let Some(tx) = events {
            if tx.send(Ok(StreamEvent::Tool(invocation))).await.is_err() {
                return AppendRoundOutcome::ChannelClosed;
            }
            if tx
                .send(Ok(StreamEvent::TranscriptMessage(tool_message)))
                .await
                .is_err()
            {
                return AppendRoundOutcome::ChannelClosed;
            }
            if let Some(context) = generated_context
                && tx
                    .send(Ok(StreamEvent::TranscriptMessage(context.persisted)))
                    .await
                    .is_err()
            {
                return AppendRoundOutcome::ChannelClosed;
            }
        }
    }
    if !client_calls.is_empty() {
        return AppendRoundOutcome::Stop {
            client_tool_calls: client_calls,
        };
    }
    AppendRoundOutcome::Continue
}

/// Runs a tool call for as long as the turn's stream is read. A stopped turn
/// drops the call, which ends a generation it started, instead of leaving it
/// to run for a result nobody takes.
async fn while_read<T>(
    events: Option<&tokio::sync::mpsc::Sender<anyhow::Result<StreamEvent>>>,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    let Some(tx) = events else {
        return Some(work.await);
    };
    tokio::select! {
        done = work => Some(done),
        () = tx.closed() => None,
    }
}

/// Add documents a tool invocation produced (a PDF `fetch_url` just ingested)
/// to the conversation's document list so `doc_read` can resolve them in later
/// rounds of the same generation.
fn register_invocation_documents(ctx: &mut ToolContext<'_>, invocation: &tools::ToolInvocation) {
    for media in &invocation.media {
        if !ctx.known_blobs.contains(&media.sha256) {
            ctx.known_blobs.push(media.sha256.clone());
        }
        let name = media.name.as_deref().unwrap_or("document");
        if crate::documents::is_supported_document(&media.mime_type, name)
            && !ctx
                .documents
                .iter()
                .any(|existing| existing.sha256 == media.sha256)
        {
            ctx.documents
                .push(crate::tool_registry::ConversationDocument {
                    sha256: media.sha256.clone(),
                    mime_type: media.mime_type.clone(),
                    name: name.to_owned(),
                });
        }
    }
}

/// Opens every host-written note that travels in a user-role message. The
/// desktop and mobile transcripts recognise it to keep these notes out of view.
const HOST_NOTE_PREFIX: &str = "[Automatic note from Brazier, not written by the user] ";

struct GeneratedMediaContext {
    live: OpenAiMessage,
    persisted: OpenAiMessage,
}

/// Build immediate user context carrying whatever a tool just produced as
/// media, when the model can see it. A tool result is already in the middle of
/// the conversation, so this must not be a `system` message: llama.cpp chat
/// templates require system instructions to lead the conversation.
///
/// The live message contains engine-ready image parts. The transcript keeps
/// blob references so the conversation remains small and can be hydrated again
/// when it is loaded later. Document page renders are always handed back when
/// the model asked for them; generation tools honour the show-to-model setting.
async fn generated_media_context_messages(
    data_dir: &std::path::Path,
    model_caps: &crate::types::ModelCapabilities,
    settings: &RuntimeSettings,
    invocation: &crate::tools::ToolInvocation,
) -> Option<GeneratedMediaContext> {
    if invocation.media.is_empty() || invocation.is_error {
        return None;
    }
    let vision = model_caps
        .input_modalities
        .iter()
        .any(|modality| modality == "image");
    let from_document = invocation.name == "doc_read"
        || invocation.name == "fetch_url"
        || invocation
            .media
            .iter()
            .any(|media| media.mime_type == "application/pdf");
    if !vision && !from_document {
        return None;
    }
    // What actually happened, so the notice says the right thing: doc_read and
    // fetch_url-with-render_pages produced page images (generated-image media
    // is not a document render); a plain fetch_url only attached a stored PDF.
    let rendered_pages = from_document
        && invocation
            .media
            .iter()
            .any(|media| media.mime_type.starts_with("image/"));
    let attached_pdf = invocation
        .media
        .iter()
        .any(|media| media.mime_type == "application/pdf");
    // A fetch_url that only stored a PDF has nothing for the model to see: the
    // document id and page count are already in the tool result, and the file
    // belongs on the tool call pill, not as a user turn. Skip the generated
    // context so the transcript does not show a spurious user attachment.
    if invocation.name == "fetch_url" && attached_pdf && !rendered_pages {
        return None;
    }
    let mut persisted_parts = Vec::new();
    let mut live_parts = Vec::new();
    for media in &invocation.media {
        let allowed = if from_document {
            true
        } else if media.mime_type.starts_with("video/") {
            settings.show_generated_video_to_model
        } else {
            settings.show_generated_images_to_model
        };
        if !allowed {
            continue;
        }
        let name = media.name.as_deref().unwrap_or(if from_document {
            "document-page"
        } else if media.mime_type.starts_with("video/") {
            "generated-video"
        } else {
            "generated-image"
        });
        if media.mime_type == "application/pdf" {
            // Tell the model how long the document is alongside its id, so it
            // can pick a page range instead of guessing.
            let pages = match crate::blob_store::blob_path(data_dir, &media.sha256) {
                Ok(path) if path.is_file() => {
                    crate::documents::page_count(&path).await.unwrap_or(None)
                }
                _ => None,
            };
            // The notice carries the short document id and page count. It must
            // survive into the transcript, not only the immediate live message,
            // or neither the user nor the model on a later turn ever sees the
            // id — the blob alone renders as a bare attachment.
            let notice =
                crate::documents::attachment_notice(name, &media.mime_type, &media.sha256, pages);
            live_parts.push(notice.clone());
            persisted_parts.push(notice);
        }
        persisted_parts.push(serde_json::json!({
            "type": "brazier_blob",
            "brazier_blob": {
                "sha256": media.sha256.clone(),
                "mime_type": media.mime_type.clone(),
                "name": name
            }
        }));
        if media.mime_type != "application/pdf"
            && vision
            && let Ok(parts) =
                media::generated_media_parts(data_dir, &media.sha256, &media.mime_type).await
        {
            live_parts.extend(parts);
        }
    }
    if persisted_parts.is_empty() {
        return None;
    }
    let status_text = if rendered_pages {
        "The requested document pages were rendered as images and are included below. Read them, then call doc_read again with another range if you need more."
    } else if attached_pdf {
        "The requested PDF was fetched and stored. Its contents are not included here — use the doc_read tool with the document id below to read it, choosing a page range from the page count."
    } else {
        "The requested media was generated successfully and has already been displayed to the user. It is included here so you can see the completed result. Do not call a media-generation tool again unless the user explicitly asks for another version or requests a change. Briefly confirm completion."
    };
    // The message has the user role because only user messages can carry
    // images; the prefix tells the model the person did not write it.
    let status = serde_json::json!({
        "type": "text",
        "text": format!("{HOST_NOTE_PREFIX}{status_text}")
    });
    persisted_parts.insert(0, status.clone());
    live_parts.insert(0, status);
    Some(GeneratedMediaContext {
        live: OpenAiMessage {
            role: "user".to_owned(),
            content: serde_json::Value::Array(live_parts),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        },
        persisted: OpenAiMessage {
            role: "user".to_owned(),
            content: serde_json::Value::Array(persisted_parts),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        },
    })
}

/// Streaming generation loop with server-side tool execution.
#[allow(clippy::too_many_arguments)]
async fn stream_tool_rounds(
    runtime: &Runtime,
    backend: &ActiveBackend,
    mut endpoint: Endpoint,
    mut request: ChatCompletionRequest,
    settings: RuntimeSettings,
    profile: Option<crate::model_settings::TextProfile>,
    tools_active: bool,
    local_generation: bool,
    agent_broker_owns_tools: bool,
    images: Vec<tool_registry::ConversationImage>,
    documents: Vec<tool_registry::ConversationDocument>,
    known_blobs: Vec<String>,
    tx: &tokio::sync::mpsc::Sender<anyhow::Result<StreamEvent>>,
) -> anyhow::Result<()> {
    let model_caps = runtime.model_capabilities(&request.model).await;
    let mut ctx = ToolContext {
        data_dir: &runtime.data_dir,
        http: &runtime.http,
        images,
        documents,
        known_blobs,
        memory: runtime.memory_tools(&request),
    };
    let mut audio_fallback_attempted = false;
    let mut completion_tokens = 0u64;
    let mut first_token_at: Option<Instant> = None;
    // The fraction shown to the user must use the context the server actually
    // launched with, not merely the model's native maximum.
    let context_total = profile
        .as_ref()
        .and_then(|profile| profile.context_size)
        .or(local_generation.then_some(settings.context_size));
    let load_tx = Some(tx.clone());
    let client_tools = tool_registry::client_tool_names(&request);
    let mut spent_rounds = 0;
    for round in 0.. {
        if round > 0 {
            endpoint = runtime
                .ensure_round_endpoint(
                    backend,
                    &request.model,
                    profile.as_ref(),
                    SlotUse::from_mode(request.brazier_mode.as_deref()),
                    &load_tx,
                )
                .await?;
        }
        let last_round = is_last_round(settings.max_tool_rounds, spent_rounds, round);
        if last_round {
            announce_last_round(&mut request.messages);
        }
        let mut body = llama::translate_chat_request(
            &request,
            llama::ChatContext {
                settings: &settings,
                profile: profile.as_ref(),
                dialect: endpoint.dialect,
                model_alias: &endpoint.model_alias,
                stream: true,
                harmony: crate::harmony::is_harmony_model(&request.model),
            },
        );
        if last_round && let Some(object) = body.as_object_mut() {
            object.remove("tools");
        }
        if agent_broker_owns_tools || endpoint.dialect == llama::SamplerDialect::Mlx {
            body["stream_options"] = serde_json::json!({ "include_usage": true });
        }
        let mut chunks = match llama::open_chat_stream(
            &endpoint.http,
            &endpoint.base_url,
            endpoint.api_key.as_deref(),
            &body,
        )
        .await
        {
            Ok(chunks) => chunks,
            Err(error) => {
                if !audio_fallback_attempted
                    && media::messages_contain_input_audio(&request.messages)
                    && media::looks_like_audio_rejection(&error.to_string())
                {
                    audio_fallback_attempted = true;
                    if runtime
                        .fallback_native_audio_with_asr(&mut request, Some(tx.clone()))
                        .await
                        .unwrap_or(false)
                    {
                        continue;
                    }
                }
                runtime.reap_dead_server().await;
                return Err(error);
            }
        };
        let mut prompt_tokens = None;
        let mut cached_tokens = None;
        let prior_completions = completion_tokens;
        let mut accumulator = llama::ToolCallAccumulator::default();
        let mut round_text = String::new();
        let mut round_reasoning = String::new();
        let mut stream_content = None;
        let mut pending_content = String::new();
        let mut finish_reason = None;
        while let Some(item) = chunks.recv().await {
            let chunk = match item {
                Ok(chunk) => chunk,
                Err(error) => {
                    runtime.reap_dead_server().await;
                    return Err(error);
                }
            };
            // Older llama.cpp builds may send prefill totals without a final
            // usage frame. The total already includes the cached prefix.
            if let Some(progress) = &chunk.prompt_progress
                && progress.total > 0
            {
                prompt_tokens = Some(progress.total);
                cached_tokens = Some(progress.cache);
            }
            if let Some(progress) = chunk.prompt_progress
                && tx
                    .send(Ok(StreamEvent::PrefillProgress {
                        total: progress.total,
                        cached: progress.cache,
                        processed: progress.processed,
                        elapsed_ms: progress.time_ms,
                        context_total,
                    }))
                    .await
                    .is_err()
            {
                return Ok(());
            }
            if let Some(content) = chunk.content {
                if local_generation {
                    completion_tokens += 1;
                    first_token_at.get_or_insert_with(Instant::now);
                }
                round_text.push_str(&content);
                if !tools_active || agent_broker_owns_tools {
                    stream_content = Some(true);
                    if tx.send(Ok(StreamEvent::Content(content))).await.is_err() {
                        return Ok(());
                    }
                } else {
                    match stream_content {
                        Some(true) => {
                            if tx.send(Ok(StreamEvent::Content(content))).await.is_err() {
                                return Ok(());
                            }
                        }
                        Some(false) => {}
                        None => {
                            pending_content.push_str(&content);
                            if let Some(first) =
                                pending_content.chars().find(|ch| !ch.is_whitespace())
                            {
                                if first == '{' || first == '`' {
                                    stream_content = Some(false);
                                } else {
                                    stream_content = Some(true);
                                    if tx
                                        .send(Ok(StreamEvent::Content(std::mem::take(
                                            &mut pending_content,
                                        ))))
                                        .await
                                        .is_err()
                                    {
                                        return Ok(());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(reasoning) = chunk.reasoning {
                if local_generation {
                    completion_tokens += 1;
                    first_token_at.get_or_insert_with(Instant::now);
                }
                round_reasoning.push_str(&reasoning);
                if tx
                    .send(Ok(StreamEvent::Reasoning(reasoning)))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            for fragment in &chunk.tool_calls {
                if tx
                    .send(Ok(StreamEvent::ToolCallDelta(fragment.clone())))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            finish_reason = chunk.finish_reason.or(finish_reason);
            // Usage is authoritative even when sent alongside the last delta.
            if let Some(usage) = chunk.usage {
                prompt_tokens = usage.prompt_tokens.or(prompt_tokens);
                cached_tokens = usage.cached_tokens.or(cached_tokens);
                if let Some(reported) = usage.completion_tokens {
                    completion_tokens = prior_completions + reported;
                }
            }
            accumulator.absorb(&chunk.tool_calls);
        }
        let calls = accumulator.into_calls();
        if !tools_active || calls.is_empty() || last_round {
            if stream_content != Some(true)
                && !round_text.is_empty()
                && tx.send(Ok(StreamEvent::Content(round_text))).await.is_err()
            {
                return Ok(());
            }
            if let Some(reason) = finish_reason {
                let _ = tx.send(Ok(StreamEvent::FinishReason(reason))).await;
            }
            send_generation_end(
                tx,
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                first_token_at,
            )
            .await;
            return Ok(());
        }
        if agent_broker_owns_tools {
            let _ = tx.send(Ok(StreamEvent::ClientToolCalls(calls))).await;
            if let Some(reason) = finish_reason {
                let _ = tx.send(Ok(StreamEvent::FinishReason(reason))).await;
            }
            send_generation_end(
                tx,
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                first_token_at,
            )
            .await;
            return Ok(());
        }
        let mut invocations = Vec::new();
        let mut transcript = Vec::new();
        let reasoning = if round_reasoning.is_empty() {
            None
        } else {
            Some(round_reasoning)
        };
        match append_tool_round(ToolRound {
            messages: &mut request.messages,
            round_text,
            round_reasoning: reasoning,
            calls: &calls,
            client_tools: &client_tools,
            context: &mut ctx,
            model_caps: &model_caps,
            settings: &settings,
            invocations: &mut invocations,
            transcript: &mut transcript,
            events: Some(tx),
        })
        .await
        {
            AppendRoundOutcome::Continue => {
                if round_spent(&invocations) {
                    spent_rounds += 1;
                }
            }
            AppendRoundOutcome::Stop { client_tool_calls } => {
                let _ = tx
                    .send(Ok(StreamEvent::ClientToolCalls(client_tool_calls)))
                    .await;
                send_generation_end(
                    tx,
                    prompt_tokens,
                    cached_tokens,
                    completion_tokens,
                    first_token_at,
                )
                .await;
                return Ok(());
            }
            AppendRoundOutcome::ChannelClosed => return Ok(()),
        }
    }
    unreachable!("a turn ends from within its rounds")
}

async fn send_generation_end(
    tx: &tokio::sync::mpsc::Sender<anyhow::Result<StreamEvent>>,
    prompt_tokens: Option<u64>,
    cached_tokens: Option<u64>,
    completion_tokens: u64,
    first_token_at: Option<Instant>,
) {
    if first_token_at.is_some() || completion_tokens > 0 || prompt_tokens.is_some() {
        let _ = tx
            .send(Ok(StreamEvent::GenerationStats {
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                decode_duration_ms: first_token_at
                    .map_or(0, |started| started.elapsed().as_millis() as u64),
            }))
            .await;
    }
    let _ = tx.send(Ok(StreamEvent::End)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[tokio::test]
    async fn explicit_prepare_bypasses_the_jit_loading_gate() {
        let dir = tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            dir.path().to_path_buf(),
            reqwest::Client::new(),
        ));
        runtime.settings.lock().await.jit_loading = false;
        let mut events = runtime
            .prepare_model_stream("vllm:org/model", false)
            .await
            .unwrap();
        while let Some(event) = events.recv().await {
            if let Err(error) = event {
                assert!(
                    error.to_string().contains("no active vLLM runtime"),
                    "{error}"
                );
                return;
            }
        }
        panic!("expected the unconfigured runtime to fail");
    }

    #[tokio::test]
    async fn updating_vllm_repositories_refreshes_the_cached_model_list() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        assert!(runtime.cached_models().await.unwrap().is_empty());
        let mut settings = runtime.settings().await;
        settings
            .vllm_models
            .push(runtime_settings::VllmModelSettings {
                repository: "org/model".into(),
                ..Default::default()
            });
        runtime.update_settings(settings).await.unwrap();
        assert!(
            runtime
                .cached_models()
                .await
                .unwrap()
                .iter()
                .any(|m| m.id == "vllm:org/model")
        );
    }

    #[test]
    fn a_round_of_only_failed_calls_does_not_count_toward_the_limit() {
        let call = |is_error| tools::ToolInvocation {
            call_id: "call_0".to_owned(),
            name: "fetch_url".to_owned(),
            arguments: "{}".to_owned(),
            output: String::new(),
            is_error,
            media: Vec::new(),
        };
        assert!(!round_spent(&[call(true), call(true)]));
        assert!(round_spent(&[call(true), call(false)]));
        // A round handed to the client has no host results; it counts.
        assert!(round_spent(&[]));
    }

    #[test]
    fn the_last_round_says_the_tools_are_gone_once() {
        let message = |role: &str| OpenAiMessage {
            role: role.into(),
            content: serde_json::json!("result"),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        };
        let mut messages = vec![message("user"), message("tool")];
        announce_last_round(&mut messages);
        announce_last_round(&mut messages);
        let text = messages[1].content.as_str().unwrap();
        assert!(text.starts_with("result"));
        assert_eq!(text.matches(LAST_ROUND_NOTICE).count(), 1);
        let mut messages = vec![message("user")];
        announce_last_round(&mut messages);
        assert_eq!(messages[0].content, "result");
    }

    #[test]
    fn a_turn_has_a_last_round_only_under_a_limit() {
        assert!(!is_last_round(None, 500, 500));
        assert!(!is_last_round(Some(4), 3, 3));
        assert!(is_last_round(Some(4), 4, 4));
        // Failed rounds are not spent, but only so many are let through.
        assert!(!is_last_round(Some(4), 0, 5));
        assert!(is_last_round(Some(4), 0, 6));
        // A limit of one still lets the model call tools once.
        assert!(!is_last_round(Some(1), 0, 0));
        assert!(is_last_round(Some(1), 1, 1));
    }

    #[test]
    fn gpu_buffers_beyond_dedicated_capacity_are_system_backed() {
        let gib = 1024_u64 * 1024 * 1024;
        assert!(exceeds_gpu_capacity(49 * gib, Some(16 * gib)));
        assert!(!exceeds_gpu_capacity(12 * gib, Some(16 * gib)));
        assert!(!exceeds_gpu_capacity(49 * gib, None));
    }

    #[test]
    fn metal_on_apple_silicon_is_not_cpu_offload() {
        assert!(uses_apple_unified_memory("macos", -1));
        assert!(uses_apple_unified_memory("macos", 1));
        assert!(!uses_apple_unified_memory("macos", 0));
        assert!(!uses_apple_unified_memory("linux", -1));
    }

    #[test]
    fn only_agent_mode_reserves_subagent_slots() {
        let profile = crate::model_settings::TextProfile {
            max_subagents: Some(4),
            ..Default::default()
        };
        let full = Some(&profile);
        assert_eq!(SlotUse::Chat.slots(full, None), 1);
        assert_eq!(SlotUse::Agent.slots(full, None), 5);
        assert_eq!(SlotUse::Unspecified.slots(full, None), 5);
        // Growing reloads; nothing shrinks a loaded server.
        assert_eq!(SlotUse::Agent.slots(full, Some(1)), 5);
        assert_eq!(SlotUse::Chat.slots(full, Some(5)), 5);
        assert_eq!(SlotUse::Unspecified.slots(full, Some(1)), 1);
        // Unless the model was since set to use fewer.
        assert_eq!(SlotUse::Chat.slots(full, Some(9)), 1);
        let shared = crate::model_settings::TextProfile {
            parallel_subagents: Some(false),
            ..Default::default()
        };
        assert_eq!(SlotUse::Agent.slots(Some(&shared), None), 1);
        for slots in [1, 2, 5] {
            let pinned = crate::model_settings::with_parallel_slots(full, slots);
            assert_eq!(
                crate::model_settings::llama_parallel_slots(Some(&pinned)),
                slots
            );
        }
    }

    /// Chat, then Agent, then chat again, against a server that records how it
    /// was started and which slot requests it received.
    #[cfg(unix)]
    #[tokio::test]
    async fn switching_to_agent_reloads_once_and_carries_the_conversation() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let log = dir.path().join("calls.log");
        let binary = dir.path().join("llama-server");
        std::fs::write(
            &binary,
            format!(
                r#"#!/usr/bin/env python3
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
args = sys.argv[1:]
if "--help" in args:
    print("--slot-save-path PATH\n-kvu, --kv-unified, --no-kv-unified\n--kv-unified-per-slot N\n--cache-idle-slots, --no-cache-idle-slots")
    sys.exit()
def log(line):
    with open({log:?}, "a") as out:
        out.write(line + "\n")
log("start " + args[args.index("--parallel") + 1] + (" unified" if "--kv-unified" in args else ""))
class Handler(BaseHTTPRequestHandler):
    def reply(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{{"status":"ok","n_saved":7,"n_restored":7}}')
    do_GET = reply
    def do_POST(self):
        log(self.path)
        self.rfile.read(int(self.headers["content-length"]))
        self.reply()
    def log_message(self, *_):
        pass
HTTPServer(("127.0.0.1", int(args[args.index("--port") + 1])), Handler).serve_forever()
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let model = dir.path().join("model.gguf");
        std::fs::write(&model, b"gguf").unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        runtime.llama.lock().await.binary = Some(binary);

        for slot_use in [
            SlotUse::Chat,
            SlotUse::Unspecified,
            SlotUse::Agent,
            SlotUse::Chat,
        ] {
            runtime
                .ensure_server_for_model_with_profile(&model, None, Some("m"), None, slot_use)
                .await
                .unwrap();
        }
        runtime.shutdown().await;
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "start 1\n/slots/0?action=save\nstart 3 unified\n/slots/0?action=restore\n"
        );
    }

    #[tokio::test]
    async fn llama_streams_share_slots_and_wait_at_capacity() {
        let streams = LlamaStreams::default();
        let parent = streams.acquire("a", 2, Some(0)).await;
        let chat = streams.acquire("a", 2, Some(0)).await;
        assert_eq!((parent.2, chat.2), (0, 1));
        let mut pending = Box::pin(streams.acquire("a", 2, Some(64)));
        assert!(futures::poll!(&mut pending).is_pending());
        drop(chat);
        let child = pending.await;
        assert_eq!(child.2, 1);
        let mut other = Box::pin(streams.acquire("b", 1, None));
        assert!(futures::poll!(&mut other).is_pending());
        drop((parent, child));
        assert_eq!(other.await.2, 0);
    }

    #[tokio::test]
    async fn internal_requests_leave_the_main_agents_cache_alone() {
        let streams = LlamaStreams::default();
        assert_eq!(streams.acquire("a", 3, None).await.2, 2);
        let child = streams.acquire("a", 3, Some(2)).await;
        let review = streams.acquire("a", 3, None).await;
        assert_eq!((child.2, review.2), (2, 1));
        drop((child, review));
        assert_eq!(streams.acquire("a", 1, None).await.2, 0);
    }

    #[test]
    fn fetched_pdf_documents_are_registered_for_later_doc_read() {
        let dir = tempdir().unwrap();
        let http = reqwest::Client::new();
        let mut ctx = crate::tool_registry::ToolContext {
            data_dir: dir.path(),
            http: &http,
            images: Vec::new(),
            documents: Vec::new(),
            known_blobs: Vec::new(),
            memory: None,
        };
        let sha256 = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789".to_owned();
        let invocation = tools::ToolInvocation {
            call_id: "call-fetch".into(),
            name: "fetch_url".into(),
            arguments: r#"{"url":"https://example.com/a.pdf"}"#.into(),
            output: "Fetched PDF a.pdf.".into(),
            is_error: false,
            media: vec![tools::ToolMedia {
                sha256: sha256.clone(),
                mime_type: "application/pdf".into(),
                name: Some("a.pdf".into()),
            }],
        };
        register_invocation_documents(&mut ctx, &invocation);
        assert_eq!(ctx.documents.len(), 1);
        assert_eq!(ctx.documents[0].sha256, sha256);
        // The short id the notice shows must be a prefix of the registered blob.
        let short = crate::documents::short_document_id(&sha256);
        assert!(ctx.documents[0].sha256.starts_with(short));

        // Re-registering the same blob is idempotent.
        register_invocation_documents(&mut ctx, &invocation);
        assert_eq!(ctx.documents.len(), 1);

        // Non-document media (a generated image) is not registered.
        let image = tools::ToolInvocation {
            call_id: "call-img".into(),
            name: "generate_image".into(),
            arguments: "{}".into(),
            output: "Generated.".into(),
            is_error: false,
            media: vec![tools::ToolMedia {
                sha256: "deadbeef".into(),
                mime_type: "image/png".into(),
                name: Some("x.png".into()),
            }],
        };
        register_invocation_documents(&mut ctx, &image);
        assert_eq!(ctx.documents.len(), 1);
    }

    #[tokio::test]
    async fn a_tool_call_is_dropped_once_the_turn_is_no_longer_read() {
        let (tx, rx) = tokio::sync::mpsc::channel::<anyhow::Result<StreamEvent>>(1);
        assert_eq!(while_read(Some(&tx), async { 1 }).await, Some(1));
        assert_eq!(while_read(None, async { 2 }).await, Some(2));

        struct Running(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Running {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = Running(std::sync::Arc::clone(&stopped));
        let call = async move {
            let _job = job;
            std::future::pending::<()>().await;
        };
        drop(rx);
        assert_eq!(while_read(Some(&tx), call).await, None);
        assert!(stopped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn generated_media_is_immediate_and_persisted_as_a_blob_reference() {
        let dir = tempdir().unwrap();
        let mut settings = runtime_settings::load(dir.path());
        settings.show_generated_images_to_model = true;
        let blob = crate::blob_store::store_bytes(
            dir.path(),
            b"test image",
            "image/png",
            Some("generated.png"),
        )
        .await
        .unwrap();
        let caps = ModelCapabilities {
            input_modalities: vec!["text".into(), "image".into()],
            output_modalities: vec!["text".into()],
            streaming: true,
            tools: true,
            reasoning: false,
            max_context_length: None,
            reasoning_modes: Vec::new(),
            harmony: false,
            audio_input: None,
            computer_use: false,
        };
        let invocation = tools::ToolInvocation {
            call_id: "call-image".into(),
            name: "generate_image".into(),
            arguments: r#"{"prompt":"an ember"}"#.into(),
            output: "Generated image.".into(),
            is_error: false,
            media: vec![tools::ToolMedia {
                sha256: blob.sha256.clone(),
                mime_type: "image/png".into(),
                name: None,
            }],
        };

        let context = generated_media_context_messages(dir.path(), &caps, &settings, &invocation)
            .await
            .expect("context");
        assert_eq!(context.live.role, "user");
        assert_eq!(
            context.live.content.pointer("/1/type"),
            Some(&json!("image_url"))
        );
        assert!(
            context
                .live
                .content
                .pointer("/0/text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| text.contains("already been displayed"))
        );
        assert_eq!(
            context.persisted.content.pointer("/1/type"),
            Some(&json!("brazier_blob"))
        );
        assert_eq!(
            context.persisted.content.pointer("/1/brazier_blob/sha256"),
            Some(&json!(blob.sha256))
        );
    }

    #[tokio::test]
    async fn generated_media_context_requires_vision_and_the_setting() {
        let dir = tempdir().unwrap();
        let mut settings = runtime_settings::load(dir.path());
        assert!(
            !settings.show_generated_images_to_model,
            "showing generated images to the model is opt-in"
        );
        settings.show_generated_images_to_model = true;
        let mut caps = ModelCapabilities {
            input_modalities: vec!["text".into()],
            output_modalities: vec!["text".into()],
            streaming: true,
            tools: true,
            reasoning: false,
            max_context_length: None,
            reasoning_modes: Vec::new(),
            harmony: false,
            audio_input: None,
            computer_use: false,
        };
        let invocation = tools::ToolInvocation {
            call_id: "call-image".into(),
            name: "generate_image".into(),
            arguments: "{}".into(),
            output: "Generated image.".into(),
            is_error: false,
            media: vec![tools::ToolMedia {
                sha256: "abc123".into(),
                mime_type: "image/png".into(),
                name: None,
            }],
        };

        assert!(
            generated_media_context_messages(dir.path(), &caps, &settings, &invocation)
                .await
                .is_none()
        );

        let pdf_invocation = tools::ToolInvocation {
            call_id: "call-pdf".into(),
            name: "fetch_url".into(),
            arguments: r#"{"url":"https://example.com/report.pdf"}"#.into(),
            output: "Fetched PDF.".into(),
            is_error: false,
            media: vec![tools::ToolMedia {
                sha256: "pdf123".into(),
                mime_type: "application/pdf".into(),
                name: Some("report.pdf".into()),
            }],
        };
        // A plain fetch_url that only stored a PDF produces no generated-context
        // user message: the file belongs on the tool call pill, and the model
        // already has the document id in the tool result.
        assert!(
            generated_media_context_messages(dir.path(), &caps, &settings, &pdf_invocation)
                .await
                .is_none(),
            "a stored-only fetch_url PDF should not inject a user message"
        );

        let render_invocation = tools::ToolInvocation {
            call_id: "call-render".into(),
            name: "doc_read".into(),
            arguments: r#"{"document":"abc","render_pages":true}"#.into(),
            output: "Rendered pages.".into(),
            is_error: false,
            media: vec![tools::ToolMedia {
                sha256: "page-1".into(),
                mime_type: "image/png".into(),
                name: Some("report-page-1.png".into()),
            }],
        };
        let render_context =
            generated_media_context_messages(dir.path(), &caps, &settings, &render_invocation)
                .await
                .expect("render context");
        let render_status = render_context
            .live
            .content
            .pointer("/0/text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        assert!(
            render_status.contains("rendered as images"),
            "doc_read renders should keep the rendered-as-images status: {render_status}"
        );

        caps.input_modalities.push("image".into());
        settings.show_generated_images_to_model = false;
        assert!(
            generated_media_context_messages(dir.path(), &caps, &settings, &invocation)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn runtime_lists_only_disk_gguf() {
        let dir = tempdir().unwrap();
        let file = models_store::download_destination(dir.path(), "acme/demo", "m.gguf").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"gguf").unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let models = runtime.models().await.unwrap();
        assert!(models.iter().all(|model| model.id.starts_with("gguf:")));
        assert!(
            models
                .iter()
                .any(|model| model.id == "gguf:acme/demo/m.gguf" && model.engine == "llama.cpp")
        );
        assert!(!models.iter().any(|model| model.id == "brazier/mock"));
    }

    /// The regression that made this check exist: activating a voice build
    /// pinned its virtualenv `python` as the llama-server binary, and the next
    /// chat request ran `python -m <model>.gguf`.
    #[tokio::test]
    async fn refuses_to_pin_something_that_is_not_llama_server() {
        let dir = tempdir().unwrap();
        let venv = dir.path().join("vllm-omni/builds/main-1/venv/bin");
        std::fs::create_dir_all(&venv).unwrap();
        let python = venv.join("python");
        std::fs::write(&python, b"#!/bin/sh\nexit 0\n").unwrap();

        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let error = runtime
            .activate_binary(python)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("is not a {} binary", llama::binary_name())),
            "{error}"
        );
        assert!(runtime.active_binary().await.is_none());
    }

    /// A machine with no AMD GPU has nothing to compare a ROCm build against, so
    /// activation must proceed on its own merits. Getting this wrong would break
    /// every non-AMD host; the architecture matching itself is tested in `rocm`.
    #[tokio::test]
    async fn a_rocm_build_is_not_refused_when_there_is_nothing_to_compare() {
        let dir = tempdir().unwrap();
        let bin = llama::managed_engine_dir(dir.path())
            .join("rocm")
            .join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let binary = bin.join("llama-server");
        std::fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(
            bin.join("libggml-hip.so"),
            b"....hipv4-amdgcn-amd-amdhsa--gfx1100....",
        )
        .unwrap();

        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let entry = runtimes::RuntimeEntry {
            id: "managed-rocm".into(),
            engine: runtimes::ENGINE.into(),
            kind: "managed".into(),
            label: "llama.cpp · ROCm".into(),
            target: Some("rocm".into()),
            version: None,
            repository: None,
            path: binary.display().to_string(),
            active: false,
            deletable: true,
        };

        let result = runtime.activate_runtime_entry(&entry).await;
        let gpus = hardware::amd_gfx_arches();
        if gpus.iter().any(|arch| arch == "gfx1100") || gpus.is_empty() {
            // Covered, or nothing to check: the ROCm gate must not be the thing
            // that stops it. The stub still fails the llama-server smoke test.
            let error = result
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(!error.contains("Vulkan"), "{error}");
        } else {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("gfx1100"), "{error}");
            assert!(error.contains("Vulkan"), "{error}");
        }
    }

    /// A remote model must reach the configured server, under the name that
    /// server knows it by — not the id Brazier stores it under.
    #[tokio::test]
    async fn a_remote_model_routes_to_its_connection() {
        let dir = tempdir().unwrap();
        remote::upsert(
            dir.path(),
            remote::StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url: "http://10.0.0.4:8000".into(),
                api_key: Some("sk-test".into()),
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let (backend, model_id) = runtime
            .resolve_model("remote:work/qwen3-8b", &[])
            .expect("a configured remote must resolve");
        assert_eq!(model_id, "remote:work/qwen3-8b");
        let endpoint = runtime.backend_endpoint(&backend).await.unwrap();
        assert_eq!(endpoint.base_url, "http://10.0.0.4:8000");
        assert_eq!(endpoint.api_key.as_deref(), Some("sk-test"));
        assert_eq!(endpoint.model_alias, "qwen3-8b");
        assert_eq!(endpoint.dialect, llama::SamplerDialect::OpenAi);
    }

    #[tokio::test]
    async fn a_remote_llama_cpp_connection_uses_llama_dialect() {
        let dir = tempdir().unwrap();
        remote::upsert(
            dir.path(),
            remote::StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url: "http://10.0.0.4:8080".into(),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: true,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let (backend, _) = runtime
            .resolve_model("remote:work/demo", &[])
            .expect("a configured remote must resolve");
        let endpoint = runtime.backend_endpoint(&backend).await.unwrap();
        assert_eq!(endpoint.dialect, llama::SamplerDialect::LlamaCpp);
    }

    #[tokio::test]
    async fn a_remote_that_is_gone_or_off_says_which() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        // A conversation can outlive the connection it was held over.
        let error = runtime
            .resolve_model("remote:work/qwen3-8b", &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("no remote connection `work`"), "{error}");

        remote::upsert(
            dir.path(),
            remote::StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url: "http://10.0.0.4:8000".into(),
                api_key: None,
                enabled: false,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let error = runtime
            .resolve_model("remote:work/qwen3-8b", &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("switched off"), "{error}");
    }

    /// Pairing one model with a fork must not move every other model onto it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_paired_fork_stays_with_its_model() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let managed = llama::managed_binary_path(dir.path());
        let build = crate::builds::builds_root(dir.path(), runtimes::ENGINE).join("fork-1");
        let fork = build.join("bin").join("llama-server");
        for path in [&managed, &fork] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            build.join("build.json"),
            serde_json::to_vec(&crate::builds::BuildRecord {
                engine: runtimes::ENGINE.into(),
                repository: "https://github.com/acme/llama.cpp".into(),
                revision: "academia".into(),
                target: "cpu".into(),
                created_at: "2026-12-01T00:00:00Z".into(),
                binary: fork.display().to_string(),
                name: None,
                commit: None,
            })
            .unwrap(),
        )
        .unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        runtime.activate_binary(managed.clone()).await.unwrap();

        runtime
            .pair_model("gguf:acme/dory.gguf", "source-fork-1")
            .await
            .unwrap();
        assert_eq!(runtime.active_runtimes().await.llama, Some(fork.clone()));
        runtime
            .apply_model_binding("gguf:other/plain.gguf")
            .await
            .unwrap();
        assert_eq!(runtime.active_runtimes().await.llama, Some(managed.clone()));
        runtime
            .apply_model_binding("gguf:acme/dory.gguf")
            .await
            .unwrap();
        assert_eq!(runtime.active_runtimes().await.llama, Some(fork.clone()));

        // Choosing the fork for everything is still possible.
        let active = runtime.active_runtimes().await;
        let entries = runtimes::list(dir.path(), &active, None, false);
        let entry = entries
            .iter()
            .find(|entry| entry.id == "source-fork-1")
            .unwrap();
        runtime.activate_runtime_entry(entry).await.unwrap();
        runtime
            .apply_model_binding("gguf:other/plain.gguf")
            .await
            .unwrap();
        assert_eq!(runtime.active_runtimes().await.llama, Some(fork));
    }

    #[tokio::test]
    async fn vllm_runtimes_have_a_dedicated_activation_slot() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let error = runtime
            .activate_runtime_entry(&runtimes::RuntimeEntry {
                id: "vllm-source-1".into(),
                engine: "vllm".into(),
                kind: "source".into(),
                label: "vLLM".into(),
                target: None,
                version: None,
                repository: None,
                path: dir.path().join("python").display().to_string(),
                active: false,
                deletable: true,
            })
            .await
            .unwrap_err()
            .to_string();
        // This must reach vLLM's own validation rather than falling through to
        // the llama-server slot.
        assert!(
            error.contains("vLLM Python interpreter not found"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn deactivating_runtimes_clears_their_live_activation_slots() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let engines = [
            runtimes::ENGINE,
            "mlx-lm",
            "mlx-vlm",
            vllm::ENGINE,
            crate::whisper::ENGINE,
            "streaming-asr",
            crate::sdcpp::ENGINE,
            voice::ENGINE_VLLM_OMNI,
        ];

        for engine in engines {
            let path = dir.path().join(format!("{engine}-runtime"));
            {
                let mut settings = runtime.settings.lock().await;
                match engine {
                    runtimes::ENGINE => settings.binary_override = Some(path.display().to_string()),
                    "mlx-lm" => settings.mlx_lm_python = Some(path.display().to_string()),
                    "mlx-vlm" => settings.mlx_vlm_python = Some(path.display().to_string()),
                    vllm::ENGINE => settings.vllm_python = Some(path.display().to_string()),
                    crate::whisper::ENGINE => {
                        settings.whisper_binary = Some(path.display().to_string())
                    }
                    "streaming-asr" => {
                        settings.streaming_asr_python = Some(path.display().to_string())
                    }
                    crate::sdcpp::ENGINE => {
                        settings.sdcpp_binary = Some(path.display().to_string())
                    }
                    voice::ENGINE_VLLM_OMNI => {
                        settings.voice_python = Some(path.display().to_string())
                    }
                    _ => unreachable!(),
                }
            }
            match engine {
                runtimes::ENGINE => runtime.llama.lock().await.binary = Some(path.clone()),
                "mlx-lm" => runtime.mlx.lock().await.lm_python = Some(path.clone()),
                "mlx-vlm" => runtime.mlx.lock().await.vlm_python = Some(path.clone()),
                vllm::ENGINE => runtime.vllm.lock().await.python = Some(path.clone()),
                crate::whisper::ENGINE => runtime.whisper.lock().await.binary = Some(path.clone()),
                "streaming-asr" => runtime.streaming_asr.lock().await.python = Some(path.clone()),
                crate::sdcpp::ENGINE => runtime.sdcpp.lock().await.binary = Some(path.clone()),
                voice::ENGINE_VLLM_OMNI => runtime.voice.lock().await.python = Some(path.clone()),
                _ => unreachable!(),
            }

            runtime
                .deactivate_runtime_entry(&runtimes::RuntimeEntry {
                    id: format!("{engine}-test"),
                    engine: engine.into(),
                    kind: "source".into(),
                    label: engine.into(),
                    target: None,
                    version: None,
                    repository: None,
                    path: path.display().to_string(),
                    active: true,
                    deletable: true,
                })
                .await
                .unwrap();

            let active = runtime.active_runtimes().await;
            let still_active = match engine {
                runtimes::ENGINE => active.llama,
                "mlx-lm" => active.mlx_lm,
                "mlx-vlm" => active.mlx_vlm,
                vllm::ENGINE => active.vllm,
                crate::whisper::ENGINE => active.whisper,
                "streaming-asr" => active.streaming_asr,
                crate::sdcpp::ENGINE => active.sdcpp,
                voice::ENGINE_VLLM_OMNI => active.voice,
                _ => unreachable!(),
            };
            assert_eq!(still_active, None, "{engine} remained active");
        }
    }

    #[tokio::test]
    async fn releasing_a_runtime_clears_sdcpp_and_voice_slots() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let sdcpp = dir.path().join("sd-cli");
        let voice = dir.path().join("python");
        {
            let mut settings = runtime.settings.lock().await;
            settings.sdcpp_binary = Some(sdcpp.display().to_string());
            settings.voice_python = Some(voice.display().to_string());
        }
        runtime.sdcpp.lock().await.binary = Some(sdcpp.clone());
        runtime.voice.lock().await.python = Some(voice.clone());

        runtime.release_runtime(&sdcpp).await.unwrap();
        assert!(runtime.sdcpp.lock().await.binary.is_none());
        assert!(runtime.settings.lock().await.sdcpp_binary.is_none());
        assert_eq!(
            runtime.voice.lock().await.python.as_deref(),
            Some(voice.as_path()),
            "releasing sd.cpp must not touch an unrelated voice interpreter"
        );

        runtime.release_runtime(&voice).await.unwrap();
        assert!(runtime.voice.lock().await.python.is_none());
        assert!(runtime.settings.lock().await.voice_python.is_none());
    }

    #[tokio::test]
    async fn a_stored_override_pointing_at_the_wrong_program_is_discarded() {
        let dir = tempdir().unwrap();
        let python = dir.path().join("venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut settings = crate::runtime_settings::load(dir.path());
        settings.binary_override = Some(python.display().to_string());
        crate::runtime_settings::save(dir.path(), &settings)
            .await
            .unwrap();

        // Recovery matters as much as the fix: an install poisoned by an earlier
        // build has to come back on its own.
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        assert_eq!(runtime.active_binary().await, None);
    }

    #[tokio::test]
    async fn empty_model_list_without_downloads() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let models = runtime.models().await.unwrap();
        assert!(models.is_empty());
    }

    #[tokio::test]
    async fn configured_vllm_model_is_listed_and_resolves_to_its_own_backend() {
        let dir = tempdir().unwrap();
        let mut settings = runtime_settings::load(dir.path());
        settings.vllm_model = Some("Qwen/Qwen3-8B".into());
        runtime_settings::save(dir.path(), &settings).await.unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let models = runtime.models().await.unwrap();
        assert!(
            models
                .iter()
                .any(|model| { model.id == "vllm:Qwen/Qwen3-8B" && model.engine == vllm::ENGINE })
        );
        let (backend, model_id) = runtime.resolve_model("vllm:Qwen/Qwen3-8B", &[]).unwrap();
        assert!(matches!(backend, ActiveBackend::Vllm));
        assert_eq!(model_id, "vllm:Qwen/Qwen3-8B");
    }

    #[tokio::test]
    async fn missing_gguf_returns_error_without_panic() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let error = runtime
            .generate(&ChatCompletionRequest {
                model: "gguf:missing/repo/file.gguf".into(),
                messages: vec![crate::types::OpenAiMessage {
                    role: "user".into(),
                    content: json!("hi"),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                }],
                stream: false,
                tools: None,
                temperature: None,
                top_p: None,
                max_tokens: None,
                seed: None,
                enable_reasoning: None,
                reasoning_budget_tokens: None,
                reasoning_effort: None,
                tool_choice: None,
                builtin_tools: None,
                builtin_tool_names: None,
                llama_slot: None,
                brazier_mode: None,
                brazier_memory: None,
                skip_profile_system_prompt: false,
                stream_options: None,
                prompt_cache_user: None,
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not found") || error.to_string().contains("missing"));
    }

    #[tokio::test]
    async fn rejects_non_gguf_model_ids() {
        let dir = tempdir().unwrap();
        let runtime = Runtime::new(dir.path().to_path_buf(), reqwest::Client::new());
        let error = runtime
            .generate(&ChatCompletionRequest {
                model: "brazier/mock".into(),
                messages: vec![crate::types::OpenAiMessage {
                    role: "user".into(),
                    content: json!("hi"),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                }],
                stream: false,
                tools: None,
                temperature: None,
                top_p: None,
                max_tokens: None,
                seed: None,
                enable_reasoning: None,
                reasoning_budget_tokens: None,
                reasoning_effort: None,
                tool_choice: None,
                builtin_tools: None,
                builtin_tool_names: None,
                llama_slot: None,
                brazier_mode: None,
                brazier_memory: None,
                skip_profile_system_prompt: false,
                stream_options: None,
                prompt_cache_user: None,
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("unknown model") || error.to_string().contains("gguf"));
    }
}
