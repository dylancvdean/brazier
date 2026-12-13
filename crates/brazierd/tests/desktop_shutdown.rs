use std::{process::Stdio, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

#[tokio::test]
async fn closing_the_desktop_pipe_exits_the_daemon_gracefully() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_brazierd"))
        .args(["--desktop", "--shutdown-on-stdin-close", "--data-dir"])
        .arg(directory.path())
        .env_remove("BRAZIER_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(30), async {
        while let Some(line) = stdout.next_line().await? {
            if line.starts_with("BRAZIER_READY ") {
                return Ok(());
            }
        }
        anyhow::bail!("daemon exited before announcing readiness")
    })
    .await??;

    drop(child.stdin.take());
    let status = timeout(Duration::from_secs(10), child.wait()).await??;
    assert!(status.success(), "daemon exited with {status}");
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[tokio::test]
async fn force_killing_the_daemon_stops_llama_and_its_worker() -> anyhow::Result<()> {
    shutdown_stops_runtime_tree(true).await
}

#[cfg(unix)]
#[tokio::test]
async fn graceful_shutdown_interrupts_an_in_flight_video_render() -> anyhow::Result<()> {
    shutdown_stops_runtime_tree(false).await
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn shutdown_stops_runtime_tree(force_kill: bool) -> anyhow::Result<()> {
    use brazier_runtime::{llama, models_store, runtime_settings::RuntimeSettings, sdcpp};
    use tokio::{io::AsyncReadExt, net::TcpListener};

    let directory = tempfile::tempdir()?;
    let binary = directory.path().join(llama::binary_name());
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtime_worker.rs");
    let compiled = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(fixture)
        .arg("-o")
        .arg(&binary)
        .output()
        .await?;
    anyhow::ensure!(
        compiled.status.success(),
        "compile runtime fixture: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    brazier_runtime::runtime_settings::save(
        directory.path(),
        &RuntimeSettings {
            binary_override: Some(binary.display().to_string()),
            sdcpp_binary: Some(binary.display().to_string()),
            ..Default::default()
        },
    )
    .await?;
    if force_kill {
        let model =
            models_store::download_destination(directory.path(), "test/local", "fake.gguf")?;
        std::fs::create_dir_all(model.parent().unwrap())?;
        std::fs::write(model, b"not a real GGUF")?;
    } else {
        let model = sdcpp::video_root(directory.path()).join("test/local");
        std::fs::create_dir_all(&model)?;
        std::fs::write(model.join("model.gguf"), b"not a real GGUF")?;
        std::fs::write(
            model.join("manifest.json"),
            br#"{"modality":"video","args":{},"single_file":"model.gguf"}"#,
        )?;
    }

    let witness = TcpListener::bind("127.0.0.1:0").await?;
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_brazierd"))
        .args([
            "--desktop",
            "--shutdown-on-stdin-close",
            "--no-auth",
            "--data-dir",
        ])
        .arg(directory.path())
        .env_remove("BRAZIER_API_KEY")
        .env(
            "BRAZIER_TEST_RUNTIME_WITNESS",
            witness.local_addr()?.to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = BufReader::new(daemon.stdout.take().unwrap()).lines();
    let address = timeout(Duration::from_secs(30), async {
        while let Some(line) = stdout.next_line().await? {
            if let Some(ready) = line.strip_prefix("BRAZIER_READY ") {
                let ready: serde_json::Value = serde_json::from_str(ready)?;
                return Ok(ready["address"].as_str().unwrap().to_owned());
            }
        }
        anyhow::bail!("daemon exited before announcing readiness")
    })
    .await??;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()?;
    let video = if force_kill {
        let response = client
            .post(format!("{address}/api/v1/models/prepare"))
            .json(&serde_json::json!({"model_id": "gguf:test/local/fake.gguf"}))
            .send()
            .await?;
        let status = response.status();
        anyhow::ensure!(
            status.is_success(),
            "prepare fake llama-server: {status}: {}",
            response.text().await?
        );
        None
    } else {
        Some(tokio::spawn(
            client
                .post(format!("{address}/api/v1/generate/video"))
                .json(&serde_json::json!({"model_id":"sdcpp-video:test/local","prompt":"test"}))
                .send(),
        ))
    };

    let mut processes = Vec::new();
    for _ in 0..2 {
        let (mut socket, _) = timeout(Duration::from_secs(5), witness.accept()).await??;
        let role = timeout(Duration::from_secs(5), socket.read_u8()).await??;
        processes.push((role, socket));
    }
    processes.sort_by_key(|(role, _)| *role);
    assert_eq!([processes[0].0, processes[1].0], *b"SW");

    if force_kill {
        daemon.kill().await?;
    } else {
        drop(daemon.stdin.take());
        let response = timeout(Duration::from_secs(10), video.unwrap()).await???;
        assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            timeout(Duration::from_secs(10), daemon.wait())
                .await??
                .success()
        );
    }
    for (role, mut socket) in processes {
        let mut byte = [0];
        match timeout(Duration::from_secs(5), socket.read(&mut byte)).await {
            Ok(Ok(0)) => {}
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) => {}
            result => anyhow::bail!("runtime process {} is still live: {result:?}", role as char),
        }
    }
    Ok(())
}
