//! Cross-platform Android Emulator & ADB device driver for Computer Use.
//!
//! Uses `adb` (`exec-out screencap -p`, `shell input`, `shell am`, `shell monkey`)
//! and Android SDK `emulator` so screenshots and input run directly against the
//! Android device without ever touching the host mouse, keyboard, or display.
//! Works identically on Linux, macOS, and Windows.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use brazier_protocol::computer_types::{
    ComputerAction, ComputerActionResult, ComputerActionStatus, ComputerViewport,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::{
    process::{Child, Command},
    time::sleep,
};

use crate::computer_browser::ActionCancel;

/// Retain the actual process while the daemon owns it. ADB can reassign a
/// serial after an emulator exits, including to one started outside Brazier.
fn booted_emulators() -> &'static Mutex<HashMap<String, Child>> {
    static BOOTED: OnceLock<Mutex<HashMap<String, Child>>> = OnceLock::new();
    BOOTED.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AndroidDevice {
    pub serial: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// An AVD can share its generic SDK model name with many other emulators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avd_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub is_emulator: bool,
    pub online: bool,
}

impl AndroidDevice {
    pub fn display_name(&self) -> String {
        if let Some(avd) = self.avd_name.as_deref() {
            format!("{avd} ({})", self.serial)
        } else if let Some(model) = self.model.as_deref().filter(|m| !m.is_empty()) {
            format!("{} ({})", model.replace('_', " "), self.serial)
        } else {
            self.serial.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidSetupStatus {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adb_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_path: Option<String>,
    pub devices: Vec<AndroidDevice>,
    pub avds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requirement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_hint: Option<String>,
    pub env: &'static str,
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_owned()
    }
}

fn sdk_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(path) = std::env::var(var) {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                roots.push(PathBuf::from(trimmed));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join("Android").join("Sdk"));
        roots.push(home.join("Library").join("Android").join("sdk"));
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        roots.push(local_app_data.join("Android").join("Sdk"));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        roots.push(
            profile
                .join("AppData")
                .join("Local")
                .join("Android")
                .join("Sdk"),
        );
    }
    #[cfg(unix)]
    {
        roots.push(PathBuf::from("/opt/android-sdk"));
        roots.push(PathBuf::from("/usr/local/share/android-sdk"));
    }
    roots
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn find_adb() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("BRAZIER_ADB_PATH") {
        let candidate = PathBuf::from(explicit.trim());
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let bin = exe_name("adb");
    if let Some(found) = find_on_path(&bin) {
        return Some(found);
    }
    for root in sdk_roots() {
        let candidate = root.join("platform-tools").join(&bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn find_emulator() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("BRAZIER_ANDROID_EMULATOR_PATH") {
        let candidate = PathBuf::from(explicit.trim());
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let bin = exe_name("emulator");
    if let Some(found) = find_on_path(&bin) {
        return Some(found);
    }
    for root in sdk_roots() {
        let candidate = root.join("emulator").join(&bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn parse_adb_devices(stdout: &str) -> Vec<AndroidDevice> {
    let mut devices = Vec::new();
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("List of devices")
            || line.starts_with('*')
            || line.starts_with("adb:")
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        let mut model = None;
        let mut product = None;
        let mut device = None;
        for token in parts {
            if let Some(val) = token.strip_prefix("model:") {
                model = Some(val.to_owned());
            } else if let Some(val) = token.strip_prefix("product:") {
                product = Some(val.to_owned());
            } else if let Some(val) = token.strip_prefix("device:") {
                device = Some(val.to_owned());
            }
        }
        devices.push(AndroidDevice {
            is_emulator: serial.starts_with("emulator-"),
            online: state == "device",
            serial: serial.to_owned(),
            state: state.to_owned(),
            model,
            avd_name: None,
            product,
            device,
        });
    }
    // Online devices first, then emulators before offline entries.
    devices.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.serial.cmp(&b.serial))
    });
    devices
}

pub fn parse_avd_list(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("INFO")
                && !line.starts_with("WARNING")
                && !line.starts_with("ERROR")
                && !line.contains(' ')
        })
        .map(str::to_owned)
        .collect()
}

/// Extract pixel dimensions directly from a PNG IHDR chunk without full decode.
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if bytes.len() < 24 || bytes[..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

async fn run_command(program: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .with_context(|| match args.get(2) {
            Some(&"shell") => {
                "Android did not confirm the input in time. Check the screen before trying again."
                    .to_owned()
            }
            Some(&"exec-out") => "Android timed out capturing the screen.".to_owned(),
            _ => format!("timed out running {}", program.display()),
        })?
        .with_context(|| format!("failed to run {}", program.display()))?;
    if matches!(args.get(2..4), Some(["shell", "am" | "monkey"]))
        && let Some(error) = launch_error(&output.stderr).or_else(|| launch_error(&output.stdout))
    {
        bail!("Android could not open this app or URL. {error}");
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!(
            "{} failed (exit {:?}): {}",
            program.display(),
            output.status.code(),
            detail
        );
    }
    Ok(output.stdout)
}

pub async fn discover() -> AndroidSetupStatus {
    let adb = find_adb();
    let emulator = find_emulator();
    let Some(adb_path) = adb else {
        return AndroidSetupStatus {
            available: false,
            adb_path: None,
            emulator_path: emulator.map(|p| p.display().to_string()),
            devices: Vec::new(),
            avds: Vec::new(),
            requirement: Some(
                "Android devices require Android Platform Tools (`adb`). Install Android Studio or platform-tools and ensure `adb` is on PATH or set BRAZIER_ADB_PATH."
                    .to_owned(),
            ),
            emulator_hint: None,
            env: "BRAZIER_ADB_PATH",
        };
    };

    let (devices, avds) = tokio::join!(named_devices(&adb_path), async {
        let path = emulator.as_deref().context(
            "To boot a virtual device, install Android Emulator on the host or set BRAZIER_ANDROID_EMULATOR_PATH.",
        )?;
        list_avds(path).await
    });
    AndroidSetupStatus {
        available: devices.is_ok(),
        adb_path: Some(adb_path.display().to_string()),
        emulator_path: emulator.map(|p| p.display().to_string()),
        requirement: devices
            .as_ref()
            .err()
            .map(|e| format!("Could not list Android devices on the host. {e:#}")),
        emulator_hint: avds.as_ref().err().map(|e| format!("{e:#}")),
        devices: devices.unwrap_or_default(),
        avds: avds.unwrap_or_default(),
        env: "BRAZIER_ADB_PATH",
    }
}

async fn list_avds(emulator: &Path) -> Result<Vec<String>> {
    let out = run_command(emulator, &["-list-avds"], Duration::from_secs(8)).await?;
    Ok(parse_avd_list(&String::from_utf8_lossy(&out)))
}

async fn connected_devices(adb: &Path) -> Result<Vec<AndroidDevice>> {
    let out = run_command(adb, &["devices", "-l"], Duration::from_secs(5)).await?;
    Ok(parse_adb_devices(&String::from_utf8_lossy(&out)))
}

async fn named_devices(adb: &Path) -> Result<Vec<AndroidDevice>> {
    let mut devices = connected_devices(adb).await?;
    let online = devices.iter_mut().filter(|d| d.is_emulator && d.online);
    futures::stream::iter(online)
        .for_each_concurrent(4, |device| async move {
            device.avd_name = running_avd(adb, &device.serial).await;
        })
        .await;
    Ok(devices)
}

pub async fn resolve_device(requested: Option<&str>) -> Result<AndroidDevice> {
    let adb = find_adb().context("Android Platform Tools (adb) not found on the host. Install platform-tools or set BRAZIER_ADB_PATH.")?;
    let mut device = select_device(connected_devices(&adb).await?, requested)?;
    if device.is_emulator {
        device.avd_name = running_avd(&adb, &device.serial).await;
    }
    Ok(device)
}

fn select_device(devices: Vec<AndroidDevice>, requested: Option<&str>) -> Result<AndroidDevice> {
    if let Some(serial) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let device = devices
            .into_iter()
            .find(|d| d.serial == serial)
            .with_context(|| format!("Android device `{serial}` is not connected."))?;
        ensure!(
            device.online,
            "Android device `{}` is currently `{}` (not ready).",
            device.serial,
            device.state
        );
        return Ok(device);
    }
    let mut online = devices.into_iter().filter(|d| d.online);
    let device = online.next().context(
        "No online Android device or emulator found. Connect a device with USB debugging enabled or boot an Android Virtual Device.",
    )?;
    ensure!(
        online.next().is_none(),
        "Multiple Android devices are online. Use list_devices and specify the ADB serial as device_id."
    );
    Ok(device)
}

async fn running_avd(adb: &Path, serial: &str) -> Option<String> {
    // The emulator console prints the AVD name, then OK. Do not claim a
    // different emulator just because it came online during this boot.
    let bytes = run_command(
        adb,
        &["-s", serial, "emu", "avd", "name"],
        Duration::from_secs(4),
    )
    .await
    .ok()?;
    String::from_utf8_lossy(&bytes)
        .lines()
        .next()
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "OK" && !name.starts_with("KO:"))
        .map(str::to_owned)
}

pub async fn boot_avd(avd_name: &str, headless: bool) -> Result<AndroidDevice> {
    let avd = avd_name.trim();
    ensure!(!avd.is_empty(), "AVD name is required");
    let adb_path = find_adb().context("Android `adb` not found on this computer.")?;
    let emu_path = find_emulator().context(
        "Android SDK `emulator` binary not found. Install the Android Emulator package.",
    )?;

    boot_with_tools(avd, headless, &adb_path, &emu_path).await
}

async fn boot_with_tools(
    avd: &str,
    headless: bool,
    adb_path: &Path,
    emu_path: &Path,
) -> Result<AndroidDevice> {
    let avds = list_avds(emu_path).await?;
    ensure!(
        avds.iter().any(|name| name == avd),
        "Unknown Android Virtual Device `{avd}`."
    );

    let before = named_devices(adb_path).await?;
    for device in &before {
        if device.avd_name.as_deref() == Some(avd) {
            bail!(
                "Android emulator `{avd}` is already running. Connect using device_id `{}`.",
                device.serial
            );
        }
    }
    let before_serials: HashSet<_> = before.into_iter().map(|d| d.serial).collect();

    let mut cmd = Command::new(emu_path);
    cmd.kill_on_drop(true)
        .arg("-avd")
        .arg(avd)
        .arg("-no-boot-anim");
    if headless {
        cmd.arg("-no-window").arg("-no-audio");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to launch Android emulator for AVD `{avd}`"))?;

    // Include time spent in adb in the deadline. Cancelling a boot or
    // timing out drops only the child we launched, never an existing device.
    let device = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if let Some(exit) = child.try_wait()? {
                bail!("Android emulator `{avd}` exited early with status {exit}. Check the host's system image and hardware acceleration.");
            }
            sleep(Duration::from_secs(1)).await;
            let Ok(devices) = connected_devices(adb_path).await else { continue };
            for mut device in devices.into_iter().filter(|d| d.is_emulator && d.online && !before_serials.contains(&d.serial)) {
                if running_avd(adb_path, &device.serial).await.as_deref() != Some(avd) {
                    continue;
                }
                let boot = run_command(
                    adb_path,
                    &["-s", &device.serial, "shell", "getprop", "sys.boot_completed"],
                    Duration::from_secs(4),
                ).await;
                if boot.is_ok_and(|bytes| String::from_utf8_lossy(&bytes).trim() == "1") {
                    device.avd_name = Some(avd.to_owned());
                    return Ok(device);
                }
            }
        }
    }).await.with_context(|| format!("Timed out waiting for Android emulator `{avd}` to finish booting."))??;
    let mut children = booted_emulators().lock().unwrap_or_else(|e| e.into_inner());
    children.retain(|_, child| matches!(child.try_wait(), Ok(None)));
    children.insert(device.serial.clone(), child);
    Ok(device)
}

pub async fn shutdown_emulator(serial: &str) -> Result<()> {
    let serial = serial.trim();
    ensure!(
        serial
            .strip_prefix("emulator-")
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())),
        "Only Android emulators (`emulator-*`) can be shut down remotely."
    );
    let adb_path = find_adb().context("Android `adb` not found on this computer.")?;
    let _ = run_command(
        &adb_path,
        &["-s", serial, "emu", "kill"],
        Duration::from_secs(10),
    )
    .await?;
    let child = booted_emulators()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(serial);
    if let Some(mut child) = child {
        // Give the emulator a chance to flush its snapshot before cleanup.
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    }
    Ok(())
}

pub async fn shutdown_owned_emulators() {
    let children =
        std::mem::take(&mut *booted_emulators().lock().unwrap_or_else(|e| e.into_inner()));
    futures::future::join_all(children.into_iter().map(|(serial, mut child)| async move {
        if matches!(child.try_wait(), Ok(None)) {
            let _ = shutdown_emulator(&serial).await;
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }))
    .await;
}

pub async fn capture_png(serial: &str) -> Result<(Vec<u8>, ComputerViewport)> {
    let adb_path = find_adb().context("Android `adb` not found on this computer.")?;
    let png = run_command(
        &adb_path,
        &["-s", serial, "exec-out", "screencap", "-p"],
        Duration::from_secs(10),
    )
    .await?;
    let (width, height) = png_dimensions(&png).context(
        "Android device returned invalid PNG screenshot data (is the screen locked or secure?)",
    )?;
    Ok((
        png,
        ComputerViewport {
            width,
            height,
            device_pixel_ratio: Some(1.0),
        },
    ))
}

/// Map a normalized key name to an Android `KEYCODE_*` constant.
pub fn android_keycode(key: &str) -> Option<&'static str> {
    match key.trim().to_ascii_lowercase().as_str() {
        "home" => Some("KEYCODE_HOME"),
        "back" | "browserback" => Some("KEYCODE_BACK"),
        "recents" | "appswitch" | "app_switch" | "overview" => Some("KEYCODE_APP_SWITCH"),
        "enter" | "return" => Some("KEYCODE_ENTER"),
        "backspace" | "del" => Some("KEYCODE_DEL"),
        "delete" | "forwarddelete" => Some("KEYCODE_FORWARD_DEL"),
        "tab" => Some("KEYCODE_TAB"),
        "space" | " " => Some("KEYCODE_SPACE"),
        "escape" | "esc" => Some("KEYCODE_ESCAPE"),
        "arrowup" | "up" => Some("KEYCODE_DPAD_UP"),
        "arrowdown" | "down" => Some("KEYCODE_DPAD_DOWN"),
        "arrowleft" | "left" => Some("KEYCODE_DPAD_LEFT"),
        "arrowright" | "right" => Some("KEYCODE_DPAD_RIGHT"),
        "volumeup" | "volume_up" => Some("KEYCODE_VOLUME_UP"),
        "volumedown" | "volume_down" => Some("KEYCODE_VOLUME_DOWN"),
        "power" | "lock" => Some("KEYCODE_POWER"),
        "menu" => Some("KEYCODE_MENU"),
        "search" => Some("KEYCODE_SEARCH"),
        "pageup" | "page_up" => Some("KEYCODE_PAGE_UP"),
        "pagedown" | "page_down" => Some("KEYCODE_PAGE_DOWN"),
        "movehome" => Some("KEYCODE_MOVE_HOME"),
        "end" => Some("KEYCODE_MOVE_END"),
        "a" => Some("KEYCODE_A"),
        "b" => Some("KEYCODE_B"),
        "c" => Some("KEYCODE_C"),
        "d" => Some("KEYCODE_D"),
        "e" => Some("KEYCODE_E"),
        "f" => Some("KEYCODE_F"),
        "g" => Some("KEYCODE_G"),
        "h" => Some("KEYCODE_H"),
        "i" => Some("KEYCODE_I"),
        "j" => Some("KEYCODE_J"),
        "k" => Some("KEYCODE_K"),
        "l" => Some("KEYCODE_L"),
        "m" => Some("KEYCODE_M"),
        "n" => Some("KEYCODE_N"),
        "o" => Some("KEYCODE_O"),
        "p" => Some("KEYCODE_P"),
        "q" => Some("KEYCODE_Q"),
        "r" => Some("KEYCODE_R"),
        "s" => Some("KEYCODE_S"),
        "t" => Some("KEYCODE_T"),
        "u" => Some("KEYCODE_U"),
        "v" => Some("KEYCODE_V"),
        "w" => Some("KEYCODE_W"),
        "x" => Some("KEYCODE_X"),
        "y" => Some("KEYCODE_Y"),
        "z" => Some("KEYCODE_Z"),
        "0" => Some("KEYCODE_0"),
        "1" => Some("KEYCODE_1"),
        "2" => Some("KEYCODE_2"),
        "3" => Some("KEYCODE_3"),
        "4" => Some("KEYCODE_4"),
        "5" => Some("KEYCODE_5"),
        "6" => Some("KEYCODE_6"),
        "7" => Some("KEYCODE_7"),
        "8" => Some("KEYCODE_8"),
        "9" => Some("KEYCODE_9"),
        other if other.starts_with("keycode_") => None,
        _ => None,
    }
}

/// Escape arbitrary text for `adb shell input text <escaped>`.
/// `adb shell` runs the remote command through `/system/bin/sh`, so shell
/// metacharacters must be escaped and spaces encoded as `%s`.
pub fn escape_adb_input_text(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len() * 2);
    for ch in segment.chars() {
        match ch {
            ' ' => out.push_str("%s"),
            '\\' | '"' | '\'' | '`' | '$' | '&' | '|' | ';' | '(' | ')' | '<' | '>' | '*' | '?'
            | '[' | ']' | '#' | '~' | '!' | '{' | '}' => {
                out.push('\\');
                out.push(ch);
            }
            '\t' | '\r' | '\n' => {}
            other => out.push(other),
        }
    }
    out
}

/// Keep Android's "%s" substitution for spaces from changing a literal "%s".
/// Each command gets a bounded segment, split on real keyboard events and
/// immediately before a literal 's' or space that follows '%'.
fn next_input(text: &str) -> (&'static str, String, &str) {
    if let Some(rest) = text
        .strip_prefix("\r\n")
        .or_else(|| text.strip_prefix(['\n', '\r']))
    {
        return ("keyevent", "KEYCODE_ENTER".into(), rest);
    }
    if let Some(rest) = text.strip_prefix('\t') {
        return ("keyevent", "KEYCODE_TAB".into(), rest);
    }
    let mut end = 0;
    for (start, ch) in text.char_indices().take(40) {
        if matches!(ch, '\r' | '\n' | '\t')
            || (matches!(ch, 's' | ' ') && text[..start].ends_with('%'))
        {
            break;
        }
        end = start + ch.len_utf8();
    }
    ("text", escape_adb_input_text(&text[..end]), &text[end..])
}

/// Android's activity manager can report a missing activity on stderr
/// while returning a successful exit code to adb.
fn launch_error(output: &[u8]) -> Option<String> {
    String::from_utf8_lossy(output)
        .lines()
        .map(str::trim)
        .find(|line| {
            line.starts_with("Error:")
                || line.starts_with("Error type ")
                || line.starts_with("Exception occurred while executing")
                || line.starts_with("** No activities found")
                || line.starts_with("** Error:")
        })
        .map(str::to_owned)
}

/// Compute swipe start/end pixel endpoints for a scroll delta anchored at (x, y).
pub fn scroll_swipe_endpoints(
    x: f64,
    y: f64,
    delta_x: f64,
    delta_y: f64,
    viewport: &ComputerViewport,
) -> (i64, i64, i64, i64) {
    let max_x = viewport.width.saturating_sub(1).max(1) as f64;
    let max_y = viewport.height.saturating_sub(1).max(1) as f64;
    let cx = x.clamp(20.0, (max_x - 20.0).max(20.0));
    let cy = y.clamp(20.0, (max_y - 20.0).max(20.0));
    // Positive delta_y ("scroll down") drags finger upward (decreasing Y).
    let dy = delta_y.clamp(-max_y * 0.7, max_y * 0.7);
    let dx = delta_x.clamp(-max_x * 0.7, max_x * 0.7);
    let start_x = (cx + dx * 0.5).clamp(1.0, max_x);
    let end_x = (cx - dx * 0.5).clamp(1.0, max_x);
    let start_y = (cy + dy * 0.5).clamp(1.0, max_y);
    let end_y = (cy - dy * 0.5).clamp(1.0, max_y);
    (
        start_x.round() as i64,
        start_y.round() as i64,
        end_x.round() as i64,
        end_y.round() as i64,
    )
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

// On a cold AVD, input can wait several seconds for the launcher and
// input service even after sys.boot_completed. Never retry these commands.
const INPUT_TIMEOUT: Duration = Duration::from_secs(15);

pub async fn execute_android_action(
    serial: &str,
    action: &ComputerAction,
    viewport: &ComputerViewport,
    settle_delay_ms: u64,
    cancel: Option<&ActionCancel>,
) -> Result<ComputerActionResult> {
    let adb = find_adb().context("Android `adb` not found on this computer.")?;
    let mut should_settle = true;
    match action {
        ComputerAction::Screenshot => {
            should_settle = false;
        }
        ComputerAction::LeftClick { x, y } => {
            let xs = x.round().max(0.0) as i64;
            let ys = y.round().max(0.0) as i64;
            run_command(
                &adb,
                &[
                    "-s",
                    serial,
                    "shell",
                    "input",
                    "tap",
                    &xs.to_string(),
                    &ys.to_string(),
                ],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::RightClick { x, y } => {
            // Right-click maps to touch long-press (650 ms) on Android.
            let xs = (x.round().max(0.0) as i64).to_string();
            let ys = (y.round().max(0.0) as i64).to_string();
            run_command(
                &adb,
                &[
                    "-s", serial, "shell", "input", "swipe", &xs, &ys, &xs, &ys, "650",
                ],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::DoubleClick { x, y } => {
            let xs = (x.round().max(0.0) as i64).to_string();
            let ys = (y.round().max(0.0) as i64).to_string();
            for i in 0..2 {
                if i > 0 {
                    cancellable_wait(75, cancel).await?;
                }
                run_command(
                    &adb,
                    &["-s", serial, "shell", "input", "tap", &xs, &ys],
                    INPUT_TIMEOUT,
                )
                .await?;
            }
        }
        ComputerAction::TripleClick { x, y } => {
            let xs = (x.round().max(0.0) as i64).to_string();
            let ys = (y.round().max(0.0) as i64).to_string();
            for i in 0..3 {
                if i > 0 {
                    cancellable_wait(75, cancel).await?;
                }
                run_command(
                    &adb,
                    &["-s", serial, "shell", "input", "tap", &xs, &ys],
                    INPUT_TIMEOUT,
                )
                .await?;
            }
        }
        ComputerAction::MouseMove { .. } => {
            should_settle = false;
        }
        ComputerAction::LeftClickDrag {
            start_x,
            start_y,
            end_x,
            end_y,
        } => {
            let sx = (start_x.round().max(0.0) as i64).to_string();
            let sy = (start_y.round().max(0.0) as i64).to_string();
            let ex = (end_x.round().max(0.0) as i64).to_string();
            let ey = (end_y.round().max(0.0) as i64).to_string();
            run_command(
                &adb,
                &[
                    "-s", serial, "shell", "input", "swipe", &sx, &sy, &ex, &ey, "350",
                ],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::Scroll {
            x,
            y,
            delta_x,
            delta_y,
        } => {
            let (sx, sy, ex, ey) = scroll_swipe_endpoints(*x, *y, *delta_x, *delta_y, viewport);
            let sx = sx.to_string();
            let sy = sy.to_string();
            let ex = ex.to_string();
            let ey = ey.to_string();
            run_command(
                &adb,
                &[
                    "-s", serial, "shell", "input", "swipe", &sx, &sy, &ex, &ey, "280",
                ],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::Type { text } => {
            ensure!(
                !text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')),
                "Android cannot type this control character."
            );
            let mut remaining = text.as_str();
            while !remaining.is_empty() {
                if cancel.is_some_and(|c| c.is_cancelled()) {
                    bail!("Computer Use was stopped.");
                }
                let (kind, arg, rest) = next_input(remaining);
                run_command(
                    &adb,
                    &["-s", serial, "shell", "input", kind, &arg],
                    INPUT_TIMEOUT,
                )
                .await?;
                remaining = rest;
            }
        }
        ComputerAction::Keypress { keys } => {
            ensure!(keys.len() == 1, "Android accepts one key at a time.");
            let primary = &keys[0];
            let code = if let Some(mapped) = android_keycode(primary) {
                mapped.to_owned()
            } else if primary.trim().to_ascii_uppercase().starts_with("KEYCODE_")
                && primary
                    .trim()
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                primary.trim().to_ascii_uppercase()
            } else {
                bail!("Unsupported Android key `{}`", keys.join("+"));
            };
            run_command(
                &adb,
                &["-s", serial, "shell", "input", "keyevent", &code],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::HistoryBack => {
            run_command(
                &adb,
                &["-s", serial, "shell", "input", "keyevent", "KEYCODE_BACK"],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::VisitUrl { url } => {
            let trimmed = url.trim();
            ensure!(
                (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
                    && !trimmed.chars().any(|c| c.is_whitespace() || c.is_control()),
                "Invalid URL for Android intent (must be an http:// or https:// URL without spaces)."
            );
            // `adb shell` joins arguments and passes them through `/system/bin/sh`
            // on the device, so single-quote the URL to preserve `&` query params
            // while preventing any shell metacharacter expansion.
            let quoted = format!("'{}'", trimmed.replace('\'', "'\\''"));
            run_command(
                &adb,
                &[
                    "-s",
                    serial,
                    "shell",
                    "am",
                    "start",
                    "-a",
                    "android.intent.action.VIEW",
                    "-d",
                    &quoted,
                ],
                INPUT_TIMEOUT,
            )
            .await?;
        }
        ComputerAction::LaunchApp { command } => {
            let target = command.trim();
            ensure!(
                !target.is_empty()
                    && target
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric()
                            || matches!(c, '.' | '_' | '-' | '/' | '$')),
                "Enter an Android package name (e.g. com.android.settings) or package/activity."
            );
            ensure!(
                target.as_bytes()[0].is_ascii_alphanumeric()
                    && target
                        .split('/')
                        .next()
                        .is_some_and(|name| !name.contains('$')),
                "Enter an Android package name or package/activity."
            );
            if target.contains('/') {
                // Preserve nested activity names containing a literal '$'.
                let component = format!("'{target}'");
                run_command(
                    &adb,
                    &["-s", serial, "shell", "am", "start", "-n", &component],
                    INPUT_TIMEOUT,
                )
                .await?;
            } else {
                run_command(
                    &adb,
                    &[
                        "-s",
                        serial,
                        "shell",
                        "monkey",
                        "-p",
                        target,
                        "-c",
                        "android.intent.category.LAUNCHER",
                        "1",
                    ],
                    INPUT_TIMEOUT,
                )
                .await?;
            }
        }
        ComputerAction::Wait { milliseconds } => {
            cancellable_wait((*milliseconds).min(30_000), cancel).await?;
            should_settle = false;
        }
        other => bail!("Action `{}` is not supported on Android.", other.kind()),
    }

    if should_settle {
        cancellable_wait(settle_delay_ms, cancel).await?;
    }
    mobile_action_result("Android", serial, action, capture_png(serial).await)
}

/// A missing post-action image must never prompt the user or the agent to
/// replay input. Only the image can be fetched again without side effects.
pub(crate) fn mobile_action_result(
    platform: &str,
    device: &str,
    action: &ComputerAction,
    capture: Result<(Vec<u8>, ComputerViewport)>,
) -> Result<ComputerActionResult> {
    let mut message = format!("{platform} ({device}): {}", action.kind());
    let (screenshot_base64, viewport) = match capture {
        Ok((png, viewport)) => (Some(STANDARD.encode(png)), Some(viewport)),
        Err(error) if matches!(action, ComputerAction::Screenshot) => return Err(error),
        Err(error) => {
            message.push_str(&format!(" completed. Screen capture failed ({error}). Refresh the screen before sending more input."));
            (None, None)
        }
    };
    Ok(ComputerActionResult {
        status: ComputerActionStatus::Ok,
        message: Some(message),
        mime_type: screenshot_base64.as_ref().map(|_| "image/png".to_owned()),
        screenshot_base64,
        viewport,
        url: None,
        title: Some(device.to_owned()),
        needs_approval: false,
        approval_id: None,
        execution_location: None,
        decided_by_client_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_capture_does_not_turn_completed_input_into_a_failed_action() {
        let capture = || Err(anyhow::anyhow!("display unavailable"));
        let result =
            mobile_action_result("Android", "device", &ComputerAction::HistoryBack, capture())
                .unwrap();
        assert_eq!(result.status, ComputerActionStatus::Ok);
        assert!(result.message.unwrap().contains("Screen capture failed"));
        assert!(result.screenshot_base64.is_none());
        assert!(result.viewport.is_none());
        assert!(
            mobile_action_result("Android", "device", &ComputerAction::Screenshot, capture())
                .is_err()
        );
    }

    #[test]
    fn parses_adb_devices_list_with_emulators_and_usb_devices() {
        let sample = "\
List of devices attached
emulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1
R5CT123456A            unauthorized usb:1-2 transport_id:2
192.168.1.40:5555      device product:husky model:Pixel_8_Pro device:husky transport_id:3
";
        let devices = parse_adb_devices(sample);
        assert_eq!(devices.len(), 3);
        assert!(devices[0].online);
        assert!(devices[1].online);
        assert!(!devices[2].online);
        let emu = devices
            .iter()
            .find(|d| d.serial == "emulator-5554")
            .unwrap();
        assert!(emu.is_emulator);
        assert_eq!(emu.model.as_deref(), Some("sdk_gphone64_x86_64"));
        let pixel = devices
            .iter()
            .find(|d| d.serial == "192.168.1.40:5555")
            .unwrap();
        assert!(!pixel.is_emulator);
        assert_eq!(pixel.display_name(), "Pixel 8 Pro (192.168.1.40:5555)");
    }

    #[test]
    fn an_ambiguous_default_never_picks_a_connected_phone() {
        let devices = parse_adb_devices("USB device\nemulator-5556 device\nlocked unauthorized");
        assert!(
            select_device(devices.clone(), None)
                .unwrap_err()
                .to_string()
                .contains("device_id")
        );
        assert!(select_device(devices.clone(), Some("locked")).is_err());
        assert!(select_device(devices.clone(), Some("missing")).is_err());
        assert_eq!(
            select_device(devices, Some("emulator-5556"))
                .unwrap()
                .serial,
            "emulator-5556"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_concurrent_boot_cannot_claim_an_unrelated_emulator() {
        let temp = tempfile::tempdir().unwrap();
        let script = |file: &str, source: &str| {
            let path = temp.path().join(file);
            crate::write_test_driver(&path, &format!("cd \"$(dirname \"$0\")\"\n{source}"))
                .unwrap();
            path
        };
        let adb = script(
            "adb",
            r#"
            case "$*" in
            "devices -l")
                echo "USB device"
                if test -f started; then
                    echo "emulator-5554 device"
                    echo "emulator-5556 device"
                fi ;;
            "-s emulator-5554 emu avd name") echo Other ;;
            "-s emulator-5556 emu avd name") echo Pixel; echo OK ;;
            *sys.boot_completed) echo 1 ;;
            *) exit 1 ;;
            esac
        "#,
        );
        let emulator = script(
            "emulator",
            r#"
            if test "$1" = -list-avds; then echo Pixel; exit 0; fi
            test "$*" = "-avd Pixel -no-boot-anim -no-window -no-audio" || exit 1
            touch started
            exec sleep 20
        "#,
        );
        let dev = tokio::time::timeout(
            Duration::from_secs(6),
            boot_with_tools("Pixel", true, &adb, &emulator),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(dev.serial, "emulator-5556");
        assert_eq!(dev.display_name(), "Pixel (emulator-5556)");
        let devices = named_devices(&adb).await.unwrap();
        assert_eq!(
            devices
                .iter()
                .find(|d| d.serial == "emulator-5554")
                .unwrap()
                .avd_name
                .as_deref(),
            Some("Other")
        );
        assert!(
            devices
                .iter()
                .find(|d| d.serial == "USB")
                .unwrap()
                .avd_name
                .is_none()
        );
        let mut child = booted_emulators()
            .lock()
            .unwrap()
            .remove(&dev.serial)
            .unwrap();
        child.kill().await.unwrap();
    }

    #[test]
    fn parses_avd_names_ignoring_emulator_log_lines() {
        let sample = "\
INFO    | Storing crashdata in: /tmp/android
Pixel_8_API_35
Medium_Phone_API_34
WARNING | Deprecated flag
";
        assert_eq!(
            parse_avd_list(sample),
            vec!["Pixel_8_API_35", "Medium_Phone_API_34"]
        );
    }

    #[test]
    fn parses_png_ihdr_dimensions() {
        let mut fake_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        fake_png.extend_from_slice(&13u32.to_be_bytes());
        fake_png.extend_from_slice(b"IHDR");
        fake_png.extend_from_slice(&1080u32.to_be_bytes());
        fake_png.extend_from_slice(&2400u32.to_be_bytes());
        assert_eq!(png_dimensions(&fake_png), Some((1080, 2400)));
        assert_eq!(png_dimensions(b"not a png"), None);
    }

    #[test]
    fn preserves_literal_percent_sequences_and_multiline_input() {
        let mut rest = "write %s at 80% \r\n\tthen 再";
        let mut steps = Vec::new();
        while !rest.is_empty() {
            let (kind, arg, next) = next_input(rest);
            assert!(next.len() < rest.len());
            steps.push((kind, arg));
            rest = next;
        }
        assert_eq!(
            steps,
            vec![
                ("text", "write%s%".into()),
                ("text", "s%sat%s80%".into()),
                ("text", "%s".into()),
                ("keyevent", "KEYCODE_ENTER".into()),
                ("keyevent", "KEYCODE_TAB".into()),
                ("text", "then%s再".into())
            ]
        );
        assert_eq!(next_input(&"❤".repeat(41)).2, "❤");
    }

    #[test]
    fn detects_android_launch_errors_even_on_successful_adb_exit() {
        assert!(
            launch_error(b"Starting: Intent { cmp=com.example/.Main }\nError type 3\n").is_some()
        );
        assert!(launch_error(b"Error: Activity not started, unable to resolve Intent").is_some());
        assert!(launch_error(b"** No activities found to run, monkey aborted.").is_some());
        assert!(launch_error(b"Warning: Activity not started, intent has been delivered to currently running top-most instance.").is_none());
    }

    #[test]
    fn escapes_adb_shell_text_and_maps_keys() {
        assert_eq!(
            escape_adb_input_text("hello world & $USER"),
            "hello%sworld%s\\&%s\\$USER"
        );
        assert_eq!(android_keycode("Home"), Some("KEYCODE_HOME"));
        assert_eq!(android_keycode("Back"), Some("KEYCODE_BACK"));
        assert_eq!(android_keycode("Recents"), Some("KEYCODE_APP_SWITCH"));
        assert_eq!(android_keycode("Enter"), Some("KEYCODE_ENTER"));
        assert_eq!(android_keycode("Backspace"), Some("KEYCODE_DEL"));
    }

    #[test]
    fn scroll_down_swipes_finger_upward_within_viewport() {
        let viewport = ComputerViewport {
            width: 1080,
            height: 2400,
            device_pixel_ratio: Some(1.0),
        };
        let (sx, sy, ex, ey) = scroll_swipe_endpoints(540.0, 1200.0, 0.0, 600.0, &viewport);
        assert_eq!(sx, 540);
        assert_eq!(ex, 540);
        assert!(
            sy > ey,
            "scrolling down should swipe finger upward: {sy} -> {ey}"
        );
    }
}
