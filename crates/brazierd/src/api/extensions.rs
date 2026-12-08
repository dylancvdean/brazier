use super::*;
use brazier_runtime::extensions::{self, InstallRequest, Package, Plan};

pub(super) async fn plan_install(
    State(state): State<AppState>,
    Json(request): Json<InstallRequest>,
) -> ApiResult<Json<Plan>> {
    tokio::task::spawn_blocking(move || extensions::plan(&state.data_dir, request))
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .map_err(ApiError::bad_request)
}

#[derive(Deserialize)]
pub(super) struct Confirmation {
    request: InstallRequest,
    plan_hash: String,
}

pub(super) async fn install(
    State(state): State<AppState>,
    Json(confirm): Json<Confirmation>,
) -> ApiResult<Json<Package>> {
    let package = extensions::confirm(state.data_dir.clone(), confirm.request, confirm.plan_hash)
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    Ok(Json(package))
}

use brazier_runtime::extensions::catalog::{Bundle, DownloadPlan, Selection};

pub(super) async fn catalog(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let package = extensions::installed(&state.data_dir, &id).map_err(ApiError::not_found)?;
    let host = crate::hardware::detect();
    let entries: Vec<_> = package
        .request
        .manifest
        .models
        .catalog
        .iter()
        .map(|entry| {
            let mut value = json!(entry);
            value["recommended"] = json!(entry.recommended(&host));
            value
        })
        .collect();
    Ok(Json(json!({"catalog":entries})))
}

fn selected(state: &AppState, id: &str, selection: Selection) -> ApiResult<Bundle> {
    let package = extensions::installed(&state.data_dir, id).map_err(ApiError::not_found)?;
    Bundle::resolve(&package, selection).map_err(ApiError::bad_request)
}

pub(super) async fn download_plan(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(selection): Json<Selection>,
) -> ApiResult<Json<DownloadPlan>> {
    let bundle = selected(&state, &id, selection)?;
    tokio::task::spawn_blocking(move || bundle.plan(&state.data_dir))
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .map_err(ApiError::bad_request)
}

#[derive(Deserialize)]
pub(super) struct DownloadConfirmation {
    selection: Selection,
    plan_hash: String,
}

pub(super) async fn download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<DownloadConfirmation>,
) -> ApiResult<Json<Value>> {
    let bundle = selected(&state, &id, request.selection)?;
    let digest = extensions::catalog::digest(&bundle).map_err(ApiError::internal)?;
    if digest != request.plan_hash {
        return Err(ApiError::conflict("download plan changed; review it again"));
    }
    enqueue_work(
        &state,
        crate::download_queue::QueuedWork::RecipeModel(bundle),
    )
    .await
}

pub(super) async fn recipes(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(
        json!({"recipes":extensions::index::browse(&state.http,&state.data_dir).await.map_err(ApiError::bad_request)?}),
    ))
}

#[derive(Deserialize)]
pub(super) struct Upgrade {
    request: InstallRequest,
    plan_hash: String,
    model_ref: String,
}

pub(super) async fn upgrade(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<Upgrade>,
) -> ApiResult<Json<Package>> {
    if input.request.manifest.id != id {
        return Err(ApiError::bad_request("upgrade id differs from manifest"));
    }
    let package = state
        .runtime
        .while_extension_idle(
            &id,
            extensions::upgrade(
                state.data_dir.clone(),
                input.request,
                input.plan_hash,
                &input.model_ref,
            ),
        )
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    Ok(Json(package))
}

pub(super) async fn rollback(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Package>> {
    let package = state
        .runtime
        .while_extension_idle(&id, extensions::rollback(&state.data_dir, &id))
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    Ok(Json(package))
}

pub(super) async fn remove(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state
        .runtime
        .while_extension_idle(&id, extensions::remove(&state.data_dir, &id))
        .await
        .map_err(ApiError::bad_request)?;
    state.invalidate_models_cache().await;
    Ok(Json(json!({"removed":id})))
}

pub(super) async fn get_settings(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let package = extensions::installed(&state.data_dir, &id).map_err(ApiError::not_found)?;
    let values = extensions::settings::load(&state.data_dir, &id).map_err(ApiError::internal)?;
    Ok(Json(
        json!({"schema":package.request.manifest.settings,"values":values}),
    ))
}

pub(super) async fn set_settings(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(values): Json<extensions::settings::Values>,
) -> ApiResult<Json<Value>> {
    extensions::settings::save(&state.data_dir, &id, &values)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({"values":values})))
}

pub(super) async fn embed(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<extensions::embeddings::Request>,
) -> ApiResult<Json<Value>> {
    request.batch_size().map_err(ApiError::bad_request)?;
    let _turn = state.gpu_queue.enter(&auth.user_id).await;
    state
        .runtime
        .embeddings(&request)
        .await
        .map(Json)
        .map_err(ApiError::engine_failure)
}
