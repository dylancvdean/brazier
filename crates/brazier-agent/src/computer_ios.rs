//! Xcode iOS Simulator driver for Computer Use on macOS.
//!
//! Uses `xcrun simctl` for device discovery, booting, shutdown, background PNG
//! screenshots, app launching, and URL opening, paired with Facebook `idb` for
//! zero-cursor-takeover touch, swipe, typing, and hardware button injection.
//! Parsing and action-translation logic is compiled cross-platform so tests run
//! on Linux, macOS, and Windows.

use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use brazier_protocol::computer_types::{ComputerAction, ComputerActionResult, ComputerViewport};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::computer_browser::ActionCancel;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IosSimulatorDevice {
    pub udid: String,
    pub name: String,
    pub runtime: String,
    pub state: String,
    pub available: bool,
    pub booted: bool,
}

impl IosSimulatorDevice {
    pub fn display_name(&self) -> String {
        if self.runtime.is_empty() {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, self.runtime)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IosSetupStatus {
    pub available: bool,
    pub supported_os: bool,
    pub simctl_available: bool,
    pub idb_available: bool,
    pub input_backend: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idb_path: Option<String>,
    pub devices: Vec<IosSimulatorDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requirement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
}

fn runtime_display_name(runtime_key: &str) -> String {
    let suffix = runtime_key
        .strip_prefix("com.apple.CoreSimulator.SimRuntime.")
        .unwrap_or(runtime_key);
    let mut parts = suffix.split('-');
    let Some(os) = parts.next() else {
        return suffix.to_owned();
    };
    let version = parts.collect::<Vec<_>>().join(".");
    if version.is_empty() {
        os.to_owned()
    } else {
        format!("{os} {version}")
    }
}

/// Parse `xcrun simctl list devices -j` output into a sorted simulator list.
pub fn parse_simctl_devices_json(raw: &str) -> Result<Vec<IosSimulatorDevice>> {
    let root: Value = serde_json::from_str(raw).context("parse simctl devices JSON")?;
    let by_runtime = root["devices"]
        .as_object()
        .context("simctl returned no device inventory")?;
    let mut devices = Vec::new();
    for (runtime_key, list) in by_runtime {
        let runtime = runtime_display_name(runtime_key);
        // Xcode also lists watchOS, tvOS and visionOS. They do not
        // support the iOS touch and navigation controls offered here.
        if !runtime.starts_with("iOS ") && runtime != "iOS" {
            continue;
        }
        let Some(items) = list.as_array() else {
            continue;
        };
        for item in items {
            let available = item["isAvailable"].as_bool().unwrap_or(true);
            if !available {
                continue;
            }
            let Some(udid) = item["udid"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let name = item["name"].as_str().unwrap_or("iOS Simulator").to_owned();
            let state = item["state"].as_str().unwrap_or("Shutdown").to_owned();
            let booted = state.eq_ignore_ascii_case("Booted");
            devices.push(IosSimulatorDevice {
                udid: udid.to_owned(),
                name,
                runtime: runtime.clone(),
                state,
                available,
                booted,
            });
        }
    }
    devices.sort_by(|a, b| {
        b.booted
            .cmp(&a.booted)
            .then_with(|| b.runtime.cmp(&a.runtime))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(devices)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdbKeyTarget {
    Button(&'static str),
    HidKey(u32),
}

/// Translate normalized key names into `idb ui button` or USB HID keycodes.
pub fn map_ios_key(key: &str) -> Option<IdbKeyTarget> {
    match key.trim().to_ascii_lowercase().as_str() {
        "home" => Some(IdbKeyTarget::Button("HOME")),
        "lock" | "power" => Some(IdbKeyTarget::Button("LOCK")),
        "sidebutton" | "side_button" => Some(IdbKeyTarget::Button("SIDE_BUTTON")),
        "siri" => Some(IdbKeyTarget::Button("SIRI")),
        "applepay" | "apple_pay" => Some(IdbKeyTarget::Button("APPLE_PAY")),
        "enter" | "return" => Some(IdbKeyTarget::HidKey(40)),
        "escape" | "esc" => Some(IdbKeyTarget::HidKey(41)),
        "backspace" | "delete" => Some(IdbKeyTarget::HidKey(42)),
        "tab" => Some(IdbKeyTarget::HidKey(43)),
        "space" | " " => Some(IdbKeyTarget::HidKey(44)),
        "arrowright" | "right" => Some(IdbKeyTarget::HidKey(79)),
        "arrowleft" | "left" => Some(IdbKeyTarget::HidKey(80)),
        "arrowdown" | "down" => Some(IdbKeyTarget::HidKey(81)),
        "arrowup" | "up" => Some(IdbKeyTarget::HidKey(82)),
        _ => None,
    }
}

/// Convert screenshot pixel coordinates into logical iOS points using the
/// simulator's known logical dimensions (or a sensible Retina scale estimate).
pub fn pixels_to_points(
    x: f64,
    y: f64,
    viewport: &ComputerViewport,
    logical_points: Option<(f64, f64)>,
) -> (i64, i64) {
    let (width, height) = (viewport.width.max(1) as f64, viewport.height.max(1) as f64);
    let (pt_w, pt_h) = match logical_points {
        // idb may return the native portrait dimensions even in landscape.
        Some((w, h)) if w > 0.0 && h > 0.0 => {
            if (width > height) != (w > h) {
                (h, w)
            } else {
                (w, h)
            }
        }
        _ => {
            let dpr = viewport.device_pixel_ratio.unwrap_or(1.0) as f64;
            let short = width.min(height);
            let long = width.max(height);
            let scale = if dpr > 1.0 {
                dpr
            } else if short >= 1000.0 && long / short >= 1.7 {
                3.0
            } else if short >= 640.0 {
                2.0
            } else {
                1.0
            };
            (width / scale, height / scale)
        }
    };
    let point = |pixel: f64, size: f64, points: f64| {
        (pixel / size * points)
            .round()
            .clamp(0.0, (points - 1.0).max(0.0)) as i64
    };
    (point(x, width, pt_w), point(y, height, pt_h))
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn logical_points_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, (f64, f64)>>
{
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (f64, f64)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(any(target_os = "macos", all(test, unix)))]
pub fn find_idb() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("BRAZIER_IDB_PATH") {
        let candidate = PathBuf::from(explicit.trim());
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("idb");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for fixed in ["/opt/homebrew/bin/idb", "/usr/local/bin/idb"] {
        let candidate = PathBuf::from(fixed);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [
            ".local/bin/idb",
            "Library/Python/3.12/bin/idb",
            "Library/Python/3.11/bin/idb",
        ] {
            let candidate = home.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", all(test, unix))))]
pub fn find_idb() -> Option<PathBuf> {
    None
}

#[cfg(any(target_os = "macos", all(test, unix)))]
mod mac {
    use super::*;
    use std::{path::Path, process::Stdio, time::Duration};
    use tokio::{process::Command, time::sleep};

    async fn run_cmd(program: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .with_context(|| format!("timed out running {program}"))?
            .with_context(|| format!("failed to run {program}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            bail!("{program} failed: {detail}");
        }
        Ok(output.stdout)
    }

    pub async fn discover() -> IosSetupStatus {
        let idb = find_idb();
        let simctl = run_cmd(
            "xcrun",
            &["simctl", "list", "devices", "-j"],
            Duration::from_secs(8),
        )
        .await
        .and_then(|out| parse_simctl_devices_json(&String::from_utf8_lossy(&out)));
        match simctl {
            Ok(devices) => {
                let idb_available = idb.is_some();
                IosSetupStatus {
                    available: true,
                    supported_os: true,
                    simctl_available: true,
                    idb_available,
                    input_backend: if idb_available {
                        "idb"
                    } else {
                        "simctl_only"
                    },
                    idb_path: idb.map(|p| p.display().to_string()),
                    devices,
                    requirement: None,
                    input_hint: (!idb_available).then(|| {
                        "Screenshots, app launches, and URLs work via xcrun simctl. For background touch and typing without cursor takeover, install idb: brew tap facebook/fb && brew install idb-companion && pipx install fb-idb"
                            .to_owned()
                    }),
                }
            }
            Err(error) => IosSetupStatus {
                available: false,
                supported_os: true,
                simctl_available: false,
                idb_available: idb.is_some(),
                input_backend: "unavailable",
                idb_path: idb.map(|p| p.display().to_string()),
                devices: Vec::new(),
                requirement: Some(format!(
                    "Could not list iOS Simulators on the host. Install Xcode and select its developer directory. {error:#}"
                )),
                input_hint: None,
            },
        }
    }

    pub async fn boot_simulator(udid: &str) -> Result<IosSimulatorDevice> {
        let udid = udid.trim();
        ensure!(!udid.is_empty(), "Simulator UDID is required");
        let device = super::listed_device(discover().await, udid)?;
        if device.booted {
            return Ok(device);
        }
        run_cmd(
            "xcrun",
            &["simctl", "bootstatus", udid, "-b"],
            Duration::from_secs(90),
        )
        .await?;
        super::resolve_listed_device(discover().await, Some(udid))
    }

    pub async fn shutdown_simulator(udid: &str) -> Result<()> {
        let udid = udid.trim();
        ensure!(!udid.is_empty(), "Simulator UDID is required");
        // simctl also accepts selectors such as "all" and "booted".
        // Only the exact device reviewed by the user may be stopped.
        super::listed_device(discover().await, udid)?;
        run_cmd(
            "xcrun",
            &["simctl", "shutdown", udid],
            Duration::from_secs(15),
        )
        .await?;
        if let Ok(mut cache) = logical_points_cache().lock() {
            cache.remove(udid);
        }
        Ok(())
    }

    struct TempPngPath(PathBuf);

    impl Drop for TempPngPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    pub async fn capture_png(udid: &str) -> Result<(Vec<u8>, ComputerViewport)> {
        let temp = TempPngPath(
            std::env::temp_dir().join(format!("brazier-ios-{}.png", uuid::Uuid::new_v4())),
        );
        let path_str = temp.0.to_string_lossy().into_owned();
        run_cmd(
            "xcrun",
            &["simctl", "io", udid, "screenshot", "--type=png", &path_str],
            Duration::from_secs(10),
        )
        .await?;
        let png = tokio::fs::read(&temp.0)
            .await
            .context("read iOS simulator screenshot")?;
        let (width, height) = crate::computer_android::png_dimensions(&png)
            .context("iOS simulator returned invalid PNG screenshot")?;
        Ok((
            png,
            ComputerViewport {
                width,
                height,
                device_pixel_ratio: Some(1.0),
            },
        ))
    }

    async fn logical_points(idb: &Path, udid: &str) -> Option<(f64, f64)> {
        if let Ok(cache) = logical_points_cache().lock()
            && let Some(dims) = cache.get(udid).copied()
        {
            return Some(dims);
        }
        let program = idb.to_string_lossy().into_owned();
        let out = run_cmd(
            &program,
            &["describe", "--udid", udid, "--json"],
            Duration::from_secs(5),
        )
        .await
        .ok()?;
        let parsed: Value = serde_json::from_slice(&out).ok()?;
        let dims = &parsed["screen_dimensions"];
        let w = dims["width_points"].as_f64()?;
        let h = dims["height_points"].as_f64()?;
        if w > 0.0 && h > 0.0 {
            if let Ok(mut cache) = logical_points_cache().lock() {
                cache.insert(udid.to_owned(), (w, h));
            }
            return Some((w, h));
        }
        None
    }

    async fn cancellable_wait(ms: u64, cancel: Option<&ActionCancel>) -> Result<()> {
        if ms == 0 {
            return Ok(());
        }
        let step = Duration::from_millis(50);
        let mut remaining = Duration::from_millis(ms);
        while !remaining.is_zero() {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                bail!("Computer Use was stopped.");
            }
            let slice = remaining.min(step);
            sleep(slice).await;
            remaining = remaining.saturating_sub(slice);
        }
        Ok(())
    }

    pub async fn execute_ios_action(
        udid: &str,
        action: &ComputerAction,
        viewport: &ComputerViewport,
        settle_delay_ms: u64,
        cancel: Option<&ActionCancel>,
    ) -> Result<ComputerActionResult> {
        let mut should_settle = true;
        let require_idb = || {
            find_idb().context(
                "Touch and keyboard input on iOS Simulator require `idb`. Install with: brew tap facebook/fb && brew install idb-companion && pipx install fb-idb",
            )
        };
        match action {
            ComputerAction::Screenshot => {
                should_settle = false;
            }
            ComputerAction::MouseMove { .. } => {
                should_settle = false;
            }
            ComputerAction::VisitUrl { url } => {
                let trimmed = url.trim();
                ensure!(!trimmed.is_empty(), "URL is required.");
                run_cmd(
                    "xcrun",
                    &["simctl", "openurl", udid, trimmed],
                    Duration::from_secs(10),
                )
                .await?;
            }
            ComputerAction::LaunchApp { command } => {
                let bundle_id = command.trim();
                ensure!(
                    bundle_id.split('.').all(|part| !part.is_empty()
                        && !part.starts_with('-')
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')),
                    "Enter an iOS bundle identifier (e.g. com.apple.mobilesafari)."
                );
                run_cmd(
                    "xcrun",
                    &["simctl", "launch", udid, bundle_id],
                    Duration::from_secs(10),
                )
                .await?;
            }
            ComputerAction::LeftClick { x, y } => {
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (px_x, px_y) = pixels_to_points(*x, *y, viewport, pts);
                let prog = idb.to_string_lossy().into_owned();
                run_cmd(
                    &prog,
                    &[
                        "ui",
                        "tap",
                        "--udid",
                        udid,
                        &px_x.to_string(),
                        &px_y.to_string(),
                    ],
                    Duration::from_secs(8),
                )
                .await?;
            }
            ComputerAction::RightClick { x, y } => {
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (px_x, px_y) = pixels_to_points(*x, *y, viewport, pts);
                let prog = idb.to_string_lossy().into_owned();
                run_cmd(
                    &prog,
                    &[
                        "ui",
                        "tap",
                        "--udid",
                        udid,
                        "--duration",
                        "0.65",
                        &px_x.to_string(),
                        &px_y.to_string(),
                    ],
                    Duration::from_secs(8),
                )
                .await?;
            }
            ComputerAction::DoubleClick { x, y } => {
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (px_x, px_y) = pixels_to_points(*x, *y, viewport, pts);
                let prog = idb.to_string_lossy().into_owned();
                for i in 0..2 {
                    if i > 0 {
                        cancellable_wait(75, cancel).await?;
                    }
                    run_cmd(
                        &prog,
                        &[
                            "ui",
                            "tap",
                            "--udid",
                            udid,
                            &px_x.to_string(),
                            &px_y.to_string(),
                        ],
                        Duration::from_secs(8),
                    )
                    .await?;
                }
            }
            ComputerAction::TripleClick { x, y } => {
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (px_x, px_y) = pixels_to_points(*x, *y, viewport, pts);
                let prog = idb.to_string_lossy().into_owned();
                for i in 0..3 {
                    if i > 0 {
                        cancellable_wait(75, cancel).await?;
                    }
                    run_cmd(
                        &prog,
                        &[
                            "ui",
                            "tap",
                            "--udid",
                            udid,
                            &px_x.to_string(),
                            &px_y.to_string(),
                        ],
                        Duration::from_secs(8),
                    )
                    .await?;
                }
            }
            ComputerAction::LeftClickDrag {
                start_x,
                start_y,
                end_x,
                end_y,
            } => {
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (sx, sy) = pixels_to_points(*start_x, *start_y, viewport, pts);
                let (ex, ey) = pixels_to_points(*end_x, *end_y, viewport, pts);
                let prog = idb.to_string_lossy().into_owned();
                run_cmd(
                    &prog,
                    &[
                        "ui",
                        "swipe",
                        "--udid",
                        udid,
                        "--duration",
                        "0.35",
                        &sx.to_string(),
                        &sy.to_string(),
                        &ex.to_string(),
                        &ey.to_string(),
                    ],
                    Duration::from_secs(8),
                )
                .await?;
            }
            ComputerAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (sx_px, sy_px, ex_px, ey_px) = crate::computer_android::scroll_swipe_endpoints(
                    *x, *y, *delta_x, *delta_y, viewport,
                );
                let (sx, sy) = pixels_to_points(sx_px as f64, sy_px as f64, viewport, pts);
                let (ex, ey) = pixels_to_points(ex_px as f64, ey_px as f64, viewport, pts);
                let prog = idb.to_string_lossy().into_owned();
                run_cmd(
                    &prog,
                    &[
                        "ui",
                        "swipe",
                        "--udid",
                        udid,
                        "--duration",
                        "0.28",
                        &sx.to_string(),
                        &sy.to_string(),
                        &ex.to_string(),
                        &ey.to_string(),
                    ],
                    Duration::from_secs(8),
                )
                .await?;
            }
            ComputerAction::HistoryBack => {
                // iOS left-edge swipe right.
                let idb = require_idb()?;
                let pts = logical_points(&idb, udid).await;
                let (sx, sy) = pixels_to_points(4.0, viewport.height as f64 * 0.5, viewport, pts);
                let (ex, ey) = pixels_to_points(
                    viewport.width as f64 * 0.7,
                    viewport.height as f64 * 0.5,
                    viewport,
                    pts,
                );
                let prog = idb.to_string_lossy().into_owned();
                run_cmd(
                    &prog,
                    &[
                        "ui",
                        "swipe",
                        "--udid",
                        udid,
                        "--duration",
                        "0.25",
                        &sx.to_string(),
                        &sy.to_string(),
                        &ex.to_string(),
                        &ey.to_string(),
                    ],
                    Duration::from_secs(8),
                )
                .await?;
            }
            ComputerAction::Type { text } => {
                let idb = require_idb()?;
                let prog = idb.to_string_lossy().into_owned();
                run_cmd(
                    &prog,
                    &["ui", "text", "--udid", udid, "--", text],
                    Duration::from_secs(10),
                )
                .await?;
            }
            ComputerAction::Keypress { keys } => {
                let idb = require_idb()?;
                let prog = idb.to_string_lossy().into_owned();
                anyhow::ensure!(keys.len() == 1, "iOS Simulator accepts one key at a time.");
                let primary = &keys[0];
                match map_ios_key(primary) {
                    Some(IdbKeyTarget::Button(button)) => {
                        run_cmd(
                            &prog,
                            &["ui", "button", "--udid", udid, button],
                            Duration::from_secs(8),
                        )
                        .await?;
                    }
                    Some(IdbKeyTarget::HidKey(code)) => {
                        run_cmd(
                            &prog,
                            &["ui", "key", "--udid", udid, &code.to_string()],
                            Duration::from_secs(8),
                        )
                        .await?;
                    }
                    None => bail!("Unsupported iOS Simulator key `{}`", keys.join("+")),
                }
            }
            ComputerAction::Wait { milliseconds } => {
                cancellable_wait((*milliseconds).min(30_000), cancel).await?;
                should_settle = false;
            }
            other => bail!(
                "Action `{}` is not supported on iOS Simulator.",
                other.kind()
            ),
        }

        if should_settle {
            cancellable_wait(settle_delay_ms, cancel).await?;
        }
        crate::computer_android::mobile_action_result(
            "iOS Simulator",
            udid,
            action,
            capture_png(udid).await,
        )
    }
}

pub async fn discover() -> IosSetupStatus {
    #[cfg(target_os = "macos")]
    {
        mac::discover().await
    }
    #[cfg(not(target_os = "macos"))]
    {
        IosSetupStatus {
            available: false,
            supported_os: false,
            simctl_available: false,
            idb_available: false,
            input_backend: "unsupported",
            idb_path: None,
            devices: Vec::new(),
            requirement: Some(
                "Xcode iOS Simulators are available only on macOS hosts (or connect to a remote Mac host)."
                    .to_owned(),
            ),
            input_hint: None,
        }
    }
}

fn listed_device(status: IosSetupStatus, udid: &str) -> Result<IosSimulatorDevice> {
    let devices = available_devices(status)?;
    devices
        .into_iter()
        .find(|d| d.udid == udid)
        .with_context(|| {
            format!("iOS Simulator `{udid}` was not found. Use the UDID from list_devices.")
        })
}

fn available_devices(status: IosSetupStatus) -> Result<Vec<IosSimulatorDevice>> {
    if !status.available {
        bail!(
            "{}",
            status
                .requirement
                .unwrap_or_else(|| "iOS Simulators are unavailable on this host.".to_owned())
        );
    }
    Ok(status.devices)
}

pub async fn resolve_device(requested: Option<&str>) -> Result<IosSimulatorDevice> {
    resolve_listed_device(discover().await, requested)
}

fn resolve_listed_device(
    status: IosSetupStatus,
    requested: Option<&str>,
) -> Result<IosSimulatorDevice> {
    if let Some(udid) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let device = listed_device(status, udid)?;
        ensure!(
            device.booted,
            "iOS Simulator `{}` is currently `{}`. Boot it before running actions.",
            device.name,
            device.state
        );
        return Ok(device);
    }
    let mut booted = available_devices(status)?.into_iter().filter(|d| d.booted);
    let device = booted.next().context(
        "No booted iOS Simulator found. Boot one in Xcode or from the Brazier device sidebar.",
    )?;
    ensure!(
        booted.next().is_none(),
        "Multiple iOS Simulators are booted. Use list_devices and specify the UDID as device_id."
    );
    Ok(device)
}

pub async fn boot_simulator(udid: &str) -> Result<IosSimulatorDevice> {
    #[cfg(target_os = "macos")]
    {
        mac::boot_simulator(udid).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = udid;
        bail!("Xcode iOS Simulators are only available on macOS.")
    }
}

pub async fn shutdown_simulator(udid: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        mac::shutdown_simulator(udid).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = udid;
        bail!("Xcode iOS Simulators are only available on macOS.")
    }
}

pub async fn capture_png(udid: &str) -> Result<(Vec<u8>, ComputerViewport)> {
    #[cfg(target_os = "macos")]
    {
        mac::capture_png(udid).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = udid;
        bail!("Xcode iOS Simulators are only available on macOS.")
    }
}

pub async fn execute_ios_action(
    udid: &str,
    action: &ComputerAction,
    viewport: &ComputerViewport,
    settle_delay_ms: u64,
    cancel: Option<&ActionCancel>,
) -> Result<ComputerActionResult> {
    #[cfg(target_os = "macos")]
    {
        mac::execute_ios_action(udid, action, viewport, settle_delay_ms, cancel).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (udid, action, viewport, settle_delay_ms, cancel);
        bail!("Xcode iOS Simulators are only available on macOS.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the command adapter against fixture executables in a separate
    /// process. Neither PATH nor discovery in concurrent tests is affected.
    #[cfg(unix)]
    #[tokio::test]
    async fn simulator_command_adapter() -> Result<()> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use std::{fs, process::Command};
        if std::env::var_os("BRAZIER_IOS_TEST_CHILD").is_none() {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let script = |name: &str, contents: &str| {
                crate::write_test_driver(&root.join(name), &format!("set -eu\n{contents}"))
            };
            script(
                "xcrun",
                r#"
case "$*" in
    "simctl list devices -j")
        state=Shutdown
        if test -f booted; then state=Booted; fi
        printf '{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-18-2":[{"name":"Phone","udid":"SIM","state":"%s"},{"name":"Other","udid":"OTHER","state":"Booted"}]}}\n' "$state" ;;
    "simctl bootstatus SIM -b") echo started >booted ;;
    "simctl io SIM screenshot --type=png "*) /bin/cat portrait >"$6" ;;
    "simctl shutdown SIM") echo stopped >stopped ;;
    "simctl launch SIM com.example.App") echo launched >launched ;;
    *) echo "$*" >>unexpected; exit 1 ;;
esac
"#,
            )?;
            script(
                "idb",
                r#"
case "$*" in
    "describe --udid SIM --json") echo '{"screen_dimensions":{"width_points":50,"height_points":100}}' ;;
    "ui tap --udid SIM 25 50") echo tapped >tapped ;;
    "ui text --udid SIM -- --sample text") test "$6" = '--sample text'; echo typed >typed ;;
    *) echo "$*" >>unexpected; exit 1 ;;
esac
"#,
            )?;
            let portrait = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAGQAAADIAQAAAAA2R3lsAAAAGUlEQVR4nO3BAQ0AAADCoPdPbQ8HFAAA/BoK8AAB/4iNfAAAAABJRU5ErkJggg==")?;
            fs::write(root.join("portrait"), portrait)?;
            let output = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "computer_ios::tests::simulator_command_adapter",
                    "--nocapture",
                ])
                .current_dir(root)
                .env("PATH", root)
                .env("TMPDIR", root)
                .env("BRAZIER_IDB_PATH", root.join("idb"))
                .env("BRAZIER_IOS_TEST_CHILD", "1")
                .output()?;
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            for marker in ["booted", "launched", "tapped", "typed", "stopped"] {
                assert!(root.join(marker).exists(), "missing {marker}");
            }
            assert!(!root.join("unexpected").exists());
            return Ok(());
        }

        assert!(mac::discover().await.idb_available);
        assert!(mac::boot_simulator("booted").await.is_err());
        assert!(mac::shutdown_simulator("all").await.is_err());
        assert!(mac::boot_simulator("SIM").await?.booted);
        assert!(resolve_listed_device(mac::discover().await, None).is_err());
        let (_, viewport) = mac::capture_png("SIM").await?;
        assert_eq!((viewport.width, viewport.height), (100, 200));
        for action in [
            ComputerAction::LaunchApp {
                command: "com.example.App".into(),
            },
            ComputerAction::LeftClick { x: 50., y: 100. },
            ComputerAction::Type {
                text: "--sample text".into(),
            },
        ] {
            let result = mac::execute_ios_action("SIM", &action, &viewport, 0, None).await?;
            assert!(result.screenshot_base64.is_some());
        }
        mac::shutdown_simulator("SIM").await
    }

    #[test]
    fn parses_simctl_devices_json_sorting_booted_first() {
        let sample = r#"{
          "devices": {
            "com.apple.CoreSimulator.SimRuntime.watchOS-11-2": [
              {"udid":"WATCH","name":"Watch","state":"Booted"}
            ],
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
              {
                "udid": "AAA-111",
                "name": "iPhone 16 Pro",
                "state": "Shutdown",
                "isAvailable": true
              },
              {
                "udid": "BBB-222",
                "name": "iPhone 16",
                "state": "Booted",
                "isAvailable": true
              },
              {
                "udid": "CCC-333",
                "name": "Unavailable Phone",
                "state": "Shutdown",
                "isAvailable": false
              }
            ]
          }
        }"#;
        let devices = parse_simctl_devices_json(sample).unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].udid, "BBB-222");
        assert!(devices[0].booted);
        assert_eq!(devices[0].display_name(), "iPhone 16 (iOS 18.2)");
        assert_eq!(devices[1].udid, "AAA-111");
        assert!(!devices[1].booted);
    }

    #[test]
    fn rotated_screens_use_landscape_points_and_stay_inside_the_last_pixel() {
        let vp = ComputerViewport {
            width: 2556,
            height: 1179,
            device_pixel_ratio: Some(1.0),
        };
        for points in [Some((393., 852.)), Some((852., 393.)), None] {
            assert_eq!(pixels_to_points(1278., 589.5, &vp, points), (426, 197));
            assert_eq!(pixels_to_points(2556., 1179., &vp, points), (851, 392));
        }
        // iPads with a tall framebuffer are still 2x.
        let ipad = ComputerViewport {
            width: 2048,
            height: 2732,
            ..vp
        };
        assert_eq!(pixels_to_points(1024., 1366., &ipad, None), (512, 683));
    }

    #[test]
    fn maps_ios_keys_and_scales_retina_points() {
        assert_eq!(map_ios_key("Home"), Some(IdbKeyTarget::Button("HOME")));
        assert_eq!(map_ios_key("Lock"), Some(IdbKeyTarget::Button("LOCK")));
        assert_eq!(map_ios_key("Enter"), Some(IdbKeyTarget::HidKey(40)));
        assert_eq!(map_ios_key("Backspace"), Some(IdbKeyTarget::HidKey(42)));
        let vp = ComputerViewport {
            width: 1179,
            height: 2556,
            device_pixel_ratio: Some(1.0),
        };
        assert_eq!(
            pixels_to_points(589.5, 1278.0, &vp, Some((393.0, 852.0))),
            (197, 426)
        );
        assert_eq!(pixels_to_points(589.5, 1278.0, &vp, None), (197, 426));
    }
}
