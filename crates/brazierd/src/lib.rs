#![recursion_limit = "256"]

mod active_requests;
mod agent_harness;
pub mod api;
pub mod automations;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub mod desktop_connections;
pub mod fair_queue;
pub mod local_daemon;
pub mod model_loads;
pub mod pair_command;
pub mod pairing_codes;
pub mod remote_access;
pub mod service;
pub mod support;
pub mod tls;
pub mod turns;

pub use brazier_agent::{
    agent_computer, agent_exec, agent_hooks, agent_policy, agent_rules, agent_sandbox,
    agent_skills, agent_tools, agent_worktree, computer_android, computer_browser,
    computer_desktop, computer_exec, computer_fara, computer_ios, computer_isolated,
    computer_policy,
};
pub use brazier_formats::{gguf_meta, wav};
pub use brazier_protocol::{
    agent_types, automations as automation_types, computer_types, execution_location,
    message_format, progress, types,
};
pub use brazier_runtime::{
    active_downloads, adapters, build_recipe, builds, download, download_queue, engine, fork_hints,
    github_releases, hardware, harmony, hf, hf_access, hf_auth, js_sandbox, knowledge, llama, mcp,
    mcp_remote, media, mlx, model_bindings, model_library, model_settings, models_store, placement,
    recommendations, remote, rocm, runtime_settings, runtimes, sdcpp, sdcpp_arch, sdcpp_catalog,
    streaming_asr, tool_registry, toolchain_hints, tools, voice, whisper, whisperkit, wikipedia,
};
pub use brazier_storage::{
    agent_store, automation_store, blob_store, client_auth, db, generation_log, license_store,
    users,
};

use std::{path::PathBuf, sync::Arc};

use active_downloads::ActiveDownloads;
use db::Database;
use download_queue::DownloadQueue;
use engine::Runtime;
use runtimes::RuntimeEntry;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub runtime: Arc<Runtime>,
    pub api_keys: Vec<String>,
    pub desktop_api_key: Option<String>,
    /// One-time per-process credential handed only to the local desktop main
    /// process. It is separate from API bearer keys so a loopback reverse
    /// proxy cannot turn a remote request into a trusted local elevation.
    pub local_control_key: Option<String>,
    pub http: reqwest::Client,
    pub data_dir: PathBuf,
    pub active_builds: Arc<builds::ActiveBuilds>,
    /// Source compilation is deliberately serialized: concurrent C++ builds
    /// compete for every scarce local resource at once.
    pub build_slots: Arc<tokio::sync::Semaphore>,
    pub active_downloads: Arc<ActiveDownloads>,
    pub download_queue: DownloadQueue,
    pub runtimes_cache: Arc<Mutex<Option<Vec<RuntimeEntry>>>>,
    /// Policy, sandbox, and execution for Agent mode. The agent runtime reaches
    /// the host only through this broker.
    pub agent_broker: Arc<agent_exec::AgentBroker>,
    pub agent_runs: Arc<api::AgentRuns>,
    /// Computer Use observe–act broker (browser/desktop drivers + approvals).
    pub computer_broker: Arc<computer_exec::ComputerBroker>,
    /// Whose requests the GPU is serving, and who is waiting for a turn.
    pub gpu_queue: Arc<fair_queue::FairQueue>,
    pub video_requests: Arc<api::VideoRequests>,
    /// Background scheduler and cancellation registry for Zot, scheduled tasks, and dreaming.
    pub automations: Arc<automations::AutomationsRuntime>,
    pub client_requests: Arc<active_requests::ClientRequests>,
    /// Invitations waiting to be claimed with a short typed code.
    pub pairing_codes: Arc<pairing_codes::PairingCodes>,
    /// Explicit model loads, which their user can stop.
    pub model_loads: Arc<model_loads::ModelLoads>,
}

impl AppState {
    pub async fn invalidate_runtimes_cache(&self) {
        *self.runtimes_cache.lock().await = None;
        voice::invalidate_probe_cache();
        streaming_asr::invalidate_probe_cache();
    }

    pub async fn invalidate_models_cache(&self) {
        self.runtime.invalidate_models_cache().await;
    }
}

pub(crate) async fn disconnect_revoked_clients(
    requests: &active_requests::ClientRequests,
    runtime: &engine::Runtime,
    ids: &[String],
) {
    if ids.is_empty() {
        return;
    }
    let voice = runtime.voice_state().await;
    if let Some(session) = voice.sessions.active_session().await
        && ids.iter().any(|id| id == session.owner_client_id())
        && let Err(error) = voice.sessions.end_session(&session.id).await
    {
        tracing::warn!(%error, "could not stop revoked client's voice session");
    }
    for id in ids {
        requests.cancel(id);
    }
}
