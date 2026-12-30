//! Exercise actual pairing, authorization, action approval, device drivers and
//! HTTP streaming without connecting to an installed SDK or physical device.
#![cfg(unix)]

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

const PORTRAIT: &str = "iVBORw0KGgoAAAANSUhEUgAAAGQAAADIAQAAAAA2R3lsAAAAGUlEQVR4nO3BAQ0AAADCoPdPbQ8HFAAA/BoK8AAB/4iNfAAAAABJRU5ErkJggg==";
const LANDSCAPE: &str = "iVBORw0KGgoAAAANSUhEUgAAAMgAAABkAQAAAADr/UKmAAAAGUlEQVR4nO3BgQAAAADDoPlTH+AKVQEAwBsKKAABcWeTzAAAAABJRU5ErkJggg==";

fn fixture(dir: &Path, name: &str, script: &str) -> Result<()> {
    let path = dir.join(name);
    fs::write(
        &path,
        format!("#!/bin/sh\nset -eu\ncd \"$BRAZIER_FIXTURE\"\n{script}"),
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

struct Host {
    base: String,
    client: Client,
}

impl Host {
    fn request(&self, key: &str, method: Method, path: &str) -> reqwest::RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}/api/v1{path}", self.base));
        if key.is_empty() {
            request
        } else {
            request.bearer_auth(key)
        }
    }

    async fn call(&self, key: &str, method: Method, path: &str, body: Value) -> Result<Value> {
        let request = self.request(key, method, path);
        let response = if body.is_null() {
            request
        } else {
            request.json(&body)
        }
        .send()
        .await?;
        let status = response.status();
        let body = response.text().await?;
        ensure!(status.is_success(), "{path} failed with {status}: {body}");
        Ok(serde_json::from_str(&body)?)
    }
}

async fn wait_for_frame(stream: &mut reqwest::Response, data: &str) -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.chunk().await? {
            bytes.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&bytes).contains(data) {
                return Ok(());
            }
        }
        anyhow::bail!("screen stream ended before the expected frame")
    })
    .await?
}

#[tokio::test]
async fn paired_agent_drives_only_its_selected_emulator_and_loses_access_on_revocation()
-> Result<()> {
    const GET: Method = Method::GET;
    const PATCH: Method = Method::PATCH;
    const POST: Method = Method::POST;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("portrait"), STANDARD.decode(PORTRAIT)?)?;
    fs::write(root.join("landscape"), STANDARD.decode(LANDSCAPE)?)?;
    fixture(
        root,
        "emulator",
        r#"
case "$*" in
    -list-avds) echo Pixel ;;
    "-avd Pixel -no-boot-anim -no-window -no-audio")
        touch booted
        while test -e booted; do sleep 0.1; done ;;
    *) exit 2 ;;
esac
"#,
    )?;
    fixture(
        root,
        "adb",
        r#"
case "$*" in
    "devices -l")
        echo 'List of devices attached'
        echo 'usb-123 device model:Phone'
        if test -e booted; then echo 'emulator-5570 device model:Pixel'; fi ;;
    "-s emulator-5570 emu avd name") echo Pixel; echo OK ;;
    "-s emulator-5570 shell getprop sys.boot_completed") echo 1 ;;
    "-s emulator-5570 exec-out screencap -p")
        if test -e rotate; then cat landscape; else cat portrait; fi ;;
    "-s emulator-5570 shell input tap "*) echo "$*" >> taps ;;
    "-s emulator-5570 emu kill") mv booted stopped ;;
    *) echo "$*" >> unexpected; exit 2 ;;
esac
"#,
    )?;
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_brazierd"))
        .args([
            "--desktop",
            "--shutdown-on-stdin-close",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--data-dir",
        ])
        .arg(root.join("host"))
        .env_remove("BRAZIER_API_KEY")
        .env("BRAZIER_FIXTURE", root)
        .env("BRAZIER_ADB_PATH", root.join("adb"))
        .env("BRAZIER_ANDROID_EMULATOR_PATH", root.join("emulator"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = BufReader::new(daemon.stdout.take().unwrap()).lines();
    let ready: Value = timeout(Duration::from_secs(30), async {
        while let Some(line) = stdout.next_line().await? {
            if let Some(json) = line.strip_prefix("BRAZIER_READY ") {
                return Ok(serde_json::from_str(json)?);
            }
        }
        anyhow::bail!("daemon exited before announcing readiness")
    })
    .await??;
    let host = Host {
        base: ready["address"].as_str().context("missing address")?.into(),
        client: Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()?,
    };
    let owner = ready["api_key"].as_str().context("missing test owner")?;
    let user = host
        .call(
            owner,
            POST,
            "/auth/users",
            json!({"name":"Tester", "agent_allowed":true}),
        )
        .await?;
    let account = format!("/auth/users/{}", user["id"].as_str().unwrap());
    let invite = host
        .call(
            owner,
            POST,
            "/auth/pairings",
            json!({
                "client_name":"Phone","user_id":user["id"],"scopes":["inference","agent"]
            }),
        )
        .await?;
    let claim = format!(
        "/auth/pairings/{}/claim",
        invite["pairing"]["id"].as_str().unwrap()
    );
    let issued = host
        .call("", POST, &claim, json!({"code":invite["code"]}))
        .await?;
    let phone = issued["api_key"].as_str().unwrap();
    let devices = "/computer/devices";
    assert_eq!(
        host.request(phone, GET, devices).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    host.call(owner, PATCH, &account, json!({"remote_computer_use":true}))
        .await?;
    let permissions = host.call(phone, GET, "/auth/session", Value::Null).await?;
    assert_eq!(permissions["access"]["can_manage"], false);
    assert_eq!(permissions["access"]["can_use_computer"], true);
    let caps = host
        .call(phone, GET, "/agent/capabilities", Value::Null)
        .await?;
    assert_eq!(caps["can_use_computer"], true);
    let list = host.call(phone, GET, devices, Value::Null).await?;
    assert_eq!(
        caps["computer_use_supported_targets"],
        list["supported_targets"]
    );
    let supported = list["supported_targets"].as_array().unwrap();
    assert!(supported.contains(&json!("android")));
    assert_eq!(
        supported.contains(&json!("ios_simulator")),
        cfg!(target_os = "macos")
    );
    assert_eq!(list["android"]["avds"], json!(["Pixel"]));
    let boot = host
        .call(
            phone,
            POST,
            "/computer/devices/boot",
            json!({"target":"android","id":"Pixel","headless":true}),
        )
        .await?;
    assert_eq!(boot["device"]["serial"], "emulator-5570");
    assert_eq!(boot["device"]["avd_name"], "Pixel");
    let list = host.call(phone, GET, devices, Value::Null).await?;
    let emulator = list["android"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["serial"] == "emulator-5570")
        .unwrap();
    assert_eq!(emulator["avd_name"], "Pixel");
    assert_eq!(list["android"]["avds"], json!(["Pixel"]));
    let project = root.join("Shared project");
    fs::create_dir(&project)?;
    let grant = json!({"user_id": user["id"], "path": project.canonicalize()?});
    host.call(owner, POST, "/agent/workspace", grant.clone())
        .await?;
    let task = host
        .call(
            phone,
            POST,
            "/agent/sessions",
            json!({
                "runtime_id":"light","model":"gguf:test","enabled_tools":["computer_use"],
                "permission_mode":"ask","computer_use_targets":["android"], "workspace_path":grant["path"]
            }),
        )
        .await?;
    let id = task["id"].as_str().unwrap();
    let mut call = json!({"session_id":id,"tool":"computer_use",
        "arguments":{"action":"screenshot","device_id":"emulator-5570"}});
    let held = host.call(phone, POST, "/agent/exec", call.clone()).await?;
    assert_eq!(held["status"], "approval_required", "{held}");
    let approval = &held["approval"];
    assert_eq!(approval["arguments"]["target"], "android");
    let summary = approval["summary"].as_str().unwrap();
    assert!(
        summary.contains("Android") && summary.contains("emulator-5570"),
        "{summary}"
    );
    let decision = format!("/agent/approvals/{}", approval["id"].as_str().unwrap());
    host.call(
        phone,
        POST,
        &decision,
        json!({"decision":"approve","scope":"once",
        "expected_execution_location":approval["execution_location"]}),
    )
    .await?;
    call["approval_id"] = approval["id"].clone();
    let shot = host.call(phone, POST, "/agent/exec", call).await?;
    assert_eq!(shot["status"], "completed", "{shot}");
    assert_eq!(shot["images"][0]["data"], PORTRAIT);
    let screens = format!("/agent/sessions/{id}/computer");
    let attached = host.call(phone, GET, &screens, Value::Null).await?;
    let session = &attached["sessions"][0];
    assert_eq!(session["device_id"], "emulator-5570");
    let sid = session["id"].as_str().unwrap();
    let path = format!("/computer/sessions/{sid}");
    let preview = format!("{path}/preview");
    let frame = host.call(phone, POST, &preview, json!({})).await?;
    assert_eq!(frame["screenshot_base64"], PORTRAIT);
    assert!(frame.get("frame_id").is_none());
    let full = host
        .call(phone, POST, &format!("{preview}?since="), json!({}))
        .await?;
    let frame_id = full["frame_id"].as_str().unwrap();
    assert_eq!(full["screenshot_base64"], PORTRAIT);
    assert_eq!(full["unchanged"], false);
    let conditional = format!("{preview}?since={frame_id}");
    let same = host.call(phone, POST, &conditional, json!({})).await?;
    assert!(same.get("screenshot_base64").is_none());
    assert_eq!(same["unchanged"], true);
    assert_eq!(same["frame_id"], frame_id);
    let mut stream = host
        .request(phone, GET, &format!("{path}/stream"))
        .send()
        .await?
        .error_for_status()?;
    wait_for_frame(&mut stream, PORTRAIT).await?;
    fs::write(root.join("rotate"), b"")?;
    wait_for_frame(&mut stream, LANDSCAPE).await?;
    let rotated = host.call(phone, POST, &conditional, json!({})).await?;
    assert_eq!(rotated["screenshot_base64"], LANDSCAPE);
    assert_ne!(rotated["frame_id"], frame_id);
    assert_eq!(rotated["unchanged"], false);
    let tap = json!({"session_id":sid,"user_initiated":true,"settle_delay_ms":0,
        "action":{"type":"left_click","x":500,"y":250}});
    let result = host
        .call(phone, POST, "/computer/exec", tap.clone())
        .await?;
    assert_eq!(result["status"], "ok", "{result}");
    assert_eq!(
        fs::read_to_string(root.join("taps"))?.trim(),
        "-s emulator-5570 shell input tap 100 25"
    );
    let history = host
        .call(phone, GET, &format!("{path}/steps"), Value::Null)
        .await?;
    assert!(!history.to_string().contains("screenshot_base64"));
    // Unsharing the folder cuts off this task's existing stream even
    // though the account can still operate independent screens.
    host.request(owner, Method::DELETE, "/agent/workspace")
        .json(&grant)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        host.request(phone, GET, &screens).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        host.request(phone, POST, &preview).send().await?.status(),
        StatusCode::NOT_FOUND
    );
    host.request(phone, GET, devices)
        .send()
        .await?
        .error_for_status()?;
    timeout(Duration::from_secs(6), async {
        while stream.chunk().await?.is_some() {}
        Ok::<_, reqwest::Error>(())
    })
    .await??;
    host.call(owner, POST, "/agent/workspace", grant).await?;
    let mut stream = host
        .request(phone, GET, &format!("{path}/stream"))
        .send()
        .await?
        .error_for_status()?;
    wait_for_frame(&mut stream, LANDSCAPE).await?;
    host.call(owner, PATCH, &account, json!({"remote_computer_use":false}))
        .await?;
    assert_eq!(
        host.request(phone, GET, &screens).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        host.request(phone, POST, &conditional)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        host.request(phone, POST, "/computer/exec")
            .json(&tap)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    timeout(Duration::from_secs(6), async {
        while stream.chunk().await?.is_some() {}
        Ok::<_, reqwest::Error>(())
    })
    .await??;
    host.call(owner, PATCH, &account, json!({"remote_computer_use":true}))
        .await?;
    host.call(
        phone,
        POST,
        "/computer/devices/shutdown",
        json!({"target":"android","id":"emulator-5570"}),
    )
    .await?;
    assert_eq!(
        host.call(phone, GET, &screens, Value::Null).await?["sessions"],
        json!([])
    );
    assert!(
        !host
            .request(phone, POST, &preview)
            .send()
            .await?
            .status()
            .is_success()
    );
    assert!(!root.join("unexpected").exists(), "unexpected ADB command");
    drop(daemon.stdin.take());
    ensure!(
        timeout(Duration::from_secs(15), daemon.wait())
            .await??
            .success(),
        "daemon shutdown failed"
    );
    Ok(())
}
