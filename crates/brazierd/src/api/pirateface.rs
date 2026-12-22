use super::*;
use brazier_runtime::pirateface::{self, Settings};

#[derive(Deserialize)]
pub(super) struct Key {
    key: String,
}

pub(super) async fn key_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "configured": client.key_configured().await })))
}

pub(super) async fn save_key(
    State(state): State<AppState>,
    Json(request): Json<Key>,
) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    client
        .save_key(request.key.trim())
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "configured": client.key_configured().await })))
}

#[derive(Deserialize)]
pub(super) struct Search {
    q: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn catalogue(
    State(state): State<AppState>,
    Query(query): Query<Search>,
) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    let status = client.index_status().await.map_err(ApiError::internal)?;
    let catalogue = client.catalogue.lock().await;
    let q = query.q.unwrap_or_default().to_ascii_lowercase();
    let matches = pirateface::ranking::rank(
        catalogue
            .models
            .iter()
            .filter(|entry| entry.repo.to_ascii_lowercase().contains(&q)),
        &crate::hardware::detect(),
        &state.data_dir,
    );
    let mut body = json!({ "build": catalogue.build, "updated_at": catalogue.updated_at,
        "count": catalogue.models.len(), "matches": matches.len(),
        "models": matches.iter().take(query.limit.unwrap_or(100).clamp(1, 500)).collect::<Vec<_>>() });
    if let (Some(body), Value::Object(status)) = (body.as_object_mut(), status) {
        body.extend(status);
    }
    Ok(Json(body))
}

pub(super) async fn update(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?
        .update_index()
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "updating": true })))
}

#[derive(Deserialize)]
pub(super) struct ModelQuery {
    repo: String,
    quant: Option<String>,
}

pub(super) async fn model(
    State(state): State<AppState>,
    Query(query): Query<ModelQuery>,
) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    let listing = client
        .lookup(&query.repo, query.quant.as_deref())
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(
        client
            .details(&listing, &crate::hardware::detect())
            .await
            .map_err(ApiError::bad_request)?,
    ))
}

#[derive(Deserialize)]
pub(super) struct Add {
    repo: String,
    quant: Option<String>,
    files: Vec<String>,
    engine: String,
    /// Explicit acknowledgement shown by both UIs before joining a swarm.
    acknowledge: bool,
    #[serde(default)]
    seed_local: bool,
}

pub(super) async fn add(
    State(state): State<AppState>,
    Json(request): Json<Add>,
) -> ApiResult<Json<Value>> {
    if !request.acknowledge {
        return Err(ApiError::bad_request(
            "Acknowledge the model license and peer sharing before downloading.",
        ));
    }
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    let listing = client
        .lookup(&request.repo, request.quant.as_deref())
        .await
        .map_err(ApiError::bad_request)?;
    let hash = client
        .add(listing, request.files, request.engine, request.seed_local)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "hash": hash })))
}

pub(super) async fn torrents(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    state.invalidate_models_cache().await;
    let mut body = client.snapshot().await.map_err(ApiError::internal)?;
    // Lets a page follow transfers without ranking the whole list each time.
    body["index"] = client.index_status().await.map_err(ApiError::internal)?;
    body["index"]["build"] = json!(client.catalogue.lock().await.build);
    Ok(Json(body))
}

#[derive(Deserialize)]
pub(super) struct Action {
    action: String,
    files: Option<Vec<String>>,
}

pub(super) async fn action(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(request): Json<Action>,
) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    client
        .action(&hash, &request.action, request.files)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "ok": true })))
}

pub(super) async fn settings(
    State(state): State<AppState>,
    Json(settings): Json<Settings>,
) -> ApiResult<Json<Value>> {
    let client = pirateface::client(&state.data_dir)
        .await
        .map_err(ApiError::internal)?;
    client
        .save_settings(settings)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "ok": true })))
}
