use crate::daemon::Daemon;
use crate::daemon::checked;
use crate::session::{Event, Job};
use crate::workspace::preferences::{self, Change};
use crate::workspace::{Action, Page};
use crate::workspace::{PROFILES, get, post, segment};
use super::sdcpp::{self, Operation as SdcppOperation};
use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

#[cfg(test)]
mod tests;

const RUNTIME: &str = "/api/v1/runtime/settings";

pub(super) fn refresh_model_files(current: &Page, page: &Page, panel: &Value) -> Option<Action> {
    match page {
        Page::Files(repo) if current == page => Some(Action::ModelManage(Edit::HubFiles(
            repo.clone(),
            if panel["engine"] == "whisper.cpp" {
                "whisper.cpp"
            } else {
                "llama.cpp"
            },
        ))),
        _ => None,
    }
}

pub(crate) fn build_platform(hardware: &Value) -> Result<String> {
    let os = hardware["os"].as_str().unwrap_or_default();
    let arch = match hardware["architecture"].as_str() {
        Some("x86_64") => "x64",
        Some("aarch64") => "arm64",
        _ => anyhow::bail!("Unsupported host architecture for source builds."),
    };
    ensure!(
        matches!(os, "linux" | "macos" | "windows"),
        "Unsupported host OS for source builds."
    );
    Ok(format!("{os}-{arch}"))
}

fn validate_build_preview_target(plan: &Value, platform: &str) -> Result<()> {
    if plan["engine"] != "vllm" {
        return Ok(());
    }
    let target = plan["target"].as_str().unwrap_or_default();
    if platform == "macos-arm64" {
        ensure!(
            target == "metal",
            "vLLM on Apple Silicon uses the vLLM-Metal plugin; select the Metal target."
        );
    } else {
        ensure!(
            matches!(target, "cpu" | "cuda" | "rocm"),
            "vLLM source builds on this host require an explicit CPU, CUDA, or ROCm target."
        );
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) enum Edit {
    Settings(Page, Change),
    RemoveProjector(String, String),
    AttachProjector(String, String),
    DownloadProjector(String, String, String),
    RefreshArchives(&'static str),
    RemoveArchive(&'static str, String),
    PackRegistry(Value, Value),
    HubFiles(String, &'static str),
    HubDownload(String, &'static str, Vec<String>),
    ProbeRuntimes,
    BuildPlan(Value),
    SetBinding(String, Option<String>),
    ClearFinished,
    SuppressRecommendations(bool),
    Pirate(super::pirate::Operation, String),
    Sdcpp(SdcppOperation),
}

pub(crate) async fn hub_files(api: &Daemon, repo: &str, engine: &str) -> Result<Value> {
    let (owner, name) = repo.split_once('/').context("Expected owner/repo")?;
    let path = format!(
        "/api/v1/huggingface/models/{}/{}/files",
        segment(owner)?,
        segment(name)?
    );
    Ok(
        checked(api.request(Method::GET, &path).query(&[("engine", engine)]))
            .await?
            .json()
            .await?,
    )
}

async fn hub_files_data(api: &Daemon, repo: &str, engine: &str) -> Result<Value> {
    let (files, hardware, trust) = tokio::join!(
        hub_files(api, repo, engine),
        get(api, "/api/v1/hardware"),
        hub_trust(api, repo)
    );
    let mut data = files?;
    if let Ok(hw) = hardware {
        data["hardware"] = hw;
    }
    data["trust"] = trust.unwrap_or(Value::Null);
    data["engine"] = json!(engine);
    Ok(data)
}

pub(crate) async fn hub_trust(api: &Daemon, repo: &str) -> Result<Value> {
    let (owner, name) = repo.split_once('/').context("Expected owner/repo")?;
    let path = format!(
        "/api/v1/huggingface/models/{}/{}/trust",
        segment(owner)?,
        segment(name)?
    );
    get(api, &path).await
}

async fn runtime_data(api: &Daemon, probe: bool) -> Result<Value> {
    let route = if probe {
        "/api/v1/engines?probe=true"
    } else {
        "/api/v1/engines"
    };
    let list = api.list("/api/v1/runtimes?include_system=true");
    let hardware = get(api, "/api/v1/hardware");
    let settings = get(api, RUNTIME);
    let status = get(api, route);
    let (list, hardware, settings, status) = tokio::join!(list, hardware, settings, status);
    let settings = settings.ok().map(|mut s| {
        json!({
            "vllm_models":s["vllm_models"].take(), "vllm_model":s["vllm_model"].take(),
            "llama_release_channel":s["llama_release_channel"].take(),
            "whisper_release_channel":s["whisper_release_channel"].take(),
            "sdcpp_release_channel":s["sdcpp_release_channel"].take(),
            "target":s["target"].take(),
            "build_jobs":s["build_jobs"].take(),
            "threads":s["threads"].take(),
            "gpu_layers":s["gpu_layers"].take(),
            "context_size":s["context_size"].take(),
        })
    });
    let status = if probe {
        status?
    } else {
        status.unwrap_or_default()
    };
    let (llama_managed, whisper_managed, sdcpp_managed) = tokio::join!(
        get(api, "/api/v1/engines/llama.cpp/managed-status"),
        get(api, "/api/v1/engines/whisper.cpp/managed-status"),
        get(api, "/api/v1/engines/stable-diffusion.cpp/managed-status"),
    );
    let managed = json!({
        "llama.cpp": llama_managed.unwrap_or(Value::Null),
        "whisper.cpp": whisper_managed.unwrap_or(Value::Null),
        "stable-diffusion.cpp": sdcpp_managed.unwrap_or(Value::Null),
    });
    let diagnostics = [
        "llama_binary",
        "llama_probe",
        "mlx_lm_python",
        "mlx_vlm_python",
        "mlx_probe",
        "vllm_python",
        "platform_asset_tag",
    ];
    let diagnostics = Value::Object(
        diagnostics
            .into_iter()
            .filter_map(|key| {
                status
                    .get(key)
                    .cloned()
                    .map(|value| (key.to_owned(), value))
            })
            .collect(),
    );
    Ok(
        json!({"data":list?,"hardware":hardware?,"runtime_settings":settings,"diagnostics":diagnostics,"managed":managed,"probed":probe}),
    )
}

async fn queue_hub(api: &Daemon, repo: String, engine: &str, files: Vec<String>) -> Result<()> {
    let snapshot = match engine {
        "mlx-lm" | "mlx-vlm" => Some("mlx"),
        "streaming-asr" => Some("streaming-asr"),
        #[cfg(voice_enabled)]
        "vllm-omni" => Some("vllm-omni"),
        #[cfg(voice_enabled)]
        "fish-mlx" => Some("fish-mlx"),
        _ => None,
    };
    if let Some(kind) = snapshot {
        return post(
            api,
            &format!("/api/v1/models/download/queue/snapshot/{kind}"),
            json!({"repo_id":repo,"revision":"main","engine":engine}),
        )
        .await;
    }
    ensure!(
        matches!(engine, "llama.cpp" | "whisper.cpp") && !files.is_empty(),
        "Select one or more compatible model files."
    );
    let group = (files.len() > 1).then(uuid::Uuid::new_v4);
    for (queued, filename) in files.into_iter().enumerate() {
        let mut request =
            json!({"repo_id":repo,"filename":filename,"revision":"main","engine":engine});
        if let Some(group) = group {
            request["download_group"] = json!(group);
        }
        post(api, "/api/v1/models/download/queue", request)
        .await
        .with_context(|| format!("Could not queue {filename} ({queued} files already queued)"))?;
    }
    Ok(())
}

fn sdcpp_operation_error(context: &str, message: String) -> Value {
    json!({"outcome": "operation_error", "context": context, "message": message})
}

async fn load_sdcpp_catalog(api: &Daemon) -> Result<(Value, Value)> {
    let catalog = get(api, sdcpp::CATALOG).await?;
    let hardware = get(api, "/api/v1/hardware").await.unwrap_or(Value::Null);
    let bundles = catalog["data"]
        .as_array()
        .cloned()
        .map(Value::Array)
        .unwrap_or_else(|| json!([]));
    Ok((bundles, hardware))
}

/// Run one stable-diffusion.cpp workflow request and turn its result (or
/// failure) into the small event payload consumed by the Discover page.
async fn run_sdcpp(
    api: &Daemon,
    operation: SdcppOperation,
    events: &UnboundedSender<Event>,
) -> (Value, String) {
    match operation {
        SdcppOperation::Catalog => match load_sdcpp_catalog(api).await {
            Ok((bundles, hardware)) => (
                json!({"outcome": "catalog", "bundles": bundles, "hardware": hardware}),
                String::new(),
            ),
            Err(error) => (
                json!({"outcome": "catalog_error", "message": format!("{error:#}")}),
                String::new(),
            ),
        },
        SdcppOperation::Install { bundle, choices } => {
            let target = match sdcpp::queue_target(&bundle, &choices) {
                Ok(target) => target,
                Err(error) => {
                    return (
                        sdcpp_operation_error("install", format!("{error:#}")),
                        String::new(),
                    );
                }
            };
            if let Err(error) = post(api, sdcpp::INSTALL_QUEUE, target).await {
                return (
                    sdcpp_operation_error("install", format!("{error:#}")),
                    String::new(),
                );
            }
            let _ = crate::session::refresh(api, events).await;
            (
                json!({"outcome": "install_queued", "bundle_id": sdcpp::bundle_id(&bundle)}),
                format!("{} install queued", sdcpp::bundle_label(&bundle)),
            )
        }
        SdcppOperation::ConsentAndInstall {
            bundle,
            choices,
            hf_token_source,
        } => {
            if sdcpp::gated_blocked(&bundle, &hf_token_source) {
                return (
                    json!({
                        "outcome": "install_error",
                        "message": format!(
                            "{} includes a file from a gated repository. Accept its terms on Hugging Face and save an access token above first.",
                            sdcpp::bundle_label(&bundle)
                        ),
                    }),
                    String::new(),
                );
            }
            let bundle_id = sdcpp::bundle_id(&bundle);
            let body = match sdcpp::consent_body(&bundle) {
                Ok(body) => body,
                Err(error) => {
                    return (
                        sdcpp_operation_error("consent", format!("{error:#}")),
                        String::new(),
                    );
                }
            };
            if let Err(error) = post(api, sdcpp::CONSENT, body).await {
                return (
                    sdcpp_operation_error("consent", format!("{error:#}")),
                    String::new(),
                );
            }
            // Carry the fresh acceptance on the inline bundle too, matching
            // the Electron client's round-trip after accepting the terms.
            let mut accepted_bundle = bundle.clone();
            if let Some(consent) = accepted_bundle
                .get_mut("consent")
                .and_then(Value::as_object_mut)
            {
                consent.insert("accepted".into(), Value::Bool(true));
            }
            let target = match sdcpp::queue_target(&accepted_bundle, &choices) {
                Ok(target) => target,
                Err(error) => {
                    return (
                        json!({
                            "outcome": "install_error",
                            "accepted_bundle_id": bundle_id,
                            "message": format!("{error:#}"),
                        }),
                        "License accepted".into(),
                    );
                }
            };
            if let Err(error) = post(api, sdcpp::INSTALL_QUEUE, target).await {
                return (
                    json!({
                        "outcome": "install_error",
                        "accepted_bundle_id": bundle_id,
                        "message": format!("{error:#}"),
                    }),
                    "License accepted".into(),
                );
            }
            let _ = crate::session::refresh(api, events).await;
            (
                json!({
                    "outcome": "install_queued",
                    "bundle_id": bundle_id,
                    "accepted_bundle_id": bundle_id,
                }),
                format!(
                    "License accepted · {} install queued",
                    sdcpp::bundle_label(&bundle)
                ),
            )
        }
        SdcppOperation::Assemble {
            repo_id,
            path,
            modality,
        } => {
            let body = match sdcpp::assemble_body(&repo_id, &path, modality.as_deref()) {
                Ok(body) => body,
                Err(error) => {
                    return (
                        sdcpp_operation_error("assemble", format!("{error:#}")),
                        String::new(),
                    );
                }
            };
            let response = match checked(api.request(Method::POST, sdcpp::ASSEMBLE).json(&body)).await
            {
                Ok(response) => match response.json::<Value>().await {
                    Ok(response) => response,
                    Err(error) => {
                        return (
                            sdcpp_operation_error("assemble", format!("{error:#}")),
                            String::new(),
                        );
                    }
                },
                Err(error) => {
                    return (
                        sdcpp_operation_error("assemble", format!("{error:#}")),
                        String::new(),
                    );
                }
            };
            (
                json!({"outcome": "proposal", "response": response}),
                String::new(),
            )
        }
        SdcppOperation::Save {
            bundle,
            install,
            hf_token_source,
        } => {
            let saved = match checked(api.request(Method::PUT, sdcpp::BUNDLES).json(&bundle)).await
            {
                Ok(response) => match response.json::<Value>().await {
                    Ok(saved) => saved,
                    Err(error) => {
                        return (
                            sdcpp_operation_error("save", format!("{error:#}")),
                            String::new(),
                        );
                    }
                },
                Err(error) => {
                    return (
                        sdcpp_operation_error("save", format!("{error:#}")),
                        String::new(),
                    );
                }
            };
            let mut payload = json!({"outcome": "saved", "saved": saved});
            if let Ok((bundles, hardware)) = load_sdcpp_catalog(api).await {
                payload["bundles"] = bundles;
                payload["hardware"] = hardware;
            }
            let label = sdcpp::bundle_label(&saved);
            let mut notice = format!("Saved {label}");
            if install {
                let id = sdcpp::bundle_id(&saved);
                if id.is_empty() {
                    payload["install_error"] = json!("saved bundle is missing an id");
                    notice = format!("Saved {label} · install failed");
                } else if sdcpp::gated_blocked(&saved, &hf_token_source) {
                    payload["install_error"] = json!(format!(
                        "{} includes a file from a gated repository. Accept its terms on Hugging Face and save an access token above first.",
                        sdcpp::bundle_label(&saved)
                    ));
                    notice = format!("Saved {label} · install failed");
                } else if sdcpp::license_required(&saved) {
                    payload["consent_bundle"] = saved.clone();
                    notice = format!("Saved {label} · license acceptance required");
                } else if let Err(error) =
                    post(api, sdcpp::INSTALL_QUEUE, json!({"id": id})).await
                {
                    payload["install_error"] = json!(format!("{error:#}"));
                    notice = format!("Saved {label} · install failed");
                } else {
                    let _ = crate::session::refresh(api, events).await;
                    payload["installed"] = json!(true);
                    notice = format!("Saved and queued {label}");
                }
            }
            (payload, notice)
        }
        SdcppOperation::Delete { id } => {
            let path = match segment(&id) {
                Ok(id) => format!("{}/{}", sdcpp::BUNDLES, id),
                Err(error) => {
                    return (
                        sdcpp_operation_error("delete", format!("{error:#}")),
                        String::new(),
                    );
                }
            };
            if let Err(error) = checked(api.request(Method::DELETE, &path)).await {
                return (
                    sdcpp_operation_error("delete", format!("{error:#}")),
                    String::new(),
                );
            }
            let mut payload = json!({"outcome": "deleted", "deleted": id});
            if let Ok((bundles, hardware)) = load_sdcpp_catalog(api).await {
                payload["bundles"] = bundles;
                payload["hardware"] = hardware;
            }
            (payload, "Bundle forgotten".into())
        }
    }
}

async fn archive_library(api: &Daemon, source: &'static str, refresh: bool) -> Result<Value> {
    let mut library = get(
        api,
        &format!("/api/v1/knowledge/{source}?refresh={refresh}"),
    )
    .await?;
    if source == "packs" && library["enabled"] == true {
        library["registry_settings"] = get(api, "/api/v1/knowledge/registry").await?;
    }
    Ok(library)
}

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Profile(id) => {
            let mut settings = get(api, PROFILES).await?;
            let profile = settings["models"][id].take();
            let detected = settings["detected_capabilities"][id].take();
            let (
                placement,
                draft_options,
                projector_options,
                chat_template,
                adapters,
                runtime_settings,
                hardware,
                capabilities,
            ) = tokio::join!(
                async {
                    match checked(
                        api.request(Method::GET, "/api/v1/models/placement")
                            .query(&[("model_id", id)]),
                    )
                    .await
                    {
                        Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
                        Err(_) => Value::Null,
                    }
                },
                async {
                    match checked(
                        api.request(Method::GET, "/api/v1/models/draft-options")
                            .query(&[("model_id", id.as_str())]),
                    )
                    .await
                    {
                        Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
                        Err(_) => Value::Null,
                    }
                },
                async {
                    match checked(
                        api.request(Method::GET, "/api/v1/models/projector-options")
                            .query(&[("model_id", id.as_str())]),
                    )
                    .await
                    {
                        Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
                        Err(_) => Value::Null,
                    }
                },
                async {
                    match checked(
                        api.request(Method::GET, "/api/v1/models/chat-template")
                            .query(&[("model_id", id.as_str())]),
                    )
                    .await
                    {
                        Ok(response) => response.json::<Value>().await.unwrap_or(Value::Null),
                        Err(_) => Value::Null,
                    }
                },
                async { get(api, "/api/v1/adapters").await.unwrap_or_else(|_| json!({"data":[]})) },
                async { get(api, RUNTIME).await.unwrap_or(Value::Null) },
                async { get(api, "/api/v1/hardware").await.unwrap_or(Value::Null) },
                async { get(api, "/api/v1/capabilities").await.unwrap_or(Value::Null) },
            );
            // An overridden model is listed with the override; the defaults
            // shown beside it are what clearing it would restore.
            let capabilities = if detected.is_object() {
                detected
            } else {
                crate::configure::capabilities_for_model(&capabilities, id)
            };
            json!({
                "profile": profile,
                "placement": placement,
                "draft_options": draft_options,
                "projector_options": projector_options,
                "chat_template": chat_template,
                "adapters": adapters["data"],
                "runtime_settings": runtime_settings,
                "hardware": hardware,
                "capabilities": capabilities,
            })
        }
        Page::Recommendations => {
            let mut data = get(api, "/api/v1/recommendations").await?;
            data["setups"] = json!(api.list("/api/v1/recommendations/setups").await.unwrap_or_default());
            data
        },
        Page::Archives(source) => archive_library(api, source, false).await?,
        Page::Knowledge => get(api, "/api/v1/knowledge/sources").await?,
        Page::Models => {
            let settings = get(api, RUNTIME).await.ok().map(|mut settings| {
                json!({"extra_model_library_paths":settings["extra_model_library_paths"].take()})
            });
            let mut paths = get(api, "/api/v1/models/library-paths/suggestions")
                .await
                .ok();
            let unavailable = paths.as_mut().map(|paths| paths["unavailable"].take());
            let bindings = get(api, "/api/v1/models/bindings").await.ok();
            let runtimes = api.list("/api/v1/runtimes?include_system=true").await.ok();
            let profiles = get(api, PROFILES).await.ok();
            json!({"runtime_settings":settings,
                "library_unavailable":unavailable,
                "library_suggestions":paths.map(|mut p| p["suggestions"].take()),
                "runtime_defaults":bindings.as_ref().map(|b| b["defaults"].clone()),
                "bindings":bindings.map(|mut b| b["bindings"].take()),
                "runtimes":runtimes,
                "profiles":profiles.map(|mut p| p["models"].take()).unwrap_or_else(|| json!({}))})
        }
        Page::Runtimes => runtime_data(api, false).await?,
        Page::Files(repo) => hub_files_data(api, repo, "llama.cpp").await?,
        _ => Value::Null,
    })
}

pub(crate) async fn save_profile(
    api: &Daemon,
    id: &str,
    profile: &Value,
    original: &Value,
) -> Result<Value> {
    let current = get(api, PROFILES).await?["models"][id].take();
    ensure!(
        current == *original
            || crate::configure::merged_profile(&api.preference_scope(), id, &current) == *original
            || (current.is_null()
                && original
                    .as_object()
                    .is_some_and(|p| p.len() == 1 && p.contains_key("kind"))),
        "Settings changed on the host. Refresh before saving."
    );
    if profile.is_null() {
        post(api, &format!("{PROFILES}/reset"), json!({"model_id":id})).await?;
        return Ok(Value::Null);
    }
    put_profile(api, id, profile).await
}

/// Store a profile and return it as the daemon kept it.
pub(crate) async fn put_profile(api: &Daemon, id: &str, profile: &Value) -> Result<Value> {
    let mut saved = checked(
        api.request(Method::PUT, PROFILES)
            .json(&json!({"model_id":id,"profile":profile})),
    )
    .await?
    .json::<Value>()
    .await?;
    Ok(saved["models"][id].take())
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    _jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    let confirmed = matches!(action, ConfirmModel(_) | LoadAgent(_, true));
    let page = match action {
        ModelManage(edit) => match edit {
            Edit::Pirate(op, query) => {
                let pirate = super::pirate::run(api, op, &query).await?;
                events.unbounded_send(Event::Panel(
                    Page::Discover,
                    json!({"pirate":pirate}),
                    String::new(),
                ))?;
                return Ok(None);
            }
            Edit::HubFiles(repo, engine) => {
                let data = hub_files_data(api, &repo, engine).await?;
                events.unbounded_send(Event::Panel(Page::Files(repo), data, String::new()))?;
                return Ok(None);
            }
            Edit::HubDownload(repo, engine, files) => {
                queue_hub(api, repo, engine, files).await?;
                crate::session::refresh(api, events).await?;
                return Ok(None);
            }
            Edit::ProbeRuntimes => {
                let data = runtime_data(api, true).await?;
                events.unbounded_send(Event::Panel(
                    Page::Runtimes,
                    data,
                    "Diagnostics updated".into(),
                ))?;
                return Ok(None);
            }
            Edit::BuildPlan(plan) => {
                let hardware = get(api, "/api/v1/hardware").await?;
                let platform = build_platform(&hardware)?;
                validate_build_preview_target(&plan, &platform)?;
                let mut request = plan.clone();
                request["platform"] = json!(platform);
                let mut data: Value = checked(
                    api.request(Method::POST, "/api/v1/engines/build-plan")
                        .json(&request),
                )
                .await?
                .json()
                .await?;
                data["request"] = plan;
                events.unbounded_send(Event::Panel(Page::Build, data, String::new()))?;
                return Ok(None);
            }
            Edit::SetBinding(model, runtime) => {
                checked(
                    api.request(Method::PUT, "/api/v1/models/bindings")
                        .json(&json!({"model_id":model,"runtime_id":runtime})),
                )
                .await?;
                *notice = "Model runtime updated".into();
                Page::Models
            }
            Edit::ClearFinished => {
                checked(api.request(Method::DELETE, "/api/v1/models/downloads/finished")).await?;
                Page::Downloads
            }
            Edit::RefreshArchives(source) => {
                let data = archive_library(api, source, true).await?;
                events.unbounded_send(Event::Panel(Page::Archives(source), data, String::new()))?;
                return Ok(None);
            }
            Edit::RemoveArchive(source, id) => {
                checked(api.request(
                    Method::DELETE,
                    &format!("/api/v1/knowledge/{source}/{}", segment(&id)?),
                ))
                .await?;
                *notice = "Archive removed".into();
                Page::Archives(source)
            }
            Edit::PackRegistry(original, updated) => {
                let path = "/api/v1/knowledge/registry";
                ensure!(
                    get(api, path).await? == original,
                    "Registry changed on the host. Refresh before saving."
                );
                checked(api.request(Method::PUT, path).json(&updated)).await?;
                *notice = "Pack registry saved".into();
                Page::Archives("packs")
            }
            Edit::SuppressRecommendations(suppressed) => {
                checked(
                    api.request(Method::PUT, "/api/v1/recommendations/state")
                        .json(&json!({"suppressed": suppressed})),
                )
                .await?;
                *notice = if suppressed {
                    "Recommendation change notices are off".into()
                } else {
                    "Recommendation change notices are on".into()
                };
                Page::Recommendations
            }
            Edit::Settings(page, change) => {
                let (_, message) = preferences::save(api, change).await?;
                *notice = message;
                page
            }
            Edit::RemoveProjector(model, filename) => {
                checked(
                    api.request(Method::DELETE, "/api/v1/models/projector")
                        .json(&json!({"model_id":model,"filename":filename})),
                )
                .await?;
                *notice = "Projector removed".into();
                Page::Models
            }
            Edit::AttachProjector(model, path) => {
                post(
                    api,
                    "/api/v1/models/projector/attach",
                    json!({"model_id":model,"source_path":path}),
                )
                .await?;
                *notice = "Projector attached".into();
                Page::Models
            }
            Edit::DownloadProjector(model, repo, filename) => {
                post(api, "/api/v1/models/download/queue",
                    json!({"repo_id":repo,"filename":filename,"revision":"main","engine":"llama.cpp","beside_model_id":model})).await?;
                *notice = "Projector queued".into();
                Page::Downloads
            }
            Edit::Sdcpp(operation) => {
                let (payload, sdcpp_notice) = run_sdcpp(api, operation, events).await;
                events.unbounded_send(Event::Panel(
                    Page::Discover,
                    json!({"sdcpp": payload}),
                    sdcpp_notice,
                ))?;
                return Ok(None);
            }
        },
        Profile(id, profile, original) => {
            let patch = crate::configure::capability_patch(&profile);
            let saved = save_profile(api, &id, &profile, &original).await?;
            crate::configure::save_capability_overrides_for(
                &api.preference_scope(),
                &id,
                &crate::configure::unsaved_capabilities(&patch, &saved),
            )?;
            if crate::configure::changes_capabilities(&profile, &original) {
                let _ = crate::session::refresh(api, events).await;
            }
            *notice = if profile.is_null() { "Profile reset" } else { "Model settings saved" }.into();
            Page::Profile(id)
        }
        Build(plan) => {
            // Streaming requests create durable queue entries before returning
            // headers. The daemon continues the build after this client detaches.
            checked(
                api.request(Method::POST, "/api/v1/runtimes/build?stream=true")
                    .json(&plan),
            )
            .await?;
            *notice = "Build queued".into();
            Page::Downloads
        }
        CancelBuild(id) => {
            post(
                api,
                "/api/v1/runtimes/build/cancel-job",
                json!({"job_id":id}),
            )
            .await?;
            Page::Downloads
        }
        Bundle(id) => {
            post(api, "/api/v1/models/sdcpp/install/queue", json!({"id":id})).await?;
            Page::Downloads
        }
        Recommended(category, entry) => {
            post(
                api,
                "/api/v1/recommendations/setups",
                setup(category, &entry)?,
            )
            .await?;
            Page::Downloads
        }
        FindKnowledge(q) => {
            let mut found = checked(
                api.request(Method::POST, "/api/v1/knowledge/search")
                    .json(&json!({"query":q})),
            )
            .await?
            .json::<Value>()
            .await?;
            found["sources"] = get(api, "/api/v1/knowledge/sources").await?["sources"].take();
            events.unbounded_send(Event::Panel(Page::Knowledge, found, String::new()))?;
            return Ok(None);
        }
        InstallArchive(source, id) => {
            post(
                api,
                &format!("/api/v1/knowledge/{source}/install"),
                json!({"id":id}),
            )
            .await?;
            *notice = "Archive queued. Track installation in Downloads.".into();
            Page::Archives(source)
        }
        Search(q, engine) => {
            let mut hits: Value = checked(
                api.request(Method::GET, "/api/v1/huggingface/models")
                    .query(&[("q", q.as_str()), ("engine", engine), ("limit", "100")]),
            )
            .await?
            .json()
            .await?;
            hits["engine"] = json!(engine);
            events.unbounded_send(Event::Panel(Page::Discover, hits, String::new()))?;
            return Ok(None);
        }
        Download(repo, file) => {
            post(
                api,
                "/api/v1/models/download/queue",
                json!({"repo_id":repo,"filename":file,"revision":"main","engine":"llama.cpp"}),
            )
            .await?;
            Page::Downloads
        }
        Transfer(id, op) => {
            ensure!(
                matches!(op.as_str(), "pause" | "resume" | "cancel" | "dismiss"),
                "Invalid action"
            );
            post(
                api,
                &format!("/api/v1/models/download/{op}"),
                json!({"job_id":id}),
            )
            .await?;
            Page::Downloads
        }
        action @ (Load(_) | LoadAgent(..) | ConfirmModel(Some(_))) => {
            let (id, mode) = match action {
                LoadAgent(id, _) => (id, "agent"),
                Load(id) | ConfirmModel(Some(id)) => (id, "chat"),
                _ => unreachable!(),
            };
            let mut body = load_model(api, &id, mode, confirmed, events).await?;
            let mut residency = body["residency"].take();
            residency["model_id"] = body["model_id"].take();
            events.unbounded_send(Event::ModelResidency(residency))?;
            return Ok(None);
        }
        CancelLoad(id) => {
            cancel_load(api, &id).await?;
            return Ok(None);
        }
        Unload | ConfirmModel(None) => {
            checked(api.request(Method::DELETE, "/api/v1/models/loaded").header("x-brazier-confirm-interrupt", confirmed.to_string())).await?;
            events.unbounded_send(Event::ModelResidency(json!({"model_id":null})))?;
            return Ok(None);
        }
        Runtime(id, active) => {
            let op = if active { "deactivate" } else { "activate" };
            post(api, &format!("/api/v1/runtimes/{op}"), json!({"id":id})).await?;
            Page::Runtimes
        }
        Install(engine) => {
            let target = get(api, RUNTIME)
                .await
                .ok()
                .and_then(|settings| {
                    settings["target"]
                        .as_str()
                        .filter(|target| *target != "auto")
                        .map(str::to_owned)
                });
            checked(
                api.request(
                    Method::POST,
                    &format!("/api/v1/engines/{}/ensure", segment(&engine)?),
                )
                .json(&json!({"target": target, "force": false})),
            )
            .await?;
            Page::Runtimes
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}

/// Ask the host to stop a load, and wait until it has.
async fn cancel_load(api: &Daemon, id: &str) -> Result<()> {
    // The request to load may still be on its way there.
    for wait in [100, 400, 1000, 0] {
        let mut request = api.request(Method::DELETE, "/api/v1/models/prepare");
        request = request.query(&[("model_id", id)]);
        let response = request.send().await?;
        if matches!(response.status().as_u16(), 404 | 405) {
            anyhow::bail!(
                "This host cannot stop a model that is loading. Update Brazier on it to add that."
            );
        }
        let answer: Value = response.error_for_status()?.json().await?;
        if answer["cancelled"] == true {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
    }
    Ok(())
}

/// The host sends a keep-alive every ten seconds, so this long a silence means
/// the connection is gone, however long the model takes.
const LOAD_SILENCE: std::time::Duration = std::time::Duration::from_secs(45);

/// Load a model, passing on what the host says it is doing meanwhile.
async fn load_model(
    api: &Daemon,
    id: &str,
    mode: &str,
    confirmed: bool,
    events: &UnboundedSender<Event>,
) -> Result<Value> {
    use futures::StreamExt;
    let response = checked(
        api.request(Method::POST, "/api/v1/models/prepare?stream=true")
            .header("x-brazier-confirm-interrupt", confirmed.to_string())
            .json(&json!({"model_id":id,"mode":mode})),
    )
    .await?;
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    loop {
        let chunk = tokio::time::timeout(LOAD_SILENCE, stream.next())
            .await
            .map_err(|_| anyhow::anyhow!("Lost contact with the host while the model was loading"))?
            .ok_or_else(|| anyhow::anyhow!("The host stopped before the model was ready"))??;
        buffer.extend_from_slice(&chunk);
        while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            if let Some(ready) = load_event(&line, events)? {
                return Ok(ready);
            }
        }
    }
}

/// One line of the load's event stream. The final body once the model is ready.
fn load_event(line: &[u8], events: &UnboundedSender<Event>) -> Result<Option<Value>> {
    let Some(data) = line.strip_prefix(b"data:") else {
        return Ok(None);
    };
    let event: Value = serde_json::from_slice(data)?;
    if let Some(error) = event["error"]["message"].as_str() {
        return Err(crate::daemon::host_error(error.to_owned(), &event));
    }
    if event["status"] == "ready" {
        return Ok(Some(event));
    }
    if let Some(message) = event["message"].as_str() {
        events.unbounded_send(Event::ModelProgress(message.to_owned()))?;
    }
    Ok(None)
}

pub(crate) fn setup(category: &str, entry: &Value) -> Result<Value> {
    let files = entry["files"].as_array().cloned().unwrap_or_default();
    let works: Vec<Value> = files
        .iter()
        .chain(entry["companion_files"].as_array().into_iter().flatten())
        .chain(entry["draft_files"].as_array().into_iter().flatten())
        .map(|file| {
            json!({
                "kind": "gguf",
                "repo_id": entry["repo_id"],
                "filename": file,
                "revision": "main",
                "engine": "llama.cpp"
            })
        })
        .collect();
    let entry_variant = entry["variant"]
        .as_str()
        .filter(|variant| !variant.is_empty());
    let mut bundles: Vec<Value> = Vec::new();
    let parts = entry["parts"].as_array().map(Vec::as_slice).unwrap_or_default();
    for part in parts {
        let Some(bundle_id) = part["bundle_id"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let variant = part["variant"]
            .as_str()
            .filter(|variant| !variant.is_empty())
            .or(entry_variant);
        let mut bundle = json!({
            "bundle_id": bundle_id,
            "variant": variant,
            "role": part["role"],
        });
        if let Some(label) = part["label"].as_str().filter(|label| !label.is_empty()) {
            bundle["label"] = json!(label);
        }
        bundles.push(bundle);
    }
    if parts.is_empty()
        && let Some(bundle_id) = entry["bundle_id"].as_str().filter(|id| !id.is_empty())
    {
        let mut bundle = json!({
            "bundle_id": bundle_id,
            "variant": entry_variant,
        });
        if let Some(label) = entry["label"].as_str().filter(|label| !label.is_empty()) {
            bundle["label"] = json!(label);
            bundle["role"] = json!("model");
        }
        bundles.push(bundle);
    }
    ensure!(
        !works.is_empty() || !bundles.is_empty(),
        "No compatible files or bundles"
    );
    let mut build = entry["runtime_build"].clone();
    if build.is_object() {
        build["jobs"] = json!(0);
    }
    let mut body = json!({
        "recommendation_id": entry["id"],
        "categories": [category],
        "works": works,
        "build": build,
        "required_bytes": entry["bytes"].as_u64().unwrap_or_default(),
    });
    if !bundles.is_empty() {
        body["bundles"] = json!(bundles);
    }
    Ok(body)
}
