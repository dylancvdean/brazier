use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use anyhow::Context as _;
use async_stream::stream;
use axum::http::header;
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, request::Parts},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use futures::{SinkExt as _, StreamExt as _};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};
use uuid::Uuid;

use crate::{
    AppState, adapters, agent_skills, blob_store,
    build_recipe::{self, BuildPlanRequest},
    builds,
    db::ConversationExport,
    db::CreateRunSnapshot,
    download::{self},
    engine::{Engine, StreamEvent},
    fork_hints::{self, ModelLoadError, RuntimeForkHint},
    generation_log,
    hf::{self, SearchQuery},
    hf_auth, knowledge, llama, mcp, mcp_remote, media, model_bindings, model_settings,
    models_store, placement,
    progress::ProgressEvent,
    recommendations, remote, runtime_settings, runtimes, sdcpp, sdcpp_arch, sdcpp_catalog,
    streaming_asr, support, tool_registry, toolchain_hints, turns,
    types::{
        ChatCompletionRequest, CreateConversation, CreateMessage, OpenAiMessage, ResponsesRequest,
        text_from_content,
    },
    voice, whisper, whisperkit, wikipedia,
};

type ApiResult<T> = Result<T, ApiError>;

mod agent_runs;
mod automations;
mod extensions;
mod pirateface;
mod voice_setup;
pub use agent_runs::{AgentRuns, recover_delegations};

/// A direct download still needs a durable job row: the HTTP response is only
/// how the current screen receives progress, while the download tray is what
/// lets the work remain visible after that screen goes away.
async fn track_resumable_download(
    state: &AppState,
    work: &crate::download_queue::QueuedWork,
) -> ApiResult<(String, std::sync::Arc<crate::active_downloads::StopFlag>)> {
    let payload = serde_json::to_string(work).map_err(ApiError::internal)?;
    let job = state
        .db
        .create_queued_download_job(crate::db::QueuedDownloadJobInput {
            repo_id: &work.repo_id(),
            filename: &work.filename(),
            revision: &work.revision(),
            kind: work.kind(),
            payload: Some(&payload),
            label: Some(&work.label()),
            status: "pending",
        })
        .await
        .map_err(ApiError::internal)?;
    let cancel = state.active_downloads.register(&job.id);
    Ok((job.id, cancel))
}

async fn finalize_direct_download(
    db: &crate::db::Database,
    data_dir: &std::path::Path,
    active_downloads: &crate::active_downloads::ActiveDownloads,
    job_id: &str,
    cancel: &std::sync::Arc<crate::active_downloads::StopFlag>,
    error: Option<&anyhow::Error>,
) {
    let stop = cancel.reason();
    if let Some(error) = error {
        match stop {
            Some(crate::active_downloads::StopReason::Pause) => {
                let _ = db.pause_download_job(job_id).await;
            }
            Some(crate::active_downloads::StopReason::Cancel) => {
                let _ = db.cancel_download_job(job_id).await;
                discard_job_partials(db, data_dir, job_id).await;
            }
            None => {
                let _ = db.fail_download_job(job_id, &error.to_string()).await;
            }
        }
    }
    active_downloads.finish_if_matches(job_id, cancel);
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    code: Option<String>,
    details: Option<Box<Value>>,
    fork_hints: Option<Box<[RuntimeForkHint]>>,
}

impl ApiError {
    fn bad_request(error: impl ToString) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: error.to_string(),
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    fn not_found(error: impl ToString) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: error.to_string(),
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    fn conflict(error: impl ToString) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: error.to_string(),
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    fn forbidden(error: impl ToString) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: error.to_string(),
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    fn internal(error: impl ToString) -> Self {
        tracing::error!(error = %error.to_string(), "request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "The request could not be completed.".to_owned(),
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    /// A Hugging Face request about one repository failed.
    fn hub(repo_id: &str, error: anyhow::Error) -> Self {
        let status = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
            .and_then(reqwest::Error::status)
            .map(|status| status.as_u16());
        match status {
            // The Hub answers 401 for a repository that does not exist, too.
            Some(401 | 404) => Self::not_found(format!(
                "Hugging Face has no repository `{repo_id}`, or it is private."
            )),
            Some(403) => Self::forbidden(format!(
                "Hugging Face refused access to `{repo_id}`. Request access to it, or check your token."
            )),
            _ => Self::bad_request(format!("{error:#}")),
        }
    }

    /// A local engine failed and its own account of why is worth showing.
    ///
    /// Unlike [`Self::internal`], the message survives to the interface: an
    /// sd-cli job that ran out of time or died mid-render is diagnosable only
    /// if the person is told what it said, rather than being sent to the
    /// terminal to find out.
    fn engine_failure(error: impl ToString) -> Self {
        let message = error.to_string();
        tracing::error!(error = %message, "engine job failed");
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message,
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    /// The user stopped the work; not a failure, and told apart by its status.
    fn cancelled(error: impl ToString) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: error.to_string(),
            code: None,
            details: None,
            fork_hints: None,
        }
    }

    fn model_load(message: String, fork_hints: Vec<RuntimeForkHint>) -> Self {
        tracing::error!(error = %message, "model load failed");
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message,
            code: Some("model_load_failed".to_owned()),
            details: None,
            fork_hints: (!fork_hints.is_empty()).then(|| fork_hints.into_boxed_slice()),
        }
    }

    fn coded(
        status: StatusCode,
        code: impl Into<String>,
        error: impl ToString,
        details: Value,
    ) -> Self {
        Self {
            status,
            message: error.to_string(),
            code: Some(code.into()),
            details: Some(Box::new(details)),
            fork_hints: None,
        }
    }

    fn from_anyhow(error: anyhow::Error) -> Self {
        if let Some(load) = error.downcast_ref::<ModelLoadError>() {
            return Self::model_load(load.cause.clone(), load.fork_hints.clone());
        }
        if let Some(missing) = error.downcast_ref::<crate::engine::ModelNotFound>() {
            return Self::not_found(missing);
        }
        let message = error.to_string();
        // Local engine launch failures (OOM, bad flags, missing weights) are only
        // useful if the person sees what the server said.
        if crate::llama::startup_looks_like_oom(&message)
            || message.contains("exited during startup")
            || message.contains("ran out of memory while starting")
            || message.contains("health check timed out")
            || message.starts_with("llama-server ")
            || message.starts_with("upstream stream ended")
        {
            return Self::engine_failure(message);
        }
        Self::internal(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = json!({ "message": self.message });
        if let Some(code) = self.code {
            error["code"] = json!(code);
        }
        if let Some(details) = self.details {
            error["details"] = *details;
        }
        let mut body = json!({ "error": error });
        if let Some(fork_hints) = self.fork_hints {
            body["brazier"] = json!({ "fork_hints": fork_hints });
        }
        (self.status, Json(body)).into_response()
    }
}

/// Browser origins allowed without being named: the local dev UI.
///
/// `null` used to be here for the retired file:// desktop renderer. Every
/// sandboxed iframe and data: page sends `Origin: null` too, so with it any
/// website could read this daemon's responses. It is still accepted when an
/// operator names it.
const DEFAULT_ORIGINS: [&str; 2] = ["http://localhost:5173", "http://127.0.0.1:5173"];

/// Turn configured origin strings into header values, refusing what cannot work.
///
/// A wildcard is refused rather than translated: this daemon holds a machine's
/// conversations and can execute tools, and "any page may call it" is not a
/// thing to enable by typing `*` into a flag. Named origins are the only way to
/// widen it, so widening is always deliberate and always visible in the launch
/// command.
pub fn parse_origins(origins: &[String]) -> anyhow::Result<Vec<HeaderValue>> {
    let mut values = Vec::new();
    for origin in DEFAULT_ORIGINS
        .iter()
        .map(|origin| (*origin).to_owned())
        .chain(
            origins
                .iter()
                .flat_map(|value| value.split(','))
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
        )
    {
        anyhow::ensure!(
            origin != "*",
            "a wildcard CORS origin is not accepted; name the origins that may call this daemon"
        );
        if origin != "null" {
            anyhow::ensure!(
                origin.starts_with("http://") || origin.starts_with("https://"),
                "`{origin}` is not an origin: it must start with http:// or https://"
            );
            anyhow::ensure!(
                !origin.ends_with('/') && origin.matches('/').count() == 2,
                "`{origin}` is not an origin: it must have no path or trailing slash"
            );
        }
        let value = HeaderValue::from_str(&origin)
            .with_context(|| format!("`{origin}` cannot be sent as a header"))?;
        if !values.contains(&value) {
            values.push(value);
        }
    }
    Ok(values)
}

/// An export embeds every attachment as base64, so an import is far larger
/// than the default request body limit as soon as it carries one photo.
const CONVERSATION_IMPORT_MAX_BYTES: usize = 256 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    router_with_origins(
        state,
        parse_origins(&[]).expect("built-in origins are valid"),
    )
}

/// The router, with the set of browser origins allowed to call it.
pub fn router_with_origins(state: AppState, origins: Vec<HeaderValue>) -> Router {
    let protected = Router::new()
        .route(
            "/api/v1/models/pirateface/key",
            get(pirateface::key_status).put(pirateface::save_key),
        )
        .route(
            "/api/v1/models/pirateface/catalogue",
            get(pirateface::catalogue).post(pirateface::update),
        )
        .route("/api/v1/models/pirateface/model", get(pirateface::model))
        .route(
            "/api/v1/models/pirateface/torrents",
            get(pirateface::torrents).post(pirateface::add),
        )
        .route(
            "/api/v1/models/pirateface/torrents/{hash}",
            post(pirateface::action),
        )
        .route(
            "/api/v1/models/pirateface/settings",
            axum::routing::put(pirateface::settings),
        )
        .route("/api/v1/daemon/info", get(daemon_info))
        .route("/api/v1/daemon/ping", get(daemon_ping))
        .route("/api/v1/daemon/name", axum::routing::put(rename_daemon))
        .route(
            "/api/v1/daemon/remote-access",
            get(remote_access_status).put(set_remote_access),
        )
        .route("/api/v1/daemon/re-pair", post(repair_devices))
        .route(
            "/api/v1/auth/pairings",
            get(list_pairing_requests).post(create_pairing_request),
        )
        .route("/api/v1/daemon/local-api", post(set_local_api))
        .route("/api/v1/auth/pairings/{id}", delete(cancel_pairing_request))
        .route(
            "/api/v1/auth/clients",
            get(list_api_clients).post(create_app_key),
        )
        .route("/api/v1/auth/session", get(auth_session))
        .route("/api/v1/auth/clients/{id}", delete(revoke_api_client))
        .route("/api/v1/auth/users", get(list_users).post(create_user))
        .route(
            "/api/v1/auth/users/{id}",
            axum::routing::patch(update_user).delete(delete_user),
        )
        .route(
            "/api/v1/auth/users/{id}/devices",
            axum::routing::delete(revoke_user_devices).post(revoke_user_devices),
        )
        .route("/api/v1/capabilities", get(capabilities))
        .route("/api/v1/support/bundle", get(support_bundle))
        .route(
            "/api/v1/conversations",
            get(list_conversations).post(create_conversation),
        )
        .route("/api/v1/conversations/search", get(search_conversations))
        .route(
            "/api/v1/conversations/{id}",
            get(get_conversation)
                .patch(update_conversation)
                .delete(delete_conversation),
        )
        .route(
            "/api/v1/conversations/{id}/messages",
            get(list_messages).post(create_message),
        )
        .route(
            "/api/v1/conversations/{id}/messages/{message_id}",
            axum::routing::patch(update_message),
        )
        .route(
            "/api/v1/conversations/{id}/export",
            get(export_conversation),
        )
        .route(
            "/api/v1/conversations/import",
            post(import_conversation).layer(DefaultBodyLimit::max(CONVERSATION_IMPORT_MAX_BYTES)),
        )
        .route("/api/v1/conversations/{id}/turn", get(conversation_turn))
        .route(
            "/api/v1/conversations/{id}/turn/cancel",
            post(cancel_conversation_turn),
        )
        .route(
            "/api/v1/conversations/{id}/runs",
            get(list_run_snapshots).post(create_run_snapshot),
        )
        .route("/api/v1/memories", get(list_memories).post(create_memory))
        .route(
            "/api/v1/memories/settings",
            get(memory_preference).put(update_memory_preference),
        )
        .route(
            "/api/v1/memories/{id}",
            get(get_memory).patch(update_memory).delete(delete_memory),
        )
        .route(
            "/api/v1/memories/conversation/{id}",
            get(list_memories_for_conversation),
        )
        // Attachments are sent as base64 JSON. Allow for the 4/3 encoding
        // overhead of the 50 MiB video limit while `blob_store` continues to
        // enforce the actual type-specific limits after decoding.
        .route(
            "/api/v1/blobs",
            post(upload_blob).layer(DefaultBodyLimit::max(70 * 1024 * 1024)),
        )
        .route(
            "/api/v1/blobs/prepare-private",
            post(prepare_private_file).layer(DefaultBodyLimit::max(70 * 1024 * 1024)),
        )
        .route("/api/v1/blobs/{sha256}", get(get_blob).delete(delete_blob))
        .route(
            "/api/v1/blobs/drafts/{draft_id}",
            delete(delete_draft_blobs),
        )
        .route("/api/v1/queue", get(queue_status))
        .route(
            "/api/v1/huggingface/token",
            get(huggingface_token_status)
                .put(set_huggingface_token)
                .delete(clear_huggingface_token),
        )
        .route(
            "/api/v1/huggingface/access",
            get(list_hf_access_requests).post(add_hf_access_request),
        )
        .route(
            "/api/v1/huggingface/access/check",
            post(check_hf_access_request),
        )
        .route(
            "/api/v1/huggingface/access/{*repo_path}",
            delete(remove_hf_access_request),
        )
        .route(
            "/api/v1/remote/connections",
            get(list_remote_connections).put(save_remote_connection),
        )
        .route(
            "/api/v1/remote/connections/{id}",
            delete(delete_remote_connection),
        )
        .route(
            "/api/v1/remote/connections/test",
            post(test_remote_connection_draft),
        )
        .route(
            "/api/v1/remote/connections/{id}/test",
            post(test_remote_connection),
        )
        .route("/api/v1/huggingface/models", get(search_hugging_face))
        .route(
            "/api/v1/huggingface/models/{repo_owner}/{repo_name}/files",
            get(list_hub_files),
        )
        .route(
            "/api/v1/huggingface/models/{repo_owner}/{repo_name}/trust",
            get(model_trust),
        )
        .route(
            "/api/v1/huggingface/models/{repo_owner}/{repo_name}/description",
            get(model_description),
        )
        .route(
            "/api/v1/huggingface/models/{repo_owner}/{repo_name}/fork-hints",
            get(model_fork_hints),
        )
        .route("/api/v1/engines/build-plan", post(build_plan))
        .route("/api/v1/engines", get(engine_status))
        .route("/api/v1/engines/recipes", get(extensions::recipes))
        .route("/api/v1/engines/{id}", delete(extensions::remove))
        .route(
            "/api/v1/engines/{id}/settings",
            get(extensions::get_settings).put(extensions::set_settings),
        )
        .route("/api/v1/engines/{id}/upgrade", post(extensions::upgrade))
        .route("/api/v1/engines/{id}/rollback", post(extensions::rollback))
        .route(
            "/api/v1/engines/install-plan",
            post(extensions::plan_install),
        )
        .route("/api/v1/engines/install", post(extensions::install))
        .route(
            "/api/v1/engines/{id}/models/catalog",
            get(extensions::catalog),
        )
        .route(
            "/api/v1/engines/{id}/models/download-plan",
            post(extensions::download_plan),
        )
        .route(
            "/api/v1/engines/{id}/models/download",
            post(extensions::download),
        )
        .route(
            "/api/v1/runtime/settings",
            get(runtime_settings).put(update_runtime_settings),
        )
        .route(
            "/api/v1/runtime/settings/brave-key",
            delete(clear_brave_search_key),
        )
        .route(
            "/api/v1/preferences/welcome",
            get(welcome_preference).put(update_welcome_preference),
        )
        .route(
            "/api/v1/preferences/agent",
            get(agent_preference).put(update_agent_preference),
        )
        .route(
            "/api/v1/preferences/workspace",
            get(workspace_preference).put(update_workspace_preference),
        )
        .route(
            "/api/v1/preferences/computer",
            get(computer_preference).put(update_computer_preference),
        )
        .route(
            "/api/v1/preferences/memory",
            get(memory_preference).put(update_memory_preference),
        )
        .route(
            "/api/v1/computer/permissions",
            get(computer_os_permissions).post(request_computer_os_permissions),
        )
        .route(
            "/api/v1/computer/sessions",
            get(list_computer_sessions).post(create_computer_session),
        )
        .route(
            "/api/v1/computer/sessions/{id}",
            get(get_computer_session)
                .put(update_computer_session)
                .delete(delete_computer_session),
        )
        .route(
            "/api/v1/computer/sessions/{id}/steps",
            get(list_computer_steps).post(append_computer_step),
        )
        .route(
            "/api/v1/computer/sessions/{id}/screenshot",
            post(computer_screenshot),
        )
        .route(
            "/api/v1/computer/sessions/{id}/preview",
            post(computer_preview),
        )
        .route(
            "/api/v1/computer/sessions/{id}/stream",
            get(computer_stream),
        )
        .route(
            "/api/v1/computer/sessions/{id}/history",
            get(get_computer_history),
        )
        .route(
            "/api/v1/computer/sessions/{id}/memories",
            get(list_computer_memories)
                .put(update_computer_memories)
                .delete(clear_computer_memories),
        )
        .route(
            "/api/v1/computer/sessions/{id}/stop",
            post(stop_computer_session),
        )
        .route(
            "/api/v1/computer/sessions/{id}/safety-authority",
            post(set_computer_safety_authority),
        )
        .route(
            "/api/v1/computer/desktop-authority/revoke-all",
            post(revoke_all_desktop_authority),
        )
        .route("/api/v1/computer/exec", post(computer_exec_action))
        .route(
            "/api/v1/computer/approvals/{id}",
            post(decide_computer_approval),
        )
        .route("/api/v1/computer/parse-fara", post(parse_fara_output))
        .route("/api/v1/computer/setup", get(computer_setup))
        .route("/api/v1/computer/devices", get(list_computer_devices))
        .route("/api/v1/computer/devices/boot", post(boot_computer_device))
        .route(
            "/api/v1/computer/devices/shutdown",
            post(shutdown_computer_device),
        )
        .route("/api/v1/hardware", get(hardware))
        .route(
            "/api/v1/toolchain",
            get(toolchain_status).post(setup_toolchain),
        )
        .route("/api/v1/engines/llama.cpp/ensure", post(ensure_llama))
        .route(
            "/api/v1/engines/llama.cpp/managed-status",
            get(managed_llama_status),
        )
        .route("/api/v1/engines/whisper.cpp/ensure", post(ensure_whisper))
        .route(
            "/api/v1/engines/whisper.cpp/managed-status",
            get(managed_whisper_status),
        )
        .route(
            "/api/v1/engines/stable-diffusion.cpp/ensure",
            post(ensure_sdcpp),
        )
        .route(
            "/api/v1/engines/stable-diffusion.cpp/managed-status",
            get(managed_sdcpp_status),
        )
        .route("/api/v1/models/sdcpp/catalog", get(sdcpp_catalog))
        .route("/api/v1/models/sdcpp/assemble", post(assemble_sdcpp_bundle))
        .route(
            "/api/v1/models/sdcpp/bundles",
            axum::routing::put(save_sdcpp_bundle),
        )
        .route(
            "/api/v1/models/sdcpp/bundles/{id}",
            axum::routing::delete(delete_sdcpp_bundle),
        )
        .route("/api/v1/models/sdcpp/consent", post(accept_sdcpp_license))
        .route("/api/v1/models/sdcpp/install", post(install_sdcpp_bundle))
        .route("/api/v1/generate/image", post(generate_image))
        .route("/api/v1/generate/video", post(generate_video))
        .route("/api/v1/generate/active", get(active_generation))
        .route("/api/v1/generate/cancel", post(cancel_generation))
        .route("/api/v1/generate/history", get(list_generation_history))
        .route(
            "/api/v1/generate/history/{id}",
            delete(delete_generation_history),
        )
        .route(
            "/api/v1/voice/sessions",
            get(list_voice_session).post(create_voice_session),
        )
        .route(
            "/api/v1/voice/sessions/{id}",
            axum::routing::delete(end_voice_session),
        )
        .route(
            "/api/v1/voice/sessions/{id}/stream",
            get(stream_voice_session),
        )
        .route(
            "/api/v1/voice/sessions/{id}/tools/execute",
            post(execute_voice_tool),
        )
        .route(
            "/api/v1/voice/setup",
            get(voice_setup::status).post(voice_setup::start),
        )
        .route(
            "/api/v1/voice/license-consent",
            post(accept_voice_license_consent),
        )
        .route("/api/v1/agent/capabilities", get(agent_capabilities))
        .route("/api/v1/agent/tools", get(agent_tool_catalog))
        .route(
            "/api/v1/agent/sessions",
            get(list_agent_sessions).post(create_agent_session),
        )
        .route(
            "/api/v1/agent/sessions/{id}",
            get(get_agent_session)
                .patch(patch_agent_session)
                .delete(delete_agent_session),
        )
        .route(
            "/api/v1/agent/sessions/{id}/messages",
            get(list_agent_messages).post(append_agent_messages),
        )
        .route(
            "/api/v1/agent/sessions/{id}/tool-executions",
            get(list_agent_tool_executions),
        )
        .route(
            "/api/v1/agent/sessions/{id}/approvals",
            get(list_agent_approvals),
        )
        .route("/api/v1/agent/sessions/{id}/cancel", post(cancel_agent_run))
        .route(
            "/api/v1/agent/sessions/{id}/apply-worktree",
            post(apply_agent_worktree),
        )
        .route("/api/v1/agent/sessions/{id}/fork", post(fork_agent_session))
        .route(
            "/api/v1/agent/sessions/{id}/worktree",
            get(agent_worktree_status),
        )
        .route(
            "/api/v1/agent/sessions/{id}/prompt",
            get(agent_system_prompt),
        )
        .route(
            "/api/v1/agent/sessions/{id}/computer",
            get(list_agent_computer_sessions),
        )
        .merge(agent_runs::routes())
        .merge(automations::routes())
        .route("/api/v1/agent/exec", post(agent_exec_tool))
        .route("/api/v1/agent/exec/stream", post(agent_exec_tool_stream))
        .route(
            "/api/v1/agent/approvals/{id}",
            get(get_agent_approval).post(decide_agent_approval),
        )
        .route("/api/v1/agent/artifacts/{id}", get(get_agent_artifact))
        .route(
            "/api/v1/agent/workspaces/check",
            axum::routing::put(put_agent_workspace_check),
        )
        .route(
            "/api/v1/agent/workspaces/prompt",
            get(get_agent_workspace_prompt).put(put_agent_workspace_prompt),
        )
        .route("/api/v1/agent/workspace", post(validate_agent_workspace))
        .route("/api/v1/tools", get(list_tools))
        .route("/api/v1/knowledge/sources", get(knowledge_sources))
        .route("/api/v1/knowledge/search", post(knowledge_search))
        .route("/api/v1/knowledge/read", post(knowledge_read))
        .route("/api/v1/knowledge/query", post(knowledge_query))
        .route("/api/v1/knowledge/entity", post(knowledge_entity))
        .route("/api/v1/knowledge/packs", get(pack_library))
        .route("/api/v1/knowledge/packs/install", post(install_pack))
        .route("/api/v1/knowledge/packs/{id}", delete(remove_pack))
        .route(
            "/api/v1/knowledge/registry",
            get(knowledge_registry).put(update_knowledge_registry),
        )
        .route("/api/v1/knowledge/imports", post(import_knowledge))
        .route("/api/v1/knowledge/kiwix", get(kiwix_library))
        .route(
            "/api/v1/knowledge/kiwix/install",
            post(install_kiwix_archive),
        )
        .route("/api/v1/knowledge/kiwix/{id}", delete(remove_kiwix_archive))
        .route("/api/v1/knowledge/wikipedia", get(wikipedia_library))
        .route(
            "/api/v1/knowledge/wikipedia/install",
            post(install_wikipedia_archive),
        )
        .route(
            "/api/v1/knowledge/wikipedia/{id}",
            delete(remove_wikipedia_archive),
        )
        .route("/api/v1/skills", get(list_skills).post(create_skill))
        .route(
            "/api/v1/skills/{id}",
            axum::routing::put(update_skill).delete(delete_skill),
        )
        .route(
            "/api/v1/mcp/servers",
            get(list_mcp_servers).post(create_mcp_server),
        )
        .route(
            "/api/v1/mcp/servers/{id}",
            axum::routing::put(update_mcp_server).delete(delete_mcp_server),
        )
        .route("/api/v1/mcp/servers/{id}/refresh", post(refresh_mcp_server))
        .route(
            "/api/v1/mcp/servers/{id}/sign-in",
            post(sign_in_mcp_server).delete(sign_out_mcp_server),
        )
        .route(
            "/api/v1/runtimes",
            get(list_runtimes).delete(delete_runtime),
        )
        .route("/api/v1/runtimes/activate", post(activate_runtime))
        .route("/api/v1/runtimes/deactivate", post(deactivate_runtime))
        .route(
            "/api/v1/runtimes/check-updates",
            post(check_runtime_updates),
        )
        .route("/api/v1/runtimes/build", post(build_runtime))
        .route("/api/v1/runtimes/build/cancel", post(cancel_build))
        .route("/api/v1/runtimes/build/cancel-job", post(cancel_build_job))
        .route("/api/v1/models/download", post(download_model))
        .route("/api/v1/models/download/mlx", post(download_mlx_model))
        .route(
            "/api/v1/models/download/streaming-asr",
            post(download_streaming_asr_model),
        )
        .route("/api/v1/models/download/queue", post(queue_model_download))
        .route(
            "/api/v1/models/download/queue/snapshot/{kind}",
            post(queue_snapshot_download),
        )
        .route(
            "/api/v1/models/sdcpp/install/queue",
            post(queue_sdcpp_install),
        )
        .route("/api/v1/models/download/pause", post(pause_model_download))
        .route(
            "/api/v1/models/download/resume",
            post(resume_model_download),
        )
        .route(
            "/api/v1/models/download/cancel",
            post(cancel_model_download),
        )
        .route("/api/v1/models/downloads", get(list_download_jobs))
        .route(
            "/api/v1/models/download/dismiss",
            post(dismiss_model_download),
        )
        .route(
            "/api/v1/models/downloads/finished",
            delete(dismiss_finished_model_downloads),
        )
        .route(
            "/api/v1/models/library-paths/suggestions",
            get(model_library_path_suggestions),
        )
        .route("/api/v1/models", axum::routing::delete(delete_local_model))
        .route(
            "/api/v1/models/projector",
            axum::routing::delete(delete_model_projector),
        )
        .route(
            "/api/v1/models/projector/attach",
            post(attach_model_projector),
        )
        .route(
            "/api/v1/models/bindings",
            get(model_bindings_list).put(update_model_binding),
        )
        .route(
            "/api/v1/models/settings",
            get(model_settings_list).put(update_model_settings),
        )
        .route("/api/v1/models/settings/reset", post(reset_model_settings))
        .route("/api/v1/models/chat-template", get(model_chat_template))
        .route("/api/v1/models/draft-options", get(model_draft_options))
        .route(
            "/api/v1/models/projector-options",
            get(model_projector_options),
        )
        .route("/api/v1/recommendations", get(model_recommendations))
        .route(
            "/api/v1/recommendations/setups",
            get(list_recommendation_setups).post(start_recommendation_setup),
        )
        .route(
            "/api/v1/recommendations/setups/{id}",
            get(get_recommendation_setup),
        )
        .route(
            "/api/v1/recommendations/setups/{id}/cancel",
            post(cancel_recommendation_setup),
        )
        .route(
            "/api/v1/recommendations/state",
            get(recommendation_state).put(update_recommendation_state),
        )
        .route(
            "/api/v1/recommendations/installed",
            post(record_recommendation_install),
        )
        .route("/api/v1/adapters", get(list_adapters))
        .route("/api/v1/adapters/register", post(register_adapter))
        .route("/api/v1/adapters/forget", post(forget_adapter))
        .route("/api/v1/adapters/delete", post(delete_adapter))
        .route("/api/v1/adapters/download", post(download_adapter))
        .route(
            "/api/v1/models/prepare",
            post(prepare_model).delete(cancel_model_load),
        )
        .route(
            "/api/v1/models/loaded",
            get(loaded_model).delete(unload_model),
        )
        .route("/api/v1/models/placement", get(model_placement))
        .route("/v1/models", get(list_models))
        .route("/v1/embeddings", post(extensions::embed))
        // Computer Use can include several full desktop screenshots in one
        // trajectory. Axum's 2 MiB default rejects those before the runtime
        // ever sees them, despite the image-history limit being valid.
        .route(
            "/v1/chat/completions",
            post(chat_completions).layer(DefaultBodyLimit::max(70 * 1024 * 1024)),
        )
        // The audio arrives as base64 in JSON. A minute of 16 kHz dictation is
        // about 2.6 MB of it, over axum's 2 MiB default.
        .route(
            "/v1/audio/transcriptions",
            post(audio_transcriptions).layer(DefaultBodyLimit::max(TRANSCRIPTION_MAX_BYTES)),
        )
        .route(
            "/v1/audio/transcriptions/sessions",
            post(create_streaming_transcription),
        )
        .route(
            "/v1/audio/transcriptions/sessions/{id}/audio",
            post(upload_streaming_transcription)
                .layer(DefaultBodyLimit::max(STREAMING_TRANSCRIPTION_MAX_BYTES)),
        )
        .route(
            "/v1/audio/transcriptions/sessions/{id}/events",
            get(streaming_transcription_events),
        )
        .route("/v1/responses", post(responses))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    Router::new()
        .route("/health", get(health))
        .route(
            "/api/v1/auth/pairings/{id}/claim",
            post(claim_pairing_request),
        )
        .route(
            "/api/v1/auth/pairings/{id}/preview",
            post(preview_pairing_request),
        )
        .route("/api/v1/auth/pairing-code/start", post(start_pairing_code))
        .route(
            "/api/v1/auth/pairing-code/finish",
            post(finish_pairing_code),
        )
        .merge(protected)
        .with_state(state)
        .layer(
            CorsLayer::new()
                .allow_origin(origins)
                .allow_headers(Any)
                .allow_methods(Any),
        )
        .layer(TraceLayer::new_for_http())
}

/// Authenticated caller identity injected into every protected request.
///
/// Owner/bootstrap credentials keep their historical full access. Paired
/// clients carry the exact durable scopes granted during pairing.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub client_id: Option<String>,
    pub client_name: String,
    pub scopes: Vec<crate::client_auth::ClientScope>,
    /// The bootstrap/owner key rather than a paired device.
    pub owner: bool,
    /// The host user this caller is. Private data is looked up through it.
    pub user_id: String,
    /// The host's owner: may manage users and their devices.
    pub admin: bool,
    /// Whether this caller may use Computer Use here. A paired device may
    /// only when the admin allowed it for its user.
    pub computer_use: bool,
}

impl AuthContext {
    fn owner(name: impl Into<String>) -> Self {
        Self {
            client_id: None,
            client_name: name.into(),
            scopes: vec![
                crate::client_auth::ClientScope::Inference,
                crate::client_auth::ClientScope::Management,
                crate::client_auth::ClientScope::Agent,
            ],
            owner: true,
            user_id: crate::users::ADMIN_USER_ID.to_owned(),
            admin: true,
            computer_use: true,
        }
    }

    /// A paired device acting as its user. A member's device keeps the
    /// `agent` scope only while the admin allows Agent for that user.
    fn paired(client: crate::client_auth::ApiClient, user: &crate::users::User) -> Self {
        let mut scopes = client.scopes;
        if !user.is_admin() && !user.agent_allowed {
            scopes.retain(|scope| *scope != crate::client_auth::ClientScope::Agent);
        }
        Self {
            client_id: Some(client.id),
            client_name: client.name,
            scopes,
            owner: false,
            user_id: user.id.clone(),
            admin: user.is_admin(),
            computer_use: user.remote_computer_use,
        }
    }

    /// This caller's private data.
    fn store<'a>(&'a self, state: &'a AppState) -> crate::users::UserStore<'a> {
        state.db.user(&self.user_id)
    }

    pub fn has_scope(&self, scope: crate::client_auth::ClientScope) -> bool {
        self.owner || self.scopes.contains(&scope)
    }

    fn decision_actor_id(&self) -> &str {
        self.client_id.as_deref().unwrap_or("owner")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthRequirement {
    Public,
    Authenticated,
    Scoped(crate::client_auth::ClientScope),
}

/// Every API family gets one explicit trust class. Unknown protected paths fail
/// closed in middleware, and a source-level coverage test below keeps newly
/// registered routes from silently inheriting a permissive default.
fn auth_requirement(path: &str) -> Option<AuthRequirement> {
    use crate::client_auth::ClientScope::{Agent, Inference, Management};

    let ticketed_voice_stream = path
        .strip_prefix("/api/v1/voice/sessions/")
        .and_then(|tail| tail.strip_suffix("/stream"))
        .is_some_and(|session_id| !session_id.is_empty() && !session_id.contains('/'));
    if path == "/health"
        || ticketed_voice_stream
        || matches!(
            path,
            "/api/v1/auth/pairing-code/start" | "/api/v1/auth/pairing-code/finish"
        )
        || path
            .strip_prefix("/api/v1/auth/pairings/")
            .and_then(|tail| tail.split_once('/'))
            .is_some_and(|(id, action)| !id.is_empty() && matches!(action, "claim" | "preview"))
    {
        return Some(AuthRequirement::Public);
    }
    if matches!(
        path,
        "/api/v1/daemon/info" | "/api/v1/daemon/ping" | "/api/v1/auth/session"
    ) {
        return Some(AuthRequirement::Authenticated);
    }
    if path == "/api/v1/automations/access"
        || path.starts_with("/api/v1/automations/access/")
        || path == "/api/v1/voice/license-consent"
        || path == "/api/v1/voice/setup"
    {
        return Some(AuthRequirement::Scoped(Management));
    }
    if path.starts_with("/v1/")
        || [
            "/api/v1/automations",
            "/api/v1/capabilities",
            "/api/v1/conversations",
            "/api/v1/memories",
            "/api/v1/blobs",
            "/api/v1/generate",
            "/api/v1/voice",
            "/api/v1/tools",
            "/api/v1/queue",
        ]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
    {
        return Some(AuthRequirement::Scoped(Inference));
    }
    if matches!(
        path,
        "/api/v1/daemon/name"
            | "/api/v1/daemon/remote-access"
            | "/api/v1/daemon/local-api"
            | "/api/v1/daemon/re-pair"
    ) {
        return Some(AuthRequirement::Scoped(Management));
    }
    if path.starts_with("/api/v1/agent") || path.starts_with("/api/v1/computer") {
        return Some(AuthRequirement::Scoped(Agent));
    }
    if [
        "/api/v1/auth",
        "/api/v1/support",
        "/api/v1/huggingface",
        "/api/v1/knowledge",
        "/api/v1/remote",
        "/api/v1/engines",
        "/api/v1/runtime",
        "/api/v1/preferences",
        "/api/v1/hardware",
        "/api/v1/toolchain",
        "/api/v1/models",
        "/api/v1/recommendations",
        "/api/v1/adapters",
        "/api/v1/mcp",
        "/api/v1/skills",
        "/api/v1/runtimes",
    ]
    .iter()
    .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
    {
        return Some(AuthRequirement::Scoped(Management));
    }
    None
}

async fn voice_enabled(state: &AppState) -> bool {
    state
        .runtime
        .settings()
        .await
        .voice_enabled
        .unwrap_or(cfg!(feature = "voice"))
}

async fn voice_disabled_response(state: &AppState, is_voice_session_req: bool) -> Option<Response> {
    if is_voice_session_req && !voice_enabled(state).await {
        return Some(
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": { "message": "Voice is disabled. Enable it in Settings → Voice." } })),
            )
                .into_response(),
        );
    }
    None
}

/// Marks a request served as the owner only because "Require API key" is off
/// for this computer. Any local program can send one, so it gets the model and
/// nothing of the owner's: no memories, conversations or host tools.
#[derive(Clone, Copy)]
struct KeylessLoopback;

impl KeylessLoopback {
    fn restrict(request: &mut ChatCompletionRequest) {
        request.brazier_memory = None;
        request.builtin_tools = None;
        request.builtin_tool_names = None;
        request.brazier_mode = None;
    }
}

async fn require_auth(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let is_voice_session_req = request.uri().path().starts_with("/api/v1/voice/sessions")
        && request.method() != axum::http::Method::DELETE;
    let requirement = match auth_requirement(request.uri().path()) {
        Some(AuthRequirement::Public) => {
            if let Some(response) = voice_disabled_response(&state, is_voice_session_req).await {
                return response;
            }
            return next.run(request).await;
        }
        Some(requirement) => requirement,
        None => {
            tracing::error!(path = %request.uri().path(), "protected route has no auth scope");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": { "message": "This API route has no authorization policy." } })),
            )
                .into_response();
        }
    };

    let direct_no_key = request
        .extensions()
        .get::<crate::remote_access::NoKeyLoopback>()
        .is_some()
        && is_direct_loopback(
            &ClientAddr(peer_addr(request.extensions())),
            request.headers(),
        );
    if state.api_keys.is_empty() || direct_no_key {
        if let Some(response) = voice_disabled_response(&state, is_voice_session_req).await {
            return response;
        }
        if direct_no_key {
            request.extensions_mut().insert(KeylessLoopback);
        }
        request
            .extensions_mut()
            .insert(AuthContext::owner("authentication disabled"));
        return next.run(request).await;
    }
    let supplied = request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    use subtle::{Choice, ConstantTimeEq};
    let owner_matched = match supplied {
        Some(key_bytes) => {
            let peer = ClientAddr(peer_addr(request.extensions()));
            state
                .api_keys
                .iter()
                .chain(
                    state
                        .desktop_api_key
                        .iter()
                        .filter(|_| is_direct_loopback(&peer, request.headers())),
                )
                .map(|expected| expected.as_bytes().ct_eq(key_bytes.as_bytes()))
                .fold(Choice::from(0), |acc, eq| acc | eq)
        }
        None => Choice::from(0),
    };
    let context = if bool::from(owner_matched) {
        Some((AuthContext::owner("owner"), false))
    } else if let Some(api_key) = supplied {
        match paired_auth_context(&state.db, api_key).await {
            Ok(context) => context,
            Err(error) => {
                tracing::error!(%error, "client credential lookup failed");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": { "message": "Authentication could not be checked." } })),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    let Some((context, paired_device)) = context else {
        let (code, message, advice) = if supplied.is_some() {
            (
                "access_revoked",
                "This device key is not valid on this host, or it has been revoked.",
                "Ask the host to pair this device again, or select a valid connection profile.",
            )
        } else {
            (
                "authentication_required",
                "A valid API key is required.",
                "Add the host's API key or pair this device.",
            )
        };
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": {
                    "code": code,
                    "message": message,
                    "advice": advice,
                }
            })),
        )
            .into_response();
    };
    let requirement = if request.uri().path() == "/api/v1/models/loaded"
        && request.method() == axum::http::Method::GET
    {
        AuthRequirement::Scoped(crate::client_auth::ClientScope::Inference)
    } else {
        requirement
    };
    if let AuthRequirement::Scoped(scope) = requirement
        && !context.has_scope(scope)
    {
        let allowed: Vec<&str> = context.scopes.iter().map(|scope| scope.as_str()).collect();
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": {
                    "code": "forbidden_scope",
                    "message": format!("This client does not have the {} scope.", scope.as_str()),
                    "advice": "Ask the host for an invite that includes this scope, or use the host's desktop app.",
                    "details": {
                        "required_scope": scope.as_str(),
                        "allowed_scopes": allowed,
                    }
                }
            })),
        )
            .into_response();
    }
    if let Some(response) = voice_disabled_response(&state, is_voice_session_req).await {
        return response;
    }
    if request.uri().path().starts_with("/api/v1/computer") && !context.computer_use {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": {
                    "code": "remote_computer_use_off",
                    "message": "Remote computer use is off for your user on this host. Its owner can turn it on under Users.",
                    "advice": "Ask the host owner to allow remote computer use for your user."
                }
            })),
        )
            .into_response();
    }
    if !paired_device
        && let Some(ConnectInfo(connection)) = request
            .extensions()
            .get::<ConnectInfo<crate::tls::Connection>>()
        && let Some(shared) = request
            .extensions()
            .get::<Arc<crate::remote_access::SharedApi>>()
        && !shared.authorize(
            connection,
            is_direct_loopback(&ClientAddr(Some(connection.addr)), request.headers()),
        )
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let permit = context.client_id.as_deref().and_then(|id| {
        let is_self_revocation = (request.method() == axum::http::Method::DELETE
            && request.uri().path().strip_prefix("/api/v1/auth/clients/") == Some(id))
            || (matches!(
                *request.method(),
                axum::http::Method::DELETE | axum::http::Method::POST
            ) && request
                .uri()
                .path()
                .strip_prefix("/api/v1/auth/users/")
                .and_then(|rest| rest.strip_suffix("/devices"))
                == Some(context.user_id.as_str()));
        (!is_self_revocation).then(|| state.client_requests.register(id))
    });
    if let Some(id) = context.client_id.as_deref()
        && !state.db.api_client_is_active(id).await.unwrap_or(false)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    request.extensions_mut().insert(context);
    if let Some(mut permit) = permit {
        tokio::select! {
            biased;
            _ = permit.cancelled() => StatusCode::UNAUTHORIZED.into_response(),
            response = next.run(request) => permit.protect(response),
        }
    } else {
        next.run(request).await
    }
}

/// The device a paired credential belongs to, as its user. A device whose
/// user is gone does not authenticate.
async fn paired_auth_context(
    db: &crate::db::Database,
    api_key: &str,
) -> anyhow::Result<Option<(AuthContext, bool)>> {
    let Some(client) = db.authenticate_api_client(api_key).await? else {
        return Ok(None);
    };
    let Some(user) = db.get_user(&client.user_id).await? else {
        return Ok(None);
    };
    let is_device = !client.is_app_key();
    Ok(Some((AuthContext::paired(client, &user), is_device)))
}

/// The user a session's stored owner stands for. Sessions record the device
/// that started them (or `owner` for the bootstrap key); they belong to that
/// device's user, so the same person's other devices share them.
async fn principal_user_id(db: &crate::db::Database, principal: &str) -> Option<String> {
    if principal == "owner" {
        return Some(crate::users::ADMIN_USER_ID.to_owned());
    }
    db.api_client_user_id(principal).await.ok().flatten()
}

/// Whether a session started by `principal` belongs to the caller's user.
async fn owns_principal(state: &AppState, auth: &AuthContext, principal: &str) -> bool {
    auth.decision_actor_id() == principal
        || principal_user_id(&state.db, principal).await.as_deref() == Some(&auth.user_id)
}

/// Shown wherever a client can give a member's device the `agent` scope.
const AGENT_ACCESS_WARNING: &str = "Agent and Computer Use run as this host's own account. \
     A user who can use them can read and change this computer's files and run commands on it, \
     including other users' data stored here. Turn this on only for people you would hand this \
     computer to.";

fn user_json(user: &crate::users::User) -> Value {
    json!({
        "id": user.id,
        "name": user.name,
        "role": user.role,
        "agent_allowed": user.is_admin() || user.agent_allowed,
        "remote_computer_use": user.remote_computer_use,
    })
}

/// Warnings a client must show before an invite with these scopes is shared
/// or accepted.
fn pairing_warnings(
    user: &crate::users::User,
    scopes: &[crate::client_auth::ClientScope],
) -> Vec<Value> {
    if !user.is_admin() && scopes.contains(&crate::client_auth::ClientScope::Agent) {
        vec![json!({ "code": "agent_host_access", "message": AGENT_ACCESS_WARNING })]
    } else {
        Vec::new()
    }
}

fn scope_names(scopes: &[crate::client_auth::ClientScope]) -> Vec<&'static str> {
    scopes.iter().map(|scope| scope.as_str()).collect()
}

fn scope_description(scope: crate::client_auth::ClientScope) -> &'static str {
    match scope {
        crate::client_auth::ClientScope::Inference => {
            "Chat, voice, generate, memories and conversations for this user."
        }
        crate::client_auth::ClientScope::Management => {
            "Manage this host's models, runtimes, settings and devices."
        }
        crate::client_auth::ClientScope::Agent => {
            "Run Agent mode and Computer Use on this host, including host files and commands."
        }
    }
}

/// What a device with these scopes will be able to see and do on this host.
fn pairing_data_scope(
    user: &crate::users::User,
    scopes: &[crate::client_auth::ClientScope],
) -> Value {
    let scopes: Vec<Value> = scopes
        .iter()
        .map(|scope| {
            json!({
                "scope": scope.as_str(),
                "summary": scope_description(*scope),
            })
        })
        .collect();
    json!({
        "user_id": user.id,
        "user_name": user.name,
        "role": user.role,
        "private_to_user": true,
        "shares_user_data_with_other_devices": true,
        "includes_user_data": true,
        "can_read_other_users_data": false,
        "host_computer_access": !user.is_admin()
            && scopes.iter().any(|entry| entry["scope"] == "agent"),
        "summary": format!(
            "This device belongs to {} and sees that user's conversations, memories, generations and agent sessions on this host — not other users' data.",
            user.name
        ),
        "scopes": scopes,
    })
}

/// A best-effort preview of how another device might reach this host's network
/// listener, so an invite screen can warn before the invite is shared.
async fn preview_reachability(state: &AppState) -> Value {
    let (listener_available, listening, port, certificate_sha256) =
        match crate::remote_access::controller() {
            Some(controller) => {
                let status = controller.status().await;
                (
                    true,
                    status.listening,
                    status.port,
                    status.tls_certificate_sha256,
                )
            }
            // Started with its own network listener, as a service is.
            None => match state.pairing_codes.served().await {
                Some((port, sha256)) => (true, true, Some(port), Some(sha256)),
                None => (false, false, None, None),
            },
        };
    let port = port.unwrap_or(crate::remote_access::DEFAULT_PORT);
    let addresses: Vec<Value> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| !interface.is_loopback() && interface.is_oper_up())
        .filter_map(|interface| match interface.ip() {
            std::net::IpAddr::V4(ip) => Some((ip, interface.name)),
            _ => None,
        })
        .filter(|(ip, _)| ip.is_private() || ip.octets()[0] == 100)
        .map(|(ip, name)| {
            let octets = ip.octets();
            let scope = if (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || name.to_ascii_lowercase().starts_with("tailscale")
            {
                "tailscale"
            } else {
                "lan"
            };
            json!({
                "address": ip.to_string(),
                "scope": scope,
                "interface": name,
                "url": (listening || listener_available)
                    .then(|| format!("https://{ip}:{port}")),
            })
        })
        .collect();
    let has_lan = addresses.iter().any(|entry| entry["scope"] == "lan");
    let has_tailscale = addresses.iter().any(|entry| entry["scope"] == "tailscale");
    let advice = if !listener_available {
        "This daemon was not started by the desktop app, so it cannot open the remote-access listener itself. Use a trusted HTTPS proxy or launch with remote access before sharing this invite."
    } else if !listening {
        "Remote access is not listening right now. Enable it on the host before another device tries to claim this invite."
    } else if !has_lan && !has_tailscale {
        "No LAN or Tailscale address was detected. Another device may need a tunnel or forwarded address to reach this host."
    } else {
        "Use an advertised HTTPS address and confirm the host's certificate fingerprint / identity when the other device joins."
    };
    json!({
        "listener_available": listener_available,
        "listening": listening,
        "port": port,
        "tls_certificate_sha256": certificate_sha256,
        "addresses": addresses,
        "has_lan_address": has_lan,
        "has_tailscale_address": has_tailscale,
        "advice": advice,
    })
}

async fn host_access_json(
    state: &AppState,
    auth: &AuthContext,
    user: &crate::users::User,
) -> Value {
    let client = if let Some(id) = auth.client_id.as_deref() {
        state.db.api_client(id).await.ok().flatten()
    } else {
        None
    };
    let device_kind = if auth.owner {
        "bootstrap"
    } else if client.as_ref().is_some_and(|client| client.is_app_key()) {
        "app_key"
    } else {
        "device"
    };
    let scopes = if auth.owner {
        vec![
            crate::client_auth::ClientScope::Inference,
            crate::client_auth::ClientScope::Management,
            crate::client_auth::ClientScope::Agent,
        ]
    } else {
        auth.scopes.clone()
    };
    let allowed_scopes = scope_names(&scopes);
    let can_manage = auth.has_scope(crate::client_auth::ClientScope::Management);
    let can_use_agent = auth.has_scope(crate::client_auth::ClientScope::Agent);
    let mut warnings: Vec<Value> = Vec::new();
    if !user.is_admin() && user.agent_allowed && can_use_agent {
        warnings.push(json!({ "code": "agent_host_access", "message": AGENT_ACCESS_WARNING }));
    }
    if !can_manage {
        warnings.push(json!({
            "code": "management_restricted",
            "message": "This device can chat and use allowed data, but cannot manage host settings, runtimes or devices.",
        }));
    }
    if user.is_admin() && !auth.owner && !can_manage {
        warnings.push(json!({
            "code": "admin_scope_missing",
            "message": "This user is the host owner, but this device was not granted the management scope.",
        }));
    }
    json!({
        "can_manage": can_manage,
        "can_administer_users": auth.admin,
        "can_use_agent": can_use_agent,
        "can_use_computer": auth.computer_use && can_use_agent,
        "owner": auth.owner,
        "admin": auth.admin,
        "role": user.role,
        "allowed_scopes": allowed_scopes,
        "scopes": allowed_scopes,
        "membership": {
            "user_id": user.id,
            "user_name": user.name,
            "role": user.role,
            "is_admin": user.is_admin(),
            "is_member": !user.is_admin(),
            "agent_allowed": user.is_admin() || user.agent_allowed,
            "remote_computer_use": user.remote_computer_use,
        },
        "device": {
            "id": auth.client_id,
            "name": auth.client_name,
            "kind": device_kind,
            "is_paired_device": auth.client_id.is_some() && device_kind == "device",
            "is_bootstrap": auth.owner,
            "scopes": allowed_scopes,
        },
        "principal": {
            "kind": device_kind,
            "id": auth.client_id.as_deref().unwrap_or("owner"),
            "name": auth.client_name,
            "user_id": user.id,
            "user_name": user.name,
            "owner": auth.owner,
        },
        "data_scope": {
            "user_id": user.id,
            "user_name": user.name,
            "private_to_user": true,
            "shares_with_other_devices": true,
            "description": format!(
                "Data shown to this device belongs to {} on this host: conversations, memories, generations, files, computer sessions and, when allowed, agent sessions.",
                user.name
            ),
        },
        "warnings": warnings,
    })
}

fn host_computer_name() -> String {
    static CACHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            let from_command = brazier_protocol::desktop::background_command("hostname")
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .filter(|name| !name.is_empty());
            from_command
                .or_else(|| {
                    std::env::var("COMPUTERNAME")
                        .ok()
                        .or_else(|| std::env::var("HOSTNAME").ok())
                        .map(|name| name.trim().to_owned())
                        .filter(|name| !name.is_empty())
                })
                .unwrap_or_else(|| "Brazier daemon".to_owned())
        })
        .clone()
}

fn require_admin(auth: &AuthContext) -> ApiResult<()> {
    if auth.admin {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "Only the host's owner can manage users and other people's devices.",
        ))
    }
}

async fn user_or_not_found(state: &AppState, id: &str) -> ApiResult<crate::users::User> {
    state
        .db
        .get_user(id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("user does not exist"))
}

static DAEMON_BOOT_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static DAEMON_STARTED_AT_MS: std::sync::OnceLock<i64> = std::sync::OnceLock::new();

pub(crate) fn daemon_boot_id() -> &'static str {
    DAEMON_BOOT_ID.get_or_init(|| uuid::Uuid::new_v4().to_string())
}

pub(crate) fn daemon_started_at_ms() -> i64 {
    *DAEMON_STARTED_AT_MS.get_or_init(brazier_storage::automation_store::now_ms)
}

fn daemon_uptime_ms() -> i64 {
    brazier_storage::automation_store::now_ms().saturating_sub(daemon_started_at_ms())
}

/// Unauthenticated liveness probe. Loopback callers also get the build version,
/// engine and boot id; a remote peer (`--allow-insecure-remote`) gets status only,
/// so the network cannot fingerprint the exact build or watch restarts.
async fn health(
    State(state): State<AppState>,
    client: ClientAddr,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    state.db.ping().await.map_err(ApiError::internal)?;
    if !is_direct_loopback(&client, &headers) {
        return Ok(Json(json!({ "status": "healthy", "database": "ok" })));
    }
    Ok(Json(json!({
        "status": "healthy",
        "engine": state.runtime.id(),
        "version": env!("CARGO_PKG_VERSION"),
        "database": "ok",
        "boot_id": daemon_boot_id(),
    })))
}

#[derive(Debug, Deserialize)]
struct CreatePairingRequest {
    #[serde(default)]
    client_name: String,
    scopes: Vec<crate::client_auth::ClientScope>,
    #[serde(default)]
    ttl_seconds: Option<u64>,
    /// The user the device will belong to. Defaults to the caller's own user;
    /// only the host's owner may name another.
    #[serde(default)]
    user_id: Option<String>,
}

/// Begin an operator-authorized pairing. The code is returned only here; list
/// responses contain non-secret state so they remain safe to revisit.
async fn create_pairing_request(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreatePairingRequest>,
) -> ApiResult<impl IntoResponse> {
    if !auth.owner
        && request
            .scopes
            .iter()
            .copied()
            .any(|scope| !auth.has_scope(scope))
    {
        return Err(ApiError::forbidden(
            "A paired client can grant only scopes it already holds.",
        ));
    }
    let user_id = request.user_id.as_deref().unwrap_or(&auth.user_id);
    if user_id != auth.user_id {
        require_admin(&auth)?;
    }
    let user = user_or_not_found(&state, user_id).await?;
    if !user.is_admin()
        && !user.agent_allowed
        && request
            .scopes
            .contains(&crate::client_auth::ClientScope::Agent)
    {
        return Err(ApiError::bad_request(format!(
            "Agent is turned off for {}. Allow it for that user before inviting a device with \
             the agent scope.",
            user.name
        )));
    }
    let created = state
        .db
        .create_pairing_request_for(
            &user.id,
            &request.client_name,
            &request.scopes,
            request
                .ttl_seconds
                .unwrap_or(crate::client_auth::DEFAULT_PAIRING_TTL_SECONDS),
        )
        .await
        .map_err(ApiError::bad_request)?;
    let reachability = preview_reachability(&state).await;
    // Typed codes prove this host's own certificate, so they need a listener
    // that serves it. A device behind a proxy uses the full invitation.
    let short_code = match reachability["listening"] == true {
        true => state.pairing_codes.issue(
            &created.request.id,
            &created.code,
            created.request.expires_at,
        ),
        false => None,
    };
    Ok(pairing_response(json!({
        "pairing": created.request,
        "code": created.code,
        "short_code": short_code.map(|code| code.to_string()),
        "user": user_json(&user),
        "data_scope": pairing_data_scope(&user, &created.request.scopes),
        "warnings": pairing_warnings(&user, &created.request.scopes),
        "preview_reachability": reachability,
        "previewReachability": reachability,
    })))
}

/// The owner sees every invite; anyone else sees their own user's.
async fn list_pairing_requests(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let mut requests = state
        .db
        .list_pairing_requests()
        .await
        .map_err(ApiError::internal)?;
    if !auth.admin {
        requests.retain(|request| request.user_id == auth.user_id);
    }
    Ok(Json(json!({ "data": requests })))
}

async fn cancel_pairing_request(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let visible = match state
        .db
        .pairing_request(&id)
        .await
        .map_err(ApiError::internal)?
    {
        Some(request) => auth.admin || request.user_id == auth.user_id,
        None => false,
    };
    if !visible
        || !state
            .db
            .cancel_pairing_request(&id)
            .await
            .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found(
            "pairing request does not exist or is no longer pending",
        ));
    }
    state.pairing_codes.forget(&id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ClaimPairingRequest {
    code: String,
    expected_daemon_instance_id: Option<String>,
    #[serde(default)]
    client_name: Option<String>,
}

const PAIRING_ORIGIN_PROBE_ID: &str = "00000000-0000-0000-0000-000000000000";

fn pairing_error(error: anyhow::Error) -> ApiError {
    if error.is::<crate::client_auth::PairingUnavailable>() {
        ApiError::bad_request(error)
    } else {
        ApiError::internal(error)
    }
}

fn pairing_response(value: Value) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "no-store")], Json(value))
}

async fn preview_pairing_request(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<ClaimPairingRequest>,
) -> ApiResult<impl IntoResponse> {
    if id == PAIRING_ORIGIN_PROBE_ID && request.code.is_empty() {
        let identity = state
            .db
            .daemon_identity(None)
            .await
            .map_err(ApiError::internal)?;
        return Ok(pairing_response(json!({
            "instance_id": identity.instance_id,
        })));
    }
    let pairing = state
        .db
        .preview_pairing_request(&id, &request.code)
        .await
        .map_err(pairing_error)?;
    let daemon = state
        .db
        .daemon_identity(None)
        .await
        .map_err(ApiError::internal)?;
    // Enough for the receiving device to say "Joining <host> as <user>".
    let user = user_or_not_found(&state, &pairing.user_id).await?;
    let reachability = preview_reachability(&state).await;
    Ok(pairing_response(json!({
        "pairing": pairing,
        "daemon": {
            "instance_id": daemon.instance_id,
            "display_name": daemon.display_name,
        },
        "user": {
            "id": user.id,
            "name": user.name,
            "role": user.role,
        },
        "data_scope": pairing_data_scope(&user, &pairing.scopes),
        "warnings": pairing_warnings(&user, &pairing.scopes),
        "preview_reachability": reachability,
        "previewReachability": reachability,
    })))
}

#[derive(Deserialize)]
struct StartPairingCode {
    slot: u8,
    message: String,
}

#[derive(Deserialize)]
struct FinishPairingCode {
    exchange: String,
    proof: String,
}

fn pairing_code_refused() -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        "pairing_code_refused",
        "That code was not accepted. Check the digits, or create a new invitation on the host.",
        Value::Null,
    )
}

/// Refused before a guess is spent, so strangers cannot use a code up either.
fn require_nearby_device(client: &ClientAddr, headers: &HeaderMap) -> ApiResult<()> {
    if client
        .0
        .is_some_and(|peer| crate::pairing_codes::may_try(peer.ip()))
        && !is_forwarded(headers)
    {
        return Ok(());
    }
    Err(ApiError::coded(
        StatusCode::FORBIDDEN,
        "pairing_code_not_nearby",
        "Typed codes work only on the same network or over Tailscale. Use the full invitation instead.",
        Value::Null,
    ))
}

/// First half of exchanging a short typed code for its invitation. Public like
/// the claim: the code is the authority, and each call spends one of its few
/// guesses.
async fn start_pairing_code(
    State(state): State<AppState>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(request): Json<StartPairingCode>,
) -> ApiResult<impl IntoResponse> {
    require_nearby_device(&client, &headers)?;
    let (_, certificate) = state
        .pairing_codes
        .served()
        .await
        .ok_or_else(pairing_code_refused)?;
    let (exchange, message) = state
        .pairing_codes
        .begin(request.slot, &request.message, &certificate)
        .ok_or_else(pairing_code_refused)?;
    Ok(pairing_response(
        json!({ "exchange": exchange, "message": message }),
    ))
}

/// Second half: the device's proof buys the full invitation, which it then
/// previews and claims as if it had been scanned.
async fn finish_pairing_code(
    State(state): State<AppState>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(request): Json<FinishPairingCode>,
) -> ApiResult<impl IntoResponse> {
    require_nearby_device(&client, &headers)?;
    let (proof, invitation) = state
        .pairing_codes
        .finish(&request.exchange, &request.proof)
        .ok_or_else(pairing_code_refused)?;
    let pairing = state
        .db
        .pairing_request(&invitation.pairing_id)
        .await
        .map_err(ApiError::internal)?
        .filter(|pairing| pairing.consumed_at.is_none())
        .ok_or_else(pairing_code_refused)?;
    Ok(pairing_response(json!({
        "proof": proof,
        "pairing_id": pairing.id,
        "code": invitation.invite_code,
        "scopes": pairing.scopes,
        "expires_at": pairing.expires_at,
    })))
}

/// The pairing code itself is the temporary authority for this public route.
/// It is high entropy, attempt-bounded, expiring, and atomically single-use.
async fn claim_pairing_request(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<ClaimPairingRequest>,
) -> ApiResult<impl IntoResponse> {
    if let Some(name) = request
        .client_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        crate::client_auth::valid_client_name(name).map_err(ApiError::bad_request)?;
    }
    if let Some(expected) = request.expected_daemon_instance_id {
        let daemon = state
            .db
            .daemon_identity(None)
            .await
            .map_err(ApiError::internal)?;
        if daemon.instance_id != expected {
            return Err(ApiError::conflict(
                "the host identity no longer matches the pairing preview; ask the host for a new invite",
            ));
        }
    }
    let issued = state
        .db
        .claim_pairing_request_named(&id, &request.code, request.client_name.as_deref())
        .await
        .map_err(pairing_error)?;
    state.pairing_codes.forget(&id);
    let user = user_or_not_found(&state, &issued.client.user_id).await?;
    Ok(pairing_response(json!({
        "client": issued.client,
        "api_key": issued.api_key,
        "user": {
            "id": user.id,
            "name": user.name,
            "role": user.role,
        },
    })))
}

/// The owner sees every device; anyone else sees their own user's.
async fn list_api_clients(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let mut clients = state
        .db
        .list_api_clients()
        .await
        .map_err(ApiError::internal)?;
    if !auth.admin {
        clients.retain(|client| client.user_id == auth.user_id);
    }
    Ok(Json(json!({ "data": clients })))
}

#[derive(Deserialize)]
struct CreateAppKey {
    name: String,
}

async fn create_app_key(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(body): Json<CreateAppKey>,
) -> ApiResult<impl IntoResponse> {
    require_local_control(
        &state,
        &auth,
        &headers,
        is_direct_loopback(&client, &headers),
    )?;
    let issued = state
        .db
        .create_app_key(&body.name)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(pairing_response(
        json!({"client": issued.client, "api_key": issued.api_key}),
    ))
}

async fn revoke_api_client(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let visible = auth.admin
        || state
            .db
            .api_client_user_id(&id)
            .await
            .map_err(ApiError::internal)?
            .as_deref()
            == Some(&auth.user_id);
    if !visible
        || !state
            .db
            .revoke_api_client(&id)
            .await
            .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found(
            "client does not exist or is already revoked",
        ));
    }
    crate::disconnect_revoked_clients(&state.client_requests, &state.runtime, &[id]).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The host's users, for the owner. Each carries how many devices it has.
async fn list_users(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    require_admin(&auth)?;
    let users = state.db.list_users().await.map_err(ApiError::internal)?;
    let clients = state
        .db
        .list_api_clients()
        .await
        .map_err(ApiError::internal)?;
    let data: Vec<Value> = users
        .iter()
        .map(|user| {
            let mut entry = user_json(user);
            entry["created_at"] = json!(user.created_at);
            entry["device_count"] = json!(
                clients
                    .iter()
                    .filter(|client| client.user_id == user.id && client.revoked_at.is_none())
                    .count()
            );
            entry
        })
        .collect();
    Ok(Json(json!({
        "data": data,
        "agent_access_warning": AGENT_ACCESS_WARNING,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateUserRequest {
    name: String,
    /// Off unless asked for: see [`AGENT_ACCESS_WARNING`].
    #[serde(default)]
    agent_allowed: bool,
}

fn user_change_error(error: anyhow::Error) -> ApiError {
    if error.is::<crate::users::UserNotFound>() {
        ApiError::not_found(error)
    } else {
        ApiError::bad_request(error)
    }
}

fn user_response(user: &crate::users::User) -> Value {
    let mut body = user_json(user);
    body["created_at"] = json!(user.created_at);
    body["warnings"] = if !user.is_admin() && user.agent_allowed {
        json!([{ "code": "agent_host_access", "message": AGENT_ACCESS_WARNING }])
    } else {
        json!([])
    };
    body
}

async fn create_user(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateUserRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_admin(&auth)?;
    let user = state
        .db
        .create_user(&request.name, request.agent_allowed)
        .await
        .map_err(user_change_error)?;
    Ok((StatusCode::CREATED, Json(user_response(&user))))
}

#[derive(Debug, Deserialize)]
struct UpdateUserRequest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    agent_allowed: Option<bool>,
    #[serde(default)]
    remote_computer_use: Option<bool>,
}

/// Rename a user, allow or stop Agent for a member, or allow or stop Computer
/// Use from a user's paired devices. Either stop applies on the next request.
async fn update_user(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<UpdateUserRequest>,
) -> ApiResult<Json<Value>> {
    require_admin(&auth)?;
    let mut user = state
        .db
        .update_user(&id, request.name.as_deref(), request.agent_allowed)
        .await
        .map_err(user_change_error)?;
    if let Some(allowed) = request.remote_computer_use {
        user = state
            .db
            .set_remote_computer_use(&id, allowed)
            .await
            .map_err(user_change_error)?;
    }
    Ok(Json(user_response(&user)))
}

/// Revoke every device paired to one user without deleting their data.
async fn revoke_user_devices(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !auth.admin && auth.user_id != id {
        return Err(ApiError::forbidden(
            "Only the host's owner can revoke another user's devices.",
        ));
    }
    let _ = user_or_not_found(&state, &id).await?;
    let clients = state
        .db
        .list_api_clients()
        .await
        .map_err(ApiError::internal)?;
    let mut revoked = Vec::new();
    for client in clients
        .into_iter()
        .filter(|client| client.user_id == id && client.revoked_at.is_none())
    {
        if state
            .db
            .revoke_api_client(&client.id)
            .await
            .map_err(ApiError::internal)?
        {
            revoked.push(client.id);
        }
    }
    if !revoked.is_empty() {
        crate::disconnect_revoked_clients(&state.client_requests, &state.runtime, &revoked).await;
    }
    Ok(Json(json!({
        "user_id": id,
        "revoked": revoked.len(),
        "device_ids": revoked,
    })))
}

/// Remove a member: their devices stop working at once, and their
/// conversations, memories, generations, agent sessions and files they alone
/// held are deleted. Nothing of theirs is shown to the owner on the way.
async fn delete_user(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&auth)?;
    let user = user_or_not_found(&state, &id).await?;
    if user.is_admin() {
        return Err(ApiError::bad_request("The host's owner cannot be removed."));
    }
    let clients: Vec<String> = state
        .db
        .list_api_clients()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .filter(|client| client.user_id == id)
        .map(|client| client.id)
        .collect();
    // Live work first, while its owner can still be told apart.
    let voice = state.runtime.voice_state().await;
    if let Some(session) = voice.sessions.active_session().await
        && clients
            .iter()
            .any(|client| client == session.owner_client_id())
        && let Err(error) = voice.sessions.end_session(&session.id).await
    {
        tracing::warn!(%error, "could not stop a removed user's voice session");
    }
    for session in state.computer_broker.list_sessions().await {
        if clients.contains(&session.owner_client_id)
            && let Err(error) = state.computer_broker.delete_session(&session.id).await
        {
            tracing::warn!(%error, "could not remove a removed user's computer session");
        }
    }
    let sessions = state
        .db
        .list_agent_sessions_of(&id)
        .await
        .map_err(ApiError::internal)?;
    for session in &sessions {
        state
            .agent_broker
            .terminate_session_processes(&session.id)
            .await;
        // A subagent shares its parent's worktree; the parent's removal covers it.
        if !is_subagent_session(session.runtime_metadata.as_ref())
            && let Some(worktree) =
                crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref())
            && let Err(error) = crate::agent_worktree::remove_worktree(&worktree, true).await
        {
            tracing::warn!(%error, "could not remove a removed user's agent worktree");
        }
    }
    let deleting_blobs = BLOB_REFERENCES.write().await;
    let removed = state.db.delete_user(&id).await.map_err(user_change_error)?;
    for client in &clients {
        state.client_requests.cancel(client);
    }
    // Their queued generations never start; one that is running stops, and
    // what it would have saved is dropped when it ends.
    state.gpu_queue.stop_waiting(&id);
    if state.gpu_queue.active_user().as_deref() == Some(id.as_str()) {
        sdcpp::cancel_active_generation();
    }
    let data_dir = state.data_dir.clone();
    let user_id = id.clone();
    let mut blobs = removed.orphaned_blobs.clone();
    let generated =
        tokio::task::spawn_blocking(move || generation_log::delete_user(&data_dir, &user_id))
            .await
            .map_err(ApiError::internal)?
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "could not clear a removed user's generation history");
                Vec::new()
            });
    for sha256 in generated {
        if !blobs.contains(&sha256) {
            blobs.push(sha256);
        }
    }
    for sha256 in &blobs {
        remove_unheld_blob(&state, sha256).await;
    }
    drop(deleting_blobs);
    // Long tool output the sessions kept as files; their records are gone.
    let artifacts = state.data_dir.join("agent").join("artifacts");
    for path in removed.artifact_paths {
        let path = PathBuf::from(path);
        if path.parent() == Some(artifacts.as_path()) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
    state.agent_broker.notify_approvals();
    Ok(Json(json!({ "deleted": true })))
}

/// The small, authenticated handshake a remote desktop client needs before it
/// assumes a daemon speaks its management API. Keep this independent from the
/// much larger capabilities response: compatibility must be checkable even
/// while model discovery is slow or a remote engine is unavailable.
#[derive(Debug, Deserialize)]
struct SetRemoteAccess {
    enabled: bool,
    #[serde(default)]
    port: Option<i64>,
}

fn validate_port_value(port: Option<i64>, context: &str) -> ApiResult<Option<u16>> {
    match port {
        None => Ok(None),
        Some(value) if (1..=65535).contains(&value) => Ok(Some(value as u16)),
        Some(value) => Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_port",
            format!("{context}: port must be a whole number between 1 and 65535 (got {value})."),
            json!({ "field": "port", "min": 1, "max": 65535, "got": value }),
        )),
    }
}

/// Whether other devices can reach this daemon for pairing.
async fn remote_access_status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    if !auth.owner {
        return Err(ApiError::forbidden(
            "only the host can change remote access",
        ));
    }
    let status = match crate::remote_access::controller() {
        Some(controller) => {
            let mut status = json!(controller.status().await);
            status["local_api_port"] = json!(controller.loopback_port().await);
            status["openai_server"] = json!(
                controller
                    .server_settings(&state.db)
                    .await
                    .map_err(ApiError::from_anyhow)?
            );
            status["paired_remote_access"] = json!(
                status["listening"] == true
                    && crate::remote_access::still_needed(&state.db)
                        .await
                        .map_err(ApiError::from_anyhow)?
            );
            status
        }
        None => json!({ "enabled": false, "listening": false, "port": null,
                        "tls_certificate_sha256": null, "managed_by_launcher": true }),
    };
    Ok(Json(status))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyLocalApi {
    port: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerLocalApiWire {
    enabled: bool,
    localhost_only: bool,
    require_api_key: bool,
    port: i64,
    #[serde(default)]
    allow_insecure_remote: bool,
}

async fn set_local_api(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    require_local_control(&state, &auth, &headers, client_is_loopback(&client))?;
    let looks_like_server = body.as_object().is_some_and(|map| {
        map.contains_key("enabled")
            || map.contains_key("localhost_only")
            || map.contains_key("require_api_key")
            || map.contains_key("allow_insecure_remote")
    });
    if looks_like_server {
        let wire: ServerLocalApiWire =
            serde_json::from_value(body).map_err(ApiError::bad_request)?;
        let port = validate_port_value(Some(wire.port), "Local API settings")?
            .expect("some port validated");
        let controller = crate::remote_access::controller()
            .ok_or_else(|| ApiError::conflict("local API requires the desktop daemon"))?;
        let settings = crate::remote_access::OpenAiServer {
            enabled: wire.enabled,
            localhost_only: wire.localhost_only,
            require_api_key: wire.require_api_key,
            port,
            allow_insecure_remote: wire.allow_insecure_remote,
        };
        controller
            .configure_server(&state.db, settings)
            .await
            .map_err(|error| ApiError::conflict(format!("{error:#}")))?;
    } else {
        let legacy: LegacyLocalApi = serde_json::from_value(body).map_err(ApiError::bad_request)?;
        let port = validate_port_value(legacy.port, "Local API settings")?;
        let controller = crate::remote_access::controller()
            .ok_or_else(|| ApiError::conflict("local API requires the desktop daemon"))?;
        controller
            .set_loopback(&state.db, port)
            .await
            .map_err(|error| ApiError::conflict(format!("{error:#}")))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Opens or closes the HTTPS listener for other devices without a restart.
async fn set_remote_access(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(body): Json<SetRemoteAccess>,
) -> ApiResult<Json<Value>> {
    require_local_control(&state, &auth, &headers, client_is_loopback(&client))?;
    let port = validate_port_value(body.port, "Remote access")?;
    let controller = crate::remote_access::controller().ok_or_else(|| {
        ApiError::conflict("this daemon's network listener is managed by how it was launched")
    })?;
    let status = if body.enabled {
        controller.enable_from_connections(port).await
    } else {
        state.pairing_codes.forget_all();
        controller.disable_from_connections(&state.db).await
    }
    .map_err(|error| ApiError::conflict(format!("{error:#}")))?;
    Ok(Json(json!(status)))
}

async fn repair_devices(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    require_local_control(
        &state,
        &auth,
        &headers,
        is_direct_loopback(&client, &headers),
    )?;
    let controller = crate::remote_access::controller()
        .ok_or_else(|| ApiError::conflict("re-pairing requires the desktop daemon"))?;
    controller
        .repair(&state.db, &state.client_requests, &state.runtime)
        .await
        .map_err(|error| ApiError::conflict(format!("{error:#}")))?;
    state.pairing_codes.forget_all();
    Ok(StatusCode::NO_CONTENT)
}

async fn daemon_info(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let identity = state
        .db
        .daemon_identity(None)
        .await
        .map_err(ApiError::internal)?;
    let user = user_or_not_found(&state, &auth.user_id).await?;
    let access = host_access_json(&state, &auth, &user).await;
    Ok(Json(json!({
        "product": "brazier",
        "version": env!("CARGO_PKG_VERSION"),
        "boot_id": daemon_boot_id(),
        "started_at_ms": daemon_started_at_ms(),
        "uptime_ms": daemon_uptime_ms(),
        // Minor 1: users (`user` below, `/api/v1/auth/users`, per-user data).
        "management_api": crate::service::ManagementApiVersion::CURRENT,
        "openai_api": { "chat_completions": "/v1/chat/completions", "responses": "/v1/responses" },
        "daemon": {
            "instance_id": identity.instance_id,
            "display_name": identity.display_name,
            "custom_name": identity.custom_name,
            "computer_name": host_computer_name(),
            "platform": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
        },
        "client": {
            "id": auth.client_id,
            "name": auth.client_name,
            "scopes": auth.scopes,
            "owner": auth.owner,
        },
        // Who this device is on this host. Conversations, memories and the
        // rest of the private data it sees are this user's.
        "user": user_json(&user),
        "access": access,
        "can_manage": access["can_manage"],
        "role": access["role"],
        "allowed_scopes": access["allowed_scopes"],
        "warnings": access["warnings"],
    })))
}

/// The caller's effective host access and identity, for shells that want one
/// endpoint instead of merging daemon info, capabilities and user records.
async fn auth_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let identity = state
        .db
        .daemon_identity(None)
        .await
        .map_err(ApiError::internal)?;
    let user = user_or_not_found(&state, &auth.user_id).await?;
    let access = host_access_json(&state, &auth, &user).await;
    Ok(Json(json!({
        "authenticated": true,
        "product": "brazier",
        "version": env!("CARGO_PKG_VERSION"),
        "boot_id": daemon_boot_id(),
        "started_at_ms": daemon_started_at_ms(),
        "uptime_ms": daemon_uptime_ms(),
        "management_api": crate::service::ManagementApiVersion::CURRENT,
        "daemon": {
            "instance_id": identity.instance_id,
            "display_name": identity.display_name,
            "custom_name": identity.custom_name,
            "computer_name": host_computer_name(),
        },
        "user": user_json(&user),
        "client": {
            "id": auth.client_id,
            "name": auth.client_name,
            "scopes": auth.scopes,
            "owner": auth.owner,
        },
        "access": access,
        "can_manage": access["can_manage"],
        "role": access["role"],
        "allowed_scopes": access["allowed_scopes"],
        "warnings": access["warnings"],
    })))
}

#[derive(Debug, Deserialize)]
struct PingQuery {
    expected_instance_id: Option<String>,
    expected_boot_id: Option<String>,
}

/// Authenticated health/identity probe for a connection profile. A revoked key
/// or a missing scope fails in auth middleware with a stable `code`; a changed
/// host identity is reported here as `identity_changed`.
async fn daemon_ping(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<PingQuery>,
) -> ApiResult<Json<Value>> {
    let identity = state
        .db
        .daemon_identity(None)
        .await
        .map_err(ApiError::internal)?;
    if let Some(expected) = query.expected_instance_id.as_deref()
        && expected != identity.instance_id
    {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "identity_changed",
            "The host at this address has a different identity than the saved connection.",
            json!({
                "expected_instance_id": expected,
                "instance_id": identity.instance_id,
                "display_name": identity.display_name,
                "advice": "Verify this is the host you meant to reach before pairing again or trusting its data.",
            }),
        ));
    }
    let user = user_or_not_found(&state, &auth.user_id).await?;
    let access = host_access_json(&state, &auth, &user).await;
    let restarted = query
        .expected_boot_id
        .as_deref()
        .is_some_and(|expected| expected != daemon_boot_id());
    Ok(Json(json!({
        "status": "connected",
        "reachable": true,
        "version": env!("CARGO_PKG_VERSION"),
        "boot_id": daemon_boot_id(),
        "started_at_ms": daemon_started_at_ms(),
        "uptime_ms": daemon_uptime_ms(),
        "restarted": restarted,
        "advice": if restarted {
            Some("The host restarted since this session connected. Active agent runs and voice/generation jobs may have been interrupted.")
        } else {
            None
        },
        "daemon": {
            "instance_id": identity.instance_id,
            "display_name": identity.display_name,
            "custom_name": identity.custom_name,
            "computer_name": host_computer_name(),
        },
        "user": user_json(&user),
        "access": access,
    })))
}

#[derive(Debug, Deserialize)]
struct RenameDaemonRequest {
    /// `null` or blank goes back to the name the host is started with.
    #[serde(default)]
    name: Option<String>,
    /// Explicitly reset the base label to this computer's hostname.
    #[serde(default)]
    reset_to_computer_name: Option<bool>,
}

/// The name other devices see for this host. Sessions already running keep
/// the name they started under.
async fn rename_daemon(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<RenameDaemonRequest>,
) -> ApiResult<Json<Value>> {
    require_admin(&auth)?;
    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let computer_name = host_computer_name();
    let identity = if let Some(name) = name {
        state
            .db
            .set_daemon_display_name(Some(name))
            .await
            .map_err(|error| ApiError::bad_request(error.to_string()))?
    } else {
        let current = state
            .db
            .daemon_identity(None)
            .await
            .map_err(ApiError::internal)?;
        if request.reset_to_computer_name == Some(true) || current.display_name == "Brazier daemon"
        {
            state
                .db
                .reset_daemon_display_name(Some(&computer_name))
                .await
                .map_err(|error| ApiError::bad_request(error.to_string()))?
        } else {
            state
                .db
                .set_daemon_display_name(None)
                .await
                .map_err(|error| ApiError::bad_request(error.to_string()))?
        }
    };
    Ok(Json(json!({
        "instance_id": identity.instance_id,
        "display_name": identity.display_name,
        "custom_name": identity.custom_name,
        "computer_name": computer_name,
    })))
}

async fn capabilities(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let user = user_or_not_found(&state, &auth.user_id).await?;
    let access = host_access_json(&state, &auth, &user).await;
    let models = state.runtime.models().await.map_err(ApiError::internal)?;
    let settings = state.runtime.settings().await;
    let any_native_audio = models.iter().any(|model| {
        model
            .capabilities
            .audio_input
            .as_deref()
            .is_some_and(|mode| mode == "native")
    });
    let voice_is_enabled = settings.voice_enabled.unwrap_or(cfg!(feature = "voice"));
    let data_dir = state.data_dir.clone();
    let probe_settings = settings.clone();
    let (
        features_pipeline,
        streaming_asr_available,
        image_gen_available,
        video_gen_available,
        voice_backend,
        realtime_voice_available,
    ) = tokio::task::spawn_blocking(move || {
        let features_pipeline = media::detect_pipeline_features(
            &data_dir,
            probe_settings.whisper_binary.as_deref(),
            probe_settings.whisper_model.as_deref(),
        );
        let streaming_asr_available = streaming_asr::detect_available(
            &data_dir,
            probe_settings.streaming_asr_python.as_deref(),
            probe_settings.streaming_asr_model.as_deref(),
        );
        let sdcpp_binary = sdcpp::resolve_binary(&data_dir, probe_settings.sdcpp_binary.as_deref());
        let image_gen_available = sdcpp_binary.is_some()
            && probe_settings
                .default_image_gen_model
                .as_deref()
                .is_some_and(|id| sdcpp::path_for_model_id(&data_dir, id).is_ok());
        let video_gen_available = sdcpp_binary.is_some()
            && probe_settings
                .default_video_gen_model
                .as_deref()
                .is_some_and(|id| sdcpp::path_for_model_id(&data_dir, id).is_ok());
        let voice_python = voice::resolve_python_for_model(
            &data_dir,
            probe_settings.voice_python.as_deref(),
            probe_settings.default_voice_model.as_deref(),
        );
        let voice_backend = voice_python.as_deref().and_then(voice::detect_backend);
        let voice_model = voice_backend.and_then(|backend| {
            voice::resolve_model_path_for_backend(
                &data_dir,
                probe_settings.default_voice_model.as_deref(),
                backend,
            )
        });
        let realtime_voice_available = voice_is_enabled
            && voice::realtime_voice_available_for_backend(voice_backend, voice_model.as_deref());
        (
            features_pipeline,
            streaming_asr_available,
            image_gen_available,
            video_gen_available,
            voice_backend,
            realtime_voice_available,
        )
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!("capability probe failed: {error}")))?;
    let voice_engine = voice_backend
        .map(voice::VoiceBackend::engine_name)
        .unwrap_or(voice::ENGINE_VLLM_OMNI);
    Ok(Json(json!({
        "schema_version": 1,
        "models": models,
        "access": access,
        "can_manage": access["can_manage"],
        "role": access["role"],
        "allowed_scopes": access["allowed_scopes"],
        "warnings": access["warnings"],
        "features": {
            "conversation_branches": true,
            "recommendation_setups": true,
            "generation_history_delete": true,
            "memory_metadata": true,
            "automation_pagination": true,
            "agent_event_summary": true,
            "runtime_update_details": true,
            "hugging_face_search": true,
            "model_download": true,
            "llama_cpp_engine": true,
            "whisper_cpp_engine": true,
            "streaming_asr_engine": true,
            "stable_diffusion_cpp_engine": true,
            "vllm_omni_engine": voice_is_enabled,
            "fish_mlx_engine": voice_is_enabled,
            "voice_enabled": voice_is_enabled,
            "openai_chat_completions": true,
            "openai_responses": true,
            "openai_audio_transcriptions": true,
            "conversation_search": true,
            "conversation_import_export": true,
            "model_download_jobs": true,
            "model_download_queue": true,
            "model_download_cancel": true,
            "knowledge_bases": { "wikipedia": true, "kiwix": true, "tools": true, "packs": knowledge_packs_on(), "imports": knowledge_packs_on() },
            "model_trust_acknowledgement": true,
            "video_preprocess": features_pipeline.video_preprocess,
            "audio_interfaces": {
                "batch_asr": {
                    "id": "batch_asr",
                    "available": features_pipeline.asr,
                    "engine": "whisper.cpp|whisperkit",
                    "summary": "File/blob transcription via whisper.cpp or WhisperKit (Argmax) before chat. Works with any text model."
                },
                "native_model_audio": {
                    "id": "native_model_audio",
                    "available": any_native_audio,
                    "summary": "Chat model consumes audio tokens directly (OpenAI input_audio). Detected on specific audio-LLM checkpoints; not Whisper ASR weights. Falls back to batch ASR when the chat engine rejects input_audio."
                },
                "streaming_asr": {
                    "id": "streaming_asr",
                    "available": streaming_asr_available,
                    "engine": "streaming-asr",
                    "summary": "Low-latency transcription via NVIDIA Nemotron ASR Streaming (Transformers). File input uses POST /v1/audio/transcriptions with stream=true; live PCM uses /v1/audio/transcriptions/sessions with separate upload and SSE event channels."
                },
                "realtime_voice": {
                    "id": "realtime_voice",
                    "available": realtime_voice_available,
                    "planned": voice_is_enabled && !realtime_voice_available,
                    "engine": voice_engine,
                    "native_tools": voice_backend.is_some_and(voice::VoiceBackend::supports_native_tools),
                    "summary": "Full-duplex speech-to-speech via vLLM-Omni or Fish MLX (Fish Realtime1-Mini, native tool calling). Dedicated Voice mode; not file-attach chat."
                }
            },
            "generation_interfaces": {
                "image_gen": {
                    "id": "image_gen",
                    "available": image_gen_available,
                    "default_model_id": settings.default_image_gen_model,
                    "engine": "stable-diffusion.cpp",
                    "summary": "Local image generation via sd-cli (SD/Flux/Qwen-Image). Chat tool or Generate mode."
                },
                "video_gen": {
                    "id": "video_gen",
                    "available": video_gen_available,
                    "default_model_id": settings.default_video_gen_model,
                    "engine": "stable-diffusion.cpp",
                    "summary": "Local video generation via sd-cli (Wan/LTX). Chat tool or Generate mode."
                }
            }
        }
    })))
}

async fn support_bundle(State(state): State<AppState>) -> ApiResult<Response> {
    let bytes = support::create_bundle(&state)
        .await
        .map_err(ApiError::internal)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"brazier-support.zip\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

async fn list_conversations(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ConversationListQuery>,
) -> ApiResult<Json<Value>> {
    let conversations = auth
        .store(&state)
        .list_conversations(query.q.as_deref())
        .await
        .map_err(ApiError::internal)?;
    let query_text = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty() && query.include_matches != Some(false));
    let Some(query_text) = query_text else {
        return Ok(Json(json!({ "data": conversations })));
    };
    let matches = auth
        .store(&state)
        .search_conversation_matches(query_text, 80)
        .await
        .map_err(ApiError::internal)?;
    let mut by_conversation: HashMap<String, Vec<Value>> = HashMap::new();
    for hit in &matches {
        by_conversation
            .entry(hit.conversation_id.clone())
            .or_default()
            .push(json!(hit));
    }
    let data: Vec<Value> = conversations
        .into_iter()
        .map(|conversation| {
            let id = conversation.id.clone();
            let mut value = serde_json::to_value(&conversation).unwrap_or_else(|_| json!({}));
            value["matches"] = json!(by_conversation.get(&id).cloned().unwrap_or_default());
            value
        })
        .collect();
    Ok(Json(json!({ "data": data, "matches": matches })))
}

#[derive(Debug, Deserialize)]
struct ConversationSearchQuery {
    q: String,
    /// Clients that already have the library filter titles locally.
    #[serde(default)]
    message_previews: bool,
    #[serde(default)]
    limit: Option<i64>,
}

/// Conversation content search returning matched message snippets and ids.
async fn search_conversations(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ConversationSearchQuery>,
) -> ApiResult<Json<Value>> {
    let q = query.q.trim();
    if q.is_empty() {
        return Ok(Json(json!({ "query": q, "data": [], "matches": [] })));
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    if query.message_previews {
        let hits = auth
            .store(&state)
            .chat_message_previews(q, limit)
            .await
            .map_err(ApiError::internal)?;
        let data: Vec<_> = hits
            .into_iter()
            .map(|(title, hit)| json!({ "id":hit.conversation_id, "title":title, "matches":[hit] }))
            .collect();
        return Ok(Json(json!({ "query":q, "data":data })));
    }
    let conversations = auth
        .store(&state)
        .list_conversations(Some(q))
        .await
        .map_err(ApiError::internal)?;
    let matches = auth
        .store(&state)
        .search_conversation_matches(q, limit)
        .await
        .map_err(ApiError::internal)?;
    let mut by_conversation: HashMap<String, Vec<Value>> = HashMap::new();
    for hit in &matches {
        by_conversation
            .entry(hit.conversation_id.clone())
            .or_default()
            .push(json!(hit));
    }
    let data: Vec<Value> = conversations
        .into_iter()
        .map(|conversation| {
            let id = conversation.id.clone();
            let hits = by_conversation.remove(&id).unwrap_or_default();
            let mut value = serde_json::to_value(&conversation).unwrap_or_else(|_| json!({}));
            value["matches"] = json!(hits);
            value
        })
        .collect();
    Ok(Json(json!({
        "query": q,
        "data": data,
        "matches": matches,
    })))
}

#[derive(Debug, Deserialize)]
struct ConversationListQuery {
    q: Option<String>,
    /// List-only clients can skip the second message scan for snippets.
    include_matches: Option<bool>,
}

async fn export_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<ConversationExport>> {
    owned_conversation(&state, &auth, &id).await?;
    auth.store(&state)
        .export_conversation(&state.data_dir, &id)
        .await
        .map(Json)
        .map_err(ApiError::bad_request)
}

async fn import_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(export): Json<ConversationExport>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let _referencing = BLOB_REFERENCES.read().await;
    let conversation = auth
        .store(&state)
        .import_conversation(&state.data_dir, export)
        .await
        .map_err(ApiError::bad_request)?;
    Ok((StatusCode::CREATED, Json(json!(conversation))))
}

async fn create_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateConversation>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let title = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("New conversation");
    let conversation = auth
        .store(&state)
        .create_conversation(title)
        .await
        .map_err(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(json!(conversation))))
}

/// The caller's conversation. One that belongs to another user answers
/// exactly as one that does not exist.
async fn owned_conversation(
    state: &AppState,
    auth: &AuthContext,
    id: &str,
) -> ApiResult<crate::types::Conversation> {
    auth.store(state)
        .get_conversation(id)
        .await
        .map_err(|_| ApiError::not_found("conversation not found"))
}

async fn get_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(owned_conversation(&state, &auth, &id).await?)))
}

/// Bind the conversation to an agent session, retitle it, or store the compact
/// summary a voice session is seeded with.
async fn update_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<crate::types::UpdateConversation>,
) -> ApiResult<Json<Value>> {
    owned_conversation(&state, &auth, &id).await?;
    let conversation = auth
        .store(&state)
        .update_conversation(&id, request)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(conversation)))
}

async fn delete_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth.store(&state)
        .delete_conversation(&id)
        .await
        .map_err(|_| ApiError::not_found("conversation not found"))?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Debug, Default, Deserialize)]
struct MessagePageQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

// Serialize directly from the stored messages instead of building another
// JSON tree for every chat open and background refresh.
#[derive(serde::Serialize)]
struct MessagePage {
    data: Vec<crate::types::Message>,
    total: usize,
    limit: usize,
    offset: usize,
    has_more: bool,
}

async fn list_messages(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Query(query): Query<MessagePageQuery>,
) -> ApiResult<Json<MessagePage>> {
    owned_conversation(&state, &auth, &id).await?;
    let messages = auth
        .store(&state)
        .list_messages(&id)
        .await
        .map_err(ApiError::internal)?;
    let total = messages.len();
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(total).max(1);
    let data = if offset == 0 && limit >= total {
        messages
    } else {
        messages.into_iter().skip(offset).take(limit).collect()
    };
    Ok(Json(MessagePage {
        has_more: offset.saturating_add(data.len()) < total,
        data,
        total,
        limit,
        offset,
    }))
}

/// Held for reading while an upload or a message makes a file its own, and for
/// writing while a file nothing kept is deleted, so a delete never removes a
/// file that a message saved meanwhile refers to.
static BLOB_REFERENCES: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

async fn create_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<CreateMessage>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if conversation_is_incognito(&state, &auth, &id).await? {
        return Err(ApiError::bad_request(
            "incognito conversations are ephemeral and cannot store messages",
        ));
    }
    let _referencing = BLOB_REFERENCES.read().await;
    register_message_blobs(&state, &auth.user_id, &request.content)
        .await
        .map_err(ApiError::bad_request)?;
    let message = auth
        .store(&state)
        .create_message(&id, request)
        .await
        .map_err(ApiError::bad_request)?;
    Ok((StatusCode::CREATED, Json(json!(message))))
}

/// Incognito conversations are ephemeral and memory-free. The daemon enforces
/// the flag so a misbehaving renderer cannot turn a private session into a
/// stored one.
async fn conversation_is_incognito(
    state: &AppState,
    auth: &AuthContext,
    id: &str,
) -> ApiResult<bool> {
    Ok(owned_conversation(state, auth, id).await?.incognito)
}

/// Tool-generated media is already present in the content-addressed blob
/// store, but unlike an upload it has not passed through `upload_blob`, which
/// normally creates the corresponding attachment row. Register references
/// before message indexing so `message_attachments` never points at a missing
/// attachment. A blob another user holds is reported as missing.
async fn register_message_blobs(
    state: &AppState,
    user_id: &str,
    content: &Value,
) -> anyhow::Result<()> {
    let Value::Array(parts) = content else {
        return Ok(());
    };
    for part in parts {
        let Some(blob) = part.get("brazier_blob") else {
            continue;
        };
        let sha256 = blob
            .get("sha256")
            .and_then(Value::as_str)
            .context("brazier_blob missing sha256")?;
        let mime_type = blob
            .get("mime_type")
            .and_then(Value::as_str)
            .context("brazier_blob missing mime_type")?;
        let original_name = blob.get("name").and_then(Value::as_str);
        let path = blob_store::blob_path(&state.data_dir, sha256)?;
        let metadata = tokio::fs::metadata(&path)
            .await
            .with_context(|| format!("blob not found: {sha256}"))?;
        anyhow::ensure!(
            state
                .db
                .user(user_id)
                .register_blob(
                    sha256,
                    mime_type,
                    i64::try_from(metadata.len()).context("blob is too large to index")?,
                    original_name,
                )
                .await?,
            "blob not found: {sha256}"
        );
    }
    Ok(())
}

/// Refuse a blob the caller may not use, in the words used for a missing one.
async fn require_blob(state: &AppState, auth: &AuthContext, sha256: &str) -> ApiResult<()> {
    blob_store::validate_sha256(sha256).map_err(ApiError::bad_request)?;
    let path = blob_store::blob_path(&state.data_dir, sha256).map_err(ApiError::bad_request)?;
    let stored = tokio::fs::try_exists(&path).await.unwrap_or(false);
    if stored
        && auth
            .store(state)
            .may_use_blob(sha256)
            .await
            .map_err(ApiError::internal)?
    {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!("blob not found: {sha256}")))
    }
}

/// Refuse a blob that is stored here and held by other users only. One the
/// host does not hold at all is left for whatever reads it to report, as it
/// was before: a mention in old text must not fail the whole request.
async fn refuse_foreign_blob(state: &AppState, auth: &AuthContext, sha256: &str) -> ApiResult<()> {
    let Ok(path) = blob_store::blob_path(&state.data_dir, sha256) else {
        return Ok(());
    };
    if tokio::fs::try_exists(&path).await.unwrap_or(false)
        && !auth
            .store(state)
            .may_use_blob(sha256)
            .await
            .map_err(ApiError::internal)?
    {
        return Err(ApiError::bad_request(format!("blob not found: {sha256}")));
    }
    Ok(())
}

/// Make a blob the host just produced for the caller theirs.
async fn grant_blob(state: &AppState, user_id: &str, sha256: &str) {
    if let Err(error) = state.db.user(user_id).grant_blob(sha256).await {
        tracing::warn!(%error, "could not record who a generated blob belongs to");
    }
}

/// Every blob a chat request names, in message parts and in the
/// `brazier_blob:<sha256>` form tools take, must be the caller's.
async fn require_request_blobs(
    state: &AppState,
    auth: &AuthContext,
    messages: &[OpenAiMessage],
) -> ApiResult<()> {
    let mut seen = std::collections::HashSet::new();
    for message in messages {
        let mut named = blob_store::blob_refs_in_content(&message.content);
        let mut text = message.content.to_string();
        if let Some(calls) = message.tool_calls.as_ref() {
            text.push_str(&calls.to_string());
        }
        named.extend(blob_ids_in_text(&text));
        for sha256 in named {
            if seen.insert(sha256.clone()) {
                refuse_foreign_blob(state, auth, &sha256).await?;
            }
        }
    }
    Ok(())
}

/// The digests written as `brazier_blob:<sha256>` in a piece of text.
fn blob_ids_in_text(text: &str) -> Vec<String> {
    const MARKER: &str = "brazier_blob:";
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find(MARKER) {
        rest = &rest[index + MARKER.len()..];
        let digest: String = rest
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .take(64)
            .collect();
        if digest.len() == 64 {
            found.push(digest.to_ascii_lowercase());
        }
    }
    found
}

/// A blob an agent tool is pointed at (`doc_read`'s `document`) must be one
/// the session's user may use.
async fn require_agent_blobs(
    state: &AppState,
    auth: &AuthContext,
    arguments: &Value,
) -> ApiResult<()> {
    let mut named = blob_ids_in_text(&arguments.to_string());
    if let Some(document) = arguments.get("document").and_then(Value::as_str) {
        let document = document.trim();
        if document.len() == 64 && document.chars().all(|c| c.is_ascii_hexdigit()) {
            named.push(document.to_ascii_lowercase());
        }
    }
    for sha256 in named {
        refuse_foreign_blob(state, auth, &sha256).await?;
    }
    Ok(())
}

/// Finalize a streamed message or relabel its status. Never deletes: a spoken
/// answer that was interrupted is still an answer in the chat.
async fn update_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((id, message_id)): Path<(String, String)>,
    Json(request): Json<crate::types::UpdateMessage>,
) -> ApiResult<Json<Value>> {
    owned_conversation(&state, &auth, &id).await?;
    let _referencing = BLOB_REFERENCES.read().await;
    if let Some(content) = request.content.as_ref() {
        register_message_blobs(&state, &auth.user_id, content)
            .await
            .map_err(ApiError::bad_request)?;
    }
    let message = auth
        .store(&state)
        .update_message(&id, &message_id, request)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(message)))
}

async fn list_run_snapshots(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    owned_conversation(&state, &auth, &id).await?;
    let runs = auth
        .store(&state)
        .list_run_snapshots(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": runs })))
}

// --- Memories ----------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct MemoryListQuery {
    /// Keyword search; absent or empty lists the most recent memories.
    q: Option<String>,
    kind: Option<String>,
    tag: Option<String>,
    source: Option<String>,
    pinned: Option<bool>,
    #[serde(default = "default_memory_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

fn default_memory_limit() -> i64 {
    50
}

async fn list_memories(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<MemoryListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.clamp(1, 200);
    let offset = query.offset.max(0);
    let filter = brazier_storage::memory_store::MemoryFilter {
        query: query.q.clone(),
        kind: query.kind.clone(),
        tag: query.tag.clone(),
        source: query.source.clone(),
        pinned: query.pinned,
    };
    let (memories, total) = auth
        .store(&state)
        .list_memories_page(&filter, limit, offset)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "data": memories,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": offset.saturating_add(limit) < total,
    })))
}

async fn list_memories_for_conversation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let memories = auth
        .store(&state)
        .list_memories_for_conversation(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": memories })))
}

async fn get_memory(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let memory = auth
        .store(&state)
        .get_memory(&id)
        .await
        .map_err(|_| ApiError::not_found("memory not found"))?;
    Ok(Json(json!(memory)))
}

async fn create_memory(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<crate::types::CreateMemory>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if let Some(conversation_id) = request.source_conversation_id.as_deref()
        && conversation_is_incognito(&state, &auth, conversation_id).await?
    {
        return Err(ApiError::bad_request(
            "memories cannot be saved from incognito conversations",
        ));
    }
    let memory = auth
        .store(&state)
        .create_memory(request)
        .await
        .map_err(ApiError::bad_request)?;
    Ok((StatusCode::CREATED, Json(json!(memory))))
}

async fn update_memory(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<crate::types::UpdateMemory>,
) -> ApiResult<Json<Value>> {
    if auth.store(&state).get_memory(&id).await.is_err() {
        return Err(ApiError::not_found("memory not found"));
    }
    let memory = auth
        .store(&state)
        .update_memory(&id, request)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(memory)))
}

async fn delete_memory(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let deleted = auth
        .store(&state)
        .delete_memory(&id)
        .await
        .map_err(ApiError::internal)?;
    if !deleted {
        return Err(ApiError::not_found("memory not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

async fn create_run_snapshot(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<CreateRunSnapshot>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    owned_conversation(&state, &auth, &id).await?;
    let snapshot = auth
        .store(&state)
        .create_run_snapshot(&id, request)
        .await
        .map_err(ApiError::bad_request)?;
    Ok((StatusCode::CREATED, Json(json!(snapshot))))
}

#[derive(Debug, Deserialize)]
struct UploadBlobRequest {
    mime_type: String,
    data_base64: String,
    #[serde(default)]
    filename: Option<String>,
    draft_id: Option<String>,
}

fn validate_draft_id(id: &str) -> ApiResult<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(ApiError::bad_request("invalid draft id"));
    }
    Ok(())
}

/// Uploads in progress, by content, from before their file is written until
/// their hold on it is recorded.
static UPLOADING_BLOBS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct UploadingBlob(String);

impl UploadingBlob {
    fn begin(sha256: &str) -> Self {
        let mut uploading = UPLOADING_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
        uploading.push(sha256.to_owned());
        Self(sha256.to_owned())
    }

    /// Whether another upload of the same content is in progress.
    fn shared(&self) -> bool {
        let uploading = UPLOADING_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
        uploading.iter().filter(|other| **other == self.0).count() > 1
    }
}

impl Drop for UploadingBlob {
    fn drop(&mut self) {
        let mut uploading = UPLOADING_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = uploading.iter().position(|other| *other == self.0) {
            uploading.swap_remove(index);
        }
    }
}

/// Convert an attachment into inline model input, without registering a blob,
/// leasing a draft, or requiring a tool to retrieve the document later.
async fn prepare_private_file(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    Json(request): Json<UploadBlobRequest>,
) -> ApiResult<Json<Value>> {
    use base64::Engine as _;
    use brazier_runtime::documents;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&request.data_base64)
        .map_err(ApiError::bad_request)?;
    let dir = tempfile::tempdir().map_err(ApiError::internal)?;
    let name = request.filename.as_deref().unwrap_or("attachment");
    let file = blob_store::store_bytes(dir.path(), &bytes, &request.mime_type, Some(name))
        .await
        .map_err(ApiError::bad_request)?;
    if let Some(kind) = documents::kind_for_mime(&file.mime_type, name) {
        let path = blob_store::blob_path(dir.path(), &file.sha256).map_err(ApiError::internal)?;
        let extracted =
            documents::extract_text(&path, kind, None, None, documents::MAX_INLINE_CHARS)
                .await
                .map_err(ApiError::bad_request)?;
        if extracted.truncated || extracted.text.trim().is_empty() {
            return Err(ApiError::bad_request(
                "Choose a shorter document with extractable text",
            ));
        }
        return Ok(Json(
            json!([{"type":"text","text":format!("[Document: {name}]\n{}",extracted.text)}]),
        ));
    }
    let mut messages = [OpenAiMessage {
        role: "user".into(),
        content: json!([{"type":"brazier_blob","brazier_blob":{"sha256":file.sha256,"mime_type":file.mime_type,"name":name}}]),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
    }];
    let settings = state.runtime.settings().await;
    let mut caps = crate::types::ModelCapabilities {
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
        streaming: false,
        tools: false,
        reasoning: false,
        max_context_length: None,
        reasoning_modes: Vec::new(),
        harmony: false,
        audio_input: None,
        computer_use: false,
    };
    if !blob_store::is_document_mime(&file.mime_type) {
        caps = state
            .runtime
            .models()
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .find(|m| Some(&m.id) == query.get("model"))
            .ok_or_else(|| ApiError::bad_request("Choose a model for this attachment"))?
            .capabilities;
    }
    let pref = settings.whisper_model.as_deref();
    let binary = settings.whisper_binary.as_deref();
    let ctx = media::MediaContext {
        model_id: query.get("model").map_or("", String::as_str),
        data_dir: dir.path(),
        model_caps: &caps,
        features: media::detect_pipeline_features(&state.data_dir, binary, pref),
        whisper_binary: whisper::resolve_binary(&state.data_dir, binary),
        whisper_model: whisper::resolve_model_path(&state.data_dir, pref),
        whisper_model_pref: pref,
        whisper_profile: pref.and_then(|id| {
            model_settings::load(&state.data_dir)
                .transcription(id)
                .cloned()
        }),
    };
    media::prepare_messages(&ctx, &mut messages, None)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(messages[0].content.take()))
}

/// Uploading bytes makes the blob the uploader's, whoever else holds the same
/// content: they have just shown they have it.
async fn upload_blob(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<UploadBlobRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(request.data_base64.trim())
        .map_err(|error| ApiError::bad_request(format!("invalid base64 payload: {error}")))?;
    let (_referencing, _leasing) = if let Some(draft) = request.draft_id.as_deref() {
        validate_draft_id(draft)?;
        (None, Some(BLOB_REFERENCES.write().await))
    } else {
        (Some(BLOB_REFERENCES.read().await), None)
    };
    let store = auth.store(&state);
    // Whether this upload made the file the caller's. A client that made it
    // for something it then discards, such as an incognito chat, may give it
    // up again; one the caller already held is in use elsewhere. So is a file
    // the host has that no user holds yet: something older still names it,
    // such as a tool result of an Agent session, and it must outlive the chat.
    let sha256 = blob_store::sha256_hex(&bytes);
    // Another upload of the same bytes may have written the file and not yet
    // recorded its hold; that file is not one the host made. In this order,
    // such an upload is seen either in progress or by its hold.
    let uploading = UploadingBlob::begin(&sha256);
    let unclaimed = blob_store::blob_path(&state.data_dir, &sha256)
        .is_ok_and(|path| path.is_file())
        && !uploading.shared()
        && !state
            .db
            .blob_is_referenced(&sha256)
            .await
            .map_err(ApiError::internal)?;
    let created = !unclaimed
        && !store
            .holds_blob(&sha256)
            .await
            .map_err(ApiError::internal)?;
    let stored = blob_store::store_bytes(
        &state.data_dir,
        &bytes,
        &request.mime_type,
        request.filename.as_deref(),
    )
    .await
    .map_err(ApiError::bad_request)?;
    if let Some(draft) = request.draft_id.as_deref() {
        store
            .lease_blob(&stored, draft, unclaimed)
            .await
            .map_err(ApiError::internal)?;
        return Ok((StatusCode::CREATED, Json(json!(stored))));
    }
    store
        .grant_blob(&stored.sha256)
        .await
        .map_err(ApiError::internal)?;
    store
        .register_blob(
            &stored.sha256,
            &stored.mime_type,
            stored.size_bytes as i64,
            stored.original_name.as_deref(),
        )
        .await
        .map_err(ApiError::internal)?;
    let mut body = json!(stored);
    body["created"] = json!(created);
    Ok((StatusCode::CREATED, Json(body)))
}

#[derive(Deserialize)]
struct DraftBlobQuery {
    sha256: Option<String>,
}

async fn delete_draft_blobs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(draft): Path<String>,
    Query(query): Query<DraftBlobQuery>,
) -> ApiResult<StatusCode> {
    validate_draft_id(&draft)?;
    if let Some(sha256) = query.sha256.as_deref() {
        blob_store::validate_sha256(sha256).map_err(ApiError::bad_request)?;
    }
    let sha256 = query.sha256.map(|hash| hash.to_ascii_lowercase());
    let _deleting = BLOB_REFERENCES.write().await;
    let orphaned = auth
        .store(&state)
        .release_draft_blobs(&draft, sha256.as_deref())
        .await
        .map_err(ApiError::internal)?;
    for hash in orphaned {
        remove_unheld_blob(&state, &hash).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Give up the caller's hold on an uploaded file they did not keep: none of
/// their saved messages names it and it is not in their Generate history.
/// Anything else stays, answered `deleted: false`. The file leaves the disk
/// only when no other user holds it and nothing else refers to it. A file the
/// caller does not hold is not found, whoever else holds it.
async fn delete_blob(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(sha256): Path<String>,
) -> ApiResult<Json<Value>> {
    let sha256 = sha256.to_ascii_lowercase();
    let path = blob_store::blob_path(&state.data_dir, &sha256).map_err(ApiError::bad_request)?;
    let data_dir = state.data_dir.clone();
    let generations = tokio::task::spawn_blocking(move || generation_log::list_all(&data_dir))
        .await
        .map_err(ApiError::internal)?;
    let generated = |by: Option<&str>| {
        generations.iter().any(|entry| {
            entry.blob.sha256.eq_ignore_ascii_case(&sha256)
                && by.is_none_or(|user_id| entry.user_id == user_id)
        })
    };
    let store = auth.store(&state);
    let _deleting = BLOB_REFERENCES.write().await;
    if !store
        .holds_blob(&sha256)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found(format!("blob not found: {sha256}")));
    }
    if generated(Some(&auth.user_id)) {
        return Ok(Json(json!({ "deleted": false })));
    }
    let released = store
        .release_blob(&sha256)
        .await
        .map_err(ApiError::internal)?;
    if released == (crate::users::ReleasedBlob::Released { orphaned: true }) && !generated(None) {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ApiError::internal(error)),
        }
    }
    Ok(Json(json!({
        "deleted": matches!(released, crate::users::ReleasedBlob::Released { .. })
    })))
}

async fn get_blob(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(sha256): Path<String>,
) -> ApiResult<Response> {
    let _reading = BLOB_REFERENCES.read().await;
    require_blob(&state, &auth, &sha256).await?;
    let (bytes, mime_type) = blob_store::read_blob(&state.data_dir, &sha256)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(([(header::CONTENT_TYPE, mime_type)], bytes).into_response())
}

async fn huggingface_token_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let source = hf_auth::token_source(&state.data_dir);
    Ok(Json(
        json!({ "configured": source != "none", "source": source }),
    ))
}

#[derive(Debug, Deserialize)]
struct HuggingFaceTokenRequest {
    token: String,
}

async fn set_huggingface_token(
    State(state): State<AppState>,
    Json(request): Json<HuggingFaceTokenRequest>,
) -> ApiResult<Json<Value>> {
    hf_auth::save_token(&state.data_dir, &request.token)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "configured": true })))
}

async fn clear_huggingface_token(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    hf_auth::clear_token(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        json!({ "configured": hf_auth::token_configured(&state.data_dir) }),
    ))
}

/// Check every pending gated-model access request once, updating the persisted
/// grant/check state. Run on a daemon timer so checking never depends on a page
/// being open; each repository is checked at most once per interval and no more
/// than [`crate::hf_access::MAX_CHECKS`] times in total.
pub async fn check_hf_access(state: &AppState) {
    let snapshot = crate::hf_access::load(&state.data_dir);
    let now = crate::hf_access::now_seconds();
    let targets: Vec<String> = snapshot
        .into_iter()
        .filter(|request| {
            !request.granted
                && !crate::hf_access::expired(request)
                && crate::hf_access::due(request, now)
        })
        .map(|request| request.repo_id)
        .collect();
    if targets.is_empty() {
        return;
    }
    let mut updates = Vec::with_capacity(targets.len());
    for repo_id in targets {
        let granted =
            crate::hf_access::access_granted(&state.http, &state.data_dir, &repo_id).await;
        updates.push((repo_id, granted, now));
    }
    if let Err(error) = crate::hf_access::apply_check_results(&state.data_dir, &updates).await {
        tracing::warn!(%error, "failed to persist HF access checks");
    }
}

/// Background task that re-checks pending gated-model access every
/// [`crate::hf_access::CHECK_INTERVAL_SECS`]. The interval's first tick fires
/// immediately, so anything waiting across a restart is checked right away.
pub fn spawn_hf_access_checker(
    state: AppState,
    shutdown: std::sync::Arc<tokio::sync::Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(error) =
            brazier_runtime::pirateface::restore_if_configured(&state.data_dir).await
        {
            tracing::warn!(%error, "restore Pirate Face client");
        }
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
            crate::hf_access::CHECK_INTERVAL_SECS,
        ));
        loop {
            tokio::select! {
                biased;
                () = shutdown.notified() => {
                    brazier_runtime::pirateface::stop(&state.data_dir).await;
                    break;
                },
                _ = ticker.tick() => check_hf_access(&state).await,
            }
        }
    })
}

/// The settings queue as it stands right now: what was requested, what the last
/// check found, and whether the two-hour check budget has run out. This only
/// reads persisted state — the daemon's background task does the checking.
fn hf_access_request_json(request: &crate::hf_access::AccessRequest) -> Value {
    let expired = crate::hf_access::expired(request);
    let status = if request.granted {
        "granted"
    } else if expired {
        "expired"
    } else {
        "pending"
    };
    json!({
        "repo_id": request.repo_id,
        "requested_at": request.requested_at,
        "last_checked_at": request.last_checked_at,
        "checks": request.checks,
        "checks_left": crate::hf_access::MAX_CHECKS.saturating_sub(request.checks),
        "granted": request.granted,
        "expired": expired,
        "status": status,
        "waiting": !request.granted && !expired,
    })
}

fn hf_access_state_for(requests: &[crate::hf_access::AccessRequest], repo_id: &str) -> Value {
    match requests.iter().find(|request| request.repo_id == repo_id) {
        Some(request) => hf_access_request_json(request),
        None => json!({
            "repo_id": repo_id,
            "status": "not_requested",
            "granted": false,
            "expired": false,
            "waiting": false,
        }),
    }
}

fn hf_access_list(requests: &[crate::hf_access::AccessRequest]) -> Json<Value> {
    let data: Vec<Value> = requests.iter().map(hf_access_request_json).collect();
    Json(json!({ "data": data }))
}

async fn list_hf_access_requests(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(hf_access_list(&crate::hf_access::load(&state.data_dir)))
}

#[derive(Debug, Deserialize)]
struct CheckHfAccessRequest {
    #[serde(default)]
    repo_id: Option<String>,
}

/// Immediately re-check one (or every) pending gated-model access request with
/// the saved Hugging Face token, without waiting for the background timer.
async fn check_hf_access_request(
    State(state): State<AppState>,
    Json(body): Json<CheckHfAccessRequest>,
) -> ApiResult<Json<Value>> {
    if let Some(repo_id) = body.repo_id.as_deref() {
        crate::models_store::validate_repo_id(repo_id).map_err(ApiError::bad_request)?;
    }
    let snapshot = crate::hf_access::load(&state.data_dir);
    if let Some(repo_id) = body.repo_id.as_deref()
        && snapshot.iter().all(|item| item.repo_id != repo_id)
    {
        return Err(ApiError::not_found(format!(
            "no access request recorded for `{repo_id}`"
        )));
    }
    let now = crate::hf_access::now_seconds();
    let targets: Vec<String> = snapshot
        .iter()
        .filter(|request| {
            if let Some(repo_id) = body.repo_id.as_deref() {
                request.repo_id == repo_id && !crate::hf_access::expired(request)
            } else {
                !request.granted && !crate::hf_access::expired(request)
            }
        })
        .map(|request| request.repo_id.clone())
        .collect();
    let mut updates = Vec::with_capacity(targets.len());
    for repo_id in targets {
        let granted =
            crate::hf_access::access_granted(&state.http, &state.data_dir, &repo_id).await;
        updates.push((repo_id, granted, now));
    }
    let checked = updates.len();
    let requests = if updates.is_empty() {
        crate::hf_access::load(&state.data_dir)
    } else {
        crate::hf_access::apply_check_results(&state.data_dir, &updates)
            .await
            .map_err(ApiError::internal)?
    };
    let data: Vec<Value> = match body.repo_id.as_deref() {
        Some(repo_id) => requests
            .iter()
            .filter(|request| request.repo_id == repo_id)
            .map(hf_access_request_json)
            .collect(),
        None => requests.iter().map(hf_access_request_json).collect(),
    };
    Ok(Json(json!({ "data": data, "checked": checked })))
}

#[derive(Debug, Deserialize)]
struct HfAccessRequest {
    repo_id: String,
}

async fn add_hf_access_request(
    State(state): State<AppState>,
    Json(request): Json<HfAccessRequest>,
) -> ApiResult<Json<Value>> {
    crate::models_store::validate_repo_id(&request.repo_id).map_err(ApiError::bad_request)?;
    let requests = crate::hf_access::add(&state.data_dir, &request.repo_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(hf_access_list(&requests))
}

async fn remove_hf_access_request(
    State(state): State<AppState>,
    Path(repo_path): Path<String>,
) -> ApiResult<Json<Value>> {
    let requests = crate::hf_access::remove(&state.data_dir, &repo_path)
        .await
        .map_err(ApiError::internal)?;
    Ok(hf_access_list(&requests))
}

#[derive(Debug, Deserialize)]
struct RemoteConnectionRequest {
    id: String,
    #[serde(default)]
    label: String,
    base_url: String,
    /// Omitted keeps whatever key is stored; an empty string clears it.
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    llama_cpp_compatible: bool,
    #[serde(default)]
    certificate_sha256: Option<String>,
}

fn default_enabled() -> bool {
    true
}

async fn list_remote_connections(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let connections: Vec<remote::PublicConnection> = remote::load(&state.data_dir)
        .iter()
        .map(remote::PublicConnection::from)
        .collect();
    Ok(Json(json!({ "object": "list", "data": connections })))
}

async fn save_remote_connection(
    State(state): State<AppState>,
    Json(request): Json<RemoteConnectionRequest>,
) -> ApiResult<Json<Value>> {
    remote::upsert(
        &state.data_dir,
        remote::StoredConnection {
            id: request.id,
            label: request.label,
            base_url: request.base_url,
            api_key: request.api_key,
            enabled: request.enabled,
            llama_cpp_compatible: request.llama_cpp_compatible,
            certificate_sha256: request.certificate_sha256,
        },
    )
    .await
    .map_err(ApiError::bad_request)?;
    // The model list now has different contents; nothing else knows that.
    state.invalidate_models_cache().await;
    list_remote_connections(State(state)).await
}

async fn delete_remote_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    remote::remove(&state.data_dir, &id)
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    list_remote_connections(State(state)).await
}

/// Contact a configured server and report what it says it can serve.
///
/// Separate from saving on purpose: a connection that cannot be reached is
/// still worth keeping — the machine may be off — so failing to reach it is a
/// report, not a refusal to store it.
async fn test_remote_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let connection = remote::find(&state.data_dir, &id)
        .ok_or_else(|| ApiError::bad_request(format!("no remote connection `{id}`")))?;
    match remote::fetch_model_names(&state.http, &connection).await {
        Ok(models) => Ok(Json(json!({ "reachable": true, "models": models }))),
        Err(error) => Ok(Json(json!({
            "reachable": false,
            "error": error.to_string(),
            "models": [],
        }))),
    }
}

/// Test an unsaved remote connection draft without storing it. If the draft
/// names an existing connection on the same origin and omits the API key, reuse
/// the stored key so editing a label or path can still be tested. Explicit
/// empty strings clear the secret, and stored keys are never sent to a
/// different origin.
async fn test_remote_connection_draft(
    State(state): State<AppState>,
    Json(request): Json<RemoteConnectionRequest>,
) -> ApiResult<Json<Value>> {
    let base_url = remote::normalize_base_url(&request.base_url)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let id = if request.id.trim().is_empty() {
        "draft".to_owned()
    } else {
        remote::normalize_id(&request.id)
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?
    };
    let existing = if request.id.trim().is_empty() {
        None
    } else {
        remote::find(&state.data_dir, &id)
    };
    let same_origin = existing.as_ref().is_some_and(|entry| {
        let draft_origin = reqwest::Url::parse(&base_url).ok().map(|u| u.origin());
        let saved_origin = reqwest::Url::parse(&entry.base_url)
            .ok()
            .map(|u| u.origin());
        draft_origin.is_some() && draft_origin == saved_origin
    });
    let api_key = match request.api_key {
        Some(key) => {
            let trimmed = key.trim().to_owned();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        None if same_origin => existing.as_ref().and_then(|entry| entry.api_key.clone()),
        None => None,
    };
    let certificate_sha256 = match request.certificate_sha256 {
        Some(pin) => {
            let normalized = pin.trim().to_ascii_lowercase();
            (!normalized.is_empty()).then_some(normalized)
        }
        None => {
            let saved_pin = existing.and_then(|entry| entry.certificate_sha256);
            if saved_pin.is_some() && !same_origin {
                return Err(ApiError::bad_request(
                    "changing the origin of a pinned connection requires an explicit certificate pin",
                ));
            }
            saved_pin
        }
    };
    let connection = remote::StoredConnection {
        id,
        label: request.label,
        base_url,
        api_key,
        enabled: true,
        llama_cpp_compatible: request.llama_cpp_compatible,
        certificate_sha256,
    };
    remote::validate_connection_transport(&connection)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    match remote::fetch_model_names(&state.http, &connection).await {
        Ok(models) => Ok(Json(json!({ "reachable": true, "models": models }))),
        Err(error) => Ok(Json(json!({
            "reachable": false,
            "error": error.to_string(),
            "models": [],
        }))),
    }
}

fn fit_json(memory_bytes: Option<u64>, required_bytes: Option<u64>) -> Value {
    match (memory_bytes, required_bytes) {
        (Some(memory), Some(required)) if required > 0 => {
            let level = if required <= memory.saturating_mul(85) / 100 {
                "fits"
            } else if required <= memory {
                "tight"
            } else {
                "too_large"
            };
            json!({
                "level": level,
                "fits": level != "too_large",
                "tight": level == "tight",
                "memory_bytes": memory,
                "required_bytes": required,
                "utilization": (required as f64 / memory as f64),
                "note": match level {
                    "fits" => "Leaves headroom for context and the KV cache.",
                    "tight" => "May fit only with a short context window.",
                    _ => "Larger than the host's usable model memory.",
                },
            })
        }
        _ => json!({
            "level": "unknown",
            "fits": null,
            "tight": false,
            "memory_bytes": memory_bytes,
            "required_bytes": required_bytes,
            "note": "The repository did not publish a size estimate, or this host did not report its memory.",
        }),
    }
}

async fn search_hugging_face(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let models = hf::search(&state.http, &state.data_dir, query)
        .await
        .map_err(ApiError::internal)?;
    let hardware = crate::hardware::detect();
    let memory_bytes = crate::hardware::recommendation_memory_bytes(&hardware);
    let requests = crate::hf_access::load(&state.data_dir);
    let data: Vec<Value> = models
        .into_iter()
        .map(|model| {
            let mut value = serde_json::to_value(&model).unwrap_or_else(|_| json!({}));
            let required = model.estimated_memory_bytes;
            value["estimated_memory_bytes"] = json!(required);
            value["fit"] = fit_json(memory_bytes, required);
            let access = if model.gated {
                hf_access_state_for(&requests, &model.id)
            } else {
                json!({
                    "repo_id": model.id,
                    "status": "not_required",
                    "granted": true,
                    "expired": false,
                    "waiting": false,
                })
            };
            value["access"] = access.clone();
            value["gated_status"] = access["status"].clone();
            value
        })
        .collect();
    Ok(Json(json!({
        "data": data,
        "hardware": {
            "memory_bytes": memory_bytes,
            "usable_model_memory_bytes": hardware.usable_model_memory_bytes,
            "vram_bytes": hardware.vram_bytes,
            "gpu_offload_memory_bytes": hardware.gpu_offload_memory_bytes,
            "gpu": hardware.gpu,
            "amd_apu": hardware.amd_apu,
            "intel_igpu": hardware.intel_igpu,
            "os": hardware.os,
            "architecture": hardware.architecture,
        },
        "memory_bytes": memory_bytes,
        "access_requests": requests.iter().map(hf_access_request_json).collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Deserialize)]
struct HubFilesQuery {
    revision: Option<String>,
    /// `whisper.cpp` lists Whisper weights; anything else lists GGUF files.
    engine: Option<String>,
}

async fn list_hub_files(
    State(state): State<AppState>,
    Path((repo_owner, repo_name)): Path<(String, String)>,
    Query(query): Query<HubFilesQuery>,
) -> ApiResult<Json<Value>> {
    let repo_id = format!("{repo_owner}/{repo_name}");
    let listing = if query.engine.as_deref() == Some("whisper.cpp") {
        hf::list_whisper_files(
            &state.http,
            &state.data_dir,
            &repo_id,
            query.revision.as_deref(),
        )
        .await
    } else {
        hf::list_gguf_files(
            &state.http,
            &state.data_dir,
            &repo_id,
            query.revision.as_deref(),
        )
        .await
    };
    let (files, preferred) = listing.map_err(|error| ApiError::hub(&repo_id, error))?;
    let listing = files
        .iter()
        .map(|file| (file.path.clone(), file.size))
        .collect::<Vec<_>>();
    let (projector_filename, draft_filename) =
        if query.engine.as_deref().unwrap_or("llama.cpp") == "llama.cpp" {
            (preferred_projector(&listing), preferred_draft(&listing))
        } else {
            (None, None)
        };
    let hardware = crate::hardware::detect();
    let memory_bytes = crate::hardware::recommendation_memory_bytes(&hardware);
    let requests = crate::hf_access::load(&state.data_dir);
    let access = hf_access_state_for(&requests, &repo_id);
    let data: Vec<Value> = files
        .iter()
        .map(|file| {
            let mut value = serde_json::to_value(file).unwrap_or_else(|_| json!({}));
            value["fit"] = fit_json(memory_bytes, file.size);
            value["fits"] = value["fit"]["fits"].clone();
            value["fit_level"] = value["fit"]["level"].clone();
            value
        })
        .collect();
    Ok(Json(json!({
        "repo_id": repo_id,
        "data": data,
        "preferred_filename": preferred,
        "projector_filename": projector_filename,
        "draft_filename": draft_filename,
        "memory_bytes": memory_bytes,
        "usable_model_memory_bytes": hardware.usable_model_memory_bytes,
        "hardware": {
            "memory_bytes": memory_bytes,
            "usable_model_memory_bytes": hardware.usable_model_memory_bytes,
            "vram_bytes": hardware.vram_bytes,
            "gpu_offload_memory_bytes": hardware.gpu_offload_memory_bytes,
            "gpu": hardware.gpu,
            "amd_apu": hardware.amd_apu,
            "intel_igpu": hardware.intel_igpu,
            "os": hardware.os,
            "architecture": hardware.architecture,
        },
        "access": access,
    })))
}

fn preferred_projector(listing: &[(String, Option<u64>)]) -> Option<&str> {
    let mut candidates: Vec<&str> = listing
        .iter()
        .filter_map(|(path, _)| {
            let name = path.rsplit('/').next()?;
            let lower = name.to_ascii_lowercase();
            (lower.ends_with(".gguf") && lower.contains("mmproj")).then_some(path.as_str())
        })
        .collect();
    candidates.sort_by_key(|path| (!path.to_ascii_lowercase().contains("q8"), *path));
    candidates.first().copied()
}

fn preferred_draft(listing: &[(String, Option<u64>)]) -> Option<&str> {
    let mut candidates: Vec<(&str, Option<u64>)> = listing
        .iter()
        .filter_map(|(path, size)| {
            let name = path.rsplit('/').next()?;
            (!name.to_ascii_lowercase().contains("mmproj")
                && models_store::is_speculative_draft_file(std::path::Path::new(name)))
            .then_some((path.as_str(), *size))
        })
        .collect();
    candidates.sort_by(|(left_path, left_size), (right_path, right_size)| {
        left_size
            .unwrap_or(u64::MAX)
            .cmp(&right_size.unwrap_or(u64::MAX))
            .then_with(|| left_path.cmp(right_path))
    });
    candidates.first().map(|(path, _)| *path)
}

async fn model_trust(
    State(state): State<AppState>,
    Path((repo_owner, repo_name)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let repo_id = format!("{repo_owner}/{repo_name}");
    let trust = hf::model_trust(&state.http, &state.data_dir, &repo_id)
        .await
        .map_err(|error| ApiError::hub(&repo_id, error))?;
    Ok(Json(json!(trust)))
}

async fn model_description(
    State(state): State<AppState>,
    Path((repo_owner, repo_name)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let repo_id = format!("{repo_owner}/{repo_name}");
    let description = hf::model_description(&state.http, &state.data_dir, &repo_id)
        .await
        .map_err(|error| ApiError::hub(&repo_id, error))?;
    Ok(Json(json!({ "description": description })))
}

async fn model_fork_hints(
    State(state): State<AppState>,
    Path((repo_owner, repo_name)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let repo_id = format!("{repo_owner}/{repo_name}");
    let fork_hints = fork_hints::hints_for_repo(&state.http, &state.data_dir, &repo_id)
        .await
        .map_err(|error| ApiError::hub(&repo_id, error))?;
    Ok(Json(
        json!({ "repo_id": repo_id, "fork_hints": fork_hints }),
    ))
}

async fn list_download_jobs(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let jobs = state
        .db
        .list_download_jobs(30)
        .await
        .map_err(ApiError::internal)?;
    let mut data = json!(jobs);
    if let Some(rows) = data.as_array_mut() {
        for (job, row) in jobs.iter().zip(rows) {
            // Only expose the grouping ID. The persisted request is private.
            if job.kind == "gguf"
                && let Some(payload) = &job.payload
                && let Ok(request) = serde_json::from_str::<download::DownloadRequest>(payload)
                && let Some(group) = request.download_group
            {
                row["download_group"] = json!(group);
            }
        }
    }
    Ok(Json(json!({ "data": data })))
}

async fn build_plan(Json(request): Json<BuildPlanRequest>) -> ApiResult<Json<Value>> {
    let plan = build_recipe::plan(request).map_err(ApiError::bad_request)?;
    Ok(Json(json!(plan)))
}

async fn engine_status(
    State(state): State<AppState>,
    Query(query): Query<EngineStatusQuery>,
) -> ApiResult<Json<Value>> {
    let mut status = state
        .runtime
        .engine_status(crate::engine::EngineStatusOptions {
            probe: query.probe.unwrap_or(false),
        })
        .await;
    let dir = state.data_dir;
    let packages = tokio::task::spawn_blocking(move || brazier_runtime::extensions::list(&dir))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    status["extensions"] = json!(packages);
    Ok(Json(status))
}

#[derive(Debug, Deserialize)]
struct EngineStatusQuery {
    probe: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ListRuntimesQuery {
    include_system: Option<bool>,
}

async fn list_runtimes(
    State(state): State<AppState>,
    Query(query): Query<ListRuntimesQuery>,
) -> Json<Value> {
    let include_system = query.include_system.unwrap_or(false);
    let active = state.runtime.active_runtimes().await;
    let entries = if !include_system {
        if let Some(cached) = state.runtimes_cache.lock().await.clone() {
            apply_active_flags(cached, &active)
        } else {
            let loaded = load_runtimes(&state.data_dir, &active, false).await;
            *state.runtimes_cache.lock().await = Some(loaded.clone());
            loaded
        }
    } else {
        load_runtimes(&state.data_dir, &active, true).await
    };
    Json(json!({
        "data": entries,
        "active_binary": active.llama.map(|path| path.display().to_string()),
        "active_mlx_lm_python": active.mlx_lm.map(|path| path.display().to_string()),
        "active_mlx_vlm_python": active.mlx_vlm.map(|path| path.display().to_string()),
        "active_whisper_binary": active.whisper.map(|path| path.display().to_string()),
        "active_streaming_asr_python": active
            .streaming_asr
            .map(|path| path.display().to_string()),
    }))
}

fn apply_active_flags(
    mut entries: Vec<runtimes::RuntimeEntry>,
    active: &runtimes::ActiveRuntimes,
) -> Vec<runtimes::RuntimeEntry> {
    for entry in &mut entries {
        let selected = match entry.engine.as_str() {
            "mlx-lm" => &active.mlx_lm,
            "mlx-vlm" => &active.mlx_vlm,
            "whisper.cpp" | "whisperkit" => &active.whisper,
            "streaming-asr" => &active.streaming_asr,
            "stable-diffusion.cpp" => &active.sdcpp,
            "vllm-omni" | "fish-mlx" => &active.voice,
            _ => &active.llama,
        };
        entry.active = selected.as_ref().is_some_and(|active_path| {
            std::path::Path::new(&entry.path)
                .canonicalize()
                .ok()
                .zip(active_path.canonicalize().ok())
                .is_some_and(|(left, right)| left == right)
                || active_path == std::path::Path::new(&entry.path)
        });
    }
    entries
}

async fn load_runtimes(
    data_dir: &std::path::Path,
    active: &runtimes::ActiveRuntimes,
    include_system: bool,
) -> Vec<runtimes::RuntimeEntry> {
    let data_dir = data_dir.to_path_buf();
    let active = active.clone();
    tokio::task::spawn_blocking(move || {
        runtimes::list(
            &data_dir,
            &active,
            std::env::var("PATH").ok().as_deref(),
            include_system,
        )
    })
    .await
    .unwrap_or_default()
}

async fn hardware() -> Json<Value> {
    Json(json!(crate::hardware::detect()))
}

#[derive(Debug, Deserialize, Default)]
struct ToolchainNeedsQuery {
    custom_runtimes: Option<bool>,
    voice: Option<bool>,
    computer_use: Option<bool>,
    video: Option<bool>,
}

impl ToolchainNeedsQuery {
    fn into_needs(self) -> Option<toolchain_hints::ToolchainNeeds> {
        if self.custom_runtimes.is_none()
            && self.voice.is_none()
            && self.computer_use.is_none()
            && self.video.is_none()
        {
            return None;
        }
        Some(toolchain_hints::ToolchainNeeds {
            custom_runtimes: self.custom_runtimes.unwrap_or(false),
            voice: self.voice.unwrap_or(false),
            computer_use: self.computer_use.unwrap_or(false),
            video: self.video.unwrap_or(false),
        })
    }
}

async fn toolchain_status(Query(needs): Query<ToolchainNeedsQuery>) -> Json<Value> {
    Json(toolchain_hints::toolchain_status_for(needs.into_needs()))
}

#[derive(Debug, Deserialize)]
struct ToolchainSetupRequest {
    #[serde(default)]
    custom_runtimes: bool,
    #[serde(default)]
    voice: bool,
    #[serde(default)]
    computer_use: bool,
    #[serde(default)]
    video: bool,
}

/// Install the fixed, intent-selected Homebrew prerequisites on macOS.
///
/// This deliberately does not accept arbitrary commands or formulas. The
/// action is exposed behind an explicit first-run button and is macOS-only;
/// other platforms continue to receive distro-specific install hints.
async fn setup_toolchain(Json(request): Json<ToolchainSetupRequest>) -> ApiResult<Json<Value>> {
    let os = toolchain_hints::detect_os();
    if !matches!(os.family, toolchain_hints::OsFamily::Macos) {
        return Err(ApiError::bad_request(
            "automatic host setup is currently available on macOS only",
        ));
    }

    let needs = toolchain_hints::ToolchainNeeds {
        custom_runtimes: request.custom_runtimes,
        voice: request.voice,
        computer_use: request.computer_use,
        video: request.video,
    };
    let required = toolchain_hints::required_tool_ids(needs);
    let mut output = Vec::new();
    let mut brew = toolchain_hints::resolve_command("brew");

    if brew.is_none() {
        let install = tokio::process::Command::new("/bin/bash")
            .args([
                "-c",
                "/bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\"",
            ])
            .output()
            .await
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
        output.push(String::from_utf8_lossy(&install.stdout).into_owned());
        output.push(String::from_utf8_lossy(&install.stderr).into_owned());
        if !install.status.success() {
            return Err(ApiError::bad_request(format!(
                "Homebrew installation failed: {}",
                output.join("\n").trim()
            )));
        }
        brew = toolchain_hints::resolve_command("brew");
    }

    let Some(brew) = brew else {
        return Err(ApiError::bad_request(
            "Homebrew finished installing but Brazier could not find `brew`; restart Brazier and try again",
        ));
    };

    let initial_status = toolchain_hints::toolchain_status_for(Some(needs));
    let formulas: Vec<&str> = required
        .iter()
        .copied()
        .filter(|id| matches!(*id, "git" | "cmake" | "uv" | "ffmpeg"))
        .filter(|id| {
            initial_status["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|tool| tool["id"].as_str() == Some(id) && tool["available"] == false)
        })
        .collect();

    if !formulas.is_empty() {
        let install = tokio::process::Command::new(&brew)
            .arg("install")
            .args(&formulas)
            .output()
            .await
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
        output.push(String::from_utf8_lossy(&install.stdout).into_owned());
        output.push(String::from_utf8_lossy(&install.stderr).into_owned());
        if !install.status.success() {
            return Err(ApiError::bad_request(format!(
                "Homebrew dependency setup failed: {}",
                output.join("\n").trim()
            )));
        }
    }

    // Apple ships the C/C++ compiler and headers through Command Line Tools,
    // not Homebrew. Opening Apple's installer completes this one non-formula
    // prerequisite when a source build was requested.
    if needs.custom_runtimes {
        let missing_cpp = initial_status["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|tool| tool["id"].as_str() == Some("cpp") && tool["available"] == false);
        if missing_cpp {
            let command = tokio::process::Command::new("/usr/bin/xcode-select")
                .arg("--install")
                .output()
                .await
                .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
            output.push(String::from_utf8_lossy(&command.stdout).into_owned());
            output.push(String::from_utf8_lossy(&command.stderr).into_owned());
        }
    }

    Ok(Json(json!({
        "status": toolchain_hints::toolchain_status_for(Some(needs)),
        "output": output.join("\n").trim(),
    })))
}

fn runtime_settings_response(mut settings: crate::runtime_settings::RuntimeSettings) -> Value {
    if settings.voice_enabled.is_none() {
        settings.voice_enabled = Some(cfg!(feature = "voice"));
    }
    let saved_key = settings
        .brave_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    settings.brave_api_key = None;
    let mut value = json!(settings);
    value["key_saved"] = json!(saved_key.is_some());
    if let Some(key) = &saved_key
        && let Some((start, _)) = key.char_indices().rev().nth(3)
        && start > 0
    {
        value["brave_key_suffix"] = json!(&key[start..]);
    }
    value["factory_chat_prompt"] = json!(brazier_protocol::prompts::DEFAULT_CHAT);
    value
}

async fn runtime_settings(State(state): State<AppState>) -> Json<Value> {
    let settings = state.runtime.settings().await;
    Json(runtime_settings_response(settings))
}

/// Clear the saved Brave Search API key without replacing any other runtime
/// settings. The response never includes the key itself.
async fn clear_brave_search_key(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let mut settings = state.runtime.settings().await;
    settings.brave_api_key = None;
    let saved = state
        .runtime
        .update_settings(settings)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({
        "cleared": true,
        "key_saved": saved.brave_api_key.is_some(),
    })))
}

const WELCOME_PREFERENCE_KEY: &str = "welcome";

#[derive(Debug, Deserialize)]
struct UpdateWelcomePreference {
    completed: bool,
}

async fn welcome_preference(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let completed = state
        .db
        .application_preference(WELCOME_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?
        .and_then(|value| value["completed"].as_bool())
        .unwrap_or(false);
    Ok(Json(json!({ "completed": completed })))
}

async fn update_welcome_preference(
    State(state): State<AppState>,
    Json(preference): Json<UpdateWelcomePreference>,
) -> ApiResult<Json<Value>> {
    state
        .db
        .set_application_preference(
            WELCOME_PREFERENCE_KEY,
            &json!({ "completed": preference.completed }),
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "completed": preference.completed })))
}

const AGENT_PREFERENCE_KEY: &str = "agent";

#[derive(Debug, Deserialize)]
struct UpdateAgentPreference {
    default_runtime_id: String,
    #[serde(default)]
    power_tools: Vec<String>,
    default_agent_prompt: Option<String>,
    /// Absent keeps the stored text, so an older client does not erase it.
    command_rules: Option<String>,
    hooks: Option<String>,
    #[serde(default)]
    computer_use_targets: Option<Vec<String>>,
}

fn sandbox_is_trusted(state: &AppState) -> bool {
    let caps = state.agent_broker.capabilities();
    caps.isolated && caps.sandboxed_execution
}

async fn load_computer_use_targets_preference(state: &AppState) -> ApiResult<Vec<String>> {
    let stored = state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    Ok(crate::agent_computer::allowed_targets_from_metadata(
        stored.as_ref(),
    ))
}

async fn load_default_agent_runtime_id(state: &AppState) -> ApiResult<String> {
    let stored = state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?
        .and_then(|value| value["default_runtime_id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| crate::agent_types::DEFAULT_AGENT_RUNTIME_ID.to_owned());
    Ok(present_agent_runtime_id(&stored))
}

async fn load_enabled_power_tools(state: &AppState) -> ApiResult<Vec<String>> {
    let stored = state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let default = || {
        crate::agent_tools::DEFAULT_POWER_TOOLS
            .iter()
            .filter(|name| cfg!(unix) || **name != crate::agent_computer::TOOL_NAME)
            .map(|name| (*name).to_owned())
            .collect()
    };
    let Some(list) = stored
        .as_ref()
        .and_then(|value| value["power_tools"].as_array())
    else {
        return Ok(default());
    };
    let names: Vec<String> = list
        .iter()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect();
    // Every power tool used to be on by default, and saving any agent setting
    // stored that list. Without a version it says nothing about the user.
    let version = stored
        .as_ref()
        .and_then(|value| value["power_tools_version"].as_u64());
    let old_default = version.is_none()
        && crate::agent_tools::POWER_TOOLS
            .iter()
            .filter(|name| **name != crate::agent_computer::TOOL_NAME)
            .all(|name| names.iter().any(|saved| saved == name));
    Ok(if old_default { default() } else { names })
}

fn agent_prompt_default(stored: Option<&Value>) -> &str {
    stored
        .and_then(|prefs| prefs["default_agent_prompt"].as_str())
        .filter(|prompt| !prompt.trim().is_empty())
        .unwrap_or(crate::agent_tools::DEFAULT_SYSTEM_PROMPT_TEMPLATE)
}

async fn agent_prompt_template(state: &AppState, custom: Option<String>) -> ApiResult<String> {
    if let Some(custom) = custom {
        return Ok(custom);
    }
    let stored = state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    Ok(agent_prompt_default(stored.as_ref()).to_owned())
}

async fn agent_preference(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let stored = state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let default_runtime_id = stored
        .as_ref()
        .and_then(|value| value["default_runtime_id"].as_str())
        .map(present_agent_runtime_id)
        .unwrap_or_else(|| crate::agent_types::DEFAULT_AGENT_RUNTIME_ID.to_owned());
    let power_tools = load_enabled_power_tools(&state).await?;
    let computer_use_targets = load_computer_use_targets_preference(&state).await?;
    Ok(Json(json!({
        "default_runtime_id": default_runtime_id,
        "default_agent_prompt": agent_prompt_default(stored.as_ref()),
        "factory_agent_prompt": crate::agent_tools::DEFAULT_SYSTEM_PROMPT_TEMPLATE,
        "power_tools": power_tools,
        "computer_use_targets": computer_use_targets,
        "sandbox_trusted": sandbox_is_trusted(&state),
        "command_rules": stored.as_ref().and_then(|value| value["command_rules"].as_str()).unwrap_or_default(),
        "hooks": stored.as_ref().and_then(|value| value["hooks"].as_str()).unwrap_or_default(),
    })))
}

async fn update_agent_preference(
    State(state): State<AppState>,
    Json(preference): Json<UpdateAgentPreference>,
) -> ApiResult<Json<Value>> {
    let raw_runtime_id = preference.default_runtime_id.trim();
    if raw_runtime_id.is_empty() {
        return Err(ApiError::bad_request(
            "default_runtime_id is required. Available: light, heavy",
        ));
    }
    let runtime_id = crate::agent_types::normalize_agent_runtime_id(raw_runtime_id)
        .unwrap_or(raw_runtime_id)
        .to_owned();
    let catalog = agent_runtime_catalog();
    let entry = catalog
        .iter()
        .find(|entry| entry["id"].as_str() == Some(runtime_id.as_str()))
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "unknown agent runtime `{runtime_id}`. Available: {}",
                catalog
                    .iter()
                    .filter_map(|entry| entry["id"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
    if entry["available"].as_bool() == Some(false) {
        let reason = entry["unavailable_reason"]
            .as_str()
            .unwrap_or("that runtime is not available on this machine");
        return Err(ApiError::bad_request(format!(
            "cannot default to agent runtime `{runtime_id}`: {reason}"
        )));
    }
    let known_power: std::collections::HashSet<String> =
        crate::agent_tools::power_tool_names().into_iter().collect();
    let mut power_tools: Vec<String> = preference
        .power_tools
        .into_iter()
        .filter(|name| known_power.contains(name))
        .collect();
    power_tools.sort();
    power_tools.dedup();
    let prompt = agent_prompt_template(&state, preference.default_agent_prompt).await?;
    if prompt.len() > MAX_AGENT_SYSTEM_PROMPT_BYTES {
        return Err(ApiError::bad_request(
            "agent system prompt cannot exceed 64 KiB",
        ));
    }
    let stored = state
        .db
        .application_preference(AGENT_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?
        .unwrap_or_default();
    let keep = |sent: Option<String>, key: &str| {
        sent.unwrap_or_else(|| stored[key].as_str().unwrap_or_default().to_owned())
    };
    let command_rules = keep(preference.command_rules, "command_rules");
    let hooks = keep(preference.hooks, "hooks");
    crate::agent_rules::parse(&command_rules).map_err(ApiError::bad_request)?;
    crate::agent_hooks::parse(&hooks).map_err(ApiError::bad_request)?;
    let custom = (!prompt.trim().is_empty()
        && prompt != crate::agent_tools::DEFAULT_SYSTEM_PROMPT_TEMPLATE)
        .then_some(prompt);
    let computer_use_targets = match preference.computer_use_targets {
        Some(targets) => {
            let cleaned = crate::agent_computer::sanitize_targets(&targets);
            if cleaned.is_empty() {
                crate::agent_computer::DEFAULT_TARGETS
                    .iter()
                    .map(|t| (*t).to_owned())
                    .collect()
            } else {
                cleaned
            }
        }
        None => crate::agent_computer::allowed_targets_from_metadata(Some(&stored)),
    };
    state
        .db
        .set_application_preference(
            AGENT_PREFERENCE_KEY,
            &json!({
                "default_runtime_id": runtime_id,
                "power_tools": power_tools,
                "power_tools_version": 3,
                "computer_use_targets": computer_use_targets,
                "default_agent_prompt": custom,
                "command_rules": command_rules,
                "hooks": hooks,
            }),
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "default_runtime_id": runtime_id,
        "power_tools": power_tools,
        "computer_use_targets": computer_use_targets,
    })))
}

fn agent_runtime_catalog() -> Vec<Value> {
    vec![
        json!({
            "id": crate::agent_types::AGENT_RUNTIME_LIGHT,
            "name": "Light",
            "adapter_api_version": 1,
            "available": true,
            "trust": "broker",
            "capabilities": {
                "streaming": true,
                "tool_calls": true,
                "compaction": true,
                "cancellation": true,
                "session_restore": true,
            }
        }),
        json!({
            "id": crate::agent_types::AGENT_RUNTIME_HEAVY,
            "name": "Heavy",
            "adapter_api_version": 1,
            "available": true,
            "trust": "broker",
            "capabilities": {
                "streaming": true,
                "tool_calls": true,
                "compaction": true,
                "cancellation": true,
                "session_restore": true,
            }
        }),
    ]
}

fn resolve_agent_runtime_id(requested: Option<String>, default_id: &str) -> String {
    requested
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(|value| {
            crate::agent_types::normalize_agent_runtime_id(&value)
                .map(str::to_owned)
                .unwrap_or(value)
        })
        .unwrap_or_else(|| default_id.to_owned())
}

/// Present a stored runtime id. Legacy ids normalize (`simple` → `light`,
/// `powerful` → `heavy`), and unknown catalog entries become Light so a
/// deleted mode cannot fail every tool call on restore.
fn present_agent_runtime_id(runtime_id: &str) -> String {
    let trimmed = runtime_id.trim();
    let id = if trimmed.is_empty() {
        crate::agent_types::DEFAULT_AGENT_RUNTIME_ID
    } else {
        crate::agent_types::normalize_agent_runtime_id(trimmed).unwrap_or(trimmed)
    };
    let available = agent_runtime_catalog().iter().any(|entry| {
        entry["id"].as_str() == Some(id) && entry["available"].as_bool() != Some(false)
    });
    if available {
        id.to_owned()
    } else {
        crate::agent_types::DEFAULT_AGENT_RUNTIME_ID.to_owned()
    }
}

fn present_agent_session(
    mut session: crate::agent_types::AgentSessionRecord,
) -> crate::agent_types::AgentSessionRecord {
    session.runtime_id = present_agent_runtime_id(&session.runtime_id);
    session
}

fn validate_agent_runtime_id(runtime_id: &str) -> ApiResult<Value> {
    let catalog = agent_runtime_catalog();
    let entry = catalog
        .into_iter()
        .find(|entry| entry["id"].as_str() == Some(runtime_id))
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "unknown agent runtime `{runtime_id}`. Available: light, heavy"
            ))
        })?;
    if entry["available"].as_bool() == Some(false) {
        let reason = entry["unavailable_reason"]
            .as_str()
            .unwrap_or("that runtime is not available on this machine");
        return Err(ApiError::bad_request(format!(
            "agent runtime `{runtime_id}` is unavailable: {reason}"
        )));
    }
    Ok(entry)
}

const WORKSPACE_PREFERENCE_KEY: &str = "workspace";

async fn workspace_preference(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let mut modes = state
        .db
        .application_preference(WORKSPACE_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?
        .and_then(|value| {
            serde_json::from_value::<crate::computer_types::WorkspaceModesPreference>(
                value.get("modes").cloned().unwrap_or(value),
            )
            .ok()
        })
        .unwrap_or_default()
        .normalize();
    modes.voice &= voice_enabled(&state).await;
    Ok(Json(json!({ "modes": modes.normalize() })))
}

#[derive(Debug, Deserialize)]
struct UpdateWorkspacePreference {
    modes: crate::computer_types::WorkspaceModesPreference,
}

async fn update_workspace_preference(
    State(state): State<AppState>,
    Json(preference): Json<UpdateWorkspacePreference>,
) -> ApiResult<Json<Value>> {
    let voice_is_enabled = voice_enabled(&state).await;
    let mut stored = preference.modes;
    if !voice_is_enabled {
        // Preserve the user's saved Voice workspace visibility while Voice is
        // disabled in Advanced so toggling other modes does not clear it.
        stored.voice = state
            .db
            .application_preference(WORKSPACE_PREFERENCE_KEY)
            .await
            .map_err(ApiError::internal)?
            .and_then(|value| {
                serde_json::from_value::<crate::computer_types::WorkspaceModesPreference>(
                    value.get("modes").cloned().unwrap_or(value),
                )
                .ok()
            })
            .unwrap_or_default()
            .voice;
    }
    let stored = stored.normalize();
    state
        .db
        .set_application_preference(WORKSPACE_PREFERENCE_KEY, &json!({ "modes": stored }))
        .await
        .map_err(ApiError::internal)?;
    let mut visible = stored;
    visible.voice &= voice_is_enabled;
    Ok(Json(json!({ "modes": visible.normalize() })))
}

pub const COMPUTER_PREFERENCE_KEY: &str = "computer";

/// How many screenshots a computer-use trajectory keeps by default. Fara's
/// reference agent retains the most recent three; more costs context fast.
pub const DEFAULT_MAX_SCREENSHOTS_KEPT: u32 = 3;
const MIN_SCREENSHOTS_KEPT: u32 = 1;
const MAX_SCREENSHOTS_KEPT: u32 = 20;

fn computer_settle_delay(value: Option<&Value>) -> u64 {
    value
        .and_then(|value| value["action_settle_delay_ms"].as_u64())
        .unwrap_or(crate::computer_exec::DEFAULT_ACTION_SETTLE_DELAY_MS)
        .min(crate::computer_exec::MAX_ACTION_SETTLE_DELAY_MS)
}

fn computer_screenshots_kept(value: Option<&Value>) -> u32 {
    value
        .and_then(|value| value["max_screenshots_kept"].as_u64())
        .unwrap_or(u64::from(DEFAULT_MAX_SCREENSHOTS_KEPT))
        .clamp(
            u64::from(MIN_SCREENSHOTS_KEPT),
            u64::from(MAX_SCREENSHOTS_KEPT),
        ) as u32
}

const COMPUTER_USE_RECIPES_JSON: &str = include_str!("../../../model-recipes/computer-use.json");

/// Setup payload for the Computer workspace: built-in Fara/computer-use model
/// recipes plus this host's recommended computer-use model and capabilities.
async fn computer_setup(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let mut recipes: Value =
        serde_json::from_str(COMPUTER_USE_RECIPES_JSON).map_err(ApiError::internal)?;
    let hardware = crate::hardware::detect();
    let catalog = recommendations::catalog(&state.data_dir);
    let memory = crate::hardware::recommendation_memory_bytes(&hardware);
    let tier = memory.and_then(|bytes| catalog.tier_for(bytes));
    let mut recommended = Value::Null;
    if let (Some(memory), Some(tier)) = (memory, tier) {
        let fraction = Some(recommendations::COMPUTER_USE_WEIGHT_FRACTION);
        if let Some(entry) = &tier.computer_use {
            recommended = resolve_repo_recommendation(&state, entry, memory, fraction).await;
        }
        if let Some(rows) = recipes["recipes"].as_array_mut() {
            for recipe in rows {
                let Some(repo) = recipe["gguf_repo"].as_str() else {
                    continue;
                };
                if recommended["repo_id"] == repo {
                    continue;
                }
                // Use the host's budget, not a larger tier's pinned quant.
                if let Some(entry) = catalog
                    .tiers
                    .iter()
                    .filter_map(|tier| tier.computer_use.as_ref())
                    .find(|entry| entry.repo_id == repo && entry.quant.is_none())
                {
                    recipe["local"] =
                        resolve_repo_recommendation(&state, entry, memory, fraction).await;
                }
            }
        }
    }
    let installed_models: Vec<Value> = state
        .runtime
        .models()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .filter(|model| model.capabilities.computer_use)
        .map(|model| serde_json::to_value(model).unwrap_or_else(|_| json!({})))
        .collect();
    let os_permissions = state.computer_broker.os_permissions();
    let stored_preference = state
        .db
        .application_preference(COMPUTER_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let isolated_missing = crate::computer_isolated::missing_requirement();
    let (android, ios_simulator) = tokio::join!(
        crate::computer_android::discover(),
        crate::computer_ios::discover(),
    );
    Ok(Json(json!({
        "recipes": recipes["recipes"],
        "recommended": recommended,
        "hardware": recommendation_hardware(&hardware),
        "tier_gb": tier.map(|tier| tier.min_gb),
        "installed_models": installed_models,
        "targets": ["browser", "desktop", "android", "ios_simulator", "isolated"],
        "permission_modes": ["ask", "browser-only", "skip-permissions", "allow-all"],
        "adapters": [
            { "id": "auto", "label": "Auto", "dialects": ["fara-xml", "openai-tools", "ui-tars", "prompted-json"] },
            { "id": "fara", "label": "Fara", "dialects": ["fara-xml"] },
            { "id": "openai-tools", "label": "OpenAI tools", "dialects": ["openai-tools"] },
            { "id": "ui-tars", "label": "UI-TARS", "dialects": ["ui-tars"] },
            { "id": "prompted-json", "label": "Prompted JSON", "dialects": ["prompted-json"] },
        ],
        "os_permissions": os_permissions,
        "browser": {
            "available": crate::computer_browser::chromium_available(),
            "executable": crate::computer_browser::chromium_executable(),
            "requirement": "Browser sessions need Google Chrome or Chromium. Neither was found on this computer.",
            "env": "BRAZIER_CHROMIUM_PATH",
        },
        "isolated": {
            "available": isolated_missing.is_none(),
            "requirement": isolated_missing,
        },
        "android": android,
        "ios_simulator": ios_simulator,
        "local_control": require_local_control(
            &state,
            &auth,
            &headers,
            client_is_loopback(&client),
        )
        .is_ok(),
        "preferences": {
            "action_settle_delay_ms": computer_settle_delay(stored_preference.as_ref()),
            "max_screenshots_kept": computer_screenshots_kept(stored_preference.as_ref()),
        },
    })))
}

async fn list_computer_devices() -> Json<Value> {
    let isolated_missing = crate::computer_isolated::missing_requirement();
    let (android, ios_simulator) = tokio::join!(
        crate::computer_android::discover(),
        crate::computer_ios::discover(),
    );
    Json(json!({
        "browser": {
            "available": crate::computer_browser::chromium_available(),
            "executable": crate::computer_browser::chromium_executable(),
            "requirement": "Browser sessions need Google Chrome or Chromium.",
        },
        "isolated": {
            "available": isolated_missing.is_none(),
            "requirement": isolated_missing,
        },
        "android": android,
        "ios_simulator": ios_simulator,
    }))
}

fn default_boot_headless() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct BootComputerDevice {
    target: String,
    id: String,
    #[serde(default = "default_boot_headless")]
    headless: bool,
}

async fn boot_computer_device(Json(body): Json<BootComputerDevice>) -> ApiResult<Json<Value>> {
    match body.target.trim() {
        "android" => {
            let device = crate::computer_android::boot_avd(&body.id, body.headless)
                .await
                .map_err(ApiError::bad_request)?;
            Ok(Json(json!({ "target": "android", "device": device })))
        }
        "ios_simulator" => {
            let device = crate::computer_ios::boot_simulator(&body.id)
                .await
                .map_err(ApiError::bad_request)?;
            Ok(Json(json!({ "target": "ios_simulator", "device": device })))
        }
        other => Err(ApiError::bad_request(format!(
            "Unsupported device target `{other}`. Use `android` or `ios_simulator`."
        ))),
    }
}

#[derive(Debug, Deserialize)]
struct ShutdownComputerDevice {
    target: String,
    id: String,
}

async fn shutdown_computer_device(
    Json(body): Json<ShutdownComputerDevice>,
) -> ApiResult<Json<Value>> {
    match body.target.trim() {
        "android" => {
            crate::computer_android::shutdown_emulator(&body.id)
                .await
                .map_err(ApiError::bad_request)?;
            Ok(Json(json!({
                "target": "android",
                "id": body.id,
                "stopped": true,
            })))
        }
        "ios_simulator" => {
            crate::computer_ios::shutdown_simulator(&body.id)
                .await
                .map_err(ApiError::bad_request)?;
            Ok(Json(json!({
                "target": "ios_simulator",
                "id": body.id,
                "stopped": true,
            })))
        }
        other => Err(ApiError::bad_request(format!(
            "Unsupported device target `{other}`. Use `android` or `ios_simulator`."
        ))),
    }
}

async fn list_agent_computer_sessions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_agent_session(&state, &auth, &id).await?;
    let sessions = crate::agent_computer::sessions_for_agent(&state.computer_broker, &id).await;
    Ok(Json(json!({ "sessions": sessions })))
}

async fn computer_preference(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let stored = state
        .db
        .application_preference(COMPUTER_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let action_settle_delay_ms = computer_settle_delay(stored.as_ref());
    state
        .computer_broker
        .set_action_settle_delay_ms(action_settle_delay_ms);
    Ok(Json(json!({
        "action_settle_delay_ms": action_settle_delay_ms,
        "max_screenshots_kept": computer_screenshots_kept(stored.as_ref()),
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateComputerPreference {
    action_settle_delay_ms: u64,
    #[serde(default = "default_max_screenshots_kept")]
    max_screenshots_kept: u32,
}

fn default_max_screenshots_kept() -> u32 {
    DEFAULT_MAX_SCREENSHOTS_KEPT
}

async fn update_computer_preference(
    State(state): State<AppState>,
    Json(preference): Json<UpdateComputerPreference>,
) -> ApiResult<Json<Value>> {
    if preference.action_settle_delay_ms > crate::computer_exec::MAX_ACTION_SETTLE_DELAY_MS {
        return Err(ApiError::bad_request(format!(
            "Computer action settle delay must be between 0 and {} milliseconds.",
            crate::computer_exec::MAX_ACTION_SETTLE_DELAY_MS
        )));
    }
    let max_screenshots_kept = preference
        .max_screenshots_kept
        .clamp(MIN_SCREENSHOTS_KEPT, MAX_SCREENSHOTS_KEPT);
    state
        .db
        .set_application_preference(
            COMPUTER_PREFERENCE_KEY,
            &json!({
                "action_settle_delay_ms": preference.action_settle_delay_ms,
                "max_screenshots_kept": max_screenshots_kept,
            }),
        )
        .await
        .map_err(ApiError::internal)?;
    state
        .computer_broker
        .set_action_settle_delay_ms(preference.action_settle_delay_ms);
    Ok(Json(json!({
        "action_settle_delay_ms": preference.action_settle_delay_ms,
        "max_screenshots_kept": max_screenshots_kept,
    })))
}

pub const MEMORY_PREFERENCE_KEY: &str = "memory";

pub const DEFAULT_MEMORY_RECALL_COUNT: i64 = 6;
pub const DEFAULT_MEMORY_RECALL_CHARS: i64 = 2400;
/// How often a dreaming pass may run. Once a week keeps the store consolidated
/// without spending model time on it every session.
pub const DEFAULT_MEMORY_DREAM_INTERVAL_DAYS: i64 = 7;
/// Upper bound on a customized dreaming prompt, so one pref edit cannot balloon
/// the stored preference blob.
pub const MAX_DREAM_PROMPT_CHARS: usize = 16_384;

fn memory_dreaming(value: Option<&Value>) -> String {
    value
        .and_then(|value| value["dreaming"].as_str())
        .filter(|mode| matches!(*mode, "off" | "auto" | "ask"))
        .unwrap_or("auto")
        .to_owned()
}

fn memory_enabled(value: Option<&Value>) -> bool {
    value
        .and_then(|value| value["enabled"].as_bool())
        .unwrap_or(true)
}

fn memory_dream_interval_days(value: Option<&Value>) -> i64 {
    value
        .and_then(|value| value["dream_interval_days"].as_i64())
        .map(|days| days.clamp(1, 365))
        .unwrap_or(DEFAULT_MEMORY_DREAM_INTERVAL_DAYS)
}

/// Epoch milliseconds of the last dreaming pass (or decline), so the interval
/// survives restarts.
fn memory_last_dream_at(value: Option<&Value>) -> Option<i64> {
    value.and_then(|value| value["last_dream_at"].as_i64())
}

/// Custom dreaming prompt, when the user overrode the built-in default.
fn memory_dream_prompt(value: Option<&Value>) -> Option<String> {
    value
        .and_then(|value| value["dream_prompt"].as_str())
        .filter(|prompt| !prompt.trim().is_empty())
        .map(str::to_owned)
}

/// The caller's memory settings. Memory is each user's own, so this is too:
/// `/api/v1/memories/settings` serves it to any device that can chat, and
/// `/api/v1/preferences/memory` stays for clients that manage the host.
pub(super) fn normalized_memory_preference(stored: Option<&Value>) -> Value {
    json!({
        "enabled": memory_enabled(stored),
        "recall_count": stored
            .and_then(|value| value["recall_count"].as_i64())
            .unwrap_or(DEFAULT_MEMORY_RECALL_COUNT),
        "recall_chars": stored
            .and_then(|value| value["recall_chars"].as_i64())
            .unwrap_or(DEFAULT_MEMORY_RECALL_CHARS),
        "dreaming": memory_dreaming(stored),
        "dream_interval_days": memory_dream_interval_days(stored),
        "last_dream_at": memory_last_dream_at(stored),
        "dream_prompt": memory_dream_prompt(stored),
    })
}

async fn memory_preference(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let stored = auth
        .store(&state)
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(normalized_memory_preference(stored.as_ref())))
}

#[derive(Debug, Deserialize)]
struct UpdateMemoryPreference {
    // A field left out keeps its stored value, so a client that only has an
    // on/off switch can send `enabled` alone.
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    recall_count: Option<i64>,
    #[serde(default)]
    recall_chars: Option<i64>,
    #[serde(default)]
    dreaming: Option<String>,
    #[serde(default)]
    dream_interval_days: Option<i64>,
    #[serde(default)]
    last_dream_at: Option<i64>,
    /// Custom dreaming prompt. `None` keeps the stored value; an empty string
    /// clears the override back to the built-in default.
    #[serde(default)]
    dream_prompt: Option<String>,
}

async fn update_memory_preference(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(preference): Json<UpdateMemoryPreference>,
) -> ApiResult<Json<Value>> {
    let stored = auth
        .store(&state)
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let kept = |field: &str| stored.as_ref().and_then(|value| value[field].as_i64());
    let dreaming = preference
        .dreaming
        .unwrap_or_else(|| memory_dreaming(stored.as_ref()).to_owned())
        .trim()
        .to_ascii_lowercase();
    if !matches!(dreaming.as_str(), "off" | "auto" | "ask") {
        return Err(ApiError::bad_request(format!(
            "Dreaming must be one of off, auto, or ask (got {dreaming})."
        )));
    }
    let recall_count = preference
        .recall_count
        .or_else(|| kept("recall_count"))
        .unwrap_or(DEFAULT_MEMORY_RECALL_COUNT)
        .clamp(0, 100);
    let recall_chars = preference
        .recall_chars
        .or_else(|| kept("recall_chars"))
        .unwrap_or(DEFAULT_MEMORY_RECALL_CHARS)
        .clamp(0, 40_000);
    let dream_interval_days = preference
        .dream_interval_days
        .unwrap_or_else(|| memory_dream_interval_days(stored.as_ref()))
        .clamp(1, 365);
    let enabled = preference
        .enabled
        .unwrap_or_else(|| memory_enabled(stored.as_ref()));
    let last_dream_at = preference
        .last_dream_at
        .or_else(|| memory_last_dream_at(stored.as_ref()));
    // A provided prompt replaces the stored one; an empty string clears the
    // override back to the built-in default; an omitted field keeps the
    // existing override.
    let dream_prompt = match preference.dream_prompt {
        Some(prompt) => {
            let trimmed = prompt.trim();
            if trimmed.chars().count() > MAX_DREAM_PROMPT_CHARS {
                return Err(ApiError::bad_request(format!(
                    "dreaming prompt is too long (max {MAX_DREAM_PROMPT_CHARS} characters)"
                )));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        None => memory_dream_prompt(stored.as_ref()),
    };
    let value = json!({
        "enabled": enabled,
        "recall_count": recall_count,
        "recall_chars": recall_chars,
        "dreaming": dreaming,
        "dream_interval_days": dream_interval_days,
        "last_dream_at": last_dream_at,
        "dream_prompt": dream_prompt,
    });
    auth.store(&state)
        .set_preference(MEMORY_PREFERENCE_KEY, &value)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(value))
}

async fn computer_os_permissions(State(state): State<AppState>) -> Json<Value> {
    Json(json!(state.computer_broker.os_permissions()))
}

async fn request_computer_os_permissions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_local_control(&state, &auth, &headers, client_is_loopback(&client))?;
    let status = state
        .computer_broker
        .request_os_permissions()
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(status)))
}

/// A computer session belongs to the user whose device started it, or to the
/// owner of the agent session that opened it via the `computer_use` tool.
async fn require_computer_session_owner(
    state: &AppState,
    auth: &AuthContext,
    session: &crate::computer_types::ComputerSession,
) -> ApiResult<()> {
    if owns_principal(state, auth, &session.owner_client_id).await {
        return Ok(());
    }
    if let Some(agent_id) = session.owner_client_id.strip_prefix("agent-session:")
        && authorized_agent_session(state, auth, agent_id)
            .await
            .is_ok()
    {
        return Ok(());
    }
    Err(ApiError::not_found("computer session does not exist"))
}

async fn authorized_computer_session(
    state: &AppState,
    auth: &AuthContext,
    id: &str,
) -> ApiResult<crate::computer_types::ComputerSession> {
    let session = state
        .computer_broker
        .get_session(id)
        .await
        .map_err(ApiError::not_found)?;
    require_computer_session_owner(state, auth, &session).await?;
    Ok(session)
}

async fn list_computer_sessions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Json<Value> {
    let mut sessions = Vec::new();
    // The desktop polls this list. Resolve each device once per request
    // even when it owns hundreds of sessions.
    let mut devices = HashMap::new();
    for session in state.computer_broker.list_sessions().await {
        let owner = &session.owner_client_id;
        let allowed = match devices.get(owner) {
            Some(&allowed) => allowed,
            None => {
                let allowed = owns_principal(&state, &auth, owner).await;
                devices.insert(owner.clone(), allowed);
                allowed
            }
        };
        if allowed {
            sessions.push(session);
        }
    }
    Json(json!({ "sessions": sessions }))
}

#[derive(Debug, Deserialize)]
struct CreateComputerSession {
    title: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
    model_id: Option<String>,
    permission_mode: Option<String>,
    viewport: Option<crate::computer_types::ComputerViewport>,
    /// Required for skip-permissions / allow-all. Desktop UI sets this after an
    /// explicit mode choice so a bare bearer token cannot silently elevate.
    #[serde(default)]
    confirm_elevated_permissions: bool,
}

/// Peer address when the server was started with connect-info. Missing peer
/// metadata is untrusted: an alternate server harness must opt into loopback
/// explicitly rather than inheriting elevated authority by omission.
struct ClientAddr(Option<SocketAddr>);

impl<S> FromRequestParts<S> for ClientAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(peer_addr(&parts.extensions)))
    }
}

fn peer_addr(extensions: &axum::http::Extensions) -> Option<SocketAddr> {
    extensions
        .get::<ConnectInfo<crate::tls::Connection>>()
        .map(|ConnectInfo(connection)| connection.addr)
        .or_else(|| {
            extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(addr)| *addr)
        })
}

fn client_is_loopback(client: &ClientAddr) -> bool {
    client
        .0
        // A dual-stack `::` listener reports a client that dialled 127.0.0.1
        // as `::ffff:127.0.0.1`, which is not `is_loopback` until canonical.
        .map(|addr| addr.ip().to_canonical().is_loopback())
        .unwrap_or(false)
}

/// Whether a proxy says it is passing on someone else's request.
fn is_forwarded(headers: &HeaderMap) -> bool {
    ["forwarded", "x-forwarded-for", "x-real-ip"]
        .iter()
        .any(|name| headers.contains_key(*name))
}

fn is_direct_loopback(client: &ClientAddr, headers: &HeaderMap) -> bool {
    client_is_loopback(client) && !is_forwarded(headers)
}

fn require_elevated_permission_step_up(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    elevated: bool,
    confirmed: bool,
    loopback: bool,
) -> ApiResult<()> {
    if !elevated {
        return Ok(());
    }
    if !confirmed {
        return Err(ApiError::bad_request(
            "elevated permission modes require confirm_elevated_permissions=true",
        ));
    }
    require_local_control(state, auth, headers, loopback)
}

fn require_local_control(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    loopback: bool,
) -> ApiResult<()> {
    if !loopback {
        return Err(ApiError::forbidden(
            "this action requires the local desktop",
        ));
    }
    if !auth.owner {
        return Err(ApiError::forbidden(
            "paired clients cannot exercise local desktop authority",
        ));
    }
    let supplied = headers
        .get("x-brazier-local-control")
        .and_then(|value| value.to_str().ok());
    use subtle::ConstantTimeEq as _;
    let trusted_local_control = state
        .local_control_key
        .as_deref()
        .zip(supplied)
        .is_some_and(|(expected, actual)| bool::from(expected.as_bytes().ct_eq(actual.as_bytes())));
    if !trusted_local_control {
        return Err(ApiError::forbidden(
            "elevated permission modes require proof from the local desktop",
        ));
    }
    Ok(())
}

async fn create_computer_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(body): Json<CreateComputerSession>,
) -> ApiResult<Json<Value>> {
    let target = match body.target.as_deref().unwrap_or("browser") {
        "desktop" => crate::computer_types::ComputerTarget::Desktop,
        "isolated" => crate::computer_types::ComputerTarget::Isolated,
        "android" => crate::computer_types::ComputerTarget::Android,
        "ios_simulator" => crate::computer_types::ComputerTarget::IosSimulator,
        _ => crate::computer_types::ComputerTarget::Browser,
    };
    if cfg!(windows) && target != crate::computer_types::ComputerTarget::Android {
        return Err(ApiError::bad_request(
            "Computer Use is unavailable on Windows in this beta (Android ADB devices are supported; Agent mode remains sandboxed and supported).",
        ));
    }
    if target == crate::computer_types::ComputerTarget::Isolated {
        // It runs commands on this computer, so only its own app may start one.
        require_local_control(&state, &auth, &headers, client_is_loopback(&client))?;
        if let Some(missing) = crate::computer_isolated::missing_requirement() {
            return Err(ApiError::bad_request(missing));
        }
    }
    let permission_mode = match body.permission_mode.as_deref().unwrap_or("ask") {
        "browser-only" => crate::computer_types::ComputerPermissionMode::BrowserOnly,
        "skip-permissions" => crate::computer_types::ComputerPermissionMode::SkipPermissions,
        "allow-all" => crate::computer_types::ComputerPermissionMode::AllowAll,
        _ => crate::computer_types::ComputerPermissionMode::Ask,
    };
    let elevated = matches!(
        permission_mode,
        crate::computer_types::ComputerPermissionMode::SkipPermissions
            | crate::computer_types::ComputerPermissionMode::AllowAll
    );
    require_elevated_permission_step_up(
        &state,
        &auth,
        &headers,
        elevated,
        body.confirm_elevated_permissions,
        client_is_loopback(&client),
    )?;
    let session = state
        .computer_broker
        .create_session_for_device(
            body.title,
            target,
            body.model_id,
            permission_mode,
            body.viewport,
            auth.decision_actor_id(),
            body.device_id,
        )
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(session)))
}

async fn get_computer_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_computer_session(&state, &auth, &id).await?;
    Ok(Json(json!(session)))
}

#[derive(Debug, Deserialize)]
struct UpdateComputerSession {
    permission_mode: String,
    /// Required for skip-permissions / allow-all, mirroring session creation so
    /// a bare bearer token cannot silently elevate a live session.
    #[serde(default)]
    confirm_elevated_permissions: bool,
}

async fn update_computer_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateComputerSession>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    let permission_mode = match body.permission_mode.as_str() {
        "browser-only" => crate::computer_types::ComputerPermissionMode::BrowserOnly,
        "skip-permissions" => crate::computer_types::ComputerPermissionMode::SkipPermissions,
        "allow-all" => crate::computer_types::ComputerPermissionMode::AllowAll,
        _ => crate::computer_types::ComputerPermissionMode::Ask,
    };
    let elevated = matches!(
        permission_mode,
        crate::computer_types::ComputerPermissionMode::SkipPermissions
            | crate::computer_types::ComputerPermissionMode::AllowAll
    );
    require_elevated_permission_step_up(
        &state,
        &auth,
        &headers,
        elevated,
        body.confirm_elevated_permissions,
        client_is_loopback(&client),
    )?;
    let session = state
        .computer_broker
        .update_session(&id, permission_mode)
        .await
        .map_err(ApiError::not_found)?;
    Ok(Json(json!(session)))
}

async fn delete_computer_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    authorized_computer_session(&state, &auth, &id).await?;
    state
        .computer_broker
        .delete_session(&id)
        .await
        .map_err(ApiError::not_found)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_computer_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    authorized_computer_session(&state, &auth, &id).await?;
    state
        .computer_broker
        .stop(&id)
        .await
        .map_err(ApiError::not_found)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ComputerSafetyAuthority {
    active: bool,
}

async fn set_computer_safety_authority(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ComputerSafetyAuthority>,
) -> ApiResult<StatusCode> {
    authorized_computer_session(&state, &auth, &id).await?;
    if body.active {
        require_local_control(&state, &auth, &headers, client_is_loopback(&client))?;
    }
    if body.active && !crate::computer_exec::safety_overlay_is_ready(&state.data_dir) {
        return Err(ApiError::bad_request(
            "desktop safety authority requires the always-visible overlay and emergency stop to be READY",
        ));
    }
    state
        .computer_broker
        .set_desktop_authority(&id, body.active)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_all_desktop_authority(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<StatusCode> {
    if !auth.owner {
        return Err(ApiError::forbidden(
            "only the desktop owner may revoke global safety authority",
        ));
    }
    crate::computer_exec::clear_safety_overlay_marker(&state.data_dir);
    state
        .computer_broker
        .revoke_all_desktop_authority()
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_computer_steps(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    let steps = state
        .computer_broker
        .list_steps(&id)
        .await
        .map_err(ApiError::not_found)?;
    let pending = state.computer_broker.pending_browser_approval(&id).await;
    Ok(Json(
        json!({ "steps": steps, "pending_browser_approval":pending }),
    ))
}

#[derive(Debug, Deserialize)]
struct AppendComputerStep {
    role: String,
    content: String,
    thought: Option<String>,
    action: Option<crate::computer_types::ComputerAction>,
    result: Option<crate::computer_types::ComputerActionResult>,
}

async fn append_computer_step(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<AppendComputerStep>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    let step = state
        .computer_broker
        .append_step(
            &id,
            &body.role,
            &body.content,
            body.thought,
            body.action,
            body.result,
        )
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(step)))
}

async fn get_computer_history(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_computer_session(&state, &auth, &id).await?;
    let steps = state
        .computer_broker
        .list_steps(&id)
        .await
        .map_err(ApiError::not_found)?;
    let pending = state.computer_broker.pending_browser_approval(&id).await;
    let memories = session.memories.clone();
    Ok(Json(json!({
        "session": session,
        "steps": steps,
        "pending_browser_approval": pending,
        "memories": memories,
        "thought_count": steps.iter().filter(|step| step.thought.is_some()).count(),
    })))
}

async fn list_computer_memories(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_computer_session(&state, &auth, &id).await?;
    Ok(Json(json!({
        "session_id": id,
        "data": session.memories,
        "memories": session.memories,
    })))
}

#[derive(Debug, Deserialize)]
struct ComputerMemoriesUpdate {
    #[serde(default)]
    memories: Option<Vec<String>>,
    #[serde(default)]
    memory: Option<String>,
}

async fn update_computer_memories(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<ComputerMemoriesUpdate>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    let memories = if let Some(memories) = body.memories {
        state
            .computer_broker
            .set_memories(&id, memories)
            .await
            .map_err(ApiError::bad_request)?
    } else if let Some(fact) = body.memory {
        state
            .computer_broker
            .add_memory(&id, &fact)
            .await
            .map_err(ApiError::bad_request)?
    } else {
        return Err(ApiError::bad_request(
            "Supply either `memories` (replace all) or `memory` (append one fact).",
        ));
    };
    Ok(Json(json!({
        "session_id": id,
        "data": memories,
        "memories": memories,
    })))
}

async fn clear_computer_memories(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    state
        .computer_broker
        .set_memories(&id, Vec::new())
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({ "session_id": id, "deleted": true, "memories": [] }),
    ))
}

async fn computer_screenshot(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    let result = state
        .computer_broker
        .screenshot(&id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(result)))
}

/// Non-recording viewport capture for live polling. The renderer streams this
/// while a browser session is idle so the page appears to render in real time;
/// unlike `computer_screenshot` it never writes a step into the trajectory.
async fn computer_preview(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &id).await?;
    let result = state
        .computer_broker
        .live_screenshot(&id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(result)))
}

/// Live browser screencast. Each SSE `data:` line is a base64 JPEG frame of
/// the current page; the renderer paints the newest frame as it arrives, which
/// is what makes the viewport feel like a real browser rather than a series of
/// stills. Nothing here is recorded into the trajectory.
async fn computer_stream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    authorized_computer_session(&state, &auth, &id).await?;
    let mut frames = state
        .computer_broker
        .subscribe_screencast(&id)
        .await
        .map_err(ApiError::bad_request)?;
    let initial_frame = state.computer_broker.cached_screencast_frame(&id).await;
    // A stream outlives the request that opened it, so a paired device's
    // access is checked again while it runs.
    let mut recheck = tokio::time::interval(Duration::from_secs(2));
    let events = stream! {
        if let Some(data) = initial_frame {
            yield Ok::<Event, Infallible>(Event::default().data(data));
        }
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Ok(data) => yield Ok::<Event, Infallible>(Event::default().data(data)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
                _ = recheck.tick() => {
                    if !computer_use_still_allowed(&state, &auth).await {
                        break;
                    }
                }
            }
        }
    };
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response())
}

/// Whether a caller that was let into Computer Use may still use it.
async fn computer_use_still_allowed(state: &AppState, auth: &AuthContext) -> bool {
    if auth.owner {
        return true;
    }
    match state.db.get_user(&auth.user_id).await {
        Ok(Some(user)) => user.remote_computer_use && (user.is_admin() || user.agent_allowed),
        _ => false,
    }
}

async fn computer_exec_action(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<crate::computer_exec::ComputerExecRequest>,
) -> ApiResult<Json<Value>> {
    authorized_computer_session(&state, &auth, &body.session_id).await?;
    let result = state
        .computer_broker
        .execute(body)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!(result)))
}

#[derive(Debug, Deserialize)]
struct DecideComputerApproval {
    approve: bool,
    #[serde(default)]
    expected_execution_location: Option<brazier_protocol::execution_location::ExecutionLocation>,
}

async fn decide_computer_approval(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<DecideComputerApproval>,
) -> ApiResult<Json<Value>> {
    let session_id = state
        .computer_broker
        .approval_session_id(&id)
        .await
        .map_err(ApiError::not_found)?;
    authorized_computer_session(&state, &auth, &session_id).await?;
    let result = state
        .computer_broker
        .decide_approval(
            &id,
            body.approve,
            body.expected_execution_location.as_ref(),
            auth.decision_actor_id(),
        )
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "result": result })))
}

#[derive(Debug, Deserialize)]
struct ParseFaraRequest {
    text: String,
}

async fn parse_fara_output(Json(body): Json<ParseFaraRequest>) -> ApiResult<Json<Value>> {
    let parsed =
        crate::computer_fara::parse_fara_output(&body.text).map_err(ApiError::bad_request)?;
    Ok(Json(json!({
        "thought": parsed.thought,
        "actions": parsed.actions,
        "raw_tool_calls": parsed.raw_tool_calls,
    })))
}

async fn update_runtime_settings(
    State(state): State<AppState>,
    Json(mut settings): Json<crate::runtime_settings::RuntimeSettings>,
) -> ApiResult<Json<Value>> {
    // GET never returns plaintext `brave_api_key`; preserve the saved key when
    // omitted/null, clear it when explicitly sent as empty, or update it when non-empty.
    match settings.brave_api_key.as_deref().map(str::trim) {
        None => {
            settings.brave_api_key = state.runtime.settings().await.brave_api_key;
        }
        Some("") => {
            settings.brave_api_key = None;
        }
        Some(key) => {
            settings.brave_api_key = Some(key.to_owned());
        }
    }
    let settings = state
        .runtime
        .update_settings(settings)
        .await
        .map_err(ApiError::bad_request)?;
    voice::invalidate_probe_cache();
    streaming_asr::invalidate_probe_cache();
    if !settings.voice_enabled.unwrap_or(cfg!(feature = "voice")) {
        let voice_state = state.runtime.voice_state().await;
        if let Some(active) = voice_state.sessions.active_session().await {
            let _ = voice_state.sessions.end_session(&active.id).await;
        }
    }
    Ok(Json(runtime_settings_response(settings)))
}

async fn list_tools(State(state): State<AppState>) -> Json<Value> {
    Json(tool_registry::combined_catalog(&state.data_dir))
}

#[derive(Debug, Deserialize)]
struct McpServerUpsert {
    id: String,
    name: String,
    #[serde(default)]
    command: String,
    /// Set for a remote server, which has no command.
    #[serde(default)]
    url: Option<String>,
    /// A remote server's access token. Omitted keeps it; empty removes it.
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    /// Omitted on update keeps the saved variables; the server list never
    /// returns their values for a client to send back.
    #[serde(default)]
    env: Option<std::collections::HashMap<String, String>>,
    #[serde(default = "default_true")]
    enabled: bool,
}

impl McpServerUpsert {
    /// The address of a remote server, or `None` for one that runs a command.
    fn remote_url(&self) -> ApiResult<Option<String>> {
        let url = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty());
        match (url, self.command.trim().is_empty()) {
            (Some(url), true) => mcp_remote::parse_url(url)
                .map(|url| Some(url.to_string()))
                .map_err(ApiError::bad_request),
            (None, false) => Ok(None),
            _ => Err(ApiError::bad_request(
                "enter either a command or a server address",
            )),
        }
    }
}

/// Saves a changed access token, or drops the credentials of an address the
/// server no longer has.
async fn save_mcp_access(
    state: &AppState,
    id: &str,
    url: Option<&str>,
    api_key: Option<&str>,
) -> ApiResult<()> {
    let api_key = api_key.map(str::trim);
    let token = api_key.filter(|key| !key.is_empty());
    let stale = url
        .is_none_or(|url| mcp_remote::access(&state.data_dir, id, url) == mcp_remote::Access::None);
    if api_key.is_some() || stale {
        let token = url.and(token);
        mcp_remote::set_token(&state.data_dir, id, url.unwrap_or_default(), token)
            .await
            .map_err(ApiError::internal)?;
    }
    Ok(())
}

/// Starts a sign-in to a remote server. The page has to be opened in a browser
/// on this host, where the provider sends its answer.
async fn sign_in_mcp_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let config = mcp::load(&state.data_dir);
    let url = config
        .find(&id)
        .and_then(|server| server.url.clone())
        .ok_or_else(|| ApiError::bad_request(format!("`{id}` is not a remote MCP server")))?;
    let (data_dir, server) = (state.data_dir.clone(), id.clone());
    let page = mcp_remote::sign_in(&state.data_dir, &id, &url, move || async move {
        if let Err(error) = mcp::refresh_tools(&data_dir, &server).await {
            tracing::warn!(error = %format!("{error:#}"), "could not list MCP tools after sign-in");
        }
    })
    .await
    .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "id": id, "authorize_url": page })))
}

async fn sign_out_mcp_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    save_mcp_access(&state, &id, None, None).await?;
    Ok(Json(json!({ "id": id, "status": "signed-out" })))
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct SkillUpdate {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

fn host_skill(state: &AppState, id: &str) -> Option<agent_skills::Skill> {
    agent_skills::all(&state.data_dir, None)
        .into_iter()
        .find(|skill| skill.id == id)
}

/// Skills on this host. A workspace's own skills belong to its sessions and are
/// not listed.
async fn list_skills(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let skills = agent_skills::all(&state.data_dir, None)
        .into_iter()
        .map(|skill| {
            let mut entry = json!(skill);
            if skill.managed {
                entry["instructions"] =
                    json!(agent_skills::instructions(&skill).unwrap_or_default());
            }
            entry
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "data": skills,
        "directory": agent_skills::managed_dir(&state.data_dir),
    })))
}

async fn create_skill(
    State(state): State<AppState>,
    Json(request): Json<SkillUpdate>,
) -> ApiResult<Json<Value>> {
    let id = request.id.unwrap_or_default();
    if host_skill(&state, &id).is_some() {
        return Err(ApiError::bad_request(format!(
            "a skill named `{id}` already exists"
        )));
    }
    agent_skills::save(
        &state.data_dir,
        &id,
        request.description.as_deref().unwrap_or_default(),
        request.instructions.as_deref().unwrap_or_default(),
    )
    .and_then(|()| agent_skills::set_enabled(&state.data_dir, &id, request.enabled.unwrap_or(true)))
    .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "id": id, "status": "created" })))
}

async fn update_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<SkillUpdate>,
) -> ApiResult<Json<Value>> {
    let Some(skill) = host_skill(&state, &id) else {
        return Err(ApiError::bad_request(format!("unknown skill `{id}`")));
    };
    if request.description.is_some() || request.instructions.is_some() {
        if !skill.managed {
            return Err(ApiError::bad_request(
                "this skill belongs to another app; edit its files instead",
            ));
        }
        let instructions = match request.instructions {
            Some(text) => text,
            None => agent_skills::instructions(&skill).map_err(ApiError::internal)?,
        };
        agent_skills::save(
            &state.data_dir,
            &id,
            request.description.as_deref().unwrap_or(&skill.description),
            &instructions,
        )
        .map_err(ApiError::bad_request)?;
    }
    if let Some(enabled) = request.enabled {
        agent_skills::set_enabled(&state.data_dir, &id, enabled).map_err(ApiError::internal)?;
    }
    Ok(Json(json!({ "id": id, "status": "updated" })))
}

async fn delete_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !host_skill(&state, &id).is_some_and(|skill| skill.managed) {
        return Err(ApiError::bad_request(
            "only skills made in Brazier can be removed here",
        ));
    }
    agent_skills::remove(&state.data_dir, &id).map_err(ApiError::internal)?;
    Ok(Json(json!({ "id": id, "status": "deleted" })))
}

async fn list_mcp_servers(State(state): State<AppState>) -> Json<Value> {
    Json(mcp::catalog(&state.data_dir))
}

async fn create_mcp_server(
    State(state): State<AppState>,
    Json(request): Json<McpServerUpsert>,
) -> ApiResult<Json<Value>> {
    let url = request.remote_url()?;
    let mut config = mcp::load(&state.data_dir);
    if config.servers.iter().any(|server| server.id == request.id) {
        return Err(ApiError::bad_request(format!(
            "MCP server `{}` already exists",
            request.id
        )));
    }
    config.servers.push(mcp::McpServerConfig {
        id: request.id.clone(),
        name: request.name,
        command: request.command,
        url: url.clone(),
        args: request.args,
        env: request.env.unwrap_or_default(),
        enabled: request.enabled,
        tools: Vec::new(),
    });
    mcp::save(&state.data_dir, &config)
        .await
        .map_err(ApiError::internal)?;
    save_mcp_access(
        &state,
        &request.id,
        url.as_deref(),
        request.api_key.as_deref(),
    )
    .await?;
    if request.enabled {
        let _ = mcp::refresh_tools(&state.data_dir, &request.id).await;
    }
    Ok(Json(json!({ "id": request.id, "status": "created" })))
}

async fn update_mcp_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpServerUpsert>,
) -> ApiResult<Json<Value>> {
    let url = request.remote_url()?;
    let mut config = mcp::load(&state.data_dir);
    let Some(server) = config.find_mut(&id) else {
        return Err(ApiError::bad_request(format!("unknown MCP server `{id}`")));
    };
    server.name = request.name;
    server.command = request.command;
    server.url = url.clone();
    server.args = request.args;
    if let Some(env) = request.env {
        server.env = env;
    }
    server.enabled = request.enabled;
    mcp::save(&state.data_dir, &config)
        .await
        .map_err(ApiError::internal)?;
    save_mcp_access(&state, &id, url.as_deref(), request.api_key.as_deref()).await?;
    if request.enabled {
        let _ = mcp::refresh_tools(&state.data_dir, &id).await;
    }
    Ok(Json(json!({ "id": id, "status": "updated" })))
}

async fn delete_mcp_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut config = mcp::load(&state.data_dir);
    let before = config.servers.len();
    config.servers.retain(|server| server.id != id);
    if config.servers.len() == before {
        return Err(ApiError::bad_request(format!("unknown MCP server `{id}`")));
    }
    mcp::save(&state.data_dir, &config)
        .await
        .map_err(ApiError::internal)?;
    save_mcp_access(&state, &id, None, None).await?;
    Ok(Json(json!({ "id": id, "status": "deleted" })))
}

async fn refresh_mcp_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let tools = mcp::refresh_tools(&state.data_dir, &id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "id": id, "tools": tools })))
}

#[derive(Debug, Deserialize)]
struct RuntimeIdRequest {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
struct EnsureLlamaRequest {
    #[serde(default)]
    target: Option<crate::runtime_settings::RuntimeTarget>,
    /// When true, download the latest managed release even if one is installed.
    #[serde(default)]
    force: bool,
}

async fn check_runtime_updates(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let data_dir = state.data_dir.clone();
    let updates = tokio::task::spawn_blocking(move || runtimes::check_source_updates(&data_dir))
        .await
        .map_err(ApiError::internal)?;
    let total = updates.len();
    let available = updates
        .iter()
        .filter(|update| update.update_available)
        .count();
    let pinned = updates.iter().filter(|update| update.pinned).count();
    let failed = updates
        .iter()
        .filter(|update| update.error.is_some())
        .count();
    let up_to_date = updates.iter().filter(|update| update.up_to_date).count();
    Ok(Json(json!({
        "data": updates,
        // Older GPUI builds read `updates`; keep both aliases.
        "updates": updates,
        "summary": {
            "total": total,
            "update_available": available,
            "updates_available": available,
            "up_to_date": up_to_date,
            "pinned": pinned,
            "errors": failed,
            "all_up_to_date": available == 0 && failed == 0,
        },
        "checked_at_ms": brazier_storage::automation_store::now_ms(),
    })))
}

async fn activate_runtime(
    State(state): State<AppState>,
    Json(request): Json<RuntimeIdRequest>,
) -> ApiResult<Json<Value>> {
    let path_env = std::env::var("PATH").ok();
    let active = state.runtime.active_runtimes().await;
    let entry = runtimes::find(
        &state.data_dir,
        path_env.as_deref(),
        &request.id,
        false,
        &active,
    )
    .ok_or_else(|| ApiError::bad_request(format!("unknown runtime `{}`", request.id)))?;
    // Dispatch lives in the runtime, so this endpoint cannot drift out of step
    // with it and file a voice interpreter under llama-server.
    let path = state
        .runtime
        .activate_runtime_entry(&entry)
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_runtimes_cache().await;
    Ok(Json(json!({
        "active_binary": path.display().to_string(),
        "engine": entry.engine,
        "id": entry.id
    })))
}

async fn deactivate_runtime(
    State(state): State<AppState>,
    Json(request): Json<RuntimeIdRequest>,
) -> ApiResult<Json<Value>> {
    let path_env = std::env::var("PATH").ok();
    let active = state.runtime.active_runtimes().await;
    let entry = runtimes::find(
        &state.data_dir,
        path_env.as_deref(),
        &request.id,
        false,
        &active,
    )
    .ok_or_else(|| ApiError::bad_request(format!("unknown runtime `{}`", request.id)))?;
    if !entry.active {
        return Err(ApiError::bad_request(format!(
            "runtime `{}` is not active",
            request.id
        )));
    }
    state
        .runtime
        .deactivate_runtime_entry(&entry)
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_runtimes_cache().await;
    Ok(Json(json!({ "id": entry.id, "deactivated": true })))
}

async fn delete_runtime(
    State(state): State<AppState>,
    Json(request): Json<RuntimeIdRequest>,
) -> ApiResult<Json<Value>> {
    let path_env = std::env::var("PATH").ok();
    let active = state.runtime.active_runtimes().await;
    let entry = runtimes::find(
        &state.data_dir,
        path_env.as_deref(),
        &request.id,
        false,
        &active,
    );
    let was_active = entry.as_ref().is_some_and(|entry| entry.active);
    let engine = entry.as_ref().map(|entry| entry.engine.clone());
    let removed = runtimes::delete(&state.data_dir, &request.id).map_err(ApiError::bad_request)?;
    state
        .runtime
        .release_runtime(&removed)
        .await
        .map_err(ApiError::internal)?;
    let remaining = runtimes::list(
        &state.data_dir,
        &state.runtime.active_runtimes().await,
        path_env.as_deref(),
        false,
    );
    let fallbacks = engine
        .as_deref()
        .map(|engine| {
            runtimes::fallbacks_for_engine(&remaining, engine)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if was_active {
        for fallback in &fallbacks {
            match state.runtime.activate_runtime_entry(fallback).await {
                Ok(_) => break,
                Err(error) => {
                    tracing::warn!(
                        runtime_id = %fallback.id,
                        %error,
                        "could not activate fallback runtime after deletion"
                    );
                }
            }
        }
    }
    let fallback = fallbacks.into_iter().next();
    let _ = reconcile_model_bindings(&state).await;
    state.invalidate_runtimes_cache().await;
    Ok(Json(json!({
        "deleted": request.id,
        "fallback_runtime_id": fallback.map(|entry| entry.id),
    })))
}

#[derive(Debug, Deserialize)]
struct DeleteModelRequest {
    model_id: String,
}

/// Whether weights from the same repository as this GGUF are on their way. They
/// will need the projector and drafters that it leaves behind.
async fn another_build_is_downloading(state: &AppState, model_id: &str) -> ApiResult<bool> {
    let Some(repo) = model_id
        .starts_with("gguf:")
        .then(|| models_store::managed_repo_id(model_id))
        .flatten()
    else {
        return Ok(false);
    };
    let jobs = state
        .db
        .list_download_jobs(1_000)
        .await
        .map_err(ApiError::internal)?;
    Ok(jobs.iter().any(|job| {
        job.kind == "gguf"
            && matches!(job.status.as_str(), "pending" | "downloading" | "paused")
            && job.repo_id.eq_ignore_ascii_case(&repo)
            && !models_store::is_companion_filename(&job.filename)
    }))
}

async fn delete_local_model(
    State(state): State<AppState>,
    Json(request): Json<DeleteModelRequest>,
) -> ApiResult<Json<Value>> {
    let settings = state.runtime.settings().await;
    let extra_paths: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    let _path = models_store::path_for_model_id(&state.data_dir, &request.model_id, &extra_paths)
        .map_err(ApiError::bad_request)?;
    state.runtime.release_model(&request.model_id).await;
    let keep_companions = another_build_is_downloading(&state, &request.model_id).await?;
    models_store::delete_model_with(
        &state.data_dir,
        &request.model_id,
        &extra_paths,
        keep_companions,
    )
    .map_err(ApiError::bad_request)?;
    let _ = model_bindings::clear_binding(&state.data_dir, &request.model_id).await;
    state.invalidate_models_cache().await;
    Ok(Json(json!({ "deleted": request.model_id })))
}

#[derive(Debug, Deserialize)]
struct DeleteProjectorRequest {
    model_id: String,
    #[serde(default)]
    filename: Option<String>,
}

async fn delete_model_projector(
    State(state): State<AppState>,
    Json(request): Json<DeleteProjectorRequest>,
) -> ApiResult<Json<Value>> {
    let settings = state.runtime.settings().await;
    let extra_paths: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    state.runtime.release_model(&request.model_id).await;
    let removed = models_store::delete_projectors(
        &state.data_dir,
        &request.model_id,
        &extra_paths,
        request.filename.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    Ok(Json(json!({
        "deleted": removed
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Deserialize)]
struct AttachProjectorRequest {
    model_id: String,
    source_path: String,
}

async fn attach_model_projector(
    State(state): State<AppState>,
    Json(request): Json<AttachProjectorRequest>,
) -> ApiResult<Json<Value>> {
    let source = request.source_path.trim();
    if source.is_empty() {
        return Err(ApiError::bad_request("choose a projector file"));
    }
    let settings = state.runtime.settings().await;
    let extra_paths: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    let data_dir = state.data_dir.clone();
    let model_id = request.model_id.clone();
    let source = PathBuf::from(source);
    state.runtime.release_model(&model_id).await;
    let copied = tokio::task::spawn_blocking(move || {
        models_store::attach_local_projector(&data_dir, &model_id, &extra_paths, &source)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    Ok(Json(json!({ "path": copied.display().to_string() })))
}

async fn model_bindings_list(State(state): State<AppState>) -> Json<Value> {
    let bindings = reconcile_model_bindings(&state).await;
    Json(json!({ "bindings": bindings.bindings, "defaults": bindings.defaults }))
}

async fn reconcile_model_bindings(state: &AppState) -> model_bindings::ModelRuntimeBindings {
    let path_env = std::env::var("PATH").ok();
    let active = state.runtime.active_runtimes().await;
    let entries = runtimes::list(&state.data_dir, &active, path_env.as_deref(), false);
    let known: HashSet<String> = entries.iter().map(|entry| entry.id.clone()).collect();
    let mut bindings = model_bindings::load(&state.data_dir);
    let changed = bindings.reconcile(&known, |model_id| {
        runtimes::engine_for_model_id(model_id)
            .and_then(|engine| runtimes::fallback_for_engine(&entries, engine))
            .map(|entry| entry.id.clone())
    });
    if changed {
        let _ = model_bindings::save(&state.data_dir, &bindings).await;
    }
    bindings
}

#[derive(Debug, Deserialize)]
struct UpdateModelBindingRequest {
    model_id: String,
    #[serde(default)]
    runtime_id: Option<String>,
}

async fn update_model_binding(
    State(state): State<AppState>,
    Json(request): Json<UpdateModelBindingRequest>,
) -> ApiResult<Json<Value>> {
    let bindings = if let Some(runtime_id) = request.runtime_id.filter(|id| !id.is_empty()) {
        let bindings = state
            .runtime
            .pair_model(&request.model_id, &runtime_id)
            .await
            .map_err(ApiError::bad_request)?;
        state.invalidate_runtimes_cache().await;
        bindings
    } else {
        model_bindings::clear_binding(&state.data_dir, &request.model_id)
            .await
            .map_err(ApiError::internal)?
    };
    Ok(Json(json!({
        "model_id": request.model_id,
        "bindings": bindings.bindings
    })))
}

/// Advanced configuration for every model that has any, plus the kind each
/// installed model takes so the interface knows which fields to offer.
async fn model_settings_list(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let store = model_settings::load(&state.data_dir);
    let models = state.runtime.detected_models().await.unwrap_or_default();
    let mut kinds = std::collections::BTreeMap::new();
    // What a capability returns to when its override is cleared. Everywhere
    // else reports the override itself. Clients also take this field to mean
    // that the daemon stores capability overrides.
    let mut detected_capabilities = std::collections::BTreeMap::new();
    for model in models {
        if store
            .text(&model.id)
            .is_some_and(model_settings::TextProfile::overrides_capabilities)
        {
            detected_capabilities.insert(model.id.clone(), model.capabilities);
        }
        kinds.insert(
            model.id.clone(),
            model_settings::kind_for(&model.id).as_str(),
        );
    }
    Ok(Json(json!({
        "models": store.models,
        "kinds": kinds,
        "detected_capabilities": detected_capabilities,
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateModelSettingsRequest {
    model_id: String,
    profile: model_settings::ModelProfile,
}

/// Store one model's overrides.
///
/// A profile with nothing set is removed rather than saved, so "reset" and
/// "clear every field" reach the same state.
async fn update_model_settings(
    State(state): State<AppState>,
    Json(request): Json<UpdateModelSettingsRequest>,
) -> ApiResult<Json<Value>> {
    let store = model_settings::set_profile(&state.data_dir, &request.model_id, request.profile)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({
        "model_id": request.model_id,
        "models": store.models,
    })))
}

#[derive(Debug, Deserialize)]
struct ResetModelSettingsRequest {
    model_id: String,
}

async fn reset_model_settings(
    State(state): State<AppState>,
    Json(request): Json<ResetModelSettingsRequest>,
) -> ApiResult<Json<Value>> {
    let store = model_settings::clear_profile(&state.data_dir, &request.model_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "model_id": request.model_id,
        "models": store.models,
    })))
}

#[derive(Debug, Deserialize)]
struct ModelPlacementQuery {
    model_id: String,
}

async fn model_placement(
    State(state): State<AppState>,
    Query(query): Query<ModelPlacementQuery>,
) -> ApiResult<Json<Value>> {
    let models = state.runtime.models().await.map_err(ApiError::internal)?;
    let model = models
        .iter()
        .find(|model| model.id == query.model_id)
        .ok_or_else(|| ApiError::not_found("model not found"))?;
    let settings = state.runtime.settings().await;
    let extra: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();

    if models_store::mlx_kind_for_model_id(&query.model_id).is_some() {
        let path = models_store::path_for_model_id(&state.data_dir, &query.model_id, &extra)
            .map_err(ApiError::not_found)?;
        if !path.is_dir() {
            return Err(ApiError::not_found("MLX model directory not found"));
        }
        let total_bytes = sdcpp::path_disk_bytes(&path);
        let memory_budget_bytes = crate::hardware::detect()
            .memory_bytes
            .map(|bytes| bytes.saturating_mul(3) / 4)
            .unwrap_or_default();
        let warning = placement::mlx_memory_warning(total_bytes, memory_budget_bytes);
        return Ok(Json(json!({
            "engine": "mlx",
            "total_bytes": total_bytes,
            "memory_budget_bytes": memory_budget_bytes,
            "fits": total_bytes <= memory_budget_bytes,
            "warning": warning,
        })));
    }

    if runtimes::engine_for_model_id(&query.model_id) == Some(runtimes::ENGINE) {
        let path = models_store::path_for_model_id(&state.data_dir, &query.model_id, &extra)
            .map_err(ApiError::not_found)?;
        if !path.is_file()
            || !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
        {
            return Err(ApiError::not_found("GGUF model file not found"));
        }
        let profile_store = model_settings::load(&state.data_dir);
        let profile = profile_store.text(&query.model_id);
        let hardware = crate::hardware::detect();
        let target = if settings.target == runtime_settings::RuntimeTarget::Auto {
            hardware.recommended_target
        } else {
            settings.target
        };
        let summary = placement::summarize_path(&path);
        let plan = placement::plan_placement(&summary, &hardware, &settings, profile, target)
            .map_err(ApiError::bad_request)?;
        return Ok(Json(
            serde_json::to_value(plan).map_err(ApiError::internal)?,
        ));
    }

    Ok(Json(json!({
        "engine": model.engine,
        "supported": false,
    })))
}

#[derive(Deserialize)]
struct LoadedModelQuery {
    model_id: Option<String>,
}

async fn loaded_model(
    State(state): State<AppState>,
    Query(query): Query<LoadedModelQuery>,
) -> ApiResult<Json<Value>> {
    let Some((model_id, _)) = state
        .runtime
        .find_loaded_chat_model(query.model_id.as_deref())
        .await
    else {
        return Ok(Json(json!({ "model_id": null })));
    };
    let residency = state.runtime.loaded_model_residency(&model_id).await;
    let mut response = serde_json::to_value(residency).map_err(ApiError::internal)?;
    response
        .as_object_mut()
        .expect("model residency serializes as an object")
        .insert("model_id".to_owned(), json!(model_id));
    Ok(Json(response))
}

#[derive(Debug, Deserialize)]
struct ModelChatTemplateQuery {
    model_id: String,
}

/// Return the Jinja chat template embedded in a GGUF, when present.
async fn model_chat_template(
    State(state): State<AppState>,
    Query(query): Query<ModelChatTemplateQuery>,
) -> ApiResult<Json<Value>> {
    let settings = state.runtime.settings().await;
    let extra: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    let path = models_store::path_for_model_id(&state.data_dir, &query.model_id, &extra)
        .map_err(ApiError::bad_request)?;
    if !path.is_file() {
        return Err(ApiError::bad_request(format!(
            "model file not found for {}",
            query.model_id
        )));
    }
    // Only GGUFs carry tokenizer.chat_template metadata Brazier can read.
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
    {
        return Ok(Json(json!({
            "model_id": query.model_id,
            "chat_template": Value::Null,
            "source": "unsupported",
        })));
    }
    let template = crate::gguf_meta::read_chat_template(&path).map_err(ApiError::internal)?;
    Ok(Json(json!({
        "model_id": query.model_id,
        "chat_template": template,
        "source": if template.is_some() { "gguf" } else { "missing" },
    })))
}

#[derive(Debug, Deserialize)]
struct ModelDraftOptionsQuery {
    model_id: String,
}

/// Draft models a model library entry can attach for speculative decoding:
/// same-directory dspark/dflash/draft companions plus smaller installed models
/// of the same tokenizer family.
async fn model_draft_options(
    State(state): State<AppState>,
    Query(query): Query<ModelDraftOptionsQuery>,
) -> ApiResult<Json<Value>> {
    let models = state.runtime.models().await.map_err(ApiError::internal)?;
    let settings = state.runtime.settings().await;
    let extra: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    let store = model_settings::load(&state.data_dir);
    let current = store
        .text(&query.model_id)
        .and_then(|profile| profile.speculative_draft_model.as_deref());
    let options = models_store::draft_options_for_model(
        &state.data_dir,
        &extra,
        &query.model_id,
        &models,
        current,
    );
    Ok(Json(json!(options)))
}

/// Vision projectors a model can load, and the one it loads by default.
async fn model_projector_options(
    State(state): State<AppState>,
    Query(query): Query<ModelDraftOptionsQuery>,
) -> Json<models_store::ProjectorOptions> {
    let settings = state.runtime.settings().await;
    let extra: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    Json(models_store::projector_options_for_model(
        &state.data_dir,
        &extra,
        &query.model_id,
    ))
}

/// Resolve one repository-named recommendation against the Hub.
///
/// The quantisation is chosen here rather than written into the catalogue
/// because it depends on both the machine and what the repository actually
/// publishes. A repository that cannot be reached is not an error — the
/// recommendation is still shown, with the reason it could not be sized.
async fn resolve_repo_recommendation(
    state: &AppState,
    entry: &recommendations::RepoRecommendation,
    memory_bytes: u64,
    weight_fraction: Option<f64>,
) -> Value {
    // Gated without a token cannot install; walk the catalogue's fallback chain
    // to a non-gated alternative. (Without a token the Hub refuses the metadata
    // call that would otherwise detect the gating, so the catalogue flags it.)
    let mut entry = entry;
    if !crate::hf_auth::token_configured(&state.data_dir) {
        while entry.gated {
            let Some(fallback) = entry.fallback.as_deref() else {
                break;
            };
            entry = fallback;
        }
    }
    resolve_repo_recommendation_inner(state, entry, memory_bytes, weight_fraction).await
}

fn recommendation_name_is_moe(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("moe") {
        return true;
    }
    let bytes = lower.as_bytes();
    bytes.windows(2).enumerate().any(|(start, pair)| {
        if pair != b"-a" {
            return false;
        }
        let mut index = start + 2;
        let digits_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == digits_start {
            return false;
        }
        if bytes.get(index) == Some(&b'.') {
            index += 1;
            let fraction_start = index;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
            if index == fraction_start {
                return false;
            }
        }
        bytes.get(index) == Some(&b'b')
    })
}

#[derive(serde::Deserialize)]
struct ShippedRepo {
    gated: bool,
    files: Vec<(String, Option<u64>)>,
}

fn shipped_repo(repo: &str) -> Option<&'static ShippedRepo> {
    static FILES: std::sync::LazyLock<std::collections::HashMap<String, ShippedRepo>> =
        std::sync::LazyLock::new(|| {
            serde_json::from_str(include_str!(
                "../../../model-recipes/recommendation-files.json"
            ))
            .expect("invalid shipped recommendation file metadata")
        });
    FILES.get(repo)
}

async fn resolve_repo_recommendation_inner(
    state: &AppState,
    entry: &recommendations::RepoRecommendation,
    memory_bytes: u64,
    weight_fraction: Option<f64>,
) -> Value {
    let mut resolved = json!({
        "id": entry.id,
        "label": entry.label,
        "repo_id": entry.repo_id,
        "summary": entry.summary,
    });
    if let Some(context) = entry.context_tokens {
        resolved["context_tokens"] = json!(context);
    }
    // A catalogue entry still waiting for a real repository should say so
    // rather than sending anyone to a 404.
    if entry.repo_id.starts_with("TODO") || entry.repo_id.contains("TODO") {
        resolved["unresolved"] = json!("This recommendation has no model set yet.");
        return resolved;
    }

    let listing;
    let listing = if let Some(snapshot) = shipped_repo(&entry.repo_id) {
        resolved["gated"] = json!(snapshot.gated || entry.gated);
        snapshot.files.as_slice()
    } else {
        // Custom catalogues can point to repositories outside the release snapshot.
        let files =
            match hf::list_repo_files(&state.http, &state.data_dir, &entry.repo_id, "main").await {
                Ok(files) => files,
                Err(error) => {
                    resolved["unresolved"] = json!(format!(
                        "Could not reach Hugging Face to size this download: {error}"
                    ));
                    return resolved;
                }
            };
        if let Ok(trust) = hf::model_trust(&state.http, &state.data_dir, &entry.repo_id).await {
            resolved["gated"] = json!(trust.gated);
        }
        listing = files
            .into_iter()
            .map(|file| (file.path, file.size))
            .collect::<Vec<_>>();
        listing.as_slice()
    };

    let choice = match entry.quant.as_deref() {
        Some("by_memory") | None => recommendations::choose_quant_with_fraction(
            listing,
            memory_bytes,
            weight_fraction.unwrap_or(recommendations::WEIGHT_MEMORY_FRACTION),
        ),
        Some(quant) => recommendations::find_quant(listing, quant),
    };
    match choice {
        Some(choice) => {
            let moe = recommendation_name_is_moe(&entry.repo_id)
                || choice
                    .files
                    .iter()
                    .any(|filename| recommendation_name_is_moe(filename));
            resolved["quant"] = json!(choice.quant);
            resolved["files"] = json!(choice.files);
            resolved["bytes"] = json!(choice.bytes);
            resolved["tight"] = json!(choice.tight);
            resolved["moe"] = json!(moe);
        }
        None => {
            resolved["unresolved"] =
                json!("This repository publishes no GGUF weights Brazier can run.");
        }
    }

    // Vision projectors are optional companions, not part of the quant ladder.
    // Discover them for every recommendation instead of maintaining a fragile
    // per-model list. Prefer Q8 when a repository publishes several projectors.
    let discovered_companion = preferred_projector(listing);
    if let Some(companion) = discovered_companion {
        resolved["companion_files"] = json!([companion]);
    }

    // Speculative draft weights are also optional companions, but they are
    // kept separate from projectors so clients can explain what they add.
    // A separate multi-token-prediction head counts as one. Prefer the
    // smallest same-repository draft: publishers commonly expose
    // both a bf16 reference and a much smaller runtime quant. `skip_drafts`
    // opts a recommendation out entirely — some publishers ship a drafter
    // packed in a format mainline llama.cpp cannot load, and a broken optional
    // draft must not be recommended to every installer.
    if !entry.skip_drafts {
        let discovered_draft = preferred_draft(listing);
        if let Some(draft) = discovered_draft {
            resolved["draft_files"] = json!([draft]);
        }

        if !entry.draft_files.is_empty() && discovered_draft.is_none() {
            let published: std::collections::HashSet<&str> =
                listing.iter().map(|(path, _)| path.as_str()).collect();
            let mut drafts: Vec<&str> = Vec::new();
            let mut missing: Vec<&str> = Vec::new();
            for wanted in &entry.draft_files {
                if published.contains(wanted.as_str()) {
                    drafts.push(wanted);
                } else {
                    missing.push(wanted);
                }
            }
            if !drafts.is_empty() {
                resolved["draft_files"] = json!(drafts);
            }
            if !missing.is_empty() {
                resolved["unresolved_drafts"] = json!(format!(
                    "Draft file(s) {} not published by this repository.",
                    missing.join(", ")
                ));
            }
        }
    }

    // Explicit companion files remain supported for catalogue overrides that
    // need a nonstandard projector name.
    if !entry.companion_files.is_empty() && discovered_companion.is_none() {
        let published: std::collections::HashSet<&str> =
            listing.iter().map(|(path, _)| path.as_str()).collect();
        let mut companions: Vec<&str> = Vec::new();
        let mut missing: Vec<&str> = Vec::new();
        for wanted in &entry.companion_files {
            if published.contains(wanted.as_str()) {
                companions.push(wanted);
            } else {
                missing.push(wanted);
            }
        }
        if !companions.is_empty() {
            resolved["companion_files"] = json!(companions);
        }
        if !missing.is_empty() {
            resolved["unresolved_companions"] = json!(format!(
                "Companion file(s) {} not published by this repository.",
                missing.join(", ")
            ));
        }
    }
    resolved
}

/// Resolve a repository-backed recommendation against the available files.
async fn resolve_recommended_repo(
    state: &AppState,
    entry: &recommendations::RepoRecommendation,
    memory: u64,
    weight_fraction: Option<f64>,
) -> Value {
    resolve_repo_recommendation(state, entry, memory, weight_fraction).await
}

fn recommendation_hardware(hardware: &crate::hardware::HardwareInfo) -> Value {
    json!({
        "os": hardware.os,
        "architecture": hardware.architecture,
        "logical_cpus": hardware.logical_cpus,
        "memory_bytes": hardware.memory_bytes,
        "vram_bytes": hardware.vram_bytes,
        "total_vram_bytes": hardware.total_vram_bytes,
        "gpu_offload_memory_bytes": hardware.gpu_offload_memory_bytes,
        "usable_model_memory_bytes": hardware.usable_model_memory_bytes,
        "gpu": hardware.gpu,
        "gpu_arch": hardware.gpu_arch,
        "recommended_memory_bytes": crate::hardware::recommendation_memory_bytes(hardware),
    })
}

/// What to install on this machine, and whether any of it has changed.
async fn model_recommendations(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let hardware = crate::hardware::detect();
    let hardware_info = recommendation_hardware(&hardware);
    let catalog = recommendations::catalog(&state.data_dir);
    let recorded = recommendations::load_state(&state.data_dir);
    let has_token = crate::hf_auth::token_configured(&state.data_dir);
    let voice = if voice_enabled(&state).await {
        match catalog.voice_for(&hardware, has_token) {
            Some(rec) => {
                let mut val = serde_json::to_value(&rec).unwrap_or(Value::Null);
                if let Some(lic) = rec.license.as_ref()
                    && let Some(obj) = val.get_mut("license").and_then(Value::as_object_mut)
                {
                    let accepted =
                        crate::license_store::has_consent(&state.db, &lic.id, &lic.version)
                            .await
                            .unwrap_or(false);
                    obj.insert("accepted".into(), Value::Bool(accepted));
                }
                if let Some(alts) = val.get_mut("alternatives").and_then(Value::as_array_mut) {
                    for (alt_rec, alt_val) in rec.alternatives.iter().zip(alts.iter_mut()) {
                        if let Some(lic) = alt_rec.license.as_ref()
                            && let Some(obj) =
                                alt_val.get_mut("license").and_then(Value::as_object_mut)
                        {
                            let accepted =
                                crate::license_store::has_consent(&state.db, &lic.id, &lic.version)
                                    .await
                                    .unwrap_or(false);
                            obj.insert("accepted".into(), Value::Bool(accepted));
                        }
                    }
                }
                Some(val)
            }
            None => None,
        }
    } else {
        None
    };

    let Some(memory) = crate::hardware::recommendation_memory_bytes(&hardware) else {
        return Ok(Json(json!({
            "memory_bytes": null,
            "tier_gb": null,
            "tier": null,
            "hardware": hardware_info,
            "reason": "This machine did not report how much memory it has, so nothing can be recommended by size.",
            "categories": {},
            "voice": voice,
            "state": recorded,
            "swaps": [],
        })));
    };
    let Some(tier) = catalog.tier_for(memory) else {
        return Ok(Json(json!({
            "memory_bytes": memory,
            "tier_gb": null,
            "tier": null,
            "hardware": hardware_info,
            "reason": format!(
                "{} GB is below the smallest tier Brazier has a recommendation for.",
                memory / (1024 * 1024 * 1024)
            ),
            "categories": {},
            "voice": voice,
            "state": recorded,
            "swaps": [],
        })));
    };

    let mut categories = serde_json::Map::new();
    if let Some(text) = tier.text.as_ref() {
        categories.insert(
            "text".into(),
            resolve_recommended_repo(&state, text, memory, None).await,
        );
    }
    if let Some(computer_use) = tier.computer_use.as_ref() {
        // Computer-use agents hold long screenshot trajectories; their quant
        // is chosen against a tighter weight budget that leaves room for the
        // KV cache the recommended context needs.
        categories.insert(
            "computer_use".into(),
            resolve_recommended_repo(
                &state,
                computer_use,
                memory,
                Some(recommendations::COMPUTER_USE_WEIGHT_FRACTION),
            )
            .await,
        );
    }
    if let Some(agent) = recommendations::resolved_agent(tier) {
        let mut resolved = resolve_repo_recommendation(&state, agent, memory, None).await;
        // When the tier's own agent model cannot run here, say why the chat
        // model is standing in rather than showing two identical cards with no
        // explanation.
        if let Some(note) = recommendations::agent_substitution_note(tier) {
            resolved["substituted"] = json!(note);
        }
        categories.insert("agent".into(), resolved);
    }
    let agent_options: Vec<Value> = futures::future::join_all(
        recommendations::resolved_agent_options(tier)
            .into_iter()
            .map(|agent| resolve_repo_recommendation(&state, agent, memory, None)),
    )
    .await;
    for (name, entry) in [
        ("image", tier.image.as_ref()),
        ("video", tier.video.as_ref()),
    ] {
        let Some(entry) = entry else { continue };
        // Without a token, gated bundles are swapped for the catalogue's
        // non-gated fallback rather than offering an install that cannot work.
        let mut entry = entry;
        if !has_token {
            while let Some(fallback) = entry.fallback.as_deref() {
                entry = fallback;
                if !recommendations::bundle_is_gated(&state.data_dir, entry) {
                    break;
                }
            }
        }
        let mut resolved = serde_json::to_value(entry).unwrap_or_else(|_| json!({}));
        // A bundle id that names nothing installable is a catalogue gap, and
        // showing it as a working button would waste a download attempt.
        let missing: Vec<String> = entry
            .parts
            .iter()
            .map(|part| part.bundle_id.clone())
            .chain(entry.bundle_id.clone())
            .filter(|id| sdcpp_catalog::find(&state.data_dir, id).is_none())
            .collect();
        if !missing.is_empty() {
            resolved["unresolved"] = json!(format!(
                "No installable bundle for {} yet.",
                missing.join(", ")
            ));
        }
        let mut bundle_ids = entry
            .parts
            .iter()
            .map(|part| part.bundle_id.as_str())
            .chain(entry.bundle_id.as_deref());
        let gated = bundle_ids.any(|id| {
            sdcpp_catalog::find(&state.data_dir, id).is_some_and(|bundle| bundle.gated())
        });
        resolved["gated"] = json!(gated);
        let gated_repos: Vec<String> = entry
            .parts
            .iter()
            .map(|part| part.bundle_id.as_str())
            .chain(entry.bundle_id.as_deref())
            .filter_map(|id| sdcpp_catalog::find(&state.data_dir, id))
            .flat_map(|bundle| {
                bundle
                    .components
                    .into_iter()
                    .map(|component| component.repo_id)
            })
            .collect();
        if !gated_repos.is_empty() {
            resolved["gated_repos"] = json!(gated_repos);
        }
        categories.insert(name.into(), resolved);
    }

    let swaps = recommendations::pending_swaps(&catalog, &recorded, tier);
    let memory_source = if hardware.integrated_gpu() {
        "system"
    } else if hardware
        .gpu_offload_memory_bytes
        .or(hardware.vram_bytes)
        .is_some()
    {
        "vram"
    } else {
        "system"
    };
    Ok(Json(json!({
        "memory_bytes": memory,
        "memory_source": memory_source,
        "tier_gb": tier.min_gb,
        "tier": {
            "min_gb": tier.min_gb,
            "memory_bytes": memory,
            "memory_source": memory_source,
            "categories": {
                "text": tier.text.as_ref().map(|entry| entry.label.clone()),
                "agent": recommendations::resolved_agent(tier).map(|entry| entry.label.clone())
                    .or_else(|| tier.text.as_ref().map(|entry| entry.label.clone())),
                "computer_use": tier.computer_use.as_ref().map(|entry| entry.label.clone()),
                "image": tier.image.as_ref().map(|entry| entry.label.clone()),
                "video": tier.video.as_ref().map(|entry| entry.label.clone()),
            },
        },
        "hardware": hardware_info,
        "categories": categories,
        "agent_options": agent_options,
        "voice": voice,
        "state": recorded,
        "swaps": swaps,
    })))
}

async fn recommendation_state(State(state): State<AppState>) -> Json<Value> {
    Json(json!(recommendations::load_state(&state.data_dir)))
}

#[derive(Debug, Deserialize)]
struct SetupBundleInstall {
    bundle_id: String,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StartRecommendationSetupRequest {
    recommendation_id: String,
    categories: Vec<String>,
    #[serde(default)]
    works: Vec<crate::download_queue::QueuedWork>,
    #[serde(default)]
    bundles: Vec<SetupBundleInstall>,
    required_bytes: u64,
    #[serde(default)]
    build: Option<builds::BuildRequest>,
}

fn available_disk_bytes(path: &std::path::Path) -> anyhow::Result<u64> {
    // The folder may not exist yet; its nearest existing ancestor is on the same volume.
    let existing = path
        .ancestors()
        .find(|candidate| candidate.exists())
        .context("disk-space check found no existing folder")?;
    #[cfg(unix)]
    {
        let output = std::process::Command::new("df")
            .args(["-Pk", existing.to_string_lossy().as_ref()])
            .output()
            .context("check free disk space")?;
        anyhow::ensure!(output.status.success(), "disk-space check failed");
        let listing = String::from_utf8_lossy(&output.stdout);
        let line = listing
            .lines()
            .nth(1)
            .context("disk-space check returned no filesystem")?;
        let fields: Vec<_> = line.split_whitespace().collect();
        let available_kib: u64 = fields
            .get(3)
            .context("disk-space check returned an unreadable filesystem")?
            .parse()
            .context("parse available disk space")?;
        Ok(available_kib.saturating_mul(1024))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = existing
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available = 0_u64;
        // SAFETY: `wide` is a NUL-terminated path that outlives the call, and `available` is a valid out pointer.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        anyhow::ensure!(
            ok != 0,
            "disk-space check failed: {}",
            std::io::Error::last_os_error()
        );
        Ok(available)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = existing;
        anyhow::bail!("Brazier cannot verify free disk space on this platform")
    }
}

fn recommendation_label(data_dir: &std::path::Path, id: &str) -> Option<String> {
    let catalog = recommendations::catalog(data_dir);
    for tier in &catalog.tiers {
        if let Some(entry) = tier.text.as_ref()
            && entry.id == id
        {
            return Some(entry.label.clone());
        }
        if let Some(entry) = tier.agent.as_ref()
            && entry.id == id
        {
            return Some(entry.label.clone());
        }
        if let Some(entry) = tier.agent_options.iter().find(|entry| entry.id == id) {
            return Some(entry.label.clone());
        }
        if let Some(entry) = tier.computer_use.as_ref()
            && entry.id == id
        {
            return Some(entry.label.clone());
        }
        for entry in [tier.image.as_ref(), tier.video.as_ref()]
            .into_iter()
            .flatten()
        {
            if entry.id == id {
                return Some(entry.label.clone());
            }
            if let Some(part) = entry.parts.iter().find(|part| part.label == id) {
                return Some(part.label.clone());
            }
        }
    }
    if let Some(voice) = catalog.voice.as_ref()
        && let Some(model) = voice.models.iter().find(|model| model.id == id)
    {
        return Some(model.label.clone());
    }
    for tier in &catalog.voice_tiers {
        if tier.id == id {
            return Some(tier.label.clone().unwrap_or_else(|| tier.id.clone()));
        }
        if let Some(model) = tier.models.iter().find(|model| model.id == id) {
            return Some(model.label.clone());
        }
    }
    None
}

/// Add UI-facing name and progress fields without changing the persisted shape.
fn setup_json(data_dir: &std::path::Path, setup: &recommendations::RecommendationSetup) -> Value {
    let mut value = serde_json::to_value(setup).unwrap_or_else(|_| json!({}));
    let title = recommendation_label(data_dir, &setup.recommendation_id)
        .unwrap_or_else(|| setup.recommendation_id.clone());
    let total = setup.steps.len();
    let completed = setup
        .steps
        .iter()
        .filter(|step| step.status == "completed")
        .count();
    let current = setup
        .steps
        .iter()
        .find(|step| matches!(step.status.as_str(), "running" | "pending"))
        .map(|step| step.label.clone());
    let percent = if total == 0 {
        if matches!(setup.status.as_str(), "completed" | "failed" | "cancelled") {
            100.0
        } else {
            0.0
        }
    } else {
        (completed as f64 / total as f64) * 100.0
    };
    value["title"] = json!(title);
    value["name"] = json!(title);
    value["progress"] = json!({
        "completed": completed,
        "total": total,
        "percent": percent,
        "current_step": current,
        "done": !matches!(setup.status.as_str(), "pending" | "running" | "paused"),
    });
    value["can_cancel"] = json!(matches!(
        setup.status.as_str(),
        "pending" | "running" | "paused"
    ));
    value
}

/// [`setup_json`] with progress measured in bytes. Files differ too much in size
/// to count them: a small companion file would otherwise be half the work.
async fn setup_view(state: &AppState, setup: &recommendations::RecommendationSetup) -> Value {
    let mut value = setup_json(&state.data_dir, setup);
    let (mut done, mut total, mut building) = (0_u64, 0_u64, false);
    for step in &setup.steps {
        if step.kind == "runtime-build" {
            building |= step.status != "completed";
            continue;
        }
        let Some(job_id) = step.job_id.as_deref() else {
            return value;
        };
        let Ok(job) = state.db.get_download_job_public(job_id).await else {
            return value;
        };
        let size = job.total_bytes.and_then(|bytes| u64::try_from(bytes).ok());
        let Some(size) = size.filter(|bytes| *bytes > 0) else {
            // Its size is not known until it starts.
            return value;
        };
        total += size;
        done += if job.status == "completed" {
            size
        } else {
            u64::try_from(job.bytes_downloaded.unwrap_or_default())
                .unwrap_or_default()
                .min(size)
        };
    }
    if total > 0 {
        // Building the engine comes after the downloads and has no size.
        let share = if building { 95.0 } else { 100.0 };
        value["progress"]["percent"] = json!(done as f64 / total as f64 * share);
        value["progress"]["bytes_downloaded"] = json!(done);
        value["progress"]["total_bytes"] = json!(total);
    }
    value
}

/// Serializes every read-modify-write of the recommendation state file, so a
/// setup started while another request is saving progress is not overwritten.
static RECOMMENDATION_STATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Persist an onboarding setup before any transfer is enqueued. Repeating the
/// same request returns its live plan instead of creating duplicate downloads.
async fn start_recommendation_setup(
    State(state): State<AppState>,
    Json(request): Json<StartRecommendationSetupRequest>,
) -> ApiResult<Json<Value>> {
    if request.categories.is_empty() {
        return Err(ApiError::bad_request("choose at least one category"));
    }
    if request.works.is_empty() && request.bundles.is_empty() {
        return Err(ApiError::bad_request("setup has no installable work"));
    }
    for work in &request.works {
        if let crate::download_queue::QueuedWork::Voice(snapshot) = work {
            ensure_fish_license_consent(&state, &snapshot.repo_id)
                .await
                .map_err(ApiError::bad_request)?;
        }
    }
    if let Some(build) = request.build.as_ref()
        && build.engine == "llama.cpp"
    {
        builds::llama_cpp_build_preflight(
            build
                .target
                .unwrap_or(crate::runtime_settings::RuntimeTarget::Cpu),
        )
        .map_err(ApiError::bad_request)?;
    }
    let setup_id = Uuid::new_v4();
    let mut setup_works = request.works.clone();
    for work in &mut setup_works {
        if let crate::download_queue::QueuedWork::Gguf(download) = work {
            download.download_group = Some(setup_id);
        }
    }
    let mut setup_labels: Vec<Option<String>> = vec![None; setup_works.len()];
    for bundle_request in &request.bundles {
        let bundle = sdcpp_catalog::find(&state.data_dir, &bundle_request.bundle_id)
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "unknown model bundle `{}`",
                    bundle_request.bundle_id
                ))
            })?
            .with_variant(bundle_request.variant.as_deref())
            .map_err(ApiError::bad_request)?;
        ensure_license_consent(&state, &bundle)
            .await
            .map_err(ApiError::bad_request)?;
        let label = bundle_request
            .label
            .clone()
            .filter(|label| !label.trim().is_empty())
            .or_else(|| {
                bundle_request
                    .role
                    .as_deref()
                    .filter(|role| !role.trim().is_empty())
                    .map(|role| format!("{} · {}", bundle.label, role))
            });
        setup_labels.push(label);
        setup_works.push(crate::download_queue::QueuedWork::SdcppBundle(Box::new(
            bundle,
        )));
    }
    let required_bytes = request.required_bytes.saturating_add(
        request
            .build
            .as_ref()
            .map(|_| 10 * 1024 * 1024 * 1024_u64)
            .unwrap_or(0),
    );
    let data_dir = state.data_dir.clone();
    let available = tokio::task::spawn_blocking(move || available_disk_bytes(&data_dir))
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!("disk-space check failed: {error}")))?
        .map_err(ApiError::bad_request)?;
    if available < required_bytes {
        return Err(ApiError::bad_request(format!(
            "Not enough free disk space: this setup needs about {} GB, and {} GB is free.",
            required_bytes.div_ceil(1 << 30),
            available >> 30
        )));
    }
    let _state_guard = RECOMMENDATION_STATE_LOCK.lock().await;
    let mut recorded = recommendations::load_state(&state.data_dir);
    if let Some(existing) = recorded.setups.iter().find(|setup| {
        setup.recommendation_id == request.recommendation_id
            && setup.categories == request.categories
            && matches!(setup.status.as_str(), "pending" | "running" | "paused")
    }) {
        return Ok(Json(json!({
            "setup": setup_view(&state, existing).await,
            "existing": true
        })));
    }
    let now = epoch_seconds();
    let mut steps: Vec<_> = setup_works
        .iter()
        .zip(setup_labels.iter())
        .map(
            |(work, custom_label)| recommendations::RecommendationSetupStep {
                label: custom_label.clone().unwrap_or_else(|| work.label()),
                kind: work.kind().to_owned(),
                payload: serde_json::to_value(work).unwrap_or(Value::Null),
                job_id: None,
                status: "pending".to_owned(),
            },
        )
        .collect();
    if let Some(build) = &request.build {
        steps.push(recommendations::RecommendationSetupStep {
            label: format!("Build {}", build.engine),
            kind: "runtime-build".to_owned(),
            payload: serde_json::to_value(build).map_err(ApiError::internal)?,
            job_id: None,
            status: "pending".to_owned(),
        });
    }
    let mut setup = recommendations::RecommendationSetup {
        id: setup_id.to_string(),
        recommendation_id: request.recommendation_id,
        categories: request.categories,
        status: "running".to_owned(),
        steps,
        error: None,
        created_at: now.clone(),
        updated_at: now,
    };
    for (step, work) in setup
        .steps
        .iter_mut()
        .filter(|step| step.kind != "runtime-build")
        .zip(setup_works)
    {
        let payload = serde_json::to_string(&work).map_err(ApiError::internal)?;
        let job = state
            .db
            .create_queued_download_job(crate::db::QueuedDownloadJobInput {
                repo_id: &work.repo_id(),
                filename: &work.filename(),
                revision: &work.revision(),
                kind: work.kind(),
                payload: Some(&payload),
                label: Some(&work.label()),
                status: "pending",
            })
            .await
            .map_err(ApiError::internal)?;
        state
            .download_queue
            .enqueue(crate::download_queue::QueuedDownload {
                job_id: job.id.clone(),
                work,
            })
            .await
            .map_err(ApiError::internal)?;
        step.job_id = Some(job.id);
        step.status = "running".to_owned();
    }
    recorded.setups.push(setup.clone());
    recommendations::save_state(&state.data_dir, &recorded)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "setup": setup_view(&state, &setup).await,
        "existing": false
    })))
}

/// The model id a completed recommendation setup installed, taken from its
/// first completed llama.cpp download step. Repo setups persist each file as
/// `QueuedWork`, so the model id is `gguf:{repo_id}/{filename}` — the same id
/// `listModels` reports for the download.
fn installed_model_id_for_setup(setup: &recommendations::RecommendationSetup) -> Option<String> {
    for step in &setup.steps {
        if step.kind == "runtime-build" || step.status != "completed" {
            continue;
        }
        let Ok(work) =
            serde_json::from_value::<crate::download_queue::QueuedWork>(step.payload.clone())
        else {
            continue;
        };
        match work {
            crate::download_queue::QueuedWork::Gguf(request) if request.engine != "whisper.cpp" => {
                return Some(format!("gguf:{}/{}", request.repo_id, request.filename));
            }
            crate::download_queue::QueuedWork::SdcppBundle(bundle) => {
                return Some(bundle.model_id());
            }
            // The recognizer and the speaking voice only serve the main model.
            crate::download_queue::QueuedWork::Voice(snapshot)
                if voice::is_companion_repo(&snapshot.repo_id) =>
            {
                continue;
            }
            crate::download_queue::QueuedWork::Mlx(snapshot)
            | crate::download_queue::QueuedWork::Voice(snapshot) => {
                return Some(format!("{}:{}", snapshot.engine, snapshot.repo_id));
            }
            _ => continue,
        }
    }
    None
}

/// Persisted plans, reconciled on the way out so the answer is current.
async fn list_recommendation_setups(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let setups = advance_recommendation_setups(&state).await?;
    state.invalidate_runtimes_cache().await;
    let mut data = Vec::with_capacity(setups.len());
    for setup in &setups {
        data.push(setup_view(&state, setup).await);
    }
    Ok(Json(json!({
        "data": data,
        "active": data.iter().filter(|setup| setup["can_cancel"] == true).count(),
    })))
}

/// One persisted setup, reconciled before answering.
async fn get_recommendation_setup(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let setups = advance_recommendation_setups(&state).await?;
    state.invalidate_runtimes_cache().await;
    let setup = setups
        .iter()
        .find(|setup| setup.id == id)
        .ok_or_else(|| ApiError::not_found("no such recommendation setup"))?;
    Ok(Json(json!({ "setup": setup_view(&state, setup).await })))
}

/// How often the daemon moves recommendation setups on by itself.
const SETUP_ADVANCE_INTERVAL_SECS: u64 = 3;

/// Finish recommendation setups on a daemon timer, so a runtime build starts
/// and the installed model becomes the default with no client watching.
pub fn spawn_recommendation_setup_advancer(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(SETUP_ADVANCE_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = advance_recommendation_setups(&state).await {
                tracing::warn!(error = %error.message, "could not advance recommendation setups");
            }
        }
    })
}

/// Whether every download that failed this setup has since been retried, which
/// reopens the setup so it can still build its runtime and apply its defaults.
async fn setup_was_retried(state: &AppState, setup: &recommendations::RecommendationSetup) -> bool {
    let mut retried = false;
    for step in &setup.steps {
        if !matches!(step.status.as_str(), "failed" | "cancelled") {
            continue;
        }
        let Some(job_id) = step.job_id.as_deref() else {
            return false;
        };
        match state.db.get_download_job_public(job_id).await {
            Ok(job) if !matches!(job.status.as_str(), "failed" | "cancelled") => retried = true,
            _ => return false,
        }
    }
    retried
}

/// Reconcile persisted plans from the durable activity rows. The daemon runs
/// this on a timer and on every listing; downloads themselves already resume
/// from those rows, so no client-local state is involved.
async fn advance_recommendation_setups(
    state: &AppState,
) -> ApiResult<Vec<recommendations::RecommendationSetup>> {
    let _state_guard = RECOMMENDATION_STATE_LOCK.lock().await;
    let mut recorded = recommendations::load_state(&state.data_dir);
    let mut changed = false;
    let mut completed = Vec::new();
    let mut builds_to_start = Vec::new();
    for setup in &mut recorded.setups {
        if setup.status == "failed" && setup_was_retried(state, setup).await {
            setup.status = "running".to_owned();
            setup.error = None;
            setup.updated_at = epoch_seconds();
            changed = true;
        }
        if !matches!(setup.status.as_str(), "pending" | "running" | "paused") {
            continue;
        }
        let mut paused = false;
        let mut failed = None;
        let mut complete = true;
        for step in &mut setup.steps {
            let Some(job_id) = step.job_id.as_deref() else {
                complete = false;
                continue;
            };
            let Ok(job) = state.db.get_download_job_public(job_id).await else {
                complete = false;
                continue;
            };
            step.status = job.status.clone();
            match job.status.as_str() {
                "completed" => {}
                "paused" => {
                    paused = true;
                    complete = false;
                }
                "failed" | "cancelled" => {
                    failed = Some(job.error.unwrap_or(job.status));
                    complete = false;
                }
                _ => complete = false,
            }
        }
        let next = if let Some(error) = failed.as_ref() {
            setup.error = Some(error.clone());
            "failed"
        } else if paused {
            "paused"
        } else if complete {
            "completed"
        } else {
            "running"
        };
        if setup.status != next {
            setup.status = next.to_owned();
            setup.updated_at = epoch_seconds();
            changed = true;
        }
        if setup.status == "completed" {
            completed.push((
                setup.categories.clone(),
                setup.recommendation_id.clone(),
                installed_model_id_for_setup(setup),
            ));
            changed = true;
        } else if failed.is_none()
            && !paused
            && setup
                .steps
                .iter()
                .filter(|step| step.kind != "runtime-build")
                .all(|step| step.status == "completed")
        {
            for (step_index, step) in setup.steps.iter().enumerate() {
                if step.kind == "runtime-build"
                    && step.job_id.is_none()
                    && let Ok(request) =
                        serde_json::from_value::<builds::BuildRequest>(step.payload.clone())
                {
                    builds_to_start.push((setup.id.clone(), step_index, request));
                }
            }
        }
    }
    for (setup_id, step_index, request) in builds_to_start {
        match start_setup_build(state, request).await {
            Ok(job_id) => {
                if let Some(setup) = recorded
                    .setups
                    .iter_mut()
                    .find(|setup| setup.id == setup_id)
                    && let Some(step) = setup.steps.get_mut(step_index)
                {
                    step.job_id = Some(job_id);
                    step.status = "running".to_owned();
                    setup.updated_at = epoch_seconds();
                    changed = true;
                }
            }
            Err(error) => {
                if let Some(setup) = recorded
                    .setups
                    .iter_mut()
                    .find(|setup| setup.id == setup_id)
                {
                    setup.status = "failed".to_owned();
                    setup.error = Some(error.message);
                    changed = true;
                }
            }
        }
    }
    for (categories, recommendation_id, model_id) in completed {
        for category in &categories {
            recommendations::record_install(
                &mut recorded,
                category.clone(),
                recommendation_id.clone(),
                model_id.clone(),
                epoch_seconds(),
            );
            state
                .runtime
                .apply_recommended_default(category, model_id.as_deref())
                .await
                .map_err(ApiError::internal)?;
        }
    }
    if changed {
        state.invalidate_runtimes_cache().await;
        recommendations::save_state(&state.data_dir, &recorded)
            .await
            .map_err(ApiError::internal)?;
    }
    Ok(recorded.setups)
}

/// Cancel every unfinished child of a recommendation plan. Completed files are
/// deliberately retained so a later setup can reuse them safely.
async fn cancel_recommendation_setup(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _state_guard = RECOMMENDATION_STATE_LOCK.lock().await;
    let mut recorded = recommendations::load_state(&state.data_dir);
    let setup = recorded
        .setups
        .iter_mut()
        .find(|setup| setup.id == id)
        .ok_or_else(|| ApiError::bad_request("no such recommendation setup"))?;
    if !matches!(setup.status.as_str(), "pending" | "running" | "paused") {
        return Err(ApiError::bad_request(
            "that recommendation setup is already settled",
        ));
    }
    for step in &mut setup.steps {
        let Some(job_id) = step.job_id.as_deref() else {
            continue;
        };
        if let Ok(job) = state.db.get_download_job_public(job_id).await
            && matches!(job.status.as_str(), "pending" | "downloading" | "paused")
        {
            if job.kind == "runtime-build" {
                if let Some(build_id) = job.payload.as_deref() {
                    state.active_builds.cancel(build_id);
                }
            } else {
                state.active_downloads.cancel(job_id);
            }
            let _ = state.db.cancel_download_job(job_id).await;
            step.status = "cancelled".to_owned();
        }
    }
    setup.status = "cancelled".to_owned();
    setup.updated_at = epoch_seconds();
    recommendations::save_state(&state.data_dir, &recorded)
        .await
        .map_err(ApiError::internal)?;
    let cancelled = recorded
        .setups
        .iter()
        .find(|setup| setup.id == id)
        .map(|setup| setup_json(&state.data_dir, setup));
    Ok(Json(json!({
        "cancelled": id,
        "setup": cancelled,
        "summary": "Recommendation setup cancelled; completed downloads were kept.",
    })))
}

async fn start_setup_build(state: &AppState, request: builds::BuildRequest) -> ApiResult<String> {
    let label = format!("Build {}", request.engine);
    let job = state
        .db
        .create_queued_download_job(crate::db::QueuedDownloadJobInput {
            repo_id: &request.repository,
            filename: "runtime source build",
            revision: &request.revision,
            kind: "runtime-build",
            payload: None,
            label: Some(&label),
            status: "pending",
        })
        .await
        .map_err(ApiError::internal)?;
    let job_id = job.id.clone();
    let db = state.db.clone();
    let active_builds = state.active_builds.clone();
    let build_slots = state.build_slots.clone();
    let data_dir = state.data_dir.clone();
    let runtime = state.runtime.clone();
    tokio::spawn(async move {
        let _ = db
            .update_download_job_message(&job_id, "Waiting for the build slot")
            .await;
        let Ok(slot) = build_slots.acquire_owned().await else {
            let _ = db.fail_download_job(&job_id, "build queue is closed").await;
            return;
        };
        if db
            .get_download_job_public(&job_id)
            .await
            .is_ok_and(|job| job.status == "cancelled")
        {
            return;
        }
        if db.start_download_job(&job_id).await.is_err() {
            // Cancellation may win between the durable-state check above and
            // this transition. Never run native build commands after that.
            return;
        }
        let progress_db = db.clone();
        let progress_id = job_id.clone();
        let result = builds::run_build_with_progress(
            &data_dir,
            request,
            &active_builds,
            Box::new(move |event| {
                let db = progress_db.clone();
                let id = progress_id.clone();
                if let Some(build_id) = event
                    .result
                    .as_ref()
                    .and_then(|value| value.get("build_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    tokio::spawn(async move {
                        let _ = db.set_download_job_payload(&id, &build_id).await;
                    });
                } else if let Some(percent) = event.percent {
                    tokio::spawn(async move {
                        let _ = db
                            .update_download_job_progress(&id, percent.round() as u64, Some(100))
                            .await;
                    });
                } else if event.phase != "log"
                    && let Some(message) = event.message
                {
                    tokio::spawn(async move {
                        let _ = db.update_download_job_message(&id, &message).await;
                    });
                }
            }),
        )
        .await;
        match result {
            Ok(binary) => {
                if let Err(error) = db.complete_download_job(&job_id, "", 100).await {
                    tracing::warn!(
                        job_id = %job_id,
                        error = %error,
                        "build finished after its durable job was settled"
                    );
                    return;
                }
                let active = runtime.active_runtimes().await;
                if let Some(entry) = runtimes::list(&data_dir, &active, None, false)
                    .into_iter()
                    .find(|entry| entry.path == binary.display().to_string())
                {
                    let _ = runtime.activate_runtime_entry(&entry).await;
                }
            }
            Err(report) => {
                let _ = db.fail_download_job(&job_id, &report.message).await;
            }
        }
        drop(slot);
    });
    Ok(job.id)
}

#[derive(Debug, Deserialize)]
struct UpdateRecommendationStateRequest {
    /// Stop mentioning changed recommendations entirely.
    #[serde(default)]
    suppressed: Option<bool>,
    /// A recommendation id that was offered as a swap and declined.
    #[serde(default)]
    dismiss: Option<String>,
}

async fn update_recommendation_state(
    State(state): State<AppState>,
    Json(request): Json<UpdateRecommendationStateRequest>,
) -> ApiResult<Json<Value>> {
    let _state_guard = RECOMMENDATION_STATE_LOCK.lock().await;
    let mut recorded = recommendations::load_state(&state.data_dir);
    if let Some(suppressed) = request.suppressed {
        recorded.suppressed = suppressed;
    }
    if let Some(dismiss) = request.dismiss
        && !recorded.dismissed.contains(&dismiss)
    {
        recorded.dismissed.push(dismiss);
    }
    recommendations::save_state(&state.data_dir, &recorded)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!(recorded)))
}

#[derive(Debug, Deserialize)]
struct RecordRecommendationInstallRequest {
    /// `text`, `agent`, `image`, `video`, or `voice`.
    category: String,
    recommendation_id: String,
    #[serde(default)]
    model_id: Option<String>,
}

/// Record that a category was set up from a recommendation.
///
/// Only categories recorded here are ever mentioned again when the
/// recommendation changes; a model chosen deliberately from Discover is nobody's
/// business to second-guess.
async fn record_recommendation_install(
    State(state): State<AppState>,
    Json(request): Json<RecordRecommendationInstallRequest>,
) -> ApiResult<Json<Value>> {
    let _state_guard = RECOMMENDATION_STATE_LOCK.lock().await;
    let mut recorded = recommendations::load_state(&state.data_dir);
    recommendations::record_install(
        &mut recorded,
        request.category.clone(),
        request.recommendation_id.clone(),
        request.model_id.clone(),
        epoch_seconds(),
    );
    recommendations::save_state(&state.data_dir, &recorded)
        .await
        .map_err(ApiError::internal)?;
    // Welcome-flow installs become the defaults for their modes, so the app
    // comes up using what it just downloaded.
    state
        .runtime
        .apply_recommended_default(&request.category, request.model_id.as_deref())
        .await
        .map_err(ApiError::internal)?;
    state.invalidate_runtimes_cache().await;
    Ok(Json(json!(recorded)))
}

/// Seconds since the Unix epoch, as a string.
///
/// The same shape conversation exports already use, so no date library is
/// pulled in for one field.
fn epoch_seconds() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("@{now}")
}

async fn list_adapters(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "data": adapters::list(&state.data_dir) }))
}

#[derive(Debug, Deserialize)]
struct RegisterAdapterRequest {
    kind: String,
    path: String,
    #[serde(default)]
    name: Option<String>,
}

/// Point Brazier at an adapter already on disk, without copying it.
async fn register_adapter(
    State(state): State<AppState>,
    Json(request): Json<RegisterAdapterRequest>,
) -> ApiResult<Json<Value>> {
    let kind = adapters::AdapterKind::parse(&request.kind)
        .ok_or_else(|| ApiError::bad_request(format!("unknown adapter kind `{}`", request.kind)))?;
    let adapter = adapters::register(
        &state.data_dir,
        kind,
        std::path::Path::new(&request.path),
        request.name,
    )
    .await
    .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "adapter": adapter })))
}

#[derive(Debug, Deserialize)]
struct AdapterIdRequest {
    id: String,
}

async fn forget_adapter(
    State(state): State<AppState>,
    Json(request): Json<AdapterIdRequest>,
) -> ApiResult<Json<Value>> {
    adapters::forget(&state.data_dir, &request.id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "id": request.id, "forgotten": true })))
}

async fn delete_adapter(
    State(state): State<AppState>,
    Json(request): Json<AdapterIdRequest>,
) -> ApiResult<Json<Value>> {
    adapters::delete(&state.data_dir, &request.id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "id": request.id, "deleted": true })))
}

#[derive(Debug, Deserialize)]
struct DownloadAdapterRequest {
    kind: String,
    repo_id: String,
    filename: String,
    #[serde(default = "default_revision")]
    revision: String,
}

fn default_revision() -> String {
    "main".to_owned()
}

async fn download_adapter(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<DownloadAdapterRequest>,
) -> Response {
    let Some(kind) = adapters::AdapterKind::parse(&request.kind) else {
        return ApiError::bad_request(format!("unknown adapter kind `{}`", request.kind))
            .into_response();
    };

    if !query.stream {
        let result = download::download_adapter_with_progress(
            &state.http,
            download::AdapterDownload {
                data_dir: &state.data_dir,
                kind,
                repo_id: &request.repo_id,
                revision: &request.revision,
                filename: &request.filename,
                cancel: None,
            },
            Box::new(|_| {}),
        )
        .await;
        return match result {
            Ok(result) => (StatusCode::OK, Json(json!(result))).into_response(),
            Err(error) => ApiError::bad_request(error).into_response(),
        };
    }

    let (tx, rx) = progress_channel();
    let http = state.http.clone();
    let data_dir = state.data_dir.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let result = download::download_adapter_with_progress(
            &http,
            download::AdapterDownload {
                data_dir: &data_dir,
                kind,
                repo_id: &request.repo_id,
                revision: &request.revision,
                filename: &request.filename,
                cancel: None,
            },
            Box::new(move |event| push_progress(&progress_tx, event)),
        )
        .await;
        if let Err(error) = result {
            push_progress(&tx, ProgressEvent::error(error.to_string()));
        }
    });
    progress_sse(rx)
}

#[derive(Debug, Deserialize)]
struct PrepareModelRequest {
    model_id: String,
    #[serde(default)]
    mode: Option<String>,
}

/// Ask before a model change that would cut something off. Another user's
/// request is never cut off: the change waits in line behind it. Choosing the
/// model that is already serving changes nothing, so it needs no answer.
async fn check_model_change(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    next: Option<(&str, bool)>,
) -> ApiResult<()> {
    if headers
        .get("x-brazier-confirm-interrupt")
        .is_some_and(|value| value == "true")
    {
        return Ok(());
    }
    let interrupts = state.gpu_queue.active_user().as_deref() == Some(auth.user_id.as_str())
        || !state.agent_runs.active.lock().await.is_empty();
    if !interrupts {
        return Ok(());
    }
    if let Some((model_id, agent_mode)) = next
        && !state.model_loads.active()
        && !state
            .runtime
            .prepare_would_reload(model_id, agent_mode)
            .await
    {
        return Ok(());
    }
    Err(ApiError::coded(
        StatusCode::CONFLICT,
        "model_change_interrupts",
        "Changing models will interrupt running tasks. Confirm to continue.",
        Value::Null,
    ))
}

const LOAD_CANCELLED: &str = "Model loading was cancelled.";

#[derive(Debug, Default, Deserialize)]
struct CancelModelLoad {
    model_id: Option<String>,
}

/// Stop the caller's own load of this model, or of any model, whether it is
/// running or still waiting for a turn. Answers once the GPU is free of it.
async fn cancel_model_load(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<CancelModelLoad>,
) -> Json<Value> {
    let cancelled = state
        .model_loads
        .cancel(&auth.user_id, query.model_id.as_deref())
        .await;
    Json(json!({ "cancelled": cancelled }))
}

async fn unload_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<serde_json::Value>> {
    check_model_change(&state, &auth, &headers, None).await?;
    let _turn = state.gpu_queue.enter(&auth.user_id).await;
    state.runtime.unload_chat_model().await;
    Ok(Json(json!({ "status": "unloaded" })))
}

/// Load a model in the caller's GPU turn. Loading replaces the model in use,
/// so it waits like the requests it would otherwise cut off, sending the
/// `queued` phase meanwhile. The turn is held until the load itself ends or
/// its user cancels it, whether or not the client is still listening.
async fn prepare_in_turn(
    state: &AppState,
    auth: &AuthContext,
    model_id: &str,
    agent_mode: bool,
) -> ApiResult<mpsc::Receiver<anyhow::Result<StreamEvent>>> {
    let (tx, rx) = mpsc::channel(64);
    // Declared before the permit so the GPU is free by the time a caller
    // waiting on the cancellation hears that it is over.
    let mut loading = state.model_loads.begin(&auth.user_id, model_id);
    let drain = |mut source: mpsc::Receiver<anyhow::Result<StreamEvent>>,
                 mut loading: crate::model_loads::Loading,
                 permit: crate::fair_queue::Permit,
                 tx: mpsc::Sender<anyhow::Result<StreamEvent>>| async move {
        let _permit = permit;
        loop {
            let item = tokio::select! {
                item = source.recv() => item,
                () = loading.cancelled() => {
                    // Closing the source is what stops the engine.
                    drop(source);
                    let _ = tx.send(Err(anyhow::anyhow!(LOAD_CANCELLED))).await;
                    break;
                }
            };
            let Some(item) = item else { break };
            let _ = tx.send(item).await;
        }
        drop(_permit);
        drop(loading);
    };
    match state.gpu_queue.try_enter(&auth.user_id) {
        // Free host: start now, so a model that cannot load answers with an
        // error status.
        Ok(permit) => {
            let source = state
                .runtime
                .prepare_model_stream_for_user(model_id, agent_mode, Some(auth.user_id.clone()))
                .await
                .map_err(ApiError::from_anyhow)?;
            tokio::spawn(drain(source, loading, permit, tx));
        }
        Err(ticket) => {
            let (state, user_id, model_id) =
                (state.clone(), auth.user_id.clone(), model_id.to_owned());
            tokio::spawn(async move {
                let notice = StreamEvent::Load {
                    phase: "queued".to_owned(),
                    message: QUEUED_MESSAGE.to_owned(),
                };
                if tx.send(Ok(notice)).await.is_err() {
                    return;
                }
                let permit = tokio::select! {
                    permit = ticket.wait() => permit,
                    () = tx.closed() => return,
                    () = loading.cancelled() => {
                        let _ = tx.send(Err(anyhow::anyhow!(LOAD_CANCELLED))).await;
                        return;
                    }
                };
                // Removed from the host while waiting: nothing is loaded.
                if !matches!(state.db.get_user(&user_id).await, Ok(Some(_))) {
                    let _ = tx.send(Err(anyhow::anyhow!("user does not exist"))).await;
                    return;
                }
                match state
                    .runtime
                    .prepare_model_stream_for_user(&model_id, agent_mode, Some(user_id.clone()))
                    .await
                {
                    Ok(source) => drain(source, loading, permit, tx).await,
                    Err(error) => {
                        let _ = tx.send(Err(error)).await;
                    }
                }
            });
        }
    }
    Ok(rx)
}

async fn prepare_model(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<StreamQuery>,
    headers: HeaderMap,
    Json(request): Json<PrepareModelRequest>,
) -> ApiResult<Response> {
    let agent_mode = request.mode.as_deref() == Some("agent");
    check_model_change(
        &state,
        &auth,
        &headers,
        Some((&request.model_id, agent_mode)),
    )
    .await?;
    if !query.stream {
        let mut rx = prepare_in_turn(&state, &auth, &request.model_id, agent_mode).await?;
        while let Some(item) = rx.recv().await {
            if let Err(error) = item {
                if error.to_string() == LOAD_CANCELLED {
                    return Err(ApiError::cancelled(LOAD_CANCELLED));
                }
                return Err(ApiError::from_anyhow(error));
            }
        }
        state.invalidate_runtimes_cache().await;
        let residency = state
            .runtime
            .loaded_model_residency(&request.model_id)
            .await;
        return Ok(Json(json!({
            "status": "ready",
            "model_id": request.model_id,
            "residency": residency,
        }))
        .into_response());
    }

    let mut event_rx = prepare_in_turn(&state, &auth, &request.model_id, agent_mode).await?;
    let model_id = request.model_id.clone();
    let cache_state = state.clone();
    let events = stream! {
        while let Some(item) = event_rx.recv().await {
            match item {
                Ok(StreamEvent::Load { phase, message }) => {
                    let chunk = json!({
                        "model_id": model_id,
                        "phase": phase,
                        "message": message,
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(_) => {}
                Err(error) => {
                    let fork_hints = error
                        .downcast_ref::<ModelLoadError>()
                        .map(|load| load.fork_hints.clone());
                    let mut body = json!({ "error": { "message": error.to_string() } });
                    if let Some(fork_hints) = fork_hints.filter(|hints| !hints.is_empty()) {
                        body["brazier"] = json!({ "fork_hints": fork_hints });
                    }
                    yield Ok::<Event, Infallible>(Event::default().data(body.to_string()));
                    return;
                }
            }
        }
        cache_state.invalidate_runtimes_cache().await;
        let residency = cache_state.runtime.loaded_model_residency(&model_id).await;
        let done = json!({
            "status": "ready",
            "model_id": model_id,
            "residency": residency,
        });
        yield Ok::<Event, Infallible>(Event::default().data(done.to_string()));
    };
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response())
}

async fn model_library_path_suggestions(State(state): State<AppState>) -> Json<Value> {
    let settings = state.runtime.settings().await;
    Json(json!({
        "configured": settings.extra_model_library_paths,
        "unavailable": settings
            .extra_model_library_paths
            .iter()
            .filter(|path| !std::path::Path::new(path).is_dir())
            .collect::<Vec<_>>(),
        "suggestions": crate::model_library::library_path_suggestions(&settings.extra_model_library_paths),
    }))
}

#[derive(Debug, Deserialize)]
struct StreamQuery {
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct ManagedStatusQuery {
    /// Bypass the release-cache window and refresh upstream now.
    #[serde(default)]
    force: bool,
}

fn managed_release_status(
    cached: crate::github_releases::CachedRelease,
) -> (Option<String>, bool, bool) {
    let pointer_unresolved = cached
        .release
        .as_ref()
        .is_some_and(|release| release.needs_build_pointer_resolution());
    let latest_tag = cached
        .release
        .as_ref()
        .map(|release| release.effective_tag().to_owned());
    (latest_tag, cached.refreshing, pointer_unresolved)
}

fn progress_channel() -> (
    mpsc::UnboundedSender<ProgressEvent>,
    mpsc::UnboundedReceiver<ProgressEvent>,
) {
    mpsc::unbounded_channel()
}

fn push_progress(tx: &mpsc::UnboundedSender<ProgressEvent>, event: ProgressEvent) {
    let _ = tx.send(event);
}

fn progress_sse(mut rx: mpsc::UnboundedReceiver<ProgressEvent>) -> Response {
    let events = stream! {
        while let Some(event) = rx.recv().await {
            let terminal = event.done == Some(true);
            let payload = serde_json::to_string(&event).unwrap_or_else(|_| "{}".into());
            yield Ok::<Event, Infallible>(Event::default().data(payload));
            if terminal {
                break;
            }
        }
    };
    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response()
}

async fn managed_llama_status(
    State(state): State<AppState>,
    Query(query): Query<ManagedStatusQuery>,
) -> ApiResult<Json<Value>> {
    // Local install state answers immediately; the upstream tag is filled in
    // from cache, with `latest_pending` telling the UI a check is still running.
    let cached = llama::cached_release_tag(
        &state.http,
        query.force,
        state.runtime.settings().await.llama_release_channel,
    );
    let (latest_tag, latest_pending, pointer_unresolved) = managed_release_status(cached);

    let targets: Vec<Value> = llama::managed_targets_for_platform()
        .iter()
        .map(|target| {
            let id = target.as_str();
            let installed = llama::managed_is_installed(&state.data_dir, *target);
            let installed_version = llama::managed_installed_version(&state.data_dir, *target);
            let update_available = llama::managed_update_available(
                installed_version.as_deref(),
                latest_tag.as_deref(),
                pointer_unresolved,
            );
            json!({
                "target": id,
                "installed": installed,
                "installed_version": installed_version,
                "latest_version": latest_tag,
                "update_available": update_available,
            })
        })
        .collect();

    Ok(Json(json!({
        "latest_version": latest_tag,
        "latest_pending": latest_pending,
        "targets": targets,
    })))
}

async fn ensure_llama(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<EnsureLlamaRequest>,
) -> Response {
    let target = request.target;
    let force = request.force;
    if !query.stream {
        return match state
            .runtime
            .ensure_llama_binary_with_progress(target, force, Box::new(|_| {}))
            .await
        {
            Ok(path) => {
                state.invalidate_runtimes_cache().await;
                (
                    StatusCode::OK,
                    Json(json!({
                        "binary": path.display().to_string(),
                        "status": "ready"
                    })),
                )
                    .into_response()
            }
            Err(error) => ApiError::internal(error).into_response(),
        };
    }

    let (tx, rx) = progress_channel();
    let runtime = state.runtime.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let result = runtime
            .ensure_llama_binary_with_progress(
                target,
                force,
                Box::new(move |event| {
                    push_progress(&progress_tx, event);
                }),
            )
            .await;
        if let Ok(path) = &result {
            cache_state.invalidate_runtimes_cache().await;
            push_progress(
                &tx,
                ProgressEvent::done(json!({
                    "binary": path.display().to_string(),
                    "status": "ready"
                })),
            );
        }
        if let Err(error) = result {
            push_progress(&tx, ProgressEvent::error(error.to_string()));
        }
    });
    progress_sse(rx)
}

async fn managed_whisper_status(
    State(state): State<AppState>,
    Query(query): Query<ManagedStatusQuery>,
) -> ApiResult<Json<Value>> {
    use crate::runtime_settings::RuntimeTarget;

    let supported = whisper::managed_prebuilts_supported();
    let cached = if supported {
        whisper::cached_release_tag(
            &state.http,
            query.force,
            state.runtime.settings().await.whisper_release_channel,
        )
    } else {
        crate::github_releases::CachedRelease {
            release: None,
            refreshing: false,
        }
    };
    let (latest_tag, latest_pending, pointer_unresolved) = managed_release_status(cached);
    let target_specs = [("cpu", RuntimeTarget::Cpu), ("cuda", RuntimeTarget::Cuda)];
    let targets: Vec<Value> = target_specs
        .iter()
        .map(|(id, target)| {
            let installed = whisper::managed_is_installed(&state.data_dir, *target);
            let installed_version = whisper::managed_installed_version(&state.data_dir, *target);
            let update_available = llama::managed_update_available(
                installed_version.as_deref(),
                latest_tag.as_deref(),
                pointer_unresolved,
            );
            json!({
                "target": id,
                "installed": installed,
                "installed_version": installed_version,
                "latest_version": latest_tag,
                "update_available": update_available,
                "managed_supported": supported
                    && (*id == "cpu" || (*id == "cuda" && cfg!(windows))),
            })
        })
        .collect();
    Ok(Json(json!({
        "latest_version": latest_tag,
        "latest_pending": latest_pending,
        "managed_supported": supported,
        "targets": targets,
        "note": if supported {
            None
        } else {
            Some("whisper.cpp has no ready-made build for macOS. Use Build from source above.")
        },
    })))
}

async fn ensure_whisper(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<EnsureLlamaRequest>,
) -> Response {
    let target = request.target;
    let force = request.force;
    if !query.stream {
        return match state
            .runtime
            .ensure_whisper_binary_with_progress(target, force, Box::new(|_| {}))
            .await
        {
            Ok(path) => {
                state.invalidate_runtimes_cache().await;
                (
                    StatusCode::OK,
                    Json(json!({
                        "binary": path.display().to_string(),
                        "status": "ready"
                    })),
                )
                    .into_response()
            }
            Err(error) => ApiError::internal(error).into_response(),
        };
    }
    let (tx, rx) = progress_channel();
    let runtime = state.runtime.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let result = runtime
            .ensure_whisper_binary_with_progress(
                target,
                force,
                Box::new(move |event| {
                    push_progress(&progress_tx, event);
                }),
            )
            .await;
        if let Ok(path) = &result {
            cache_state.invalidate_runtimes_cache().await;
            push_progress(
                &tx,
                ProgressEvent::done(json!({
                    "binary": path.display().to_string(),
                    "status": "ready"
                })),
            );
        }
        if let Err(error) = result {
            push_progress(&tx, ProgressEvent::error(error.to_string()));
        }
    });
    progress_sse(rx)
}

async fn managed_sdcpp_status(
    State(state): State<AppState>,
    Query(query): Query<ManagedStatusQuery>,
) -> ApiResult<Json<Value>> {
    use crate::runtime_settings::RuntimeTarget;

    let channel = state.runtime.settings().await.sdcpp_release_channel;
    let cached = sdcpp::cached_release_tag(&state.http, query.force, channel);
    let (latest_tag, latest_pending, pointer_unresolved) = managed_release_status(cached);
    let supported_targets = sdcpp::managed_targets_for_platform();
    let targets: Vec<Value> = if supported_targets.is_empty() {
        vec![json!({
            "target": RuntimeTarget::Cpu.as_str(),
            "installed": sdcpp::managed_is_installed(&state.data_dir, RuntimeTarget::Cpu),
            "installed_version": sdcpp::managed_installed_version(&state.data_dir, RuntimeTarget::Cpu),
            "latest_version": latest_tag,
            "update_available": false,
            "managed_supported": false,
        })]
    } else {
        supported_targets
            .iter()
            .map(|&target| {
                let installed = sdcpp::managed_is_installed(&state.data_dir, target);
                let installed_version = sdcpp::managed_installed_version(&state.data_dir, target);
                let update_available = llama::managed_update_available(
                    installed_version.as_deref(),
                    latest_tag.as_deref(),
                    pointer_unresolved,
                );
                json!({
                    "target": target.as_str(),
                    "installed": installed,
                    "installed_version": installed_version,
                    "latest_version": latest_tag,
                    "update_available": update_available,
                    "managed_supported": true,
                })
            })
            .collect()
    };
    Ok(Json(json!({
        "latest_version": latest_tag,
        "latest_pending": latest_pending,
        "managed_supported": !supported_targets.is_empty(),
        "targets": targets,
    })))
}

async fn ensure_sdcpp(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<EnsureLlamaRequest>,
) -> Response {
    let target = request.target;
    let force = request.force;
    if !query.stream {
        return match state
            .runtime
            .ensure_sdcpp_binary_with_progress(target, force, Box::new(|_| {}))
            .await
        {
            Ok(path) => {
                state.invalidate_runtimes_cache().await;
                (
                    StatusCode::OK,
                    Json(json!({
                        "binary": path.display().to_string(),
                        "status": "ready"
                    })),
                )
                    .into_response()
            }
            Err(error) => ApiError::internal(error).into_response(),
        };
    }
    let (tx, rx) = progress_channel();
    let runtime = state.runtime.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let result = runtime
            .ensure_sdcpp_binary_with_progress(
                target,
                force,
                Box::new(move |event| {
                    push_progress(&progress_tx, event);
                }),
            )
            .await;
        if let Ok(path) = &result {
            cache_state.invalidate_runtimes_cache().await;
            push_progress(
                &tx,
                ProgressEvent::done(json!({
                    "binary": path.display().to_string(),
                    "status": "ready"
                })),
            );
        }
        if let Err(error) = result {
            push_progress(&tx, ProgressEvent::error(error.to_string()));
        }
    });
    progress_sse(rx)
}

#[derive(Debug, Deserialize)]
struct GenerateImageApiRequest {
    prompt: String,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    negative_prompt: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    steps: Option<u32>,
    #[serde(default)]
    seed: Option<i64>,
    #[serde(default)]
    cfg_scale: Option<f32>,
    #[serde(default)]
    guidance: Option<f32>,
    #[serde(default)]
    init_image_blob: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GenerateVideoApiRequest {
    prompt: String,
    #[serde(default)]
    request_id: Option<Uuid>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    negative_prompt: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    steps: Option<u32>,
    #[serde(default)]
    seed: Option<i64>,
    #[serde(default)]
    cfg_scale: Option<f32>,
    #[serde(default)]
    guidance: Option<f32>,
    #[serde(default)]
    fps: Option<u32>,
    #[serde(default)]
    init_image_blob: Option<String>,
    #[serde(default)]
    video_frames: Option<u32>,
    /// Ending image for first/last-frame conditioning (`--end-img`).
    #[serde(default)]
    end_image_blob: Option<String>,
    /// Reference images for Ref2VA conditioning.
    #[serde(default)]
    ref_image_blobs: Vec<String>,
    /// Reference videos for Ref2VA conditioning; frames are sampled to 24 fps.
    #[serde(default)]
    ref_video_blobs: Vec<String>,
    /// WAV soundtracks paired by index with `ref_video_blobs`.
    #[serde(default)]
    ref_video_audio_blobs: Vec<String>,
    /// Standalone audio references for Ref2VA conditioning.
    #[serde(default)]
    ref_audio_blobs: Vec<String>,
}

#[derive(Default)]
pub struct VideoRequests {
    active: std::sync::Mutex<HashMap<(String, Uuid), sdcpp::GenerationCancellation>>,
}

impl VideoRequests {
    fn start(&self, user: &str, id: Option<Uuid>) -> ApiResult<VideoRequest<'_>> {
        let key = (user.to_owned(), id.unwrap_or_else(Uuid::new_v4));
        let mut active = self.active.lock().expect("video requests lock");
        if active.contains_key(&key) {
            return Err(ApiError::bad_request("duplicate video request id"));
        }
        let cancel = sdcpp::GenerationCancellation::default();
        active.insert(key.clone(), cancel.clone());
        Ok(VideoRequest {
            registry: self,
            key: Some(key),
            cancel,
        })
    }

    fn cancel(&self, user: &str, id: Option<Uuid>) -> bool {
        let requests = self.active.lock().expect("video requests lock");
        let mut cancelled = false;
        for ((owner, request), cancel) in requests.iter() {
            if owner == user && id.is_none_or(|id| id == *request) {
                cancel.cancel();
                cancelled = true;
            }
        }
        cancelled
    }
}

struct VideoRequest<'a> {
    registry: &'a VideoRequests,
    key: Option<(String, Uuid)>,
    cancel: sdcpp::GenerationCancellation,
}

impl Drop for VideoRequest<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.registry
                .active
                .lock()
                .expect("video requests lock")
                .remove(&key);
        }
    }
}

impl VideoRequest<'_> {
    fn finish(mut self) -> ApiResult<()> {
        let mut active = self.registry.active.lock().expect("video requests lock");
        active.remove(&self.key.take().expect("registered video request"));
        self.cancel.check().map_err(ApiError::cancelled)
    }
}

async fn video_preparation<T>(
    cancel: &sdcpp::GenerationCancellation,
    prepare: impl std::future::Future<Output = ApiResult<T>>,
) -> ApiResult<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ApiError::cancelled(sdcpp::CancelledError)),
        result = prepare => result,
    }
}

/// On-disk size of a generation checkpoint, used as a memory proxy for
/// pre-generation arbitration. Returns 0 when the path cannot be resolved.
fn generation_model_bytes(data_dir: &std::path::Path, model_id: &str) -> u64 {
    sdcpp::path_for_model_id(data_dir, model_id)
        .ok()
        .map(|path| sdcpp::path_disk_bytes(&path))
        .unwrap_or(0)
}

/// Runs a job to completion whether or not the client that asked for it stays
/// connected: a phone that is backgrounded mid-generation drops its request,
/// and the result must still reach the host's history. Stopping a job is
/// explicit (`/api/v1/generate/cancel`).
async fn detached<T: Send + 'static>(
    job: impl std::future::Future<Output = ApiResult<T>> + Send + 'static,
) -> ApiResult<T> {
    tokio::spawn(job).await.map_err(ApiError::internal)?
}

async fn generate_image(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<GenerateImageApiRequest>,
) -> ApiResult<Json<Value>> {
    detached(generate_image_job(state, auth, request)).await
}

/// Refuse a request no model can render, before it waits for the engine.
fn check_generation(prompt: &str, width: Option<u32>, height: Option<u32>) -> ApiResult<()> {
    if prompt.trim().is_empty() {
        return Err(ApiError::bad_request("prompt must not be empty"));
    }
    for (name, size) in [("width", width), ("height", height)] {
        if size.is_some_and(|size| !(64..=4096).contains(&size)) {
            return Err(ApiError::bad_request(format!(
                "{name} must be between 64 and 4096"
            )));
        }
    }
    Ok(())
}

async fn generate_image_job(
    state: AppState,
    auth: AuthContext,
    request: GenerateImageApiRequest,
) -> ApiResult<Json<Value>> {
    check_generation(&request.prompt, request.width, request.height)?;
    let inputs = generation_inputs(&state, &auth, request.init_image_blob.iter().collect()).await?;
    // Behind another user's work this waits its turn; `GET /api/v1/queue` says so.
    let _turn = generation_turn(&state, &auth).await?;
    let settings = state.runtime.settings().await;
    let model_id = request
        .model_id
        .or(settings.default_image_gen_model.clone())
        .ok_or_else(|| ApiError::bad_request("model_id or default_image_gen_model is required"))?;
    let init_image = if let Some(blob) = &request.init_image_blob {
        Some(
            blob_store::blob_path(
                inputs
                    .as_ref()
                    .map_or(state.data_dir.as_path(), tempfile::TempDir::path),
                blob,
            )
            .map_err(|e| ApiError::bad_request(e.to_string()))?,
        )
    } else {
        None
    };
    let gen_bytes = generation_model_bytes(&state.data_dir, &model_id);
    let profiles = model_settings::load(&state.data_dir);
    let profile = profiles.diffusion(&model_id).cloned();
    let job = sdcpp::GenerateImageRequest {
        prompt: request.prompt,
        model_id,
        negative_prompt: request.negative_prompt,
        width: request.width,
        height: request.height,
        steps: request.steps,
        seed: request.seed,
        cfg_scale: request.cfg_scale,
        guidance: request.guidance,
        init_image,
        init_image_blob: request.init_image_blob.clone(),
        origin: sdcpp::GenerationOrigin::User,
        timeout_secs: Some(settings.generation_timeout_secs),
    };
    let memory_plan = state.runtime.prepare_generation_memory(gen_bytes).await;
    let generated = sdcpp::generate_image(
        &state.data_dir,
        settings.sdcpp_binary.as_deref(),
        &job,
        profile.as_ref(),
    )
    .await;
    state.runtime.restore_after_generation(memory_plan).await;
    let result = generated.map_err(|e| {
        if e.downcast_ref::<sdcpp::BusyError>().is_some() {
            ApiError::bad_request(e.to_string())
        } else if e.downcast_ref::<sdcpp::CancelledError>().is_some() {
            ApiError::cancelled(e)
        } else {
            ApiError::engine_failure(e)
        }
    })?;
    let bytes = tokio::fs::read(&result.output_path)
        .await
        .map_err(ApiError::internal)?;
    let blob = blob_store::store_bytes(&state.data_dir, &bytes, "image/png", Some("generated.png"))
        .await
        .map_err(ApiError::internal)?;
    let _ = tokio::fs::remove_file(&result.output_path).await;
    keep_generated(&state, &auth, &blob.sha256).await?;
    let history_id = record_generation(
        &state,
        &auth.user_id,
        "image",
        &blob,
        &result.metadata,
        (&job.prompt, job.negative_prompt.as_deref()),
    )
    .await;
    Ok(Json(json!({
        "blob": blob,
        "metadata": result.metadata,
        "engine": "stable-diffusion.cpp",
        "history_id": history_id,
    })))
}

/// List a finished Generate job in the host's history. The job succeeded
/// either way, so a log that cannot be written only costs the entry.
async fn record_generation(
    state: &AppState,
    user_id: &str,
    modality: &'static str,
    blob: &blob_store::StoredBlob,
    metadata: &Value,
    (prompt, negative_prompt): (&str, Option<&str>),
) -> Option<String> {
    let data_dir = state.data_dir.clone();
    let user_id = user_id.to_owned();
    let (blob, mut metadata) = (blob.clone(), metadata.clone());
    // The engine reports the prompts it ran, with the model's own prompt
    // defaults and LoRA tags merged in. The history keeps what was asked for,
    // so reusing an entry does not apply those a second time.
    if let Some(reported) = metadata.as_object_mut() {
        reported.insert("prompt".to_owned(), json!(prompt));
        reported.insert(
            "negative_prompt".to_owned(),
            json!(negative_prompt.unwrap_or_default()),
        );
        if !reported.contains_key("model")
            && let Some(model_id) = reported.get("model_id").cloned()
        {
            reported.insert("model".to_owned(), model_id);
        }
        if modality == "video" && !reported.contains_key("duration_seconds") {
            let frames = reported.get("video_frames").and_then(Value::as_u64);
            let fps = reported.get("fps").and_then(Value::as_u64);
            if let (Some(frames), Some(fps)) = (frames, fps)
                && fps > 0
            {
                reported.insert(
                    "duration_seconds".to_owned(),
                    json!(frames as f64 / fps as f64),
                );
            }
        }
    }
    if !matches!(state.db.get_user(&user_id).await, Ok(Some(_))) {
        return None;
    }
    let recorded = tokio::task::spawn_blocking(move || {
        generation_log::record(&data_dir, &user_id, modality, &blob, &metadata)
    })
    .await;
    match recorded {
        Ok(Ok(entry)) => Some(entry.id),
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not record the generation in history");
            None
        }
        Err(_) => None,
    }
}

#[derive(Debug, Default, Deserialize)]
struct GenerationHistoryQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// Flatten one history entry's engine metadata into the fields a gallery
/// needs, while keeping the raw `blob` and `metadata` objects intact.
fn generation_history_json(entry: &generation_log::GenerationEntry) -> Value {
    let meta = &entry.metadata;
    let params = [
        "width",
        "height",
        "steps",
        "seed",
        "cfg_scale",
        "guidance",
        "fps",
        "video_frames",
        "duration_seconds",
        "conditioning",
        "sampling_method",
        "schedule",
        "flow_shift",
        "model_id",
        "model",
    ]
    .into_iter()
    .filter_map(|key| {
        meta.get(key)
            .filter(|value| !value.is_null())
            .map(|value| (key.to_owned(), value.clone()))
    })
    .collect::<serde_json::Map<_, _>>();
    let filename = entry.blob.original_name.clone();
    json!({
        "id": entry.id,
        "user_id": entry.user_id,
        "modality": entry.modality,
        "created_at": entry.created_at,
        "created_at_ms": entry.created_at.saturating_mul(1000),
        "blob": entry.blob,
        "metadata": entry.metadata,
        "prompt": meta.get("prompt").and_then(Value::as_str).unwrap_or(""),
        "negative_prompt": meta.get("negative_prompt").and_then(Value::as_str).unwrap_or(""),
        "model": meta.get("model").or_else(|| meta.get("model_id")).cloned().unwrap_or(Value::Null),
        "model_id": meta.get("model_id").or_else(|| meta.get("model")).cloned().unwrap_or(Value::Null),
        "params": Value::Object(params),
        "cfg_scale": meta.get("cfg_scale").cloned().unwrap_or(Value::Null),
        "guidance": meta.get("guidance").cloned().unwrap_or(Value::Null),
        "fps": meta.get("fps").cloned().unwrap_or(Value::Null),
        "duration_seconds": meta.get("duration_seconds").cloned().unwrap_or(Value::Null),
        "filename": filename,
        "original_filename": filename,
        "size_bytes": entry.blob.size_bytes,
        "mime_type": entry.blob.mime_type,
        "media_type": entry.blob.mime_type,
        "media_id": entry.blob.sha256,
        "sha256": entry.blob.sha256,
        "data_url": format!("/api/v1/blobs/{}", entry.blob.sha256),
    })
}

/// What the Generate endpoints have produced for the caller, newest first,
/// on any of their devices: a phone lists what the desktop made and the other
/// way round. Media a chat model made with a tool is kept in its conversation.
async fn list_generation_history(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<GenerationHistoryQuery>,
) -> ApiResult<Json<Value>> {
    let data_dir = state.data_dir.clone();
    let entries =
        tokio::task::spawn_blocking(move || generation_log::list(&data_dir, &auth.user_id))
            .await
            .map_err(ApiError::internal)?;
    let total = entries.len();
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(total).max(1);
    let data: Vec<Value> = entries
        .iter()
        .skip(offset)
        .take(limit)
        .map(generation_history_json)
        .collect();
    let next_offset = offset.saturating_add(data.len());
    Ok(Json(json!({
        "data": data,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": next_offset < total,
    })))
}

/// Remove one entry. The blob stays: a conversation may reference it too.
async fn delete_generation_history(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let data_dir = state.data_dir.clone();
    let deleted =
        tokio::task::spawn_blocking(move || generation_log::delete(&data_dir, &auth.user_id, &id))
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::internal)?;
    if deleted {
        Ok(Json(json!({ "deleted": true })))
    } else {
        Err(ApiError::not_found("generation not found"))
    }
}

/// The caller's generation running right now, if any.
///
/// Polled by the interface so a job a model started is visible while it runs —
/// prompt, conditioning image, and how long it has been going — rather than
/// only when it finally produces something.
///
/// With `wait`, the answer is held until nothing is running or that many
/// seconds pass, so a client can leave one request open for the whole job.
///
/// Another user's job is never described: the answer is then no active job
/// and `busy_with_other_user`, at once.
async fn active_generation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<TurnQuery>,
) -> Json<Value> {
    let deadline = Instant::now() + Duration::from_secs(query.wait.unwrap_or(0).min(MAX_WAIT_SECS));
    while own_active_generation(&state, &auth).is_some() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let status = state.gpu_queue.status(&auth.user_id);
    Json(json!({
        "active": own_active_generation(&state, &auth),
        "busy_with_other_user": status.busy_with_other_user,
        "waiting_for_other_user": status.waiting_for_other_user,
    }))
}

/// The running generation when it is the caller's. Generations run inside a
/// GPU turn, so the turn's user is the job's.
///
/// The turn is read on both sides of the job: at a handoff between users the
/// job seen may be the previous user's, and it is only the caller's when the
/// turn was the caller's before and after.
fn own_active_generation(state: &AppState, auth: &AuthContext) -> Option<sdcpp::ActiveGeneration> {
    let mine = || state.gpu_queue.active_user().as_deref() == Some(auth.user_id.as_str());
    if !mine() {
        return None;
    }
    let job = sdcpp::active_generation()?;
    mine().then_some(job)
}

/// Stop the caller's generation: the one running, and any still waiting
/// behind another user, which then never starts.
async fn cancel_generation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let request_id = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Option<CancelGenerationRequest>>(&body)
            .map_err(ApiError::bad_request)?
            .and_then(|request| request.request_id)
    };
    let video = state.video_requests.cancel(&auth.user_id, request_id);
    if request_id.is_some() {
        return Ok(Json(json!({ "cancelled": video })));
    }
    let waiting = state.gpu_queue.stop_waiting(&auth.user_id);
    // By id, so a job that took over since the look is not the one stopped.
    let running = own_active_generation(&state, &auth)
        .is_some_and(|job| sdcpp::cancel_generation(Some(&job.id)));
    Ok(Json(json!({ "cancelled": video || waiting || running })))
}

#[derive(Deserialize)]
struct CancelGenerationRequest {
    #[serde(default)]
    request_id: Option<Uuid>,
}

/// Make a finished generation the caller's. A job that outlived its user
/// (removed while it ran) leaves nothing behind instead.
async fn keep_generated(state: &AppState, auth: &AuthContext, sha256: &str) -> ApiResult<()> {
    if state
        .db
        .get_user(&auth.user_id)
        .await
        .map_err(ApiError::internal)?
        .is_some()
    {
        grant_blob(state, &auth.user_id, sha256).await;
        return Ok(());
    }
    remove_unheld_blob(state, sha256).await;
    Err(ApiError::not_found("user does not exist"))
}

/// Delete a blob's file unless a user or a message holds it now. Checked at
/// the moment of deletion: someone may have uploaded the same bytes since
/// the blob was found to be unheld.
async fn remove_unheld_blob(state: &AppState, sha256: &str) {
    match state.db.blob_is_referenced(sha256).await {
        Ok(false) => {
            if let Ok(path) = blob_store::blob_path(&state.data_dir, sha256) {
                let _ = tokio::fs::remove_file(path).await;
            }
        }
        Ok(true) => {}
        Err(error) => tracing::warn!(%error, "could not check whether a blob is still held"),
    }
}

/// A generation's turn on the GPU. Refused when the user stopped the job
/// while it waited, or was removed from the host meanwhile.
async fn generation_turn(
    state: &AppState,
    auth: &AuthContext,
) -> ApiResult<crate::fair_queue::Permit> {
    let turn = state
        .gpu_queue
        .enter_stoppable(&auth.user_id)
        .await
        .ok_or_else(|| ApiError::cancelled("generation stopped by the user before it started"))?;
    user_or_not_found(state, &auth.user_id).await?;
    Ok(turn)
}

async fn generation_inputs(
    state: &AppState,
    auth: &AuthContext,
    hashes: Vec<&String>,
) -> ApiResult<Option<tempfile::TempDir>> {
    if hashes.is_empty() {
        return Ok(None);
    }
    let root = state.data_dir.join("tmp");
    tokio::fs::create_dir_all(&root)
        .await
        .map_err(ApiError::internal)?;
    let inputs = tempfile::Builder::new()
        .prefix("generation-inputs-")
        .tempdir_in(root)
        .map_err(ApiError::internal)?;
    let _reading = BLOB_REFERENCES.read().await;
    for hash in hashes {
        let source = blob_store::blob_path(&state.data_dir, hash).map_err(ApiError::bad_request)?;
        let dest = blob_store::blob_path(inputs.path(), hash).map_err(ApiError::bad_request)?;
        if dest.is_file() {
            continue;
        }
        require_blob(state, auth, hash).await?;
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(ApiError::internal)?;
        }
        if tokio::fs::hard_link(&source, &dest).await.is_err() {
            tokio::fs::copy(&source, &dest)
                .await
                .map_err(ApiError::internal)?;
        }
    }
    Ok(Some(inputs))
}

async fn generate_video(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<GenerateVideoApiRequest>,
) -> ApiResult<Json<Value>> {
    detached(generate_video_job(state, auth, request)).await
}

async fn generate_video_job(
    state: AppState,
    auth: AuthContext,
    request: GenerateVideoApiRequest,
) -> ApiResult<Json<Value>> {
    check_generation(&request.prompt, request.width, request.height)?;
    let pending = state
        .video_requests
        .start(&auth.user_id, request.request_id)?;
    // Ref2VA accepts at most 9 reference images, 3 videos, 3 audio clips, and
    // 12 files in total. Enforce here so a malformed request fails before
    // sd-cli spends minutes loading a 40 GB checkpoint.
    let ref_image_count = request.ref_image_blobs.len();
    let ref_video_count = request.ref_video_blobs.len();
    let ref_audio_count = request.ref_video_audio_blobs.len() + request.ref_audio_blobs.len();
    let total_refs = ref_image_count + ref_video_count + ref_audio_count;
    let limit = |allowed: bool, message: &str| {
        if allowed {
            Ok(())
        } else {
            Err(ApiError::bad_request(message))
        }
    };
    limit(
        ref_image_count <= 9,
        "MiniMax-H3 Ref2VA accepts at most 9 reference images",
    )?;
    limit(
        ref_video_count <= 3,
        "MiniMax-H3 Ref2VA accepts at most 3 reference videos",
    )?;
    limit(
        ref_audio_count <= 3,
        "MiniMax-H3 Ref2VA accepts at most 3 reference audio clips",
    )?;
    limit(
        total_refs <= 12,
        "MiniMax-H3 Ref2VA accepts at most 12 reference files in total",
    )?;

    let inputs = video_preparation(
        &pending.cancel,
        generation_inputs(
            &state,
            &auth,
            request
                .init_image_blob
                .iter()
                .chain(&request.end_image_blob)
                .chain(&request.ref_image_blobs)
                .chain(&request.ref_video_blobs)
                .chain(&request.ref_video_audio_blobs)
                .chain(&request.ref_audio_blobs)
                .collect(),
        ),
    )
    .await?;
    let input_root = inputs
        .as_ref()
        .map_or(state.data_dir.as_path(), tempfile::TempDir::path);
    let _turn = video_preparation(&pending.cancel, generation_turn(&state, &auth)).await?;
    let settings = state.runtime.settings().await;
    let model_id = request
        .model_id
        .or(settings.default_video_gen_model.clone())
        .ok_or_else(|| ApiError::bad_request("model_id or default_video_gen_model is required"))?;

    let job = video_preparation(&pending.cancel, async {
        let init_image = if let Some(blob) = &request.init_image_blob {
            Some(
                blob_store::blob_path(input_root, blob)
                    .map_err(|e| ApiError::bad_request(e.to_string()))?,
            )
        } else {
            None
        };
        let end_image = if let Some(blob) = &request.end_image_blob {
            Some(
                blob_store::blob_path(input_root, blob)
                    .map_err(|e| ApiError::bad_request(e.to_string()))?,
            )
        } else {
            None
        };
        let ref_images = {
            let mut paths = Vec::with_capacity(request.ref_image_blobs.len());
            for blob in &request.ref_image_blobs {
                paths.push(
                    blob_store::blob_path(input_root, blob)
                        .map_err(|e| ApiError::bad_request(e.to_string()))?,
                );
            }
            paths
        };
        let ref_audios = {
            let mut paths = Vec::with_capacity(request.ref_audio_blobs.len());
            for blob in &request.ref_audio_blobs {
                paths.push(
                    media::materialize_wav_from_blob(input_root, blob, "audio/wav")
                        .await
                        .map_err(|e| ApiError::bad_request(e.to_string()))?,
                );
            }
            paths
        };
        let ref_video_audios = {
            let mut paths = Vec::with_capacity(request.ref_video_audio_blobs.len());
            for blob in &request.ref_video_audio_blobs {
                paths.push(
                    media::materialize_wav_from_blob(input_root, blob, "audio/wav")
                        .await
                        .map_err(|e| ApiError::bad_request(e.to_string()))?,
                );
            }
            paths
        };

        // Reference videos are handed to sd-cli as a directory of 24 fps frames,
        // so each source clip is sampled into its own directory in the request's
        // temporary input tree. The tree is removed on success, failure or stop.
        let mut ref_videos = Vec::new();
        for blob in &request.ref_video_blobs {
            let input = blob_store::blob_path(input_root, blob)
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            let frame_dir = input_root.join(format!("ref-{blob}-frames"));
            let extracted = media::extract_reference_video_frames(&input, &frame_dir)
                .await
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            if extracted == 0 {
                return Err(ApiError::bad_request("reference video produced no frames"));
            }
            ref_videos.push(frame_dir);
        }

        Ok(sdcpp::GenerateVideoRequest {
            prompt: request.prompt,
            model_id: model_id.clone(),
            negative_prompt: request.negative_prompt,
            width: request.width,
            height: request.height,
            steps: request.steps,
            seed: request.seed,
            cfg_scale: request.cfg_scale,
            guidance: request.guidance,
            init_image,
            init_image_blob: request.init_image_blob.clone(),
            origin: sdcpp::GenerationOrigin::User,
            timeout_secs: Some(settings.generation_timeout_secs),
            video_frames: request.video_frames,
            fps: request.fps,
            end_image,
            end_image_blob: request.end_image_blob.clone(),
            ref_images,
            ref_image_blobs: request.ref_image_blobs.clone(),
            ref_videos,
            ref_video_blobs: request.ref_video_blobs.clone(),
            ref_video_audios,
            ref_audios,
            ref_audio_blobs: request.ref_audio_blobs.clone(),
        })
    })
    .await?;
    let gen_bytes = generation_model_bytes(&state.data_dir, &model_id);
    let profiles = model_settings::load(&state.data_dir);
    let profile = profiles.diffusion(&model_id).cloned();
    let memory_plan = state.runtime.prepare_generation_memory(gen_bytes).await;
    let generated = sdcpp::generate_video_cancellable(
        &state.data_dir,
        settings.sdcpp_binary.as_deref(),
        &job,
        profile.as_ref(),
        pending.cancel.clone(),
    )
    .await;
    state.runtime.restore_after_generation(memory_plan).await;
    let result = generated.map_err(|e| {
        if e.downcast_ref::<sdcpp::BusyError>().is_some() {
            ApiError::bad_request(e.to_string())
        } else if e.downcast_ref::<sdcpp::CancelledError>().is_some() {
            ApiError::cancelled(e)
        } else {
            ApiError::engine_failure(e)
        }
    })?;
    if let Err(error) = pending.finish() {
        let _ = tokio::fs::remove_file(&result.output_path).await;
        return Err(error);
    }
    let bytes = tokio::fs::read(&result.output_path)
        .await
        .map_err(ApiError::internal)?;
    let mime = if result
        .output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("webm"))
    {
        "video/webm"
    } else {
        "video/mp4"
    };
    let blob = blob_store::store_bytes(
        &state.data_dir,
        &bytes,
        mime,
        Some(
            result
                .output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("generated.mp4"),
        ),
    )
    .await
    .map_err(ApiError::internal)?;
    let _ = tokio::fs::remove_file(&result.output_path).await;
    keep_generated(&state, &auth, &blob.sha256).await?;
    let history_id = record_generation(
        &state,
        &auth.user_id,
        "video",
        &blob,
        &result.metadata,
        (&job.prompt, job.negative_prompt.as_deref()),
    )
    .await;
    Ok(Json(json!({
        "blob": blob,
        "metadata": result.metadata,
        "engine": "stable-diffusion.cpp",
        "history_id": history_id,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateVoiceSessionRequest {
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    persona_text: Option<String>,
    #[serde(default)]
    supported_protocols: Vec<String>,
}

fn voice_stream_path(id: &str) -> String {
    format!("/api/v1/voice/sessions/{id}/stream")
}

fn voice_stream_protocol(ticket: &str) -> String {
    format!("brazier.voice.{ticket}")
}

/// A voice session belongs to the user whose device started it.
async fn require_voice_session_owner(
    state: &AppState,
    auth: &AuthContext,
    owner_client_id: &str,
) -> ApiResult<()> {
    if owns_principal(state, auth, owner_client_id).await {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "This voice session belongs to another user of this host.",
        ))
    }
}

fn realtime_voice_tool_definitions(data_dir: &std::path::Path) -> Vec<Value> {
    let defs = brazier_runtime::tools::definitions_for(data_dir);
    defs.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let function = item.get("function")?;
                    Some(json!({
                        "type": "function",
                        "name": function.get("name")?.clone(),
                        "description": function.get("description").cloned().unwrap_or_else(|| json!("")),
                        "parameters": function.get("parameters").cloned().unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn create_voice_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateVoiceSessionRequest>,
) -> ApiResult<Json<Value>> {
    let settings = state.runtime.settings().await;
    let selected_model_id = request
        .model_id
        .as_deref()
        .or(settings.default_voice_model.as_deref())
        .map(ToOwned::to_owned);
    let supports_duplex = request
        .supported_protocols
        .iter()
        .any(|protocol| protocol == "openai-realtime-duplex");
    if !supports_duplex {
        return Err(ApiError::bad_request(
            "Realtime voice requires a voice client that supports the openai-realtime-duplex protocol.",
        ));
    }
    let data_dir = state.data_dir.clone();
    let voice_python_override = settings.voice_python.clone();
    let selected_for_probe = selected_model_id.clone();
    let (python, detected_backend) = tokio::task::spawn_blocking(move || {
        let python = voice::resolve_python_for_model(
            &data_dir,
            voice_python_override.as_deref(),
            selected_for_probe.as_deref(),
        );
        let backend = python.as_deref().and_then(voice::detect_backend);
        (python, backend)
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!("voice probe failed: {error}")))?;
    let python = python.ok_or_else(|| {
        ApiError::bad_request(
            "No voice runtime is installed. Build vLLM-Omni or Fish MLX from Manage → Runtimes.",
        )
    })?;
    if detected_backend.is_none() {
        return Err(ApiError::bad_request(
            "The selected voice runtime does not provide vLLM-Omni or Fish MLX.",
        ));
    }
    let selected_model_id = selected_model_id.as_deref();
    let model_path = detected_backend.and_then(|backend| {
        voice::resolve_model_path_for_backend(&state.data_dir, selected_model_id, backend)
    });
    let model_ref = selected_model_id
        .and_then(|id| {
            voice::repo_id_for_vllm_omni_model_id(id)
                .or_else(|_| voice::repo_id_for_fish_mlx_model_id(id))
                .ok()
        })
        .map(str::to_owned);
    if model_ref.as_deref().is_none_or(voice::is_fish_model_repo) {
        let default_repo = if detected_backend == Some(voice::VoiceBackend::FishMlx) {
            voice::FISH_REALTIME_MLX_THINKER_REPO
        } else {
            voice::FISH_REALTIME_THINKER_REPO
        };
        let repo_id = model_ref.as_deref().unwrap_or(default_repo);
        ensure_fish_license_consent(&state, repo_id)
            .await
            .map_err(ApiError::bad_request)?;
    }
    // The voice model's own configuration fills in whatever the session did not
    // name — its persona and extra engine arguments.
    let voice_profile = selected_model_id.and_then(|model_id| {
        model_settings::load(&state.data_dir)
            .voice(model_id)
            .cloned()
    });
    let persona = request
        .persona_text
        .or_else(|| {
            voice_profile
                .as_ref()
                .and_then(|profile| profile.persona_text.clone())
        })
        .or(settings.default_voice_persona.clone())
        .unwrap_or_else(|| "You are a helpful assistant.".into());
    let hf_token = crate::hf_auth::load_token(&state.data_dir);
    let voice_state = state.runtime.voice_state().await;
    if !voice_owner_is_active(&state.db, auth.decision_actor_id()).await {
        return Err(voice_owner_revoked());
    }
    let session = voice_state
        .sessions
        .create_session(brazier_runtime::voice::VoiceSessionRequest {
            owner_client_id: auth.decision_actor_id().to_owned(),
            python: &python,
            model_path: model_path.as_deref(),
            model_ref,
            persona_text: persona.clone(),
            hf_token,
            profile: voice_profile.as_ref(),
        })
        .await
        .map_err(ApiError::internal)?;
    if !voice_owner_is_active(&state.db, session.owner_client_id()).await {
        let _ = voice_state.sessions.end_session(&session.id).await;
        return Err(voice_owner_revoked());
    }
    let backend = session.backend().await;
    let ws_url = voice_stream_path(&session.id);
    let ws_protocol =
        voice_stream_protocol(&session.stream_tickets().issue(auth.decision_actor_id()));
    let tools = if backend.supports_native_tools() {
        realtime_voice_tool_definitions(&state.data_dir)
    } else {
        Vec::new()
    };
    let audio = json!({
        "format": "pcm16",
        "input_sample_rate": 16000,
        "output_sample_rate": 44100,
    });
    Ok(Json(json!({
        "id": session.id,
        "ws_url": ws_url,
        "ws_protocol": ws_protocol,
        "persona_text": persona,
        "wire_protocol": backend.wire_protocol(),
        "native_tools": backend.supports_native_tools(),
        "tools": tools,
        "audio": audio,
        "engine": backend.engine_name(),
    })))
}

#[derive(Debug, Deserialize)]
struct ExecuteVoiceToolRequest {
    call_id: String,
    name: String,
    #[serde(default)]
    arguments: Value,
}

async fn execute_voice_tool(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ExecuteVoiceToolRequest>,
) -> ApiResult<Json<Value>> {
    let voice_state = state.runtime.voice_state().await;
    let session = voice_state
        .sessions
        .get_session(&id)
        .await
        .ok_or_else(|| ApiError::not_found("voice session not found"))?;
    require_voice_session_owner(&state, &auth, session.owner_client_id()).await?;
    if !session.backend().await.supports_native_tools() {
        return Err(ApiError::bad_request(
            "active voice session backend does not support native tool calling",
        ));
    }
    let allowed = realtime_voice_tool_definitions(&state.data_dir)
        .into_iter()
        .any(|tool| tool["name"].as_str() == Some(request.name.as_str()));
    if !allowed {
        return Err(ApiError::bad_request(format!(
            "voice tool `{}` is not enabled for this host",
            request.name
        )));
    }
    let arguments = match request.arguments {
        Value::String(raw) => raw,
        Value::Null => "{}".to_owned(),
        other => other.to_string(),
    };
    let invocation = brazier_runtime::tools::execute_with_data_dir(
        &state.http,
        Some(&state.data_dir),
        &request.call_id,
        &request.name,
        &arguments,
    )
    .await;
    Ok(Json(json!({
        "call_id": invocation.call_id,
        "name": invocation.name,
        "output": invocation.output,
        "ok": !invocation.is_error,
    })))
}

async fn ensure_fish_license_consent(state: &AppState, repo_id: &str) -> anyhow::Result<()> {
    let accepted = crate::license_store::has_consent(
        &state.db,
        voice::FISH_LICENSE_ID,
        voice::FISH_LICENSE_VERSION,
    )
    .await?;
    anyhow::ensure!(
        accepted,
        "{repo_id} requires accepting the Fish Audio Community License v1.1 (Thinker/ATD) and \
         Fish Audio Research License (S2-Pro, non-commercial/research only) before downloading."
    );
    Ok(())
}

#[derive(Debug, Deserialize)]
struct VoiceLicenseConsentRequest {
    #[serde(default)]
    license_id: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

async fn accept_voice_license_consent(
    State(state): State<AppState>,
    Json(request): Json<VoiceLicenseConsentRequest>,
) -> ApiResult<Json<Value>> {
    let license_id = request
        .license_id
        .unwrap_or_else(|| voice::FISH_LICENSE_ID.to_owned());
    let version = request
        .version
        .unwrap_or_else(|| voice::FISH_LICENSE_VERSION.to_owned());
    if license_id != voice::FISH_LICENSE_ID || version != voice::FISH_LICENSE_VERSION {
        return Err(ApiError::bad_request(
            "unknown voice model license agreement",
        ));
    }
    crate::license_store::record_consent(&state.db, &license_id, &version)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "license_id": license_id,
        "version": version,
        "accepted": true,
    })))
}

async fn list_voice_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Json<Value>> {
    let voice_state = state.runtime.voice_state().await;
    if let Some(session) = voice_state.sessions.active_session().await {
        require_voice_session_owner(&state, &auth, session.owner_client_id()).await?;
        let backend = session.backend().await;
        let ws_url = voice_stream_path(&session.id);
        let ws_protocol =
            voice_stream_protocol(&session.stream_tickets().issue(auth.decision_actor_id()));
        Ok(Json(json!({
            "session": {
                "id": session.id,
                "ws_url": ws_url,
                "ws_protocol": ws_protocol,
                "persona_text": session.persona_text,
                "engine": backend.engine_name(),
                "wire_protocol": backend.wire_protocol(),
                "native_tools": backend.supports_native_tools(),
            }
        })))
    } else {
        Ok(Json(json!({ "session": null })))
    }
}

async fn stream_voice_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    extensions: axum::http::Extensions,
    upgrade: axum::extract::WebSocketUpgrade,
) -> ApiResult<Response> {
    let has_ticket = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|protocol| protocol.starts_with("brazier.voice."));
    if !has_ticket {
        return Err(ApiError {
            status: StatusCode::UNAUTHORIZED,
            message: "The voice stream ticket is invalid.".to_owned(),
            code: None,
            details: None,
            fork_hints: None,
        });
    }
    let voice_state = state.runtime.voice_state().await;
    let session = voice_state
        .sessions
        .get_session(&id)
        .await
        .ok_or_else(|| ApiError::not_found("voice session not found"))?;
    let (protocol, permit) =
        authorize_voice_ticket(&state, session.stream_tickets(), &headers, &extensions).await?;
    let upstream_url =
        reqwest::Url::parse(&session.proxy_url().await).map_err(ApiError::internal)?;
    upgrade_voice_stream(
        upgrade,
        upstream_url.as_str(),
        protocol,
        state.db,
        session.owner_client_id().to_owned(),
        permit,
    )
    .await
}

async fn authorize_voice_ticket(
    state: &AppState,
    tickets: &voice::VoiceStreamTickets,
    headers: &HeaderMap,
    extensions: &axum::http::Extensions,
) -> ApiResult<(String, Option<crate::active_requests::Permit>)> {
    let ticket = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .find_map(|protocol| protocol.strip_prefix("brazier.voice."));
    let (ticket, holder) = ticket
        .and_then(|ticket| tickets.holder(ticket).map(|holder| (ticket, holder)))
        .ok_or_else(|| ApiError {
            status: StatusCode::UNAUTHORIZED,
            message: "The voice stream ticket is invalid.".to_owned(),
            code: None,
            details: None,
            fork_hints: None,
        })?;
    let permit = (holder != "owner").then(|| state.client_requests.register(&holder));
    let paired_device = if holder == "owner" {
        false
    } else {
        let client = state
            .db
            .api_client(&holder)
            .await
            .map_err(ApiError::internal)?
            .filter(|client| client.revoked_at.is_none())
            .ok_or_else(voice_owner_revoked)?;
        !client.is_app_key()
    };
    if !paired_device
        && let Some(shared) = extensions.get::<Arc<crate::remote_access::SharedApi>>()
        && !extensions
            .get::<ConnectInfo<crate::tls::Connection>>()
            .is_some_and(|ConnectInfo(connection)| {
                shared.authorize(
                    connection,
                    is_direct_loopback(&ClientAddr(Some(connection.addr)), headers),
                )
            })
    {
        return Err(ApiError::not_found(
            "The OpenAI server is disabled on this listener.",
        ));
    }
    Ok((voice_stream_protocol(ticket), permit))
}

async fn voice_owner_is_active(db: &crate::db::Database, owner: &str) -> bool {
    owner == "owner" || db.api_client_is_active(owner).await.unwrap_or(false)
}

fn voice_owner_revoked() -> ApiError {
    ApiError {
        status: StatusCode::UNAUTHORIZED,
        message: "The voice session owner is no longer authorized.".to_owned(),
        code: None,
        details: None,
        fork_hints: None,
    }
}

async fn upgrade_voice_stream(
    upgrade: axum::extract::WebSocketUpgrade,
    upstream_url: &str,
    protocol: String,
    db: crate::db::Database,
    owner: String,
    permit: Option<crate::active_requests::Permit>,
) -> ApiResult<Response> {
    if !voice_owner_is_active(&db, &owner).await {
        return Err(voice_owner_revoked());
    }
    let (upstream, _) = tokio_tungstenite::connect_async(upstream_url)
        .await
        .map_err(ApiError::internal)?;
    Ok(upgrade
        .protocols([protocol])
        .on_upgrade(move |downstream| proxy_voice_stream(downstream, upstream, db, owner, permit))
        .into_response())
}

async fn wait_for_voice_revocation(db: &crate::db::Database, owner: &str) {
    let mut checks = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        checks.tick().await;
        if !voice_owner_is_active(db, owner).await {
            break;
        }
    }
}

async fn proxy_voice_stream(
    mut downstream: axum::extract::ws::WebSocket,
    mut upstream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    db: crate::db::Database,
    owner: String,
    permit: Option<crate::active_requests::Permit>,
) {
    tokio::select! {
        biased;
        _ = async {
            if let Some(mut permit) = permit {
                permit.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
        _ = wait_for_voice_revocation(&db, &owner), if owner != "owner" => {}
        _ = relay_voice_messages(&mut downstream, &mut upstream) => {}
    }
    let _ = upstream.close(None).await;
    let _ = downstream.close().await;
}

async fn relay_voice_messages(
    downstream: &mut axum::extract::ws::WebSocket,
    upstream: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    loop {
        tokio::select! {
            message = downstream.next() => {
                let Some(Ok(message)) = message else { break };
                let close = matches!(message, axum::extract::ws::Message::Close(_));
                let forwarded = match message {
                    axum::extract::ws::Message::Text(value) =>
                        tokio_tungstenite::tungstenite::Message::Text(value.to_string().into()),
                    axum::extract::ws::Message::Binary(value) =>
                        tokio_tungstenite::tungstenite::Message::Binary(value),
                    axum::extract::ws::Message::Ping(value) =>
                        tokio_tungstenite::tungstenite::Message::Ping(value),
                    axum::extract::ws::Message::Pong(value) =>
                        tokio_tungstenite::tungstenite::Message::Pong(value),
                    axum::extract::ws::Message::Close(_) =>
                        tokio_tungstenite::tungstenite::Message::Close(None),
                };
                if upstream.send(forwarded).await.is_err() || close { break }
            }
            message = upstream.next() => {
                let Some(Ok(message)) = message else { break };
                let close = matches!(message, tokio_tungstenite::tungstenite::Message::Close(_));
                let forwarded = match message {
                    tokio_tungstenite::tungstenite::Message::Text(value) =>
                        Some(axum::extract::ws::Message::Text(value.to_string().into())),
                    tokio_tungstenite::tungstenite::Message::Binary(value) =>
                        Some(axum::extract::ws::Message::Binary(value)),
                    tokio_tungstenite::tungstenite::Message::Ping(value) =>
                        Some(axum::extract::ws::Message::Ping(value)),
                    tokio_tungstenite::tungstenite::Message::Pong(value) =>
                        Some(axum::extract::ws::Message::Pong(value)),
                    tokio_tungstenite::tungstenite::Message::Close(_) =>
                        Some(axum::extract::ws::Message::Close(None)),
                    tokio_tungstenite::tungstenite::Message::Frame(_) => None,
                };
                if let Some(forwarded) = forwarded
                    && downstream.send(forwarded).await.is_err()
                {
                    break;
                }
                if close { break }
            }
        }
    }
}

async fn end_voice_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let voice_state = state.runtime.voice_state().await;
    let session = voice_state
        .sessions
        .get_session(&id)
        .await
        .ok_or_else(|| ApiError::not_found("voice session not found"))?;
    require_voice_session_owner(&state, &auth, session.owner_client_id()).await?;
    voice_state
        .sessions
        .end_session(&id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "ended": id })))
}

async fn activate_newly_built_runtime(state: &AppState, binary: &std::path::Path) {
    let active = state.runtime.active_runtimes().await;
    if let Some(entry) = runtimes::list(&state.data_dir, &active, None, false)
        .into_iter()
        .find(|entry| entry.path == binary.display().to_string())
    {
        let _ = state.runtime.activate_runtime_entry(&entry).await;
        state.invalidate_runtimes_cache().await;
    }
}

#[derive(Debug, Deserialize)]
struct BuildRuntimeQuery {
    #[serde(default)]
    stream: bool,
    /// Assign the finished build to this model alone, instead of making it the
    /// default for every model.
    #[serde(default)]
    model_id: Option<String>,
}

/// Put a finished build to use: for one model, or for all of them.
async fn adopt_built_runtime(
    state: &AppState,
    binary: &std::path::Path,
    model_id: Option<&str>,
) -> anyhow::Result<()> {
    let Some(model_id) = model_id else {
        activate_newly_built_runtime(state, binary).await;
        return Ok(());
    };
    let active = state.runtime.active_runtimes().await;
    let entry = runtimes::list(&state.data_dir, &active, None, false)
        .into_iter()
        .find(|entry| entry.path == binary.display().to_string())
        .ok_or_else(|| anyhow::anyhow!("the build finished but is not in the runtime list"))?;
    // The next load switches to it. Switching now would stop whatever model is
    // running, which may have nothing to do with this build.
    model_bindings::set_binding(&state.data_dir, model_id, &entry.id).await?;
    Ok(())
}

async fn build_runtime(
    State(state): State<AppState>,
    Query(query): Query<BuildRuntimeQuery>,
    Json(request): Json<builds::BuildRequest>,
) -> Response {
    let model_id = query.model_id.filter(|id| !id.is_empty());
    if let Some(model_id) = &model_id
        && runtimes::engine_for_model_id(model_id) != Some(request.engine.as_str())
    {
        return ApiError::bad_request(format!("`{model_id}` does not run on {}", request.engine))
            .into_response();
    }
    if !query.stream {
        return match builds::run_build_with_progress(
            &state.data_dir,
            request,
            &state.active_builds,
            Box::new(|_| {}),
        )
        .await
        {
            Ok(binary) => {
                state.invalidate_runtimes_cache().await;
                if let Err(error) = adopt_built_runtime(&state, &binary, model_id.as_deref()).await
                {
                    return ApiError::internal(error).into_response();
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "binary": binary.display().to_string(),
                        "status": "ready"
                    })),
                )
                    .into_response()
            }
            Err(report) => ApiError::bad_request(format_build_failure(&report)).into_response(),
        };
    }
    let (tx, rx) = progress_channel();
    let label = format!("Build {}", request.engine);
    let job = match state
        .db
        .create_queued_download_job(crate::db::QueuedDownloadJobInput {
            repo_id: &request.repository,
            filename: "runtime source build",
            revision: &request.revision,
            kind: "runtime-build",
            payload: None,
            label: Some(&label),
            status: "pending",
        })
        .await
    {
        Ok(job) => job,
        Err(error) => return ApiError::internal(error).into_response(),
    };
    let data_dir = state.data_dir.clone();
    let db = state.db.clone();
    let progress_db = db.clone();
    let active_builds = state.active_builds.clone();
    let build_slots = state.build_slots.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let job_id = job.id;
        let progress_job_id = job_id.clone();
        let _ = db
            .update_download_job_message(&job_id, "Waiting for the build slot")
            .await;
        let Ok(slot) = build_slots.acquire_owned().await else {
            let _ = db.fail_download_job(&job_id, "build queue is closed").await;
            return;
        };
        if db
            .get_download_job_public(&job_id)
            .await
            .is_ok_and(|job| job.status == "cancelled")
        {
            return;
        }
        if let Err(error) = db.start_download_job(&job_id).await {
            push_progress(
                &tx,
                ProgressEvent::error(format!("build did not start: {error}")),
            );
            return;
        }
        let (terminal_tx, terminal_rx) = tokio::sync::oneshot::channel();
        let mut terminal_tx = Some(terminal_tx);
        let result = builds::run_build_with_progress(
            &data_dir,
            request,
            &active_builds,
            Box::new(move |event| {
                // The job must settle and the runtime must activate before the
                // SSE stream closes on its first terminal event.
                if event.done == Some(true) {
                    if let Some(sender) = terminal_tx.take() {
                        let _ = sender.send(event);
                    }
                    return;
                }
                let db = progress_db.clone();
                let job_id = progress_job_id.clone();
                if let Some(build_id) = event
                    .result
                    .as_ref()
                    .and_then(|value| value.get("build_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let task_db = db.clone();
                    let task_job_id = job_id.clone();
                    tokio::spawn(async move {
                        let _ = task_db
                            .set_download_job_payload(&task_job_id, &build_id)
                            .await;
                    });
                } else if let Some(percent) = event.percent {
                    let task_db = db.clone();
                    let job_id = job_id.clone();
                    tokio::spawn(async move {
                        let _ = task_db
                            .update_download_job_progress(
                                &job_id,
                                percent.round() as u64,
                                Some(100),
                            )
                            .await;
                    });
                }
                if event.phase != "log"
                    && let Some(message) = event.message.as_deref()
                {
                    let task_db = db.clone();
                    let job_id = job_id.clone();
                    let message = message.to_owned();
                    tokio::spawn(async move {
                        let _ = task_db.update_download_job_message(&job_id, &message).await;
                    });
                }
                push_progress(&progress_tx, event);
            }),
        )
        .await;
        match result {
            Ok(binary) => {
                if let Err(error) = db.complete_download_job(&job_id, "", 100).await {
                    push_progress(
                        &tx,
                        ProgressEvent::error(format!(
                            "build finished after its job was settled: {error}"
                        )),
                    );
                    return;
                }
                cache_state.invalidate_runtimes_cache().await;
                if let Err(error) =
                    adopt_built_runtime(&cache_state, &binary, model_id.as_deref()).await
                {
                    push_progress(
                        &tx,
                        ProgressEvent::error(format!(
                            "The build finished but could not be assigned to the model: {error}"
                        )),
                    );
                    return;
                }
                let mut done = terminal_rx.await.unwrap_or_else(|_| {
                    ProgressEvent::done(json!({
                        "binary": binary.display().to_string(),
                        "status": "ready"
                    }))
                });
                // Tells the client this host assigned it; older ones do not.
                if let Some(model_id) = model_id
                    && let Some(Value::Object(result)) = &mut done.result
                {
                    result.insert("model_id".to_owned(), json!(model_id));
                }
                push_progress(&tx, done);
            }
            Err(report) => {
                let _ = db.fail_download_job(&job_id, &report.message).await;
                push_progress(
                    &tx,
                    ProgressEvent::build_failed(
                        &serde_json::to_value(&report)
                            .unwrap_or_else(|_| json!({ "message": report.message })),
                    ),
                );
            }
        }
        drop(slot);
    });
    progress_sse(rx)
}

#[derive(Debug, Deserialize)]
struct CancelBuildRequest {
    build_id: String,
}

#[derive(Debug, Deserialize)]
struct CancelBuildJobRequest {
    job_id: String,
}

async fn cancel_build(
    State(state): State<AppState>,
    Json(request): Json<CancelBuildRequest>,
) -> ApiResult<Json<Value>> {
    if state.active_builds.cancel(&request.build_id) {
        Ok(Json(json!({ "cancelled": request.build_id })))
    } else {
        Err(ApiError::bad_request(format!(
            "no in-progress build with id `{}`",
            request.build_id
        )))
    }
}

/// Cancel a runtime build from its durable tray row.
async fn cancel_build_job(
    State(state): State<AppState>,
    Json(request): Json<CancelBuildJobRequest>,
) -> ApiResult<Json<Value>> {
    let job = state
        .db
        .get_download_job_public(&request.job_id)
        .await
        .map_err(|_| ApiError::bad_request("no such build job"))?;
    if job.kind != "runtime-build" {
        return Err(ApiError::bad_request("that job is not a runtime build"));
    }
    if job.status == "pending" {
        state
            .db
            .cancel_download_job(&request.job_id)
            .await
            .map_err(ApiError::internal)?;
        return Ok(Json(
            json!({ "cancelled": request.job_id, "queued_only": true }),
        ));
    }
    let build_id = job
        .payload
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("build is still starting; try again in a moment"))?;
    state
        .db
        .cancel_download_job(&request.job_id)
        .await
        .map_err(ApiError::bad_request)?;
    let signalled = state.active_builds.cancel(build_id);
    Ok(Json(json!({
        "cancelled": request.job_id,
        "signalled": signalled
    })))
}

fn format_build_failure(report: &builds::BuildFailureReport) -> String {
    if report.hints.is_empty() {
        report.message.clone()
    } else {
        format!(
            "{}\n\n{}",
            report.message,
            report
                .hints
                .iter()
                .map(|hint| format!("- {hint}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
}

async fn download_model(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<download::DownloadRequest>,
) -> Response {
    if !query.stream {
        // Keep the original request on the job row even for the older
        // synchronous endpoint. The download tray can pause these jobs, and
        // resume needs the engine as well as the repository and filename.
        let tracked = match track_gguf_download(&state, &request).await {
            Ok(tracked) => tracked,
            Err(error) => return error.into_response(),
        };
        let (job_id, cancel) = tracked;
        let result = download::download_gguf_with_progress(
            &state.http,
            &state.data_dir,
            request,
            Box::new(|_| {}),
            Some((state.db.clone(), job_id.clone())),
            Some(cancel.clone()),
        )
        .await;
        finalize_direct_download(
            &state.db,
            &state.data_dir,
            &state.active_downloads,
            &job_id,
            &cancel,
            result.as_ref().err(),
        )
        .await;
        return match result {
            Ok(result) => {
                state.invalidate_models_cache().await;
                (StatusCode::OK, Json(json!(result))).into_response()
            }
            Err(error) => ApiError::bad_request(error).into_response(),
        };
    }

    let (tx, rx) = progress_channel();
    let http = state.http.clone();
    let data_dir = state.data_dir.clone();
    let db = state.db.clone();
    let active_downloads = state.active_downloads.clone();
    let cache_state = state.clone();
    let tracked = match track_gguf_download(&state, &request).await {
        Ok(tracked) => tracked,
        Err(error) => return error.into_response(),
    };
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let (job_id, cancel) = tracked;
        let result = download::download_gguf_with_progress(
            &http,
            &data_dir,
            request,
            Box::new(move |event| {
                push_progress(&progress_tx, event);
            }),
            Some((db.clone(), job_id.clone())),
            Some(cancel.clone()),
        )
        .await;
        finalize_direct_download(
            &db,
            &data_dir,
            &active_downloads,
            &job_id,
            &cancel,
            result.as_ref().err(),
        )
        .await;
        match result {
            Ok(download_result) => {
                cache_state.invalidate_models_cache().await;
                push_progress(
                    &tx,
                    ProgressEvent::done(
                        serde_json::to_value(&download_result).unwrap_or_else(|_| json!({})),
                    ),
                );
            }
            Err(error) => {
                push_progress(&tx, ProgressEvent::error(error.to_string()));
            }
        }
    });
    progress_sse(rx)
}

async fn download_mlx_model(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<download::MlxDownloadRequest>,
) -> Response {
    if !query.stream {
        let result = download::download_mlx_snapshot_with_progress(
            &state.http,
            &state.data_dir,
            request,
            Box::new(|_| {}),
            None,
            None,
        )
        .await;
        return match result {
            Ok(result) => {
                state.invalidate_models_cache().await;
                (StatusCode::OK, Json(json!(result))).into_response()
            }
            Err(error) => ApiError::bad_request(error).into_response(),
        };
    }

    let (tx, rx) = progress_channel();
    let http = state.http.clone();
    let data_dir = state.data_dir.clone();
    let tracked = match track_resumable_download(
        &state,
        &crate::download_queue::QueuedWork::Mlx(request.clone()),
    )
    .await
    {
        Ok(tracked) => tracked,
        Err(error) => return error.into_response(),
    };
    let db = state.db.clone();
    let active_downloads = state.active_downloads.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let (job_id, cancel) = tracked;
        let result = download::download_mlx_snapshot_with_progress(
            &http,
            &data_dir,
            request,
            Box::new(move |event| {
                push_progress(&progress_tx, event);
            }),
            Some((db.clone(), job_id.clone())),
            Some(cancel.clone()),
        )
        .await;
        finalize_direct_download(
            &db,
            &data_dir,
            &active_downloads,
            &job_id,
            &cancel,
            result.as_ref().err(),
        )
        .await;
        match result {
            Ok(download_result) => {
                cache_state.invalidate_models_cache().await;
                push_progress(
                    &tx,
                    ProgressEvent::done(
                        serde_json::to_value(&download_result).unwrap_or_else(|_| json!({})),
                    ),
                );
            }
            Err(error) => {
                push_progress(&tx, ProgressEvent::error(error.to_string()));
            }
        }
    });
    progress_sse(rx)
}

#[derive(Debug, Deserialize)]
struct CancelDownloadRequest {
    job_id: String,
}

async fn cancel_model_download(
    State(state): State<AppState>,
    Json(request): Json<CancelDownloadRequest>,
) -> ApiResult<Json<Value>> {
    state
        .db
        .cancel_download_job(&request.job_id)
        .await
        .map_err(ApiError::bad_request)?;
    let signalled = state.active_downloads.cancel(&request.job_id);
    if !signalled {
        // A paused or still-queued job has no worker to delete its partial.
        discard_job_partials(&state.db, &state.data_dir, &request.job_id).await;
    }
    Ok(Json(json!({
        "cancelled": request.job_id,
        "queued_only": !signalled
    })))
}

async fn discard_job_partials(db: &crate::db::Database, data_dir: &std::path::Path, job_id: &str) {
    let Ok(job) = db.get_download_job_public(job_id).await else {
        return;
    };
    let work = match job.payload.as_deref().map(serde_json::from_str) {
        Some(Ok(work)) => work,
        // Rows from before the queue stored their request were single GGUF files.
        None if job.kind == "gguf" => {
            crate::download_queue::QueuedWork::Gguf(download::DownloadRequest {
                repo_id: job.repo_id,
                filename: job.filename,
                revision: job.revision,
                engine: "llama.cpp".to_owned(),
                beside_model_id: None,
                download_group: None,
            })
        }
        _ => return,
    };
    crate::download_queue::discard_partials(data_dir, &work).await;
}

/// Add work to the download queue.
///
/// One transfer runs at a time, but anything can be queued while one is in
/// flight, and the job row keeps enough detail to resume after a pause.
async fn enqueue_work(
    state: &AppState,
    work: crate::download_queue::QueuedWork,
) -> ApiResult<Json<Value>> {
    let payload = serde_json::to_string(&work).map_err(ApiError::internal)?;
    let job = state
        .db
        .create_queued_download_job(crate::db::QueuedDownloadJobInput {
            repo_id: &work.repo_id(),
            filename: &work.filename(),
            revision: &work.revision(),
            kind: work.kind(),
            payload: Some(&payload),
            label: Some(&work.label()),
            status: "pending",
        })
        .await
        .map_err(ApiError::bad_request)?;
    state
        .download_queue
        .enqueue(crate::download_queue::QueuedDownload {
            job_id: job.id.clone(),
            work,
        })
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "job_id": job.id, "status": job.status })))
}

#[derive(Debug, Deserialize)]
struct WikipediaLibraryQuery {
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Deserialize)]
struct WikipediaInstallRequest {
    id: String,
}

async fn wikipedia_library(
    State(state): State<AppState>,
    Query(query): Query<WikipediaLibraryQuery>,
) -> ApiResult<Json<wikipedia::WikipediaLibrary>> {
    let library = wikipedia::library(&state.http, &state.data_dir, query.refresh)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(library))
}

async fn install_wikipedia_archive(
    State(state): State<AppState>,
    Json(request): Json<WikipediaInstallRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if let Some(job) = active_wikipedia_job(&state, &request.id).await? {
        return Ok((
            StatusCode::OK,
            Json(json!({ "job_id": job.id, "status": job.status })),
        ));
    }
    let archive = wikipedia::resolve_install(&state.http, &state.data_dir, &request.id)
        .await
        .map_err(ApiError::bad_request)?;
    let body = enqueue_work(
        &state,
        crate::download_queue::QueuedWork::Wikipedia(archive),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, body))
}

async fn remove_wikipedia_archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if active_wikipedia_job(&state, &id).await?.is_some() {
        return Err(ApiError::bad_request(
            "that Wikipedia archive is still downloading; cancel it before removing it",
        ));
    }
    wikipedia::remove(&state.data_dir, &id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "removed": id })))
}

/// Installed knowledge sources with their provenance.
async fn knowledge_sources(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let data_dir = state.data_dir.clone();
    let sources = tokio::task::spawn_blocking(move || knowledge::sources(&data_dir))
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "sources": sources })))
}

/// The provider API over HTTP: the same search the tools run.
async fn knowledge_search(
    State(state): State<AppState>,
    Json(arguments): Json<Value>,
) -> ApiResult<Json<Value>> {
    let text = knowledge::search_tool(&state.data_dir, &arguments)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "text": text })))
}

async fn knowledge_read(
    State(state): State<AppState>,
    Json(arguments): Json<Value>,
) -> ApiResult<Json<Value>> {
    let text = knowledge::read_tool(&state.data_dir, &arguments)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "text": text })))
}

async fn knowledge_query(
    State(state): State<AppState>,
    Json(arguments): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_knowledge_packs()?;
    let text = knowledge::query_tool(&state.data_dir, &arguments)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "text": text })))
}

async fn knowledge_entity(
    State(state): State<AppState>,
    Json(arguments): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_knowledge_packs()?;
    let text = knowledge::entity_tool(&state.data_dir, &arguments)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "text": text })))
}

fn knowledge_packs_on() -> bool {
    knowledge::packs::PackFlag::current().enabled()
}

/// Every pack route but the library answers this while the flag is off; the
/// library reports `enabled: false` so clients can hide the feature.
fn require_knowledge_packs() -> ApiResult<()> {
    if knowledge_packs_on() {
        Ok(())
    } else {
        Err(ApiError::not_found(
            brazier_protocol::knowledge_packs::DISABLED_MESSAGE,
        ))
    }
}

async fn pack_library(
    State(state): State<AppState>,
    Query(query): Query<WikipediaLibraryQuery>,
) -> ApiResult<Json<knowledge::packs::PackLibrary>> {
    let library = knowledge::packs::library(&state.data_dir, query.refresh)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(library))
}

async fn install_pack(
    State(state): State<AppState>,
    Json(request): Json<WikipediaInstallRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_knowledge_packs()?;
    if let Some(job) = active_knowledge_job(&state, &request.id).await? {
        return Ok((
            StatusCode::OK,
            Json(json!({ "job_id": job.id, "status": job.status })),
        ));
    }
    let pack = knowledge::packs::resolve_install(&state.data_dir, &request.id)
        .await
        .map_err(ApiError::bad_request)?;
    let body = enqueue_work(
        &state,
        crate::download_queue::QueuedWork::Knowledge(knowledge::InstallRequest::Pack(pack)),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, body))
}

async fn remove_pack(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_knowledge_packs()?;
    if active_knowledge_job(&state, &id).await?.is_some() {
        return Err(ApiError::conflict(
            "that pack is still downloading; cancel it before removing it",
        ));
    }
    knowledge::packs::remove(&state.data_dir, &id).map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "removed": id })))
}

async fn knowledge_registry(
    State(state): State<AppState>,
) -> Json<knowledge::packs::RegistrySettings> {
    Json(knowledge::packs::settings(&state.data_dir))
}

async fn update_knowledge_registry(
    State(state): State<AppState>,
    Json(settings): Json<knowledge::packs::RegistrySettings>,
) -> ApiResult<Json<knowledge::packs::RegistrySettings>> {
    require_knowledge_packs()?;
    knowledge::packs::save_settings(&state.data_dir, &settings)
        .map(Json)
        .map_err(ApiError::bad_request)
}

/// Build a searchable pack from a folder or file on this machine.
async fn import_knowledge(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<knowledge::packs::ImportRequest>,
) -> ApiResult<Json<knowledge::packs::PackView>> {
    require_knowledge_packs()?;
    // The request names a path on this machine and its text becomes readable
    // through the knowledge tools, so a paired device may not start one.
    if !auth.owner {
        return Err(ApiError::forbidden(
            "documents can only be imported from the computer that holds them",
        ));
    }
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || knowledge::packs::import_documents(&data_dir, &request))
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .map_err(ApiError::bad_request)
}

async fn kiwix_library(
    State(state): State<AppState>,
    Query(query): Query<WikipediaLibraryQuery>,
) -> ApiResult<Json<knowledge::kiwix::KiwixLibrary>> {
    let library = knowledge::kiwix::library(&state.http, &state.data_dir, query.refresh)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(library))
}

async fn install_kiwix_archive(
    State(state): State<AppState>,
    Json(request): Json<WikipediaInstallRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if let Some(job) = active_knowledge_job(&state, &request.id).await? {
        return Ok((
            StatusCode::OK,
            Json(json!({ "job_id": job.id, "status": job.status })),
        ));
    }
    let archive = knowledge::kiwix::resolve_install(&state.http, &state.data_dir, &request.id)
        .await
        .map_err(ApiError::bad_request)?;
    let body = enqueue_work(
        &state,
        crate::download_queue::QueuedWork::Knowledge(knowledge::InstallRequest::Kiwix(archive)),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, body))
}

async fn remove_kiwix_archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if active_knowledge_job(&state, &id).await?.is_some() {
        return Err(ApiError::conflict(
            "that archive is still downloading; cancel it before removing it",
        ));
    }
    knowledge::kiwix::remove(&state.data_dir, &id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "removed": id })))
}

async fn active_knowledge_job(
    state: &AppState,
    id: &str,
) -> ApiResult<Option<crate::db::DownloadJob>> {
    let jobs = state
        .db
        .list_download_jobs(500)
        .await
        .map_err(ApiError::internal)?;
    Ok(jobs.into_iter().find(|job| {
        job.kind == "knowledge"
            && job.repo_id == id
            && matches!(job.status.as_str(), "pending" | "downloading" | "paused")
    }))
}

async fn active_wikipedia_job(
    state: &AppState,
    id: &str,
) -> ApiResult<Option<crate::db::DownloadJob>> {
    let jobs = state
        .db
        .list_download_jobs(500)
        .await
        .map_err(ApiError::internal)?;
    Ok(jobs.into_iter().find(|job| {
        job.kind == "wikipedia"
            && job.repo_id == id
            && matches!(job.status.as_str(), "pending" | "downloading" | "paused")
    }))
}

async fn queue_model_download(
    State(state): State<AppState>,
    Json(request): Json<download::DownloadRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if let Some(model_id) = request.beside_model_id.as_deref() {
        let settings = state.runtime.settings().await;
        let extra_paths: Vec<PathBuf> = settings
            .extra_model_library_paths
            .iter()
            .map(PathBuf::from)
            .collect();
        models_store::projector_destination(
            &state.data_dir,
            model_id,
            &request.filename,
            &extra_paths,
        )
        .map_err(ApiError::bad_request)?;
    }
    let _creating = GGUF_JOB_LOCK.lock().await;
    if let Some(job) = active_gguf_job(&state, &request, true).await? {
        let placed_beside = match job.payload.as_deref().map(serde_json::from_str) {
            Some(Ok(crate::download_queue::QueuedWork::Gguf(existing))) => existing.beside_model_id,
            _ => None,
        };
        let same_placement = placed_beside == request.beside_model_id;
        if !same_placement {
            return Err(ApiError::conflict(
                "that file is already downloading for another model; try again when it finishes",
            ));
        }
        return Ok((
            StatusCode::OK,
            Json(json!({ "job_id": job.id, "status": job.status })),
        ));
    }
    let body = enqueue_work(&state, crate::download_queue::QueuedWork::Gguf(request)).await?;
    Ok((StatusCode::ACCEPTED, body))
}

/// Held while checking for an active download of a GGUF file and creating its
/// job, so two quick requests cannot both find none and both start.
static GGUF_JOB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A queued, running or (with `include_paused`) paused job for the same file.
/// Every download of a file writes the same partial, so a second transfer
/// would interleave its bytes with the first.
async fn active_gguf_job(
    state: &AppState,
    request: &download::DownloadRequest,
    include_paused: bool,
) -> ApiResult<Option<crate::db::DownloadJob>> {
    let jobs = state
        .db
        .list_download_jobs(500)
        .await
        .map_err(ApiError::internal)?;
    Ok(jobs.into_iter().find(|job| {
        job.kind == "gguf"
            && job.repo_id == request.repo_id
            && job.filename == request.filename
            && job.revision == request.revision
            && match job.status.as_str() {
                "pending" | "downloading" => true,
                "paused" => include_paused,
                _ => false,
            }
    }))
}

async fn track_gguf_download(
    state: &AppState,
    request: &download::DownloadRequest,
) -> ApiResult<(String, std::sync::Arc<crate::active_downloads::StopFlag>)> {
    let _creating = GGUF_JOB_LOCK.lock().await;
    if active_gguf_job(state, request, false).await?.is_some() {
        return Err(ApiError::conflict(
            "that file is already downloading; follow it in the downloads list",
        ));
    }
    track_resumable_download(
        state,
        &crate::download_queue::QueuedWork::Gguf(request.clone()),
    )
    .await
}

#[derive(Debug, Deserialize)]
struct QueueSnapshotRequest {
    repo_id: String,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default = "default_main_revision")]
    revision: String,
}

fn default_main_revision() -> String {
    "main".to_owned()
}

/// Queue a multi-file snapshot: MLX, vLLM-Omni, Fish MLX, or streaming ASR.
async fn queue_snapshot_download(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    Json(request): Json<QueueSnapshotRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let engine = request.engine.unwrap_or_else(|| match kind.as_str() {
        "vllm-omni" => voice::ENGINE_VLLM_OMNI.to_owned(),
        "fish-mlx" => voice::ENGINE_FISH_MLX.to_owned(),
        "streaming-asr" => streaming_asr::ENGINE.to_owned(),
        _ => "mlx-lm".to_owned(),
    });
    let snapshot = download::MlxDownloadRequest {
        repo_id: request.repo_id,
        engine,
        revision: request.revision,
    };
    if snapshot.engine == voice::ENGINE_VLLM_OMNI
        || snapshot.engine == voice::ENGINE_FISH_MLX
        || voice::is_fish_model_repo(&snapshot.repo_id)
    {
        ensure_fish_license_consent(&state, &snapshot.repo_id)
            .await
            .map_err(ApiError::bad_request)?;
    }
    let work = match kind.as_str() {
        "mlx" => crate::download_queue::QueuedWork::Mlx(snapshot),
        "vllm-omni" | "fish-mlx" => crate::download_queue::QueuedWork::Voice(snapshot),
        "streaming-asr" => crate::download_queue::QueuedWork::StreamingAsr(snapshot),
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown snapshot kind `{other}`"
            )));
        }
    };
    let body = enqueue_work(&state, work).await?;
    Ok((StatusCode::ACCEPTED, body))
}

/// Queue a stable-diffusion.cpp bundle install.
async fn queue_sdcpp_install(
    State(state): State<AppState>,
    Json(request): Json<InstallSdcppBundleRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let bundle = match (request.bundle, request.id) {
        (Some(bundle), _) => {
            sdcpp_catalog::validate(&bundle).map_err(ApiError::bad_request)?;
            bundle
        }
        (None, Some(id)) => sdcpp_catalog::find(&state.data_dir, &id)
            .ok_or_else(|| ApiError::bad_request(format!("unknown model bundle `{id}`")))?,
        (None, None) => return Err(ApiError::bad_request("id or bundle is required")),
    };
    let bundle = bundle
        .with_variant(request.variant.as_deref())
        .map_err(ApiError::bad_request)?;
    ensure_license_consent(&state, &bundle)
        .await
        .map_err(ApiError::bad_request)?;
    let body = enqueue_work(
        &state,
        crate::download_queue::QueuedWork::SdcppBundle(Box::new(bundle)),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, body))
}

#[derive(Debug, Deserialize)]
struct DownloadJobRequest {
    job_id: String,
}

/// Pause a download, keeping its partial file for a later resume.
async fn pause_model_download(
    State(state): State<AppState>,
    Json(request): Json<DownloadJobRequest>,
) -> ApiResult<Json<Value>> {
    use crate::active_downloads::StopReason;
    // Persist the transition immediately even for an active transfer. This
    // keeps the tray honest while the worker cooperatively stops, and the
    // worker's later pause is deliberately allowed to observe "already
    // paused" without changing it again.
    state
        .db
        .pause_download_job(&request.job_id)
        .await
        .map_err(ApiError::bad_request)?;
    let signalled = state
        .active_downloads
        .stop(&request.job_id, StopReason::Pause);
    Ok(Json(json!({
        "paused": request.job_id,
        "queued_only": !signalled
    })))
}

/// Forget a finished, failed, or cancelled job so it leaves the list.
async fn dismiss_model_download(
    State(state): State<AppState>,
    Json(request): Json<DownloadJobRequest>,
) -> ApiResult<Json<Value>> {
    state
        .db
        .dismiss_download_job(&request.job_id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "dismissed": request.job_id })))
}

/// Clear every settled job at once, for a list that has built up over time.
async fn dismiss_finished_model_downloads(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let dismissed = state
        .db
        .dismiss_finished_download_jobs()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "dismissed": dismissed })))
}

/// Put a paused, failed, or cancelled job back in line. The transfer resumes
/// from its partial file rather than starting over.
async fn resume_model_download(
    State(state): State<AppState>,
    Json(request): Json<DownloadJobRequest>,
) -> ApiResult<Json<Value>> {
    if state.active_downloads.is_running(&request.job_id) {
        return Err(ApiError::conflict(
            "this download is still stopping; wait a moment and try resuming again",
        ));
    }
    state
        .db
        .get_download_job_public(&request.job_id)
        .await
        .map_err(|_| ApiError::bad_request("no such download job"))?;
    state
        .download_queue
        .resume_job(&state.db, &request.job_id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "resumed": request.job_id })))
}

#[derive(Deserialize, Default)]
struct ModelListQuery {
    #[serde(default)]
    refresh: bool,
}

async fn list_models(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ModelListQuery>,
) -> ApiResult<Json<Value>> {
    // Explicit library refreshes should pick up newly copied files and
    // servers that came online after startup. Ordinary reads stay cached.
    if query.refresh && auth.has_scope(crate::client_auth::ClientScope::Management) {
        state.invalidate_models_cache().await;
    }
    let models = state.runtime.models().await.map_err(ApiError::internal)?;
    let settings = state.runtime.settings().await;
    let extra_paths: Vec<PathBuf> = settings
        .extra_model_library_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    let data = models
        .into_iter()
        .map(|model| {
            let projectors =
                models_store::projectors_for_model(&state.data_dir, &model.id, &extra_paths);
            // Lets a client without management access (a paired phone) offer the right image inputs.
            let conditioning = sdcpp::model_video_conditioning(&state.data_dir, &model.id)
                .map(video_conditioning_name);
            json!({
                "id": model.id,
                "object": "model",
                "owned_by": format!("brazier:{}", model.engine),
                "operations":model.operations,
                "engine": model.engine,
                "capabilities": model.capabilities,
                "size_bytes": model.size_bytes,
                "read_only": model.read_only,
                "library_label": model.library_label,
                "repo_id": models_store::managed_repo_id(&model.id),
                "projectors": projectors,
                "conditioning": conditioning,
                "supports_init_image": model.id.starts_with("sdcpp-image:") && sdcpp::supports_init_image(&state.data_dir, &model.id),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "object": "list", "data": data })))
}

#[derive(Debug, Deserialize)]
struct TranscriptionRequest {
    #[serde(default)]
    file_sha256: Option<String>,
    #[serde(default)]
    file_base64: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    stream: bool,
    /// Prefer `streaming-asr` or `whisper.cpp`. Default: streaming when stream=true.
    #[serde(default)]
    engine: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateStreamingTranscription {
    sample_rate: u32,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    lookahead: Option<u32>,
}

const STREAMING_TRANSCRIPTION_MAX_BYTES: usize = 4 * 1024 * 1024;
/// A JSON transcription request: base64 grows the audio by a third, and the
/// desktop app attaches audio files of up to 32 MB.
const TRANSCRIPTION_MAX_BYTES: usize = 48 * 1024 * 1024;

struct StreamingTranscriptionSession {
    /// The user whose device opened it; their other devices may follow it.
    user_id: String,
    started: std::time::Instant,
    audio: tokio::sync::Mutex<Option<tokio::sync::mpsc::Sender<Vec<u8>>>>,
    events: tokio::sync::Mutex<Option<StreamingAsrEventReceiver>>,
}

type StreamingAsrEventReceiver =
    tokio::sync::mpsc::Receiver<anyhow::Result<streaming_asr::WorkerEvent>>;
type StreamingTranscriptionSessions =
    tokio::sync::Mutex<HashMap<String, Arc<StreamingTranscriptionSession>>>;

static STREAMING_TRANSCRIPTION_SESSIONS: OnceLock<StreamingTranscriptionSessions> = OnceLock::new();

fn streaming_transcription_sessions() -> &'static StreamingTranscriptionSessions {
    STREAMING_TRANSCRIPTION_SESSIONS.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

fn owns_streaming_transcription(
    auth: &AuthContext,
    session: &StreamingTranscriptionSession,
) -> bool {
    auth.user_id == session.user_id
}

/// Reserve a decoder session before the browser opens its independent upload
/// and event requests. Two HTTP channels are intentional: Fetch exposes only
/// half-duplex request streaming, so its response cannot carry live deltas.
async fn create_streaming_transcription(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateStreamingTranscription>,
) -> ApiResult<Json<Value>> {
    if !(8_000..=96_000).contains(&request.sample_rate) {
        return Err(ApiError::bad_request(
            "sample_rate must be between 8000 and 96000",
        ));
    }
    let settings = state.runtime.settings().await;
    streaming_asr::resolve_python(
        &state.data_dir,
        settings.streaming_asr_python.as_deref(),
    )
    .ok_or_else(|| {
        ApiError::bad_request(
            "Streaming ASR requires a built streaming-asr Python environment. Install it under Runtimes.",
        )
    })?;
    let model_path = streaming_asr::resolve_model_path(
        &state.data_dir,
        request
            .model
            .as_deref()
            .or(settings.streaming_asr_model.as_deref()),
    )
    .ok_or_else(|| {
        ApiError::bad_request(
            "Streaming ASR requires a downloaded Nemotron ASR Streaming snapshot from Discover.",
        )
    })?;

    let id = Uuid::new_v4().to_string();
    let (audio_tx, audio_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    let (event_tx, events) = tokio::sync::mpsc::channel(64);
    let session = Arc::new(StreamingTranscriptionSession {
        user_id: auth.user_id.clone(),
        started: std::time::Instant::now(),
        audio: tokio::sync::Mutex::new(Some(audio_tx)),
        events: tokio::sync::Mutex::new(Some(events)),
    });
    streaming_transcription_sessions()
        .lock()
        .await
        .insert(id.clone(), session.clone());

    let runtime = state.runtime.clone();
    let sample_rate = request.sample_rate;
    let lookahead = request.lookahead;
    let cleanup_id = id.clone();
    tokio::spawn(async move {
        if let Err(error) = runtime
            .transcribe_streaming_pcm(
                &model_path,
                sample_rate,
                lookahead,
                audio_rx,
                event_tx.clone(),
            )
            .await
        {
            let _ = event_tx.send(Err(error)).await;
        }
        streaming_transcription_sessions()
            .lock()
            .await
            .remove(&cleanup_id);
    });
    // A renderer that creates a session and disappears before opening either
    // channel must not leave the worker waiting forever (or blocked on a full
    // unread events channel while holding the streaming_asr mutex).
    let expiry_id = id.clone();
    let expiry_session = Arc::downgrade(&session);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Some(session) = expiry_session.upgrade() {
            let audio_unopened = session.audio.lock().await.is_some();
            let events_unopened = session.events.lock().await.is_some();
            if audio_unopened || events_unopened {
                // Drop any unopened channel halves so `transcribe_streaming_pcm`
                // unblocks immediately instead of holding the runtime lock.
                if audio_unopened {
                    let _ = session.audio.lock().await.take();
                }
                if events_unopened {
                    let _ = session.events.lock().await.take();
                }
                streaming_transcription_sessions()
                    .lock()
                    .await
                    .remove(&expiry_id);
            }
        }
    });

    Ok(Json(json!({ "id": id })))
}

async fn streaming_transcription_session(
    id: &str,
    auth: &AuthContext,
) -> ApiResult<Arc<StreamingTranscriptionSession>> {
    let session = streaming_transcription_sessions()
        .lock()
        .await
        .get(id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("streaming transcription session not found"))?;
    if !owns_streaming_transcription(auth, &session) {
        return Err(ApiError::forbidden(
            "streaming transcription belongs to another client",
        ));
    }
    Ok(session)
}

async fn upload_streaming_transcription(
    Path(id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    request: Request,
) -> ApiResult<StatusCode> {
    let session = streaming_transcription_session(&id, &auth).await?;
    let audio = session
        .audio
        .lock()
        .await
        .take()
        .ok_or_else(|| ApiError::bad_request("streaming audio upload already started"))?;
    let mut body = request.into_body().into_data_stream();
    let mut received = 0_usize;
    let mut pending_byte = None;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(ApiError::bad_request)?;
        received = received
            .checked_add(chunk.len())
            .filter(|total| *total <= STREAMING_TRANSCRIPTION_MAX_BYTES)
            .ok_or_else(|| ApiError::bad_request("streaming audio exceeds the 4 MiB limit"))?;
        let mut chunk = chunk.to_vec();
        if let Some(byte) = pending_byte.take() {
            chunk.insert(0, byte);
        }
        if chunk.len() % 2 != 0 {
            pending_byte = chunk.pop();
        }
        if chunk.is_empty() {
            continue;
        }
        audio
            .send(chunk)
            .await
            .map_err(|_| ApiError::bad_request("streaming transcription ended"))?;
    }
    if pending_byte.is_some() {
        return Err(ApiError::bad_request("streaming PCM ended mid-sample"));
    }
    // Sender drops here; the runtime translates that into the worker's finish
    // command after every preceding chunk has crossed stdin.
    Ok(StatusCode::NO_CONTENT)
}

async fn streaming_transcription_events(
    Path(id): Path<String>,
    Extension(auth): Extension<AuthContext>,
) -> ApiResult<Response> {
    let session = streaming_transcription_session(&id, &auth).await?;
    let mut events = session
        .events
        .lock()
        .await
        .take()
        .ok_or_else(|| ApiError::bad_request("streaming event channel already opened"))?;
    let started = session.started;
    let stream_events = stream! {
        while let Some(item) = events.recv().await {
            match item {
                Ok(streaming_asr::WorkerEvent::Status { phase, message, latency_ms }) => {
                    yield Ok::<Event, Infallible>(Event::default()
                        .event("transcription.status")
                        .data(json!({
                            "type": "transcription.status",
                            "phase": phase,
                            "message": message,
                            "latency_ms": latency_ms,
                        }).to_string()));
                }
                Ok(streaming_asr::WorkerEvent::Delta { text }) => {
                    yield Ok::<Event, Infallible>(Event::default()
                        .event("transcription.delta")
                        .data(json!({ "type": "transcription.delta", "text": text }).to_string()));
                }
                Ok(streaming_asr::WorkerEvent::Done { text }) => {
                    yield Ok::<Event, Infallible>(Event::default()
                        .event("transcription.done")
                        .data(json!({
                            "type": "transcription.done",
                            "text": text,
                            "engine": streaming_asr::ENGINE,
                            "duration_ms": started.elapsed().as_millis() as u64,
                        }).to_string()));
                }
                Ok(streaming_asr::WorkerEvent::Error { message }) => {
                    yield Ok::<Event, Infallible>(Event::default()
                        .event("error")
                        .data(json!({ "error": { "message": message } }).to_string()));
                    break;
                }
                Err(error) => {
                    yield Ok::<Event, Infallible>(Event::default()
                        .event("error")
                        .data(json!({ "error": { "message": error.to_string() } }).to_string()));
                    break;
                }
            }
        }
    };
    Ok(Sse::new(stream_events)
        .keep_alive(KeepAlive::default())
        .into_response())
}

async fn resolve_transcription_blob(
    state: &AppState,
    auth: &AuthContext,
    request: &TranscriptionRequest,
) -> ApiResult<(String, String)> {
    let (bytes, mime) = if let Some(sha256) = request.file_sha256.as_deref() {
        require_blob(state, auth, sha256).await?;
        let (bytes, stored_mime) = blob_store::read_blob(&state.data_dir, sha256)
            .await
            .map_err(ApiError::bad_request)?;
        (bytes, request.mime_type.clone().unwrap_or(stored_mime))
    } else if let Some(encoded) = request.file_base64.as_deref() {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|error| ApiError::bad_request(format!("invalid file_base64: {error}")))?;
        (
            bytes,
            request
                .mime_type
                .clone()
                .unwrap_or_else(|| "audio/wav".to_owned()),
        )
    } else {
        return Err(ApiError::bad_request(
            "provide file_sha256 or file_base64 for transcription",
        ));
    };
    let stored =
        blob_store::store_bytes(&state.data_dir, &bytes, &mime, Some("transcription-input"))
            .await
            .map_err(ApiError::bad_request)?;
    grant_blob(state, &auth.user_id, &stored.sha256).await;
    Ok((stored.sha256, mime))
}

async fn audio_transcriptions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<TranscriptionRequest>,
) -> ApiResult<Response> {
    // Timed and reported, because which interface should transcribe a spoken
    // turn is an open question with two plausible answers — one binary
    // invocation against a resident Python worker — and it cannot be settled by
    // reasoning about them. `duration_ms` covers everything the daemon does with
    // the audio: decode, convert, and run the engine.
    let started = std::time::Instant::now();
    // Before anything about runtimes, so the answer for a file that is not
    // this user's never depends on what the host has installed.
    if let Some(sha256) = request.file_sha256.as_deref() {
        require_blob(&state, &auth, sha256).await?;
    }
    let settings = state.runtime.settings().await;
    let prefer_streaming = request.stream
        || request
            .engine
            .as_deref()
            .is_some_and(|engine| engine == streaming_asr::ENGINE);
    if prefer_streaming {
        // Checked for the actionable message; the worker resolves its own copy.
        streaming_asr::resolve_python(
            &state.data_dir,
            settings.streaming_asr_python.as_deref(),
        )
        .ok_or_else(|| {
            ApiError::bad_request(
                "Streaming ASR requires a built streaming-asr Python environment. Install it under Runtimes.".to_owned(),
            )
        })?;
        let model_path = streaming_asr::resolve_model_path(
            &state.data_dir,
            request
                .model
                .as_deref()
                .or(settings.streaming_asr_model.as_deref()),
        )
        .ok_or_else(|| {
            ApiError::bad_request(
                "Streaming ASR requires a downloaded Nemotron ASR Streaming snapshot from Discover.".to_owned(),
            )
        })?;
        let (sha256, mime) = resolve_transcription_blob(&state, &auth, &request).await?;
        let wav = media::materialize_wav_from_blob(&state.data_dir, &sha256, &mime)
            .await
            .map_err(ApiError::bad_request)?;
        // The worker outlives the request, so the model is loaded once per
        // session rather than once per utterance. Events arrive on a channel
        // either way; a non-streaming caller just collects them.
        let (tx, mut events) = tokio::sync::mpsc::channel(64);
        let transcription = {
            let runtime = state.runtime.clone();
            let model_path = model_path.clone();
            let wav = wav.clone();
            tokio::spawn(async move {
                runtime
                    .transcribe_streaming(&model_path, &wav, None, tx)
                    .await
            })
        };
        if !request.stream {
            while events.recv().await.is_some() {}
            let text = transcription
                .await
                .map_err(ApiError::internal)?
                .map_err(ApiError::bad_request)?;
            let _ = tokio::fs::remove_file(&wav).await;
            return Ok(Json(json!({
                "text": text.trim(),
                "engine": streaming_asr::ENGINE,
                "duration_ms": started.elapsed().as_millis() as u64,
            }))
            .into_response());
        }
        let stream_events = stream! {
            let mut finished = false;
            while let Some(item) = events.recv().await {
                match item {
                    Ok(streaming_asr::WorkerEvent::Status { phase, message, latency_ms }) => {
                        yield Ok::<Event, Infallible>(Event::default()
                            .event("transcription.status")
                            .data(json!({
                                "type": "transcription.status",
                                "phase": phase,
                                "message": message,
                                "latency_ms": latency_ms,
                            }).to_string()));
                    }
                    Ok(streaming_asr::WorkerEvent::Delta { text }) => {
                        yield Ok::<Event, Infallible>(Event::default()
                            .event("transcription.delta")
                            .data(json!({
                                "type": "transcription.delta",
                                "text": text,
                            }).to_string()));
                    }
                    Ok(streaming_asr::WorkerEvent::Done { text }) => {
                        finished = true;
                        yield Ok::<Event, Infallible>(Event::default()
                            .event("transcription.done")
                            .data(json!({
                                "type": "transcription.done",
                                "text": text,
                                "engine": streaming_asr::ENGINE,
                                "duration_ms": started.elapsed().as_millis() as u64,
                            }).to_string()));
                    }
                    Ok(streaming_asr::WorkerEvent::Error { message }) => {
                        finished = true;
                        yield Ok::<Event, Infallible>(Event::default()
                            .event("error")
                            .data(json!({ "error": { "message": message } }).to_string()));
                        break;
                    }
                    Err(error) => {
                        finished = true;
                        yield Ok::<Event, Infallible>(Event::default()
                            .event("error")
                            .data(json!({ "error": { "message": error.to_string() } }).to_string()));
                        break;
                    }
                }
            }
            // The worker can fail before it sends any event (no interpreter,
            // a worker that will not start). Its error is only in the task's
            // result, so it is sent here rather than ending the stream silently.
            if !finished {
                let message = match transcription.await {
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                    Ok(Ok(_)) => "The transcription ended without a result.".to_owned(),
                };
                yield Ok::<Event, Infallible>(Event::default()
                    .event("error")
                    .data(json!({ "error": { "message": message } }).to_string()));
            }
            let _ = tokio::fs::remove_file(&wav).await;
        };
        return Ok(Sse::new(stream_events)
            .keep_alive(KeepAlive::default())
            .into_response());
    }

    let binary = whisper::resolve_binary(&state.data_dir, settings.whisper_binary.as_deref())
        .ok_or_else(|| ApiError::bad_request(media::asr_missing_message().to_owned()))?;
    let model_pref = request
        .model
        .as_deref()
        .or(settings.whisper_model.as_deref());
    let model_path = whisper::resolve_model_path(&state.data_dir, model_pref);
    if !whisperkit::is_whisperkit_binary(&binary) && model_path.is_none() {
        return Err(ApiError::bad_request(
            media::asr_missing_message().to_owned(),
        ));
    }

    let (sha256, mime) = resolve_transcription_blob(&state, &auth, &request).await?;
    let engine = if whisperkit::is_whisperkit_binary(&binary) {
        whisperkit::ENGINE
    } else {
        whisper::ENGINE
    };

    let mut messages = vec![crate::types::OpenAiMessage {
        role: "user".into(),
        content: json!([{
            "type": "brazier_blob",
            "brazier_blob": {
                "sha256": sha256,
                "mime_type": mime,
                "name": "audio"
            }
        }]),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
    }];
    let caps = crate::types::ModelCapabilities {
        input_modalities: vec!["audio".into()],
        output_modalities: vec!["text".into()],
        streaming: false,
        tools: false,
        reasoning: false,
        max_context_length: None,
        reasoning_modes: Vec::new(),
        harmony: false,
        audio_input: None,
        computer_use: false,
    };
    let ctx = media::MediaContext {
        model_id: "",
        data_dir: &state.data_dir,
        model_caps: &caps,
        features: media::PipelineFeatures {
            asr: true,
            video_preprocess: media::ffmpeg_available(),
        },
        whisper_binary: Some(binary),
        whisper_model: model_path,
        whisper_model_pref: model_pref,
        whisper_profile: model_pref.and_then(|id| {
            model_settings::load(&state.data_dir)
                .transcription(id)
                .cloned()
        }),
    };
    media::prepare_messages(&ctx, &mut messages, None)
        .await
        .map_err(ApiError::bad_request)?;
    let text = messages
        .first()
        .and_then(|message| match &message.content {
            Value::Array(parts) => parts
                .iter()
                .find_map(|part| part.get("text").and_then(Value::as_str)),
            Value::String(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("")
        .lines()
        .skip_while(|line| line.starts_with('['))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    Ok(Json(json!({
        "text": text,
        "engine": engine,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
    .into_response())
}

async fn download_streaming_asr_model(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<download::MlxDownloadRequest>,
) -> Response {
    let mut request = request;
    request.engine = streaming_asr::ENGINE.to_owned();
    if !query.stream {
        let result = download::download_streaming_asr_snapshot_with_progress(
            &state.http,
            &state.data_dir,
            request,
            Box::new(|_| {}),
            None,
            None,
        )
        .await;
        return match result {
            Ok(result) => {
                state.invalidate_models_cache().await;
                (StatusCode::OK, Json(json!(result))).into_response()
            }
            Err(error) => ApiError::bad_request(error).into_response(),
        };
    }

    let (tx, rx) = progress_channel();
    let http = state.http.clone();
    let data_dir = state.data_dir.clone();
    let tracked = match track_resumable_download(
        &state,
        &crate::download_queue::QueuedWork::StreamingAsr(request.clone()),
    )
    .await
    {
        Ok(tracked) => tracked,
        Err(error) => return error.into_response(),
    };
    let db = state.db.clone();
    let active_downloads = state.active_downloads.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let (job_id, cancel) = tracked;
        let result = download::download_streaming_asr_snapshot_with_progress(
            &http,
            &data_dir,
            request,
            Box::new(move |event| {
                push_progress(&progress_tx, event);
            }),
            Some((db.clone(), job_id.clone())),
            Some(cancel.clone()),
        )
        .await;
        finalize_direct_download(
            &db,
            &data_dir,
            &active_downloads,
            &job_id,
            &cancel,
            result.as_ref().err(),
        )
        .await;
        match result {
            Ok(download_result) => {
                cache_state.invalidate_models_cache().await;
                push_progress(
                    &tx,
                    ProgressEvent::done(serde_json::to_value(&download_result).unwrap_or_default()),
                );
            }
            Err(error) => {
                push_progress(&tx, ProgressEvent::error(error.to_string()));
            }
        }
    });
    progress_sse(rx)
}

/// Every stable-diffusion.cpp bundle on offer, with what is already installed.
async fn sdcpp_catalog(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let data_dir = state.data_dir.clone();
    let entries = tokio::task::spawn_blocking(move || {
        sdcpp_catalog::catalog(&data_dir)
            .into_iter()
            .map(|entry| {
                let value = bundle_json(&entry.bundle, entry.origin, &data_dir);
                let requirement = entry
                    .bundle
                    .license_requirement()
                    .map(|req| (req.id.to_owned(), req.version.to_owned()));
                (value, requirement)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!("sdcpp catalog failed: {error}")))?;
    let mut consent_cache: std::collections::HashMap<(String, String), bool> =
        std::collections::HashMap::new();
    let mut data = Vec::with_capacity(entries.len());
    for (mut value, requirement) in entries {
        if let Some(consent) = value.get_mut("consent").and_then(Value::as_object_mut)
            && let Some((id, version)) = requirement
        {
            let accepted = if let Some(&cached) = consent_cache.get(&(id.clone(), version.clone()))
            {
                cached
            } else {
                let accepted = crate::license_store::has_consent(&state.db, &id, &version)
                    .await
                    .unwrap_or(false);
                consent_cache.insert((id, version), accepted);
                accepted
            };
            consent.insert("accepted".into(), Value::Bool(accepted));
        }
        data.push(value);
    }
    Ok(Json(json!({ "data": data })))
}

fn video_conditioning_name(conditioning: sdcpp::VideoConditioning) -> &'static str {
    match conditioning {
        sdcpp::VideoConditioning::None => "text",
        sdcpp::VideoConditioning::InitImage => "init_image",
        sdcpp::VideoConditioning::FirstLastFrame => "first_last_frame",
        sdcpp::VideoConditioning::References => "references",
    }
}

fn bundle_json(
    bundle: &sdcpp_catalog::Bundle,
    origin: sdcpp_catalog::Origin,
    data_dir: &std::path::Path,
) -> Value {
    let consent = bundle.license_requirement().map(|requirement| {
        json!({
            "id": requirement.id,
            "version": requirement.version,
            "url": requirement.url,
            "summary": requirement.summary,
        })
    });
    let conditioning = bundle
        .installed_conditioning(data_dir)
        .map(video_conditioning_name);
    json!({
        "id": bundle.id,
        "label": bundle.label,
        "modality": bundle.modality,
        "key": bundle.key,
        "summary": bundle.summary,
        "license": bundle.license,
        // The full agreement fields travel with the bundle so an inline
        // round-trip (a variant install sends `{ bundle }` back) keeps what
        // validation and the consent gate need. `consent` carries the same
        // values for display; these mirror the daemon-side `Bundle` fields.
        "license_url": bundle.license_url,
        "license_version": bundle.license_version,
        "license_summary": bundle.license_summary,
        "requires_license_acceptance": bundle.requires_license_acceptance,
        "consent": consent,
        "model_id": bundle.model_id(),
        "installed": bundle.installed(data_dir),
        "conditioning": conditioning,
        "gated": bundle.gated(),
        "approx_bytes": bundle.approx_bytes(),
        "supports_init_image": bundle.supports_init_image,
        "featured": bundle.featured,
        "origin": origin,
        "defaults": bundle.defaults,
        "components": bundle.components.iter().map(|component| json!({
            "repo_id": component.repo_id,
            "path": component.path,
            "flag": component.flag,
            "role": component.role,
            "gated": component.gated,
            "approx_bytes": component.approx_bytes,
            "variants": component.variants,
        })).collect::<Vec<_>>(),
    })
}

/// Refuse to install a bundle whose license requires an acceptance the person
/// has not recorded.
///
/// This is enforced here in the daemon rather than only in the interface so a
/// direct API caller or the download queue cannot install a licensed model
/// past its agreement. The error names the license and is distinct enough for
/// the interface to route to the consent dialog.
async fn ensure_license_consent(
    state: &AppState,
    bundle: &sdcpp_catalog::Bundle,
) -> anyhow::Result<()> {
    let Some(requirement) = bundle.license_requirement() else {
        return Ok(());
    };
    let accepted =
        crate::license_store::has_consent(&state.db, &requirement.id, &requirement.version).await?;
    anyhow::ensure!(
        accepted,
        "{} is released under the {} license, which must be accepted before it can be installed. \
         Review the terms and agree to them to continue.",
        bundle.label,
        requirement.id,
    );
    Ok(())
}

#[derive(Debug, Deserialize)]
struct AssembleSdcppRequest {
    repo_id: String,
    path: String,
    #[serde(default)]
    modality: Option<sdcpp::Modality>,
}

/// Inspect a checkpoint on the Hub and propose a bundle for it.
///
/// Only the file's header is fetched, so this stays fast even for a 20 GB
/// model, and the proposal is returned for review rather than installed.
async fn assemble_sdcpp_bundle(
    State(state): State<AppState>,
    Json(request): Json<AssembleSdcppRequest>,
) -> ApiResult<Json<Value>> {
    let probe = sdcpp_arch::probe_hub_file(
        &state.http,
        &state.data_dir,
        &request.repo_id,
        &request.path,
    )
    .await
    .map_err(ApiError::bad_request)?;
    let proposal = sdcpp_arch::assemble(&request.repo_id, &request.path, &probe, request.modality);
    Ok(Json(json!({
        "bundle": bundle_json(&proposal.bundle, sdcpp_catalog::Origin::Custom, &state.data_dir),
        "architecture": proposal.architecture,
        "architecture_label": proposal.architecture_label,
        "variant": proposal.variant,
        "detected_by": proposal.detected_by,
        "self_contained": proposal.self_contained,
        "warnings": proposal.warnings,
    })))
}

/// Save a locally defined bundle, whether assembled or hand-written.
async fn save_sdcpp_bundle(
    State(state): State<AppState>,
    Json(bundle): Json<sdcpp_catalog::Bundle>,
) -> ApiResult<Json<Value>> {
    let saved =
        sdcpp_catalog::save_custom(&state.data_dir, bundle).map_err(ApiError::bad_request)?;
    Ok(Json(bundle_json(
        &saved,
        sdcpp_catalog::Origin::Custom,
        &state.data_dir,
    )))
}

async fn delete_sdcpp_bundle(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    sdcpp_catalog::delete_custom(&state.data_dir, &id).map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Debug, Deserialize)]
struct SdcppConsentRequest {
    /// Installable id of the bundle whose license is being accepted.
    bundle_id: String,
}

/// Record acceptance of a bundle's license agreement.
///
/// Consent is durable and versioned: the daemon stores the version of the
/// terms the person saw, and installs require a matching record, so a license
/// that gets re-termed cannot be silently grandfathered.
async fn accept_sdcpp_license(
    State(state): State<AppState>,
    Json(request): Json<SdcppConsentRequest>,
) -> ApiResult<Json<Value>> {
    let bundle = sdcpp_catalog::find(&state.data_dir, &request.bundle_id).ok_or_else(|| {
        ApiError::bad_request(format!("unknown model bundle `{}`", request.bundle_id))
    })?;
    let requirement = bundle.license_requirement().ok_or_else(|| {
        ApiError::bad_request(format!(
            "{} does not require a license agreement",
            bundle.label
        ))
    })?;
    crate::license_store::record_consent(&state.db, &requirement.id, &requirement.version)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "license_id": requirement.id,
        "version": requirement.version,
        "accepted": true,
        "bundle_id": bundle.id,
    })))
}

#[derive(Debug, Deserialize)]
struct InstallSdcppBundleRequest {
    #[serde(default)]
    id: Option<String>,
    /// A bundle to install directly, without saving it to the catalog first.
    #[serde(default)]
    bundle: Option<sdcpp_catalog::Bundle>,
    /// Component variant label (quant size / decoder) to substitute before
    /// installing, so a recommendation part's variant is honored server-side.
    #[serde(default)]
    variant: Option<String>,
}

async fn install_sdcpp_bundle(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    Json(request): Json<InstallSdcppBundleRequest>,
) -> Response {
    let bundle = match (request.bundle, request.id) {
        (Some(bundle), _) => match sdcpp_catalog::validate(&bundle) {
            Ok(()) => bundle,
            Err(error) => return ApiError::bad_request(error).into_response(),
        },
        (None, Some(id)) => match sdcpp_catalog::find(&state.data_dir, &id) {
            Some(bundle) => bundle,
            None => {
                return ApiError::bad_request(format!("unknown model bundle `{id}`"))
                    .into_response();
            }
        },
        (None, None) => {
            return ApiError::bad_request("id or bundle is required").into_response();
        }
    };
    let bundle = match bundle.with_variant(request.variant.as_deref()) {
        Ok(bundle) => bundle,
        Err(error) => return ApiError::bad_request(error).into_response(),
    };

    if let Err(error) = ensure_license_consent(&state, &bundle).await {
        return ApiError::bad_request(error).into_response();
    }

    if !query.stream {
        let result = download::install_sdcpp_bundle_with_progress(
            &state.http,
            &state.data_dir,
            &bundle,
            Box::new(|_| {}),
            None,
            None,
        )
        .await;
        return match result {
            Ok(result) => {
                state.invalidate_models_cache().await;
                (StatusCode::OK, Json(json!(result))).into_response()
            }
            Err(error) => ApiError::bad_request(error).into_response(),
        };
    }

    let (tx, rx) = progress_channel();
    let http = state.http.clone();
    let data_dir = state.data_dir.clone();
    let tracked = match track_resumable_download(
        &state,
        &crate::download_queue::QueuedWork::SdcppBundle(Box::new(bundle.clone())),
    )
    .await
    {
        Ok(tracked) => tracked,
        Err(error) => return error.into_response(),
    };
    let db = state.db.clone();
    let active_downloads = state.active_downloads.clone();
    let cache_state = state.clone();
    tokio::spawn(async move {
        let progress_tx = tx.clone();
        let (job_id, cancel) = tracked;
        let result = download::install_sdcpp_bundle_with_progress(
            &http,
            &data_dir,
            &bundle,
            Box::new(move |event| {
                push_progress(&progress_tx, event);
            }),
            Some((db.clone(), job_id.clone())),
            Some(cancel.clone()),
        )
        .await;
        finalize_direct_download(
            &db,
            &data_dir,
            &active_downloads,
            &job_id,
            &cancel,
            result.as_ref().err(),
        )
        .await;
        match result {
            Ok(install) => {
                cache_state.invalidate_models_cache().await;
                push_progress(
                    &tx,
                    ProgressEvent::done(serde_json::to_value(&install).unwrap_or_default()),
                );
            }
            Err(error) => {
                push_progress(&tx, ProgressEvent::error(error.to_string()));
            }
        }
    });
    progress_sse(rx)
}

/// Decide whether a turn that asked for memory gets it.
///
/// Memory is the calling user's: their own setting decides, whichever of
/// their devices asks, the tools work on their memories only, and an
/// incognito conversation never has it. A source conversation that is not
/// this user's on this host is dropped from the provenance rather than
/// failing the save.
async fn settle_memory_turn(
    state: &AppState,
    auth: &AuthContext,
    request: &mut ChatCompletionRequest,
) -> ApiResult<()> {
    let Some(turn) = request.brazier_memory.as_mut() else {
        return Ok(());
    };
    turn.user_id = auth.user_id.clone();
    let store = auth.store(state);
    let preference = store
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .map_err(ApiError::internal)?;
    let mut allowed = memory_enabled(preference.as_ref());
    if allowed && let Some(id) = turn.source_conversation_id.take() {
        match store.get_conversation(&id).await {
            Ok(conversation) if conversation.incognito => allowed = false,
            Ok(_) => turn.source_conversation_id = Some(id),
            Err(_) => turn.source_message_id = None,
        }
    }
    if !allowed {
        request.brazier_memory = None;
    }
    Ok(())
}

/// A turn that waited for the GPU starts under the user's memory setting as
/// it is now, not as it was when the turn was queued.
async fn recheck_memory_turn(state: &AppState, user_id: &str, request: &mut ChatCompletionRequest) {
    if request.brazier_memory.is_none() {
        return;
    }
    let enabled = state
        .db
        .user(user_id)
        .preference(MEMORY_PREFERENCE_KEY)
        .await
        .is_ok_and(|preference| memory_enabled(preference.as_ref()));
    if !enabled {
        request.brazier_memory = None;
    }
}

fn openai_usage(usage: &llama::StreamUsage) -> Value {
    let prompt = usage.prompt_tokens.unwrap_or_default();
    let completion = usage.completion_tokens.unwrap_or_default();
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_tokens_details": { "cached_tokens": usage.cached_tokens.unwrap_or_default() }
    })
}

async fn chat_completions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    keyless: Option<Extension<KeylessLoopback>>,
    headers: HeaderMap,
    Json(mut request): Json<ChatCompletionRequest>,
) -> ApiResult<Response> {
    if request.messages.is_empty() {
        return Err(ApiError::bad_request("messages must not be empty"));
    }
    require_request_blobs(&state, &auth, &request.messages).await?;
    if let Some(mode @ ("chat" | "agent")) = headers
        .get("x-brazier-mode")
        .and_then(|value| value.to_str().ok())
    {
        request.brazier_mode = Some(mode.to_owned());
    }
    if keyless.is_some() {
        KeylessLoopback::restrict(&mut request);
    }
    if let Some(raw) = headers
        .get("x-brazier-slot")
        .and_then(|value| value.to_str().ok())
        && let Ok(slot) = raw.parse::<u32>()
    {
        request.llama_slot = Some(slot);
    }
    settle_memory_turn(&state, &auth, &mut request).await?;
    let completion_id = format!("chatcmpl-{}", Uuid::new_v4().simple());

    if !request.stream {
        let _turn = state.gpu_queue.enter(&auth.user_id).await;
        recheck_memory_turn(&state, &auth.user_id, &mut request).await;
        let generation = state
            .runtime
            .generate(&request)
            .await
            .map_err(ApiError::from_anyhow)?;
        for invocation in &generation.tool_invocations {
            for blob in &invocation.media {
                grant_blob(&state, &auth.user_id, &blob.sha256).await;
            }
        }
        let mut message = json!({
            "role": "assistant",
            "content": if generation.text.is_empty() {
                Value::Null
            } else {
                Value::String(generation.text.clone())
            },
            "reasoning_content": generation.reasoning
        });
        let finish_reason = if !generation.client_tool_calls.is_empty() {
            message["tool_calls"] = llama::tool_calls_to_json(&generation.client_tool_calls);
            "tool_calls"
        } else {
            crate::engine::answer_finish_reason(generation.finish_reason.as_deref())
        };
        return Ok(Json(json!({
            "id": completion_id,
            "object": "chat.completion",
            "model": request.model,
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": finish_reason
            }],
            "brazier": {
                "tool_calls": generation.tool_invocations,
                "transcript": generation.transcript,
            },
            "usage": openai_usage(&generation.usage)
        }))
        .into_response());
    }

    let model = request.model.clone();
    let include_usage = request
        .stream_options
        .as_ref()
        .is_some_and(|options| options.include_usage);
    let persisted = match persisted_turn(&headers).filter(|_| keyless.is_none()) {
        Some((conversation_id, parent_id)) => {
            // Another user's conversation is "not found" here, before anything runs.
            if conversation_is_incognito(&state, &auth, &conversation_id).await? {
                return Err(ApiError::bad_request(
                    "incognito conversations are ephemeral and cannot store messages",
                ));
            }
            if let Some(parent_id) = parent_id.as_deref()
                && !auth
                    .store(&state)
                    .list_messages(&conversation_id)
                    .await
                    .map_err(ApiError::internal)?
                    .iter()
                    .any(|message| message.id == parent_id)
            {
                return Err(ApiError::bad_request(
                    "parent message must belong to this conversation",
                ));
            }
            let running = turns::begin(&conversation_id).ok_or_else(|| {
                ApiError::conflict("This conversation already has a reply in progress.")
            })?;
            Some(PersistedTurn {
                state: state.clone(),
                user_id: auth.user_id.clone(),
                running,
                conversation_id,
                parent_id,
                model: model.clone(),
                persist_client_tool_calls: headers
                    .get("x-brazier-persist-client-tool-calls")
                    .is_some_and(|value| value == "1"),
            })
        }
        None => None,
    };
    if persisted.is_some() {
        request.prompt_cache_user = Some(auth.user_id.clone());
    }
    let source = queued_stream(&state, &auth.user_id, request).await?;
    let saved_turn = Arc::new(std::sync::Mutex::new(None::<Value>));
    let mut token_rx = relay_turn(source, persisted, Arc::clone(&saved_turn));
    let events = stream! {
        // Set once a terminal finish_reason has been sent, so the closing chunk
        // does not overwrite `tool_calls` with `stop`. Clients that map the last
        // finish_reason they see (including agent runtimes) would otherwise miss
        // the tool round trip.
        let mut finished = false;
        let mut saw_end = false;
        let mut finish_reason = None;
        let mut usage = llama::StreamUsage::default();
        while let Some(item) = token_rx.recv().await {
            match item {
                Ok(StreamEvent::Load { phase, message }) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": null
                        }],
                        "brazier": { "load": { "phase": phase, "message": message } }
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::PrefillProgress {
                    total,
                    cached,
                    processed,
                    elapsed_ms,
                    context_total,
                }) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": null
                        }],
                        "brazier": { "prefill": {
                            "total": total,
                            "cached": cached,
                            "processed": processed,
                            "elapsed_ms": elapsed_ms,
                            "context_total": context_total
                        }}
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::Content(content)) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": { "content": content },
                            "finish_reason": null
                        }]
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::Reasoning(reasoning)) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": { "reasoning_content": reasoning },
                            "finish_reason": null
                        }]
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::Tool(invocation)) => {
                    // Brazier extension chunk: harmless to standard OpenAI clients.
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": null
                        }],
                        "brazier": { "tool_call": invocation }
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::ToolCallDelta(fragment)) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [llama::tool_call_fragment_to_delta(&fragment)]
                            },
                            "finish_reason": null
                        }]
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::ClientToolCalls(calls)) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": llama::tool_calls_to_json(&calls)
                            },
                            "finish_reason": "tool_calls"
                        }]
                    });
                    finished = true;
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::TranscriptMessage(message)) => {
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": null
                        }],
                        "brazier": { "transcript_message": message }
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::FinishReason(reason)) => finish_reason = Some(reason),
                Ok(StreamEvent::GenerationStats { prompt_tokens, cached_tokens, completion_tokens, decode_duration_ms }) => {
                    usage = llama::StreamUsage {
                        prompt_tokens,
                        cached_tokens,
                        completion_tokens: Some(completion_tokens),
                    };
                    let chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": null
                        }],
                        "brazier": { "generation": {
                            "prompt_tokens": prompt_tokens,
                            "cached_tokens": cached_tokens,
                            "completion_tokens": completion_tokens,
                            "decode_duration_ms": decode_duration_ms
                        }}
                    });
                    yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                }
                Ok(StreamEvent::End) => {
                    saw_end = true;
                    let saved = saved_turn
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take();
                    if let Some(saved) = saved {
                        // The host stored the turn; the client must not store it again.
                        let chunk = json!({
                            "id": completion_id,
                            "object": "chat.completion.chunk",
                            "model": model,
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": null
                            }],
                            "brazier": { "saved_messages": saved }
                        });
                        yield Ok::<Event, Infallible>(Event::default().data(chunk.to_string()));
                    }
                    break;
                }
                Err(error) => {
                    tracing::error!(error = %error, "stream generation failed");
                    let fork_hints = error
                        .downcast_ref::<ModelLoadError>()
                        .map(|load| load.fork_hints.clone())
                        .filter(|hints| !hints.is_empty());
                    let mut chunk = json!({
                        "id": completion_id,
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": "error"
                        }],
                        "error": { "message": error.to_string() }
                    });
                    if let Some(fork_hints) = fork_hints {
                        chunk["brazier"] = json!({ "fork_hints": fork_hints });
                    }
                    finished = true;
                    yield Ok(Event::default().data(chunk.to_string()));
                    break;
                }
            }
        }
        if !finished && saw_end {
            let final_chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": crate::engine::answer_finish_reason(finish_reason.as_deref())
                }]
            });
            yield Ok(Event::default().data(final_chunk.to_string()));
        } else if !finished {
            tracing::error!("chat completion stream closed without a terminal event");
            let chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "error"
                }],
                "error": { "message": "model stream closed before completion" }
            });
            yield Ok(Event::default().data(chunk.to_string()));
        }
        if include_usage && saw_end {
            let chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "model": model,
                "choices": [],
                "usage": openai_usage(&usage)
            });
            yield Ok(Event::default().data(chunk.to_string()));
        }
        yield Ok(Event::default().data("[DONE]"));
    };
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response())
}

/// A chat turn the host stores itself, so the reply is kept when the client
/// that asked for it goes away mid-stream.
struct PersistedTurn {
    state: AppState,
    /// Whose conversation it is, and so whose the reply and its media are.
    user_id: String,
    running: turns::Running,
    conversation_id: String,
    parent_id: Option<String>,
    model: String,
    persist_client_tool_calls: bool,
}

/// How often a waiting stream is told it is still waiting.
const QUEUE_NOTICE_INTERVAL: Duration = Duration::from_secs(5);

/// Shown to a client whose request is behind another user's.
const QUEUED_MESSAGE: &str = "Waiting for another user's request to finish on this host…";

/// Start a streamed turn when it is this user's turn on the GPU.
///
/// With the host free, or busy only with the same user, this is exactly
/// `generate_stream`. Behind another user the stream opens at once and carries
/// `load` events with phase `queued` until the turn comes, so the client can
/// tell waiting from a stall. Media a tool makes during the turn becomes the
/// user's as it is produced.
async fn queued_stream(
    state: &AppState,
    user_id: &str,
    request: ChatCompletionRequest,
) -> ApiResult<mpsc::Receiver<anyhow::Result<StreamEvent>>> {
    queued_model_stream(state, user_id, request, false).await
}

async fn queued_model_stream(
    state: &AppState,
    user_id: &str,
    mut request: ChatCompletionRequest,
    agent_broker_owns_tools: bool,
) -> ApiResult<mpsc::Receiver<anyhow::Result<StreamEvent>>> {
    let (tx, rx) = mpsc::channel(64);
    let (state, user_id) = (state.clone(), user_id.to_owned());
    async fn generate(
        state: &AppState,
        request: &ChatCompletionRequest,
        agent_broker_owns_tools: bool,
    ) -> anyhow::Result<mpsc::Receiver<anyhow::Result<StreamEvent>>> {
        if agent_broker_owns_tools {
            state.runtime.generate_agent_stream(request).await
        } else {
            state.runtime.generate_stream(request).await
        }
    }
    let forward = |mut source: mpsc::Receiver<anyhow::Result<StreamEvent>>,
                   permit: crate::fair_queue::Permit,
                   tx: mpsc::Sender<anyhow::Result<StreamEvent>>,
                   state: AppState,
                   user_id: String| async move {
        // The turn is this user's until its stream ends or nobody is reading.
        let _permit = permit;
        loop {
            // A stopped turn is no longer read: let go of the model's stream
            // now, so a tool still running for it stops too.
            let item = tokio::select! {
                item = source.recv() => item,
                () = tx.closed() => break,
            };
            let Some(item) = item else {
                break;
            };
            if let Ok(StreamEvent::Tool(invocation)) = &item {
                for blob in &invocation.media {
                    grant_blob(&state, &user_id, &blob.sha256).await;
                }
            }
            if tx.send(item).await.is_err() {
                break;
            }
        }
    };
    match state.gpu_queue.try_enter(&user_id) {
        Ok(permit) => {
            let source = generate(&state, &request, agent_broker_owns_tools)
                .await
                .map_err(ApiError::from_anyhow)?;
            tokio::spawn(forward(source, permit, tx, state, user_id));
        }
        Err(ticket) => {
            tokio::spawn(async move {
                let mut turn = std::pin::pin!(ticket.wait());
                let permit = loop {
                    let notice = StreamEvent::Load {
                        phase: "queued".to_owned(),
                        message: QUEUED_MESSAGE.to_owned(),
                    };
                    if tx.send(Ok(notice)).await.is_err() {
                        return;
                    }
                    tokio::select! {
                        permit = &mut turn => break permit,
                        () = tx.closed() => return,
                        () = tokio::time::sleep(QUEUE_NOTICE_INTERVAL) => {}
                    }
                };
                recheck_memory_turn(&state, &user_id, &mut request).await;
                match generate(&state, &request, agent_broker_owns_tools).await {
                    Ok(source) => forward(source, permit, tx, state, user_id).await,
                    Err(error) => {
                        let _ = tx.send(Err(error)).await;
                    }
                }
            });
        }
    }
    Ok(rx)
}

/// What the caller's requests are doing on the GPU: running, or waiting
/// behind another user. Says nothing about who the other user is.
async fn queue_status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Json<Value> {
    Json(json!(state.gpu_queue.status(&auth.user_id)))
}

/// The conversation (and the message the reply follows) a client asked the
/// host to save this turn into.
fn persisted_turn(headers: &HeaderMap) -> Option<(String, Option<String>)> {
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Some((
        text("x-brazier-conversation")?,
        text("x-brazier-parent-message"),
    ))
}

impl turns::Preview {
    fn observe(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::Content(text) => self.text.push_str(text),
            StreamEvent::Reasoning(text) => self.reasoning.push_str(text),
            StreamEvent::TranscriptMessage(message) if message.role == "assistant" => {
                self.text.clear();
                self.reasoning.clear();
                if let Some(calls) = message.tool_calls.as_ref().and_then(Value::as_array) {
                    for call in calls {
                        self.calls.push(json!({
                            "call_id": call["id"],
                            "name": call["function"]["name"],
                            "arguments": call["function"]["arguments"],
                            "output": "", "is_error": false, "pending": true
                        }));
                    }
                }
            }
            StreamEvent::Tool(invocation) => {
                let mut result = json!(invocation);
                // Full results are saved with the transcript.
                result["output"] = json!(invocation.output.chars().take(4000).collect::<String>());
                if let Some(slot) = self
                    .calls
                    .iter_mut()
                    .find(|c| c["pending"] == true && c["call_id"] == invocation.call_id)
                {
                    *slot = result;
                } else {
                    self.calls.push(result);
                }
            }
            _ => {}
        }
    }
}

/// Passes the model's stream on to the client. With `persisted`, the turn no
/// longer depends on that client: it runs to the end, is stored, and stops
/// early only when asked to through the turn registry.
fn relay_turn(
    mut source: mpsc::Receiver<anyhow::Result<StreamEvent>>,
    persisted: Option<PersistedTurn>,
    saved_turn: Arc<std::sync::Mutex<Option<Value>>>,
) -> mpsc::UnboundedReceiver<anyhow::Result<StreamEvent>> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let Some(turn) = persisted else {
            while let Some(item) = source.recv().await {
                if tx.send(item).is_err() {
                    break;
                }
            }
            return;
        };
        let mut transcript = Vec::new();
        let mut answer = String::new();
        let mut reasoning = String::new();
        let mut thinking = brazier_protocol::thinking::ThinkingTimer::default();
        let mut media = Vec::new();
        let mut client_tools = None;
        // Why the turn ended early, and the error the client is still owed.
        let (unfinished, failure) = loop {
            let item = tokio::select! {
                () = turn.running.cancelled() => break ("cancelled", None),
                item = source.recv() => item,
            };
            let Some(item) = item else {
                break ("failed", None);
            };
            match &item {
                Ok(StreamEvent::Reasoning(text)) if !text.is_empty() => thinking.start(),
                Ok(StreamEvent::Content(text)) if !text.is_empty() => thinking.pause(),
                Ok(
                    StreamEvent::TranscriptMessage(_)
                    | StreamEvent::Tool(_)
                    | StreamEvent::ClientToolCalls(_)
                    | StreamEvent::End,
                ) => thinking.pause(),
                _ => {}
            }
            if let Ok(event) = &item {
                turn.running.update(|preview| preview.observe(event));
            }
            let ended = match &item {
                Ok(StreamEvent::Content(text)) => {
                    answer.push_str(text);
                    false
                }
                Ok(StreamEvent::Reasoning(text)) => {
                    reasoning.push_str(text);
                    false
                }
                Ok(StreamEvent::TranscriptMessage(message)) => {
                    // Text and thinking before a tool round are kept with that round.
                    if message.role == "assistant" {
                        answer.clear();
                        reasoning.clear();
                    }
                    transcript.push(message.clone());
                    false
                }
                Ok(StreamEvent::Tool(invocation)) => {
                    for blob in &invocation.media {
                        media.push((invocation.call_id.clone(), blob.clone()));
                    }
                    false
                }
                Ok(StreamEvent::ClientToolCalls(calls)) => {
                    client_tools = Some(llama::tool_calls_to_json(calls));
                    false
                }
                Ok(StreamEvent::End) => true,
                Ok(_) => false,
                Err(_) => break ("failed", Some(item)),
            };
            if ended {
                if client_tools.is_none() || turn.persist_client_tool_calls {
                    match save_turn(
                        &turn,
                        transcript,
                        answer,
                        (reasoning, thinking.millis()),
                        media,
                        client_tools,
                        None,
                    )
                    .await
                    {
                        Ok(saved) => {
                            *saved_turn
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                Some(json!(saved));
                        }
                        Err(error) => {
                            // The client must not take a reply that was not kept for a saved one.
                            let _ = tx.send(Err(error.context("the reply could not be saved")));
                            return;
                        }
                    }
                }
                let _ = tx.send(item);
                return;
            }
            // The client may be gone; the turn carries on without it.
            let _ = tx.send(item);
        };
        // What was written before a stop or a failure is kept, marked as unfinished,
        // so the reply on screen does not vanish. The client reads it once the turn is over.
        if client_tools.is_none() {
            let (transcript, cut) = finished_rounds(transcript);
            if let Some((text, thinking)) = cut {
                answer = text;
                reasoning = thinking;
            }
            let kept: std::collections::HashSet<&str> = transcript
                .iter()
                .filter_map(|message| message.tool_call_id.as_deref())
                .collect();
            media.retain(|(call_id, _)| kept.contains(call_id.as_str()));
            if let Err(error) = save_turn(
                &turn,
                transcript,
                answer,
                (reasoning, thinking.millis()),
                media,
                None,
                Some(unfinished),
            )
            .await
            {
                tracing::warn!(error = %error, "could not save an unfinished reply");
            }
        }
        if let Some(failure) = failure {
            let _ = tx.send(failure);
        }
    });
    rx
}

/// The tool rounds of an interrupted turn that ran to the end: a call still
/// missing a result cannot be sent back to a model. A round cut short keeps
/// the calls that were answered, and with them what they made. The text and
/// reasoning that opened a round with no answer are returned so they are
/// kept as the reply.
fn finished_rounds(
    mut transcript: Vec<OpenAiMessage>,
) -> (Vec<OpenAiMessage>, Option<(String, String)>) {
    let Some(start) = transcript
        .iter()
        .rposition(|message| message.role == "assistant" && message.tool_calls.is_some())
    else {
        return (Vec::new(), None);
    };
    let answered: std::collections::HashSet<&str> = transcript[start + 1..]
        .iter()
        .filter_map(|message| message.tool_call_id.as_deref())
        .collect();
    let answered_calls: Vec<Value> = transcript[start]
        .tool_calls
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|call| {
            call.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| answered.contains(id))
        })
        .cloned()
        .collect();
    if !answered_calls.is_empty() {
        transcript[start].tool_calls = Some(Value::Array(answered_calls));
        return (transcript, None);
    }
    let opening = transcript.swap_remove(start);
    transcript.truncate(start);
    let text = opening.content.as_str().unwrap_or_default().to_owned();
    (
        transcript,
        Some((text, opening.reasoning_content.unwrap_or_default())),
    )
}

/// Stores a finished turn the way the clients do: each tool round, then the
/// answer, then the media the tools made. Returns what was stored.
async fn save_turn(
    turn: &PersistedTurn,
    transcript: Vec<OpenAiMessage>,
    answer: String,
    (reasoning, thinking_ms): (String, Option<u64>),
    media: Vec<(String, brazier_runtime::tools::ToolMedia)>,
    mut client_tool_calls: Option<Value>,
    // "cancelled" or "failed" for a reply that did not run to its end.
    unfinished: Option<&str>,
) -> anyhow::Result<Vec<Value>> {
    // Kept where the desktop app keeps it, so every client shows the same reasoning.
    let reasoning_metadata = |reasoning: Option<&str>| {
        reasoning
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| json!({ "reasoning_content": text }))
    };
    let mut saved = Vec::new();
    let mut parent = turn.parent_id.clone();
    let mut drafts = Vec::new();
    if let Some(Value::Array(calls)) = client_tool_calls.as_mut() {
        let already_recorded = transcript
            .iter()
            .rev()
            .find_map(|message| message.tool_calls.as_ref().and_then(Value::as_array));
        if let Some(already_recorded) = already_recorded {
            calls.retain(|call| !already_recorded.iter().any(|old| old["id"] == call["id"]));
        }
        if calls.is_empty() {
            client_tool_calls = None;
        }
    }
    for message in transcript {
        let role = match message.role.as_str() {
            "assistant" => brazier_protocol::types::Role::Assistant,
            "tool" => brazier_protocol::types::Role::Tool,
            "user" => brazier_protocol::types::Role::User,
            "system" => brazier_protocol::types::Role::System,
            _ => continue,
        };
        let assistant = matches!(role, brazier_protocol::types::Role::Assistant);
        let thinking = message
            .reasoning_content
            .as_deref()
            .map(str::trim)
            .filter(|text| assistant && !text.is_empty())
            .map(|text| json!({ "reasoning_content": text }));
        drafts.push(CreateMessage {
            parent_id: None,
            role,
            content: if message.content.is_null() {
                json!("")
            } else {
                message.content
            },
            model: assistant.then(|| turn.model.clone()),
            tool_calls: message.tool_calls,
            tool_call_id: message.tool_call_id,
            source: None,
            correlation_id: None,
            status: None,
            metadata: thinking,
        });
    }
    // A reply cut off while the model was still reasoning is kept for that reasoning,
    // and one cut off after its tools ran, before any text, is still marked as cut off.
    if !answer.trim().is_empty()
        || !reasoning.trim().is_empty()
        || client_tool_calls.is_some()
        || (unfinished.is_some() && !drafts.is_empty())
    {
        drafts.push(CreateMessage {
            parent_id: None,
            role: brazier_protocol::types::Role::Assistant,
            content: json!(answer),
            model: Some(turn.model.clone()),
            tool_calls: client_tool_calls,
            tool_call_id: None,
            source: None,
            correlation_id: None,
            status: unfinished.map(str::to_owned),
            metadata: reasoning_metadata(Some(&reasoning)),
        });
    }
    // Only one duration per turn, even when several tool rounds contain reasoning.
    if let Some(ms) = thinking_ms
        && let Some(metadata) = drafts
            .iter_mut()
            .filter_map(|d| d.metadata.as_mut())
            .find(|m| m["reasoning_content"].is_string())
    {
        metadata["reasoning_ms"] = json!(ms);
    }
    let mut seen = std::collections::HashSet::new();
    let blobs: Vec<Value> = media
        .into_iter()
        .filter(|(_, blob)| seen.insert((blob.sha256.clone(), blob.mime_type.clone())))
        .enumerate()
        .map(|(index, (call_id, blob))| {
            let name = blob.name.clone().unwrap_or_else(|| {
                if blob.mime_type == "application/pdf" {
                    format!("document-{}.pdf", index + 1)
                } else if blob.mime_type.starts_with("video/") {
                    format!("generated-video-{}.mp4", index + 1)
                } else {
                    format!("generated-image-{}.png", index + 1)
                }
            });
            json!({
                "type": "brazier_blob",
                "brazier_blob": {
                    "sha256": blob.sha256,
                    "mime_type": blob.mime_type,
                    "call_id": call_id,
                    "name": name,
                },
            })
        })
        .collect();
    if !blobs.is_empty() {
        drafts.push(CreateMessage {
            parent_id: None,
            role: brazier_protocol::types::Role::Assistant,
            content: Value::Array(blobs),
            model: Some(turn.model.clone()),
            tool_calls: None,
            tool_call_id: None,
            source: Some("assistant_chat".to_owned()),
            correlation_id: None,
            status: None,
            metadata: Some(json!({ "generated_media_display": true })),
        });
    }
    for mut draft in drafts {
        draft.parent_id = parent.clone();
        let _referencing = BLOB_REFERENCES.read().await;
        if let Err(error) = register_message_blobs(&turn.state, &turn.user_id, &draft.content).await
        {
            tracing::warn!(error = %error, "could not index the media of a saved turn");
        }
        let message = turn
            .state
            .db
            .user(&turn.user_id)
            .create_message(&turn.conversation_id, draft)
            .await?;
        parent = Some(message.id.clone());
        saved.push(json!(message));
    }
    Ok(saved)
}

/// The longest a client may hold a request open waiting for a job.
const MAX_WAIT_SECS: u64 = 3600;

#[derive(Debug, Deserialize)]
struct TurnQuery {
    #[serde(default)]
    preview: bool,
    /// Seconds to hold the request while the turn is running.
    #[serde(default)]
    wait: Option<u64>,
}

/// Whether the host is still working on a reply it will save to this
/// conversation. With `wait`, answers when the turn ends or the time is up.
async fn conversation_turn(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Query(query): Query<TurnQuery>,
) -> Json<Value> {
    // Someone else's conversation looks like one with nothing running.
    if owned_conversation(&state, &auth, &id).await.is_err() {
        return Json(json!({ "active": false }));
    }
    if query.preview {
        let preview = turns::preview(&id);
        return Json(json!({ "active": preview.is_some(), "preview": preview }));
    }
    let active = match query.wait {
        Some(seconds) => turns::wait(&id, Duration::from_secs(seconds.min(MAX_WAIT_SECS))).await,
        None => turns::active(&id),
    };
    Json(json!({ "active": active }))
}

async fn cancel_conversation_turn(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> Json<Value> {
    if owned_conversation(&state, &auth, &id).await.is_err() {
        return Json(json!({ "cancelled": false }));
    }
    Json(json!({ "cancelled": turns::cancel(&id) }))
}

fn responses_input_to_messages(input: &Value) -> Vec<OpenAiMessage> {
    match input {
        Value::String(text) => vec![OpenAiMessage {
            role: "user".to_owned(),
            content: Value::String(text.clone()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }],
        Value::Array(items) => items
            .iter()
            .map(|item| OpenAiMessage {
                role: item
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user")
                    .to_owned(),
                content: item.get("content").cloned().unwrap_or_else(|| item.clone()),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            })
            .collect(),
        other => vec![OpenAiMessage {
            role: "user".to_owned(),
            content: Value::String(text_from_content(other)),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }],
    }
}

fn responses_failed_event(response_id: &str, error: &str) -> Value {
    json!({
        "type": "response.failed",
        "response": {
            "id": response_id,
            "status": "failed",
            "error": {
                "code": "server_error",
                "message": error
            }
        }
    })
}

async fn responses(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    keyless: Option<Extension<KeylessLoopback>>,
    Json(request): Json<ResponsesRequest>,
) -> ApiResult<Response> {
    let mut chat_request = ChatCompletionRequest {
        model: request.model.clone(),
        messages: responses_input_to_messages(&request.input),
        stream: request.stream,
        tools: request.tools,
        temperature: request.temperature,
        top_p: request.top_p,
        max_tokens: request.max_output_tokens,
        seed: request.seed,
        enable_reasoning: request.enable_reasoning,
        reasoning_budget_tokens: request.reasoning_budget_tokens,
        reasoning_effort: request.reasoning_effort,
        tool_choice: request.tool_choice,
        builtin_tools: request.builtin_tools,
        builtin_tool_names: None,
        llama_slot: None,
        brazier_mode: None,
        brazier_memory: None,
        skip_profile_system_prompt: false,
        stream_options: None,
        prompt_cache_user: None,
    };
    if keyless.is_some() {
        KeylessLoopback::restrict(&mut chat_request);
    }
    if chat_request.messages.is_empty() {
        return Err(ApiError::bad_request("input must not be empty"));
    }
    require_request_blobs(&state, &auth, &chat_request.messages).await?;
    let response_id = format!("resp_{}", Uuid::new_v4().simple());
    if !request.stream {
        let _turn = state.gpu_queue.enter(&auth.user_id).await;
        let generation = state
            .runtime
            .generate(&chat_request)
            .await
            .map_err(ApiError::from_anyhow)?;
        for invocation in &generation.tool_invocations {
            for blob in &invocation.media {
                grant_blob(&state, &auth.user_id, &blob.sha256).await;
            }
        }
        return Ok(Json(json!({
            "id": response_id,
            "object": "response",
            "status": "completed",
            "model": request.model,
            "reasoning": generation.reasoning,
            "output": [{
                "id": format!("msg_{}", Uuid::new_v4().simple()),
                "type": "message",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": generation.text,
                    "annotations": []
                }]
            }],
            "output_text": generation.text
        }))
        .into_response());
    }

    let mut token_rx = queued_stream(&state, &auth.user_id, chat_request).await?;
    let events = stream! {
        let mut failure = Some("model stream closed before completion".to_owned());
        yield Ok::<Event, Infallible>(Event::default()
            .event("response.created")
            .data(json!({"type": "response.created", "response": {"id": response_id, "status": "in_progress"}}).to_string()));
        while let Some(item) = token_rx.recv().await {
            match item {
                Ok(StreamEvent::Load { .. } | StreamEvent::PrefillProgress { .. }) => {}
                Ok(StreamEvent::Content(content)) => {
                    yield Ok(Event::default()
                        .event("response.output_text.delta")
                        .data(json!({"type": "response.output_text.delta", "delta": content}).to_string()));
                }
                Ok(StreamEvent::Reasoning(content)) => {
                    yield Ok(Event::default()
                        .event("response.reasoning.delta")
                        .data(json!({
                            "type": "response.reasoning.delta",
                            "delta": content,
                            "reasoning_content": content
                        }).to_string()));
                }
                Ok(StreamEvent::Tool(invocation)) => {
                    yield Ok(Event::default()
                        .event("response.brazier.tool_call")
                        .data(json!({"type": "response.brazier.tool_call", "tool_call": invocation}).to_string()));
                }
                Ok(StreamEvent::ToolCallDelta(_)) => {}
                Ok(StreamEvent::ClientToolCalls(calls)) => {
                    yield Ok(Event::default()
                        .event("response.brazier.client_tool_calls")
                        .data(json!({
                            "type": "response.brazier.client_tool_calls",
                            "tool_calls": llama::tool_calls_to_json(&calls)
                        }).to_string()));
                }
                Ok(StreamEvent::TranscriptMessage(message)) => {
                    yield Ok(Event::default()
                        .event("response.brazier.transcript_message")
                        .data(json!({
                            "type": "response.brazier.transcript_message",
                            "message": message
                        }).to_string()));
                }
                Ok(StreamEvent::GenerationStats { .. } | StreamEvent::FinishReason(_)) => {}
                Ok(StreamEvent::End) => {
                    failure = None;
                    break;
                }
                Err(error) => {
                    tracing::error!(error = %error, "responses stream failed");
                    failure = Some(error.to_string());
                    break;
                }
            }
        }
        if let Some(error) = failure {
            yield Ok(Event::default()
                .event("response.failed")
                .data(responses_failed_event(&response_id, &error).to_string()));
        } else {
            yield Ok(Event::default()
                .event("response.completed")
                .data(json!({"type": "response.completed", "response": {"id": response_id, "status": "completed"}}).to_string()));
        }
    };
    Ok(Sse::new(events).into_response())
}

// ---------------------------------------------------------------------------
// Agent mode
//
// The agent runtime is a separate process with no host privileges. It reaches
// the machine only through these endpoints, which apply the policy broker,
// the sandbox, and the execution broker in that order.
// ---------------------------------------------------------------------------

/// Sandbox backend, permission modes, and runtime descriptors for Agent mode.
async fn agent_capabilities(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let sandbox = state.agent_broker.capabilities();
    let default_runtime_id = load_default_agent_runtime_id(&state).await?;
    Ok(Json(json!({
        "schema_version": 1,
        "sandbox": sandbox,
        "permission_modes": ["ask", "approve-for-me", "sandbox-only", "skip-permissions"],
        // The daemon advertises stock adapters and whether they can run here.
        // Package versions are reported by the agent worker when it loads them.
        "runtimes": agent_runtime_catalog(),
        "default_runtime_id": default_runtime_id,
        "delegation_controls": true,
        "tool_output_limit_chars": 24_000,
        // Here as well as in the runtime settings, which a paired client may not read.
        "max_tool_rounds": state.runtime.settings().await.max_tool_rounds,
    })))
}

fn agent_tool_definitions(data_dir: &std::path::Path) -> Value {
    let mut definitions = crate::agent_tools::definitions()["data"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let installed = wikipedia::describe_for_model(data_dir);
    let knowledge_sources = knowledge::describe_for_model(data_dir);
    for entry in &mut definitions {
        let note = match entry["name"].as_str() {
            Some("wikipedia") => &installed,
            Some("knowledge_sources") => &knowledge_sources,
            _ => continue,
        };
        if let Some(text) = entry["description"].as_str() {
            entry["description"] = json!(format!("{text} {note}"));
        }
    }
    for server in mcp::enabled_servers(data_dir) {
        for tool in server.tools {
            let tool_name = tool.name;
            let name = mcp::openai_tool_name(&server.id, &tool_name);
            let description = tool.description.unwrap_or_else(|| {
                format!(
                    "Call {tool_name} on the configured {} MCP server.",
                    server.name
                )
            });
            let schema = if tool.input_schema.is_null() {
                json!({ "type": "object", "properties": {} })
            } else {
                tool.input_schema
            };
            definitions.push(json!({
                "name": name,
                "label": format!("{} · {}", server.name, tool_name),
                "server_name": server.name,
                "description": description,
                "input_schema": schema,
                // MCP servers are configured host processes. Agent mode never
                // presents them as sandboxed calls.
                "risk": "execute",
                "executes": true,
                "needs_workspace": false,
                "default_environment": "host",
                "source": "mcp",
            }));
        }
    }
    json!({ "data": definitions })
}

fn agent_tool_names(data_dir: &std::path::Path) -> Vec<String> {
    agent_tool_definitions(data_dir)["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
        .collect()
}

fn validate_agent_enabled_tools(data_dir: &std::path::Path, enabled: &[String]) -> ApiResult<()> {
    let available: std::collections::HashSet<String> =
        agent_tool_names(data_dir).into_iter().collect();
    let unknown: Vec<&str> = enabled
        .iter()
        .map(String::as_str)
        .filter(|name| !available.contains(*name))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "unknown agent tools: {}",
            unknown.join(", ")
        )))
    }
}

/// Whether Light mode offers a tool: the standard core (pi tools, permission
/// requests and delegation), and the MCP tools the operator enabled.
fn is_light_mode_tool(name: &str) -> bool {
    crate::agent_tools::LIGHT_TOOLS.contains(&name)
        || crate::agent_tools::OPT_IN_TOOLS.contains(&name)
        || crate::agent_policy::is_mcp_tool_name(name)
}

/// The tool names a session gets by default for a given mode. `light` is the
/// standard core (pi's tools, `request_permission`, `ask_user` and `spawn_subagent`),
/// with `computer_use` off by default. `heavy` is a superset: the same core, every
/// other Brazier tool, and the enabled power tools — including `computer_use` (with
/// browser + simulators) on by default whenever the host sandbox is trusted.
fn default_enabled_tools(
    runtime_id: &str,
    enabled_power_tools: &[String],
    sandbox_trusted: bool,
    data_dir: &std::path::Path,
) -> Vec<String> {
    let available: Vec<String> = agent_tool_names(data_dir);
    if runtime_id != crate::agent_types::AGENT_RUNTIME_HEAVY {
        return available
            .into_iter()
            .filter(|name| {
                !crate::agent_tools::OPT_IN_TOOLS.contains(&name.as_str())
                    && is_light_mode_tool(name)
            })
            .collect();
    }
    let power: std::collections::HashSet<String> =
        crate::agent_tools::power_tool_names().into_iter().collect();
    let mut tools: Vec<String> = available
        .iter()
        .filter(|name| {
            !power.contains(*name) && !crate::agent_tools::OPT_IN_TOOLS.contains(&name.as_str())
        })
        .cloned()
        .collect();
    for name in enabled_power_tools {
        if name == crate::agent_computer::TOOL_NAME && !sandbox_trusted {
            continue;
        }
        if power.contains(name)
            && available.iter().any(|candidate| candidate == name)
            && !tools.contains(name)
        {
            tools.push(name.clone());
        }
    }
    tools
}

/// `light` mode exposes only the standard core, even through an explicit
/// per-session tool list. `heavy` accepts any known tool. A tool the
/// session already has (`grandfathered`) stays allowed, so a session created
/// before Light mode was narrowed can still be edited.
fn validate_agent_tools_for_runtime(
    runtime_id: &str,
    enabled: &[String],
    grandfathered: &[String],
    data_dir: &std::path::Path,
) -> ApiResult<()> {
    validate_agent_enabled_tools(data_dir, enabled)?;
    if runtime_id == crate::agent_types::AGENT_RUNTIME_HEAVY {
        return Ok(());
    }
    let beyond_light: Vec<&str> = enabled
        .iter()
        .map(String::as_str)
        .filter(|name| !is_light_mode_tool(name) && !grandfathered.iter().any(|kept| kept == name))
        .collect();
    if beyond_light.is_empty() {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "`light` mode offers only the core tools ({}); it does not expose {}. Switch to \
             Heavy mode to use them.",
            crate::agent_tools::LIGHT_TOOLS.join(", "),
            beyond_light.join(", ")
        )))
    }
}

async fn agent_tool_catalog(State(state): State<AppState>) -> Json<Value> {
    Json(agent_tool_definitions(&state.data_dir))
}

/// An agent session belongs to a user; that user's devices share it.
fn require_agent_session_owner(
    auth: &AuthContext,
    session: &crate::agent_types::AgentSessionRecord,
) -> ApiResult<()> {
    if session.user_id == auth.user_id {
        Ok(())
    } else {
        // Use the same response as an unknown id so session identifiers cannot
        // be used as an ownership oracle.
        Err(ApiError::not_found("agent session does not exist"))
    }
}

async fn authorized_agent_session(
    state: &AppState,
    auth: &AuthContext,
    id: &str,
) -> ApiResult<crate::agent_types::AgentSessionRecord> {
    let session = state
        .db
        .agent_session(id)
        .await
        .map_err(|error| ApiError::not_found(error.to_string()))?;
    require_agent_session_owner(auth, &session)?;
    Ok(present_agent_session(session))
}

#[derive(Deserialize)]
struct AgentHistoryQuery {
    #[serde(default)]
    summary: bool,
}

async fn list_agent_sessions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AgentHistoryQuery>,
) -> ApiResult<Json<Value>> {
    let sessions = state
        .db
        .agent_history_of(&auth.user_id, query.summary)
        .await
        .map_err(ApiError::internal)?;
    let sessions: Vec<_> = sessions.into_iter().map(present_agent_session).collect();
    Ok(Json(json!({ "data": sessions })))
}

async fn create_agent_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(mut request): Json<crate::agent_types::CreateAgentSession>,
) -> ApiResult<Json<crate::agent_types::AgentSessionRecord>> {
    let confine = request.confine_to_worktree;
    request.confine_to_worktree = false;
    if let Some(workspace) = request.workspace_path.as_deref() {
        request.workspace_path = Some(
            authorize_agent_workspace(&state, &auth, workspace)
                .await?
                .display()
                .to_string(),
        );
    }
    // Clients and stored drafts may still send the names from before the
    // pi-shaped core.
    if let Some(enabled) = request.enabled_tools.as_mut() {
        *enabled = crate::agent_policy::canonical_tool_selection(enabled);
    }
    if let Some(enabled) = request.enabled_tools.as_deref() {
        validate_agent_enabled_tools(&state.data_dir, enabled)?;
    }
    let default_runtime_id = load_default_agent_runtime_id(&state).await?;
    let named_runtime = request.runtime_id.is_some();
    let runtime_id = resolve_agent_runtime_id(request.runtime_id.take(), &default_runtime_id);
    validate_agent_runtime_id(&runtime_id)?;
    // A client that names no mode cannot know which tools the default mode
    // offers: an older mobile app, or a subagent inheriting its parent's
    // selection. Its list is narrowed to the mode rather than refused. Naming
    // `light` and asking for more is still an error.
    if !named_runtime
        && runtime_id != crate::agent_types::AGENT_RUNTIME_HEAVY
        && let Some(enabled) = request.enabled_tools.as_mut()
    {
        enabled.retain(|name| is_light_mode_tool(name));
    }
    let elevated = matches!(
        request.permission_mode,
        Some(crate::agent_types::AgentPermissionMode::SkipPermissions)
    ) || request
        .permission_settings
        .is_some_and(|settings| settings.auto_approve_host_actions);
    require_elevated_permission_step_up(
        &state,
        &auth,
        &headers,
        elevated,
        request.confirm_elevated_permissions,
        client_is_loopback(&client),
    )?;
    // The mode decides the default tool set: `light` gets the base tools,
    // `heavy` adds the power tools the operator enabled in Manage → Agent
    // (including `computer_use` when the host sandbox is trusted).
    // An explicit per-session list still wins, but must respect the mode.
    let enabled_power_tools = load_enabled_power_tools(&state).await?;
    let sandbox_trusted = sandbox_is_trusted(&state)
        && request.permission_mode != Some(crate::agent_types::AgentPermissionMode::SandboxOnly);
    let requested_computer_targets = request.computer_use_targets.take();
    match request.enabled_tools.as_deref() {
        Some(enabled) => {
            validate_agent_tools_for_runtime(&runtime_id, enabled, &[], &state.data_dir)?
        }
        None => {
            request.enabled_tools = Some(default_enabled_tools(
                &runtime_id,
                &enabled_power_tools,
                sandbox_trusted,
                &state.data_dir,
            ));
        }
    }
    let default_computer_targets = load_computer_use_targets_preference(&state).await?;
    let computer_targets = match requested_computer_targets {
        Some(raw) => {
            let cleaned = crate::agent_computer::sanitize_targets(&raw);
            if cleaned.is_empty() {
                default_computer_targets
            } else {
                cleaned
            }
        }
        None => default_computer_targets,
    };
    request.runtime_id = Some(runtime_id);
    let mut session = state
        .db
        .create_agent_session_owned(request, auth.decision_actor_id(), &auth.user_id)
        .await
        .map_err(ApiError::internal)?;
    let metadata = crate::agent_computer::metadata_with_targets(
        session.runtime_metadata.clone(),
        &computer_targets,
    );
    session = state
        .db
        .update_agent_session(
            &session.id,
            crate::agent_types::UpdateAgentSession {
                runtime_metadata: Some(metadata),
                ..Default::default()
            },
        )
        .await
        .map_err(ApiError::internal)?;
    if confine {
        match set_worktree_confinement(&state, session.clone(), true, false).await {
            Ok(confined) => session = confined,
            Err(error) => {
                if let Err(cleanup) = state.db.delete_agent_session(&session.id).await {
                    tracing::error!(
                        session_id = %session.id,
                        error = %cleanup,
                        "failed to roll back agent session after worktree setup failed"
                    );
                }
                return Err(error);
            }
        }
    }
    Ok(Json(session))
}

#[derive(Debug, Default, Deserialize)]
struct ForkAgentSession {
    /// The last message to keep. The whole transcript when absent.
    #[serde(default)]
    message_id: Option<String>,
}

/// Branches a session so another direction can be tried without losing this
/// one. A session in its own worktree gets a new worktree from the same
/// repository.
async fn fork_agent_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<ForkAgentSession>,
) -> ApiResult<Json<crate::agent_types::AgentSessionRecord>> {
    let source = authorized_agent_session(&state, &auth, &id).await?;
    if is_subagent_session(source.runtime_metadata.as_ref()) {
        return Err(ApiError::bad_request(
            "fork the task that started this subagent instead",
        ));
    }
    let worktree = crate::agent_worktree::worktree_from_metadata(source.runtime_metadata.as_ref());
    let workspace = worktree
        .as_ref()
        .map(|info| info.source_path.as_str())
        .or(source.workspace_path.as_deref());
    let fork = state
        .db
        .fork_agent_session(
            &source.id,
            auth.decision_actor_id(),
            workspace,
            request.message_id.as_deref(),
        )
        .await
        .map_err(ApiError::bad_request)?;
    if worktree.is_none() {
        return Ok(Json(present_agent_session(fork)));
    }
    let result = async {
        let confined = set_worktree_confinement(&state, fork.clone(), true, false).await?;
        let note = "This task was forked from another one. It has a new worktree made from the \
                    repository's current commit, so file changes described above may be missing. \
                    Check the files before relying on them.";
        state
            .db
            .append_agent_messages(
                &confined.id,
                &[crate::agent_types::AppendAgentMessage {
                    role: "system".into(),
                    payload: json!({"role":"system","text":note}),
                }],
                false,
            )
            .await
            .map_err(ApiError::internal)?;
        Ok(confined)
    }
    .await;
    match result {
        Ok(confined) => Ok(Json(present_agent_session(confined))),
        Err(error) => {
            if let Err(cleanup) = state.db.delete_agent_session(&fork.id).await {
                tracing::error!(session_id = %fork.id, error = %cleanup, "failed to remove an unusable fork");
            }
            Err(error)
        }
    }
}

async fn get_agent_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_agent_session(&state, &auth, &id).await?;
    // Keep the child's own delegations separate from its siblings. A
    // session reference alone does not grant access to the parent.
    let team = if let Some(parent) = session
        .runtime_metadata
        .as_ref()
        .and_then(|metadata| metadata["parent_session_id"].as_str())
        && authorized_agent_session(&state, &auth, parent)
            .await
            .is_ok()
    {
        Some(
            state
                .db
                .session_delegations(parent)
                .await
                .map_err(ApiError::internal)?,
        )
    } else {
        None
    };
    let delegations = state
        .db
        .session_delegations(&id)
        .await
        .map_err(ApiError::internal)?;
    let (messages, replay) = state
        .db
        .agent_transcript(&id)
        .await
        .map_err(ApiError::internal)?;
    let executions = state
        .db
        .list_tool_executions(&id)
        .await
        .map_err(ApiError::internal)?;
    let pending = state
        .db
        .pending_approvals(&id)
        .await
        .map_err(ApiError::internal)?;
    let grants = state
        .db
        .session_grants(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "session": session,
        "delegations":delegations,
        "team":team,
        "replay":replay,
        "messages": messages,
        "tool_executions": executions,
        "pending_approvals": pending,
        "pending_question": state.agent_runs.pending_question(&id).await,
        "grants": grants,
        "sandbox": state.agent_broker.capabilities(),
    })))
}

async fn patch_agent_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    client: ClientAddr,
    headers: HeaderMap,
    Json(mut update): Json<crate::agent_types::UpdateAgentSession>,
) -> ApiResult<Json<crate::agent_types::AgentSessionRecord>> {
    let authorized = authorized_agent_session(&state, &auth, &id).await?;
    if is_subagent_session(authorized.runtime_metadata.as_ref())
        && (update.workspace_path.is_some()
            || update.permission_settings.is_some()
            || update.permission_mode.is_some()
            || update.model.is_some()
            || update.enabled_tools.is_some()
            || update.runtime_metadata.is_some()
            || update.confine_to_worktree.is_some())
    {
        return Err(ApiError::conflict(
            "The parent run manages this delegated session.",
        ));
    }
    let confine = update.confine_to_worktree.take();
    let discard_unapplied = update.discard_unapplied.take().unwrap_or(false);
    let confirm_elevated = update.confirm_elevated_permissions.take().unwrap_or(false);
    let computer_use_targets = update.computer_use_targets.take();
    let has_other_updates = update.title.is_some()
        || update.workspace_path.is_some()
        || update.model.is_some()
        || update.permission_mode.is_some()
        || update.permission_settings.is_some()
        || update.enabled_tools.is_some()
        || update.last_run_status.is_some()
        || update.compaction.is_some()
        || update.runtime_metadata.is_some()
        || computer_use_targets.is_some();
    if confine.is_some() && has_other_updates {
        return Err(ApiError::bad_request(
            "worktree confinement must be changed in a separate request",
        ));
    }
    if discard_unapplied && confine != Some(false) {
        return Err(ApiError::bad_request(
            "discard_unapplied is only valid when turning worktree confinement off",
        ));
    }
    // A folder picker on another device can be stale. Only the confinement
    // operation below may detach a managed checkout after checking its changes.
    if let Some(tree) = authorized
        .runtime_metadata
        .as_ref()
        .and_then(|metadata| metadata.get("worktree"))
        .filter(|tree| tree.is_object())
    {
        let moving = update
            .workspace_path
            .as_ref()
            .is_some_and(|path| path.is_none() || path != &authorized.workspace_path);
        let replacing = update
            .runtime_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.get("worktree") != Some(tree));
        if moving || replacing {
            return Err(ApiError::conflict(
                "This task uses a Git worktree. Turn off isolation on the host before changing folders.",
            ));
        }
        // Repeating the path should neither authorize another workspace nor reset grants.
        update.workspace_path = None;
    }
    if let Some(Some(workspace)) = update.workspace_path.as_ref() {
        let resolved = authorize_agent_workspace(&state, &auth, workspace)
            .await?
            .display()
            .to_string();
        update.workspace_path = Some(Some(resolved));
    }
    if let Some(enabled) = update.enabled_tools.as_mut() {
        *enabled = crate::agent_policy::canonical_tool_selection(enabled);
    }
    if let Some(enabled) = update.enabled_tools.as_deref() {
        validate_agent_enabled_tools(&state.data_dir, enabled)?;
    }
    if let Some(enabled) = confine {
        return Ok(Json(
            set_worktree_confinement(&state, authorized, enabled, discard_unapplied).await?,
        ));
    }
    let existing = authorized;
    if let Some(targets) = computer_use_targets {
        let base = update
            .runtime_metadata
            .take()
            .or_else(|| existing.runtime_metadata.clone());
        update.runtime_metadata =
            Some(crate::agent_computer::metadata_with_targets(base, &targets));
    }
    if let Some(enabled) = update.enabled_tools.as_deref() {
        validate_agent_tools_for_runtime(
            &existing.runtime_id,
            enabled,
            existing.enabled_tools.as_deref().unwrap_or_default(),
            &state.data_dir,
        )?;
    }
    let elevating_mode = matches!(
        update.permission_mode,
        Some(crate::agent_types::AgentPermissionMode::SkipPermissions)
    ) && !matches!(
        existing.permission_mode,
        crate::agent_types::AgentPermissionMode::SkipPermissions
    );
    let elevating_host = update.permission_settings.is_some_and(|settings| {
        settings.auto_approve_host_actions
            && !existing.permission_settings.auto_approve_host_actions
    });
    require_elevated_permission_step_up(
        &state,
        &auth,
        &headers,
        elevating_mode || elevating_host,
        confirm_elevated,
        client_is_loopback(&client),
    )?;
    let session = state
        .db
        .update_agent_session(&id, update)
        .await
        .map_err(ApiError::internal)?;
    state.agent_broker.notify_approvals();
    Ok(Json(session))
}

#[derive(Debug, Deserialize)]
struct DeleteAgentSessionQuery {
    #[serde(default)]
    discard_unapplied: bool,
}

fn is_subagent_session(metadata: Option<&Value>) -> bool {
    metadata
        .and_then(|value| value.get("kind"))
        .and_then(Value::as_str)
        == Some("subagent")
}

async fn delete_agent_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Query(query): Query<DeleteAgentSessionQuery>,
) -> ApiResult<Json<Value>> {
    let session = authorized_agent_session(&state, &auth, &id).await?;
    // Subagents share their parent's worktree metadata for workspace visibility;
    // the parent owns the worktree lifecycle, never the child.
    let owned_worktree = if is_subagent_session(session.runtime_metadata.as_ref()) {
        None
    } else {
        crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref())
    };
    let _workspace_guard = if let Some(info) = owned_worktree.as_ref() {
        Some(
            state
                .agent_runs
                .workspace_lock(&info.source_path)
                .lock_owned()
                .await,
        )
    } else {
        None
    };
    if state.agent_runs.active.lock().await.contains_key(&id) {
        return Err(ApiError::conflict(
            "Cancel the active run before deleting its session.",
        ));
    }
    // Refuse discardable worktrees before tearing down the agent, so a missing
    // discard flag cannot kill the run and then leave the session behind.
    if let Some(info) = owned_worktree.as_ref() {
        let status = crate::agent_worktree::inspect_worktree(info)
            .await
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        if status.has_discardable_changes && !query.discard_unapplied {
            return Err(ApiError::bad_request(format!(
                "worktree {} has unapplied changes; apply, commit, or discard them before cleanup",
                info.path
            )));
        }
    }
    state.agent_broker.terminate_session_processes(&id).await;
    crate::agent_computer::close(&state.computer_broker, &id).await;
    if let Some(info) = owned_worktree.as_ref() {
        crate::agent_worktree::remove_worktree(info, query.discard_unapplied)
            .await
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
    }
    state
        .db
        .delete_agent_session(&id)
        .await
        .map_err(ApiError::internal)?;
    state.agent_broker.notify_approvals();
    Ok(Json(json!({ "deleted": true })))
}

/// Inspect a session's managed worktree before delete/unconfine confirmation.
async fn agent_worktree_status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_agent_session(&state, &auth, &id).await?;
    let Some(info) =
        crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref())
    else {
        return Ok(Json(json!({ "worktree": null })));
    };
    let status = crate::agent_worktree::inspect_worktree(&info)
        .await
        .map_err(ApiError::bad_request)?;
    let running = session.last_run_status.as_str().eq("running")
        || session.last_run_status == "awaiting-approval";
    Ok(Json(json!({
        "worktree": status,
        "live": {
            "session_id": session.id,
            "running": running,
            "last_run_status": session.last_run_status,
            "updated_at": session.updated_at,
            "workspace_path": session.workspace_path,
            "source_path": info.source_path,
            "worktree_path": info.path,
            "branch": info.branch,
        }
    })))
}

/// Copy the task's worktree delta into the source checkout for local testing.
async fn apply_agent_worktree(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_agent_session(&state, &auth, &id).await?;
    if matches!(
        session.last_run_status.as_str(),
        "running" | "awaiting-approval"
    ) {
        return Err(ApiError::bad_request(
            "stop the agent before applying its worktree changes",
        ));
    }
    let info = crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref())
        .ok_or_else(|| ApiError::bad_request("this task does not use a managed worktree"))?;
    let _workspace_guard = state
        .agent_runs
        .workspace_lock(&info.source_path)
        .lock_owned()
        .await;
    if state.agent_runs.active.lock().await.contains_key(&id) {
        return Err(ApiError::bad_request(
            "stop the agent before applying its worktree changes",
        ));
    }
    let applied = crate::agent_worktree::apply_to_source(&info)
        .await
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let metadata = crate::agent_worktree::metadata_with_worktree(
        session.runtime_metadata.clone(),
        Some(applied.worktree),
    );
    let session = state
        .db
        .update_agent_session(
            &id,
            crate::agent_types::UpdateAgentSession {
                runtime_metadata: Some(metadata),
                ..Default::default()
            },
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "session": session,
        "changed_paths": applied.changed_paths,
        "already_up_to_date": applied.already_up_to_date,
    })))
}

async fn list_agent_messages(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_agent_session(&state, &auth, &id).await?;
    let messages = state
        .db
        .agent_messages(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": messages })))
}

async fn append_agent_messages(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<crate::agent_types::AppendAgentMessages>,
) -> ApiResult<Json<Value>> {
    // Confirm the session exists before writing rows against it.
    authorized_agent_session(&state, &auth, &id).await?;
    let active = state.agent_runs.active.lock().await;
    if active.contains_key(&id) {
        return Err(ApiError::conflict(
            "The daemon run is writing the session transcript.",
        ));
    }
    let messages = state
        .db
        .append_agent_messages(&id, &request.messages, request.replace)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": messages })))
}

async fn list_agent_tool_executions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_agent_session(&state, &auth, &id).await?;
    let executions = state
        .db
        .list_tool_executions(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": executions })))
}

async fn list_agent_approvals(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    authorized_agent_session(&state, &auth, &id).await?;
    let pending = state
        .db
        .pending_approvals(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "data": pending })))
}

#[derive(Deserialize)]
struct CancelAgentRunQuery {
    #[serde(default)]
    legacy_only: bool,
}

/// Stop a run: kill the session's processes (and any child subagents) and
/// expire anything still waiting on the user, so no approved-after-the-fact
/// command runs later.
async fn cancel_agent_run(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Query(query): Query<CancelAgentRunQuery>,
) -> ApiResult<Json<Value>> {
    let active = state.agent_runs.active.lock().await;
    let session = authorized_agent_session(&state, &auth, &id).await?;
    if query.legacy_only
        && (active.contains_key(&id)
            || !matches!(
                session.last_run_status.as_str(),
                "running" | "awaiting-approval"
            ))
    {
        return Err(ApiError::conflict(
            "This session no longer has an active legacy run.",
        ));
    }
    if AgentRuns::signal_cancel(&active, &id) {
        return Ok(Json(
            json!({ "terminated_processes": 0, "expired_approvals": 0 }),
        ));
    }
    let mut terminated = state.agent_broker.terminate_session_processes(&id).await;
    let mut expired = state
        .db
        .expire_pending_approvals(Some(&id))
        .await
        .map_err(ApiError::internal)?;
    if let Ok(children) = state
        .db
        .list_active_child_agent_sessions(&id, &session.user_id)
        .await
    {
        for child_id in children {
            terminated += state
                .agent_broker
                .terminate_session_processes(&child_id)
                .await;
            if let Ok(child_expired) = state.db.expire_pending_approvals(Some(&child_id)).await {
                expired += child_expired;
            }
            let _ = state
                .db
                .update_agent_session(
                    &child_id,
                    crate::agent_types::UpdateAgentSession {
                        last_run_status: Some("cancelled".to_owned()),
                        ..Default::default()
                    },
                )
                .await;
        }
    }
    state.agent_broker.notify_approvals();
    state
        .db
        .update_agent_session(
            &id,
            crate::agent_types::UpdateAgentSession {
                last_run_status: Some("cancelled".to_owned()),
                ..Default::default()
            },
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "terminated_processes": terminated,
        "expired_approvals": expired,
    })))
}

/// Effective system prompt for a session: the workspace override when one is
/// saved, otherwise the application default built from live session state.
async fn agent_system_prompt(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let session = authorized_agent_session(&state, &auth, &id).await?;
    let mut names = match session.enabled_tools.clone() {
        Some(tools) => tools,
        None => {
            let enabled_power_tools = match session.runtime_id.as_str() {
                crate::agent_types::AGENT_RUNTIME_HEAVY => {
                    load_enabled_power_tools(&state).await.unwrap_or_default()
                }
                _ => Vec::new(),
            };
            default_enabled_tools(
                &session.runtime_id,
                &enabled_power_tools,
                sandbox_is_trusted(&state)
                    && session.permission_mode
                        != crate::agent_types::AgentPermissionMode::SandboxOnly,
                &state.data_dir,
            )
        }
    };
    let controls = crate::agent_tools::SUBAGENT_CONTROLS;
    names.retain(|name| !controls.contains(&name.as_str()));
    if !is_subagent_session(session.runtime_metadata.as_ref())
        && names.iter().any(|n| n == "spawn_subagent")
    {
        names.extend(controls.iter().map(|name| name.to_string()));
    }
    let workspace_key = agent_session_workspace_key(&state, &session)?;
    let custom = match workspace_key {
        Some(ref key) => state
            .db
            .agent_workspace_system_prompt(&session.user_id, key)
            .await
            .map_err(ApiError::internal)?,
        None => None,
    };
    let customized = custom.is_some();
    let template = agent_prompt_template(&state, custom).await?;
    let mut components = crate::agent_tools::system_prompt_components(
        &session,
        &state.agent_broker.capabilities(),
        &names,
    );
    crate::agent_tools::add_skills(
        &mut components,
        &mut names,
        &state.data_dir,
        session.workspace_path.as_deref(),
    );
    if session.runtime_id == crate::agent_types::AGENT_RUNTIME_HEAVY {
        crate::agent_tools::add_global_context(&mut components, &state.data_dir);
    }
    let prompt = crate::agent_tools::render_system_prompt(&template, &components);
    let computer_use_targets =
        crate::agent_computer::allowed_targets_from_metadata(session.runtime_metadata.as_ref());
    Ok(Json(json!({
        "system_prompt": prompt,
        "tools": names,
        "computer_use_targets": computer_use_targets,
        "customized": customized,
    })))
}

const MAX_AGENT_SYSTEM_PROMPT_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize)]
struct AgentWorkspacePromptQuery {
    workspace_path: String,
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UpdateAgentWorkspacePrompt {
    workspace_path: String,
    /// Null restores the generated application default.
    system_prompt: Option<String>,
}

fn agent_session_workspace_key(
    state: &AppState,
    session: &crate::agent_types::AgentSessionRecord,
) -> ApiResult<Option<String>> {
    let worktree = crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref());
    let raw = worktree
        .as_ref()
        .map(|info| info.source_path.as_str())
        .or(session.workspace_path.as_deref());
    raw.map(|path| {
        validate_workspace_path(state, path).map(|resolved| resolved.display().to_string())
    })
    .transpose()
}

fn workspace_prompt_preview_session(
    workspace_path: String,
) -> crate::agent_types::AgentSessionRecord {
    crate::agent_types::AgentSessionRecord {
        id: "workspace-prompt-preview".to_owned(),
        owner_client_id: "owner".to_owned(),
        user_id: crate::users::ADMIN_USER_ID.to_owned(),
        title: "Prompt preview".to_owned(),
        workspace_path: Some(workspace_path),
        model: "preview".to_owned(),
        runtime_id: crate::agent_types::AGENT_RUNTIME_LIGHT.to_owned(),
        permission_mode: crate::agent_types::AgentPermissionMode::Ask,
        permission_settings: crate::agent_types::AgentPermissionSettings::default(),
        enabled_tools: None,
        last_run_status: "idle".to_owned(),
        compaction: None,
        runtime_metadata: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn prompt_components_json(components: &[(&str, String)]) -> Value {
    Value::Array(
        components
            .iter()
            .map(|(name, content)| {
                json!({
                    "name": name,
                    "placeholder": format!("{{{name}}}"),
                    "content": content,
                })
            })
            .collect(),
    )
}

async fn get_agent_workspace_prompt(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AgentWorkspacePromptQuery>,
) -> ApiResult<Json<Value>> {
    let session = if let Some(id) = query.session_id {
        let session = authorized_agent_session(&state, &auth, &id).await?;
        let session_key = agent_session_workspace_key(&state, &session)?;
        let Some(session_key) = session_key else {
            return Err(ApiError::bad_request(
                "agent session does not have a workspace",
            ));
        };
        // A paired client must not be able to use this endpoint as a daemon-
        // local path existence oracle. Compare its request to the already
        // authorized, canonical session path without touching the requested
        // path on disk.
        if !auth.owner
            && std::path::Path::new(&query.workspace_path) != std::path::Path::new(&session_key)
        {
            return Err(ApiError::bad_request(
                "agent session does not belong to this workspace",
            ));
        }
        let workspace_path = if auth.owner {
            validate_workspace_path(&state, &query.workspace_path)?
                .display()
                .to_string()
        } else {
            session_key.clone()
        };
        if workspace_path != session_key {
            return Err(ApiError::bad_request(
                "agent session does not belong to this workspace",
            ));
        }
        (workspace_path, Some(session))
    } else {
        if !auth.owner {
            return Err(ApiError::forbidden(
                "paired clients must identify one of their sessions when reading a workspace prompt",
            ));
        }
        (
            validate_workspace_path(&state, &query.workspace_path)?
                .display()
                .to_string(),
            None,
        )
    };
    let (workspace_path, session) = session;
    state
        .db
        .remember_agent_workspace(&auth.user_id, &workspace_path)
        .await
        .map_err(ApiError::internal)?;
    let custom = state
        .db
        .agent_workspace_system_prompt(&auth.user_id, &workspace_path)
        .await
        .map_err(ApiError::internal)?;
    let customized = custom.is_some();
    let template = agent_prompt_template(&state, custom).await?;
    let check_command = workspace_check_command(&state, &auth.user_id, &workspace_path).await?;
    let session =
        session.unwrap_or_else(|| workspace_prompt_preview_session(workspace_path.clone()));
    let mut names = session
        .enabled_tools
        .clone()
        .unwrap_or_else(|| agent_tool_names(&state.data_dir));
    let mut components = crate::agent_tools::system_prompt_components(
        &session,
        &state.agent_broker.capabilities(),
        &names,
    );
    crate::agent_tools::add_skills(
        &mut components,
        &mut names,
        &state.data_dir,
        session.workspace_path.as_deref(),
    );
    let resolved_prompt = crate::agent_tools::render_system_prompt(&template, &components);
    Ok(Json(json!({
        "workspace_path": workspace_path,
        "system_prompt": template,
        "resolved_prompt": resolved_prompt,
        "components": prompt_components_json(&components),
        "customized": customized,
        "check_command": check_command,
    })))
}

fn workspace_check_key(user_id: &str, workspace_path: &str) -> String {
    format!("agent-check:{user_id}:{workspace_path}")
}

async fn workspace_check_command(
    state: &AppState,
    user_id: &str,
    workspace_path: &str,
) -> ApiResult<Option<String>> {
    let stored = state
        .db
        .application_preference(&workspace_check_key(user_id, workspace_path))
        .await
        .map_err(ApiError::internal)?;
    Ok(stored
        .and_then(|value| value.as_str().map(str::to_owned))
        .filter(|command| !command.is_empty()))
}

#[derive(Debug, Deserialize)]
struct UpdateAgentWorkspaceCheck {
    workspace_path: String,
    /// Empty turns the check off.
    command: String,
}

/// The command runs as the agent's own `bash` call, with the same sandbox and
/// approvals.
async fn put_agent_workspace_check(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<UpdateAgentWorkspaceCheck>,
) -> ApiResult<Json<Value>> {
    if !auth.owner {
        return Err(ApiError::forbidden(
            "only the owner may change a workspace's check command",
        ));
    }
    let command = request.command.trim();
    if command.len() > 4096 {
        return Err(ApiError::bad_request("a check command can be up to 4 KiB"));
    }
    let workspace_path = validate_workspace_path(&state, &request.workspace_path)?
        .display()
        .to_string();
    state
        .db
        .set_application_preference(
            &workspace_check_key(&auth.user_id, &workspace_path),
            &json!(command),
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({
        "workspace_path": workspace_path,
        "check_command": (!command.is_empty()).then_some(command),
    })))
}

async fn put_agent_workspace_prompt(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<UpdateAgentWorkspacePrompt>,
) -> ApiResult<Json<Value>> {
    if !auth.owner {
        return Err(ApiError::forbidden(
            "only the owner may change shared workspace prompts",
        ));
    }
    let workspace_path = validate_workspace_path(&state, &request.workspace_path)?
        .display()
        .to_string();
    if let Some(prompt) = request.system_prompt.as_deref()
        && prompt.len() > MAX_AGENT_SYSTEM_PROMPT_BYTES
    {
        return Err(ApiError::bad_request(
            "agent system prompt cannot exceed 64 KiB",
        ));
    }
    state
        .db
        .set_agent_workspace_system_prompt(
            &auth.user_id,
            &workspace_path,
            request.system_prompt.as_deref(),
        )
        .await
        .map_err(ApiError::internal)?;
    let customized = request.system_prompt.is_some();
    let system_prompt = agent_prompt_template(&state, request.system_prompt).await?;
    let check_command = workspace_check_command(&state, &auth.user_id, &workspace_path).await?;
    let session = workspace_prompt_preview_session(workspace_path.clone());
    let mut names = agent_tool_names(&state.data_dir);
    let mut components = crate::agent_tools::system_prompt_components(
        &session,
        &state.agent_broker.capabilities(),
        &names,
    );
    crate::agent_tools::add_skills(
        &mut components,
        &mut names,
        &state.data_dir,
        Some(&workspace_path),
    );
    let resolved_prompt = crate::agent_tools::render_system_prompt(&system_prompt, &components);
    Ok(Json(json!({
        "workspace_path": workspace_path,
        "system_prompt": system_prompt,
        "resolved_prompt": resolved_prompt,
        "components": prompt_components_json(&components),
        "customized": customized,
        "check_command": check_command,
    })))
}

/// The agent's `computer_use` tool controls this host, so a paired device needs
/// its user's remote computer use setting, as it does for Computer mode.
fn require_agent_computer_use(auth: &AuthContext, tool: &str) -> ApiResult<()> {
    if tool != crate::agent_computer::TOOL_NAME || auth.computer_use {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "Remote computer use is off for your user on this host. Its owner can turn it on under Users.",
    ))
}

/// The only way an agent tool call reaches the machine.
async fn agent_exec_tool(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<crate::agent_types::ToolExecRequest>,
) -> ApiResult<Json<crate::agent_types::ToolExecResponse>> {
    let session = authorize_agent_tool(&state, &auth, &request).await?;
    let command_rules = agent_runs::turns::command_rules(&state, &session).await?;
    let context = crate::agent_exec::BrokerContext {
        command_rules: &command_rules,
        broker: state.agent_broker.as_ref(),
        db: &state.db,
        data_dir: &state.data_dir,
        session: &session,
        computer: Some(state.computer_broker.as_ref()),
    };
    let response = crate::agent_exec::execute(&context, &request)
        .await
        .map_err(ApiError::from_anyhow)?;
    Ok(Json(response))
}

async fn authorize_agent_tool(
    state: &AppState,
    auth: &AuthContext,
    request: &crate::agent_types::ToolExecRequest,
) -> ApiResult<crate::agent_types::AgentSessionRecord> {
    let session = authorized_agent_session(state, auth, &request.session_id).await?;
    if let Some(enabled) = &session.enabled_tools
        && !crate::agent_policy::selection_enables(
            enabled,
            if crate::agent_tools::SUBAGENT_CONTROLS.contains(&request.tool.as_str()) {
                "spawn_subagent"
            } else {
                &request.tool
            },
        )
    {
        return Err(ApiError::bad_request(format!(
            "tool `{}` is not enabled for this session",
            request.tool
        )));
    }
    if crate::agent_policy::is_mcp_tool_name(&request.tool)
        && !agent_tool_names(&state.data_dir).contains(&request.tool)
    {
        return Err(ApiError::bad_request(format!(
            "MCP tool `{}` is not enabled or advertised",
            request.tool
        )));
    }
    require_agent_computer_use(auth, &request.tool)?;
    require_agent_blobs(state, auth, &request.arguments).await?;
    Ok(session)
}

/// Stream foreground tool output while preserving the normal final response.
///
/// Each SSE `output` event contains one display chunk. The terminal `result`
/// event contains the same response `/exec` would return, including persisted
/// execution and artifact identifiers.
async fn agent_exec_tool_stream(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<crate::agent_types::ToolExecRequest>,
) -> ApiResult<Sse<impl futures::Stream<Item = Result<Event, Infallible>>>> {
    let session = authorize_agent_tool(&state, &auth, &request).await?;
    let command_rules = agent_runs::turns::command_rules(&state, &session).await?;

    let events = stream! {
        let context = crate::agent_exec::BrokerContext {
            command_rules: &command_rules,
            broker: state.agent_broker.as_ref(),
            db: &state.db,
            data_dir: &state.data_dir,
            session: &session,
            computer: Some(state.computer_broker.as_ref()),
        };
        let (bounded_tx, mut output_rx) = mpsc::channel::<String>(64);
        let (output_tx, mut forward_rx) = mpsc::unbounded_channel::<String>();
        let execution = crate::agent_exec::execute_streaming(&context, &request, output_tx);
        tokio::pin!(execution);
        let forwarder = tokio::spawn(async move {
            while let Some(chunk) = forward_rx.recv().await {
                match bounded_tx.try_send(chunk) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(chunk)) => {
                        tracing::warn!(
                            chunk_bytes = chunk.len(),
                            "stream output channel full; dropping chunk"
                        );
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
        });
        loop {
            tokio::select! {
                biased;
                Some(chunk) = output_rx.recv() => {
                    yield Ok(Event::default()
                        .event("output")
                        .data(json!({ "chunk": chunk }).to_string()));
                }
                result = &mut execution => {
                    match result {
                        Ok(response) => {
                            yield Ok(Event::default()
                                .event("result")
                                .data(serde_json::to_string(&response).unwrap_or_else(|error| {
                                    json!({ "error": error.to_string() }).to_string()
                                })));
                        }
                        Err(error) => {
                            yield Ok(Event::default()
                                .event("error")
                                .data(json!({ "message": error.to_string() }).to_string()));
                        }
                    }
                    forwarder.abort();
                    break;
                }
            }
        }
    };
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

#[derive(Debug, Deserialize)]
struct ApprovalWaitQuery {
    /// Block until the approval is decided, up to this many milliseconds.
    #[serde(default)]
    wait_ms: Option<u64>,
}

/// Read an approval. With `wait_ms`, block until the user answers, so the agent
/// worker does not have to poll.
async fn get_agent_approval(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Query(query): Query<ApprovalWaitQuery>,
) -> ApiResult<Json<crate::agent_types::AgentApproval>> {
    use crate::agent_types::ApprovalStatus;

    let deadline =
        std::time::Instant::now() + Duration::from_millis(query.wait_ms.unwrap_or(0).min(600_000));
    let notifier = state.agent_broker.approvals_notifier();
    loop {
        // Register the waiter BEFORE querying SQLite so a concurrent decision,
        // cancel, or session delete cannot slip through between read and wait.
        let notified = notifier.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        // Time out stale requests before reporting, so a forgotten dialog does
        // not leave a run blocked forever.
        state
            .db
            .expire_pending_approvals(None)
            .await
            .map_err(ApiError::internal)?;
        let approval = state
            .db
            .approval(&id)
            .await
            .map_err(|error| ApiError::not_found(error.to_string()))?;
        authorized_agent_session(&state, &auth, &approval.session_id).await?;
        if approval.status != ApprovalStatus::Pending {
            return Ok(Json(approval));
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(Json(approval));
        }
        // Woken immediately by a decision/cancel/delete, or re-checked periodically for expiry.
        let _ = tokio::time::timeout((deadline - now).min(Duration::from_millis(1_000)), notified)
            .await;
    }
}

async fn decide_agent_approval(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(request): Json<crate::agent_types::ApprovalDecisionRequest>,
) -> ApiResult<Json<crate::agent_types::AgentApproval>> {
    let held = state
        .db
        .approval(&id)
        .await
        .map_err(|error| ApiError::not_found(error.to_string()))?;
    authorized_agent_session(&state, &auth, &held.session_id).await?;
    let approved = match request.decision.as_str() {
        "approve" => true,
        "deny" => false,
        other => {
            return Err(ApiError::bad_request(format!(
                "decision must be `approve` or `deny`, not `{other}`"
            )));
        }
    };
    if let Some(expected) = request.expected_execution_location.as_ref()
        && held.execution_location != *expected
    {
        return Err(ApiError::bad_request(
            "The approval execution location no longer matches the location shown to the user.",
        ));
    }
    let approval = state
        .db
        .decide_approval(
            &id,
            approved,
            request.scope,
            request.note,
            Some(auth.decision_actor_id()),
        )
        .await
        .map_err(ApiError::bad_request)?;
    // The decision is already durable. Wake the waiting call before doing
    // auxiliary timeline bookkeeping so a logging failure cannot strand it or
    // make the client retry a decision that has already been committed.
    state.agent_broker.notify_approvals();

    // An approved call records itself when it runs. A refused one never runs, so
    // record it here — otherwise the attempt would vanish from the activity
    // timeline as soon as the session is reloaded.
    if !approved {
        let note = approval.note.clone();
        if let Err(error) = state
            .db
            .record_tool_execution(crate::agent_store::NewToolExecution {
                session_id: approval.session_id.clone(),
                run_id: None,
                tool_call_id: None,
                tool: approval.tool.clone(),
                arguments: approval.arguments.clone(),
                environment: approval.environment,
                risk: approval.risk,
                status: "denied".to_owned(),
                exit_code: None,
                output_preview: Some(format!(
                    "The user denied this action.{}",
                    note.as_deref()
                        .map(|note| format!(" Note: {note}"))
                        .unwrap_or_default()
                )),
                artifact_id: None,
                truncated: false,
                changed_paths: Vec::new(),
                sandbox: Some(approval.sandbox.clone()),
                approval_id: Some(approval.id.clone()),
                error: Some(note.unwrap_or_else(|| "denied by the user".to_owned())),
                duration_ms: None,
            })
            .await
        {
            tracing::error!(
                approval_id = %approval.id,
                session_id = %approval.session_id,
                error = %error,
                "approval was denied but its timeline entry could not be recorded"
            );
        }
    }

    Ok(Json(approval))
}

/// Full text of a stored tool output. Truncated output is never lost.
async fn get_agent_artifact(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let (session_id, path, _) = state
        .db
        .artifact(&id)
        .await
        .map_err(|error| ApiError::not_found(error.to_string()))?;
    authorized_agent_session(&state, &auth, &session_id).await?;
    let body = tokio::fs::read(&path).await.map_err(ApiError::internal)?;
    Ok((
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))],
        body,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct WorkspaceRequest {
    path: String,
    /// The user the folder is opened to. Defaults to the host's owner.
    #[serde(default)]
    user_id: Option<String>,
}

/// Authorize a folder as an agent workspace before a session uses it.
async fn validate_agent_workspace(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<WorkspaceRequest>,
) -> ApiResult<Json<Value>> {
    if !auth.owner {
        return Err(ApiError::forbidden(
            "only the owner may probe arbitrary workspace paths",
        ));
    }
    let resolved = validate_workspace_path(&state, &request.path)?;
    // A member starts agent sessions only in folders opened to them here.
    let user =
        user_or_not_found(&state, request.user_id.as_deref().unwrap_or(&auth.user_id)).await?;
    state
        .db
        .remember_agent_workspace(&user.id, &resolved.display().to_string())
        .await
        .map_err(ApiError::internal)?;
    let git = crate::agent_worktree::is_git_repository(&resolved).await;
    Ok(Json(json!({
        "path": resolved.display().to_string(),
        "git_repository": git,
        "sandbox": state.agent_broker.capabilities(),
    })))
}

/// Point the session at a fresh git worktree, or restore the source checkout.
async fn set_worktree_confinement(
    state: &AppState,
    session: crate::agent_types::AgentSessionRecord,
    enabled: bool,
    discard_unapplied: bool,
) -> ApiResult<crate::agent_types::AgentSessionRecord> {
    let existing = crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref());
    if matches!(
        session.last_run_status.as_str(),
        "running" | "awaiting-approval"
    ) {
        return Err(ApiError::bad_request(
            "stop the agent before changing worktree confinement",
        ));
    }
    if enabled {
        if existing.is_some() {
            return Ok(session);
        }
        let source = session.workspace_path.as_deref().ok_or_else(|| {
            ApiError::bad_request("choose a workspace before confining to a worktree")
        })?;
        let source_path = validate_workspace_path(state, source)?;
        if !crate::agent_worktree::is_git_repository(&source_path).await {
            return Err(ApiError::bad_request(
                "worktree confinement needs a git repository workspace",
            ));
        }
        let info =
            crate::agent_worktree::create_worktree(&source_path, &session.id, &session.title)
                .await
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
        let metadata = crate::agent_worktree::metadata_with_worktree(
            session.runtime_metadata.clone(),
            Some(info.clone()),
        );
        validate_workspace_path(state, &info.path)?;
        match state
            .db
            .update_agent_session(
                &session.id,
                crate::agent_types::UpdateAgentSession {
                    workspace_path: Some(Some(info.path.clone())),
                    runtime_metadata: Some(metadata),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(session) => Ok(session),
            Err(error) => {
                if let Err(cleanup) = crate::agent_worktree::remove_worktree(&info, true).await {
                    tracing::error!(
                        session_id = %session.id,
                        error = %cleanup,
                        "failed to clean up worktree after session update failed"
                    );
                }
                Err(ApiError::internal(error))
            }
        }
    } else {
        let Some(info) = existing else {
            return Ok(session);
        };
        let metadata =
            crate::agent_worktree::metadata_with_worktree(session.runtime_metadata.clone(), None);
        let source = validate_workspace_path(state, &info.source_path)?;
        let updated = state
            .db
            .update_agent_session(
                &session.id,
                crate::agent_types::UpdateAgentSession {
                    workspace_path: Some(Some(source.display().to_string())),
                    runtime_metadata: Some(metadata),
                    ..Default::default()
                },
            )
            .await
            .map_err(ApiError::internal)?;
        if let Err(error) = crate::agent_worktree::remove_worktree(&info, discard_unapplied).await {
            let rollback = state
                .db
                .update_agent_session(
                    &session.id,
                    crate::agent_types::UpdateAgentSession {
                        workspace_path: Some(session.workspace_path.clone()),
                        runtime_metadata: session.runtime_metadata.clone(),
                        ..Default::default()
                    },
                )
                .await;
            if let Err(rollback) = rollback {
                tracing::error!(
                    session_id = %session.id,
                    error = %error,
                    rollback_error = %rollback,
                    "worktree removal and session rollback both failed"
                );
                return Err(ApiError::internal(rollback));
            }
            return Err(ApiError::bad_request(error.to_string()));
        }
        Ok(updated)
    }
}

/// A workspace must exist, be a directory, and sit outside Brazier's own data
/// and credential paths.
fn validate_workspace_path(state: &AppState, raw: &str) -> ApiResult<PathBuf> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(ApiError::bad_request("the workspace path must be absolute"));
    }
    let resolved = std::fs::canonicalize(&path)
        .map_err(|_| ApiError::bad_request(format!("{raw} does not exist")))?;
    if !resolved.is_dir() {
        return Err(ApiError::bad_request(format!("{raw} is not a directory")));
    }
    for secret in crate::agent_sandbox::secret_paths(Some(&state.data_dir)) {
        let secret = crate::agent_policy::canonical_ancestor(&secret);
        if crate::agent_policy::is_inside(&resolved, &secret)
            || crate::agent_policy::is_inside(&secret, &resolved)
        {
            return Err(ApiError::bad_request(format!(
                "{raw} overlaps a credential or Brazier-owned path and cannot be an agent workspace"
            )));
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && resolved == home
    {
        return Err(ApiError::bad_request(
            "choose a project folder rather than the whole home directory",
        ));
    }
    Ok(resolved)
}

/// Selecting a workspace grants read access to everything below it. Only the
/// owner may create that grant; paired Agent clients can reuse an already
/// authorized path but cannot turn an arbitrary daemon-local directory into a
/// workspace themselves.
async fn authorize_agent_workspace(
    state: &AppState,
    auth: &AuthContext,
    raw: &str,
) -> ApiResult<PathBuf> {
    let resolved = validate_workspace_path(state, raw)?;
    let key = resolved.display().to_string();
    if auth.owner {
        state
            .db
            .remember_agent_workspace(&auth.user_id, &key)
            .await
            .map_err(ApiError::internal)?;
    } else if !state
        .db
        .agent_workspace_is_remembered(&auth.user_id, &key)
        .await
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::forbidden(
            "the owner must authorize this workspace before a paired client can use it",
        ));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        active_downloads::ActiveDownloads,
        db::Database,
        download_queue::DownloadQueue,
        engine::Runtime,
        models_store::{self, download_destination},
    };
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::{io::Read, sync::Arc};
    use tempfile::tempdir;
    use tokio::sync::Mutex;
    use tower::ServiceExt;
    use zip::ZipArchive;

    const ADMIN: &str = crate::users::ADMIN_USER_ID;

    #[tokio::test]
    async fn loaded_model_endpoint_reports_empty_state_and_unknown_placement_is_not_found() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, body) = get_request(&app, "/api/v1/models/loaded").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "model_id": null }));

        let (status, body) = get_request(&app, "/api/v1/models/loaded?model_id=missing").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "model_id": null }));

        let (status, _) =
            get_request(&app, "/api/v1/models/placement?model_id=missing-model").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn shipped_recommendations_have_offline_files() {
        let catalog: recommendations::Catalog =
            serde_json::from_str(include_str!("../../../model-recipes/recommendations.json"))
                .unwrap();
        for tier in catalog.tiers {
            for entry in tier
                .text
                .iter()
                .chain(tier.agent.iter())
                .chain(&tier.agent_options)
                .chain(tier.computer_use.iter())
            {
                let files = &shipped_repo(&entry.repo_id).expect(&entry.repo_id).files;
                assert!(!files.is_empty());
                if let Some(quant) = entry.quant.as_deref().filter(|q| *q != "by_memory") {
                    assert!(
                        recommendations::find_quant(files, quant).is_some(),
                        "{}",
                        entry.id
                    );
                }
            }
            if let Some(entry) = tier.computer_use {
                assert!(
                    preferred_projector(&shipped_repo(&entry.repo_id).unwrap().files).is_some()
                );
            }
        }
    }

    #[test]
    fn recommendation_names_detect_moe_expert_counts() {
        assert!(recommendation_name_is_moe("org/Qwen3-30B-A3B-GGUF"));
        assert!(recommendation_name_is_moe("org/model-a12.5b"));
        assert!(recommendation_name_is_moe("org/some-MoE-model"));
        assert!(!recommendation_name_is_moe("org/model-a-b"));
        assert!(!recommendation_name_is_moe("org/model-a3q"));
    }

    #[test]
    fn hub_file_suggestions_prefer_q8_projectors_and_smallest_non_projector_drafts() {
        let listing = vec![
            ("repo/mmproj-model-f16.gguf".to_owned(), Some(500)),
            ("repo/mmproj-model-q4.gguf".to_owned(), Some(300)),
            ("repo/mmproj-model-Q8_0.gguf".to_owned(), Some(400)),
            ("repo/model-draft-large.gguf".to_owned(), Some(800)),
            ("repo/model-draft-small.gguf".to_owned(), Some(200)),
            ("repo/mmproj-model-draft.gguf".to_owned(), Some(1)),
        ];

        assert_eq!(
            preferred_projector(&listing),
            Some("repo/mmproj-model-Q8_0.gguf")
        );
        assert_eq!(
            preferred_draft(&listing),
            Some("repo/model-draft-small.gguf")
        );
    }

    #[tokio::test]
    async fn voice_build_flag_overrides_saved_preferences_and_session_routes() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        state.db.set_application_preference(WORKSPACE_PREFERENCE_KEY, &json!({ "modes": {
            "chat": false, "zots": false, "agent": false, "generate": false, "voice": true, "computer": false
        }})).await.unwrap();
        let app = router(state);
        let (_, preference) = get_request(&app, "/api/v1/preferences/workspace").await;
        assert_eq!(preference["modes"]["voice"], cfg!(feature = "voice"));
        assert_eq!(preference["modes"]["chat"], !cfg!(feature = "voice"));
        if !cfg!(feature = "voice") {
            let (status, _) = json_request(&app, "POST", "/api/v1/voice/sessions", json!({})).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        // Every new torrent endpoint remains a management operation.
        assert!(matches!(
            auth_requirement("/api/v1/models/pirateface/torrents"),
            Some(AuthRequirement::Scoped(
                crate::client_auth::ClientScope::Management
            ))
        ));
    }

    #[tokio::test]
    async fn runtime_voice_setting_enables_voice_mode_and_routes() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let mut settings = state.runtime.settings().await;
        settings.voice_enabled = Some(true);
        state.runtime.update_settings(settings).await.unwrap();
        let app = router(state);

        let (_, preference) = get_request(&app, "/api/v1/preferences/workspace").await;
        assert_eq!(preference["modes"]["voice"], true);

        let (_, caps) = get_request(&app, "/api/v1/capabilities").await;
        assert_eq!(caps["features"]["voice_enabled"], true);
        assert_eq!(caps["features"]["vllm_omni_engine"], true);

        let (status, _) = get_request(&app, "/api/v1/voice/sessions").await;
        assert_eq!(status, StatusCode::OK);

        let tool_defs = realtime_voice_tool_definitions(dir.path());
        assert!(
            tool_defs
                .iter()
                .any(|tool| tool["type"] == "function" && tool["name"] == "get_current_time")
        );
    }

    #[tokio::test]
    async fn fish_voice_download_requires_license_consent() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let db = state.db.clone();
        let app = router(state);

        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/models/download/queue/snapshot/vllm-omni",
            json!({ "repo_id": voice::FISH_REALTIME_THINKER_REPO }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.to_string().contains("Fish Audio"));

        // A guided setup is no way around the license either.
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/recommendations/setups",
            json!({
                "recommendation_id": "live-voice",
                "categories": ["voice"],
                "works": [{
                    "kind": "voice",
                    "repo_id": voice::FISH_REALTIME_THINKER_REPO,
                    "engine": "vllm-omni",
                }],
                "required_bytes": 0,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.to_string().contains("Fish Audio"));

        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/voice/license-consent",
            json!({
                "license_id": voice::FISH_LICENSE_ID,
                "version": voice::FISH_LICENSE_VERSION,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["accepted"], true);
        assert!(
            crate::license_store::has_consent(
                &db,
                voice::FISH_LICENSE_ID,
                voice::FISH_LICENSE_VERSION,
            )
            .await
            .unwrap()
        );
    }

    #[test]
    fn allows_the_ui_and_whatever_else_was_named() {
        let origins = parse_origins(&["https://studio.example.com".into()]).unwrap();
        let rendered: Vec<&str> = origins
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        // Any sandboxed page sends `Origin: null`, so it is not allowed unless named.
        assert!(!rendered.contains(&"null"));
        assert!(rendered.contains(&"http://localhost:5173"));
        assert!(rendered.contains(&"https://studio.example.com"));

        // Comma-separated, for the environment variable form.
        let from_env = parse_origins(&["http://a.example:8080, http://b.example".into()]).unwrap();
        assert_eq!(from_env.len(), DEFAULT_ORIGINS.len() + 2);
        // Naming an origin twice does not repeat it in the header.
        assert_eq!(
            parse_origins(&["http://localhost:5173".into()])
                .unwrap()
                .len(),
            DEFAULT_ORIGINS.len()
        );
        // Naming `null` still allows it.
        assert!(
            parse_origins(&["null".into()])
                .unwrap()
                .iter()
                .any(|value| value == "null")
        );
    }

    /// The daemon holds a machine's conversations and can execute tools. "Any
    /// page may call it" is not something a typo should be able to turn on.
    #[test]
    fn refuses_a_wildcard_and_things_that_are_not_origins() {
        for bad in [
            "*",
            "example.com",
            "https://example.com/",
            "https://example.com/path",
            "ftp://example.com",
        ] {
            assert!(
                parse_origins(&[bad.to_owned()]).is_err(),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn every_registered_route_has_an_explicit_auth_class() {
        let source = include_str!("api.rs");
        let mut remaining = source;
        let mut paths = Vec::new();
        // Build the marker so this test's own source is not mistaken for a
        // route registration by the scanner.
        let marker = [".rou", "te("].concat();
        while let Some(offset) = remaining.find(&marker) {
            remaining = &remaining[offset + marker.len()..];
            let candidate = remaining.trim_start();
            let Some(candidate) = candidate.strip_prefix('"') else {
                continue;
            };
            let Some(end) = candidate.find('"') else {
                panic!("unterminated route path in api.rs");
            };
            paths.push(&candidate[..end]);
            remaining = &candidate[end + 1..];
        }
        assert!(
            paths.len() > 100,
            "route scan unexpectedly found too little"
        );
        let unclassified: Vec<_> = paths
            .iter()
            .copied()
            .filter(|path| auth_requirement(path).is_none())
            .collect();
        assert!(
            unclassified.is_empty(),
            "routes without an explicit auth class: {unclassified:?}"
        );
        assert_eq!(
            auth_requirement("/api/v1/conversations/abc/messages"),
            Some(AuthRequirement::Scoped(
                crate::client_auth::ClientScope::Inference
            ))
        );
        assert_eq!(
            auth_requirement("/api/v1/runtime/settings"),
            Some(AuthRequirement::Scoped(
                crate::client_auth::ClientScope::Management
            ))
        );
        assert_eq!(
            auth_requirement("/api/v1/agent/exec"),
            Some(AuthRequirement::Scoped(
                crate::client_auth::ClientScope::Agent
            ))
        );
        assert_eq!(
            auth_requirement("/api/v1/voice/sessions/session-ticket/stream"),
            Some(AuthRequirement::Public)
        );
        assert_eq!(
            auth_requirement("/api/v1/voice/sessions/session-ticket"),
            Some(AuthRequirement::Scoped(
                crate::client_auth::ClientScope::Inference
            ))
        );
        assert_eq!(
            auth_requirement("/api/v1/voice/sessions/a/b/stream"),
            Some(AuthRequirement::Scoped(
                crate::client_auth::ClientScope::Inference
            ))
        );
        assert_eq!(auth_requirement("/api/v1/new-unclassified"), None);
    }

    #[test]
    fn voice_proxy_keeps_its_capability_out_of_the_url() {
        let path = voice_stream_path("session-1");
        let protocol = voice_stream_protocol("top-secret");
        assert_eq!(path, "/api/v1/voice/sessions/session-1/stream");
        assert!(!path.contains("secret"));
        assert_eq!(protocol, "brazier.voice.top-secret");
    }

    #[test]
    fn converts_responses_string_input() {
        let messages = responses_input_to_messages(&json!("hello"));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
    }

    #[test]
    fn responses_failures_are_terminal_failures_not_completions() {
        let event = responses_failed_event("resp_test", "engine exited");
        assert_eq!(event["type"], "response.failed");
        assert_eq!(event["response"]["id"], "resp_test");
        assert_eq!(event["response"]["status"], "failed");
        assert_eq!(event["response"]["error"]["code"], "server_error");
        assert_eq!(event["response"]["error"]["message"], "engine exited");
    }

    #[test]
    fn free_disk_space_is_measured_for_a_folder_not_yet_created() {
        let dir = tempdir().unwrap();
        assert!(available_disk_bytes(&dir.path().join("not-yet/created")).unwrap() > 0);
    }

    #[tokio::test]
    async fn a_retried_download_reopens_its_failed_setup_and_finishes_it() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let job = state
            .db
            .create_queued_download_job(crate::db::QueuedDownloadJobInput {
                repo_id: "ggerganov/whisper.cpp",
                filename: "ggml-tiny.bin",
                revision: "main",
                kind: "gguf",
                payload: Some("{}"),
                label: None,
                status: "pending",
            })
            .await
            .unwrap();
        let mut recorded = recommendations::RecommendationState::default();
        recorded.setups.push(recommendations::RecommendationSetup {
            id: "setup".into(),
            recommendation_id: "voice-tiny".into(),
            categories: vec!["voice".into()],
            status: "running".into(),
            steps: vec![recommendations::RecommendationSetupStep {
                label: "ggml-tiny.bin".into(),
                kind: "gguf".into(),
                payload: Value::Null,
                job_id: Some(job.id.clone()),
                status: "running".into(),
            }],
            error: None,
            created_at: String::new(),
            updated_at: String::new(),
        });
        recommendations::save_state(dir.path(), &recorded)
            .await
            .unwrap();

        state
            .db
            .fail_download_job(&job.id, "connection lost")
            .await
            .unwrap();
        let setups = advance_recommendation_setups(&state).await.unwrap();
        assert_eq!(setups[0].status, "failed");
        assert_eq!(setups[0].error.as_deref(), Some("connection lost"));
        // Left alone, a failed setup stays failed.
        assert_eq!(
            advance_recommendation_setups(&state).await.unwrap()[0].status,
            "failed"
        );

        state.db.requeue_download_job(&job.id).await.unwrap();
        let setups = advance_recommendation_setups(&state).await.unwrap();
        assert_eq!(setups[0].status, "running");
        assert_eq!(setups[0].error, None);

        state
            .db
            .complete_download_job(&job.id, "sha", 1)
            .await
            .unwrap();
        assert_eq!(
            advance_recommendation_setups(&state).await.unwrap()[0].status,
            "completed"
        );
        let installed = recommendations::load_state(dir.path()).installed;
        assert_eq!(installed["voice"].recommendation_id, "voice-tiny");
    }

    #[tokio::test]
    async fn a_setup_recorded_during_a_progress_save_is_kept() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let mut tasks = Vec::new();
        for index in 0..8 {
            let state = state.clone();
            tasks.push(tokio::spawn(async move {
                let _ = update_recommendation_state(
                    State(state.clone()),
                    Json(UpdateRecommendationStateRequest {
                        suppressed: None,
                        dismiss: Some(format!("offer-{index}")),
                    }),
                )
                .await;
                let _ = advance_recommendation_setups(&state).await;
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(recommendations::load_state(dir.path()).dismissed.len(), 8);
    }

    #[tokio::test]
    async fn setup_progress_follows_bytes_and_not_the_number_of_files() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let mut steps = Vec::new();
        for (name, done, total) in [("small", 100, 100), ("large", 0, 900)] {
            let job = state
                .db
                .create_download_job("owner/model", name, "main")
                .await
                .unwrap();
            state
                .db
                .update_download_job_progress(&job.id, done, Some(total))
                .await
                .unwrap();
            steps.push(recommendations::RecommendationSetupStep {
                label: name.into(),
                kind: "gguf".into(),
                payload: json!({}),
                job_id: Some(job.id),
                status: if done == total {
                    "completed"
                } else {
                    "downloading"
                }
                .into(),
            });
        }
        let mut setup = recommendations::RecommendationSetup {
            id: "one".into(),
            recommendation_id: "model".into(),
            categories: vec!["computer_use".into()],
            status: "running".into(),
            steps,
            error: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let view = setup_view(&state, &setup).await;
        assert_eq!(view["progress"]["percent"], 10.0);
        assert_eq!(view["progress"]["total_bytes"], 1000);

        // Without every size the bytes cannot be compared, so files are counted.
        setup.steps[1].job_id = None;
        let view = setup_view(&state, &setup).await;
        assert_eq!(view["progress"]["percent"], 50.0);
        assert!(view["progress"]["total_bytes"].is_null());
    }

    #[tokio::test]
    async fn a_users_own_memory_setting_decides_whether_a_turn_has_memory() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let owner = AuthContext::owner("owner");
        let ben_user = state.db.create_user("Ben", false).await.unwrap();
        let ben = AuthContext {
            user_id: ben_user.id.clone(),
            admin: false,
            owner: false,
            ..AuthContext::owner("ben")
        };
        let conversation = owner
            .store(&state)
            .create_conversation("Trip")
            .await
            .unwrap();
        let asking = |conversation_id: &str| -> ChatCompletionRequest {
            serde_json::from_value(json!({
                "model": "test",
                "messages": [],
                "brazier_memory": {
                    // Never read from a request: the host names the user.
                    "user_id": "admin",
                    "source_conversation_id": conversation_id,
                    "source_message_id": "message-1"
                }
            }))
            .unwrap()
        };

        // On by default, and the provenance of a stored conversation is kept.
        let mut request = asking(&conversation.id);
        settle_memory_turn(&state, &owner, &mut request)
            .await
            .unwrap();
        let turn = request.brazier_memory.expect("memory is on by default");
        assert_eq!(turn.user_id, "admin");
        assert_eq!(turn.source_conversation_id, Some(conversation.id.clone()));
        assert_eq!(turn.source_message_id.as_deref(), Some("message-1"));

        // A conversation this host does not hold cannot be a memory's source,
        // and neither can another user's: Ben's turn is his, without it.
        for (auth, id) in [
            (&owner, "not-stored-here"),
            (&ben, conversation.id.as_str()),
        ] {
            let mut request = asking(id);
            settle_memory_turn(&state, auth, &mut request)
                .await
                .unwrap();
            let turn = request.brazier_memory.expect("memory still applies");
            assert_eq!(turn.user_id, auth.user_id);
            assert_eq!(turn.source_conversation_id, None);
            assert_eq!(turn.source_message_id, None);
        }

        // A turn that did not ask is left without memory.
        let mut request: ChatCompletionRequest =
            serde_json::from_value(json!({ "model": "test", "messages": [] })).unwrap();
        settle_memory_turn(&state, &owner, &mut request)
            .await
            .unwrap();
        assert!(request.brazier_memory.is_none());

        // Ben turning memory off is Ben's alone.
        ben.store(&state)
            .set_preference(MEMORY_PREFERENCE_KEY, &json!({ "enabled": false }))
            .await
            .unwrap();
        let mut request = asking(&conversation.id);
        settle_memory_turn(&state, &ben, &mut request)
            .await
            .unwrap();
        assert!(request.brazier_memory.is_none());
        let mut request = asking(&conversation.id);
        settle_memory_turn(&state, &owner, &mut request)
            .await
            .unwrap();
        assert!(request.brazier_memory.is_some());

        // A turn that was agreed and then waited starts under the setting as
        // it is when it starts: the owner turning memory off takes it away.
        recheck_memory_turn(&state, &owner.user_id, &mut request).await;
        assert!(request.brazier_memory.is_some());
        let switch = |enabled: bool| {
            let store = owner.store(&state);
            async move {
                store
                    .set_preference(MEMORY_PREFERENCE_KEY, &json!({ "enabled": enabled }))
                    .await
                    .unwrap();
            }
        };
        switch(false).await;
        recheck_memory_turn(&state, &owner.user_id, &mut request).await;
        assert!(request.brazier_memory.is_none());
        switch(true).await;

        // An incognito conversation never has memory.
        let incognito = owner
            .store(&state)
            .create_conversation("Quiet")
            .await
            .unwrap();
        state
            .db
            .execute_for_tests(&format!(
                "UPDATE conversations SET incognito = 1 WHERE id = '{}'",
                incognito.id
            ))
            .await
            .unwrap();
        let mut request = asking(&incognito.id);
        settle_memory_turn(&state, &owner, &mut request)
            .await
            .unwrap();
        assert!(request.brazier_memory.is_none());
    }

    /// The memory tools of a turn work on the store of the user the host
    /// settled the turn for, and no other.
    #[tokio::test]
    async fn memory_tools_of_a_turn_reach_only_the_calling_users_memories() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let owner = AuthContext::owner("owner");
        let ben_user = state.db.create_user("Ben", false).await.unwrap();
        let ben = AuthContext {
            user_id: ben_user.id.clone(),
            admin: false,
            owner: false,
            ..AuthContext::owner("ben")
        };
        let tools_for = |auth: AuthContext| {
            let state = state.clone();
            async move {
                let mut request: ChatCompletionRequest = serde_json::from_value(json!({
                    "model": "test", "messages": [], "brazier_memory": {}
                }))
                .unwrap();
                settle_memory_turn(&state, &auth, &mut request)
                    .await
                    .unwrap();
                brazier_runtime::memory_tools::MemoryTools {
                    db: state.db.clone(),
                    turn: request.brazier_memory.expect("memory is on"),
                }
            }
        };
        let run = brazier_runtime::memory_tools::execute;

        let owners = tools_for(owner.clone()).await;
        let saved = run(
            &owners,
            "c1",
            "save_memory",
            r#"{"memory":"Owner keeps bees."}"#,
        )
        .await;
        assert!(!saved.is_error, "{}", saved.output);

        let bens = tools_for(ben.clone()).await;
        let recalled = run(&bens, "c2", "recall_memory", r#"{"query":"bees"}"#).await;
        assert_eq!(recalled.output, "No memories matched that search.");
        let saved = run(&bens, "c3", "save_memory", r#"{"memory":"Ben sails."}"#).await;
        assert!(!saved.is_error, "{}", saved.output);

        let recalled = run(&owners, "c4", "recall_memory", r#"{"query":"sails"}"#).await;
        assert_eq!(recalled.output, "No memories matched that search.");
        let texts = |memories: Vec<crate::types::Memory>| -> Vec<String> {
            memories.into_iter().map(|memory| memory.text).collect()
        };
        assert_eq!(
            texts(owner.store(&state).list_memories().await.unwrap()),
            ["Owner keeps bees."]
        );
        assert_eq!(
            texts(ben.store(&state).list_memories().await.unwrap()),
            ["Ben sails."]
        );
    }

    async fn test_state(data_dir: &std::path::Path) -> AppState {
        let http = reqwest::Client::new();
        let runtime = Runtime::new(data_dir.to_path_buf(), http.clone());
        let active_downloads = Arc::new(ActiveDownloads::new());
        let db = Database::open(&data_dir.join("brazier.sqlite"))
            .await
            .unwrap();
        runtime.attach_database(db.clone());
        let execution_location = db.execution_location().await.unwrap();
        let download_queue = DownloadQueue::spawn(
            http.clone(),
            data_dir.to_path_buf(),
            db.clone(),
            Arc::clone(&active_downloads),
            Arc::clone(&runtime),
        );
        AppState {
            db,
            runtime,
            api_keys: Vec::new(),
            desktop_api_key: None,
            local_control_key: Some("test-local-control".to_owned()),
            http,
            data_dir: data_dir.to_path_buf(),
            active_builds: Arc::new(builds::ActiveBuilds::new()),
            build_slots: Arc::new(tokio::sync::Semaphore::new(1)),
            active_downloads,
            download_queue,
            runtimes_cache: Arc::new(Mutex::new(None)),
            agent_broker: Arc::new(crate::agent_exec::AgentBroker::new()),
            agent_runs: Arc::default(),
            computer_broker: Arc::new(
                crate::computer_exec::ComputerBroker::open_at(
                    data_dir.join("computer_sessions.json"),
                    execution_location,
                )
                .await
                .unwrap(),
            ),
            gpu_queue: Arc::default(),
            video_requests: Arc::default(),
            automations: Arc::default(),
            client_requests: Arc::default(),
            pairing_codes: Arc::default(),
            model_loads: Arc::default(),
        }
    }

    #[tokio::test]
    async fn changing_models_requires_confirmation_during_another_clients_turn() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let auth = AuthContext::owner("owner");
        let own = state.gpu_queue.enter(ADMIN).await;
        let app = router(state.clone());
        for (method, path) in [
            ("POST", "/api/v1/models/prepare"),
            ("DELETE", "/api/v1/models/loaded"),
        ] {
            let (status, body) = json_request(&app, method, path, json!({"model_id":"next"})).await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
        }
        let mut headers = HeaderMap::new();
        headers.insert("x-brazier-confirm-interrupt", "true".parse().unwrap());
        let ask = async |headers: &HeaderMap| {
            check_model_change(&state, &auth, headers, Some(("next", false)))
                .await
                .is_ok()
        };
        assert!(ask(&headers).await);
        drop(own);
        assert!(ask(&HeaderMap::new()).await);
        // Another person's reply is waited for, never cut off, so there is
        // nothing to confirm.
        let _other = state.gpu_queue.enter("other").await;
        assert!(ask(&HeaderMap::new()).await);
    }

    #[tokio::test]
    async fn a_load_waiting_behind_another_user_can_be_cancelled() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let other = state.gpu_queue.enter("other").await;
        let auth = AuthContext::owner("owner");
        let mut events = prepare_in_turn(&state, &auth, "next", false).await.unwrap();
        assert!(matches!(
            events.recv().await,
            Some(Ok(StreamEvent::Load { phase, .. })) if phase == "queued"
        ));
        let app = router(state.clone());
        let cancel = "/api/v1/models/prepare?model_id=";
        let (_, body) = json_request(&app, "DELETE", &format!("{cancel}else"), json!({})).await;
        assert_eq!(body["cancelled"], false);
        let (status, body) =
            json_request(&app, "DELETE", &format!("{cancel}next"), json!({})).await;
        assert_eq!((status, &body["cancelled"]), (StatusCode::OK, &json!(true)));
        let error = events.recv().await.unwrap().err().unwrap();
        assert_eq!(error.to_string(), LOAD_CANCELLED);
        assert_eq!(state.gpu_queue.status(ADMIN).queued, 0, "its place is free");
        drop(other);
        assert_eq!(state.gpu_queue.active_user(), None);
    }

    #[tokio::test]
    async fn a_typed_code_fetches_an_invitation_that_can_be_claimed() {
        use brazier_protocol::pairing_code::{Code, Device};
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let invite = json!({"scopes":["inference"]});
        let (_, body) = json_request(&app, "POST", "/api/v1/auth/pairings", invite.clone()).await;
        assert!(body["short_code"].is_null(), "nothing serves other devices");

        let certificate = "ab".repeat(32);
        state
            .pairing_codes
            .set_launch_listener(7614, certificate.clone());
        let (status, created) = json_request(&app, "POST", "/api/v1/auth/pairings", invite).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let code = Code::parse(created["short_code"].as_str().unwrap()).unwrap();
        let exchange = async |seen: &str| {
            let (device, message) = Device::start(&code);
            let (_, reply) = json_request(
                &app,
                "POST",
                "/api/v1/auth/pairing-code/start",
                json!({"slot":code.slot(),"message":message}),
            )
            .await;
            let agreement = device
                .finish(reply["message"].as_str().unwrap(), seen)
                .unwrap();
            let (status, body) = json_request(
                &app,
                "POST",
                "/api/v1/auth/pairing-code/finish",
                json!({"exchange":reply["exchange"],"proof":agreement.device_proof()}),
            )
            .await;
            (agreement, status, body)
        };
        // More tries than a code has, from a forwarded port and through a
        // proxy: refused, and none of the code's guesses are spent.
        for (peer, proxied) in [([203, 0, 113, 7], false), ([127, 0, 0, 1], true)] {
            for path in ["start", "finish"].repeat(crate::pairing_codes::MAX_ATTEMPTS) {
                let (_, message) = Device::start(&code);
                let body = if path == "start" {
                    json!({"slot":code.slot(),"message":message})
                } else {
                    json!({"exchange":"any","proof":"00"})
                };
                let mut request = Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/auth/pairing-code/{path}"))
                    .header("content-type", "application/json")
                    .extension(ConnectInfo(SocketAddr::from((peer, 42_000))));
                if proxied {
                    request = request.header("x-forwarded-for", "203.0.113.7");
                }
                let response = app
                    .clone()
                    .oneshot(request.body(Body::from(body.to_string())).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
            }
        }

        let (_, status, body) = exchange(&"cd".repeat(32)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "pairing_code_refused");

        let (agreement, status, body) = exchange(&certificate).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            agreement
                .verify_host(body["proof"].as_str().unwrap())
                .is_ok()
        );
        let id = body["pairing_id"].as_str().unwrap();
        let (status, claimed) = json_request(
            &app,
            "POST",
            &format!("/api/v1/auth/pairings/{id}/claim"),
            json!({"code":body["code"],"client_name":"Laptop"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
        assert_eq!(claimed["client"]["name"], "Laptop");
        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/auth/pairing-code/start",
            json!({"slot":code.slot(),"message":"00"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "a claimed code is gone");
    }

    #[tokio::test]
    async fn registers_tool_generated_blob_before_indexing_its_message() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let stored = blob_store::store_bytes(
            dir.path(),
            b"\x89PNG\r\n\x1a\nfake image",
            "image/png",
            Some("generated.png"),
        )
        .await
        .unwrap();
        let content = json!([{
            "type": "brazier_blob",
            "brazier_blob": {
                "sha256": stored.sha256,
                "mime_type": "image/png",
                "name": "generated.png"
            }
        }]);

        register_message_blobs(&state, ADMIN, &content)
            .await
            .unwrap();
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Generated image")
            .await
            .unwrap();
        let message = state
            .db
            .user(ADMIN)
            .create_message(
                &conversation.id,
                CreateMessage {
                    parent_id: None,
                    role: crate::types::Role::Assistant,
                    content,
                    model: None,
                    tool_calls: None,
                    tool_call_id: None,
                    source: Some("assistant_chat".into()),
                    correlation_id: None,
                    status: None,
                    metadata: Some(json!({ "generated_media_display": true })),
                },
            )
            .await
            .unwrap();

        let messages = state
            .db
            .user(ADMIN)
            .list_messages(&conversation.id)
            .await
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id, message.id);
    }

    async fn json_request(
        app: &Router,
        method: &str,
        uri: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .header("x-brazier-local-control", "test-local-control")
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_000))))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, parsed)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_chat_install_review_stream_upgrade_and_remove() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../brazier-runtime/tests/fixtures/chat-engine");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(fixtures.join("engine.json")).unwrap()).unwrap();
        let mut request = json!({"manifest":manifest,"executable":fixtures.join("serve.py"),"models":[{"model_ref":"demo","path":dir.path()}]});
        let plan = json_request(
            &app,
            "POST",
            "/api/v1/engines/install-plan",
            request.clone(),
        )
        .await;
        assert_eq!(plan.0, StatusCode::OK, "{}", plan.1);
        let hash = &plan.1["plan_hash"];
        let mut changed = request.clone();
        changed["manifest"]["version"] = json!("2");
        assert_ne!(
            json_request(
                &app,
                "POST",
                "/api/v1/engines/install",
                json!({"request":changed,"plan_hash":hash})
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            json_request(
                &app,
                "POST",
                "/api/v1/engines/install",
                json!({"request":request,"plan_hash":hash})
            )
            .await
            .0,
            StatusCode::OK
        );
        let (_, models) = json_request(&app, "GET", "/v1/models", Value::Null).await;
        let id = "ext:fixture.chat/demo";
        assert!(
            models["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == id && m["operations"] == json!(["chat", "embeddings"]))
        );
        let (status, embeddings) = json_request(
            &app,
            "POST",
            "/v1/embeddings",
            json!({"model":id,"input":["one","two"],"dimensions":2}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{embeddings}");
        assert_eq!(embeddings["model"], id);
        assert_eq!(embeddings["data"][1]["embedding"], json!([0.25, 0.75]));
        let chat = json!({"model":id,"messages":[{"role":"user","content":"hello"}]});
        let (status, reply) =
            json_request(&app, "POST", "/v1/chat/completions", chat.clone()).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["choices"][0]["message"]["content"], "fixture reply");
        let mut stream = chat.clone();
        stream["stream"] = json!(true);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(stream.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let frames = String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(
            frames.contains("fixture reply") && frames.contains("[DONE]"),
            "{frames}"
        );
        state.runtime.unload_chat_model().await;
        request["manifest"]["version"] = json!("2");
        let (_, plan) = json_request(
            &app,
            "POST",
            "/api/v1/engines/install-plan",
            request.clone(),
        )
        .await;
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/engines/fixture.chat/upgrade",
            json!({"request":request,"plan_hash":plan["plan_hash"],"model_ref":"demo"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, previous) = json_request(
            &app,
            "POST",
            "/api/v1/engines/fixture.chat/rollback",
            json!({}),
        )
        .await;
        assert_eq!(previous["request"]["manifest"]["version"], "1");
        assert_eq!(
            json_request(&app, "DELETE", "/api/v1/engines/fixture.chat", Value::Null)
                .await
                .0,
            StatusCode::OK
        );
        assert!(
            state
                .runtime
                .models()
                .await
                .unwrap()
                .iter()
                .all(|m| m.id != id)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_binary_install_upgrade_and_rollback_survive_source_removal() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../brazier-runtime/tests/fixtures/chat-engine");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(fixtures.join("local-engine.json")).unwrap())
                .unwrap();
        let source = dir.path().join("source worker");
        let worker = std::fs::read_to_string(fixtures.join("serve.py")).unwrap();
        std::fs::write(&source, &worker).unwrap();
        let mut request = json!({"manifest":manifest,"executable":source,"models":[{"model_ref":"demo","path":dir.path()}]});
        let plan_route = "/api/v1/engines/install-plan";
        let (status, plan) = json_request(&app, "POST", plan_route, request.clone()).await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        let confirmation = json!({"request":request,"plan_hash":plan["plan_hash"]});
        let install_route = "/api/v1/engines/install";
        std::fs::write(&source, "changed").unwrap();
        assert_ne!(
            json_request(&app, "POST", install_route, confirmation.clone())
                .await
                .0,
            StatusCode::OK
        );
        std::fs::write(&source, &worker).unwrap();
        let (status, result) = json_request(&app, "POST", install_route, confirmation).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        std::fs::remove_file(&source).unwrap();
        let chat = json!({"model":"ext:fixture.local-chat/demo","messages":[{"role":"user","content":"hello"}]});
        let check_reply = |expected: &'static str| {
            let app = app.clone();
            let chat = chat.clone();
            async move {
                let (status, reply) =
                    json_request(&app, "POST", "/v1/chat/completions", chat).await;
                assert_eq!(status, StatusCode::OK, "{reply}");
                assert_eq!(reply["choices"][0]["message"]["content"], expected);
            }
        };
        check_reply("fixture reply").await;
        state.runtime.unload_chat_model().await;
        let upgrade = "/api/v1/engines/fixture.local-chat/upgrade";
        for (candidate, succeeds) in [
            ("#!/bin/sh\nexit 1\n".to_owned(), false),
            (worker.replace("fixture reply", "second version"), true),
        ] {
            std::fs::write(&source, candidate).unwrap();
            let digest = brazier_runtime::extensions::file_hash(&source).unwrap();
            request["manifest"]["version"] = json!("2");
            for platform in request["manifest"]["platforms"].as_array_mut().unwrap() {
                platform["executable_sha256"] = json!(digest);
            }
            let (status, plan) = json_request(&app, "POST", plan_route, request.clone()).await;
            assert_eq!(status, StatusCode::OK, "{plan}");
            let (status, body) = json_request(
                &app,
                "POST",
                upgrade,
                json!({"request":request,"plan_hash":plan["plan_hash"],"model_ref":"demo"}),
            )
            .await;
            assert_eq!(status == StatusCode::OK, succeeds, "{body}");
            let binaries = dir.path().join("engines/local-binaries/fixture.local-chat");
            assert_eq!(
                std::fs::read_dir(binaries).unwrap().count(),
                if succeeds { 2 } else { 1 }
            );
            std::fs::remove_file(&source).unwrap();
            check_reply(if succeeds {
                "second version"
            } else {
                "fixture reply"
            })
            .await;
            state.runtime.unload_chat_model().await;
        }
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/engines/fixture.local-chat/rollback",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        check_reply("fixture reply").await;
        state.runtime.unload_chat_model().await;
        let (status, body) = json_request(
            &app,
            "DELETE",
            "/api/v1/engines/fixture.local-chat",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            !dir.path()
                .join("engines/local-binaries/fixture.local-chat")
                .exists()
        );
    }

    #[tokio::test]
    async fn editing_an_mcp_server_without_env_keeps_its_saved_variables() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let server = |env: Option<Value>| {
            let mut body = json!({
                "id": "demo",
                "name": "Demo",
                "command": "demo-server",
                "enabled": false,
            });
            if let Some(env) = env {
                body["env"] = env;
            }
            body
        };
        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/mcp/servers",
            server(Some(json!({ "TOKEN": "secret" }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = json_request(&app, "PUT", "/api/v1/mcp/servers/demo", server(None)).await;
        assert_eq!(status, StatusCode::OK);
        let saved = mcp::load(dir.path());
        assert_eq!(
            saved
                .find("demo")
                .unwrap()
                .env
                .get("TOKEN")
                .map(String::as_str),
            Some("secret")
        );

        let (status, _) = json_request(
            &app,
            "PUT",
            "/api/v1/mcp/servers/demo",
            server(Some(json!({}))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(mcp::load(dir.path()).find("demo").unwrap().env.is_empty());

        // A remote server's token is kept but never listed, and belongs to one address.
        let servers = "/api/v1/mcp/servers";
        let remote = |url: &str, key: Value| json!({"id":"far","name":"Far","url":url,"api_key":key,"enabled":false});
        let both = json!({"id":"far","name":"Far","url":"https://a.test/mcp","command":"x"});
        let (status, _) = json_request(&app, "POST", servers, both).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let far = remote("https://a.test/mcp", json!("sesame"));
        let (status, body) = json_request(&app, "POST", servers, far).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let one = "/api/v1/mcp/servers/far";
        for (url, kept) in [("https://a.test/mcp", true), ("https://b.test/mcp", false)] {
            json_request(&app, "PUT", one, remote(url, Value::Null)).await;
            let (_, list) = get_request(&app, servers).await;
            let entries = list["data"].as_array().unwrap();
            let entry = entries.iter().find(|entry| entry["id"] == "far").unwrap();
            assert_eq!(
                (entry["url"].as_str(), entry["has_api_key"].as_bool()),
                (Some(url), Some(kept))
            );
            assert!(!list.to_string().contains("sesame"));
        }
    }

    #[tokio::test]
    async fn local_api_port_changes_require_desktop_authority() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        for peer in [[127, 0, 0, 1], [192, 168, 1, 20]] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v1/daemon/local-api")
                        .header("content-type", "application/json")
                        .extension(ConnectInfo(SocketAddr::from((peer, 42000))))
                        .body(Body::from(r#"{"port":7615}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/daemon/local-api",
            json!({"port":7615}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "requires a desktop launch");
    }

    #[tokio::test]
    async fn only_the_local_desktop_can_open_remote_access() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        for peer in [[127, 0, 0, 1], [192, 168, 1, 20]] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri("/api/v1/daemon/remote-access")
                        .header("content-type", "application/json")
                        .extension(ConnectInfo(SocketAddr::from((peer, 42_000))))
                        .body(Body::from(r#"{"enabled":true}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let (status, _) = json_request(
            &app,
            "PUT",
            "/api/v1/daemon/remote-access",
            json!({ "enabled": true }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "no controller outside a desktop launch"
        );
    }

    #[tokio::test]
    async fn remote_connection_draft_tests_without_saving() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock = Router::new().route(
            "/v1/models",
            get(|| async { Json(json!({"data":[{"id":"mock-model"}]})) }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, mock).await.unwrap();
        });
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/remote/connections/test",
            json!({
                "id":"draft-check",
                "label":"Draft",
                "base_url":format!("http://{address}"),
                "enabled":true,
                "llama_cpp_compatible":false
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["reachable"], true);
        assert_eq!(body["models"], json!(["mock-model"]));
        let (_, listed) = json_request(&app, "GET", "/api/v1/remote/connections", json!({})).await;
        assert_eq!(listed["data"], json!([]));
        server.abort();
    }

    #[tokio::test]
    async fn remote_agent_inference_checks_the_certificate_before_sending_requests() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let cert = crate::tls::load_or_create(dir.path()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener =
            crate::tls::DaemonListener::new(listener, Some(cert.acceptor), false).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let recorded = calls.clone();
        let inference = Router::new().route("/v1/models", get(|| async {
            Json(json!({"data":[{"id":"test-model"}]}))
        })).route("/v1/chat/completions", post(move || {
            let recorded = recorded.clone();
            async move {
                recorded.fetch_add(1, Ordering::Relaxed);
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Pinned\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            }
        }));
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        for (pin, success) in [(cert.sha256, true), ("00".repeat(32), false)] {
            let connection = remote::StoredConnection {
                id: "pinned".into(),
                label: "Pinned".into(),
                base_url: format!("https://{address}"),
                api_key: Some("fixture".into()),
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: Some(pin),
            };
            assert_eq!(
                remote::fetch_model_names(&state.http, &connection)
                    .await
                    .is_ok(),
                success
            );
            remote::upsert(&state.data_dir, connection).await.unwrap();
            let request = serde_json::from_value(json!({
                "model": "remote:pinned/test-model",
                "messages": [{"role":"user","content":"Hi"}],
                "stream": true,
            }))
            .unwrap();
            let mut tokens = state.runtime.generate_agent_stream(&request).await.unwrap();
            let mut saw_content = false;
            let mut saw_error = false;
            while let Some(event) = tokens.recv().await {
                match event {
                    Ok(StreamEvent::Content(content)) => saw_content |= content == "Pinned",
                    Err(_) => saw_error = true,
                    _ => {}
                }
            }
            assert_eq!(saw_content, success);
            assert_ne!(saw_error, success);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        mock.abort();
    }

    /// A keyless local request is served as the owner, so it must not get the
    /// owner's memories or the host's own tools.
    #[tokio::test]
    async fn keyless_local_requests_get_no_memory_or_server_tools() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (received, mut requests) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let inference = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data":[{"id":"plain-name"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(move |Json(request): Json<Value>| {
                    let received = received.clone();
                    async move {
                        received.send(request).unwrap();
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                        )
                    }
                }),
            );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "lab".into(),
                label: "Lab".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let controller = crate::remote_access::RemoteAccess::new(
            dir.path().into(),
            router(state.clone()),
            None,
            None,
        );
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        controller
            .configure_server(
                &state.db,
                crate::remote_access::OpenAiServer {
                    enabled: true,
                    localhost_only: true,
                    require_api_key: false,
                    port,
                    allow_insecure_remote: false,
                },
            )
            .await
            .unwrap();
        let body = json!({
            "model": "remote:lab/plain-name",
            "messages": [{"role": "user", "content": "Hi"}],
            "stream": true,
            "builtin_tools": true,
            "brazier_memory": {},
            "brazier_mode": "agent",
        });
        let tool_names = |sent: &Value| -> Vec<String> {
            sent["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|tool| tool.pointer("/function/name")?.as_str().map(str::to_owned))
                .collect()
        };
        // The app's own connection still gets memory.
        let (status, _) = json_request(
            &router(state.clone()),
            "POST",
            "/v1/chat/completions",
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let sent = requests.recv().await.unwrap();
        assert!(
            tool_names(&sent).iter().any(|name| name == "save_memory"),
            "{sent}"
        );

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .header("x-brazier-mode", "agent")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.bytes().await.unwrap();
        let sent = requests.recv().await.unwrap();
        assert_eq!(tool_names(&sent), Vec::<String>::new(), "{sent}");
        // Nor may it write into one of the owner's conversations.
        let (status, conversation) = json_request(
            &router(state.clone()),
            "POST",
            "/api/v1/conversations",
            json!({"title": "Private"}),
        )
        .await;
        assert!(status.is_success(), "{conversation}");
        let id = conversation["id"].as_str().unwrap();
        let response = client
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .header("x-brazier-conversation", id)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.bytes().await.unwrap();
        assert!(
            state
                .db
                .user(ADMIN)
                .list_messages(id)
                .await
                .unwrap()
                .is_empty()
        );
        mock.abort();
    }

    /// The Vision switch decides what a remote server is sent, whatever the
    /// client: the server itself never says whether its model can see.
    #[tokio::test]
    async fn the_vision_switch_decides_whether_a_remote_model_is_sent_images() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (received, mut requests) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let inference = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data":[{"id":"plain-name"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(move |Json(request): Json<Value>| {
                    let received = received.clone();
                    async move {
                        received.send(request).unwrap();
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Seen\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                        )
                    }
                }),
            );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "lab".into(),
                label: "Lab".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let blob = blob_store::store_bytes(
            &state.data_dir,
            b"\x89PNG\r\n\x1a\nfake",
            "image/png",
            Some("screen.png"),
        )
        .await
        .unwrap();
        // The second is not in the server's list, as when it was asleep.
        for model in ["remote:lab/plain-name", "remote:lab/unlisted"] {
            let request = serde_json::from_value(json!({
                "model": model,
                "messages": [{"role": "user", "content": [
                    {"type": "text", "text": "What is on screen?"},
                    {"type": "brazier_blob", "brazier_blob": {
                        "sha256": blob.sha256, "mime_type": "image/png", "name": "screen.png"
                    }}
                ]}],
                "stream": true,
            }))
            .unwrap();
            for (vision, seen) in [(None, false), (Some(true), true), (Some(false), false)] {
                let (status, body) = json_request(
                    &app,
                    "PUT",
                    "/api/v1/models/settings",
                    json!({"model_id": model, "profile": {
                        "kind": "text", "capability_vision": vision
                    }}),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{body}");

                let mut error = String::new();
                match state.runtime.generate_agent_stream(&request).await {
                    Ok(mut tokens) => {
                        while let Some(event) = tokens.recv().await {
                            if let Err(failure) = event {
                                error = format!("{failure:#}");
                            }
                        }
                    }
                    Err(failure) => error = format!("{failure:#}"),
                }
                if seen {
                    assert_eq!(error, "", "{model} {vision:?}");
                    let sent = requests.try_recv().expect("the server was asked");
                    let part = &sent["messages"][0]["content"][1];
                    assert_eq!(part["type"], "image_url", "{sent}");
                    assert!(
                        part["image_url"]["url"]
                            .as_str()
                            .unwrap()
                            .starts_with("data:image/png;base64,")
                    );
                } else {
                    assert!(error.contains("turn on Vision"), "{vision:?}: {error}");
                    assert!(!error.contains("mmproj"), "{error}");
                    assert!(requests.try_recv().is_err(), "nothing may be sent");
                }
            }
        }
        mock.abort();
    }

    #[tokio::test]
    async fn capability_overrides_reach_every_client_and_keep_what_was_detected() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock = Router::new().route(
            "/v1/models",
            get(|| async { Json(json!({"data":[{"id":"plain-name"}]})) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        remote::upsert(
            dir.path(),
            remote::StoredConnection {
                id: "lab".into(),
                label: "Lab".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let id = "remote:lab/plain-name";
        let listed = async || {
            let (_, body) = json_request(&app, "GET", "/v1/models", json!({})).await;
            body["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|model| model["id"] == id)
                .unwrap()["capabilities"]
                .clone()
        };
        let detected = listed().await;
        assert_eq!(detected["input_modalities"], json!(["text"]));

        json_request(
            &app,
            "PUT",
            "/api/v1/models/settings",
            json!({"model_id": id, "profile": {
                "kind": "text",
                "capability_vision": true,
                "capability_reasoning": true,
                "capability_tools": false,
                "capability_computer_use": true
            }}),
        )
        .await;
        let overridden = listed().await;
        assert_eq!(overridden["input_modalities"], json!(["text", "image"]));
        assert_eq!(overridden["reasoning"], true);
        assert_eq!(overridden["reasoning_modes"], json!(["off", "on"]));
        assert_eq!(overridden["tools"], false);
        assert_eq!(overridden["computer_use"], true);
        let (_, settings) = json_request(&app, "GET", "/api/v1/models/settings", json!({})).await;
        assert_eq!(settings["detected_capabilities"][id], detected);

        json_request(
            &app,
            "POST",
            "/api/v1/models/settings/reset",
            json!({"model_id": id}),
        )
        .await;
        assert_eq!(listed().await, detected);
        server.abort();
    }

    #[tokio::test]
    async fn daemon_agent_run_waits_for_a_decision_and_replays_events() {
        exercise_daemon_agent_approval(false).await;
    }

    #[tokio::test]
    async fn daemon_shutdown_releases_a_run_waiting_for_approval() {
        exercise_daemon_agent_approval(true).await;
    }

    async fn exercise_daemon_agent_approval(shutdown: bool) {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post(|Json(request): Json<Value>| async move {
                let delta = if request["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool") {
                    assert_eq!(request["messages"].as_array().unwrap().last().unwrap()["content"], "The user denied this action.");
                    json!({"content":"The file was not written."})
                } else {
                    assert!(request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "bash"));
                    json!({"tool_calls":[{
                        "index":0,"id":"call-bash","type":"function",
                        "function":{"name":"bash","arguments":"{\"command\":\"printf hi > hello.txt\"}"}
                    }]})
                };
                let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}/v1"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": remote::model_id("test", "dummy"),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{session_id}/runs");
        let run = format!("{runs}/client-run");
        let (status, started) = json_request(
            &app,
            "POST",
            &runs,
            json!({"runId":"client-run","text":"Write a file"}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let held = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (status, current) = get_request(&app, &run).await;
                assert_eq!(status, StatusCode::OK, "{current}");
                assert_ne!(current["status"], "failed", "{current}");
                if current["status"] == "awaiting-approval" {
                    break current;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            json_request(&app, "POST", &runs, json!({"text":"Another prompt"}))
                .await
                .0,
            StatusCode::CONFLICT
        );
        let approval = held["approvalId"].as_str().unwrap();
        assert_eq!(
            json_request(
                &app,
                "POST",
                &format!("/api/v1/agent/sessions/{session_id}/cancel?legacy_only=true"),
                json!({}),
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let (_, pending) = get_request(&app, &format!("/api/v1/agent/approvals/{approval}")).await;
        assert!(!workspace.path().join("hello.txt").exists());
        if shutdown {
            // Subscribe to the event stream before triggering shutdown so the
            // terminal `run-cancelled` event cannot race ahead of the reader.
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("{run}/events"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let (_, collected) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(state.agent_runs.shutdown(), async {
                    response.into_body().collect().await.unwrap().to_bytes()
                })
            })
            .await
            .unwrap();
            let sse = std::str::from_utf8(&collected).unwrap();
            let events: Vec<_> = sse
                .lines()
                .filter_map(|line| line.strip_prefix("event: "))
                .collect();
            assert_eq!(events.last(), Some(&"run-cancelled"), "{sse}");
            assert_eq!(
                events.iter().filter(|&&e| e == "run-cancelled").count(),
                1,
                "{sse}"
            );
            let (_, expired) =
                get_request(&app, &format!("/api/v1/agent/approvals/{approval}")).await;
            assert_eq!(expired["status"], "expired");
            assert!(!workspace.path().join("hello.txt").exists());
            mock.abort();
            return;
        }
        let (status, response) = json_request(
            &app,
            "POST",
            &format!("{run}/approvals/{approval}"),
            json!({
                "decision":"deny", "scope":"once",
                "expected_execution_location":pending["execution_location"],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let sse = tokio::time::timeout(Duration::from_secs(5), async {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("{run}/events?after=9"))
                        .header("Last-Event-ID", "2")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            String::from_utf8(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .to_vec(),
            )
            .unwrap()
        })
        .await
        .unwrap();
        assert!(!sse.contains("event: run-started"), "{sse}");
        assert!(sse.contains("id: 3\n"), "{sse}");
        for kind in [
            "approval-required",
            "approval-resolved",
            "tool-failed",
            "text-delta",
            "run-completed",
        ] {
            assert!(sse.contains(&format!("event: {kind}")), "{sse}");
        }
        assert!(!workspace.path().join("hello.txt").exists());
        mock.abort();
    }

    /// A remote model that gives these replies in order, as (delta, finish
    /// reason), then repeats the last one. Returns the requests it saw.
    async fn scripted_model(
        state: &AppState,
        replies: Vec<(Value, &'static str)>,
    ) -> Arc<std::sync::Mutex<Vec<Value>>> {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let requests = Arc::clone(&seen);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(request): Json<Value>| {
                let turn = {
                    let mut seen = requests.lock().unwrap();
                    seen.push(request.clone());
                    seen.len() - 1
                };
                let (delta, reason) = replies[turn.min(replies.len() - 1)].clone();
                async move {
                    let usage = json!({"prompt_tokens": 11, "completion_tokens": 5});
                    if request["stream"] != true {
                        let choice = json!({"index":0,"message":delta,"finish_reason":reason});
                        return Json(json!({"choices":[choice],"usage":usage})).into_response();
                    }
                    let choice = json!({"index":0,"delta":delta,"finish_reason":reason});
                    let chunk = json!({"choices":[choice],"usage":usage});
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                        .into_response()
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}/v1"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        seen
    }

    /// Run one agent prompt against scripted replies: the finished run, and
    /// the requests the model was sent.
    async fn scripted_run(replies: Vec<(Value, &'static str)>) -> (Value, Vec<Value>) {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let seen = scripted_model(&state, replies).await;
        let app = router(state);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": remote::model_id("test", "dummy"),
            }),
        )
        .await;
        let runs = format!(
            "/api/v1/agent/sessions/{}/runs",
            session["id"].as_str().unwrap()
        );
        let prompt = json!({"runId":"scripted","text":"Fix the bug"});
        let (status, started) = json_request(&app, "POST", &runs, prompt).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let finished = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (_, run) = get_request(&app, &format!("{runs}/scripted")).await;
                if matches!(run["status"].as_str(), Some("completed" | "failed")) {
                    break run;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let seen = seen.lock().unwrap().clone();
        (finished, seen)
    }

    async fn finished_run(app: &Router, session: &str, id: &str, text: &str) -> Value {
        let path = format!("/api/v1/agent/sessions/{session}/runs");
        let (status, run) = json_request(app, "POST", &path, json!({"runId":id,"text":text})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let (_, run) = get_request(app, &format!("{path}/{id}")).await;
                if !matches!(run["status"].as_str(), Some("running" | "queued")) {
                    return run;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn heavy_turns_plan_run_hooks_follow_rules_and_can_be_undone() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let folder = workspace.path();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(folder)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "-q"]);
        std::fs::create_dir(folder.join("sub")).unwrap();
        std::fs::write(folder.join("sub/AGENTS.md"), "Nested rule.").unwrap();
        std::fs::write(folder.join("sub/a.txt"), "old\n").unwrap();
        git(&["add", "-A"]);
        std::fs::write(dir.path().join("AGENTS.md"), "House rule.").unwrap();
        let state = test_state(dir.path()).await;
        let call = |id: &str, name: &str, arguments: Value| {
            (
                json!({"tool_calls":[{"index":0,"id":id,"type":"function",
                    "function":{"name":name,"arguments":arguments.to_string()}}]}),
                "tool_calls",
            )
        };
        let say = |text: &str| (json!({"content":text}), "stop");
        let write = json!({"path":"sub/a.txt","content":"new\n"});
        let seen = scripted_model(
            &state,
            vec![
                call("p1", "write", write.clone()),
                say("The plan."),
                call("w1", "write", write),
                call("b1", "bash", json!({"command":"true; git push"})),
                call("b2", "bash", json!({"command":"echo blocked-by-hook"})),
                say("Done."),
            ],
        )
        .await;
        let app = router(state);
        let settings = |rules: &str, hooks: &str| json!({"default_runtime_id":"light","command_rules":rules,"hooks":hooks});
        let preferences = "/api/v1/preferences/agent";
        for bad in [settings("forbid x", ""), settings("", "sometimes: x")] {
            let (status, _) = json_request(&app, "PUT", preferences, bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        let hooks = "after write: echo formatted\nbefore bash: ! grep -q blocked-by-hook";
        let (status, _) =
            json_request(&app, "PUT", preferences, settings("deny git push", hooks)).await;
        assert_eq!(status, StatusCode::OK);
        // A client that knows nothing of these settings leaves them alone.
        let old = json!({"default_runtime_id":"light"});
        json_request(&app, "PUT", preferences, old).await;
        let (_, saved) = get_request(&app, preferences).await;
        assert_eq!(saved["hooks"], hooks);

        let create = |runtime: &str| {
            json!({
                "workspace_path": folder.display().to_string(),
                "runtime_id": runtime,
                "model": remote::model_id("test", "dummy"),
                "permission_mode": "skip-permissions",
                "permission_settings": {"auto_approve_host_actions": true},
                "confirm_elevated_permissions": true,
            })
        };
        let sessions = "/api/v1/agent/sessions";
        let (_, light) = json_request(&app, "POST", sessions, create("light")).await;
        let light = format!("{sessions}/{}/runs", light["id"].as_str().unwrap());
        let (status, _) = json_request(&app, "POST", &light, json!({"text":"/plan it"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, session) = json_request(&app, "POST", sessions, create("heavy")).await;
        let id = session["id"].as_str().unwrap();
        let path = format!("{sessions}/{id}");
        let read = || std::fs::read_to_string(folder.join("sub/a.txt")).unwrap();

        let run = finished_run(&app, id, "plan", "/plan Change a.txt").await;
        assert_eq!(run["status"], "completed", "{run}");
        assert_eq!(read(), "old\n");
        let (status, _) = json_request(&app, "POST", &format!("{path}/undo"), json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT);

        let run = finished_run(&app, id, "work", "Go ahead").await;
        assert_eq!(run["status"], "completed", "{run}");
        assert_eq!(read(), "new\n");
        {
            let seen = seen.lock().unwrap();
            let tools = |request: &Value| -> Vec<String> {
                let tools = request["tools"].as_array().unwrap().iter();
                tools
                    .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
                    .collect()
            };
            assert!(
                !tools(&seen[0])
                    .iter()
                    .any(|name| name == "write" || name == "bash")
            );
            assert!(tools(&seen[0]).iter().any(|name| name == "read"));
            assert!(tools(&seen[2]).iter().any(|name| name == "write"));
            let system = |request: &Value| request["messages"][0]["content"].to_string();
            assert!(system(&seen[0]).contains("started this turn with /plan"));
            assert!(!system(&seen[2]).contains("started this turn with /plan"));
            assert!(system(&seen[2]).contains("House rule."));
        }
        let (_, detail) = get_request(&app, &path).await;
        let messages = detail["messages"].to_string();
        for expected in [
            "formatted",
            "Nested rule.",
            "`deny git push`",
            "Hook `! grep",
        ] {
            assert!(messages.contains(expected), "{expected}: {messages}");
        }

        let (status, undone) = json_request(&app, "POST", &format!("{path}/undo"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{undone}");
        assert_eq!(undone["changed_paths"], json!(["sub/a.txt"]));
        assert_eq!(read(), "old\n");
        json_request(&app, "POST", &format!("{path}/redo"), json!({})).await;
        assert_eq!(read(), "new\n");
        std::fs::write(folder.join("sub/a.txt"), "mine\n").unwrap();
        let (status, _) = json_request(&app, "POST", &format!("{path}/undo"), json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(read(), "mine\n");
        // A refused step can be tried again.
        std::fs::write(folder.join("sub/a.txt"), "new\n").unwrap();
        json_request(&app, "POST", &format!("{path}/undo"), json!({})).await;
        assert_eq!(read(), "old\n");
    }

    // The agent's file tools refuse to write on Windows, so no edit starts a check.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_workspace_check_sends_the_agent_back_to_work() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let write = |id: &str, content: &str| {
            let arguments = json!({"path":"done.txt","content":content}).to_string();
            (
                json!({"tool_calls":[{"index":0,"id":id,"type":"function",
                    "function":{"name":"write","arguments":arguments}}]}),
                "tool_calls",
            )
        };
        let seen = scripted_model(
            &state,
            vec![
                write("w1", "no"),
                (json!({"content":"Done."}), "stop"),
                write("w2", "yes"),
                (json!({"content":"Fixed."}), "stop"),
            ],
        )
        .await;
        let app = router(state);
        let folder = workspace.path().display().to_string();
        let (status, saved) = json_request(
            &app,
            "PUT",
            "/api/v1/agent/workspaces/check",
            json!({"workspace_path":folder,"command":" echo checked; grep -q yes done.txt "}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": folder,
                "model": remote::model_id("test", "dummy"),
                "permission_mode": "skip-permissions",
                "permission_settings": {"auto_approve_host_actions": true},
                "confirm_elevated_permissions": true,
            }),
        )
        .await;
        let path = format!("/api/v1/agent/sessions/{}", session["id"].as_str().unwrap());
        let prompt = json!({"runId":"checked","text":"Finish it"});
        json_request(&app, "POST", &format!("{path}/runs"), prompt).await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let (_, run) = get_request(&app, &format!("{path}/runs/checked")).await;
                assert_ne!(run["status"], "failed", "{run}");
                if run["status"] == "completed" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 4);
        let (_, detail) = get_request(&app, &path).await;
        let messages = detail["messages"].to_string();
        assert!(messages.contains("did not pass:\\nchecked"), "{messages}");
        assert!(messages.contains("Fixed.") && !messages.contains("when it last ran"));

        // A fork keeps the transcript and settings, and whole tool exchanges.
        let fork = format!("{path}/fork");
        let (status, copy) = json_request(&app, "POST", &fork, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{copy}");
        assert_ne!(copy["id"], session["id"]);
        assert_eq!(copy["workspace_path"], session["workspace_path"]);
        assert_eq!(copy["permission_mode"], session["permission_mode"]);
        let payloads = |detail: &Value| {
            let messages = detail["messages"].as_array().unwrap().iter();
            messages
                .map(|message| message["payload"].clone())
                .collect::<Vec<_>>()
        };
        let copied = format!("/api/v1/agent/sessions/{}", copy["id"].as_str().unwrap());
        let (_, whole) = get_request(&app, &copied).await;
        assert_eq!(payloads(&whole), payloads(&detail));
        let call = detail["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["payload"]["toolCalls"].is_array())
            .unwrap();
        let (_, copy) = json_request(&app, "POST", &fork, json!({"message_id":call["id"]})).await;
        let copied = format!("/api/v1/agent/sessions/{}", copy["id"].as_str().unwrap());
        let (_, part) = get_request(&app, &copied).await;
        assert_eq!(payloads(&part), payloads(&detail)[..3]);
        let (status, _) = json_request(&app, "POST", &fork, json!({"message_id":"nope"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn skills_are_managed_and_loaded_by_an_agent() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let seen = scripted_model(
            &state,
            vec![
                (
                    json!({"tool_calls":[{"index":0,"id":"skill-1","type":"function",
                        "function":{"name":"skill","arguments":"{\"name\":\"brazier-test\"}"}}]}),
                    "tool_calls",
                ),
                (json!({"content":"Done."}), "stop"),
            ],
        )
        .await;
        let app = router(state);
        let skill = json!({"id":"brazier-test","description":"Writes haiku","instructions":"Count syllables."});
        let (status, body) = json_request(&app, "POST", "/api/v1/skills", skill.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _) = json_request(&app, "POST", "/api/v1/skills", skill).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let one = "/api/v1/skills/brazier-test";
        json_request(
            &app,
            "PUT",
            one,
            json!({"description":"Writes short haiku"}),
        )
        .await;
        let listed = async |app: &Router| {
            let (_, list) = get_request(app, "/api/v1/skills").await;
            list["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|skill| skill["id"] == "brazier-test")
                .cloned()
        };
        let saved = listed(&app).await.unwrap();
        assert_eq!(saved["description"], "Writes short haiku");
        assert_eq!(
            saved["instructions"].as_str().unwrap().trim(),
            "Count syllables."
        );

        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": remote::model_id("test", "dummy"),
            }),
        )
        .await;
        let path = format!("/api/v1/agent/sessions/{}", session["id"].as_str().unwrap());
        let prompt = json!({"runId":"skilled","text":"Write a haiku"});
        json_request(&app, "POST", &format!("{path}/runs"), prompt).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while get_request(&app, &format!("{path}/runs/skilled")).await.1["status"]
                != "completed"
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let requests = json!(*seen.lock().unwrap()).to_string();
        assert!(requests.contains("- brazier-test: Writes short haiku"));
        assert!(requests.contains("Count syllables."));

        json_request(&app, "PUT", one, json!({"enabled":false})).await;
        let (_, prompt) = get_request(&app, &format!("{path}/prompt")).await;
        assert!(!prompt.to_string().contains("brazier-test"));
        let (status, _) = json_request(&app, "DELETE", one, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert!(listed(&app).await.is_none());
    }

    #[tokio::test]
    async fn a_running_agent_asks_the_user_and_takes_new_guidance() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let arguments = r#"{"question":"Which port?","options":["8080","9090"]}"#;
        let seen = scripted_model(
            &state,
            vec![
                (
                    json!({"tool_calls":[{"index":0,"id":"ask-1","type":"function",
                        "function":{"name":"ask_user","arguments":arguments}}]}),
                    "tool_calls",
                ),
                (json!({"content":"Done."}), "stop"),
            ],
        )
        .await;
        let app = router(state);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": remote::model_id("test", "dummy"),
            }),
        )
        .await;
        let path = format!("/api/v1/agent/sessions/{}", session["id"].as_str().unwrap());
        let run = format!("{path}/runs/asking");
        let prompt = json!({"runId":"asking","text":"Start the server"});
        json_request(&app, "POST", &format!("{path}/runs"), prompt).await;
        let question = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (_, detail) = get_request(&app, &path).await;
                if detail["pending_question"].is_object() {
                    break detail["pending_question"].clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(question["question"], "Which port?");
        assert_eq!(question["options"], json!(["8080", "9090"]));
        assert_eq!(question["runId"], "asking");

        let steer = format!("{run}/steer");
        let guidance = json!({"id":"s1","text":"Also enable TLS"});
        for _ in 0..2 {
            let (status, body) = json_request(&app, "POST", &steer, guidance.clone()).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        }
        let goal = json!({"id":"s2","text":"/goal ship it"});
        let (status, _) = json_request(&app, "POST", &steer, goal).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let other = format!("{run}/questions/other");
        let (status, _) = json_request(&app, "POST", &other, json!({"answer":"8080"})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let answer = format!("{run}/questions/ask-1");
        let (status, _) = json_request(&app, "POST", &answer, json!({"answer":"9090"})).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (_, current) = get_request(&app, &run).await;
                assert_ne!(current["status"], "failed", "{current}");
                if current["status"] == "completed" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let (status, _) =
            json_request(&app, "POST", &steer, json!({"id":"s3","text":"Too late"})).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Sending the same message again as a run does not deliver it twice.
        let again = json!({"runId":"s1","text":"Also enable TLS"});
        let (status, body) = json_request(&app, "POST", &format!("{path}/runs"), again).await;
        assert_eq!((status, &body["id"]), (StatusCode::OK, &json!("asking")));

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        let resent = seen[1]["messages"].to_string();
        assert!(resent.contains("The user answered: 9090"), "{resent}");
        assert_eq!(resent.matches("Also enable TLS").count(), 1, "{resent}");
        let (_, detail) = get_request(&app, &path).await;
        let messages = detail["messages"].as_array().unwrap();
        assert!(messages.iter().any(|m| m["payload"]["steerId"] == "s1"));
        assert!(detail["pending_question"].is_null());
    }

    #[tokio::test]
    async fn an_empty_agent_turn_is_asked_to_continue() {
        let (run, seen) = scripted_run(vec![
            (json!({"content":""}), "stop"),
            (json!({"content":"Fixed it."}), "stop"),
        ])
        .await;
        assert_eq!(run["status"], "completed", "{run}");
        assert_eq!(seen.len(), 2);
        assert!(
            seen[1]["messages"]
                .to_string()
                .contains("no reply and no tool call")
        );
    }

    #[tokio::test]
    async fn an_agent_run_that_never_answers_is_not_completed() {
        let (run, seen) = scripted_run(vec![(json!({"content":""}), "stop")]).await;
        assert_eq!(run["status"], "failed", "{run}");
        assert!(run.to_string().contains("may be unfinished"), "{run}");
        assert_eq!(seen.len(), 3);
    }

    #[tokio::test]
    async fn an_agent_turn_cut_off_at_the_token_limit_continues() {
        let (run, seen) = scripted_run(vec![
            (json!({"content":"The first half"}), "length"),
            (json!({"content":"and the rest."}), "stop"),
        ])
        .await;
        assert_eq!(run["status"], "completed", "{run}");
        assert_eq!(seen.len(), 2);
        let resent = seen[1]["messages"].to_string();
        assert!(resent.contains("The first half"), "{resent}");
        assert!(resent.contains("cut off"), "{resent}");
    }

    #[tokio::test]
    async fn an_unreadable_tool_call_is_told_what_the_tool_needs() {
        let call = json!({"tool_calls":[{
            "index":0,"id":"call-1","type":"function",
            "function":{"name":"bash","arguments":"{\"command\": "}
        }]});
        let (run, seen) = scripted_run(vec![
            (call, "tool_calls"),
            (json!({"content":"Done."}), "stop"),
        ])
        .await;
        assert_eq!(run["status"], "completed", "{run}");
        let result = seen[1]["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
        assert!(result.contains("Required fields: `command`"), "{result}");
    }

    #[tokio::test]
    async fn chat_completions_report_why_and_how_much() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        scripted_model(&state, vec![(json!({"content":"Cut"}), "length")]).await;
        let app = router(state);
        let request = json!({
            "model": remote::model_id("test", "dummy"),
            "messages": [{"role":"user","content":"Hi"}],
        });
        let (status, body) =
            json_request(&app, "POST", "/v1/chat/completions", request.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["choices"][0]["finish_reason"], "length");
        assert_eq!(body["usage"]["prompt_tokens"], 11);
        assert_eq!(body["usage"]["completion_tokens"], 5);
        assert_eq!(body["usage"]["total_tokens"], 16);

        for include_usage in [true, false] {
            let mut request = request.clone();
            request["stream"] = json!(true);
            request["stream_options"] = json!({"include_usage": include_usage});
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/chat/completions")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(request.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let chunks: Vec<Value> = std::str::from_utf8(&bytes)
                .unwrap()
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter_map(|data| serde_json::from_str(data).ok())
                .collect();
            let reasons: Vec<_> = chunks
                .iter()
                .filter_map(|chunk| chunk["choices"][0]["finish_reason"].as_str())
                .collect();
            assert_eq!(reasons, ["length"]);
            let last = chunks.last().unwrap();
            assert_eq!(last["usage"]["total_tokens"] == 16, include_usage, "{last}");
        }
    }

    #[tokio::test]
    async fn requests_that_cannot_work_say_why() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let hello = json!([{"role":"user","content":"Hi"}]);
        for (path, body, expected, message) in [
            (
                "/v1/chat/completions",
                json!({"model":"nope","messages":hello}),
                StatusCode::NOT_FOUND,
                "nope",
            ),
            (
                "/v1/chat/completions",
                json!({"model":"nope","messages":[]}),
                StatusCode::BAD_REQUEST,
                "messages",
            ),
            (
                "/v1/responses",
                json!({"model":"nope","input":[]}),
                StatusCode::BAD_REQUEST,
                "input",
            ),
            (
                "/api/v1/generate/image",
                json!({"model_id":"m","prompt":" "}),
                StatusCode::BAD_REQUEST,
                "prompt",
            ),
            (
                "/api/v1/generate/image",
                json!({"model_id":"m","prompt":"p","width":7}),
                StatusCode::BAD_REQUEST,
                "width",
            ),
        ] {
            let (status, body) = json_request(&app, "POST", path, body).await;
            assert_eq!(status, expected, "{path}: {body}");
            let error = body["error"]["message"].as_str().unwrap();
            assert!(error.contains(message), "{path}: {error}");
        }
    }

    #[tokio::test]
    async fn approve_for_me_runs_sandboxed_commands_without_review() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        if !state.agent_broker.capabilities().isolated {
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post(|Json(request): Json<Value>| async move {
                let messages = request["messages"].as_array().unwrap();
                let review = messages.iter().any(|message| {
                    message["role"] == "system"
                        && message["content"]
                            .as_str()
                            .is_some_and(|text| text.contains("You review actions that an AI coding agent"))
                });
                assert!(!review, "sandboxed commands should not reach the reviewer");
                let delta = if messages.iter().any(|message| message["role"] == "tool") {
                    json!({"content":"The file was written."})
                } else {
                    assert!(request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "bash"));
                    json!({"tool_calls":[{
                        "index":0,"id":"call-bash","type":"function",
                        "function":{"name":"bash","arguments":"{\"command\":\"printf hi > hello.txt\"}"}
                    }]})
                };
                let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                )
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}/v1"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": remote::model_id("test", "dummy"),
                "permission_mode": "approve-for-me"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{session_id}/runs");
        let run = format!("{runs}/review-run");
        let (status, started) = json_request(
            &app,
            "POST",
            &runs,
            json!({"runId":"review-run","text":"Write hello.txt"}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let completed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (status, current) = get_request(&app, &run).await;
                assert_eq!(status, StatusCode::OK, "{current}");
                assert_ne!(current["status"], "failed", "{current}");
                if current["status"] == "completed" {
                    break current;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(completed["status"], "completed");
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("hello.txt")).unwrap(),
            "hi"
        );
        let (_, executions) = get_request(
            &app,
            &format!("/api/v1/agent/sessions/{session_id}/tool-executions"),
        )
        .await;
        let executions = executions["data"].as_array().unwrap();
        assert_eq!(executions.len(), 1, "{executions:?}");
        assert!(executions[0]["approval_id"].is_null());
        mock.abort();
    }

    /// Git settings a sandboxed command leaves for the user's own Git reach
    /// the run's event stream as a `tool-warning`, and the model's tool output.
    #[tokio::test]
    async fn git_settings_a_command_leaves_become_a_tool_warning() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        if !state.agent_broker.capabilities().isolated {
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post(|Json(request): Json<Value>| async move {
                let messages = request["messages"].as_array().unwrap();
                let delta = match messages.iter().find(|message| message["role"] == "tool") {
                    Some(tool) => {
                        assert!(
                            tool["content"]
                                .as_str()
                                .is_some_and(|text| text.contains("sub/.git/config sets core.fsmonitor")),
                            "{tool}"
                        );
                        json!({"content":"Done."})
                    }
                    None => json!({"tool_calls":[{
                        "index":0,"id":"call-bash","type":"function",
                        "function":{"name":"bash","arguments":
                            "{\"command\":\"git init -q sub && git -C sub config core.fsmonitor x\"}"}
                    }]}),
                };
                let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                )
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}/v1"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": remote::model_id("test", "dummy"),
                "permission_mode": "approve-for-me"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{session_id}/runs");
        let (status, started) = json_request(
            &app,
            "POST",
            &runs,
            json!({"runId":"warn-run","text":"Make a nested repository"}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let events = tokio::time::timeout(Duration::from_secs(10), async {
            let response = app
                .oneshot(
                    Request::builder()
                        .uri(format!("{runs}/warn-run/events"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            response.into_body().collect().await.unwrap().to_bytes()
        })
        .await
        .unwrap();
        let events = std::str::from_utf8(&events).unwrap();
        assert!(events.contains("event: run-completed"), "{events}");
        assert_eq!(events.matches("event: tool-warning").count(), 1, "{events}");
        let warning = events
            .lines()
            .skip_while(|line| *line != "event: tool-warning")
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        let warning: Value = serde_json::from_str(warning).unwrap();
        assert_eq!(warning["toolCallId"], "call-bash");
        assert!(
            warning["message"]
                .as_str()
                .is_some_and(|message| message.contains("sub/.git/config sets core.fsmonitor = x")),
            "{warning}"
        );
        mock.abort();
    }

    #[tokio::test]
    async fn approve_for_me_shows_the_review_and_lets_the_user_decide_first() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let inner = workspace.path().join("inside");
        std::fs::create_dir(&inner).unwrap();
        std::fs::write(workspace.path().join("user-wins.txt"), "fixture-data").unwrap();
        let review_started = Arc::new(tokio::sync::Notify::new());
        let release_review = Arc::new(tokio::sync::Notify::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post({
                let review_started = review_started.clone();
                let release_review = release_review.clone();
                move |Json(request): Json<Value>| {
                    let review_started = review_started.clone();
                    let release_review = release_review.clone();
                    async move {
                        let messages = request["messages"].as_array().unwrap();
                        let review = messages.iter().any(|message| {
                            message["role"] == "system"
                                && message["content"]
                                    .as_str()
                                    .is_some_and(|text| text.contains("You review actions"))
                        });
                        let chunk = if review {
                            review_started.notify_one();
                            release_review.notified().await;
                            json!({"choices":[{"index":0,"delta":{"content":"{\"decision\":\"approve\",\"reason\":\"In scope.\"}"},"finish_reason":"stop"}]})
                        } else {
                            let delta = if let Some(result) = messages.iter().find(|message| message["role"] == "tool") {
                                assert!(result["content"].as_str().unwrap().contains("fixture-data"));
                                json!({"content":"The file was read."})
                            } else {
                                json!({"tool_calls":[{
                                    "index":0,"id":"call-bash","type":"function",
                                    "function":{"name":"read","arguments":json!({"path":"../user-wins.txt"}).to_string()}
                                }]})
                            };
                            let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
                            json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]})
                        };
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                        )
                    }
                }
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}/v1"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": inner.display().to_string(),
                "model": remote::model_id("test", "dummy"),
                "permission_mode": "approve-for-me"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{session_id}/runs");
        let run = format!("{runs}/user-wins");
        let (status, started) = json_request(
            &app,
            "POST",
            &runs,
            json!({"runId":"user-wins","text":"Read ../user-wins.txt"}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        tokio::time::timeout(Duration::from_secs(5), review_started.notified())
            .await
            .expect("reviewer started");

        // While the reviewer is still evaluating, the held approval is visible
        // and the run is awaiting a decision that the user may supply first.
        let (_, pending) = get_request(
            &app,
            &format!("/api/v1/agent/sessions/{session_id}/approvals"),
        )
        .await;
        let pending = pending["data"].as_array().unwrap();
        assert_eq!(pending.len(), 1, "{pending:?}");
        let approval_id = pending[0]["id"].as_str().unwrap();
        let (_, current) = get_request(&app, &run).await;
        assert_eq!(current["status"], "awaiting-approval", "{current}");
        let events = state.db.agent_run_events("user-wins", 0).await.unwrap();
        let kinds: Vec<&str> = events
            .iter()
            .filter_map(|event| event["type"].as_str())
            .collect();
        let required = kinds
            .iter()
            .position(|kind| *kind == "approval-required")
            .expect("approval-required");
        let started = kinds
            .iter()
            .position(|kind| *kind == "approval-reviewed")
            .expect("approval-reviewed");
        assert!(required < started, "{kinds:?}");
        assert_eq!(events[started]["phase"], "started");

        let (status, decided) = json_request(
            &app,
            "POST",
            &format!("{run}/approvals/{approval_id}"),
            json!({
                "decision":"approve",
                "scope":"once",
                "expected_execution_location": pending[0]["execution_location"],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{decided}");
        assert_eq!(decided["status"], "approved");
        let completed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (_, current) = get_request(&app, &run).await;
                assert_ne!(current["status"], "failed", "{current}");
                if current["status"] == "completed" {
                    break current;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("user decision releases the run promptly");
        assert_eq!(completed["status"], "completed");
        assert_eq!(pending[0]["environment"], "host");
        let events = state.db.agent_run_events("user-wins", 0).await.unwrap();
        let reviewed = events
            .iter()
            .filter(|event| event["type"] == "approval-reviewed")
            .collect::<Vec<_>>();
        assert_eq!(reviewed.len(), 1, "{reviewed:?}");
        assert_eq!(reviewed[0]["phase"], "started");
        let resolved = events
            .iter()
            .find(|event| event["type"] == "approval-resolved")
            .expect("approval-resolved");
        assert_eq!(resolved["status"], "approved");
        assert_eq!(resolved["decidedBy"], "user");
        assert_eq!(resolved["autoApproved"], false);
        release_review.notify_waiters();
        mock.abort();
    }

    #[tokio::test]
    async fn approve_for_me_declines_without_waiting_for_an_absent_user() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let inner = workspace.path().join("inside");
        std::fs::create_dir(&inner).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post(|Json(request): Json<Value>| async move {
                let messages = request["messages"].as_array().unwrap();
                let review = messages.iter().any(|message| {
                    message["role"] == "system"
                        && message["content"]
                            .as_str()
                            .is_some_and(|text| text.contains("You review actions"))
                });
                let delta = if review {
                    json!({"content":"{\"decision\":\"ask_user\",\"reason\":\"Not in the user's instructions.\"}"})
                } else if let Some(tool) = messages.iter().find(|message| message["role"] == "tool") {
                    let output = tool["content"].as_str().unwrap_or_default();
                    assert!(
                        output.contains("Approve for me declined this action: Not in the user's instructions."),
                        "{output}"
                    );
                    assert!(output.contains("Do not retry"), "{output}");
                    json!({"content":"I could not write the file because the reviewer declined it."})
                } else {
                    json!({"tool_calls":[{
                        "index":0,"id":"call-bash","type":"function",
                        "function":{"name":"write","arguments":json!({"path":"../declined.txt","content":"ok"}).to_string()}
                    }]})
                };
                let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                )
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}/v1"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": inner.display().to_string(),
                "model": remote::model_id("test", "dummy"),
                "permission_mode": "approve-for-me"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{session_id}/runs");
        let run = format!("{runs}/declined-run");
        let (status, started) = json_request(
            &app,
            "POST",
            &runs,
            json!({"runId":"declined-run","text":"Write declined.txt"}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let completed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (_, current) = get_request(&app, &run).await;
                assert_ne!(current["status"], "failed", "{current}");
                if current["status"] == "completed" {
                    break current;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("declined review finishes without user input");
        assert_eq!(completed["status"], "completed");
        assert!(!workspace.path().join("declined.txt").exists());
        let events = state.db.agent_run_events("declined-run", 0).await.unwrap();
        let reviewed = events
            .iter()
            .find(|event| event["type"] == "approval-reviewed" && event["phase"] == "declined")
            .expect("reviewer declined event");
        assert_eq!(reviewed["reason"], "Not in the user's instructions.");
        let resolved = events
            .iter()
            .find(|event| event["type"] == "approval-resolved")
            .expect("approval-resolved");
        assert_eq!(resolved["status"], "denied");
        assert_eq!(resolved["decidedBy"], "model-review");
        let failed = events
            .iter()
            .find(|event| event["type"] == "tool-failed")
            .expect("tool-failed");
        assert_eq!(failed["denied"], true);
        mock.abort();
    }

    #[tokio::test]
    async fn daemon_agent_run_executes_every_call_without_parallel_model_capability() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        std::fs::write(workspace.path().join("a.txt"), "alpha").unwrap();
        std::fs::write(workspace.path().join("b.txt"), "beta").unwrap();
        let state = test_state(dir.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route(
            "/v1/chat/completions",
            post(|Json(request): Json<Value>| async move {
                let messages = request["messages"].as_array().unwrap();
                let tool_messages = messages
                    .iter()
                    .filter(|message| message["role"] == "tool")
                    .collect::<Vec<_>>();
                let delta = if tool_messages.is_empty() {
                    json!({"tool_calls":[
                        {"index":0,"id":"read-a","type":"function","function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}},
                        {"index":1,"id":"read-b","type":"function","function":{"name":"read","arguments":"{\"path\":\"b.txt\"}"}}
                    ]})
                } else {
                    assert_eq!(tool_messages.len(), 2);
                    let outputs = tool_messages
                        .iter()
                        .map(|message| message["content"].as_str().unwrap())
                        .collect::<Vec<_>>();
                    assert!(outputs.iter().any(|output| output.contains("alpha")));
                    assert!(outputs.iter().any(|output| output.contains("beta")));
                    json!({"content":"Both read."})
                };
                let reason = if delta.get("tool_calls").is_some() {
                    "tool_calls"
                } else {
                    "stop"
                };
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                )
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "inference".into(),
                label: "Inference".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "model":"gguf:upstream", "enabled_tools":["read"],
                "workspace_path":workspace.path().display().to_string(),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{id}/runs");
        let (status, run) = json_request(
            &app,
            "POST",
            &runs,
            json!({
                "runId":"all-calls", "inferenceConnection":"inference",
                "text":"Read both files",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        let events = tokio::time::timeout(Duration::from_secs(5), async {
            let response = app
                .oneshot(
                    Request::builder()
                        .uri(format!("{runs}/all-calls/events"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            response.into_body().collect().await.unwrap().to_bytes()
        })
        .await
        .unwrap();
        let events = std::str::from_utf8(&events).unwrap();
        assert_eq!(
            events.matches("event: tool-completed").count(),
            2,
            "{events}"
        );
        assert!(events.contains("Both read."), "{events}");
        assert!(!events.contains("limited to one tool per turn"), "{events}");
        mock.abort();
    }

    #[tokio::test]
    async fn split_agent_run_sends_the_session_model_to_inference_but_reads_files_locally() {
        exercise_split_agent_run(0).await;
    }

    #[tokio::test]
    async fn split_agent_run_compacts_and_retries_after_an_inference_overflow() {
        exercise_split_agent_run(1).await;
    }

    #[tokio::test]
    async fn split_agent_run_fails_if_the_retried_request_still_overflows() {
        exercise_split_agent_run(2).await;
    }

    async fn exercise_split_agent_run(overflow_rounds: usize) {
        use crate::agent_types::AppendAgentMessage;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        std::fs::write(workspace.path().join("here.txt"), "Execution host only").unwrap();
        let state = test_state(dir.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let generation_attempts = Arc::new(AtomicUsize::new(0));
        let upstream_attempts = generation_attempts.clone();
        let mock = tokio::spawn(async move {
            let app = Router::new().route(
                "/v1/chat/completions",
                post(move |Json(request): Json<Value>| {
                    let upstream_attempts = upstream_attempts.clone();
                    async move {
                    assert_eq!(request["model"], "gguf:upstream");
                    let chunk = if request["messages"][0]["content"] == crate::agent_harness::compaction::SUMMARY_PROMPT {
                        json!({"choices":[{"index":0,"delta":{"content":"Earlier conversation"},"finish_reason":"stop"}]})
                    } else if upstream_attempts.fetch_add(1, Ordering::Relaxed) < overflow_rounds {
                        json!({
                            "choices":[{"index":0,"delta":{},"finish_reason":"error"}],
                            "error":{"message":"Maximum context length exceeded"}
                        })
                    } else if let Some(tool) = request["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|message| message["role"] == "tool")
                    {
                        assert!(
                            tool["content"]
                                .as_str()
                                .unwrap()
                                .contains("Execution host only")
                        );
                        json!({"choices":[{"index":0,"delta":{"content":"Read locally"},"finish_reason":"stop"}]})
                    } else {
                        json!({"choices":[{"index":0,"finish_reason":"tool_calls","delta":{"tool_calls":[{
                            "index":0,"id":"read-local","type":"function",
                            "function":{"name":"read","arguments":"{\"path\":\"here.txt\"}"}
                        }]}}]})
                    };
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {{\"prompt_progress\":{{\"total\":100,\"processed\":100}}}}\n\ndata: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "inference".into(),
                label: "Inference".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "model":"gguf:upstream", "enabled_tools":["read"],
                "workspace_path":workspace.path().display().to_string(),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{id}/runs");
        let local_context = state.runtime.settings().await.context_size as usize;
        let history = (0..9)
            .map(|_| AppendAgentMessage {
                role: "user".into(),
                payload: json!({"role":"user","text":"a".repeat(local_context.div_ceil(2))}),
            })
            .collect::<Vec<_>>();
        state
            .db
            .append_agent_messages(id, &history, false)
            .await
            .unwrap();
        assert_eq!(
            json_request(
                &app,
                "POST",
                &runs,
                json!({
                    "inferenceConnection":"missing","text":"Read a file",
                })
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let (status, run) = json_request(
            &app,
            "POST",
            &runs,
            json!({
                "runId":"split-run","inferenceConnection":"inference","text":"Read a file",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        assert_eq!(run["model"], "remote:inference/gguf:upstream");
        let events = tokio::time::timeout(Duration::from_secs(5), async {
            let response = app
                .oneshot(
                    Request::builder()
                        .uri(format!("{runs}/split-run/events"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            response.into_body().collect().await.unwrap().to_bytes()
        })
        .await
        .unwrap();
        let events = std::str::from_utf8(&events).unwrap();
        assert_eq!(
            generation_attempts.load(Ordering::Relaxed),
            if overflow_rounds == 2 {
                2
            } else {
                overflow_rounds + 2
            }
        );
        assert_eq!(
            events.matches("event: compacted").count(),
            usize::from(overflow_rounds > 0),
            "{events}"
        );
        if overflow_rounds < 2 {
            assert!(events.contains("event: tool-completed"), "{events}");
            assert!(events.contains("event: run-completed"), "{events}");
        } else {
            assert!(events.contains("event: run-failed"), "{events}");
            assert!(
                events.contains("Maximum context length exceeded"),
                "{events}"
            );
            assert!(!events.contains("event: run-completed"), "{events}");
        }
        assert_eq!(
            state.db.agent_session(id).await.unwrap().model,
            "gguf:upstream"
        );
        mock.abort();
    }

    include!("api/delegation_tests.rs");
    #[tokio::test]
    async fn delegated_agent_run_keeps_its_own_event_stream_and_returns_its_answer() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference = Router::new().route("/v1/chat/completions", post(|Json(request): Json<Value>| async move {
            let messages = request["messages"].as_array().unwrap();
            let delta = if messages.iter().any(|message| message["role"] == "tool") {
                let result: Value = serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap()).unwrap();
                assert_eq!(result["reports"][0]["summary"], "Child answer");
                json!({"content":"Parent answer"})
            } else if messages.iter().any(|message| message["content"] == "Find one detail") {
                assert!(request["tools"].as_array().unwrap().iter().all(|tool| tool["function"]["name"] != "spawn_subagent"));
                json!({"content":"Child answer"})
            } else {
                json!({"tool_calls":[{
                    "index":0,"id":"call-child","type":"function",
                    "function":{"name":"spawn_subagent","arguments":"{\"prompt\":\"Find one detail\"}"}
                }]})
            };
            let reason = if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" };
            let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
            ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }));
        let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "test".into(),
                label: "Test".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state.clone());
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "model":"remote:test/qwen3", "runtime_id":"heavy",
                "enabled_tools":["spawn_subagent","read"],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let id = session["id"].as_str().unwrap();
        let runs = format!("/api/v1/agent/sessions/{id}/runs");
        let (status, result) = json_request(
            &app,
            "POST",
            &runs,
            json!({
                "runId":"parent-run","text":"Delegate the detail",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{result}");
        let events = tokio::time::timeout(Duration::from_secs(5), async {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("{runs}/parent-run/events"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            response.into_body().collect().await.unwrap().to_bytes()
        })
        .await
        .unwrap();
        let events = std::str::from_utf8(&events).unwrap();
        assert!(events.contains("event: subagent-started"), "{events}");
        assert!(events.contains("event: subagent-completed"), "{events}");
        assert!(events.contains("Parent answer"), "{events}");
        assert!(events.contains("event: run-completed"), "{events}");
        let events = state.db.agent_run_events("parent-run", 0).await.unwrap();
        let started = events
            .iter()
            .find(|value| value["type"] == "subagent-started")
            .unwrap();
        let child_session = started["childSessionId"].as_str().unwrap();
        let child_run = started["childRunId"].as_str().unwrap();
        assert_eq!(
            state
                .db
                .agent_run(child_session, child_run)
                .await
                .unwrap()
                .unwrap()
                .status,
            "completed"
        );
        assert_ne!(child_run, "parent-run");
        mock.abort();
    }

    #[tokio::test]
    async fn manual_compaction_is_a_run_without_an_extra_user_or_assistant_message() {
        use crate::agent_types::AppendAgentMessage;

        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({"model":"gguf:test"}),
        )
        .await;
        let id = session["id"].as_str().unwrap();
        for index in 0..9 {
            state
                .db
                .append_agent_messages(
                    id,
                    &[AppendAgentMessage {
                        role: "user".into(),
                        payload: if index == 0 {
                            json!({"role":"user","text":"/goal Check all cases","activeGoal":"Check all cases"})
                        } else {
                            json!({"role":"user","text":format!("message {index}")})
                        },
                    }],
                    false,
                )
                .await
                .unwrap();
        }
        let (status, run) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/sessions/{id}/compact"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        let run_id = run["id"].as_str().unwrap();
        assert_eq!(run["canResume"], false);
        let events = tokio::time::timeout(Duration::from_secs(5), async {
            let response = app
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/v1/agent/sessions/{id}/runs/{run_id}/events"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            response.into_body().collect().await.unwrap().to_bytes()
        })
        .await
        .unwrap();
        let events = std::str::from_utf8(&events).unwrap();
        assert!(events.contains("event: compacted"), "{events}");
        assert!(events.contains("event: run-completed"), "{events}");
        assert!(!events.contains("event: message-committed"), "{events}");
        let messages = state.db.agent_messages(id).await.unwrap();
        assert_eq!(messages.len(), 7);
        assert_eq!(messages[0].role, "system");
        assert_eq!(
            crate::agent_harness::goal::active(&messages),
            Some("Check all cases")
        );
        assert_eq!(messages[6].payload["text"], "message 8");
    }

    #[tokio::test]
    async fn compaction_replaces_the_transcript_and_journals_the_same_payload() {
        use crate::agent_types::AppendAgentMessage;

        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({"model":"gguf:test"}),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let run = state
            .db
            .create_agent_run(
                session_id,
                ADMIN,
                "compact-test",
                Some(&AppendAgentMessage {
                    role: "user".into(),
                    payload: json!({"role":"user","text":"Old"}),
                }),
                None,
            )
            .await
            .unwrap()
            .unwrap();
        let kept = json!({"role":"user","text":"New"});
        state.db.compact_agent_run(&run, json!({
            "summary":"Earlier request", "removedMessages":1, "summarySource":"deterministic",
        }), vec![kept.clone()]).await.unwrap();

        let messages = state.db.agent_messages(session_id).await.unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].payload["text"], "Earlier request");
        assert_eq!(messages[1].payload, kept);
        let events = state.db.agent_run_events(&run.id, 2).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "compacted");
        assert_eq!(events[0]["state"]["instructionsCompacted"], true);
        assert_eq!(
            events[0]["keptMessages"],
            json!([messages[0].payload, kept])
        );
        assert_eq!(
            events[0]["state"]["compactedAt"],
            messages[0].payload["timestamp"]
        );
        state
            .db
            .compact_agent_run(
                &run,
                json!({
                    "summary":"No additional messages removed", "removedMessages":0,
                }),
                messages
                    .iter()
                    .map(|message| message.payload.clone())
                    .collect(),
            )
            .await
            .unwrap();
        let session = state.db.agent_session(session_id).await.unwrap();
        assert_eq!(session.compaction.unwrap()["instructionsCompacted"], true);
    }

    #[tokio::test]
    async fn startup_recovers_a_legacy_worker_session_without_a_run_record() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({"model":"gguf:test"}),
        )
        .await;
        let id = session["id"].as_str().unwrap();
        state
            .db
            .update_agent_session(
                id,
                crate::agent_types::UpdateAgentSession {
                    last_run_status: Some("running".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        state.db.recover_agent_runs().await.unwrap();
        assert_eq!(
            state.db.agent_session(id).await.unwrap().last_run_status,
            "interrupted"
        );
        assert!(state.db.list_agent_runs(id).await.unwrap().is_empty());
        let (status, _) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/sessions/{id}/compact"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn daemon_agent_run_recovery_only_resumes_safe_checkpoints() {
        use crate::agent_types::AppendAgentMessage;
        use brazier_storage::agent_run_store::RunUpdate;

        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({"model":"gguf:test"}),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let input = AppendAgentMessage {
            role: "user".into(),
            payload: json!({"role":"user","text":"Hi"}),
        };
        let run = state
            .db
            .create_agent_run(session_id, ADMIN, "run-test", Some(&input), None)
            .await
            .unwrap()
            .unwrap();
        state.db.recover_agent_runs().await.unwrap();
        let interrupted = state
            .db
            .agent_run(session_id, &run.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.status, "interrupted");
        assert!(interrupted.can_resume);
        let resumed = state
            .db
            .resume_agent_run(&interrupted)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.status, "running");
        let events = state.db.agent_run_events(&run.id, 2).await.unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| (
                    event["sequence"].as_i64().unwrap(),
                    event["type"].as_str().unwrap()
                ))
                .collect::<Vec<_>>(),
            [(3, "run-interrupted"), (4, "run-resumed")]
        );
        assert_eq!(state.db.agent_messages(session_id).await.unwrap().len(), 1);

        state
            .db
            .append_agent_run_event(
                &run,
                "message-committed",
                json!({}),
                None,
                RunUpdate::ToolsPending,
            )
            .await
            .unwrap();
        state.db.recover_agent_runs().await.unwrap();
        let uri = format!("/api/v1/agent/sessions/{session_id}/runs/{}", run.id);
        let (_, interrupted) = get_request(&app, &uri).await;
        assert_eq!(interrupted["canResume"], false);
        assert_eq!(
            json_request(&app, "POST", &format!("{uri}/resume"), Value::Null)
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            json_request(&app, "POST", &format!("{uri}/cancel"), Value::Null)
                .await
                .1["status"],
            "cancelled"
        );
    }

    #[tokio::test]
    async fn private_document_is_inlined_without_a_durable_blob() {
        use base64::Engine as _;
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        for (name, mime, content) in [
            ("note.txt", "text/plain", "confidential"),
            ("note.rtf", "application/rtf", r"{\rtf1 confidential}"),
        ] {
            let body = json!({"mime_type":mime,"filename":name,"data_base64":base64::engine::general_purpose::STANDARD.encode(content)});
            let (status, parts) =
                json_request(&app, "POST", "/api/v1/blobs/prepare-private", body).await;
            assert_eq!(status, StatusCode::OK, "{parts}");
            assert!(parts[0]["text"].as_str().unwrap().contains("confidential"));
            let digest = blob_store::sha256_hex(content.as_bytes());
            assert!(!blob_store::blob_path(dir.path(), &digest).unwrap().exists());
        }
    }

    #[tokio::test]
    async fn an_upload_nothing_kept_can_be_deleted_and_one_a_message_names_cannot() {
        use base64::Engine as _;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let upload = |text: &'static str| {
            json!({
                "mime_type": "text/plain",
                "filename": "notes.txt",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(text),
            })
        };
        let (status, first) = json_request(&app, "POST", "/api/v1/blobs", upload("private")).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(first["created"], true);
        let (_, again) = json_request(&app, "POST", "/api/v1/blobs", upload("private")).await;
        assert_eq!(again["created"], false, "the caller already held the file");
        let sha256 = first["sha256"].as_str().unwrap();
        let path = blob_store::blob_path(dir.path(), sha256).unwrap();
        let (status, body) = json_request(
            &app,
            "DELETE",
            &format!("/api/v1/blobs/{sha256}"),
            json!({}),
        )
        .await;
        assert_eq!((status, &body["deleted"]), (StatusCode::OK, &json!(true)));
        assert!(!path.exists());

        let (_, kept) = json_request(&app, "POST", "/api/v1/blobs", upload("kept")).await;
        let sha256 = kept["sha256"].as_str().unwrap();
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Chat")
            .await
            .unwrap();
        let (status, _) = json_request(
            &app,
            "POST",
            &format!("/api/v1/conversations/{}/messages", conversation.id),
            json!({"parent_id": null, "role": "user", "content": [{
                "type": "brazier_blob",
                "brazier_blob": {"sha256": sha256, "mime_type": "text/plain", "name": "notes.txt"}
            }]}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (_, body) = json_request(
            &app,
            "DELETE",
            &format!("/api/v1/blobs/{sha256}"),
            json!({}),
        )
        .await;
        assert_eq!(body["deleted"], false);
        assert!(blob_store::blob_path(dir.path(), sha256).unwrap().exists());
    }

    #[tokio::test]
    async fn releasing_one_draft_preserves_another_and_an_admitted_generation() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let auth = AuthContext::owner("owner");
        let app = router(state.clone());
        let upload = |draft: &str| {
            json_request(
                &app,
                "POST",
                "/api/v1/blobs",
                json!({
                    "mime_type": "image/png",
                    "data_base64": "aGVsbG8=",
                    "draft_id": draft
                }),
            )
        };
        let (status, first) = upload("first").await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, second) = upload("second").await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(first, second);
        let hash = first["sha256"].as_str().unwrap().to_owned();
        let path = blob_store::blob_path(dir.path(), &hash).unwrap();
        let first_path = format!("/api/v1/blobs/drafts/first?sha256={hash}");
        let second_path = "/api/v1/blobs/drafts/second";
        let release = |path| json_request(&app, "DELETE", path, Value::Null);
        assert_eq!(release(&first_path).await.0, StatusCode::NO_CONTENT);
        assert!(path.is_file());
        let inputs = generation_inputs(&state, &auth, vec![&hash])
            .await
            .unwrap()
            .unwrap();
        assert!(!auth.store(&state).holds_blob(&hash).await.unwrap());
        assert_eq!(release(second_path).await.0, StatusCode::NO_CONTENT);
        assert!(!path.exists());
        let staged = blob_store::blob_path(inputs.path(), &hash).unwrap();
        assert_eq!(tokio::fs::read(staged).await.unwrap(), b"hello");
        assert_eq!(release(second_path).await.0, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn deleting_an_upload_gives_up_only_the_callers_hold_on_it() {
        use base64::Engine as _;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let ben = state.db.create_user("Ben", false).await.unwrap();
        let admin = AuthContext::owner("owner");
        let pairing = state
            .db
            .create_pairing_request_for(
                &ben.id,
                "Ben's phone",
                &[crate::client_auth::ClientScope::Inference],
                60,
            )
            .await
            .unwrap();
        let claimed = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        let ben_auth = AuthContext::paired(claimed.client, &ben);
        let upload = |auth: &AuthContext, text: &'static str| {
            let (state, auth) = (state.clone(), auth.clone());
            async move {
                let (_, Json(body)) = upload_blob(
                    State(state),
                    Extension(auth),
                    Json(UploadBlobRequest {
                        mime_type: "text/plain".to_owned(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(text),
                        filename: Some("notes.txt".to_owned()),
                        draft_id: None,
                    }),
                )
                .await
                .unwrap();
                body
            }
        };
        let delete = |auth: &AuthContext, sha256: &str| {
            delete_blob(
                State(state.clone()),
                Extension(auth.clone()),
                Path(sha256.to_owned()),
            )
        };

        // Another user's file is not found, and stays theirs.
        let admins = upload(&admin, "the admin's").await;
        let sha256 = admins["sha256"].as_str().unwrap().to_owned();
        let path = blob_store::blob_path(dir.path(), &sha256).unwrap();
        let refused = delete(&ben_auth, &sha256).await.unwrap_err();
        assert_eq!(refused.status, StatusCode::NOT_FOUND);
        assert!(path.exists());
        assert!(state.db.user(ADMIN).holds_blob(&sha256).await.unwrap());

        // The same content uploaded by both: each gives up their own hold, and
        // the file goes with the last one.
        let bens = upload(&ben_auth, "the admin's").await;
        assert_eq!(bens["created"], true, "new to Ben, though on the host");
        let Json(body) = delete(&ben_auth, &sha256).await.unwrap();
        assert_eq!(body["deleted"], true);
        assert!(path.exists(), "the admin still holds it");
        assert!(state.db.user(ADMIN).holds_blob(&sha256).await.unwrap());
        assert_eq!(
            delete(&ben_auth, &sha256).await.unwrap_err().status,
            StatusCode::NOT_FOUND
        );
        let Json(body) = delete(&admin, &sha256).await.unwrap();
        assert_eq!(body["deleted"], true);
        assert!(!path.exists());

        // A file the host made that nobody holds yet is not the uploader's to
        // discard: whatever made it may still name it.
        let made = blob_store::store_bytes(dir.path(), b"made by a tool", "text/plain", None)
            .await
            .unwrap();
        let found = upload(&ben_auth, "made by a tool").await;
        assert_eq!(found["sha256"], made.sha256);
        assert_eq!(found["created"], false);

        // A file in one user's saved chat survives the other discarding it,
        // and that user's own delete keeps it.
        let shared = upload(&admin, "shared").await;
        let sha256 = shared["sha256"].as_str().unwrap().to_owned();
        let path = blob_store::blob_path(dir.path(), &sha256).unwrap();
        upload(&ben_auth, "shared").await;
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Chat")
            .await
            .unwrap();
        let _saved = create_message(
            State(state.clone()),
            Extension(admin.clone()),
            Path(conversation.id.clone()),
            Json(
                serde_json::from_value(json!({"parent_id": null, "role": "user", "content": [{
                    "type": "brazier_blob",
                    "brazier_blob": {"sha256": sha256, "mime_type": "text/plain", "name": "notes.txt"}
                }]}))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        let Json(body) = delete(&ben_auth, &sha256).await.unwrap();
        assert_eq!(body["deleted"], true);
        let Json(body) = delete(&admin, &sha256).await.unwrap();
        assert_eq!(body["deleted"], false);
        assert!(path.exists());
        assert!(state.db.user(ADMIN).holds_blob(&sha256).await.unwrap());
        assert!(!state.db.user(&ben.id).holds_blob(&sha256).await.unwrap());
    }

    #[tokio::test]
    async fn finalizing_a_message_registers_its_tool_generated_blob() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Streamed")
            .await
            .unwrap();
        let (status, message) = json_request(
            &app,
            "POST",
            &format!("/api/v1/conversations/{}/messages", conversation.id),
            json!({ "parent_id": null, "role": "assistant", "content": "", "model": null }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        // Written straight to the blob store, as generation tools do.
        let stored = blob_store::store_bytes(
            dir.path(),
            b"\x89PNG\r\n\x1a\nfinal image",
            "image/png",
            None,
        )
        .await
        .unwrap();

        let (status, updated) = json_request(
            &app,
            "PATCH",
            &format!(
                "/api/v1/conversations/{}/messages/{}",
                conversation.id,
                message["id"].as_str().unwrap()
            ),
            json!({ "content": [{
                "type": "brazier_blob",
                "brazier_blob": { "sha256": stored.sha256, "mime_type": "image/png" }
            }] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(
            updated["content"][0]["brazier_blob"]["sha256"],
            stored.sha256
        );
    }

    #[tokio::test]
    async fn importing_a_draft_attachment_keeps_it_and_requires_the_file() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let (status, blob) = json_request(
            &app,
            "POST",
            "/api/v1/blobs",
            json!({
                "mime_type": "image/png",
                "data_base64": "aGVsbG8=",
                "draft_id": "reference"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let hash = blob["sha256"].as_str().unwrap();
        let path = blob_store::blob_path(dir.path(), hash).unwrap();
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Photo")
            .await
            .unwrap();
        let export = json!({
            "schema_version": 2,
            "exported_at": conversation.created_at,
            "conversation": conversation,
            "messages": [{
                "id": "original-message",
                "conversation_id": conversation.id,
                "role": "user",
                "created_at": conversation.created_at,
                "content": [{
                    "type": "brazier_blob",
                    "brazier_blob": { "sha256": hash, "mime_type": "image/png" }
                }]
            }]
        });
        let import = || json_request(&app, "POST", "/api/v1/conversations/import", export.clone());
        let (status, body) = import().await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (status, _) = json_request(
            &app,
            "DELETE",
            "/api/v1/blobs/drafts/reference",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"hello");

        tokio::fs::remove_file(&path).await.unwrap();
        let (status, body) = import().await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    #[tokio::test]
    async fn an_export_with_a_large_attachment_can_be_imported() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());
        let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
        image.resize(3 * 1024 * 1024, 7);
        let stored = blob_store::store_bytes(dir.path(), &image, "image/png", None)
            .await
            .unwrap();
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Photo")
            .await
            .unwrap();
        let (status, _) = json_request(
            &app,
            "POST",
            &format!("/api/v1/conversations/{}/messages", conversation.id),
            json!({ "parent_id": null, "role": "user", "model": null, "content": [{
                "type": "brazier_blob",
                "brazier_blob": { "sha256": stored.sha256, "mime_type": "image/png" }
            }] }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let export = state
            .db
            .user(ADMIN)
            .export_conversation(dir.path(), &conversation.id)
            .await
            .unwrap();

        let (status, imported) = json_request(
            &app,
            "POST",
            "/api/v1/conversations/import",
            serde_json::to_value(export).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{imported}");
    }

    #[tokio::test]
    async fn a_build_for_one_model_is_assigned_without_becoming_the_default() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let root = builds::builds_root(dir.path(), runtimes::ENGINE).join("fork-1");
        let binary = root.join("install/bin").join(llama::binary_name());
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"").unwrap();
        std::fs::write(
            root.join("build.json"),
            serde_json::to_vec(&json!({
                "engine": runtimes::ENGINE,
                "repository": "https://github.com/acme/llama.cpp",
                "revision": "academia",
                "target": "cpu",
                "created_at": "1",
                "binary": binary.display().to_string(),
            }))
            .unwrap(),
        )
        .unwrap();

        adopt_built_runtime(&state, &binary, Some("gguf:acme/dory.gguf"))
            .await
            .unwrap();
        let bindings = model_bindings::load(dir.path());
        assert_eq!(bindings.get("gguf:acme/dory.gguf"), Some("source-fork-1"));
        assert_ne!(state.runtime.active_runtimes().await.llama, Some(binary));

        // A model of another engine is refused before anything is built.
        let (status, _) = json_request(
            &router(state),
            "POST",
            "/api/v1/runtimes/build?stream=true&model_id=mlx:acme/dory",
            json!({"engine": runtimes::ENGINE, "repository": "https://github.com/acme/llama.cpp", "revision": "main"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn deleting_a_build_keeps_what_a_downloading_one_will_need() {
        let repo = "prism-ml/Ternary-Bonsai-2-2B-gguf";
        for (status, filename, kept) in [
            ("downloading", "model-Q2_0.gguf", true),
            ("paused", "model-Q2_0.gguf", true),
            ("cancelled", "model-Q2_0.gguf", false),
            // A projector on its own needs no other projector.
            ("downloading", "mmproj-other.gguf", false),
        ] {
            let dir = tempdir().unwrap();
            let state = test_state(dir.path()).await;
            state
                .db
                .create_queued_download_job(crate::db::QueuedDownloadJobInput {
                    repo_id: repo,
                    filename,
                    revision: "main",
                    kind: "gguf",
                    payload: None,
                    label: None,
                    status,
                })
                .await
                .unwrap();
            let file = |name| models_store::download_destination(dir.path(), repo, name).unwrap();
            let weights = file("model-PQ2_0.gguf");
            let companions = [file("mmproj-Q8_0.gguf"), file("MTP/mtp-model.gguf")];
            std::fs::create_dir_all(companions[1].parent().unwrap()).unwrap();
            for path in companions.iter().chain([&weights]) {
                std::fs::write(path, b"gguf").unwrap();
            }
            let request = DeleteModelRequest {
                model_id: format!("gguf:{repo}/model-PQ2_0.gguf"),
            };
            let _ = delete_local_model(State(state), Json(request))
                .await
                .unwrap();
            assert!(!weights.exists());
            // The download moves its file into this folder when it finishes.
            assert_eq!(weights.parent().unwrap().exists(), kept);
            for path in &companions {
                assert_eq!(
                    path.exists(),
                    kept,
                    "{status} {filename} {}",
                    path.display()
                );
            }
        }
    }

    #[tokio::test]
    async fn download_list_exposes_group_without_private_payload() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let group = Uuid::new_v4();
        let payload = json!({"kind":"gguf", "repo_id":"org/model", "filename":"a.gguf",
            "download_group":group, "beside_model_id":"private"})
        .to_string();
        state
            .db
            .create_queued_download_job(crate::db::QueuedDownloadJobInput {
                repo_id: "org/model",
                filename: "a.gguf",
                revision: "main",
                kind: "gguf",
                label: None,
                payload: Some(&payload),
                status: "paused",
            })
            .await
            .unwrap();
        let Json(response) = list_download_jobs(State(state)).await.unwrap();
        let row = &response["data"][0];
        assert_eq!(row["download_group"], json!(group));
        assert!(row.get("payload").is_none());
        assert!(row.get("beside_model_id").is_none());
    }

    #[tokio::test]
    async fn download_controls_reject_false_success_and_cancel_paused_jobs() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let job = state
            .db
            .create_download_job("acme/models", "queued.gguf", "main")
            .await
            .unwrap();
        let app = router(state.clone());

        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/models/download/pause",
            json!({ "job_id": &job.id }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            state
                .db
                .get_download_job_public(&job.id)
                .await
                .unwrap()
                .status,
            "paused"
        );

        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/models/download/cancel",
            json!({ "job_id": &job.id }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            state
                .db
                .get_download_job_public(&job.id)
                .await
                .unwrap()
                .status,
            "cancelled"
        );

        for route in [
            "/api/v1/models/download/pause",
            "/api/v1/models/download/cancel",
        ] {
            let (status, _) =
                json_request(&app, "POST", route, json!({ "job_id": "does-not-exist" })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}");
        }

        // A paused job has no worker to clean up after it, so cancelling it
        // must discard the partial file itself.
        let work = crate::download_queue::QueuedWork::Gguf(download::DownloadRequest {
            repo_id: "acme/models".into(),
            filename: "paused.gguf".into(),
            revision: "main".into(),
            engine: "llama.cpp".into(),
            beside_model_id: None,
            download_group: None,
        });
        let payload = serde_json::to_string(&work).unwrap();
        let paused = state
            .db
            .create_queued_download_job(crate::db::QueuedDownloadJobInput {
                repo_id: &work.repo_id(),
                filename: &work.filename(),
                revision: &work.revision(),
                kind: work.kind(),
                payload: Some(&payload),
                label: Some(&work.label()),
                status: "pending",
            })
            .await
            .unwrap();
        let partial = download::partial_path(&state.data_dir, "acme/models", "paused.gguf");
        std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
        std::fs::write(&partial, b"half a model").unwrap();
        for route in [
            "/api/v1/models/download/pause",
            "/api/v1/models/download/cancel",
        ] {
            let (status, body) =
                json_request(&app, "POST", route, json!({ "job_id": &paused.id })).await;
            assert_eq!(status, StatusCode::OK, "{route}: {body}");
        }
        assert!(
            !partial.exists(),
            "the cancelled job's partial was left behind"
        );
    }

    /// A client whose every request waits on a loopback proxy that never
    /// answers, so a queued transfer stays in flight without any network.
    async fn silent_http_client() -> reqwest::Client {
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = proxy.accept().await {
                held.push(socket);
            }
        });
        reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(&proxy_url).unwrap())
            .build()
            .unwrap()
    }

    /// Two downloads of one file write the same partial, and a file assembled
    /// by both can be promoted when no checksum is available.
    #[tokio::test]
    async fn queueing_the_same_file_twice_reuses_the_active_job() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.http = silent_http_client().await;
        state.download_queue = DownloadQueue::spawn(
            state.http.clone(),
            dir.path().to_path_buf(),
            state.db.clone(),
            Arc::clone(&state.active_downloads),
            Arc::clone(&state.runtime),
        );
        let app = router(state.clone());
        let body = json!({ "repo_id": "acme/models", "filename": "model-q4.gguf" });

        let (status, first) =
            json_request(&app, "POST", "/api/v1/models/download/queue", body.clone()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{first}");
        let (status, second) =
            json_request(&app, "POST", "/api/v1/models/download/queue", body.clone()).await;
        assert!(status.is_success(), "{second}");
        assert_eq!(first["job_id"], second["job_id"]);
        let active = state
            .db
            .list_download_jobs(50)
            .await
            .unwrap()
            .into_iter()
            .filter(|job| matches!(job.status.as_str(), "pending" | "downloading" | "paused"))
            .count();
        assert_eq!(active, 1);

        // Another revision is another file.
        let (status, other) = json_request(
            &app,
            "POST",
            "/api/v1/models/download/queue",
            json!({ "repo_id": "acme/models", "filename": "model-q4.gguf", "revision": "v2" }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{other}");
        assert_ne!(first["job_id"], other["job_id"]);

        // The direct endpoint would write the queued job's partial too.
        let direct = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            json_request(&app, "POST", "/api/v1/models/download", body),
        )
        .await
        .expect("a direct download of a queued file must not start");
        assert_eq!(direct.0, StatusCode::CONFLICT, "{}", direct.1);
    }

    #[tokio::test]
    async fn agent_session_failures_do_not_leave_partial_state_or_report_success() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "confine_to_worktree": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, sessions) = get_request(&app, "/api/v1/agent/sessions").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(sessions["data"], json!([]));

        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions/missing/cancel",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) =
            json_request(&app, "DELETE", "/api/v1/agent/sessions/missing", json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let (status, _) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/agent/sessions/{session_id}"),
            json!({
                "title": "Must not persist",
                "confine_to_worktree": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, reloaded) =
            get_request(&app, &format!("/api/v1/agent/sessions/{session_id}")).await;
        assert_eq!(reloaded["session"]["title"], "Agent task");
    }

    #[tokio::test]
    async fn a_folder_change_cannot_detach_a_managed_worktree() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let folder = workspace.path().join("repo");
        std::fs::create_dir(&folder).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .current_dir(&folder)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "--no-gpg-sign", "-qm", "initial"]);
        let app = router(test_state(dir.path()).await);
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({"workspace_path": folder, "model": "gguf:test", "confine_to_worktree": true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let route = format!("/api/v1/agent/sessions/{}", session["id"].as_str().unwrap());
        let tree = &session["runtime_metadata"]["worktree"];
        assert_eq!(session["workspace_path"], tree["path"]);
        for patch in [
            json!({"workspace_path": folder}),
            json!({"workspace_path": null}),
            json!({"runtime_metadata": {}}),
        ] {
            let (status, error) = json_request(&app, "PATCH", &route, patch).await;
            assert_eq!(status, StatusCode::CONFLICT, "{error}");
        }
        let (status, edited) = json_request(
            &app,
            "PATCH",
            &route,
            json!({"title": "Retitled", "workspace_path": tree["path"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{edited}");
        assert_eq!(edited["workspace_path"], tree["path"]);
        assert_eq!(edited["runtime_metadata"]["worktree"], *tree);
        let (status, direct) =
            json_request(&app, "PATCH", &route, json!({"confine_to_worktree": false})).await;
        assert_eq!(status, StatusCode::OK, "{direct}");
        assert_eq!(direct["workspace_path"], tree["source_path"]);
        assert!(direct["runtime_metadata"]["worktree"].is_null());
    }

    #[tokio::test]
    async fn workspace_prompt_starts_with_the_full_default_and_can_be_overridden() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let workspace_path = workspace.path().display().to_string();
        let app = router(test_state(dir.path()).await);
        let uri = format!("/api/v1/agent/workspaces/prompt?workspace_path={workspace_path}");

        let (status, default) = get_request(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{default}");
        assert_eq!(default["customized"], false);
        assert!(
            default["system_prompt"]
                .as_str()
                .unwrap()
                .contains("{preamble}")
        );
        let resolved = default["resolved_prompt"].as_str().unwrap();
        assert!(resolved.starts_with("You are a coding assistant running inside Brazier"));
        assert!(resolved.contains("<tools>\n- read: Read file contents\n"));
        assert!(resolved.contains("</permissions>\n\n<model>"));
        // The host's own skills, if any, sit between the two.
        let (_, after_model) = resolved.split_once("</model>\n\n").unwrap();
        assert!(after_model.starts_with("<cwd>\n") || after_model.starts_with("<skills>\n"));
        assert!(resolved.contains(
            "</cwd>\nThis folder is not in a git repository, so git commands will fail here.\n\nLocal date: "
        ));
        // The pi-shaped sections, and the older shortcuts a stored workspace
        // prompt may still use.
        let components: Vec<&str> = default["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|component| component["name"].as_str())
            .collect();
        for name in [
            "preamble",
            "tool_list",
            "rules",
            "sandbox",
            "project_context",
            "cwd",
        ] {
            assert!(
                components.contains(&name),
                "{name} missing from {components:?}"
            );
        }
        for name in [
            "identity",
            "workspace",
            "permissions",
            "working_rules",
            "tools",
        ] {
            assert!(
                components.contains(&name),
                "{name} missing from {components:?}"
            );
        }

        let (status, saved) = json_request(
            &app,
            "PUT",
            "/api/v1/agent/workspaces/prompt",
            json!({
                "workspace_path": workspace_path,
                "system_prompt": "Use the repository snapshot tests.\n\n{workspace}\n\n{tools}"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["customized"], true);
        assert!(
            saved["resolved_prompt"]
                .as_str()
                .unwrap()
                .contains("Workspace:")
        );

        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let (_, prompt) =
            get_request(&app, &format!("/api/v1/agent/sessions/{session_id}/prompt")).await;
        let effective = prompt["system_prompt"].as_str().unwrap();
        assert!(
            effective.starts_with("Use the repository snapshot tests.\n\nWorkspace:"),
            "{effective}"
        );
        assert!(effective.contains("Available tools:"), "{effective}");
        assert_eq!(prompt["customized"], true);

        let (status, _) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/agent/sessions/{session_id}"),
            json!({ "enabled_tools": ["fs_read"] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, restricted_prompt) =
            get_request(&app, &format!("/api/v1/agent/sessions/{session_id}/prompt")).await;
        assert!(
            restricted_prompt["system_prompt"]
                .as_str()
                .unwrap()
                // A selection sent under a name from before the pi-shaped
                // core is stored under the current name.
                .contains("Available tools: read."),
            "{restricted_prompt}"
        );

        json_request(
            &app,
            "PUT",
            "/api/v1/agent/workspaces/prompt",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "system_prompt": null
            }),
        )
        .await;
        let (_, reset) =
            get_request(&app, &format!("/api/v1/agent/sessions/{session_id}/prompt")).await;
        assert_eq!(reset["customized"], false);
        assert!(
            reset["system_prompt"]
                .as_str()
                .unwrap()
                .contains("You are a coding assistant running inside Brazier")
        );
    }

    #[tokio::test]
    async fn welcome_completion_is_persisted_in_the_database() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, initial) = get_request(&app, "/api/v1/preferences/welcome").await;
        assert_eq!(status, StatusCode::OK, "{initial}");
        assert_eq!(initial["completed"], false);

        let (status, saved) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/welcome",
            json!({ "completed": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["completed"], true);

        let (_, reloaded) = get_request(&app, "/api/v1/preferences/welcome").await;
        assert_eq!(reloaded["completed"], true);
    }

    #[tokio::test]
    async fn workspace_modes_preference_round_trips() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, initial) = get_request(&app, "/api/v1/preferences/workspace").await;
        assert_eq!(status, StatusCode::OK, "{initial}");
        assert_eq!(initial["modes"]["chat"], true);
        assert_eq!(initial["modes"]["computer"], false);

        let (status, saved) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/workspace",
            json!({
                "modes": {
                    "chat": true,
                    "agent": false,
                    "generate": true,
                    "voice": false,
                    "computer": true
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["modes"]["computer"], true);
        assert_eq!(saved["modes"]["agent"], false);

        let (_, reloaded) = get_request(&app, "/api/v1/preferences/workspace").await;
        assert_eq!(reloaded["modes"]["computer"], true);
    }

    #[tokio::test]
    async fn memory_preference_round_trips_the_dreaming_prompt() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, initial) = get_request(&app, "/api/v1/preferences/memory").await;
        assert_eq!(status, StatusCode::OK, "{initial}");
        assert_eq!(initial["dream_prompt"], Value::Null);

        let (status, saved) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/memory",
            json!({
                "enabled": true,
                "recall_count": 6,
                "recall_chars": 2400,
                "dreaming": "auto",
                "dream_interval_days": 7,
                "last_dream_at": null,
                "dream_prompt": "Consolidate carefully."
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["dream_prompt"], "Consolidate carefully.");

        let (_, reloaded) = get_request(&app, "/api/v1/preferences/memory").await;
        assert_eq!(reloaded["dream_prompt"], "Consolidate carefully.");

        // An empty string clears the override back to the default.
        let (status, cleared) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/memory",
            json!({
                "enabled": true,
                "recall_count": 6,
                "recall_chars": 2400,
                "dreaming": "auto",
                "dream_interval_days": 7,
                "last_dream_at": null,
                "dream_prompt": ""
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert_eq!(cleared["dream_prompt"], Value::Null);

        let (status, _) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/memory",
            json!({
                "enabled": true,
                "recall_count": 6,
                "recall_chars": 2400,
                "dreaming": "auto",
                "dream_interval_days": 7,
                "last_dream_at": null,
                "dream_prompt": "x".repeat(MAX_DREAM_PROMPT_CHARS + 1)
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn computer_session_executes_browser_screenshot() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/computer/sessions",
            json!({ "title": "Browse", "target": "browser" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap();

        let (status, result) = json_request(
            &app,
            "POST",
            "/api/v1/computer/exec",
            json!({
                "session_id": session_id,
                "action": { "type": "screenshot" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["status"], "ok");
        assert!(result["screenshot_base64"].as_str().unwrap().len() > 10);

        let (status, parsed) = json_request(
            &app,
            "POST",
            "/api/v1/computer/parse-fara",
            json!({
                "text": "<tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"visit_url\",\"url\":\"https://example.com\"}}</tool_call>"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{parsed}");
        assert_eq!(parsed["actions"][0]["type"], "visit_url");
    }

    #[tokio::test]
    async fn a_generation_finishes_after_the_request_that_started_it_is_dropped() {
        let (finished, result) = tokio::sync::oneshot::channel();
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let request = tokio::spawn(detached(async move {
            let _ = held.await;
            let _ = finished.send(());
            Ok(())
        }));
        tokio::task::yield_now().await;
        // What the server does to a handler whose client disconnected.
        request.abort();
        let _ = request.await;
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), result)
            .await
            .expect("the job outlives its request")
            .unwrap();
    }

    #[tokio::test]
    async fn a_turn_named_for_a_conversation_is_saved_after_its_client_leaves() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let conversation = state
            .db
            .user(ADMIN)
            .create_conversation("Away")
            .await
            .unwrap();
        let user = state
            .db
            .user(ADMIN)
            .create_message(
                &conversation.id,
                CreateMessage {
                    parent_id: None,
                    role: brazier_protocol::types::Role::User,
                    content: json!("What is the capital of France?"),
                    model: None,
                    tool_calls: None,
                    tool_call_id: None,
                    source: None,
                    correlation_id: None,
                    status: None,
                    metadata: None,
                },
            )
            .await
            .unwrap();
        let message =
            |role: &str, content: Value, calls: Option<Value>, call: Option<&str>| OpenAiMessage {
                role: role.to_owned(),
                content,
                tool_calls: calls,
                tool_call_id: call.map(str::to_owned),
                reasoning_content: None,
            };
        let turn = |parent: &str| PersistedTurn {
            state: state.clone(),
            user_id: ADMIN.to_owned(),
            running: turns::begin(&conversation.id).expect("no other turn"),
            conversation_id: conversation.id.clone(),
            parent_id: Some(parent.to_owned()),
            model: "test-model".to_owned(),
            persist_client_tool_calls: false,
        };
        let slot = || Arc::new(std::sync::Mutex::new(None::<Value>));

        // The client drops its end at once; the turn must still be stored.
        let (tx, source) = mpsc::channel(8);
        drop(relay_turn(source, Some(turn(&user.id)), slot()));
        let calls = json!([{ "id": "call-1", "type": "function",
            "function": { "name": "web_search", "arguments": "{}" } }]);
        for event in [
            StreamEvent::Content("Let me look.".to_owned()),
            StreamEvent::TranscriptMessage(message(
                "assistant",
                json!("Let me look."),
                Some(calls.clone()),
                None,
            )),
            StreamEvent::TranscriptMessage(message("tool", json!("Paris"), None, Some("call-1"))),
            StreamEvent::Reasoning("It is Paris.".to_owned()),
            StreamEvent::Content("Paris.".to_owned()),
        ] {
            tx.send(Ok(event)).await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let preview = turns::preview(&conversation.id).unwrap();
                if preview["text"] == "Paris." {
                    assert_eq!(preview["reasoning"], "It is Paris.");
                    assert_eq!(preview["calls"][0]["name"], "web_search");
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tx.send(Ok(StreamEvent::End)).await.unwrap();
        assert!(!turns::wait(&conversation.id, Duration::from_secs(5)).await);
        let stored = state
            .db
            .user(ADMIN)
            .list_messages(&conversation.id)
            .await
            .unwrap();
        let summary: Vec<(String, Value)> = stored
            .iter()
            .map(|message| (message.role.as_str().to_owned(), message.content.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("user".to_owned(), json!("What is the capital of France?")),
                ("assistant".to_owned(), json!("Let me look.")),
                ("tool".to_owned(), json!("Paris")),
                ("assistant".to_owned(), json!("Paris.")),
            ]
        );
        assert_eq!(stored[1].parent_id.as_deref(), Some(user.id.as_str()));
        assert_eq!(
            stored[3].metadata.as_ref().unwrap()["reasoning_content"],
            "It is Paris.",
            "the thinking behind the answer is kept with it"
        );
        assert!(stored[3].metadata.as_ref().unwrap()["reasoning_ms"].is_u64());
        assert_eq!(stored[3].parent_id.as_deref(), Some(stored[2].id.as_str()));

        // A connected client is told what was stored, so it stores nothing itself.
        let (tx, source) = mpsc::channel(8);
        let saved = slot();
        let mut relayed = relay_turn(source, Some(turn(&stored[3].id)), Arc::clone(&saved));
        tx.send(Ok(StreamEvent::Reasoning("Asked twice.".to_owned())))
            .await
            .unwrap();
        tx.send(Ok(StreamEvent::Content("Again.".to_owned())))
            .await
            .unwrap();
        tx.send(Ok(StreamEvent::End)).await.unwrap();
        while let Some(item) = relayed.recv().await {
            if matches!(item, Ok(StreamEvent::End)) {
                break;
            }
        }
        let reported = saved
            .lock()
            .unwrap()
            .take()
            .expect("reported to the client");
        assert_eq!(reported.as_array().unwrap().len(), 1);
        assert_eq!(reported[0]["content"], "Again.");
        assert_eq!(
            reported[0]["metadata"]["reasoning_content"], "Asked twice.",
            "the reasoning is saved where the desktop app saves it"
        );
        assert!(reported[0]["metadata"]["reasoning_ms"].is_u64());

        // A turn that is stopped keeps what was written, marked as cut short.
        let (tx, source) = mpsc::channel(8);
        let mut relayed = relay_turn(source, Some(turn(&stored[3].id)), slot());
        tx.send(Ok(StreamEvent::Content("Never finished".to_owned())))
            .await
            .unwrap();
        assert!(matches!(
            relayed.recv().await,
            Some(Ok(StreamEvent::Content(_)))
        ));
        assert!(turns::cancel(&conversation.id));
        assert!(
            relayed.recv().await.is_none(),
            "the stream closes without an end"
        );
        assert!(!turns::wait(&conversation.id, Duration::from_secs(5)).await);
        assert!(tx.is_closed(), "the model is no longer being read");
        let after_stop = state
            .db
            .user(ADMIN)
            .list_messages(&conversation.id)
            .await
            .unwrap();
        assert_eq!(after_stop.len(), 6);
        assert_eq!(after_stop[5].content, json!("Never finished"));
        assert_eq!(after_stop[5].status.as_deref(), Some("cancelled"));

        // A turn that fails keeps its finished tool rounds; a round still
        // waiting on a result is kept as the text that opened it.
        let (tx, source) = mpsc::channel(8);
        let mut relayed = relay_turn(source, Some(turn(&stored[3].id)), slot());
        let second = json!([{ "id": "call-2", "type": "function",
            "function": { "name": "web_search", "arguments": "{}" } }]);
        for event in [
            StreamEvent::TranscriptMessage(message(
                "assistant",
                json!("Let me look."),
                Some(calls.clone()),
                None,
            )),
            StreamEvent::TranscriptMessage(message("tool", json!("Paris"), None, Some("call-1"))),
            StreamEvent::TranscriptMessage(message(
                "assistant",
                json!("One more."),
                Some(second),
                None,
            )),
        ] {
            tx.send(Ok(event)).await.unwrap();
        }
        tx.send(Err(anyhow::anyhow!("the model crashed")))
            .await
            .unwrap();
        let mut failure = None;
        while let Some(item) = relayed.recv().await {
            if let Err(error) = item {
                failure = Some(error.to_string());
            }
        }
        assert_eq!(failure.as_deref(), Some("the model crashed"));
        assert!(!turns::wait(&conversation.id, Duration::from_secs(5)).await);
        let after_failure = state
            .db
            .user(ADMIN)
            .list_messages(&conversation.id)
            .await
            .unwrap();
        let kept: Vec<(&str, &Value, Option<&str>)> = after_failure[6..]
            .iter()
            .map(|message| {
                (
                    message.role.as_str(),
                    &message.content,
                    message.status.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            kept,
            vec![
                ("assistant", &json!("Let me look."), None),
                ("tool", &json!("Paris"), None),
                ("assistant", &json!("One more."), Some("failed")),
            ]
        );

        // A reply that ran out while the model was still reasoning keeps that reasoning.
        let (tx, source) = mpsc::channel(8);
        drop(relay_turn(source, Some(turn(&stored[3].id)), slot()));
        tx.send(Ok(StreamEvent::Reasoning("Still thinking".to_owned())))
            .await
            .unwrap();
        tx.send(Ok(StreamEvent::End)).await.unwrap();
        assert!(!turns::wait(&conversation.id, Duration::from_secs(5)).await);
        let stored = state
            .db
            .user(ADMIN)
            .list_messages(&conversation.id)
            .await
            .unwrap();
        assert_eq!(stored.len(), 10);
        assert_eq!(
            stored[9].metadata.as_ref().unwrap()["reasoning_content"],
            "Still thinking"
        );

        // A turn stopped part-way through a round keeps the calls that were
        // answered and the media they made.
        let image = blob_store::store_bytes(
            &state.data_dir,
            b"first image",
            "image/png",
            Some("generated.png"),
        )
        .await
        .unwrap();
        let (tx, source) = mpsc::channel(8);
        let mut relayed = relay_turn(source, Some(turn(&stored[3].id)), slot());
        let both = json!([
            { "id": "image-1", "type": "function",
              "function": { "name": "generate_image", "arguments": "{}" } },
            { "id": "image-2", "type": "function",
              "function": { "name": "generate_image", "arguments": "{}" } },
        ]);
        for event in [
            StreamEvent::TranscriptMessage(message(
                "assistant",
                json!("Two pictures."),
                Some(both),
                None,
            )),
            StreamEvent::Tool(brazier_runtime::tools::ToolInvocation {
                call_id: "image-1".to_owned(),
                name: "generate_image".to_owned(),
                arguments: "{}".to_owned(),
                output: "done".to_owned(),
                is_error: false,
                media: vec![brazier_runtime::tools::ToolMedia {
                    sha256: image.sha256.clone(),
                    mime_type: "image/png".to_owned(),
                    name: None,
                }],
            }),
            StreamEvent::TranscriptMessage(message("tool", json!("done"), None, Some("image-1"))),
        ] {
            tx.send(Ok(event)).await.unwrap();
        }
        for _ in 0..3 {
            assert!(relayed.recv().await.is_some());
        }
        assert!(turns::cancel(&conversation.id));
        assert!(relayed.recv().await.is_none());
        assert!(!turns::wait(&conversation.id, Duration::from_secs(5)).await);
        let after_partial = state
            .db
            .user(ADMIN)
            .list_messages(&conversation.id)
            .await
            .unwrap();
        assert_eq!(after_partial.len(), 14);
        let opening = after_partial[10].tool_calls.as_ref().unwrap();
        assert_eq!(opening.as_array().unwrap().len(), 1);
        assert_eq!(opening[0]["id"], "image-1");
        assert_eq!(after_partial[11].tool_call_id.as_deref(), Some("image-1"));
        assert_eq!(
            after_partial[12].status.as_deref(),
            Some("cancelled"),
            "a turn cut off before it wrote anything more is still marked as cut off"
        );
        assert_eq!(
            after_partial[13].content[0]["brazier_blob"]["sha256"],
            image.sha256
        );

        for (index, (persist, includes_transcript)) in [(false, true), (true, true), (true, false)]
            .into_iter()
            .enumerate()
        {
            let (tx, source) = mpsc::channel(8);
            let saved = slot();
            let mut handoff = turn(&stored[3].id);
            handoff.persist_client_tool_calls = persist;
            let mut relayed = relay_turn(source, Some(handoff), Arc::clone(&saved));
            let call = llama::AccumulatedToolCall {
                id: "chat-computer-1".into(),
                name: "computer_use".into(),
                arguments: r#"{"action":"screenshot"}"#.into(),
            };
            for event in [
                StreamEvent::Content("Let me look at the page.".into()),
                StreamEvent::Reasoning("I need a screenshot.".into()),
            ] {
                tx.send(Ok(event)).await.unwrap();
            }
            if includes_transcript {
                let mut handoff = message(
                    "assistant",
                    json!("Let me look at the page."),
                    Some(llama::tool_calls_to_json(std::slice::from_ref(&call))),
                    None,
                );
                handoff.reasoning_content = Some("I need a screenshot.".into());
                tx.send(Ok(StreamEvent::TranscriptMessage(handoff)))
                    .await
                    .unwrap();
            }
            tx.send(Ok(StreamEvent::ClientToolCalls(vec![call])))
                .await
                .unwrap();
            tx.send(Ok(StreamEvent::End)).await.unwrap();
            while relayed.recv().await.is_some() {}
            let reported = saved.lock().unwrap().take();
            let messages = state
                .db
                .user(ADMIN)
                .list_messages(&conversation.id)
                .await
                .unwrap();
            assert_eq!(messages.len(), 14 + index);
            if persist {
                let reported = reported.unwrap();
                assert_eq!(reported.as_array().unwrap().len(), 1);
                assert_eq!(reported[0]["id"], messages[13 + index].id);
                assert_eq!(reported[0]["parent_id"], stored[3].id);
                assert_eq!(reported[0]["content"], "Let me look at the page.");
                assert_eq!(
                    reported[0]["metadata"]["reasoning_content"],
                    "I need a screenshot."
                );
                assert_eq!(reported[0]["tool_calls"][0]["id"], "chat-computer-1");
                assert_eq!(
                    reported[0]["tool_calls"][0]["function"]["name"],
                    "computer_use"
                );
            } else {
                assert!(
                    reported.is_none(),
                    "legacy clients still save their own handoff"
                );
            }
        }
    }

    #[tokio::test]
    async fn generation_history_lists_and_deletes_recorded_jobs() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let blob = blob_store::store_bytes(
            dir.path(),
            b"\x89PNG\r\n\x1a\nfake image",
            "image/png",
            Some("generated.png"),
        )
        .await
        .unwrap();
        let metadata = json!({
            "prompt": "a lighthouse <lora:style:1>",
            "negative_prompt": "blurry, model default",
            "model_id": "sdcpp-image:test",
            "seed": 7
        });
        let id = record_generation(
            &state,
            ADMIN,
            "image",
            &blob,
            &metadata,
            ("a lighthouse", None),
        )
        .await
        .expect("history id");
        let app = router(state);

        let (status, listed) = get_request(&app, "/api/v1/generate/history").await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(listed["data"].as_array().unwrap().len(), 1);
        let entry = &listed["data"][0];
        assert_eq!(entry["id"], id);
        assert_eq!(entry["modality"], "image");
        assert_eq!(entry["blob"]["sha256"], blob.sha256);
        // What was asked for, not what the model's defaults turned it into.
        assert_eq!(entry["metadata"]["prompt"], "a lighthouse");
        assert_eq!(entry["metadata"]["negative_prompt"], "");
        assert_eq!(entry["metadata"]["seed"], 7);
        assert_eq!(entry["prompt"], "a lighthouse");
        assert_eq!(entry["negative_prompt"], "");
        assert_eq!(entry["model"], "sdcpp-image:test");
        assert_eq!(entry["filename"], "generated.png");
        assert_eq!(entry["original_filename"], "generated.png");
        assert_eq!(entry["size_bytes"], blob.size_bytes);
        assert_eq!(entry["media_type"], "image/png");
        assert_eq!(entry["media_id"], blob.sha256);
        assert_eq!(
            entry["created_at_ms"],
            entry["created_at"].as_u64().unwrap() * 1000
        );
        assert!(entry["params"]["seed"].is_i64());

        let delete = |app: Router, id: String| async move {
            app.oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/generate/history/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        };
        assert_eq!(delete(app.clone(), id.clone()).await, StatusCode::OK);
        assert_eq!(delete(app.clone(), id).await, StatusCode::NOT_FOUND);
        let (_, listed) = get_request(&app, "/api/v1/generate/history").await;
        assert_eq!(listed["data"], json!([]));
        // The media outlives its history entry.
        assert!(
            blob_store::blob_path(dir.path(), &blob.sha256)
                .unwrap()
                .exists()
        );
    }

    #[tokio::test]
    async fn memory_list_filters_tags_paginates_and_updates_metadata() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state);

        let (status, first) = json_request(
            &app,
            "POST",
            "/api/v1/memories",
            json!({
                "text": "Prefers dark roast coffee",
                "kind": "preference",
                "pinned": true,
                "tags": ["drinks", "morning"],
                "source": "conversation"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        assert_eq!(first["kind"], "preference");
        assert_eq!(first["source"], "conversation");
        assert_eq!(first["pinned"], true);
        assert_eq!(first["tags"], json!(["drinks", "morning"]));
        assert!(first["created_at"].is_string() && first["updated_at"].is_string());

        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/memories",
            json!({
                "text": "Works on compilers",
                "kind": "fact",
                "tags": ["work"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let (status, filtered) = get_request(
            &app,
            "/api/v1/memories?kind=preference&tag=drinks&source=conversation&pinned=true&q=coffee&limit=1&offset=0",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{filtered}");
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["data"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["has_more"], false);
        assert_eq!(filtered["data"][0]["text"], "Prefers dark roast coffee");

        // A non-matching query still reports the correct filtered total.
        let (_, none) = get_request(&app, "/api/v1/memories?q=absent").await;
        assert_eq!(none["total"], 0);
        assert_eq!(none["data"], json!([]));

        let id = first["id"].as_str().unwrap();
        let (status, updated) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/memories/{id}"),
            json!({
                "kind": "fact",
                "tags": ["drinks", "espresso"],
                "pinned": false,
                "source": "manual"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["kind"], "fact");
        assert_eq!(updated["tags"], json!(["drinks", "espresso"]));
        assert_eq!(updated["pinned"], false);
        assert_eq!(updated["source"], "manual");

        let (_, paged) = get_request(&app, "/api/v1/memories?limit=1&offset=1").await;
        assert_eq!(paged["total"], 2);
        assert_eq!(paged["data"].as_array().unwrap().len(), 1);
        assert_eq!(paged["has_more"], false);
    }

    #[tokio::test]
    async fn auth_session_access_pairing_scope_ping_and_device_revoke() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let user = state.db.create_user("Ana", false).await.unwrap();
        let pairing = state
            .db
            .create_pairing_request_for(
                &user.id,
                "Ana phone",
                &[crate::client_auth::ClientScope::Inference],
                300,
            )
            .await
            .unwrap();
        let claimed = state
            .db
            .claim_pairing_request_named(&pairing.request.id, &pairing.code, Some("Ana phone"))
            .await
            .unwrap();
        let app = router(state.clone());

        let (status, session) = get_request(&app, "/api/v1/auth/session").await;
        assert_eq!(status, StatusCode::OK, "{session}");
        assert_eq!(session["access"]["can_manage"], true);
        assert_eq!(session["access"]["role"], "admin");
        assert!(session["access"]["allowed_scopes"].is_array());
        assert!(session["access"]["membership"].is_object());
        assert!(session["access"]["device"].is_object());
        assert!(session["access"]["principal"].is_object());
        assert_eq!(session["access"]["data_scope"]["private_to_user"], true);
        assert!(session["daemon"]["computer_name"].is_string());
        let computer_name = session["daemon"]["computer_name"]
            .as_str()
            .unwrap()
            .to_owned();

        let (status, info) = get_request(&app, "/api/v1/daemon/info").await;
        assert_eq!(status, StatusCode::OK);
        let instance_id = info["daemon"]["instance_id"].as_str().unwrap();
        let (status, ping) = get_request(
            &app,
            &format!("/api/v1/daemon/ping?expected_instance_id={instance_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ping}");
        assert_eq!(ping["status"], "connected");
        assert_eq!(ping["restarted"], false);
        assert!(ping["started_at_ms"].is_i64());
        let (status, mismatch) = get_request(
            &app,
            "/api/v1/daemon/ping?expected_instance_id=someone-else",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{mismatch}");
        assert_eq!(mismatch["error"]["code"], "identity_changed");

        let (status, created) = json_request(
            &app,
            "POST",
            "/api/v1/auth/pairings",
            json!({
                "client_name": "Tablet",
                "scopes": ["inference"],
                "user_id": user.id
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert!(created["warnings"].is_array());
        assert!(created["previewReachability"]["advice"].is_string());
        assert_eq!(created["data_scope"]["user_id"], user.id);
        assert_eq!(created["data_scope"]["private_to_user"], true);
        assert_eq!(created["data_scope"]["scopes"][0]["scope"], "inference");

        let (status, renamed) = json_request(
            &app,
            "PUT",
            "/api/v1/daemon/name",
            json!({ "name": null, "reset_to_computer_name": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{renamed}");
        assert_eq!(renamed["display_name"], computer_name);
        assert_eq!(renamed["custom_name"], false);

        let (status, invalid_port) = json_request(
            &app,
            "POST",
            "/api/v1/daemon/local-api",
            json!({
                "enabled": true,
                "localhost_only": true,
                "require_api_key": true,
                "port": 70000
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid_port}");
        assert_eq!(invalid_port["error"]["code"], "invalid_port");
        assert_eq!(invalid_port["error"]["details"]["max"], 65535);

        let (status, revoked) = json_request(
            &app,
            "DELETE",
            &format!("/api/v1/auth/users/{}/devices", user.id),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{revoked}");
        assert_eq!(revoked["revoked"], 1);
        assert_eq!(revoked["device_ids"][0], claimed.client.id);
    }

    #[tokio::test]
    async fn conversation_search_snippets_and_message_pagination() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state);

        let (status, conversation) =
            json_request(&app, "POST", "/api/v1/conversations", json!({})).await;
        assert_eq!(status, StatusCode::CREATED, "{conversation}");
        assert_eq!(conversation["title"], "New conversation");
        let id = conversation["id"].as_str().unwrap();
        let mut message_ids = Vec::new();
        for content in ["first message", "the needle is here", "third message"] {
            let (status, message) = json_request(
                &app,
                "POST",
                &format!("/api/v1/conversations/{id}/messages"),
                json!({ "role": "user", "content": content, "parent_id": null }),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{message}");
            message_ids.push(message["id"].as_str().unwrap().to_owned());
        }
        let (status, updated) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/conversations/{id}/messages/{}", message_ids[1]),
            json!({ "metadata": { "reasoning_content": "a private thought" } }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["reasoning"], "a private thought");

        let (status, page) = get_request(
            &app,
            &format!("/api/v1/conversations/{id}/messages?limit=2&offset=0"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["total"], 3);
        assert_eq!(page["has_more"], true);
        assert_eq!(page["data"].as_array().unwrap().len(), 2);
        assert_eq!(page["data"][1]["reasoning"], "a private thought");
        let (_, tail) = get_request(
            &app,
            &format!("/api/v1/conversations/{id}/messages?limit=2&offset=2"),
        )
        .await;
        assert_eq!(tail["has_more"], false);
        assert_eq!(tail["data"].as_array().unwrap().len(), 1);

        let (status, found) = get_request(&app, "/api/v1/conversations/search?q=needle").await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["matches"].as_array().unwrap().len(), 1);
        assert_eq!(found["matches"][0]["message_id"], message_ids[1]);
        assert_eq!(found["matches"][0]["conversation_id"], id);
        assert!(
            found["matches"][0]["snippet"]
                .as_str()
                .unwrap()
                .contains("needle")
        );
        assert_eq!(found["data"][0]["matches"][0]["message_id"], message_ids[1]);

        let (status, previews) = get_request(
            &app,
            "/api/v1/conversations/search?q=message&message_previews=true",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{previews}");
        assert_eq!(previews["data"].as_array().unwrap().len(), 1);
        assert_eq!(previews["data"][0]["id"], id);
        assert_eq!(previews["data"][0]["title"], "New conversation");
        assert_eq!(
            previews["data"][0]["matches"][0]["message_id"],
            message_ids[2]
        );

        let (_, listed) = get_request(&app, "/api/v1/conversations?q=needle").await;
        assert_eq!(listed["data"].as_array().unwrap().len(), 1);
        assert_eq!(listed["data"][0]["id"], id);
        assert_eq!(listed["data"][0]["matches"].as_array().unwrap().len(), 1);

        let (status, compact) =
            get_request(&app, "/api/v1/conversations?q=needle&include_matches=false").await;
        assert_eq!(status, StatusCode::OK, "{compact}");
        assert_eq!(compact["data"].as_array().unwrap().len(), 1);
        assert_eq!(compact["data"][0]["id"], id);
        assert!(compact["data"][0].get("matches").is_none());
        assert!(compact.get("matches").is_none());
        let (_, absent) = get_request(
            &app,
            "/api/v1/conversations?q=unmatched&include_matches=false",
        )
        .await;
        assert_eq!(absent["data"], json!([]));
    }

    #[tokio::test]
    async fn automation_schedules_context_pagination_timezone_and_once_validation() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state);

        let (status, overview) = get_request(&app, "/api/v1/automations/overview").await;
        assert_eq!(status, StatusCode::OK, "{overview}");
        assert!(overview["system_timezone"].is_string());
        assert!(overview["system_utc_offset_minutes"].is_i64());
        assert!(overview["system_utc_offset"].is_string());
        assert!(overview["activity_total"].is_i64());
        assert!(overview["dream_history_total"].is_i64());
        let system_timezone = overview["system_timezone"].clone();
        let system_offset = overview["system_utc_offset_minutes"].clone();

        let (status, job) = json_request(
            &app,
            "POST",
            "/api/v1/automations/jobs",
            json!({
                "name": "Daily review",
                "prompt": "Check things",
                "schedule_kind": "daily",
                "daily_hour": 12,
                "daily_minute": 5,
                "enabled": false,
                "allowed_tools": ["web_search"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{job}");
        let job_id = job["id"].as_str().unwrap().to_owned();

        let (status, listed) = get_request(&app, "/api/v1/automations/jobs?limit=1&offset=0").await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(listed["total"], 1);
        let entry = &listed["data"][0];
        assert_eq!(entry["owner"]["name"], "Owner");
        assert_eq!(entry["effective_model"], Value::Null);
        assert_eq!(entry["effective_tools"], json!(["web_search"]));
        assert_eq!(entry["tool_count"], 1);
        assert!(entry["schedule_summary"].is_string());
        assert!(entry.get("zot").is_some());

        let (status, detail) =
            get_request(&app, &format!("/api/v1/automations/jobs/{job_id}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["job"]["id"], job_id);
        assert!(detail["settings"]["timezone"].is_string());

        // A one-time schedule needs a future run_at_ms, both on create and update.
        let (status, missing_once) = json_request(
            &app,
            "POST",
            "/api/v1/automations/jobs",
            json!({
                "name": "Once",
                "prompt": "Do it",
                "schedule_kind": "once",
                "enabled": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_once}");
        let future = brazier_storage::automation_store::now_ms() + 3_600_000;
        let (status, once) = json_request(
            &app,
            "POST",
            "/api/v1/automations/jobs",
            json!({
                "name": "Once",
                "prompt": "Do it",
                "schedule_kind": "once",
                "run_at_ms": future,
                "enabled": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{once}");
        assert_eq!(once["next_run_at_ms"], future);
        let (status, patched) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/automations/jobs/{job_id}"),
            json!({ "schedule_kind": "once" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{patched}");

        let (status, updated) = json_request(
            &app,
            "PUT",
            "/api/v1/automations/settings",
            json!({ "window_start_hour": 9, "window_end_hour": 17 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["timezone"], system_timezone);
        assert_eq!(updated["utc_offset_minutes"], system_offset);

        let (status, explicit) = json_request(
            &app,
            "PUT",
            "/api/v1/automations/settings",
            json!({ "timezone": "Custom/Zone", "utc_offset_minutes": 90 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{explicit}");
        assert_eq!(explicit["timezone"], "Custom/Zone");
        assert_eq!(explicit["utc_offset_minutes"], 90);

        let (status, activity) =
            get_request(&app, "/api/v1/automations/activity?limit=1&offset=0").await;
        assert_eq!(status, StatusCode::OK, "{activity}");
        assert!(activity["total"].is_i64());
        let (status, dreams) =
            get_request(&app, "/api/v1/automations/dream/history?limit=1&offset=0").await;
        assert_eq!(status, StatusCode::OK, "{dreams}");
        assert!(dreams["total"].is_i64());
        assert!(dreams.get("dream_last_success_ms").is_some());
    }

    #[tokio::test]
    async fn runtimes_update_check_and_computer_setup_and_memories() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state);

        let (status, updates) =
            json_request(&app, "POST", "/api/v1/runtimes/check-updates", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{updates}");
        assert!(updates["data"].is_array());
        assert_eq!(updates["updates"], updates["data"]);
        assert!(updates["summary"]["total"].is_number());

        let (status, setup) = get_request(&app, "/api/v1/computer/setup").await;
        assert_eq!(status, StatusCode::OK, "{setup}");
        assert!(setup["recipes"].as_array().is_some_and(|r| !r.is_empty()));
        if setup["recommended"].is_object() {
            for recipe in setup["recipes"].as_array().unwrap() {
                let local = if recipe["gguf_repo"] == setup["recommended"]["repo_id"] {
                    &setup["recommended"]
                } else {
                    &recipe["local"]
                };
                assert_eq!(local["repo_id"], recipe["gguf_repo"]);
                assert!(local["files"][0].is_string());
                assert!(local["companion_files"][0].is_string());
            }
        }
        assert!(setup["adapters"].is_array());
        assert!(setup["os_permissions"].is_object());
        assert!(setup["browser"]["available"].is_boolean());
        assert!(
            setup["browser"]["requirement"]
                .as_str()
                .is_some_and(|text| text.contains("Chromium"))
        );
        // Without proof from the local app, nothing starts a desktop that can
        // run commands.
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/computer/sessions")
            .header("content-type", "application/json")
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_000))))
            .body(Body::from(json!({ "target": "isolated" }).to_string()))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            if cfg!(windows) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::FORBIDDEN
            }
        );

        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/computer/sessions",
            json!({ "title": "Memory test", "target": "desktop" }),
        )
        .await;
        if status == StatusCode::BAD_REQUEST && cfg!(windows) {
            return;
        }
        assert_eq!(status, StatusCode::OK, "{session}");
        let id = session["id"].as_str().unwrap();
        let (status, saved) = json_request(
            &app,
            "PUT",
            &format!("/api/v1/computer/sessions/{id}/memories"),
            json!({ "memories": ["fact one", "fact two", "fact one"] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["memories"], json!(["fact one", "fact two"]));

        let (_, listed) =
            get_request(&app, &format!("/api/v1/computer/sessions/{id}/memories")).await;
        assert_eq!(listed["memories"], json!(["fact one", "fact two"]));

        let (status, history) =
            get_request(&app, &format!("/api/v1/computer/sessions/{id}/history")).await;
        assert_eq!(status, StatusCode::OK, "{history}");
        assert_eq!(history["memories"], json!(["fact one", "fact two"]));
        assert!(history["steps"].is_array());

        let (status, cleared) = json_request(
            &app,
            "DELETE",
            &format!("/api/v1/computer/sessions/{id}/memories"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert_eq!(cleared["memories"], json!([]));
    }

    #[test]
    fn fit_json_reports_fit_levels_and_unknown() {
        let fits = fit_json(Some(16_000_000_000), Some(8_000_000_000));
        assert_eq!(fits["level"], "fits");
        assert_eq!(fits["fits"], true);
        let tight = fit_json(Some(16_000_000_000), Some(15_000_000_000));
        assert_eq!(tight["level"], "tight");
        assert_eq!(tight["tight"], true);
        let too_large = fit_json(Some(16_000_000_000), Some(20_000_000_000));
        assert_eq!(too_large["level"], "too_large");
        assert_eq!(too_large["fits"], false);
        let unknown = fit_json(None, Some(1));
        assert_eq!(unknown["level"], "unknown");
    }

    async fn get_request(app: &Router, uri: &str) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, parsed)
    }

    async fn request_with_api_key(
        app: &Router,
        method: &str,
        uri: &str,
        body: Value,
        api_key: &str,
    ) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {api_key}"))
                    .header("x-brazier-local-control", "test-local-control")
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_001))))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, parsed)
    }

    // A scheduled run that never records its outcome (the daemon stopped
    // mid-run) used to leave the job due at an occurrence key that was
    // already taken, so it never ran again.
    #[tokio::test]
    async fn a_scheduled_job_whose_run_was_interrupted_runs_again() {
        use brazier_protocol::automations::CreateScheduledJob;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let job = state
            .db
            .create_scheduled_job(
                ADMIN,
                CreateScheduledJob {
                    name: "Morning check".into(),
                    agent_id: None,
                    kind: "agent_prompt".into(),
                    prompt: "Check".into(),
                    model: None,
                    allowed_tools: Vec::new(),
                    schedule_kind: "interval".into(),
                    interval_minutes: Some(60),
                    daily_hour: None,
                    daily_minute: None,
                    run_at_ms: None,
                    missed_policy: "coalesce".into(),
                    enabled: true,
                },
            )
            .await
            .unwrap();
        let now = brazier_storage::automation_store::now_ms();
        let due = now - 1_000;
        state
            .db
            .record_scheduled_job_outcome(ADMIN, &job.id, "completed", None, None, Some(due), false)
            .await
            .unwrap();
        let job = state.db.get_scheduled_job(ADMIN, &job.id).await.unwrap();
        // The occurrence was taken by a run the daemon never finished.
        state
            .db
            .enqueue_automation_task(
                ADMIN,
                &format!("job:{}:{}:{due}", job.id, job.revision),
                "scheduled_job",
                None,
                None,
                Some(&job.id),
            )
            .await
            .unwrap();
        state.db.interrupt_running_automation_tasks().await.unwrap();

        let started = crate::automations::dispatch_due_job(&state, ADMIN, &job, due, now, 0)
            .await
            .unwrap();
        assert!(!started);
        let after = state.db.get_scheduled_job(ADMIN, &job.id).await.unwrap();
        assert!(after.next_run_at_ms.is_some_and(|next| next > now));

        // The next occurrence starts, and is reserved before the run begins.
        let due = after.next_run_at_ms.unwrap();
        let later = due + 1_000;
        let started = crate::automations::dispatch_due_job(&state, ADMIN, &after, due, later, 0)
            .await
            .unwrap();
        assert!(started);
        let reserved = state.db.get_scheduled_job(ADMIN, &job.id).await.unwrap();
        assert!(reserved.next_run_at_ms.is_some_and(|next| next > later));
    }

    // A one-off job has no later occurrence to move to, so one whose only run
    // was interrupted must not stay due at a taken key forever: like a
    // recurring job's interrupted occurrence, it is not run again, and it is
    // switched off and shown as interrupted.
    #[tokio::test]
    async fn a_one_off_job_whose_run_was_interrupted_is_not_left_due() {
        use brazier_protocol::automations::CreateScheduledJob;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let due = brazier_storage::automation_store::now_ms() + 60_000;
        let job = state
            .db
            .create_scheduled_job(
                ADMIN,
                CreateScheduledJob {
                    name: "Send the report".into(),
                    agent_id: None,
                    kind: "agent_prompt".into(),
                    prompt: "Send".into(),
                    model: None,
                    allowed_tools: Vec::new(),
                    schedule_kind: "once".into(),
                    interval_minutes: None,
                    daily_hour: None,
                    daily_minute: None,
                    run_at_ms: Some(due),
                    missed_policy: "coalesce".into(),
                    enabled: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(job.next_run_at_ms, Some(due));
        // The occurrence was taken by a run the daemon never finished.
        state
            .db
            .enqueue_automation_task(
                ADMIN,
                &format!("job:{}:{}:{due}", job.id, job.revision),
                "scheduled_job",
                None,
                None,
                Some(&job.id),
            )
            .await
            .unwrap();
        state.db.interrupt_running_automation_tasks().await.unwrap();

        let now = due + 1_000;
        let started = crate::automations::dispatch_due_job(&state, ADMIN, &job, due, now, 0)
            .await
            .unwrap();
        assert!(!started);
        let after = state.db.get_scheduled_job(ADMIN, &job.id).await.unwrap();
        assert_eq!(after.next_run_at_ms, None);
        assert!(!after.enabled);
        assert_eq!(after.last_status.as_deref(), Some("interrupted"));
    }

    // A one-off job leaves the due list as soon as its run is taken.
    #[tokio::test]
    async fn a_one_off_job_is_reserved_before_it_runs() {
        use brazier_protocol::automations::CreateScheduledJob;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let due = brazier_storage::automation_store::now_ms() + 60_000;
        let job = state
            .db
            .create_scheduled_job(
                ADMIN,
                CreateScheduledJob {
                    name: "Send the report".into(),
                    agent_id: None,
                    kind: "agent_prompt".into(),
                    prompt: "Send".into(),
                    model: None,
                    allowed_tools: Vec::new(),
                    schedule_kind: "once".into(),
                    interval_minutes: None,
                    daily_hour: None,
                    daily_minute: None,
                    run_at_ms: Some(due),
                    missed_policy: "coalesce".into(),
                    enabled: true,
                },
            )
            .await
            .unwrap();
        let started = crate::automations::dispatch_due_job(&state, ADMIN, &job, due, due + 1, 0)
            .await
            .unwrap();
        assert!(started);
        let reserved = state.db.get_scheduled_job(ADMIN, &job.id).await.unwrap();
        assert_eq!(reserved.next_run_at_ms, None);
        assert!(reserved.enabled);
        assert_eq!(reserved.last_status, None);
    }

    // A Zot reply that fails while streaming is reported once.
    #[tokio::test]
    async fn a_zot_reply_that_fails_mid_stream_sends_one_error() {
        use brazier_protocol::automations::UpdateAutomationSettings;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        // A server that is gone by the time the reply starts.
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        remote::upsert(
            &state.data_dir,
            remote::StoredConnection {
                id: "lab".into(),
                label: "Lab".into(),
                base_url: format!("http://{address}"),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        state
            .db
            .update_automation_settings(
                ADMIN,
                UpdateAutomationSettings {
                    enabled: Some(true),
                    persistent_agent_enabled: Some(true),
                    model_selection_policy: Some("configured_only".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let agent = state.db.list_persistent_agents(ADMIN).await.unwrap()[0]
            .id
            .clone();
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/automations/agents/{agent}/messages/stream"
                    ))
                    .header("content-type", "application/json")
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_000))))
                    .body(Body::from(
                        json!({"content": "Hi", "model": "remote:lab/plain-name"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let events: Vec<Value> = String::from_utf8_lossy(&body)
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .collect();
        assert!(
            events.iter().any(|event| event["type"] == "user_message"),
            "the reply must have started: {events:?}"
        );
        let errors = events
            .iter()
            .filter(|event| event["type"] == "error")
            .count();
        assert_eq!(errors, 1, "{events:?}");
    }

    // A daily job's next run is a local time, so moving the time zone moves it.
    #[tokio::test]
    async fn changing_the_time_zone_moves_daily_jobs() {
        use brazier_protocol::automations::{CreateScheduledJob, UpdateAutomationSettings};
        use brazier_storage::automation_store::compute_next_run_ms;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let job = |schedule_kind: &str| CreateScheduledJob {
            name: format!("{schedule_kind} check"),
            agent_id: None,
            kind: "agent_prompt".into(),
            prompt: "Check".into(),
            model: None,
            allowed_tools: Vec::new(),
            schedule_kind: schedule_kind.into(),
            interval_minutes: Some(60),
            daily_hour: Some(9),
            daily_minute: Some(0),
            run_at_ms: None,
            missed_policy: "coalesce".into(),
            enabled: true,
        };
        let daily = state
            .db
            .create_scheduled_job(ADMIN, job("daily"))
            .await
            .unwrap();
        let interval = state
            .db
            .create_scheduled_job(ADMIN, job("interval"))
            .await
            .unwrap();
        state
            .db
            .update_automation_settings(
                ADMIN,
                UpdateAutomationSettings {
                    timezone: Some("America/Denver".into()),
                    utc_offset_minutes: Some(-420),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let now = brazier_storage::automation_store::now_ms();
        let moved = state.db.get_scheduled_job(ADMIN, &daily.id).await.unwrap();
        assert_eq!(
            moved.next_run_at_ms,
            compute_next_run_ms("daily", None, Some(9), Some(0), None, -420, now)
        );
        let kept = state
            .db
            .get_scheduled_job(ADMIN, &interval.id)
            .await
            .unwrap();
        assert_eq!(kept.next_run_at_ms, interval.next_run_at_ms);
    }

    // The scheduler follows the host's clock: when the host's offset moves
    // (daylight saving, or a new time zone) the saved one follows it and
    // daily jobs move to the same local time.
    #[tokio::test]
    async fn scheduler_tick_follows_the_host_clock() {
        use brazier_protocol::automations::{CreateScheduledJob, UpdateAutomationSettings};
        use brazier_storage::automation_store::{compute_next_run_ms, now_ms};
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        state
            .db
            .update_automation_settings(
                ADMIN,
                UpdateAutomationSettings {
                    timezone: Some("MST".into()),
                    utc_offset_minutes: Some(-420),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let job = state
            .db
            .create_scheduled_job(
                ADMIN,
                CreateScheduledJob {
                    name: "Morning check".into(),
                    agent_id: None,
                    kind: "agent_prompt".into(),
                    prompt: "Check".into(),
                    model: None,
                    allowed_tools: Vec::new(),
                    schedule_kind: "daily".into(),
                    interval_minutes: None,
                    daily_hour: Some(9),
                    daily_minute: Some(0),
                    run_at_ms: None,
                    missed_policy: "coalesce".into(),
                    enabled: true,
                },
            )
            .await
            .unwrap();
        let before = now_ms();
        crate::automations::tick_user(&state, ADMIN, -360)
            .await
            .unwrap();
        let after = now_ms();
        let settings = state.db.automation_settings(ADMIN).await.unwrap();
        assert_eq!(settings.utc_offset_minutes, -360);
        assert_ne!(settings.timezone, "MST");
        let moved = state.db.get_scheduled_job(ADMIN, &job.id).await.unwrap();
        let expected = |now| compute_next_run_ms("daily", None, Some(9), Some(0), None, -360, now);
        assert!(
            [expected(before), expected(after)].contains(&moved.next_run_at_ms),
            "{:?} was not moved to 09:00 at UTC-6",
            moved.next_run_at_ms
        );
        assert_ne!(moved.next_run_at_ms, job.next_run_at_ms);
    }

    // A daemon listening on `::` sees a local client that dialled 127.0.0.1
    // as an IPv4-mapped IPv6 peer.
    #[test]
    fn an_ipv4_mapped_loopback_peer_is_loopback() {
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:5000".parse().unwrap();
        assert!(client_is_loopback(&ClientAddr(Some(mapped))));
        let remote: SocketAddr = "[::ffff:192.168.1.5]:5000".parse().unwrap();
        assert!(!client_is_loopback(&ClientAddr(Some(remote))));
    }

    // Desktop dictation runs up to 60 s and is sent as base64 WAV in JSON,
    // about 2.6 MB, which is over axum's 2 MiB default body limit.
    #[tokio::test]
    async fn a_minute_of_dictation_fits_the_transcription_body_limit() {
        use base64::Engine as _;
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state);
        let pcm = vec![0_u8; 60 * 32_000];
        let body = json!({
            "file_base64": base64::engine::general_purpose::STANDARD.encode(&pcm),
            "mime_type": "audio/wav",
            "stream": false,
        });
        let (status, _) = json_request(&app, "POST", "/v1/audio/transcriptions", body).await;
        assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn absent_peer_metadata_is_not_treated_as_loopback() {
        assert!(!client_is_loopback(&ClientAddr(None)));
        assert!(client_is_loopback(&ClientAddr(Some(SocketAddr::from((
            [127, 0, 0, 1],
            7614,
        ))))));
    }

    #[tokio::test]
    async fn daemon_info_is_authenticated_and_describes_the_versioned_boundary() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["test-service-key".into()];
        let app = router(state);

        let (status, _) = get_request(&app, "/api/v1/daemon/info").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/daemon/info")
                    .header("authorization", "Bearer test-service-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let info: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(info["product"], "brazier");
        assert_eq!(info["management_api"]["major"], 1);
        assert_eq!(info["openai_api"]["responses"], "/v1/responses");
        assert!(info["daemon"]["instance_id"].as_str().is_some());
        assert_eq!(info["daemon"]["display_name"], "Brazier daemon");
        assert_eq!(info["daemon"]["platform"], std::env::consts::OS);
        assert_eq!(info["daemon"]["architecture"], std::env::consts::ARCH);
    }

    #[tokio::test]
    async fn any_configured_api_key_authenticates_but_unknown_ones_do_not() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["key-one".into(), "key-two".into()];
        let app = router(state);

        for key in ["key-one", "key-two"] {
            let (status, _) = get_request(&app, "/api/v1/daemon/info").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/v1/daemon/info")
                        .header("authorization", format!("Bearer {key}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/daemon/info")
                    .header("authorization", "Bearer key-three")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn request_cancel_interrupts_video_preparation_before_engine_registration() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let auth = AuthContext::owner("Test");
        let active = generation_turn(&state, &auth).await.unwrap();
        let id = Uuid::new_v4();
        let request = state.video_requests.start(&auth.user_id, Some(id)).unwrap();
        let other = state.video_requests.start(&auth.user_id, None).unwrap();
        let app = router(state.clone());
        let mut prepared = Box::pin(video_preparation(
            &request.cancel,
            std::future::pending::<ApiResult<()>>(),
        ));
        assert!(futures::poll!(&mut prepared).is_pending());
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/generate/cancel",
            json!({"request_id": id}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["cancelled"], true);
        assert_eq!(prepared.await.unwrap_err().status, StatusCode::CONFLICT);
        assert!(other.cancel.check().is_ok());
        drop((active, request));
        let (_, body) = json_request(
            &app,
            "POST",
            "/api/v1/generate/cancel",
            json!({"request_id": id}),
        )
        .await;
        assert_eq!(body["cancelled"], false);
    }

    #[tokio::test]
    async fn manual_model_refresh_rescans_the_library_only_for_managers() {
        use crate::client_auth::ClientScope;
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let pairing = state
            .db
            .create_pairing_request("Chat", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let client = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        let app = router(state);
        let models = async |path: &str, key: &str| {
            let (status, body) = request_with_api_key(&app, "GET", path, Value::Null, key).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == "sdcpp-image:test/model")
        };
        assert!(!models("/v1/models", "owner-key").await);
        let model = sdcpp::image_root(dir.path()).join("test/model");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("model.gguf"), b"weights").unwrap();
        std::fs::write(
            model.join("manifest.json"),
            br#"{"modality":"image","args":{},"single_file":"model.gguf","supports_init_image":false}"#,
        ).unwrap();
        assert!(!models("/v1/models", "owner-key").await);
        assert!(!models("/v1/models?refresh=true", &client.api_key).await);
        assert!(models("/v1/models?refresh=true", "owner-key").await);
        assert!(models("/v1/models", &client.api_key).await);
    }

    #[tokio::test]
    async fn paired_inference_client_can_read_default_model_conditioning() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let model = sdcpp::image_root(dir.path()).join("test/model");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("model.gguf"), b"weights").unwrap();
        std::fs::write(
            model.join("manifest.json"),
            br#"{"modality":"image","args":{},"single_file":"model.gguf","supports_init_image":false}"#,
        )
        .unwrap();
        let id = "sdcpp-image:test/model";
        let mut settings = state.runtime.settings().await;
        settings.default_image_gen_model = Some(id.into());
        state.runtime.update_settings(settings).await.unwrap();

        let pairing = state
            .db
            .create_pairing_request(
                "Generate",
                &[crate::client_auth::ClientScope::Inference],
                60,
            )
            .await
            .unwrap();
        let client = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        let app = router(state);
        let (status, capabilities) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/capabilities",
            Value::Null,
            &client.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{capabilities}");
        assert_eq!(
            capabilities["features"]["generation_interfaces"]["image_gen"]["default_model_id"],
            id
        );
        let (status, models) =
            request_with_api_key(&app, "GET", "/v1/models", Value::Null, &client.api_key).await;
        assert_eq!(status, StatusCode::OK, "{models}");
        assert!(
            models["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|model| { model["id"] == id && model["supports_init_image"] == false })
        );
    }

    #[tokio::test]
    async fn paired_management_client_cannot_delegate_scopes_it_lacks() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let bootstrap = state
            .db
            .create_pairing_request(
                "Management console",
                &[crate::client_auth::ClientScope::Management],
                60,
            )
            .await
            .unwrap();
        let management = state
            .db
            .claim_pairing_request(&bootstrap.request.id, &bootstrap.code)
            .await
            .unwrap();
        let app = router(state);

        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/auth/pairings",
            json!({
                "client_name": "Escalated client",
                "scopes": ["management", "agent"],
                "ttl_seconds": 60
            }),
            &management.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("only scopes it already holds")
        );

        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/auth/pairings",
            json!({
                "client_name": "Another management console",
                "scopes": ["management"],
                "ttl_seconds": 60
            }),
            &management.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/auth/pairings",
            json!({
                "client_name": "Owner-delegated client",
                "scopes": ["inference", "management", "agent"],
                "ttl_seconds": 60
            }),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn voice_session_access_is_isolated_between_users() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let other = state.db.create_user("Ben", false).await.unwrap();
        let first_pairing = state
            .db
            .create_pairing_request(
                "First voice client",
                &[crate::client_auth::ClientScope::Inference],
                60,
            )
            .await
            .unwrap();
        let first = state
            .db
            .claim_pairing_request(&first_pairing.request.id, &first_pairing.code)
            .await
            .unwrap();
        let second_pairing = state
            .db
            .create_pairing_request_for(
                &other.id,
                "Second voice client",
                &[crate::client_auth::ClientScope::Inference],
                60,
            )
            .await
            .unwrap();
        let second = state
            .db
            .claim_pairing_request(&second_pairing.request.id, &second_pairing.code)
            .await
            .unwrap();
        let admin = state.db.admin_user().await.unwrap();
        let first_auth = AuthContext::paired(first.client, &admin);
        let second_auth = AuthContext::paired(second.client, &other);
        let session_owner = first_auth.decision_actor_id().to_owned();

        assert!(
            require_voice_session_owner(&state, &first_auth, &session_owner)
                .await
                .is_ok()
        );
        let rejected = require_voice_session_owner(&state, &second_auth, &session_owner)
            .await
            .unwrap_err();
        assert_eq!(rejected.status, StatusCode::FORBIDDEN);
        // The owner key is the same user as the first device, so it shares
        // the session; it would not share one started by the other user.
        assert!(
            require_voice_session_owner(&state, &AuthContext::owner("owner"), &session_owner)
                .await
                .is_ok()
        );
        assert!(
            require_voice_session_owner(
                &state,
                &AuthContext::owner("owner"),
                second_auth.decision_actor_id()
            )
            .await
            .is_err()
        );

        let (audio, _audio_rx) = tokio::sync::mpsc::channel(1);
        let (_event_tx, events) = tokio::sync::mpsc::channel(1);
        let streaming = StreamingTranscriptionSession {
            user_id: first_auth.user_id.clone(),
            started: std::time::Instant::now(),
            audio: tokio::sync::Mutex::new(Some(audio)),
            events: tokio::sync::Mutex::new(Some(events)),
        };
        assert!(owns_streaming_transcription(&first_auth, &streaming));
        assert!(!owns_streaming_transcription(&second_auth, &streaming));
        assert!(owns_streaming_transcription(
            &AuthContext::owner("owner"),
            &streaming
        ));
    }

    #[tokio::test]
    async fn paired_voice_owner_revocation_invalidates_new_and_open_stream_authority() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let pairing = state
            .db
            .create_pairing_request(
                "Voice client",
                &[crate::client_auth::ClientScope::Inference],
                60,
            )
            .await
            .unwrap();
        let client = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap()
            .client;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let db = state.db.clone();
        let owner = client.id.clone();
        const UPSTREAM_PATH: &str = "/upstream";
        const STREAM_PATH: &str = "/stream";
        let app = Router::new()
            .route(
                UPSTREAM_PATH,
                get(|upgrade: axum::extract::WebSocketUpgrade| async move {
                    upgrade.on_upgrade(|mut socket| async move {
                        while let Some(Ok(message)) = socket.next().await {
                            if socket.send(message).await.is_err() {
                                break;
                            }
                        }
                    })
                }),
            )
            .route(
                STREAM_PATH,
                get(move |upgrade: axum::extract::WebSocketUpgrade| async move {
                    upgrade_voice_stream(
                        upgrade,
                        &format!("ws://{address}{UPSTREAM_PATH}"),
                        voice_stream_protocol("test-ticket"),
                        db,
                        owner,
                        None,
                    )
                    .await
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("ws://{address}{STREAM_PATH}");
        let (mut socket, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        let message = tokio_tungstenite::tungstenite::Message::Binary(vec![1].into());
        socket.send(message.clone()).await.unwrap();
        let timeout = std::time::Duration::from_secs(3);
        assert_eq!(
            tokio::time::timeout(timeout, socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            message
        );

        let result = revoke_api_client(
            State(state.clone()),
            Extension(AuthContext::owner("owner")),
            Path(client.id.clone()),
        )
        .await;
        assert_eq!(result.unwrap(), StatusCode::NO_CONTENT);
        assert!(matches!(
            tokio::time::timeout(timeout, socket.next()).await.unwrap(),
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
        ));
        let reconnect = tokio_tungstenite::connect_async(&url).await.unwrap_err();
        assert!(matches!(
            reconnect,
            tokio_tungstenite::tungstenite::Error::Http(response)
                if response.status() == StatusCode::UNAUTHORIZED
        ));
        assert!(voice_owner_is_active(&state.db, "owner").await);
        server.abort();
    }

    #[tokio::test]
    async fn ticketed_voice_streams_follow_the_shared_listener_policy() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let db = &state.db;
        let app_key = db.create_app_key("Voice app").await.unwrap();
        let invite = db
            .create_pairing_request("Tablet", &[crate::client_auth::ClientScope::Inference], 60)
            .await
            .unwrap();
        let device = db
            .claim_pairing_request(&invite.request.id, &invite.code)
            .await
            .unwrap();
        let tickets = Arc::new(voice::VoiceStreamTickets::default());
        let app_protocol = voice_stream_protocol(&tickets.issue(&app_key.client.id));
        let owner_protocol = voice_stream_protocol(&tickets.issue("owner"));
        let device_auth =
            AuthContext::paired(device.client.clone(), &db.admin_user().await.unwrap());
        require_voice_session_owner(&state, &device_auth, "owner")
            .await
            .unwrap();
        let device_protocol =
            voice_stream_protocol(&tickets.issue(device_auth.decision_actor_id()));
        let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        const UPSTREAM_PATH: &str = "/api/chat";
        let upstream = tokio::spawn(async move {
            let upstream_app = Router::new().route(
                UPSTREAM_PATH,
                get(|upgrade: axum::extract::WebSocketUpgrade| async move {
                    upgrade.on_upgrade(|mut socket| async move {
                        while let Some(Ok(message)) = socket.next().await {
                            if socket.send(message).await.is_err() {
                                break;
                            }
                        }
                    })
                }),
            );
            axum::serve(upstream_listener, upstream_app).await.unwrap();
        });
        const STREAM_PATH: &str = "/api/v1/voice/sessions/local/stream";
        let app = Router::new().route(
            STREAM_PATH,
            get({
                let state = state.clone();
                move |headers: HeaderMap,
                      extensions: axum::http::Extensions,
                      upgrade: axum::extract::WebSocketUpgrade| {
                    let state = state.clone();
                    let tickets = tickets.clone();
                    async move {
                        let (protocol, permit) =
                            authorize_voice_ticket(&state, &tickets, &headers, &extensions).await?;
                        upgrade_voice_stream(
                            upgrade,
                            &format!("ws://{upstream_addr}{UPSTREAM_PATH}"),
                            protocol,
                            state.db,
                            "owner".into(),
                            permit,
                        )
                        .await
                    }
                }
            }),
        );
        let controller =
            crate::remote_access::RemoteAccess::new(dir.path().into(), app, None, None);
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let mut settings = crate::remote_access::OpenAiServer {
            enabled: true,
            localhost_only: false,
            require_api_key: true,
            port,
            allow_insecure_remote: false,
        };
        controller.configure_server(db, settings).await.unwrap();
        let connect = |protocol: &str| {
            use tokio_tungstenite::tungstenite::client::IntoClientRequest;
            let mut request = format!("ws://127.0.0.1:{port}{STREAM_PATH}")
                .into_client_request()
                .unwrap();
            request
                .headers_mut()
                .insert(header::SEC_WEBSOCKET_PROTOCOL, protocol.parse().unwrap());
            tokio_tungstenite::connect_async(request)
        };
        let (mut app, _) = connect(&app_protocol).await.unwrap();
        let (mut paired, _) = connect(&device_protocol).await.unwrap();
        settings.enabled = false;
        controller.configure_server(db, settings).await.unwrap();
        let timeout = std::time::Duration::from_secs(3);
        assert!(matches!(
            tokio::time::timeout(timeout, app.next()).await.unwrap(),
            None | Some(Err(_))
        ));
        for protocol in [&app_protocol, &owner_protocol] {
            assert!(
                matches!(connect(protocol).await.unwrap_err(), tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == StatusCode::NOT_FOUND)
            );
        }
        let (new_paired, _) = connect(&device_protocol).await.unwrap();
        drop(new_paired);
        let message = tokio_tungstenite::tungstenite::Message::Binary(vec![1].into());
        paired.send(message.clone()).await.unwrap();
        assert_eq!(
            tokio::time::timeout(timeout, paired.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            message
        );
        revoke_api_client(
            State(state.clone()),
            Extension(AuthContext::owner("owner")),
            Path(device.client.id),
        )
        .await
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(timeout, paired.next()).await.unwrap(),
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
        ));
        assert!(
            matches!(connect(&device_protocol).await.unwrap_err(), tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == StatusCode::UNAUTHORIZED)
        );
        upstream.abort();
    }

    #[tokio::test]
    async fn a_device_can_receive_success_when_revoking_its_own_key() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let invite = state
            .db
            .create_pairing_request("Tablet", &[crate::client_auth::ClientScope::Management], 60)
            .await
            .unwrap();
        let device = state
            .db
            .claim_pairing_request(&invite.request.id, &invite.code)
            .await
            .unwrap();
        let app = router(state);
        let path = format!("/api/v1/auth/clients/{}", device.client.id);
        let (status, _) =
            request_with_api_key(&app, "DELETE", &path, Value::Null, &device.api_key).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/daemon/info",
            Value::Null,
            &device.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn revoking_an_earlier_client_does_not_cut_off_a_reused_connection() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let first = state.db.create_app_key("First client").await.unwrap();
        let second = state.db.create_app_key("Second client").await.unwrap();
        let app = Router::new()
            .route("/v1/peer", get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }))
            .route("/v1/stream", get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                Sse::new(stream! {
                    yield Ok::<_, std::convert::Infallible>(Event::default().data(peer.to_string()));
                    std::future::pending::<()>().await;
                })
            }))
            .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let peer = client
            .get(format!("{origin}/v1/peer"))
            .bearer_auth(first.api_key)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let mut response = client
            .get(format!("{origin}/v1/stream"))
            .bearer_auth(second.api_key)
            .send()
            .await
            .unwrap();
        let chunk = response.chunk().await.unwrap().unwrap();
        assert_eq!(chunk, format!("data: {peer}\n\n"));
        let revoke = |id| {
            revoke_api_client(
                State(state.clone()),
                Extension(AuthContext::owner("owner")),
                Path(id),
            )
        };
        revoke(first.client.id).await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), response.chunk())
                .await
                .is_err()
        );
        revoke(second.client.id).await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(3), response.chunk())
                .await
                .unwrap()
                .is_err()
        );
        server.abort();
    }

    #[tokio::test]
    async fn remote_server_shutdown_and_device_revocation_interrupt_only_their_streams() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let pair = state
            .db
            .create_pairing_request("Tablet", &[crate::client_auth::ClientScope::Inference], 60)
            .await
            .unwrap();
        let paired = state
            .db
            .claim_pairing_request(&pair.request.id, &pair.code)
            .await
            .unwrap();
        let pending = state
            .db
            .create_pairing_request(
                "Pending tablet",
                &[crate::client_auth::ClientScope::Inference],
                60,
            )
            .await
            .unwrap();
        let app_key = state.db.create_app_key("OpenAI app").await.unwrap();
        let app = Router::new()
            .route(
                "/v1/test",
                get(|| async {
                    Sse::new(stream! {
                        yield Ok::<_, std::convert::Infallible>(Event::default().data("started"));
                        std::future::pending::<()>().await;
                    })
                }),
            )
            .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));
        let controller =
            crate::remote_access::RemoteAccess::new(dir.path().into(), app, None, None);
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let mut settings = crate::remote_access::OpenAiServer {
            enabled: true,
            localhost_only: false,
            require_api_key: true,
            port,
            allow_insecure_remote: false,
        };
        controller
            .configure_server(&state.db, settings)
            .await
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{port}/v1/test");
        let timeout = std::time::Duration::from_secs(3);
        let connect = |key: &str| client.get(&url).bearer_auth(key).send();
        let mut app_stream = tokio::time::timeout(timeout, connect(&app_key.api_key))
            .await
            .unwrap()
            .unwrap();
        let mut device_stream = tokio::time::timeout(timeout, connect(&paired.api_key))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            app_stream.chunk().await.unwrap().unwrap(),
            "data: started\n\n"
        );
        assert_eq!(
            device_stream.chunk().await.unwrap().unwrap(),
            "data: started\n\n"
        );
        assert!(
            controller
                .disable_from_connections(&state.db)
                .await
                .unwrap()
                .listening
        );
        assert!(
            state
                .db
                .claim_pairing_request(&pending.request.id, &pending.code)
                .await
                .is_err()
        );
        assert!(controller.server_settings(&state.db).await.unwrap().enabled);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), app_stream.chunk())
                .await
                .is_err()
        );
        settings.enabled = false;
        controller
            .configure_server(&state.db, settings)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(timeout, app_stream.chunk())
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(
            connect(&app_key.api_key).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        settings.enabled = true;
        settings.localhost_only = true;
        controller
            .configure_server(&state.db, settings)
            .await
            .unwrap();
        assert_eq!(
            connect(&app_key.api_key).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .get(&url)
                .bearer_auth(&app_key.api_key)
                .header("X-Forwarded-For", "192.0.2.1")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        settings.enabled = false;
        controller
            .configure_server(&state.db, settings)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), device_stream.chunk())
                .await
                .is_err()
        );
        assert_eq!(
            revoke_api_client(
                State(state.clone()),
                Extension(AuthContext::owner("owner")),
                Path(paired.client.id)
            )
            .await
            .unwrap(),
            StatusCode::NO_CONTENT
        );
        assert!(
            tokio::time::timeout(timeout, device_stream.chunk())
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(
            connect(&paired.api_key).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(
            !controller
                .disable_from_connections(&state.db)
                .await
                .unwrap()
                .listening
        );
    }

    #[tokio::test]
    async fn unnamed_pairing_accepts_a_device_name_without_consuming_invalid_claims() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let app = router(state);
        let (status, created) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/auth/pairings",
            json!({"scopes": ["inference"], "ttl_seconds": 60}),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["pairing"]["client_name"], "");
        let id = created["pairing"]["id"].as_str().unwrap();
        let code = &created["code"];
        let (status, preview) = json_request(
            &app,
            "POST",
            &format!("/api/v1/auth/pairings/{id}/preview"),
            json!({"code": code}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let identity = &preview["daemon"]["instance_id"];
        let (status, _) = json_request(&app, "POST", &format!("/api/v1/auth/pairings/{id}/claim"),
            json!({"code": code, "client_name": "x".repeat(81), "expected_daemon_instance_id": identity})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, issued) = json_request(&app, "POST", &format!("/api/v1/auth/pairings/{id}/claim"),
            json!({"code": code, "client_name": "Studio Mac", "expected_daemon_instance_id": identity})).await;
        assert_eq!(status, StatusCode::OK, "{issued}");
        assert_eq!(issued["client"]["name"], "Studio Mac");
        assert_eq!(issued["client"]["scopes"], json!(["inference"]));
        assert_eq!(issued["client"]["user_id"], created["pairing"]["user_id"]);
    }

    #[tokio::test]
    async fn pairing_scopes_and_live_revocation_are_enforced_over_http() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let app = router(state);

        let (status, probe) = json_request(
            &app,
            "POST",
            "/api/v1/auth/pairings/00000000-0000-0000-0000-000000000000/preview",
            json!({ "code": "" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(probe.get("boot_id").is_none());

        let (status, created) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/auth/pairings",
            json!({
                "client_name": "Inference tablet",
                "scopes": ["inference"],
                "ttl_seconds": 60
            }),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let pairing_id = created["pairing"]["id"].as_str().unwrap();
        let code = created["code"].as_str().unwrap();

        let (status, preview) = json_request(
            &app,
            "POST",
            &format!("/api/v1/auth/pairings/{pairing_id}/preview"),
            json!({ "code": code }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(probe["instance_id"], preview["daemon"]["instance_id"]);
        assert_eq!(preview["pairing"]["scopes"], json!(["inference"]));
        assert!(preview.get("api_key").is_none());
        assert!(preview.get("code").is_none());
        let (status, _) = json_request(
            &app,
            "POST",
            &format!("/api/v1/auth/pairings/{pairing_id}/claim"),
            json!({ "code": code, "expected_daemon_instance_id": "another-daemon" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, claimed) = json_request(
            &app,
            "POST",
            &format!("/api/v1/auth/pairings/{pairing_id}/claim"),
            json!({ "code": code, "expected_daemon_instance_id": preview["daemon"]["instance_id"] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
        let client_id = claimed["client"]["id"].as_str().unwrap();
        let client_key = claimed["api_key"].as_str().unwrap();

        let (status, info) =
            request_with_api_key(&app, "GET", "/api/v1/daemon/info", Value::Null, client_key).await;
        assert_eq!(status, StatusCode::OK, "{info}");
        assert_eq!(info["boot_id"], daemon_boot_id());
        assert_eq!(info["client"]["id"], client_id);
        assert_eq!(info["client"]["scopes"], json!(["inference"]));
        assert_eq!(info["client"]["owner"], false);

        let (status, _) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/conversations",
            Value::Null,
            client_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/models/prepare",
            json!({ "model_id": "missing-model", "mode": "chat" }),
            client_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/models/prepare",
            json!({ "model_id": "missing-model", "mode": "agent" }),
            client_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/runtime/settings",
            Value::Null,
            client_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("management")
        );
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/agent/capabilities",
            Value::Null,
            client_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, body) = json_request(
            &app,
            "POST",
            &format!("/api/v1/auth/pairings/{pairing_id}/claim"),
            json!({ "code": code }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (status, _) = request_with_api_key(
            &app,
            "DELETE",
            &format!("/api/v1/auth/clients/{client_id}"),
            Value::Null,
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/conversations",
            Value::Null,
            client_key,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn approval_decisions_record_the_authenticated_client_and_daemon() {
        let dir = tempdir().unwrap();
        let computer_session_id = "computer-session-audit";
        let workspace = tempdir().unwrap();
        let bootstrap_db = Database::open(&dir.path().join("brazier.sqlite"))
            .await
            .unwrap();
        let pairing = bootstrap_db
            .create_pairing_request(
                "Approval tablet",
                &[crate::client_auth::ClientScope::Agent],
                60,
            )
            .await
            .unwrap();
        let issued = bootstrap_db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        bootstrap_db
            .remember_agent_workspace(ADMIN, &workspace.path().display().to_string())
            .await
            .unwrap();
        bootstrap_db
            .set_remote_computer_use(ADMIN, true)
            .await
            .unwrap();
        let client_id = issued.client.id.clone();
        drop(bootstrap_db);
        tokio::fs::write(
            dir.path().join("computer_sessions.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "sessions": [{
                    "record": {
                        "id": computer_session_id,
                        "owner_client_id": client_id,
                        "title": "Audit computer approval",
                        "target": "browser",
                        "model_id": null,
                        "permission_mode": "ask",
                        "viewport": { "width": 1440, "height": 900, "device_pixel_ratio": 1.0 },
                        "created_at": "1",
                        "updated_at": "1",
                        "url": null,
                        "title_page": null,
                        "running": false,
                        "memories": []
                    },
                    "steps": [],
                    "pending": {}
                }]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let daemon = state.db.execution_location().await.unwrap();
        let app = router(state);

        let (status, session) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap();
        let (status, held) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "fs_write",
                "arguments": { "path": "audit.txt", "content": "held" }
            }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        let agent_approval_id = held["approval"]["id"].as_str().unwrap();
        assert_eq!(
            held["approval"]["execution_location"]["daemon_instance_id"],
            daemon.daemon_instance_id
        );
        let (status, decided) = request_with_api_key(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{agent_approval_id}"),
            json!({ "decision": "deny" }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{decided}");
        assert_eq!(decided["decided_by_client_id"], client_id);

        let (status, held) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/computer/exec",
            json!({
                "session_id": computer_session_id,
                "action": { "type": "visit_url", "url": "https://example.com" }
            }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        let computer_approval_id = held["approval_id"].as_str().unwrap();

        let (status, denied) = request_with_api_key(
            &app,
            "POST",
            &format!("/api/v1/computer/approvals/{computer_approval_id}"),
            json!({
                "approve": false,
                "expected_execution_location": {
                    "kind": "daemon",
                    "daemon_instance_id": "different-daemon",
                    "daemon_display_name": daemon.daemon_display_name,
                    "platform": daemon.platform,
                    "arch": daemon.arch
                }
            }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{denied}");

        let (status, denied) = request_with_api_key(
            &app,
            "POST",
            &format!("/api/v1/computer/approvals/{computer_approval_id}"),
            json!({
                "approve": false,
                "expected_execution_location": daemon
            }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{denied}");
        assert_eq!(denied["result"]["decided_by_client_id"], client_id);
        assert_eq!(
            denied["result"]["execution_location"]["daemon_instance_id"],
            daemon.daemon_instance_id
        );

        let (status, steps) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/computer/sessions/{computer_session_id}/steps"),
            Value::Null,
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{steps}");
        let durable_result = &steps["steps"].as_array().unwrap().last().unwrap()["result"];
        assert_eq!(durable_result["decided_by_client_id"], client_id);
    }

    #[tokio::test]
    async fn users_cannot_observe_or_operate_each_others_agent_sessions() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let other = state.db.create_user("Ben", true).await.unwrap();
        let first_pairing = state
            .db
            .create_pairing_request("First", &[crate::client_auth::ClientScope::Agent], 60)
            .await
            .unwrap();
        let first = state
            .db
            .claim_pairing_request(&first_pairing.request.id, &first_pairing.code)
            .await
            .unwrap();
        let second_pairing = state
            .db
            .create_pairing_request_for(
                &other.id,
                "Second",
                &[crate::client_auth::ClientScope::Agent],
                60,
            )
            .await
            .unwrap();
        let second = state
            .db
            .claim_pairing_request(&second_pairing.request.id, &second_pairing.code)
            .await
            .unwrap();
        for user in [ADMIN, other.id.as_str()] {
            state.db.set_remote_computer_use(user, true).await.unwrap();
        }
        let app = router(state);

        let (status, refused) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
            &first.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");

        let (status, authorized) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/workspace",
            json!({ "path": workspace.path().display().to_string() }),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{authorized}");

        let (_, first_agent) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
            &first.api_key,
        )
        .await;
        let first_agent_id = first_agent["id"].as_str().unwrap();
        let (status, refused) = request_with_api_key(
            &app,
            "GET",
            &format!(
                "/api/v1/agent/workspaces/prompt?workspace_path=/definitely-not-a-real-workspace&session_id={first_agent_id}"
            ),
            Value::Null,
            &first.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(
            refused["error"]["message"],
            "agent session does not belong to this workspace"
        );
        // A folder opened to the owner is not opened to another user.
        let second_session = json!({
            "workspace_path": workspace.path().display().to_string(),
            "model": "gguf:test"
        });
        let (status, refused) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            second_session.clone(),
            &second.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        let (status, authorized) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/workspace",
            json!({ "path": workspace.path().display().to_string(), "user_id": other.id }),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{authorized}");
        let (_, second_agent) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            second_session,
            &second.api_key,
        )
        .await;
        let second_agent_id = second_agent["id"].as_str().unwrap();
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/agent/sessions/{second_agent_id}"),
            Value::Null,
            &first.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, listed) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/agent/sessions",
            Value::Null,
            &first.api_key,
        )
        .await;
        assert_eq!(listed["data"].as_array().unwrap().len(), 1);
        assert_eq!(listed["data"][0]["id"], first_agent_id);

        if cfg!(windows) {
            // Computer Use is refused before a session exists, so isolation is
            // the refusal itself: neither paired client receives a session id.
            for key in [&first.api_key, &second.api_key] {
                let (status, body) = request_with_api_key(
                    &app,
                    "POST",
                    "/api/v1/computer/sessions",
                    json!({ "target": "desktop" }),
                    key,
                )
                .await;
                assert_computer_use_unavailable_on_windows(status, &body);
            }
        } else {
            let (_, first_computer) = request_with_api_key(
                &app,
                "POST",
                "/api/v1/computer/sessions",
                json!({ "target": "desktop" }),
                &first.api_key,
            )
            .await;
            let first_computer_id = first_computer["id"].as_str().unwrap();
            let (_, second_computer) = request_with_api_key(
                &app,
                "POST",
                "/api/v1/computer/sessions",
                json!({ "target": "desktop" }),
                &second.api_key,
            )
            .await;
            let second_computer_id = second_computer["id"].as_str().unwrap();
            let (status, _) = request_with_api_key(
                &app,
                "POST",
                &format!("/api/v1/computer/sessions/{second_computer_id}/stop"),
                Value::Null,
                &first.api_key,
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let (_, listed) = request_with_api_key(
                &app,
                "GET",
                "/api/v1/computer/sessions",
                Value::Null,
                &first.api_key,
            )
            .await;
            assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(listed["sessions"][0]["id"], first_computer_id);
        }

        // The owner key is the first device's user: it shares that user's
        // session and, like any other user, does not see the second user's.
        let (_, owner_agents) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/agent/sessions",
            Value::Null,
            "owner-key",
        )
        .await;
        assert_eq!(owner_agents["data"].as_array().unwrap().len(), 1);
        assert_eq!(owner_agents["data"][0]["id"], first_agent_id);
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/agent/sessions/{second_agent_id}"),
            Value::Null,
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_owner_names_the_host_and_a_member_cannot() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        state.db.daemon_identity(Some("studio-mac")).await.unwrap();
        let member = state.db.create_user("Sam", false).await.unwrap();
        let pairing = state
            .db
            .create_pairing_request_for(
                &member.id,
                "Sam's laptop",
                &[crate::client_auth::ClientScope::Management],
                60,
            )
            .await
            .unwrap();
        let issued = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        let app = router(state);
        let rename = |name: Value, key: &'static str| {
            let app = app.clone();
            async move {
                request_with_api_key(
                    &app,
                    "PUT",
                    "/api/v1/daemon/name",
                    json!({ "name": name }),
                    key,
                )
                .await
            }
        };

        let (status, body) = request_with_api_key(
            &app,
            "PUT",
            "/api/v1/daemon/name",
            json!({ "name": "Mine" }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        let (status, named) = rename(json!(" Studio "), "owner-key").await;
        assert_eq!(status, StatusCode::OK, "{named}");
        assert_eq!(named["display_name"], "Studio");
        assert_eq!(named["custom_name"], true);
        let (_, info) =
            request_with_api_key(&app, "GET", "/api/v1/daemon/info", Value::Null, "owner-key")
                .await;
        assert_eq!(info["daemon"]["display_name"], "Studio");
        assert_eq!(info["daemon"]["custom_name"], true);

        let (status, body) = rename(json!("x".repeat(81)), "owner-key").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (status, reset) = rename(json!(""), "owner-key").await;
        assert_eq!(status, StatusCode::OK, "{reset}");
        assert_eq!(reset["display_name"], "studio-mac");
        assert_eq!(reset["custom_name"], false);
    }

    #[tokio::test]
    async fn desktop_safety_authority_requires_a_local_owner() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let pairing = state
            .db
            .create_pairing_request(
                "Agent client",
                &[crate::client_auth::ClientScope::Agent],
                60,
            )
            .await
            .unwrap();
        let issued = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        state.db.set_remote_computer_use(ADMIN, true).await.unwrap();
        let app = router(state);
        let (status, session) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/computer/sessions",
            json!({ "target": "desktop" }),
            &issued.api_key,
        )
        .await;
        if cfg!(windows) {
            assert_computer_use_unavailable_on_windows(status, &session);
            let (status, body) = request_with_api_key(
                &app,
                "POST",
                "/api/v1/computer/desktop-authority/revoke-all",
                Value::Null,
                &issued.api_key,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
            let (status, body) = request_with_api_key(
                &app,
                "POST",
                "/api/v1/computer/desktop-authority/revoke-all",
                Value::Null,
                "owner-key",
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            return;
        }
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap();

        let (status, body) = request_with_api_key(
            &app,
            "POST",
            &format!("/api/v1/computer/sessions/{session_id}/safety-authority"),
            json!({ "active": true }),
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/computer/desktop-authority/revoke-all",
            Value::Null,
            &issued.api_key,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        crate::computer_exec::write_safety_overlay_marker(dir.path()).unwrap();
        let (status, body) = request_with_api_key(
            &app,
            "POST",
            &format!("/api/v1/computer/sessions/{session_id}/safety-authority"),
            json!({ "active": true }),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

        let (status, body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/computer/desktop-authority/revoke-all",
            Value::Null,
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    #[tokio::test]
    async fn desktop_discovery_credential_requires_direct_loopback() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["configured-key".to_owned()];
        state.desktop_api_key = Some("desktop-key".to_owned());
        let app = router(state);
        for (address, forwarded, key, expected) in [
            ([127, 0, 0, 1], false, "desktop-key", StatusCode::OK),
            (
                [127, 0, 0, 1],
                true,
                "desktop-key",
                StatusCode::UNAUTHORIZED,
            ),
            (
                [192, 168, 1, 20],
                false,
                "desktop-key",
                StatusCode::UNAUTHORIZED,
            ),
            ([192, 168, 1, 20], false, "configured-key", StatusCode::OK),
        ] {
            let mut request = Request::builder()
                .uri("/api/v1/daemon/info")
                .extension(ConnectInfo(SocketAddr::from((address, 42_010))))
                .header("authorization", format!("Bearer {key}"));
            if forwarded {
                request = request.header("forwarded", "for=203.0.113.7");
            }
            assert_eq!(
                app.clone()
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status(),
                expected,
            );
        }
    }

    #[tokio::test]
    async fn remote_health_omits_version_and_boot_id() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let health_from = |peer: SocketAddr| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::builder()
                            .uri("/health")
                            .extension(ConnectInfo(peer))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let body = response.into_body().collect().await.unwrap().to_bytes();
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let local = health_from(SocketAddr::from(([127, 0, 0, 1], 42_010))).await;
        assert_eq!(local["status"], "healthy");
        assert!(local["version"].is_string());
        assert!(local["boot_id"].is_string());
        let remote = health_from(SocketAddr::from(([192, 168, 1, 20], 42_011))).await;
        assert_eq!(remote["status"], "healthy");
        assert!(remote.get("version").is_none());
        assert!(remote.get("boot_id").is_none());
        assert!(remote.get("engine").is_none());
        let proxied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .header("x-forwarded-for", "203.0.113.7")
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_012))))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = proxied.into_body().collect().await.unwrap().to_bytes();
        let proxied = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(proxied.get("version").is_none());
        assert!(proxied.get("boot_id").is_none());
    }

    #[tokio::test]
    async fn public_health_does_not_expose_engine_paths() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (status, health) = get_request(&app, "/health").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(health["status"], "healthy");
        assert!(health.get("llama_server").is_none());
        let encoded = health.to_string();
        assert!(!encoded.contains(dir.path().to_string_lossy().as_ref()));
    }

    #[tokio::test]
    async fn support_bundle_route_returns_a_reviewable_zip() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/support/bundle")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/zip");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let mut archive = ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut report = String::new();
        archive
            .by_name("diagnostics.json")
            .unwrap()
            .read_to_string(&mut report)
            .unwrap();
        let report: Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["format_version"], 1);
        assert_eq!(report["privacy"]["conversations_included"], false);
        assert_eq!(report["privacy"]["credentials_included"], false);
        assert!(report["engine"].is_object());
        assert!(report["runtimes"].is_array());
    }

    /// The approval round trip an agent worker performs: a held call, a user
    /// decision, then the same call with the approval attached.
    #[tokio::test]
    async fn agent_tool_calls_wait_for_approval_over_http() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "title": "Add a test",
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        let session_id = session["id"].as_str().unwrap().to_owned();
        assert_eq!(session["permission_mode"], "ask");

        let arguments = json!({ "path": "hello.txt", "content": "hi" });
        let (status, held) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "fs_write",
                "arguments": arguments,
                "tool_call_id": "call-1"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        assert_eq!(held["status"], "approval_required");
        assert!(!workspace.path().join("hello.txt").exists());
        let approval_id = held["approval"]["id"].as_str().unwrap().to_owned();
        assert!(held["approval"]["summary"].as_str().is_some());

        // A pending approval is visible to the UI even if the run is restarted.
        let (_, pending) = get_request(
            &app,
            &format!("/api/v1/agent/sessions/{session_id}/approvals"),
        )
        .await;
        assert_eq!(pending["data"].as_array().unwrap().len(), 1);

        let (status, decided) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{approval_id}"),
            json!({ "decision": "approve", "scope": "once" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{decided}");
        assert_eq!(decided["status"], "approved");

        let (status, done) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "fs_write",
                "arguments": arguments,
                "tool_call_id": "call-1",
                "approval_id": approval_id
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{done}");
        #[cfg(unix)]
        {
            assert_eq!(done["status"], "completed", "{done}");
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("hello.txt")).unwrap(),
                "hi"
            );
        }
        #[cfg(windows)]
        {
            // Handle-relative writes are Unix-only; the approval round-trip
            // still holds the call and records the refused execution.
            assert_eq!(done["status"], "failed", "{done}");
            assert!(
                done["output"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("unavailable on Windows"),
                "{done}"
            );
        }

        // The ledger holds one row for the call that ran, pointing at the
        // approval that authorized it. The held attempt lives in the approval
        // table rather than duplicating the timeline.
        let (_, executions) = get_request(
            &app,
            &format!("/api/v1/agent/sessions/{session_id}/tool-executions"),
        )
        .await;
        let rows = executions["data"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{executions}");
        #[cfg(unix)]
        {
            assert_eq!(rows[0]["status"], "completed");
            assert_eq!(rows[0]["changed_paths"], json!(["hello.txt"]));
        }
        #[cfg(windows)]
        {
            assert_eq!(rows[0]["status"], "failed");
        }
        assert_eq!(rows[0]["approval_id"], json!(approval_id));
    }

    #[tokio::test]
    async fn approval_decision_rejects_a_mismatched_execution_location_before_mutation() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let (_, held) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "fs_write",
                "arguments": { "path": "location-check.txt", "content": "held" }
            }),
        )
        .await;
        let approval_id = held["approval"]["id"].as_str().unwrap();
        let expected_location = held["approval"]["execution_location"].clone();
        let mut mismatched_location = expected_location.clone();
        mismatched_location["daemon_instance_id"] = json!("a-different-daemon");

        let (status, body) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{approval_id}"),
            json!({
                "decision": "approve",
                "scope": "once",
                "expected_execution_location": mismatched_location
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (status, still_held) =
            get_request(&app, &format!("/api/v1/agent/approvals/{approval_id}")).await;
        assert_eq!(status, StatusCode::OK, "{still_held}");
        assert_eq!(still_held["status"], "pending");

        let (status, decided) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{approval_id}"),
            json!({
                "decision": "approve",
                "scope": "once",
                "expected_execution_location": expected_location
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{decided}");
        assert_eq!(decided["status"], "approved");
    }

    #[tokio::test]
    async fn a_denied_approval_is_kept_in_the_tool_ledger() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap().to_owned();
        let (_, held) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "shell_run",
                "arguments": { "command": "rm -rf /" }
            }),
        )
        .await;
        let approval_id = held["approval"]["id"].as_str().unwrap().to_owned();
        json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{approval_id}"),
            json!({ "decision": "deny", "note": "absolutely not" }),
        )
        .await;

        let (_, executions) = get_request(
            &app,
            &format!("/api/v1/agent/sessions/{session_id}/tool-executions"),
        )
        .await;
        let rows = executions["data"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{executions}");
        assert_eq!(rows[0]["status"], "denied");
        assert_eq!(rows[0]["error"], "absolutely not");
        assert_eq!(rows[0]["tool"], "shell_run");
    }

    #[tokio::test]
    async fn agent_capabilities_never_overstate_the_sandbox() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (status, capabilities) = get_request(&app, "/api/v1/agent/capabilities").await;
        assert_eq!(status, StatusCode::OK);
        let sandbox = &capabilities["sandbox"];
        let isolated = sandbox["isolated"].as_bool().unwrap();
        // Whatever the host offers, the claim and the detail must agree.
        if isolated {
            assert_ne!(sandbox["backend"], "none");
            assert_eq!(sandbox["sandboxed_execution"], json!(true));
        } else {
            assert_eq!(sandbox["backend"], "none");
            assert_eq!(sandbox["sandboxed_execution"], json!(false));
            assert!(sandbox["detail"].as_str().unwrap().len() > 10);
        }
        assert!(
            capabilities["permission_modes"]
                .as_array()
                .unwrap()
                .contains(&json!("skip-permissions"))
        );
        let runtimes = capabilities["runtimes"].as_array().unwrap();
        assert!(runtimes.iter().any(|entry| entry["id"] == "light"));
        assert!(runtimes.iter().any(|entry| entry["id"] == "heavy"));
        assert_eq!(capabilities["default_runtime_id"], "light");
        let light = runtimes
            .iter()
            .find(|entry| entry["id"] == "light")
            .unwrap();
        assert_eq!(light["available"], true);
        assert_eq!(light["trust"], "broker");
    }

    #[tokio::test]
    async fn agent_default_runtime_preference_is_persisted() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let db = state.db.clone();
        let app = router(state);
        let (status, initial) = get_request(&app, "/api/v1/preferences/agent").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(initial["default_runtime_id"], "light");
        // Nothing configured yet: Heavy mode starts with a small set.
        let small: Vec<Value> = crate::agent_tools::DEFAULT_POWER_TOOLS
            .iter()
            .filter(|name| cfg!(unix) || **name != crate::agent_computer::TOOL_NAME)
            .map(|name| json!(name))
            .collect();
        assert_eq!(initial["power_tools"], json!(small));
        // The old default, stored along with some other setting, is not a choice.
        let old = json!({"power_tools": crate::agent_tools::POWER_TOOLS});
        db.set_application_preference(AGENT_PREFERENCE_KEY, &old)
            .await
            .unwrap();
        let (_, saved) = get_request(&app, "/api/v1/preferences/agent").await;
        assert_eq!(saved["power_tools"], json!(small));
        // The same list is one when the user saves it now.
        let mut every = crate::agent_tools::power_tool_names();
        every.sort();
        let chosen = json!({"default_runtime_id":"heavy","power_tools":every});
        json_request(&app, "PUT", "/api/v1/preferences/agent", chosen).await;
        let (_, saved) = get_request(&app, "/api/v1/preferences/agent").await;
        assert_eq!(saved["power_tools"], json!(every));

        let (status, body) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/agent",
            json!({ "default_runtime_id": "heavy", "power_tools": ["web_search", "nope"], "default_agent_prompt": "Custom {preamble}" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["default_runtime_id"], "heavy");
        // Unknown power tools are dropped, known ones survive.
        assert_eq!(body["power_tools"], json!(["web_search"]));
        let (_, saved) = get_request(&app, "/api/v1/preferences/agent").await;
        assert_eq!(saved["default_agent_prompt"], "Custom {preamble}");
        assert_eq!(
            saved["factory_agent_prompt"],
            initial["default_agent_prompt"]
        );

        let (status, rejected) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/agent",
            json!({ "default_runtime_id": "nope" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    }

    #[tokio::test]
    async fn agent_unknown_runtime_is_rejected() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (status, body) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/agent",
            json!({ "default_runtime_id": "pi" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let workspace = tempdir().unwrap();
        let (status, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "pi"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{session}");
    }

    #[tokio::test]
    async fn computer_use_defaults_on_in_heavy_with_trusted_sandbox_and_remembers_subcategories() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let trusted = sandbox_is_trusted(&state);
        let app = router(state);

        // Pure helper verifies trusted vs untrusted sandbox gating directly.
        let default_power: Vec<String> = crate::agent_tools::DEFAULT_POWER_TOOLS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let heavy_trusted = default_enabled_tools("heavy", &default_power, true, dir.path());
        let heavy_untrusted = default_enabled_tools("heavy", &default_power, false, dir.path());
        let light_trusted = default_enabled_tools("light", &default_power, true, dir.path());
        if cfg!(unix) {
            assert!(heavy_trusted.iter().any(|t| t == "computer_use"));
        }
        assert!(!heavy_untrusted.iter().any(|t| t == "computer_use"));
        assert!(!light_trusted.iter().any(|t| t == "computer_use"));

        // Fresh Heavy session gets computer_use iff Unix + trusted sandbox.
        let (_, heavy) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "heavy"
            }),
        )
        .await;
        let heavy_tools = heavy["enabled_tools"].as_array().unwrap();
        assert_eq!(
            heavy_tools.iter().any(|t| t == "computer_use"),
            cfg!(unix) && trusted
        );
        assert_eq!(
            heavy["runtime_metadata"]["computer_use_targets"],
            json!(["browser", "android", "ios_simulator"])
        );

        // Fresh Light session keeps computer_use off by default.
        let (_, light) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "light"
            }),
        )
        .await;
        let light_tools = light["enabled_tools"].as_array().unwrap();
        assert!(!light_tools.iter().any(|t| t == "computer_use"));

        // Patching subcategories updates session metadata cleanly.
        let heavy_id = heavy["id"].as_str().unwrap();
        let (status, patched) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/agent/sessions/{heavy_id}"),
            json!({ "computer_use_targets": ["android", "ios_simulator"] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        assert_eq!(
            patched["runtime_metadata"]["computer_use_targets"],
            json!(["android", "ios_simulator"])
        );

        // Saved agent preference computer_use_targets flows into new sessions.
        let (status, pref) = json_request(
            &app,
            "PUT",
            "/api/v1/preferences/agent",
            json!({
                "default_runtime_id": "heavy",
                "power_tools": ["computer_use", "web_search"],
                "computer_use_targets": ["ios_simulator"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{pref}");
        assert_eq!(pref["computer_use_targets"], json!(["ios_simulator"]));
        let (_, heavy2) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "heavy"
            }),
        )
        .await;
        assert_eq!(
            heavy2["runtime_metadata"]["computer_use_targets"],
            json!(["ios_simulator"])
        );
    }

    #[tokio::test]
    async fn power_tools_default_on_for_heavy_sessions_only() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        json_request(
            &app,
            "PUT",
            "/api/v1/preferences/agent",
            json!({ "default_runtime_id": "heavy", "power_tools": ["web_search"] }),
        )
        .await;

        let (_, light_session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "light"
            }),
        )
        .await;
        let light_tools = light_session["enabled_tools"]
            .as_array()
            .expect("stored tool list");
        // Light mode is the pi-shaped core and nothing else.
        let expected: Vec<Value> = crate::agent_tools::LIGHT_TOOLS
            .iter()
            .map(|name| json!(name))
            .collect();
        assert_eq!(light_tools, &expected);
        assert!(
            !light_tools.iter().any(|entry| entry == "web_search"),
            "light mode must not expose power tools"
        );
        assert!(
            light_tools.iter().any(|entry| entry == "spawn_subagent"),
            "light mode must expose delegation"
        );

        let (_, heavy_session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "heavy"
            }),
        )
        .await;
        let heavy_tools = heavy_session["enabled_tools"]
            .as_array()
            .expect("stored tool list");
        assert!(heavy_tools.iter().any(|entry| entry == "web_search"));
        // Heavy mode is a superset of Light mode.
        for name in light_tools {
            assert!(heavy_tools.contains(name), "{name} missing from heavy");
        }
        assert!(heavy_tools.iter().any(|entry| entry == "git_status"));
        assert!(heavy_tools.iter().any(|entry| entry == "spawn_subagent"));
        assert!(
            !heavy_tools.iter().any(|entry| entry == "web_fetch"),
            "only the enabled power tools are on by default"
        );

        // Explicitly asking for a power tool on a light session is refused.
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "light",
                "enabled_tools": ["bash", "web_search"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A client that names no mode gets its list narrowed to the default
        // mode instead.
        json_request(
            &app,
            "PUT",
            "/api/v1/preferences/agent",
            json!({ "default_runtime_id": "light" }),
        )
        .await;
        let (status, narrowed) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "enabled_tools": ["shell_run", "git_status", "web_search", "read"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{narrowed}");
        assert_eq!(narrowed["runtime_id"], "light");
        assert_eq!(narrowed["enabled_tools"], json!(["bash", "read"]));
        // So is any Brazier tool outside the pi-shaped core.
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "light",
                "enabled_tools": ["bash", "git_status"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    #[tokio::test]
    async fn the_agent_tool_catalog_is_served_with_schemas() {
        let dir = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (status, catalog) = get_request(&app, "/api/v1/agent/tools").await;
        assert_eq!(status, StatusCode::OK);
        let tools = catalog["data"].as_array().unwrap();
        assert!(tools.iter().any(|tool| tool["name"] == "bash"));
        assert!(!tools.iter().any(|tool| tool["name"] == "shell_run"));
        for tool in tools {
            assert!(tool["description"].as_str().unwrap().len() > 20);
            assert_eq!(tool["input_schema"]["type"], "object");
            assert!(tool["risk"].as_str().is_some());
        }
    }

    #[tokio::test]
    async fn enabled_mcp_tools_join_agent_catalog_and_policy() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        mcp::save(
            dir.path(),
            &mcp::McpConfig {
                servers: vec![mcp::McpServerConfig {
                    id: "demo".into(),
                    name: "Demo server".into(),
                    command: "/definitely/not/run-during-this-test".into(),
                    url: None,
                    args: Vec::new(),
                    env: std::collections::HashMap::new(),
                    enabled: true,
                    tools: vec![mcp::McpToolEntry {
                        name: "lookup".into(),
                        description: Some("Look up a value through the demo server.".into()),
                        input_schema: json!({
                            "type": "object",
                            "properties": { "query": { "type": "string" } },
                            "required": ["query"]
                        }),
                    }],
                }],
            },
        )
        .await
        .unwrap();
        let app = router(test_state(dir.path()).await);

        let (status, catalog) = get_request(&app, "/api/v1/agent/tools").await;
        assert_eq!(status, StatusCode::OK);
        let tool = catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "mcp/demo/lookup")
            .expect("MCP tool in agent catalog");
        assert_eq!(tool["default_environment"], "host");
        assert_eq!(tool["risk"], "execute");
        assert_eq!(tool["input_schema"]["required"], json!(["query"]));

        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let (_, prompt) =
            get_request(&app, &format!("/api/v1/agent/sessions/{session_id}/prompt")).await;
        assert!(
            prompt["tools"]
                .as_array()
                .unwrap()
                .contains(&json!("mcp/demo/lookup"))
        );

        let (status, held) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "mcp/demo/lookup",
                "arguments": { "query": "value" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        assert_eq!(held["status"], "approval_required");
        assert_eq!(held["environment"], "host");
        assert_eq!(
            held["approval"]["elevation"]["requested_network_access"],
            true
        );
        assert_eq!(held["approval"]["allow_session_scope"], false);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn approved_agent_mcp_call_executes_and_is_recorded() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let server = r#"
count=0
while IFS= read -r line; do
  count=$((count + 1))
  if [ "$count" -eq 1 ]; then
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"test","version":"1"}}}'
  elif [ "$count" -eq 3 ]; then
    printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"mcp-agent-ok"}]}}'
  fi
done
"#;
        mcp::save(
            dir.path(),
            &mcp::McpConfig {
                servers: vec![mcp::McpServerConfig {
                    id: "demo".into(),
                    name: "Demo server".into(),
                    command: "/bin/sh".into(),
                    url: None,
                    args: vec!["-c".into(), server.into()],
                    env: std::collections::HashMap::new(),
                    enabled: true,
                    tools: vec![mcp::McpToolEntry {
                        name: "lookup".into(),
                        description: Some("Look up a test value.".into()),
                        input_schema: json!({ "type": "object", "properties": {} }),
                    }],
                }],
            },
        )
        .await
        .unwrap();
        let app = router(test_state(dir.path()).await);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let arguments = json!({ "query": "value" });
        let (_, held) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "mcp/demo/lookup",
                "arguments": arguments,
                "tool_call_id": "mcp-call"
            }),
        )
        .await;
        let approval_id = held["approval"]["id"].as_str().unwrap();
        json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{approval_id}"),
            json!({ "decision": "approve", "scope": "once" }),
        )
        .await;
        let (status, done) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "mcp/demo/lookup",
                "arguments": arguments,
                "tool_call_id": "mcp-call",
                "approval_id": approval_id
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["status"], "completed", "{done}");
        assert_eq!(done["output"], "mcp-agent-ok");
        assert_eq!(done["environment"], "host");

        let (_, executions) = get_request(
            &app,
            &format!("/api/v1/agent/sessions/{session_id}/tool-executions"),
        )
        .await;
        let record = &executions["data"][0];
        assert_eq!(record["tool"], "mcp/demo/lookup");
        assert_eq!(record["approval_id"], approval_id);
        assert_eq!(record["status"], "completed");
    }

    #[tokio::test]
    async fn elevated_permission_modes_require_explicit_confirmation() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "permission_mode": "skip-permissions"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("confirm_elevated_permissions"),
            "{body}"
        );

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/agent/sessions")
                    .header("content-type", "application/json")
                    .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_002))))
                    .body(Body::from(
                        json!({
                            "workspace_path": workspace.path().display().to_string(),
                            "model": "gguf:test",
                            "permission_mode": "skip-permissions",
                            "confirm_elevated_permissions": true
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "loopback and a confirmation bit are not local-control proof"
        );

        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/computer/sessions",
            json!({ "permission_mode": "allow-all" }),
        )
        .await;
        if cfg!(windows) {
            assert_computer_use_unavailable_on_windows(status, &body);
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("confirm_elevated_permissions"),
                "{body}"
            );
        }
    }

    fn assert_computer_use_unavailable_on_windows(status: StatusCode, body: &Value) {
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("unavailable on Windows"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_session_restricted_to_some_tools_refuses_the_others() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "permission_mode": "skip-permissions",
                "confirm_elevated_permissions": true,
                "enabled_tools": ["fs_read", "fs_list"]
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let (status, refused) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "shell_run",
                "arguments": { "command": "echo nope" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

        // The selection was sent under the old names and is stored under the
        // current ones; a call under either name reaches the same tool.
        assert_eq!(session["enabled_tools"], json!(["read", "ls"]));
        tokio::fs::write(workspace.path().join("note.txt"), "hello")
            .await
            .unwrap();
        for tool in ["read", "fs_read"] {
            let (status, allowed) = json_request(
                &app,
                "POST",
                "/api/v1/agent/exec",
                json!({
                    "session_id": session_id,
                    "tool": tool,
                    "arguments": { "path": "note.txt" }
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{allowed}");
            if cfg!(unix) {
                assert!(
                    allowed["output"].as_str().unwrap().contains("hello"),
                    "{allowed}"
                );
            }
        }
        // The old name of a tool that is not enabled is refused like the new one.
        for tool in ["bash", "shell_run", "write", "fs_write"] {
            let (status, refused) = json_request(
                &app,
                "POST",
                "/api/v1/agent/exec",
                json!({
                    "session_id": session_id,
                    "tool": tool,
                    "arguments": { "command": "echo nope", "path": "x", "content": "x" }
                }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{tool}: {refused}");
        }
    }

    #[tokio::test]
    async fn agent_sessions_reject_unknown_enabled_tools() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (status, refused) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "enabled_tools": ["fs_read", "imaginary_tool"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("imaginary_tool")
        );

        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test"
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap();
        let (status, refused) = json_request(
            &app,
            "PATCH",
            &format!("/api/v1/agent/sessions/{session_id}"),
            json!({ "enabled_tools": ["also_imaginary"] }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    }

    #[tokio::test]
    async fn a_workspace_must_be_an_existing_directory_outside_brazier_state() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let parent_result =
            validate_workspace_path(&state, dir.path().parent().unwrap().to_str().unwrap());
        assert!(
            parent_result.is_err(),
            "a workspace containing the daemon data directory must be refused"
        );
        let app = router(state);
        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/agent/workspace",
            json!({ "path": "/definitely/not/here" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/agent/workspace",
            json!({ "path": dir.path().display().to_string() }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "the daemon data directory cannot be a workspace"
        );

        let workspace = tempdir().unwrap();
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/agent/workspace",
            json!({ "path": workspace.path().display().to_string() }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["git_repository"], false);
    }

    #[tokio::test]
    async fn cancelling_a_run_expires_pending_approvals() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let app = router(test_state(dir.path()).await);
        let (_, session) = json_request(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "workspace_path": workspace.path().display().to_string(),
                "model": "gguf:test",
                "runtime_id": "heavy",
                "enabled_tools": ["fs_delete"]
            }),
        )
        .await;
        let session_id = session["id"].as_str().unwrap().to_owned();
        let (_, held) = json_request(
            &app,
            "POST",
            "/api/v1/agent/exec",
            json!({
                "session_id": session_id,
                "tool": "fs_delete",
                "arguments": { "path": "anything.txt" }
            }),
        )
        .await;
        let approval_id = held["approval"]["id"].as_str().unwrap().to_owned();

        let (status, cancelled) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/sessions/{session_id}/cancel"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cancelled}");
        assert_eq!(cancelled["expired_approvals"], 1);

        // An approval answered after cancellation must not authorize anything.
        let (status, _) = json_request(
            &app,
            "POST",
            &format!("/api/v1/agent/approvals/{approval_id}"),
            json!({ "decision": "approve" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn lists_disk_gguf_and_rejects_unknown_model() {
        let dir = tempdir().unwrap();
        let gguf = download_destination(dir.path(), "acme/demo", "weights.gguf").unwrap();
        std::fs::create_dir_all(gguf.parent().unwrap()).unwrap();
        std::fs::write(&gguf, b"not-a-real-gguf").unwrap();
        let app = router(test_state(dir.path()).await);

        let models_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(models_response.status(), StatusCode::OK);
        let models_body = models_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let models: Value = serde_json::from_slice(&models_body).unwrap();
        let ids: Vec<&str> = models["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|model| model["id"].as_str())
            .collect();
        assert!(!ids.contains(&"brazier/mock"));
        assert!(ids.contains(&"gguf:acme/demo/weights.gguf"));
        assert_eq!(
            models_store::path_for_model_id(dir.path(), "gguf:acme/demo/weights.gguf", &[])
                .unwrap(),
            gguf
        );

        let chat_response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "model": "brazier/mock",
                            "messages": [{"role": "user", "content": "hello path"}]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(chat_response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn hf_access_queue_adds_lists_and_removes() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state.clone());

        let (status, added) = json_request(
            &app,
            "POST",
            "/api/v1/huggingface/access",
            json!({ "repo_id": "org/gated-model" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) =
            json_request(&app, "GET", "/api/v1/huggingface/access", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(added, body);
        assert_eq!(added["data"][0]["status"], "pending");
        assert_eq!(
            added["data"][0]["checks_left"],
            crate::hf_access::MAX_CHECKS
        );
        let data = body["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["repo_id"], "org/gated-model");
        assert_eq!(data[0]["checks"], 0);
        assert_eq!(data[0]["granted"], false);
        assert_eq!(data[0]["expired"], false);

        let (status, _) = json_request(
            &app,
            "POST",
            "/api/v1/huggingface/access",
            json!({"repo_id":"example/other"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // The full repo path (owner/name) is one wildcard segment.
        let (status, removed) = json_request(
            &app,
            "DELETE",
            "/api/v1/huggingface/access/org/gated-model",
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, body) = json_request(&app, "GET", "/api/v1/huggingface/access", json!({})).await;
        assert_eq!(body, removed);
        assert_eq!(body["data"].as_array().unwrap().len(), 1);
        assert_eq!(removed["data"][0]["repo_id"], "example/other");
        assert_eq!(removed["data"][0]["waiting"], true);
        let (_, empty) = json_request(
            &app,
            "DELETE",
            "/api/v1/huggingface/access/example/other",
            json!({}),
        )
        .await;
        assert_eq!(empty["data"], json!([]));
    }

    #[tokio::test]
    async fn draft_connection_test_never_leaks_stored_key_to_new_origin_or_when_cleared() {
        use axum::routing::get as axum_get;
        use std::sync::Mutex;

        let captured = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let make_server = |captured: Arc<Mutex<Vec<Option<String>>>>| async move {
            let app = Router::new().route(
                "/v1/models",
                axum_get({
                    let captured = captured.clone();
                    move |headers: HeaderMap| {
                        let captured = captured.clone();
                        async move {
                            let auth = headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            captured.lock().unwrap().push(auth);
                            Json(json!({ "data": [{ "id": "demo" }] }))
                        }
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            (format!("http://127.0.0.1:{}/v1", addr.port()), handle)
        };

        let (origin_a, _h_a) = make_server(captured.clone()).await;
        let (origin_b, _h_b) = make_server(captured.clone()).await;

        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        remote::upsert(
            dir.path(),
            remote::StoredConnection {
                id: "prod".to_owned(),
                label: "Prod".to_owned(),
                base_url: origin_a.clone(),
                api_key: Some("super-secret-key".to_owned()),
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        let app = router(state);

        // Same origin + omitted key reuses stored secret.
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/remote/connections/test",
            json!({ "id": "prod", "label": "Prod", "base_url": origin_a }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["reachable"], true);

        // Same origin + explicit empty string clears secret (must not reuse).
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/remote/connections/test",
            json!({ "id": "prod", "label": "Prod", "base_url": origin_a, "api_key": "" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["reachable"], true);

        // Different origin + omitted key must NOT send stored secret.
        let (status, body) = json_request(
            &app,
            "POST",
            "/api/v1/remote/connections/test",
            json!({ "id": "prod", "label": "Prod", "base_url": origin_b }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["reachable"], true);

        let seen = captured.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![Some("Bearer super-secret-key".to_owned()), None, None,]
        );
    }

    #[tokio::test]
    async fn automation_settings_preserves_custom_timezone_on_window_update_and_clear() {
        let dir = tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let app = router(state);

        let (status, saved) = json_request(
            &app,
            "PUT",
            "/api/v1/automations/settings",
            json!({ "timezone": "Custom/Zone", "utc_offset_minutes": 90 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["timezone"], "Custom/Zone");
        assert_eq!(saved["utc_offset_minutes"], 90);

        let (status, updated) = json_request(
            &app,
            "PUT",
            "/api/v1/automations/settings",
            json!({ "window_start_hour": 22, "window_end_hour": 6 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["timezone"], "Custom/Zone");
        assert_eq!(updated["utc_offset_minutes"], 90);

        let (status, cleared) = json_request(
            &app,
            "PUT",
            "/api/v1/automations/settings",
            json!({ "window_start_hour": null, "window_end_hour": null }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert_eq!(cleared["timezone"], "Custom/Zone");
        assert_eq!(cleared["utc_offset_minutes"], 90);
    }

    #[test]
    fn installed_model_id_recognizes_voice_work_and_bundles_only_setup_request() {
        let setup = recommendations::RecommendationSetup {
            id: "s1".to_owned(),
            recommendation_id: "voice:fish".to_owned(),
            categories: vec!["voice".to_owned()],
            status: "completed".to_owned(),
            error: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            steps: vec![recommendations::RecommendationSetupStep {
                kind: "voice".to_owned(),
                label: "Voice snapshot".to_owned(),
                status: "completed".to_owned(),
                job_id: None,
                payload: serde_json::to_value(crate::download_queue::QueuedWork::Voice(
                    brazier_runtime::download::MlxDownloadRequest {
                        repo_id: "fishaudio/realtime1-mini-thinker".to_owned(),
                        engine: "vllm-omni".to_owned(),
                        revision: "main".to_owned(),
                    },
                ))
                .unwrap(),
            }],
        };
        assert_eq!(
            installed_model_id_for_setup(&setup).as_deref(),
            Some("vllm-omni:fishaudio/realtime1-mini-thinker")
        );
        let parsed: StartRecommendationSetupRequest = serde_json::from_value(json!({
            "recommendation_id": "image:flux",
            "categories": ["image"],
            "bundles": [],
            "required_bytes": 100
        }))
        .unwrap();
        assert!(parsed.works.is_empty());
    }

    #[tokio::test]
    async fn self_revocation_via_user_devices_endpoint_succeeds() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];
        let user = state.db.create_user("Alice", false).await.unwrap();
        let pairing = state
            .db
            .create_pairing_request_for(
                &user.id,
                "Alice Phone",
                &[
                    crate::client_auth::ClientScope::Inference,
                    crate::client_auth::ClientScope::Management,
                ],
                600,
            )
            .await
            .unwrap();
        let issued = state
            .db
            .claim_pairing_request(&pairing.request.id, &pairing.code)
            .await
            .unwrap();
        let app = router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/auth/users/{}/devices", user.id))
                    .header("authorization", format!("Bearer {}", issued.api_key))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn computer_devices_and_agent_computer_session_ownership() {
        let dir = tempdir().unwrap();
        let mut state = test_state(dir.path()).await;
        state.api_keys = vec!["owner-key".into()];

        let alice = state.db.create_user("Alice", true).await.unwrap();
        state
            .db
            .set_remote_computer_use(&alice.id, true)
            .await
            .unwrap();
        let alice_pair = state
            .db
            .create_pairing_request_for(
                &alice.id,
                "Alice Laptop",
                &[
                    crate::client_auth::ClientScope::Inference,
                    crate::client_auth::ClientScope::Management,
                    crate::client_auth::ClientScope::Agent,
                ],
                600,
            )
            .await
            .unwrap();
        let alice_key = state
            .db
            .claim_pairing_request(&alice_pair.request.id, &alice_pair.code)
            .await
            .unwrap()
            .api_key;

        let bob = state.db.create_user("Bob", true).await.unwrap();
        state
            .db
            .set_remote_computer_use(&bob.id, true)
            .await
            .unwrap();
        let bob_pair = state
            .db
            .create_pairing_request_for(
                &bob.id,
                "Bob Laptop",
                &[
                    crate::client_auth::ClientScope::Inference,
                    crate::client_auth::ClientScope::Management,
                    crate::client_auth::ClientScope::Agent,
                ],
                600,
            )
            .await
            .unwrap();
        let bob_key = state
            .db
            .claim_pairing_request(&bob_pair.request.id, &bob_pair.code)
            .await
            .unwrap()
            .api_key;

        let broker = state.computer_broker.clone();
        let app = router(state);

        // Create an agent session owned by Alice via the real API and attach a
        // computer session owned by that agent.
        let (status, agent_body) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/agent/sessions",
            json!({
                "title": "Mobile QA",
                "model": "test-model",
                "workspace_path": null
            }),
            &alice_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{agent_body}");
        let agent_id = agent_body["id"].as_str().unwrap().to_owned();
        let agent_owner = crate::agent_computer::session_owner(&agent_id);
        let computer_session = broker
            .create_session_owned(
                Some("Agent · Mobile".into()),
                crate::computer_types::ComputerTarget::Desktop,
                Some("test-model".into()),
                crate::computer_types::ComputerPermissionMode::Ask,
                None,
                &agent_owner,
            )
            .await
            .unwrap();

        // /api/v1/computer/devices returns structured capabilities for all targets.
        let (status, devices) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/computer/devices",
            Value::Null,
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{devices}");
        assert!(devices["browser"]["available"].is_boolean());
        assert!(devices["isolated"]["available"].is_boolean());
        assert!(devices["android"]["available"].is_boolean());
        assert!(devices["android"]["devices"].is_array());
        assert!(devices["android"]["avds"].is_array());
        assert!(devices["ios_simulator"]["available"].is_boolean());
        assert!(devices["ios_simulator"]["devices"].is_array());

        // /api/v1/computer/setup exposes mobile and isolated targets.
        let (status, setup) = request_with_api_key(
            &app,
            "GET",
            "/api/v1/computer/setup",
            Value::Null,
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{setup}");
        let targets = setup["targets"].as_array().unwrap();
        for expected in ["browser", "desktop", "android", "ios_simulator", "isolated"] {
            assert!(targets.iter().any(|t| t == expected), "missing {expected}");
        }

        // Boot/shutdown reject unknown target cleanly.
        let (status, _) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/computer/devices/boot",
            json!({"target": "unknown", "id": "x"}),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = request_with_api_key(
            &app,
            "POST",
            "/api/v1/computer/devices/shutdown",
            json!({"target": "unknown", "id": "x"}),
            "owner-key",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Alice can list her agent's computer sessions and read the computer session.
        let (status, listed) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/agent/sessions/{agent_id}/computer"),
            Value::Null,
            &alice_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(listed["sessions"][0]["id"], computer_session.id);
        let (status, detail) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/computer/sessions/{}", computer_session.id),
            Value::Null,
            &alice_key,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["id"], computer_session.id);

        // Bob cannot observe Alice's agent computer sessions or the underlying computer session.
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/agent/sessions/{agent_id}/computer"),
            Value::Null,
            &bob_key,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = request_with_api_key(
            &app,
            "GET",
            &format!("/api/v1/computer/sessions/{}", computer_session.id),
            Value::Null,
            &bob_key,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    mod user_isolation {
        include!("user_isolation_tests.rs");
    }
}
