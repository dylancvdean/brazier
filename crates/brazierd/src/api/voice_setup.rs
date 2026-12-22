//! One place that knows what live voice still needs on this computer, and one
//! request that gets all of it: the license, the models and the engine.

use super::*;
use crate::recommendations::{VoiceLicense, VoiceModel, VoiceRecommendation};

const CATEGORY: &str = "voice";

/// Where each voice engine is built from.
fn engine_source(engine: &str) -> Option<(&'static str, &'static str)> {
    match engine {
        voice::ENGINE_VLLM_OMNI => Some(("https://github.com/vllm-project/vllm-omni", "main")),
        // The worker ships with Brazier; the repository only names its origin.
        voice::ENGINE_FISH_MLX => Some(("https://github.com/ml-explore/mlx-lm", "bundled")),
        _ => None,
    }
}

/// A snapshot whose every weight file has arrived.
fn snapshot_complete(dir: &std::path::Path) -> bool {
    let index = std::fs::read(dir.join("model.safetensors.index.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    match index
        .as_ref()
        .and_then(|index| index["weight_map"].as_object())
    {
        Some(weights) => weights
            .values()
            .filter_map(Value::as_str)
            .all(|file| dir.join(file).is_file()),
        None => voice::directory_is_voice_model(dir),
    }
}

fn model_installed(data_dir: &std::path::Path, model: &VoiceModel) -> bool {
    let root = if model.kind == voice::ENGINE_FISH_MLX {
        voice::fish_mlx_download_root(data_dir, &model.repo_id)
    } else {
        voice::vllm_omni_download_root(data_dir, &model.repo_id)
    };
    root.is_ok_and(|dir| snapshot_complete(&dir))
}

/// What this computer can run and which parts of it are here already.
struct Plan {
    stack: VoiceRecommendation,
    engine: String,
    installed: Vec<bool>,
    engine_ready: bool,
}

impl Plan {
    fn missing(&self) -> impl Iterator<Item = &VoiceModel> {
        self.stack
            .models
            .iter()
            .zip(&self.installed)
            .filter(|(_, installed)| !**installed)
            .map(|(model, _)| model)
    }

    fn missing_bytes(&self) -> u64 {
        self.missing().filter_map(|model| model.bytes).sum()
    }

    fn complete(&self) -> bool {
        self.engine_ready && self.missing().next().is_none()
    }
}

async fn plan(state: &AppState) -> ApiResult<Option<Plan>> {
    let data_dir = state.data_dir.clone();
    let has_token = crate::hf_auth::token_configured(&state.data_dir);
    let override_path = state.runtime.settings().await.voice_python;
    tokio::task::spawn_blocking(move || {
        let stack =
            recommendations::catalog(&data_dir).voice_for(&crate::hardware::detect(), has_token)?;
        let engine = stack.models.first()?.kind.clone();
        let installed = stack
            .models
            .iter()
            .map(|model| model_installed(&data_dir, model))
            .collect();
        let engine_ready = voice::resolve_python_for_model(
            &data_dir,
            override_path.as_deref(),
            Some(&format!("{engine}:{}", stack.models[0].repo_id)),
        )
        .is_some();
        Some(Plan {
            stack,
            engine,
            installed,
            engine_ready,
        })
    })
    .await
    .map_err(ApiError::internal)
}

/// What a computer needs for live voice, for one that falls short.
fn requirement(tiers: &[recommendations::VoiceTierRecommendation]) -> String {
    let hosts: Vec<_> = tiers
        .iter()
        .map(|tier| {
            if tier.platforms.iter().any(|os| os == "macos") {
                format!(
                    "a Mac with Apple silicon and at least {} GB of memory",
                    tier.min_gb
                )
            } else {
                format!(
                    "a Linux computer with at least {} GB of graphics memory",
                    tier.min_gb
                )
            }
        })
        .collect();
    format!("Live voice needs {}.", hosts.join(", or "))
}

async fn license_accepted(state: &AppState, license: Option<&VoiceLicense>) -> ApiResult<bool> {
    let Some(license) = license.filter(|license| license.requires_acceptance) else {
        return Ok(true);
    };
    crate::license_store::has_consent(&state.db, &license.id, &license.version)
        .await
        .map_err(ApiError::internal)
}

/// What is installed, what is missing, and how a running setup is doing.
pub(super) async fn status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let enabled = voice_enabled(&state).await;
    let Some(plan) = plan(&state).await? else {
        return Ok(Json(json!({
            "supported": false,
            "enabled": enabled,
            "ready": false,
            "reason": requirement(&recommendations::catalog(&state.data_dir).voice_tiers),
        })));
    };
    let setup = advance_recommendation_setups(&state)
        .await?
        .into_iter()
        .rev()
        .find(|setup| setup.categories.iter().any(|category| category == CATEGORY));
    let mut license = serde_json::to_value(&plan.stack.license).map_err(ApiError::internal)?;
    if license.is_object() {
        license["accepted"] = json!(license_accepted(&state, plan.stack.license.as_ref()).await?);
    }
    let models: Vec<_> = plan
        .stack
        .models
        .iter()
        .zip(&plan.installed)
        .map(|(model, installed)| {
            json!({
                "label": model.label,
                "repo_id": model.repo_id,
                "bytes": model.bytes,
                "installed": installed,
            })
        })
        .collect();
    let blocker = if plan.engine_ready {
        None
    } else {
        builds::python_build_preflight().err()
    };
    Ok(Json(json!({
        "supported": true,
        "enabled": enabled,
        "ready": enabled && plan.complete(),
        "label": plan.stack.label,
        "experimental": plan.stack.experimental,
        "license": license,
        "models": models,
        "engine": { "id": plan.engine, "installed": plan.engine_ready },
        "download_bytes": plan.missing_bytes(),
        "blocker": blocker,
        "setup": setup.map(|setup| setup_json(&state.data_dir, &setup)),
    })))
}

#[derive(Deserialize)]
pub(super) struct SetupRequest {
    /// The license the person was shown and accepted, named exactly so that a
    /// newer text is never accepted unseen.
    #[serde(default)]
    accept_license: Option<AcceptedLicense>,
}

#[derive(Deserialize)]
struct AcceptedLicense {
    id: String,
    version: String,
}

/// Turn live voice on and get whatever is missing for it.
pub(super) async fn start(
    State(state): State<AppState>,
    Json(request): Json<SetupRequest>,
) -> ApiResult<Json<Value>> {
    let Some(plan) = plan(&state).await? else {
        return Err(ApiError::bad_request(requirement(
            &recommendations::catalog(&state.data_dir).voice_tiers,
        )));
    };
    if !license_accepted(&state, plan.stack.license.as_ref()).await? {
        let license = plan.stack.license.as_ref();
        let accepted = request.accept_license.as_ref().is_some_and(|accepted| {
            license.is_some_and(|license| {
                accepted.id == license.id && accepted.version == license.version
            })
        });
        if !accepted {
            return Err(ApiError::bad_request(
                "Read and accept the voice model license first.",
            ));
        }
        if let Some(license) = license {
            crate::license_store::record_consent(&state.db, &license.id, &license.version)
                .await
                .map_err(ApiError::internal)?;
        }
    }
    let build = if plan.engine_ready {
        None
    } else {
        builds::python_build_preflight().map_err(ApiError::bad_request)?;
        let (repository, revision) = engine_source(&plan.engine)
            .ok_or_else(|| ApiError::bad_request("This voice engine cannot be installed here."))?;
        Some(builds::BuildRequest {
            engine: plan.engine.clone(),
            repository: repository.to_owned(),
            revision: revision.to_owned(),
            name: None,
            target: None,
            jobs: None,
        })
    };
    if !voice_enabled(&state).await {
        let mut settings = state.runtime.settings().await;
        settings.voice_enabled = Some(true);
        state
            .runtime
            .update_settings(settings)
            .await
            .map_err(ApiError::internal)?;
    }
    let works: Vec<_> = plan
        .missing()
        .map(|model| {
            crate::download_queue::QueuedWork::Voice(download::MlxDownloadRequest {
                repo_id: model.repo_id.clone(),
                engine: model.kind.clone(),
                revision: default_main_revision(),
            })
        })
        .collect();
    if !works.is_empty() || build.is_some() {
        let _ = start_recommendation_setup(
            State(state.clone()),
            Json(StartRecommendationSetupRequest {
                recommendation_id: "live-voice".to_owned(),
                categories: vec![CATEGORY.to_owned()],
                works,
                bundles: Vec::new(),
                required_bytes: plan.missing_bytes(),
                build,
            }),
        )
        .await?;
    }
    status(State(state)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_counts_only_when_every_shard_is_there() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!snapshot_complete(dir.path()));
        std::fs::write(dir.path().join("a.safetensors"), b"x").unwrap();
        assert!(snapshot_complete(dir.path()));
        std::fs::write(
            dir.path().join("model.safetensors.index.json"),
            r#"{"weight_map":{"one":"a.safetensors","two":"b.safetensors"}}"#,
        )
        .unwrap();
        assert!(!snapshot_complete(dir.path()));
        std::fs::write(dir.path().join("b.safetensors"), b"x").unwrap();
        assert!(snapshot_complete(dir.path()));
    }

    #[test]
    fn every_recommended_voice_stack_can_be_set_up() {
        let catalog = recommendations::catalog(tempfile::tempdir().unwrap().path());
        for tier in &catalog.voice_tiers {
            assert!(engine_source(&tier.models[0].kind).is_some(), "{}", tier.id);
            for model in &tier.models {
                assert_eq!(model.kind, tier.models[0].kind, "{}", model.id);
                assert!(model.bytes.is_some(), "{}", model.id);
            }
            // The first model is the one a finished setup makes the default.
            assert!(!voice::is_companion_repo(&tier.models[0].repo_id));
        }
        let text = requirement(&catalog.voice_tiers);
        assert!(text.contains("Mac") && text.contains("Linux"), "{text}");
    }
}
