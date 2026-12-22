use super::*;
use crate::settings::Section;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn vllm_build_preview_requires_a_worker_supported_target() {
    let mut plan = json!({"engine":"vllm","target":"cpu"});
    assert!(validate_build_preview_target(&plan, "macos-arm64").is_err());
    assert!(validate_build_preview_target(&plan, "linux-x64").is_ok());
    plan["target"] = json!("metal");
    assert!(validate_build_preview_target(&plan, "macos-arm64").is_ok());
    assert!(validate_build_preview_target(&plan, "linux-x64").is_err());
    plan["target"] = json!("auto");
    assert!(validate_build_preview_target(&plan, "linux-x64").is_err());
    plan["engine"] = json!("llama.cpp");
    assert!(validate_build_preview_target(&plan, "macos-arm64").is_ok());
}

#[test]
fn refreshing_model_files_preserves_whisper_engine() {
    let page = Page::Files("org/asr".into());
    let panel = json!({"engine":"whisper.cpp"});
    assert!(matches!(
        refresh_model_files(&page, &page, &panel),
        Some(Action::ModelManage(Edit::HubFiles(repo, "whisper.cpp"))) if repo == "org/asr"
    ));
    assert!(refresh_model_files(&Page::Discover, &page, &panel).is_none());
}

#[test]
fn build_plan_platform_uses_selected_hosts_os_and_architecture() {
    assert_eq!(
        build_platform(&json!({"os":"linux","architecture":"x86_64"})).unwrap(),
        "linux-x64"
    );
    assert_eq!(
        build_platform(&json!({"os":"macos","architecture":"aarch64"})).unwrap(),
        "macos-arm64"
    );
    assert!(build_platform(&json!({"os":"linux","architecture":"riscv64"})).is_err());
}

#[tokio::test]
async fn model_settings_and_download_round_trip_with_fake_daemon() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let original = json!({"extra_model_library_paths":["/models/old"],"threads":8});
    let settings = json!({
        "extra_model_library_paths":["/models/old"],
        "threads":16,
        "vllm_model":"org/active",
        "brave_api_key":"test-only-unrelated-value"
    });
    let patch = super::super::library::change_path(&original, "/models/My Models", true)?;
    let mut merged = settings.clone();
    merged["extra_model_library_paths"] = patch["extra_model_library_paths"].clone();
    let expected = [
        (
            "GET /api/v1/daemon/info",
            Value::Null,
            json!({"product":"brazier","management_api":{"major":1},"daemon":{}}),
        ),
        ("GET /api/v1/runtime/settings", Value::Null, settings),
        ("PUT /api/v1/runtime/settings", merged, json!({})),
        (
            "POST /api/v1/models/download/queue",
            json!({
                "repo_id":"org/repo","filename":"ggml-base.bin","revision":"main","engine":"whisper.cpp"
            }),
            json!({"job_id":"fixture"}),
        ),
        (
            "POST /api/v1/models/download/queue",
            json!({"repo_id":"org/vision","filename":"model.gguf","revision":"main","engine":"llama.cpp"}),
            json!({"job_id":"weights"}),
        ),
        (
            "POST /api/v1/models/download/queue",
            json!({"repo_id":"org/vision","filename":"mmproj.gguf","revision":"main","engine":"llama.cpp"}),
            json!({"job_id":"projector"}),
        ),
        (
            "POST /api/v1/models/download/queue/snapshot/mlx",
            json!({
                "repo_id":"org/vision","revision":"main","engine":"mlx-vlm"
            }),
            json!({"job_id":"fixture-mlx"}),
        ),
    ];
    let server = tokio::spawn(async move {
        let mut batch = None;
        for (route, body, response) in expected {
            let (mut stream, _) = listener.accept().await?;
            let mut request = Vec::new();
            let (end, len) = loop {
                anyhow::ensure!(
                    stream.read_buf(&mut request).await? > 0,
                    "Premature end of request"
                );
                if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    let header = std::str::from_utf8(&request[..end])?;
                    assert!(header.lines().next().unwrap_or_default().starts_with(route));
                    let len = header
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or_default();
                    break (end + 4, len);
                }
            };
            while request.len() < end + len {
                anyhow::ensure!(
                    stream.read_buf(&mut request).await? > 0,
                    "Premature end of body"
                );
            }
            if len > 0 {
                let mut actual = serde_json::from_slice::<Value>(&request[end..end + len])?;
                if body["engine"] == "llama.cpp" && body["repo_id"] == "org/vision" {
                    let group: uuid::Uuid = serde_json::from_value(
                        actual
                            .as_object_mut()
                            .unwrap()
                            .remove("download_group")
                            .unwrap(),
                    )?;
                    assert_eq!(*batch.get_or_insert(group), group);
                }
                assert_eq!(actual, body);
            } else {
                assert!(body.is_null());
            }
            let response = response.to_string();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await?;
        }
        anyhow::Ok(())
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let (api, _) = Daemon::verified(client, origin, "test-key".into(), None).await?;
    preferences::save(&api, Change::Settings(Section::Engine, original, patch)).await?;
    queue_hub(
        &api,
        "org/repo".into(),
        "whisper.cpp",
        vec!["ggml-base.bin".into()],
    )
    .await?;
    queue_hub(
        &api,
        "org/vision".into(),
        "llama.cpp",
        vec!["model.gguf".into(), "mmproj.gguf".into()],
    )
    .await?;
    queue_hub(&api, "org/vision".into(), "mlx-vlm", vec![]).await?;
    server.await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires built brazierd and loopback"]
async fn disposable_model_and_runtime_paths() -> Result<()> {
    // The host reports canonical paths, and macOS temp folders are symlinked.
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let bin = std::env::current_exe()?
        .ancestors()
        .map(|dir| dir.join(format!("brazierd{}", std::env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
        .context("Build brazierd first")?;
    let library = dir.path().join("External Models");
    std::fs::create_dir(&library)?;
    let model = library.join("fixture-Q4_K_M.gguf");
    std::fs::write(&model, b"GGUF")?;
    let runtime = dir
        .path()
        .join("engines/llama.cpp/bin")
        .join(format!("llama-server{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(runtime.parent().unwrap())?;
    std::fs::write(&runtime, b"fixture file; do not launch")?;
    let api = Daemon::connect(dir.path(), &bin).await?;
    assert!(api.owns_child());
    let paths = visit(&api, &Page::Models).await?["runtime_settings"].take();
    let path = library.to_str().context("non-Unicode path")?;
    let patch = super::super::library::change_path(&paths, path, true)?;
    preferences::save(&api, Change::Settings(Section::Engine, paths, patch)).await?;
    let id = "gguf-ext:0:fixture-Q4_K_M.gguf";
    assert!(
        api.list("/v1/models")
            .await?
            .iter()
            .any(|model| model["id"] == id)
    );
    let runtimes = visit(&api, &Page::Runtimes).await?;
    assert!(
        runtimes["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == runtime.to_string_lossy().as_ref())
    );
    let paths = visit(&api, &Page::Models).await?["runtime_settings"].take();
    let patch = super::super::library::change_path(&paths, path, false)?;
    preferences::save(&api, Change::Settings(Section::Engine, paths, patch)).await?;
    assert!(
        !api.list("/v1/models")
            .await?
            .iter()
            .any(|model| model["id"] == id)
    );
    assert!(model.is_file());
    Ok(())
}

#[tokio::test]
async fn sdcpp_catalog_assemble_save_and_delete_use_the_daemon_contract() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let proposal_bundle = json!({
        "id": "custom-1",
        "label": "My Model",
        "modality": "image",
        "key": "acme/my-model",
        "summary": "A custom model",
        "requires_license_acceptance": true,
        "license": "acme-license",
        "license_url": "https://example.com/license",
        "license_version": "1",
        "license_summary": "Terms",
        "defaults": {},
        "supports_init_image": false,
        "featured": false,
        "components": [{
            "repo_id": "acme/repo",
            "path": "model.gguf",
            "role": "Checkpoint",
            "gated": false
        }]
    });
    let expected = [
        (
            "GET /api/v1/daemon/info",
            Value::Null,
            json!({"product":"brazier","management_api":{"major":1},"daemon":{}}),
        ),
        (
            "GET /api/v1/models/sdcpp/catalog",
            Value::Null,
            json!({"data":[{"id":"cat-bundle"}]}),
        ),
        ("GET /api/v1/hardware", Value::Null, json!({"os":"macos"})),
        (
            "POST /api/v1/models/sdcpp/assemble",
            json!({
                "repo_id":"city96/FLUX.1-dev-gguf",
                "path":"flux1-dev-Q4_K_S.gguf",
                "modality":"image"
            }),
            json!({"bundle":{"id":"custom-1"},"architecture_label":"Flux"}),
        ),
        (
            "PUT /api/v1/models/sdcpp/bundles",
            proposal_bundle.clone(),
            proposal_bundle.clone(),
        ),
        (
            "GET /api/v1/models/sdcpp/catalog",
            Value::Null,
            json!({"data":[proposal_bundle.clone()]}),
        ),
        ("GET /api/v1/hardware", Value::Null, json!({"os":"macos"})),
        (
            "DELETE /api/v1/models/sdcpp/bundles/custom-1",
            Value::Null,
            json!({"deleted":"custom-1"}),
        ),
        (
            "GET /api/v1/models/sdcpp/catalog",
            Value::Null,
            json!({"data":[]}),
        ),
        ("GET /api/v1/hardware", Value::Null, json!({"os":"macos"})),
    ];
    let server = tokio::spawn(async move {
        for (route, body, response) in expected {
            let (mut stream, _) = listener.accept().await?;
            let mut request = Vec::new();
            let (end, len) = loop {
                anyhow::ensure!(
                    stream.read_buf(&mut request).await? > 0,
                    "Premature end of request"
                );
                if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    let header = std::str::from_utf8(&request[..end])?;
                    assert!(header.lines().next().unwrap_or_default().starts_with(route));
                    let len = header
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or_default();
                    break (end + 4, len);
                }
            };
            while request.len() < end + len {
                anyhow::ensure!(
                    stream.read_buf(&mut request).await? > 0,
                    "Premature end of body"
                );
            }
            if len > 0 {
                assert_eq!(
                    serde_json::from_slice::<Value>(&request[end..end + len])?,
                    body
                );
            } else {
                assert!(body.is_null());
            }
            let response = response.to_string();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await?;
        }
        anyhow::Ok(())
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let (api, _) = Daemon::verified(client, origin, "test-key".into(), None).await?;
    let (events, _rx) = futures::channel::mpsc::unbounded::<Event>();

    let (payload, _) = run_sdcpp(&api, SdcppOperation::Catalog, &events).await;
    assert_eq!(payload["outcome"], "catalog");
    assert_eq!(payload["bundles"][0]["id"], "cat-bundle");
    assert_eq!(payload["hardware"]["os"], "macos");

    let (payload, _) = run_sdcpp(
        &api,
        SdcppOperation::Assemble {
            repo_id: " city96/FLUX.1-dev-gguf ".into(),
            path: " flux1-dev-Q4_K_S.gguf ".into(),
            modality: Some("image".into()),
        },
        &events,
    )
    .await;
    assert_eq!(payload["outcome"], "proposal");
    assert_eq!(payload["response"]["bundle"]["id"], "custom-1");

    let (payload, notice) = run_sdcpp(
        &api,
        SdcppOperation::Save {
            bundle: proposal_bundle.clone(),
            install: true,
            hf_token_source: "stored".into(),
        },
        &events,
    )
    .await;
    assert_eq!(payload["outcome"], "saved");
    assert_eq!(payload["consent_bundle"]["id"], "custom-1");
    assert!(payload.get("installed").is_none());
    assert!(notice.contains("license acceptance required"));

    let (payload, notice) = run_sdcpp(
        &api,
        SdcppOperation::Delete {
            id: "custom-1".into(),
        },
        &events,
    )
    .await;
    assert_eq!(payload["outcome"], "deleted");
    assert_eq!(payload["bundles"], json!([]));
    assert_eq!(notice, "Bundle forgotten");

    server.await??;
    Ok(())
}
