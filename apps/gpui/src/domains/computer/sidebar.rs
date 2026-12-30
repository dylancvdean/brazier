//! Unified Live Device & Browser Sidebar for Chat and Agent workspaces.
//!
//! Displays and lets the user directly drive a live Browser, Android Emulator /
//! ADB device, macOS Xcode iOS Simulator, or Isolated Desktop alongside Chat or
//! Agent runs — without blocking `Desktop::busy` or switching away from the
//! active workspace.

use crate::daemon::{Daemon, checked};
use crate::panels::entries;
use crate::workspace::{Action as A, COMPUTER, browser, get, segment};
use crate::*;
use gpui_kit::base::{HandleEdge, resize_handle};
use reqwest::Method;
use serde_json::json;
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const LIVE_SIDEBAR_MIN: Pixels = px(320.);
pub(crate) const LIVE_SIDEBAR_IDEAL: Pixels = px(420.);
pub(crate) const LIVE_SIDEBAR_MAX: Pixels = px(680.);
const LIVE_SIDEBAR_KEY_STEP: f32 = 20.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum LiveSidebarSide {
    #[default]
    Right,
    Left,
}

impl LiveSidebarSide {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Left => "left",
        }
    }

    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" => Self::Left,
            _ => Self::Right,
        }
    }

    pub(crate) fn flipped(self) -> Self {
        match self {
            Self::Right => Self::Left,
            Self::Left => Self::Right,
        }
    }
}

#[derive(Clone, Copy)]
struct LiveSidebarDrag;

#[derive(Clone)]
pub(crate) struct LiveRequest {
    pub(crate) host: u64,
    revision: u64,
    page: Page,
    agent_discovery: u64,
}

impl LiveRequest {
    fn current(&self, view: &Desktop) -> bool {
        self.host == view.connection_generation
            && self.revision == view.computer.live.revision
            && self.page == view.page
    }
}

pub(crate) enum LiveDeviceOp {
    Booted { target: String, id: String, label: String },
    Shutdown { target: String, id: String },
    Stopped(String),
}

pub(crate) struct LiveResponse {
    result: Value,
    image: Option<Arc<Image>>,
}

impl LiveResponse {
    fn from_result(mut result: Value) -> Self {
        let image = result.get_mut("screenshot_base64")
            .and_then(|value| value.take().as_str().and_then(|data| decode_frame(data).ok()))
            .map(|(image, _)| image);
        Self { result, image }
    }
}

pub(crate) struct LiveSidebar {
    revision: u64,
    pub(crate) discovery: u64,
    agent_discovery: u64,
    workspace: Option<Page>,
    follow_agent: bool,
    pub(crate) chat_api: Option<Arc<Daemon>>,
    pub(crate) stream_error: Option<String>,
    pub(crate) open: bool,
    pub(crate) open_generation: u64,
    pub(crate) dismissed_auto: bool,
    pub(crate) width: Pixels,
    pub(crate) side: LiveSidebarSide,
    pub(crate) target: String,
    pub(crate) session_id: Option<String>,
    pub(crate) session_meta: Value,
    pub(crate) agent_sessions: Vec<Value>,
    pub(crate) device_id: Option<String>,
    pub(crate) devices: Value,
    pub(crate) loading: bool,
    pub(crate) booting: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) address: Entity<InputState>,
    pub(crate) focus: FocusHandle,
    pub(crate) drag_start: Option<(f64, f64)>,
    pub(crate) last_scroll: Option<Instant>,
}

impl LiveSidebar {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        Self {
            revision: 0,
            discovery: 0,
            agent_discovery: 0,
            workspace: None,
            follow_agent: true,
            chat_api: None,
            stream_error: None,
            open: false,
            open_generation: 0,
            dismissed_auto: false,
            width: LIVE_SIDEBAR_IDEAL,
            side: LiveSidebarSide::Right,
            target: "browser".into(),
            session_id: None,
            session_meta: Value::Null,
            agent_sessions: Vec::new(),
            device_id: None,
            devices: Value::Null,
            loading: false,
            booting: None,
            error: None,
            address: cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com")),
            focus: cx.focus_handle(),
            drag_start: None,
            last_scroll: None,
        }
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.loading = false;
        self.drag_start = None;
        self.last_scroll = None;
    }

    pub(crate) fn detach(&mut self) {
        self.invalidate();
        self.session_id = None;
        self.session_meta = Value::Null;
        self.chat_api = None;
        self.error = None;
        self.stream_error = None;
    }

    pub(crate) fn sync_workspace(&mut self, page: &Page) {
        if self.workspace.as_ref() == Some(page) {
            return;
        }
        if self.workspace.is_some() {
            if self.chat_api.is_some() || self.agent_sessions.iter().any(|s| {
                s["id"].as_str().is_some_and(|id| self.session_id.as_deref() == Some(id))
            }) {
                self.detach();
            } else {
                self.invalidate();
            }
        }
        self.workspace = Some(page.clone());
        self.follow_agent = self.session_id.is_none();
        self.agent_sessions.clear();
        self.dismissed_auto = false;
    }

    pub(crate) fn reset_for_host(&mut self) {
        self.detach();
        self.open = false;
        self.workspace = None;
        self.follow_agent = true;
        self.target = "browser".into();
        self.agent_sessions.clear();
        self.device_id = None;
        self.devices = Value::Null;
        self.booting = None;
        self.dismissed_auto = false;
    }

    pub(crate) fn clamp_width(width: Pixels) -> Pixels {
        width.clamp(LIVE_SIDEBAR_MIN, LIVE_SIDEBAR_MAX)
    }

    /// Maximum side-by-side width that still preserves [`ember::breakpoint::MIN_WORKSPACE`]
    /// for chat/agent content.
    pub(crate) fn max_width_for_workspace(workspace_width: Pixels) -> Pixels {
        (workspace_width - px(ember::breakpoint::MIN_WORKSPACE))
            .min(LIVE_SIDEBAR_MAX)
            .max(LIVE_SIDEBAR_MIN)
    }

    /// Rendered width when docked beside chat, or `None` when the window itself
    /// is too narrow to fit both side by side even at [`LIVE_SIDEBAR_MIN`].
    pub(crate) fn effective_width(&self, workspace_width: Pixels) -> Option<Pixels> {
        let available = workspace_width - px(ember::breakpoint::MIN_WORKSPACE);
        if available < LIVE_SIDEBAR_MIN {
            return None;
        }
        Some(self.width.clamp(LIVE_SIDEBAR_MIN, available.min(LIVE_SIDEBAR_MAX)))
    }

    pub(crate) fn mark_opened(&mut self) {
        if !self.open {
            self.open = true;
            self.open_generation = self.open_generation.wrapping_add(1);
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.session_id.is_some()
    }
}

type DecodedFrame = (Arc<Image>, Option<(u32, u32)>);

pub(crate) fn decode_frame(data: &str) -> anyhow::Result<DecodedFrame> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
    // Device screenshots are PNGs. Read only the header so a rotation can
    // update the input transform in the same paint as the new frame.
    let size = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(image::ImageReader::with_format(
            std::io::Cursor::new(&bytes), image::ImageFormat::Png,
        ).into_dimensions()?)
    } else {
        None
    };
    Ok((decode_frame_bytes(bytes), size))
}

pub(super) fn android_label(device: &Value) -> String {
    let serial = text(&device["serial"]);
    if let Some(name) = device["avd_name"].as_str().filter(|s| !s.is_empty()) {
        format!("{name} ({serial})")
    } else if let Some(model) = device["model"].as_str().filter(|s| !s.is_empty()) {
        format!("{} ({serial})", model.replace('_', " "))
    } else {
        serial
    }
}

/// The SDK lists installed AVDs even when they already have a running instance.
pub(super) fn stopped_avds(android: &Value) -> Vec<&Value> {
    let devices = entries(&android["devices"]);
    entries(&android["avds"]).iter().filter(|name| {
        !devices.iter().any(|d| d["online"] == true && d["avd_name"] == **name)
    }).collect()
}

/// CoreSimulator permits multiple copies of the same model and runtime.
pub(super) fn simulator_label(sim: &Value, devices: &[Value]) -> String {
    let mut label = text(&sim["name"]);
    if let Some(runtime) = sim["runtime"].as_str().filter(|s| !s.is_empty()) {
        label.push_str(&format!(" · {runtime}"));
    }
    if devices.iter().any(|other| other["name"] == sim["name"]
        && other["runtime"] == sim["runtime"] && other["udid"] != sim["udid"])
    {
        label.push_str(&format!(" · {:.8}", text(&sim["udid"])));
    }
    label
}

/// A disconnected selection must not silently redirect input to another phone.
pub(super) fn selected_device(devices: &Value, target: &str, selected: Option<&str>) -> Option<String> {
    let (online, id) = match target {
        "android" => ("online", "serial"),
        "ios_simulator" => ("booted", "udid"),
        _ => return None,
    };
    let mut candidates = entries(&devices[target]["devices"]).iter()
        .filter(|d| d[online] == true)
        .filter_map(|d| d[id].as_str().filter(|id| !id.is_empty()));
    if let Some(selected) = selected {
        return candidates.find(|id| *id == selected).map(str::to_owned);
    }
    let only = candidates.next()?;
    candidates.next().is_none().then(|| only.to_owned())
}

pub(crate) fn decode_frame_bytes(bytes: Vec<u8>) -> Arc<Image> {
    let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ImageFormat::Png
    } else {
        ImageFormat::Jpeg
    };
    Arc::new(Image::from_bytes(format, bytes))
}

fn address_placeholder(target: &str) -> &'static str {
    match target {
        "android" => "Package (com.android.settings) or https://…",
        "ios_simulator" => "Bundle ID (com.apple.Preferences) or https://…",
        "isolated" => "Command to launch (e.g. firefox, kcalc)",
        _ => "https://example.com",
    }
}

fn address_button_label(target: &str) -> &'static str {
    match target {
        "browser" => "Go",
        "isolated" => "Launch",
        _ => "Open",
    }
}

pub(crate) fn build_address_action(target: &str, raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match target {
        "browser" => {
            let url = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                trimmed.to_owned()
            } else {
                format!("https://{trimmed}")
            };
            Some(json!({"type": "visit_url", "url": url}))
        }
        "android" | "ios_simulator" => {
            if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                Some(json!({"type": "visit_url", "url": trimmed}))
            } else {
                Some(json!({"type": "launch_app", "command": trimmed}))
            }
        }
        "isolated" => Some(json!({"type": "launch_app", "command": trimmed})),
        _ => None,
    }
}

impl Desktop {
    fn live_request(&self) -> LiveRequest {
        LiveRequest {
            host: self.connection_generation,
            revision: self.computer.live.revision,
            page: self.page.clone(),
            agent_discovery: self.computer.live.agent_discovery,
        }
    }

    // A tool completion can overtake an earlier manual refresh on a slow link.
    // This sequence is independent of in-flight actions, boot requests and device lists.
    pub(crate) fn agent_screen_request(&mut self) -> LiveRequest {
        self.computer.live.agent_discovery = self.computer.live.agent_discovery.wrapping_add(1);
        self.live_request()
    }

    pub(crate) fn supports_live_sidebar(&self) -> bool {
        matches!(self.page, Page::Chat | Page::Agents | Page::Agent(_))
    }

    pub(crate) fn toggle_live_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.computer.live.sync_workspace(&self.page);
        if self.computer.live.open {
            self.computer.live.open = false;
            self.computer.live.invalidate();
            self.computer.live.dismissed_auto = true;
            self.sync_computer_stream(cx);
            cx.notify();
            return;
        }
        self.computer.live.mark_opened();
        if self.computer.live.session_id.is_none() {
            self.computer.live.follow_agent = true;
        }
        self.computer.live.dismissed_auto = false;
        self.computer.live.error = None;
        let placeholder = address_placeholder(&self.computer.live.target);
        if self
            .computer
            .live
            .address
            .read(cx)
            .value()
            .trim()
            .is_empty()
        {
            self.computer.live.address =
                cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        }
        self.refresh_live_devices(cx);
        if let Page::Agent(agent_id) = self.page.clone()
        {
            self.check_agent_live_computer(&agent_id, false, cx);
        }
        self.sync_computer_stream(cx);
        cx.notify();
    }

    pub(crate) fn set_live_sidebar_target(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.computer.live.target == target {
            return;
        }
        self.computer.live.detach();
        self.computer.live.follow_agent = false;
        self.computer.live.target = target.to_owned();
        self.computer.live.device_id = selected_device(&self.computer.live.devices, target, None);
        self.sync_computer_stream(cx);
        let placeholder = address_placeholder(target);
        self.computer.live.address =
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        self.refresh_live_devices(cx);
        cx.notify();
    }

    fn select_live_device(&mut self, id: String, cx: &mut Context<Self>) {
        if self.computer.live.session_meta["device_id"] != id {
            self.computer.live.detach();
            self.sync_computer_stream(cx);
        }
        self.computer.live.device_id = Some(id);
        self.computer.live.follow_agent = false;
        cx.notify();
    }

    pub(crate) fn refresh_live_devices(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref() else { return };
        let api = client.api();
        if self.computer.live.chat_api.is_some() && !api.is_local() { return }
        let events = self.events_tx.clone();
        let host = self.connection_generation;
        self.computer.live.discovery = self.computer.live.discovery.wrapping_add(1);
        let discovery = self.computer.live.discovery;
        client.runtime().spawn(async move {
            let res = get(&api, "/api/v1/computer/devices").await;
            let _ = events.unbounded_send(Event::LiveDevices(host, discovery, res));
        });
        cx.notify();
    }

    pub(crate) fn start_live_session(&mut self, cx: &mut Context<Self>) {
        let live = &mut self.computer.live;
        if live.loading || !live.open || self.queue_client.is_none() { return }
        let target = live.target.clone();
        let device = live.device_id.clone();
        if matches!(target.as_str(), "android" | "ios_simulator") && device.is_none() {
            live.error = Some("Choose a running device first.".into());
            cx.notify();
            return;
        }
        live.detach();
        live.follow_agent = false;
        live.loading = true;
        self.sync_computer_stream(cx);
        let job = Job::StartLive(self.live_request(), target, self.computer_model().to_owned(), device);
        if self.jobs.send(job).is_err() {
            self.computer.live.loading = false;
            self.computer.live.error = Some("Lost connection to the host.".into());
        }
        cx.notify();
    }

    pub(crate) fn attach_live_session_id(
        &mut self,
        session_id: String,
        chat_api: Option<Arc<Daemon>>,
        cx: &mut Context<Self>,
    ) {
        self.computer.live.sync_workspace(&self.page);
        let Some(client) = self.queue_client.as_ref() else { return };
        if chat_api.is_some() && self.computer.live.dismissed_auto { return }
        if self.computer.live.session_id.as_ref() == Some(&session_id) { return }
        let api = chat_api.clone().unwrap_or_else(|| client.api());
        let runtime = client.runtime().clone();
        let events = self.events_tx.clone();
        self.computer.live.detach();
        if chat_api.is_some() {
            self.computer.live.discovery = self.computer.live.discovery.wrapping_add(1);
        }
        self.computer.live.chat_api = chat_api;
        self.computer.live.follow_agent = false;
        self.computer.live.mark_opened();
        self.computer.live.loading = true;
        self.sync_computer_stream(cx);
        let request = self.live_request();
        runtime.spawn(async move {
            let outcome = async {
                get(&api, &format!("{COMPUTER}/{}", segment(&session_id)?)).await
            }.await;
            let _ = events.unbounded_send(Event::LiveSessionAttached(request, outcome));
        });
        cx.notify();
    }

    pub(crate) fn check_agent_live_computer(
        &mut self,
        agent_session_id: &str,
        auto_open: bool,
        _cx: &mut Context<Self>,
    ) {
        self.computer.live.sync_workspace(&self.page);
        if !matches!(&self.page, Page::Agent(id) if id == agent_session_id)
            || self.computer.live.dismissed_auto
            || (!auto_open && !self.computer.live.open)
        { return }
        let request = self.agent_screen_request();
        let Some(client) = self.queue_client.as_ref() else { return };
        let api = client.api();
        let events = self.events_tx.clone();
        let agent_id = agent_session_id.to_owned();
        client.runtime().spawn(async move {
            let outcome = async {
                let seg = segment(&agent_id)?;
                let mut resp = get(&api, &format!("/api/v1/agent/sessions/{seg}/computer")).await?;
                Ok(resp["sessions"].as_array_mut().map(std::mem::take).unwrap_or_default())
            }.await;
            let _ = events.unbounded_send(Event::LiveAgentSessions(request, auto_open, outcome));
        });
    }

    pub(crate) fn send_live_action(&mut self, action_value: Value, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref() else {
            return;
        };
        let Some(session_id) = self.computer.live.session_id.clone() else {
            return;
        };
        let target_str = self.computer.live.session_meta["target"]
            .as_str()
            .unwrap_or(self.computer.live.target.as_str())
            .to_owned();
        if target_str == "ios_simulator" && self.computer.live.chat_api.is_none()
            && self.computer.live.devices["ios_simulator"]["idb_available"] == false
            && !matches!(action_value["type"].as_str(), Some("visit_url" | "launch_app" | "screenshot"))
        {
            self.computer.live.error = Some("Install idb on the Mac host for taps, swipes and typing.".into());
            cx.notify();
            return;
        }
        let api = self.computer.live.chat_api.clone().unwrap_or_else(|| client.api());
        let events = self.events_tx.clone();
        let request = self.live_request();
        self.computer.live.error = None;
        client.runtime().spawn(async move {
            let outcome = async {
                let target = browser::session_target(&json!({"target": target_str}))?;
                let action = browser::parse_for_target(&action_value.to_string(), target)?;
                let body = json!({
                    "session_id": session_id,
                    "action": action,
                    "user_initiated": true,
                    "settle_delay_ms": 80,
                });
                let result: Value = checked(
                    api.request(Method::POST, "/api/v1/computer/exec")
                        .json(&body),
                )
                .await?
                .json()
                .await?;
                Ok(LiveResponse::from_result(result))
            }
            .await;
            let _ = events.unbounded_send(Event::LiveActionDone(request, session_id, outcome));
        });
        cx.notify();
    }

    pub(crate) fn refresh_live_frame(&mut self, cx: &mut Context<Self>) {
        self.sync_computer_stream(cx);
        let Some(client) = self.queue_client.as_ref() else {
            return;
        };
        let Some(session_id) = self.computer.live.session_id.clone() else {
            return;
        };
        let api = self.computer.live.chat_api.clone().unwrap_or_else(|| client.api());
        let events = self.events_tx.clone();
        let request = self.live_request();
        client.runtime().spawn(async move {
            let outcome = async {
                let seg = segment(&session_id)?;
                let result: Value =
                    checked(api.request(Method::POST, &format!("{COMPUTER}/{seg}/preview")))
                        .await?
                        .json()
                        .await?;
                Ok(LiveResponse::from_result(result))
            }
            .await;
            let _ = events.unbounded_send(Event::LiveActionDone(request, session_id, outcome));
        });
    }

    pub(crate) fn boot_live_device(&mut self, target: &str, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref() else { return };
        if self.computer.live.booting.is_some() { return }
        let api = client.api();
        let events = self.events_tx.clone();
        let request = self.live_request();
        let target = target.to_owned();
        self.computer.live.booting = Some(id.clone());
        self.computer.live.error = None;
        client.runtime().spawn(async move {
            let outcome = async {
                let resp: Value = checked(
                    api.request(Method::POST, "/api/v1/computer/devices/boot")
                        .timeout(std::time::Duration::from_secs(150))
                        .json(&json!({"target":target,"id":id,"headless":true})),
                ).await?.json().await?;
                let device = &resp["device"];
                let id = device["serial"].as_str().or_else(|| device["udid"].as_str())
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Host did not return a device ID."))?.to_owned();
                let label = device["name"].as_str().or_else(|| device["model"].as_str())
                    .unwrap_or(&id).to_owned();
                Ok(LiveDeviceOp::Booted { target, id, label })
            }.await;
            let _ = events.unbounded_send(Event::LiveDeviceOp(request, outcome));
        });
        cx.notify();
    }

    fn confirm_shutdown_live_device(
        &mut self, target: &'static str, id: String, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.computer.live.booting.is_some() { return }
        let request = self.live_request();
        let message = format!("Shut down {id} on {}? This stops every session using that device.", self.host_name());
        let answer = window.prompt(PromptLevel::Warning, "Shut down device?", Some(&message),
            &[PromptButton::Cancel("Cancel".into()), PromptButton::Other("Shut down".into())], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |view, _, cx| {
                    if request.current(view) {
                        view.shutdown_live_device(target, id, cx);
                    }
                });
            }
        }).detach();
    }

    fn shutdown_live_device(&mut self, target: &str, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref() else { return };
        if self.computer.live.booting.is_some() { return }
        let api = client.api();
        let events = self.events_tx.clone();
        let request = self.live_request();
        let target = target.to_owned();
        self.computer.live.booting = Some(id.clone());
        self.computer.live.error = None;
        client.runtime().spawn(async move {
            let outcome = async {
                checked(
                    api.request(Method::POST, "/api/v1/computer/devices/shutdown")
                        .json(&json!({"target":target,"id":id})),
                ).await?;
                Ok(LiveDeviceOp::Shutdown { target, id })
            }.await;
            let _ = events.unbounded_send(Event::LiveDeviceOp(request, outcome));
        });
        cx.notify();
    }

    pub(crate) fn stop_live_session(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref() else { return };
        let Some(id) = self.computer.live.session_id.clone() else { return };
        if self.computer.live.booting.is_some() { return }
        let api = self.computer.live.chat_api.clone().unwrap_or_else(|| client.api());
        let events = self.events_tx.clone();
        let request = self.live_request();
        self.computer.live.booting = Some(id.clone());
        self.computer.live.error = None;
        client.runtime().spawn(async move {
            let outcome = async {
                let seg = segment(&id)?;
                checked(api.request(Method::POST, &format!("{COMPUTER}/{seg}/stop"))
                    .json(&json!({}))).await?;
                Ok(LiveDeviceOp::Stopped(id))
            }.await;
            let _ = events.unbounded_send(Event::LiveDeviceOp(request, outcome));
        });
        cx.notify();
    }

    pub(crate) fn apply_live_devices(
        &mut self, host: u64, discovery: u64, result: anyhow::Result<Value>, cx: &mut Context<Self>,
    ) {
        let live = &mut self.computer.live;
        if host != self.connection_generation || discovery != live.discovery { return }
        match result {
            Ok(devices) => {
                if live.session_id.is_none() && !live.loading {
                    if let Some(host) = devices["supported_targets"].as_array()
                        && !host.iter().any(|name| name == &live.target)
                        && let Some(first) = host.iter().filter_map(Value::as_str)
                            .find(|name| matches!(*name, "browser" | "android" | "ios_simulator"))
                    {
                        live.target = first.to_owned();
                        live.device_id = None;
                    }
                    live.device_id = selected_device(&devices, &live.target, live.device_id.as_deref());
                }
                live.devices = devices;
            }
            Err(error) => {
                live.devices = Value::Null;
                live.error = Some(format!("{error:#}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_live_session_attached(
        &mut self,
        request: LiveRequest,
        result: anyhow::Result<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !request.current(self) || !self.computer.live.open { return }
        self.computer.live.loading = false;
        match result {
            Ok(session) => {
                let Some(id) = session["id"].as_str().map(str::to_owned) else {
                    self.computer.live.error = Some("Session response missing id".into());
                    cx.notify();
                    return;
                };
                if let Some(target) = session["target"].as_str() {
                    let target_changed = self.computer.live.target != target;
                    self.computer.live.target = target.to_owned();
                    if target_changed {
                        let placeholder = address_placeholder(target);
                        self.computer.live.address =
                            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                    }
                }
                self.computer.live.device_id = session["device_id"].as_str().map(str::to_owned);
                self.computer.live.session_id = Some(id);
                if let Some(url) = session["url"]
                    .as_str()
                    .filter(|u| !u.is_empty() && *u != "about:blank")
                    && !self.computer.live.address.read(cx).focus_handle(cx).is_focused(window)
                {
                    let url = url.to_owned();
                    self.computer
                        .live
                        .address
                        .update(cx, |field, cx| field.set_value(url, window, cx));
                }
                self.computer.live.session_meta = session;
                self.computer.live.error = None;
                self.computer.live.stream_error = None;
                self.sync_computer_stream(cx);
            }
            Err(error) => {
                self.computer.live.error = Some(format!("{error:#}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_live_agent_sessions(
        &mut self, request: LiveRequest, auto_open: bool, result: anyhow::Result<Vec<Value>>,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        if !request.current(self)
            || request.agent_discovery != self.computer.live.agent_discovery
            || self.computer.live.dismissed_auto
        { return }
        let live = &mut self.computer.live;
        let sessions = match result {
            Ok(sessions) => sessions,
            Err(error) => {
                if live.open && live.follow_agent {
                    live.error = Some(format!("{error:#}"));
                    cx.notify();
                }
                return;
            }
        };
        let was_agent = live.agent_sessions.iter().any(|s| s["id"].as_str() == live.session_id.as_deref());
        live.agent_sessions = sessions;
        if was_agent && !live.agent_sessions.iter().any(|s| s["id"].as_str() == live.session_id.as_deref()) {
            live.detach();
            self.sync_computer_stream(cx);
        }
        let live = &mut self.computer.live;
        if !live.follow_agent || live.loading { cx.notify(); return }
        let Some(latest) = live.agent_sessions.first().cloned() else { cx.notify(); return };
        if latest["id"].as_str() == live.session_id.as_deref() { cx.notify(); return }
        let opening = auto_open && !live.open;
        if opening {
            live.mark_opened();
            self.refresh_live_devices(cx);
        }
        self.computer.live.invalidate();
        self.apply_live_session_attached(self.live_request(), Ok(latest), window, cx);
    }

    pub(crate) fn apply_live_action_done(
        &mut self,
        request: LiveRequest,
        session_id: String,
        result: anyhow::Result<LiveResponse>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !request.current(self) { return }
        if self.computer.live.session_id.as_deref() != Some(session_id.as_str()) {
            return;
        }
        match result {
            Ok(LiveResponse { result: res, image }) => {
                let has_frame = image.is_some();
                if let Some(image) = image {
                    self.preview = Some((session_id, image));
                }
                if let Some(url) = res["url"].as_str()
                    && !url.is_empty()
                {
                    self.computer.live.session_meta["url"] = json!(url);
                    if url != "about:blank"
                        && !self
                            .computer
                            .live
                            .address
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window)
                    {
                        let url = url.to_owned();
                        self.computer
                            .live
                            .address
                            .update(cx, |field, cx| field.set_value(url, window, cx));
                    }
                }
                if res["viewport"].is_object() {
                    self.computer.live.session_meta["viewport"] = res["viewport"].clone();
                }
                self.computer.live.error = if matches!(
                    res["status"].as_str(), Some("error" | "refused" | "needs_approval")
                ) || (matches!(self.computer.live.target.as_str(), "android" | "ios_simulator")
                    && !has_frame)
                {
                    // The input may have succeeded even if the device failed to send a frame.
                    res["message"].as_str().map(str::to_owned)
                } else {
                    None
                };
            }
            Err(error) => {
                self.computer.live.error = Some(format!("{error:#}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_live_device_op(
        &mut self, request: LiveRequest, result: anyhow::Result<LiveDeviceOp>, cx: &mut Context<Self>,
    ) {
        if request.host != self.connection_generation { return }
        self.computer.live.booting = None;
        let current = request.current(self);
        match result {
            Ok(LiveDeviceOp::Booted { target, id, label }) => {
                self.notice = format!("Booted {label} on {}", self.host_name());
                if current && self.page == Page::Computer && self.computer.target == target {
                    self.computer.device_id = Some(id);
                } else if current && self.computer.live.open && self.computer.live.target == target
                    && !self.computer.live.loading
                {
                    self.select_live_device(id, cx);
                    self.start_live_session(cx);
                }
            }
            Ok(LiveDeviceOp::Shutdown { target, id }) => {
                self.notice = format!("Stopped {id}");
                let live = &mut self.computer.live;
                live.agent_sessions.retain(|s| s["target"] != target || s["device_id"] != id);
                if live.chat_api.is_none() && live.target == target && live.device_id.as_ref() == Some(&id) {
                    live.detach();
                    live.device_id = None;
                    self.sync_computer_stream(cx);
                }
                if self.computer.target == target && self.computer.device_id.as_ref() == Some(&id) {
                    self.computer.device_id = None;
                }
            }
            Ok(LiveDeviceOp::Stopped(id)) => {
                self.computer.live.agent_sessions.retain(|s| s["id"] != id);
                if self.computer.live.session_id.as_ref() == Some(&id) {
                    self.computer.live.detach();
                    self.computer.live.follow_agent = false;
                    self.sync_computer_stream(cx);
                }
                self.notice = "Stopped live session".into();
                cx.notify();
                return;
            }
            Err(error) => {
                if current && self.page != Page::Computer {
                    self.computer.live.error = Some(format!("{error:#}"));
                } else {
                    self.notice = format!("{error:#}");
                }
                cx.notify();
                return;
            }
        }
        if self.page == Page::Computer && !self.busy {
            self.start(Job::Work(A::Visit(Page::Computer)));
        } else if self.computer.live.open {
            self.refresh_live_devices(cx);
        }
        cx.notify();
    }

    pub(crate) fn render_live_sidebar(
        &self,
        window: &Window,
        docked_width: Option<Pixels>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let live = &self.computer.live;
        let target = live.target.as_str();
        let attached_id = live.session_id.clone();
        let devices = &live.devices;
        let android_devices = entries(&devices["android"]["devices"]);
        let android_online = android_devices
            .iter()
            .filter(|d| d["online"] == true)
            .count();
        let android_avds = stopped_avds(&devices["android"]);
        let ios_devices = entries(&devices["ios_simulator"]["devices"]);
        let ios_booted = ios_devices.iter().filter(|d| d["booted"] == true).count();
        let browser_available = devices["browser"]["available"].as_bool();
        let isolated_available = devices["isolated"]["available"].as_bool();
        let local_control = self.queue_client.as_ref().is_some_and(|c| c.local_control);

        let local_chat = live.chat_api.is_some() && self.queue_client.as_ref().is_some_and(|c| !c.api().is_local());
        // A successful device request reflects permission changes since pairing.
        let allowed = !devices.is_null() || self.access_json()["can_use_computer"] != false;
        let host_name = if local_chat { "This computer · Chat" } else { self.host_name() };
        let has_frame = self.preview.as_ref().is_some_and(|(key, _)| Some(key) == attached_id.as_ref());
        let target_label = match target {
            "android" => "Android",
            "ios_simulator" => "iOS Simulator",
            "isolated" => "Isolated Desktop",
            _ => "Browser",
        };
        let target_icon = match target {
            "browser" => Glyph::Globe,
            _ => Glyph::Monitor,
        };

        let header = row()
            .px(px(space::MD))
            .py(px(space::SM))
            .border_b_1()
            .border_color(cx.theme().border)
            .justify_between()
            .gap(px(space::XS))
            .child(
                row()
                    .gap(px(space::XS))
                    .min_w_0()
                    .flex_1()
                    .child(
                        Icon::new(target_icon)
                            .small()
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Live View"),
                    )
                    .when(has_frame && live.stream_error.is_none(), |r| {
                        r.child(
                            div()
                                .id("live-sidebar-dot")
                                .size(px(7.))
                                .rounded_full()
                                .bg(cx.theme().success)
                                .aria_label("Live stream active"),
                        )
                    }),
            )
            .child(
                row()
                    .gap(px(space::HAIR))
                    .flex_shrink_0()
                    .child(
                        icon_button(
                            "live-refresh-devices",
                            Glyph::RefreshCw,
                            "Refresh devices & screen",
                        )
                        .ghost()
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.computer.live.error = None;
                            if !local_chat { v.refresh_live_devices(cx); }
                            v.refresh_live_frame(cx);
                            if let Page::Agent(id) = v.page.clone() {
                                v.check_agent_live_computer(&id, false, cx);
                            }
                        })),
                    )
                    .when_some(attached_id.clone().filter(|_| !local_chat), |r, sid| {
                        r.child(
                            icon_button("live-open-full", Glyph::Maximize, "Open in Computer Use")
                                .ghost()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.start(crate::session::Job::Work(A::Visit(Page::Steps(
                                        sid.clone(),
                                    ))));
                                    cx.notify();
                                })),
                        )
                    })
                    .when(docked_width.is_some(), |r| {
                        let (dock_icon, dock_tip) = match live.side {
                            LiveSidebarSide::Right => (Glyph::PanelLeftOpen, "Dock Live View on left"),
                            LiveSidebarSide::Left => (Glyph::PanelRightOpen, "Dock Live View on right"),
                        };
                        r.child(
                            icon_button("live-sidebar-dock", dock_icon, dock_tip)
                                .ghost()
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.computer.live.side = v.computer.live.side.flipped();
                                    v.persist_live_sidebar_preferences();
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        icon_button("live-sidebar-close", Glyph::X, "Close Live View")
                            .ghost()
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.toggle_live_sidebar(w, cx);
                            })),
                    ),
            );

        // Target selector pills
        let mut target_tabs = row()
            .px(px(space::SM))
            .py(px(space::XS))
            .gap(px(space::XS))
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().border);
        let android_badge = if android_online > 0 {
            format!("Android ({android_online})")
        } else {
            "Android".to_owned()
        };
        let ios_badge = if ios_booted > 0 {
            format!("iOS Sim ({ios_booted})")
        } else {
            "iOS Sim".to_owned()
        };
        for (id_key, label) in [
            ("browser", "Browser".to_owned()),
            ("android", android_badge),
            ("ios_simulator", ios_badge),
            ("isolated", "Isolated".to_owned()),
        ] {
            if (id_key == "isolated" && (!cfg!(target_os = "linux") || !local_control))
                || devices["supported_targets"].as_array()
                    .is_some_and(|host| !host.iter().any(|name| name == id_key)) {
                continue;
            }
            let selected = target == id_key;
            target_tabs = target_tabs.child(
                choice_button(format!("live-tab-{id_key}"), label, selected, cx).on_click(
                    cx.listener(move |v, _, w, cx| {
                        v.set_live_sidebar_target(id_key, w, cx);
                    }),
                ),
            );
        }

        // Device/simulator strip for Android & iOS Simulator
        let mut device_strip = column().gap(px(space::XS));
        let mut has_device_strip = false;
        if target == "android" {
            has_device_strip = true;
            if devices["android"]["available"] == false {
                device_strip = device_strip.child(
                    ember::notice_kind(
                        devices["android"]["requirement"]
                            .as_str()
                            .unwrap_or("Android Platform Tools (`adb`) not found on this host."),
                        ember::NoticeKind::Warning,
                        cx,
                    )
                    .mx_0(),
                );
            } else {
                if !android_devices.is_empty() {
                    let mut chips = row().flex_wrap().gap(px(space::XS));
                    for (i, dev) in android_devices.iter().enumerate() {
                        let serial = text(&dev["serial"]);
                        let online = dev["online"] == true;
                        let is_emu = dev["is_emulator"] == true;
                        let label = android_label(dev);
                        let active = live.device_id.as_deref() == Some(serial.as_str());
                        let select_serial = serial.clone();
                        let kill_serial = serial.clone();
                        chips = chips.child(
                            row()
                                .gap(px(2.))
                                .child(
                                    choice_button(
                                        ("live-android-dev", i),
                                        if online {
                                            label
                                        } else {
                                            format!("{label} · {}", text(&dev["state"]))
                                        },
                                        active,
                                        cx,
                                    )
                                    .disabled(!online)
                                    .on_click(cx.listener(
                                        move |v, _, _, cx| {
                                            v.select_live_device(select_serial.clone(), cx);
                                        },
                                    )),
                                )
                                .when(is_emu && online, |r| {
                                    r.child(
                                        icon_button(
                                            ("live-android-kill", i),
                                            Glyph::Square,
                                            "Shut down emulator",
                                        )
                                        .ghost()
                                        .on_click(
                                            cx.listener(move |v, _, window, cx| {
                                                v.confirm_shutdown_live_device(
                                                    "android",
                                                    kill_serial.clone(),
                                                    window, cx,
                                                );
                                            }),
                                        ),
                                    )
                                }),
                        );
                    }
                    device_strip = device_strip.child(chips);
                }
                if !android_avds.is_empty() {
                    let mut avd_row = row().flex_wrap().gap(px(space::XS)).items_center();
                    avd_row = avd_row.child(caption("AVDs:", cx));
                    for (i, avd) in android_avds.iter().enumerate() {
                        let name = text(avd);
                        let is_booting = live.booting.as_deref() == Some(name.as_str());
                        let boot_name = name.clone();
                        avd_row = avd_row.child(
                            control(
                                ("live-boot-avd", i),
                                if is_booting {
                                    format!("Booting {name}…")
                                } else {
                                    format!("Boot {name}")
                                },
                                false,
                                cx,
                            )
                            .disabled(live.booting.is_some())
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    v.boot_live_device("android", boot_name.clone(), cx);
                                },
                            )),
                        );
                    }
                    device_strip = device_strip.child(avd_row);
                }
                if let Some(message) = devices["android"]["emulator_hint"].as_str() {
                    device_strip = device_strip.child(hint(message.to_owned(), cx));
                } else if android_devices.is_empty() && android_avds.is_empty() {
                    device_strip = device_strip.child(hint(
                        "Connect an Android phone with USB debugging or create an AVD in Android Studio.",
                        cx,
                    ));
                }
            }
        } else if target == "ios_simulator" {
            has_device_strip = true;
            if devices["ios_simulator"]["available"] == false {
                device_strip = device_strip.child(
                    ember::notice_kind(
                        devices["ios_simulator"]["requirement"].as_str().unwrap_or(
                            "Xcode iOS Simulators require a macOS host (or connect to a remote Mac host).",
                        ),
                        ember::NoticeKind::Info,
                        cx,
                    )
                    .mx_0(),
                );
            } else {
                if let Some(input_hint) = devices["ios_simulator"]["input_hint"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                {
                    device_strip = device_strip.child(hint(input_hint.to_owned(), cx));
                }
                if ios_devices.is_empty() {
                    device_strip = device_strip.child(hint(
                        "No available iOS Simulators found. Install an iOS runtime in Xcode → Settings → Platforms.",
                        cx,
                    ));
                } else {
                    let mut chips = row().flex_wrap().gap(px(space::XS));
                    for (i, sim) in ios_devices.iter().enumerate() {
                        let udid = text(&sim["udid"]);
                        let label = simulator_label(sim, ios_devices);
                        let booted = sim["booted"] == true;
                        let is_booting = live.booting.as_deref() == Some(udid.as_str());
                        if booted {
                            let active = live.device_id.as_deref() == Some(udid.as_str());
                            let select_udid = udid.clone();
                            let stop_udid = udid.clone();
                            chips = chips.child(
                                row()
                                    .gap(px(2.))
                                    .child(
                                        choice_button(("live-ios-dev", i), label, active, cx)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.select_live_device(select_udid.clone(), cx);
                                            })),
                                    )
                                    .child(
                                        icon_button(
                                            ("live-ios-stop", i),
                                            Glyph::Square,
                                            "Shut down simulator",
                                        )
                                        .ghost()
                                        .on_click(
                                            cx.listener(move |v, _, window, cx| {
                                                v.confirm_shutdown_live_device(
                                                    "ios_simulator",
                                                    stop_udid.clone(),
                                                    window, cx,
                                                );
                                            }),
                                        ),
                                    ),
                            );
                        } else {
                            let boot_udid = udid.clone();
                            chips = chips.child(
                                control(
                                    ("live-ios-boot", i),
                                    if is_booting {
                                        format!("Booting {label}…")
                                    } else {
                                        format!("Boot {label}")
                                    },
                                    false,
                                    cx,
                                )
                                .disabled(live.booting.is_some())
                                .on_click(cx.listener(
                                    move |v, _, _, cx| {
                                        v.boot_live_device("ios_simulator", boot_udid.clone(), cx);
                                    },
                                )),
                            );
                        }
                    }
                    device_strip = device_strip.child(chips);
                }
            }
        }

        // Address / Launch bar + quick actions when attached
        let mut quick_bar = column().gap(px(space::XS));
        if let Some(ref sid) = attached_id {
            let active_target = live.session_meta["target"]
                .as_str()
                .unwrap_or(target)
                .to_owned();
            let input_entity = live.address.clone();
            let input_submit = input_entity.clone();
            let submit_target = active_target.clone();
            let click_target = active_target.clone();
            let current_url = live.session_meta["url"].as_str().unwrap_or("").to_owned();
            let reload_url = current_url.clone();

            quick_bar = quick_bar.child(
                row()
                    .gap(px(space::XS))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                                let key = &event.keystroke;
                                if key.key == "enter"
                                    && !key.modifiers.shift
                                    && !key.modifiers.alt
                                    && !input_submit.read(cx).is_composing()
                                {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    let raw = input_submit.read(cx).value().to_string();
                                    if let Some(act) = build_address_action(&submit_target, &raw) {
                                        v.send_live_action(act, cx);
                                    }
                                }
                            }))
                            .child(ember::field(&live.address, cx).small()),
                    )
                    .child(
                        control(
                            "live-address-go",
                            address_button_label(&active_target),
                            false,
                            cx,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let raw = v.computer.live.address.read(cx).value().to_string();
                            if let Some(act) = build_address_action(&click_target, &raw) {
                                v.send_live_action(act, cx);
                            }
                        })),
                    ),
            );

            let mut nav_buttons = row().flex_wrap().gap(px(space::XS));
            match active_target.as_str() {
                "browser" => {
                    nav_buttons = nav_buttons
                        .child(
                            control("live-back", "Back", false, cx).on_click(cx.listener(
                                |v, _, _, cx| {
                                    v.send_live_action(json!({"type": "history_back"}), cx);
                                },
                            )),
                        )
                        .child(
                            control("live-reload", "Reload", false, cx)
                                .disabled(reload_url.is_empty() || reload_url == "about:blank")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if !reload_url.is_empty() && reload_url != "about:blank" {
                                        v.send_live_action(
                                            json!({"type": "visit_url", "url": reload_url}),
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            icon_button("live-scroll-up", Glyph::ArrowUp, "Scroll up").on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.send_live_action(
                                        json!({"type":"scroll","x":500.0,"y":500.0,"delta_x":0.0,"delta_y":-420.0}),
                                        cx,
                                    );
                                }),
                            ),
                        )
                        .child(
                            icon_button("live-scroll-down", Glyph::ArrowDown, "Scroll down")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.send_live_action(
                                        json!({"type":"scroll","x":500.0,"y":500.0,"delta_x":0.0,"delta_y":420.0}),
                                        cx,
                                    );
                                })),
                        );
                }
                "android" => {
                    nav_buttons = nav_buttons
                        .child(control("live-android-back", "Back", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.send_live_action(json!({"type":"keypress","keys":["Back"]}), cx);
                            }),
                        ))
                        .child(control("live-android-home", "Home", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.send_live_action(json!({"type":"keypress","keys":["Home"]}), cx);
                            }),
                        ))
                        .child(
                            control("live-android-recents", "Recents", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.send_live_action(
                                        json!({"type":"keypress","keys":["Recents"]}),
                                        cx,
                                    );
                                }),
                            ),
                        );
                }
                "ios_simulator" => {
                    nav_buttons =
                        nav_buttons
                            .child(control("live-ios-home", "Home", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.send_live_action(
                                        json!({"type":"keypress","keys":["Home"]}),
                                        cx,
                                    );
                                }),
                            ))
                            .child(control("live-ios-back", "Back", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.send_live_action(json!({"type":"history_back"}), cx);
                                }),
                            ));
                }
                _ => {}
            }
            let _ = sid;
            nav_buttons = nav_buttons
                .child(div().flex_1())
                .child(
                    control("live-detach", "Detach", false, cx)
                        .ghost()
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.computer.live.detach();
                            v.computer.live.follow_agent = false;
                            v.sync_computer_stream(cx);
                            cx.notify();
                        })),
                )
                .child(
                    control("live-stop", "Stop", false, cx)
                        .danger()
                        .disabled(live.booting.is_some())
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.stop_live_session(cx);
                        })),
                );
            quick_bar = quick_bar.child(nav_buttons);
        }

        // Main live interactive canvas OR start card
        let viewport_area: AnyElement = if let Some(ref sid) = attached_id {
            let preview_image = self
                .preview
                .as_ref()
                .filter(|(key, _)| key == sid)
                .map(|(_, image)| image.clone());
            let vp = &live.session_meta["viewport"];
            let img_w = vp["width"].as_f64().unwrap_or(1000.) as f32;
            let img_h = vp["height"].as_f64().unwrap_or(1000.) as f32;

            if let Some(image) = preview_image {
                let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
                let prepaint_bounds = bounds.clone();
                let focus = live.focus.clone();
                let down_focus = focus.clone();
                let up_focus = focus.clone();
                let right_focus = focus.clone();
                let scroll_focus = focus.clone();
                let key_focus = focus.clone();

                let coords = move |position: Point<Pixels>| {
                    let b = bounds.get()?;
                    let point = position - b.origin;
                    browser::map_viewport_click(
                        point.x.as_f32(),
                        point.y.as_f32(),
                        b.size.width.as_f32(),
                        b.size.height.as_f32(),
                        img_w,
                        img_h,
                    )
                };
                let up_coords = coords.clone();
                let right_coords = coords.clone();
                let scroll_coords = coords.clone();

                div()
                    .relative()
                    .flex_1()
                    .min_h(px(220.))
                    .w_full()
                    .overflow_hidden()
                    .rounded(px(radius::GROUP))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .cursor_pointer()
                    .track_focus(&focus)
                    .on_children_prepainted(move |children, _, _| {
                        prepaint_bounds.set(children.first().copied())
                    })
                    .child(
                        img(image)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .id("live-sidebar-canvas")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, event: &MouseDownEvent, w, cx| {
                            if let Some((x, y)) = coords(event.position) {
                                down_focus.focus(w, cx);
                                v.computer.live.drag_start = Some((x, y));
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |v, event: &MouseUpEvent, w, cx| {
                            let Some((sx, sy)) = v.computer.live.drag_start.take() else { return };
                            if let Some((ex, ey)) = up_coords(event.position) {
                                up_focus.focus(w, cx);
                                let action = if (ex - sx).hypot(ey - sy) >= 12.0 {
                                        json!({
                                            "type": "left_click_drag",
                                            "start_x": sx,
                                            "start_y": sy,
                                            "end_x": ex,
                                            "end_y": ey,
                                        })
                                } else {
                                    json!({"type": "left_click", "x": ex, "y": ey})
                                };
                                v.send_live_action(action, cx);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |v, event: &MouseUpEvent, w, cx| {
                            if let Some((x, y)) = right_coords(event.position) {
                                right_focus.focus(w, cx);
                                w.prevent_default();
                                cx.stop_propagation();
                                v.send_live_action(
                                    json!({"type": "right_click", "x": x, "y": y}),
                                    cx,
                                );
                            }
                        }),
                    )
                    .on_scroll(cx.listener(move |v, event: &ScrollEvent, w, cx| {
                        if let Some((x, y)) = scroll_coords(event.position) {
                            scroll_focus.focus(w, cx);
                            cx.stop_propagation();
                            let now = Instant::now();
                            if v.computer.live.last_scroll.is_some_and(|last| {
                                now.duration_since(last) < Duration::from_millis(160)
                            }) {
                                return;
                            }
                            v.computer.live.last_scroll = Some(now);
                            let delta = event.delta.pixel_delta(px(40.));
                            v.send_live_action(
                                json!({
                                    "type": "scroll",
                                    "x": x,
                                    "y": y,
                                    "delta_x": -delta.x.as_f32(),
                                    "delta_y": -delta.y.as_f32(),
                                }),
                                cx,
                            );
                        }
                    }))
                    .on_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                        let keystroke = &event.keystroke;
                        let primary = if cfg!(target_os = "macos") {
                            keystroke.modifiers.platform
                        } else {
                            keystroke.modifiers.control
                        };
                        if primary
                            && keystroke.modifiers.shift
                            && keystroke.key.eq_ignore_ascii_case("l")
                        {
                            return;
                        }
                        let Some(action) = browser::viewport_key_action(
                            &keystroke.key,
                            keystroke.key_char.as_deref(),
                            keystroke.modifiers,
                        ) else {
                            return;
                        };
                        key_focus.focus(w, cx);
                        w.prevent_default();
                        cx.stop_propagation();
                        v.send_live_action(action, cx);
                    }))
                    .into_any_element()
            } else {
                column()
                    .flex_1()
                    .min_h(px(220.))
                    .items_center()
                    .justify_center()
                    .gap(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(cx.theme().muted)
                    .when(live.stream_error.is_none(), |c| c.child(ember::spinner(cx)))
                    .child(caption(if live.stream_error.is_some() {
                        format!("{target_label} disconnected")
                    } else { format!("Waiting for {target_label} frame…") }, cx))
                    .child(
                        control("live-capture-now", "Capture frame", false, cx)
                            .on_click(cx.listener(|v, _, _, cx| v.refresh_live_frame(cx))),
                    )
                    .into_any_element()
            }
        } else {
            let can_start = allowed && live.booting.is_none() && match target {
                "browser" => browser_available != Some(false),
                "android" | "ios_simulator" => live.device_id.is_some() && !devices.is_null(),
                "isolated" => isolated_available == Some(true) && local_control,
                _ => false,
            };
            let start_label = match target {
                "android" => "Connect Android Screen",
                "ios_simulator" => "Connect iOS Simulator",
                "isolated" => "Start Isolated Desktop",
                _ => "Start Live Browser",
            };
            let detail = match target {
                _ if !allowed => "Ask the host owner to enable Agent access and Remote Computer Use for your account.",
                "android" | "ios_simulator" if devices.is_null() => "Refresh to discover devices on this host.",
                "android" if android_online == 0 => {
                    "Boot an AVD above or connect an Android device with USB debugging to view and control it live."
                }
                "ios_simulator" if ios_booted == 0 => {
                    "Boot an iOS Simulator above (on macOS or a remote Mac host) to view and drive it live."
                }
                "android" | "ios_simulator" if live.device_id.is_none() => "Select the device you want to control above.",
                "isolated" if isolated_available == Some(false) => {
                    devices["isolated"]["requirement"]
                        .as_str()
                        .unwrap_or("Isolated desktop is unavailable on this host.")
                }
                "browser" if browser_available == Some(false) => {
                    "Install Google Chrome or Chromium to start a live browser."
                }
                _ => "View and click, drag, scroll, or type directly alongside your chat or agent.",
            };
            column()
                .flex_1()
                .min_h(px(220.))
                .items_center()
                .justify_center()
                .p(px(space::MD))
                .gap(px(space::SM))
                .rounded(px(radius::GROUP))
                .bg(cx.theme().muted)
                .child(Icon::new(target_icon).text_color(cx.theme().primary))
                .child(
                    div()
                        .text_size(px(type_scale::HEADING))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(target_label),
                )
                .child(caption(detail, cx))
                .child(
                    control(
                        "live-start-session",
                        if live.loading {
                            "Starting…"
                        } else {
                            start_label
                        },
                        true,
                        cx,
                    )
                    .disabled(live.loading || !can_start)
                    .on_click(cx.listener(|v, _, _, cx| v.start_live_session(cx))),
                )
                .into_any_element()
        };

        let _ = window;
        let side = live.side;
        let full_width = docked_width.is_none();
        let width = docked_width.unwrap_or(live.width);
        let handle_edge = match side {
            LiveSidebarSide::Right => HandleEdge::Leading,
            LiveSidebarSide::Left => HandleEdge::Trailing,
        };
        let handle = (!full_width).then(|| {
            resize_handle("live-sidebar-resize", Axis::Horizontal)
                .inside(handle_edge)
                .role(Role::Slider)
                .aria_label("Resize Live Device & Browser Sidebar")
                .aria_numeric_value(width.as_f32() as f64)
                .on_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                    let key = event.keystroke.key.as_str();
                    let delta = match (key, v.computer.live.side) {
                        ("left", LiveSidebarSide::Right) => LIVE_SIDEBAR_KEY_STEP,
                        ("right", LiveSidebarSide::Right) => -LIVE_SIDEBAR_KEY_STEP,
                        ("left", LiveSidebarSide::Left) => -LIVE_SIDEBAR_KEY_STEP,
                        ("right", LiveSidebarSide::Left) => LIVE_SIDEBAR_KEY_STEP,
                        ("home", _) => {
                            v.computer.live.width = LIVE_SIDEBAR_IDEAL;
                            v.persist_live_sidebar_preferences();
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        _ => return,
                    };
                    let max_w = LiveSidebar::max_width_for_workspace(v.workspace_width(w));
                    v.computer.live.width = px((v.computer.live.width.as_f32() + delta)
                        .clamp(LIVE_SIDEBAR_MIN.as_f32(), max_w.as_f32()));
                    v.persist_live_sidebar_preferences();
                    cx.stop_propagation();
                    cx.notify();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|v, _, _, _| v.persist_live_sidebar_preferences()),
                )
                .on_drag(LiveSidebarDrag, |_, _, _, cx| cx.new(|_| EmptyView))
                .on_click(cx.listener(|v, event: &ClickEvent, _, cx| {
                    if event.click_count() == 2 {
                        v.computer.live.width = LIVE_SIDEBAR_IDEAL;
                        v.persist_live_sidebar_preferences();
                        cx.notify();
                    }
                }))
        });

        let agent_switcher = (!live.agent_sessions.is_empty()).then(|| {
            let mut pills = row()
                .px(px(space::SM))
                .py(px(space::XS))
                .gap(px(space::XS))
                .flex_wrap()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(caption("Agent sessions:", cx));
            for (i, sess) in live.agent_sessions.iter().enumerate() {
                let sid = text(&sess["id"]);
                let active = attached_id.as_deref() == Some(sid.as_str());
                let label = match sess["target"].as_str() {
                    Some("android") => "Android",
                    Some("ios_simulator") => "iOS Sim",
                    Some("isolated") => "Isolated",
                    _ => "Browser",
                };
                let dev = text(&sess["device_id"]);
                let pill_label = if dev.is_empty() {
                    label.to_owned()
                } else {
                    format!("{label} ({})", crate::foundation::short_title(&dev, 14))
                };
                pills = pills.child(
                    choice_button(("live-agent-sess", i), pill_label, active, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.attach_live_session_id(sid.clone(), None, cx);
                        }),
                    ),
                );
            }
            pills
        });

        let device_subtitle = live.session_meta["device_name"]
            .as_str()
            .or_else(|| {
                live.session_meta["url"]
                    .as_str()
                    .filter(|u| !u.is_empty() && *u != "about:blank")
            })
            .map(str::to_owned);

        let panel = column()
            .id("live-device-sidebar")
            .role(Role::Region)
            .aria_label("Live Device & Browser Sidebar")
            .relative()
            .when(full_width, |c| c.w_full())
            .when(!full_width, |c| c.w(width).flex_shrink_0())
            .h_full()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .when(!full_width && side == LiveSidebarSide::Right, |c| {
                c.border_l_1().border_color(cx.theme().border)
            })
            .when(!full_width && side == LiveSidebarSide::Left, |c| {
                c.border_r_1().border_color(cx.theme().border)
            })
            .when(!full_width, |c| {
                c.on_drag_move::<LiveSidebarDrag>(cx.listener(
                    move |v, event: &DragMoveEvent<LiveSidebarDrag>, window, cx| {
                        let desired = match v.computer.live.side {
                            LiveSidebarSide::Right => event.bounds.right() - event.event.position.x,
                            LiveSidebarSide::Left => event.event.position.x - event.bounds.left(),
                        };
                        let max_w =
                            LiveSidebar::max_width_for_workspace(v.workspace_width(window));
                        let clamped = desired.clamp(LIVE_SIDEBAR_MIN, max_w);
                        if v.computer.live.width != clamped {
                            v.computer.live.width = clamped;
                            cx.notify();
                        }
                    },
                ))
            })
            .child(header)
            .child(ember::ellipsis("live-host-label", format!("Host · {host_name}"), cx)
                .px(px(space::SM)).pt(px(space::XS))
                .text_size(px(type_scale::CAPTION)).text_color(cx.theme().muted_foreground))
            .when(!local_chat, |c| c.child(target_tabs))
            .when_some(agent_switcher, |c, bar| c.child(bar))
            .child(
                column()
                    .flex_1()
                    .min_h_0()
                    .p(px(space::SM))
                    .gap(px(space::SM))
                    .when(has_device_strip && !local_chat && allowed && !devices.is_null(), |c| {
                        c.child(
                            div()
                                .id("live-device-strip-scroll")
                                .max_h(px(124.))
                                .overflow_y_scroll()
                                .child(device_strip),
                        )
                    })
                    .when_some(live.error.clone().or_else(|| live.stream_error.clone()), |c, err| {
                        c.child(ember::notice_kind(err, ember::NoticeKind::Warning, cx).mx_0())
                    })
                    .when(attached_id.is_some(), |c| c.child(quick_bar))
                    .child(viewport_area)
                    .when_some(device_subtitle, |c, sub| {
                        c.child(
                            ember::ellipsis("live-sidebar-subtitle", sub, cx)
                                .text_size(px(type_scale::CAPTION))
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .when(attached_id.is_some(), |c| {
                        c.child(hint(
                            SharedString::from(
                                "Click/tap, drag/swipe, scroll, or focus & type directly.",
                            ),
                            cx,
                        ))
                    }),
            )
            .when_some(handle, |c, h| c.child(h));

        if cx.reduce_motion() || full_width {
            panel.into_any_element()
        } else {
            let target_w = width.as_f32();
            panel
                .with_animation(
                    ("live-sidebar-enter", live.open_generation),
                    Animation::new(ember::motion::CHROME_ENTER),
                    move |el, progress| {
                        let ease = 1. - (1. - progress).powi(3);
                        el.w(px(target_w * (0.45 + 0.55 * ease)))
                            .opacity(0.25 + 0.75 * ease)
                    },
                )
                .into_any_element()
        }
    }

    pub(crate) fn live_sidebar_toolbar_button(&self, cx: &Context<Self>) -> AnyElement {
        let open = self.computer.live.open;
        let active = self.computer.live.is_active();
        crate::ember::button("live-sidebar-toggle")
            .custom(crate::ember::ghost_variant(open, cx))
            .h(px(crate::CONTROL_HEIGHT))
            .px(px(space::SM))
            .rounded(px(radius::CONTROL))
            .accessibility_label("Live Device & Browser Sidebar")
            .tooltip(format!(
                "Live Device & Browser Sidebar ({})",
                ember::shortcut_label("l", true)
            ))
            .child(
                row()
                    .gap(px(5.))
                    .items_center()
                    .child(Icon::new(Glyph::Monitor).with_size(px(15.)).text_color(
                        if open || active {
                            cx.theme().primary
                        } else {
                            cx.theme().foreground
                        },
                    ))
                    .when(active, |r| {
                        r.child(div().size(px(6.)).rounded_full().bg(cx.theme().success))
                    }),
            )
            .on_click(cx.listener(|v, _, w, cx| v.toggle_live_sidebar(w, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LIVE_SIDEBAR_MAX, LIVE_SIDEBAR_MIN, LiveSidebar, LiveSidebarSide, build_address_action, selected_device,
    };
    use gpui_kit::px;
    use serde_json::json;

    #[test]
    fn an_online_avd_appears_as_one_named_connection() {
        let android = json!({
            "avds": ["Work_Pixel", "Test_Pixel"],
            "devices": [
                {"online":true,"avd_name":"Work_Pixel","model":"sdk_gphone","serial":"emulator-5556"},
                {"online":true,"model":"Pixel_9","serial":"usb"},
            ]
        });
        let devices = &android["devices"];
        assert_eq!(super::android_label(&devices[0]), "Work_Pixel (emulator-5556)");
        assert_eq!(super::android_label(&devices[1]), "Pixel 9 (usb)");
        assert_eq!(super::stopped_avds(&android), vec![&android["avds"][1]]);
    }

    #[test]
    fn simulator_choices_distinguish_runtimes_and_clones() {
        let devices = [
            json!({"name":"Phone","runtime":"iOS 18.2","udid":"12345678-1234"}),
            json!({"name":"Phone","runtime":"iOS 18.2","udid":"12345679-5678"}),
            json!({"name":"Phone","runtime":"iOS 18.3","udid":"11111111-1234"}),
        ];
        assert_eq!(super::simulator_label(&devices[0], &devices), "Phone · iOS 18.2 · 12345678");
        assert_eq!(super::simulator_label(&devices[1], &devices), "Phone · iOS 18.2 · 12345679");
        assert_eq!(super::simulator_label(&devices[2], &devices), "Phone · iOS 18.3");
    }

    #[test]
    fn discovery_never_guesses_between_devices_or_replaces_a_disconnected_selection() {
        let devices = json!({
            "android":{"devices":[{"serial":"a","online":true}, {"serial":"b","online":true}]},
            "ios_simulator":{"devices":[{"udid":"old","booted":false}, {"udid":"sim","booted":true}]}
        });
        assert_eq!(selected_device(&devices, "android", None), None);
        assert_eq!(selected_device(&devices, "android", Some("b")).as_deref(), Some("b"));
        assert_eq!(selected_device(&devices, "ios_simulator", Some("old")), None);
        assert_eq!(selected_device(&devices, "ios_simulator", None).as_deref(), Some("sim"));
        assert_eq!(selected_device(&devices, "browser", Some("b")), None);
    }

    #[test]
    fn address_bar_builds_target_appropriate_actions() {
        assert_eq!(
            build_address_action("browser", "example.com"),
            Some(json!({"type": "visit_url", "url": "https://example.com"}))
        );
        assert_eq!(
            build_address_action("browser", "https://brazier.ai/docs"),
            Some(json!({"type": "visit_url", "url": "https://brazier.ai/docs"}))
        );
        assert_eq!(
            build_address_action("android", "com.android.settings"),
            Some(json!({"type": "launch_app", "command": "com.android.settings"}))
        );
        assert_eq!(
            build_address_action("android", "https://example.com"),
            Some(json!({"type": "visit_url", "url": "https://example.com"}))
        );
        assert_eq!(
            build_address_action("ios_simulator", "com.apple.Preferences"),
            Some(json!({"type": "launch_app", "command": "com.apple.Preferences"}))
        );
        assert_eq!(
            build_address_action("isolated", "kcalc"),
            Some(json!({"type": "launch_app", "command": "kcalc"}))
        );
        assert_eq!(build_address_action("browser", "   "), None);
    }

    #[test]
    fn clamp_width_and_dock_side_respect_workspace_bounds() {
        assert_eq!(LiveSidebar::clamp_width(px(100.)), LIVE_SIDEBAR_MIN);
        assert_eq!(LiveSidebar::clamp_width(px(500.)), px(500.));
        assert_eq!(LiveSidebar::clamp_width(px(999.)), LIVE_SIDEBAR_MAX);
        // Workspace of 1000px leaves 440px beside MIN_WORKSPACE (560px).
        assert_eq!(LiveSidebar::max_width_for_workspace(px(1000.)), px(440.));
        assert_eq!(LiveSidebarSide::parse("left"), LiveSidebarSide::Left);
        assert_eq!(LiveSidebarSide::parse("right"), LiveSidebarSide::Right);
        assert_eq!(LiveSidebarSide::Right.flipped(), LiveSidebarSide::Left);
    }
}
