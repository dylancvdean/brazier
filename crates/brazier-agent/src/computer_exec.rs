//! Execution broker for Computer Use actions.
//!
//! The broker is the single writer for action records.  Renderer clients may
//! append conversational/model steps, but must not append a second tool step
//! after calling [`ComputerBroker::execute`].

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use brazier_protocol::computer_types::{
    ComputerAction, ComputerActionResult, ComputerActionStatus, ComputerPermissionMode,
    ComputerSession, ComputerStep, ComputerTarget, ComputerViewport, OsPermissionStatus,
};
use brazier_protocol::execution_location::ExecutionLocation;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

use crate::{
    computer_browser::{ActionCancel, BrowserSessionRegistry, SharedBrowserRegistry},
    computer_desktop::{self, desktop_permitted},
    computer_isolated::IsolatedDesktop,
    computer_policy::{self, ComputerPolicyDecision, ComputerPolicyRequest},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerExecRequest {
    pub session_id: String,
    pub action: ComputerAction,
    #[serde(default)]
    pub approval_id: Option<String>,
    /// Optional per-request settle delay, overriding the broker default. The
    /// renderer sends a short one for direct user input so the viewport
    /// responds almost immediately, then the live stream delivers the fully
    /// settled frame.
    #[serde(default)]
    pub settle_delay_ms: Option<u64>,
    /// Direct interactive input from the user clicking, scrolling, or typing
    /// inside the live viewport. On non-Desktop targets this bypasses model
    /// approval prompts (while still honoring hard policy refusals) and records
    /// the step with role `"user_input"` so it never consumes model step budget.
    #[serde(default)]
    pub user_initiated: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingComputerApproval {
    pub id: String,
    pub session_id: String,
    pub action: ComputerAction,
    pub created_at: String,
    /// Snapshot retained even if this daemon is later renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_location: Option<ExecutionLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<String>,
}

struct LiveSession {
    record: ComputerSession,
    browser_id: Option<String>,
    /// Started by the first action that needs it.
    isolated: Option<Arc<IsolatedDesktop>>,
    steps: Vec<ComputerStep>,
    /// Durable approval audit records. The historical field name is retained
    /// in the on-disk format; decided entries remain here and cannot be reused.
    pending: HashMap<String, PendingComputerApproval>,
    /// Serializes an individual browser/desktop session without blocking any
    /// other session while Chromium waits or performs input.
    action_gate: Arc<Mutex<()>>,
    /// Ephemeral, fail-closed authority established only after the desktop app
    /// has a visible native safety overlay and a working Esc watcher.
    desktop_authorized: bool,
    /// Esc/stop sets the flag and notifies waiters so in-flight Wait/settle
    /// delays abort instead of continuing after authority is revoked.
    cancel: Arc<ActionCancel>,
}

#[derive(Serialize, Deserialize)]
struct PersistedState {
    version: u32,
    sessions: Vec<PersistedSession>,
}
#[derive(Serialize, Deserialize)]
struct PersistedSession {
    #[serde(default)]
    stopped: bool,
    record: ComputerSession,
    steps: Vec<ComputerStep>,
    pending: HashMap<String, PendingComputerApproval>,
}

type Screencast = tokio::sync::watch::Sender<Option<String>>;

pub struct ComputerBroker {
    browsers: SharedBrowserRegistry,
    sessions: Arc<Mutex<HashMap<String, LiveSession>>>,
    /// Live frames keyed by session id. Every SSE subscriber shares one
    /// Chromium screencast or adaptive device capture loop per session.
    screencasts: Arc<Mutex<HashMap<String, Screencast>>>,
    /// Serializes starting a screencast so concurrent subscribers cannot begin
    /// a second relay (double-acking) for the same browser or device.
    screencast_start: Arc<Mutex<()>>,
    approvals_changed: Arc<Notify>,
    persist_path: Option<PathBuf>,
    /// Serializes durable snapshots. State is copied while this is held, then
    /// written after releasing the session mutex; snapshots cannot regress.
    persistence: Mutex<()>,
    action_settle_delay_ms: AtomicU64,
    execution_location: ExecutionLocation,
}

pub const DEFAULT_ACTION_SETTLE_DELAY_MS: u64 = 750;
pub const MAX_ACTION_SETTLE_DELAY_MS: u64 = 10_000;

impl ComputerBroker {
    /// Ephemeral broker intended for unit tests. Daemon code must use
    /// [`Self::open_at`] with its stable identity so task state survives
    /// restart and every approval names the correct host.
    pub fn new() -> Self {
        Self::new_at(ExecutionLocation::daemon(
            "ephemeral-daemon",
            "Brazier daemon",
        ))
    }

    pub fn new_at(execution_location: ExecutionLocation) -> Self {
        Self::from_sessions(None, HashMap::new(), execution_location)
    }

    /// Restore computer sessions, steps, memories, and approvals from an
    /// atomically-written local file. Browser processes are intentionally not
    /// restored: a later action starts a fresh isolated Chromium process.
    pub async fn open_at(
        path: impl AsRef<Path>,
        execution_location: ExecutionLocation,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let sessions = match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let state: PersistedState =
                    serde_json::from_slice(&bytes).context("decode computer session store")?;
                if state.version != 1 {
                    bail!(
                        "unsupported computer session store version {}",
                        state.version
                    );
                }
                state
                    .sessions
                    .into_iter()
                    .map(|mut item| {
                        // A process cannot still be executing after daemon restart,
                        // and any pending approvals from before restart are stale.
                        item.record.running = false;
                        let cancel = Arc::new(ActionCancel::new());
                        if item.stopped {
                            cancel.trip();
                        }
                        item.pending.retain(|_, approval| {
                            approval.approved == Some(false) || approval.consumed_at.is_some()
                        });
                        (
                            item.record.id.clone(),
                            LiveSession {
                                record: item.record,
                                browser_id: None,
                                isolated: None,
                                steps: item.steps,
                                pending: item.pending,
                                action_gate: Arc::new(Mutex::new(())),
                                desktop_authorized: false,
                                cancel,
                            },
                        )
                    })
                    .collect()
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => return Err(error).context("read computer session store"),
        };
        Ok(Self::from_sessions(
            Some(path),
            sessions,
            execution_location,
        ))
    }

    fn from_sessions(
        persist_path: Option<PathBuf>,
        sessions: HashMap<String, LiveSession>,
        execution_location: ExecutionLocation,
    ) -> Self {
        Self {
            browsers: Arc::new(BrowserSessionRegistry::new()),
            sessions: Arc::new(Mutex::new(sessions)),
            screencasts: Arc::new(Mutex::new(HashMap::new())),
            screencast_start: Arc::new(Mutex::new(())),
            approvals_changed: Arc::new(Notify::new()),
            persist_path,
            persistence: Mutex::new(()),
            action_settle_delay_ms: AtomicU64::new(DEFAULT_ACTION_SETTLE_DELAY_MS),
            execution_location,
        }
    }
    pub fn action_settle_delay_ms(&self) -> u64 {
        self.action_settle_delay_ms.load(Ordering::Relaxed)
    }

    pub fn set_action_settle_delay_ms(&self, milliseconds: u64) {
        self.action_settle_delay_ms.store(
            milliseconds.min(MAX_ACTION_SETTLE_DELAY_MS),
            Ordering::Relaxed,
        );
    }
    pub fn os_permissions(&self) -> OsPermissionStatus {
        computer_desktop::probe_os_permissions()
    }

    pub async fn request_os_permissions(&self) -> Result<OsPermissionStatus> {
        computer_desktop::request_os_permissions()
            .await
            .map_err(anyhow::Error::msg)
    }

    async fn persist(&self) -> Result<()> {
        let Some(path) = &self.persist_path else {
            return Ok(());
        };
        let _write = self.persistence.lock().await;
        let state = {
            let sessions = self.sessions.lock().await;
            PersistedState {
                version: 1,
                sessions: sessions
                    .values()
                    .map(|session| PersistedSession {
                        stopped: session.cancel.is_cancelled(),
                        record: session.record.clone(),
                        steps: session.steps.clone(),
                        pending: session.pending.clone(),
                    })
                    .collect(),
            }
        };
        let bytes = serde_json::to_vec(&state).context("encode computer session store")?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .context("create computer session store directory")?;
        }
        let temporary = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .await
            .context("write computer session store")?;
        use tokio::io::AsyncWriteExt as _;
        file.write_all(&bytes)
            .await
            .context("write computer session store")?;
        file.flush().await.context("write computer session store")?;
        file.sync_all()
            .await
            .context("sync computer session store")?;
        drop(file);
        tokio::fs::rename(&temporary, path)
            .await
            .context("commit computer session store")?;
        Ok(())
    }

    /// Close Chromium pipes before the daemon waits for blocking reader tasks,
    /// end isolated desktops, and shut down Android emulators this daemon booted.
    pub async fn close_browsers(&self) {
        let (ids, desktops): (Vec<_>, Vec<_>) = {
            let mut sessions = self.sessions.lock().await;
            (
                sessions
                    .values_mut()
                    .filter_map(|s| {
                        s.cancel.trip();
                        s.browser_id.take()
                    })
                    .collect(),
                sessions
                    .values_mut()
                    .filter_map(|s| s.isolated.take())
                    .collect(),
            )
        };
        self.screencasts.lock().await.clear();
        futures::future::join_all(desktops.iter().map(|desktop| desktop.stop())).await;
        for id in ids {
            self.browsers.close(&id).await;
        }
        crate::computer_android::shutdown_owned_emulators().await;
    }

    pub async fn list_sessions(&self) -> Vec<ComputerSession> {
        let sessions = self.sessions.lock().await;
        let mut out: Vec<_> = sessions.values().map(|s| s.record.clone()).collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        out
    }
    /// Stopped sessions remain in history, but must not be reused for live
    /// input, including by the next computer_use call in the same agent task.
    pub(crate) async fn active_sessions_for(&self, owner: &str) -> Vec<ComputerSession> {
        let mut sessions: Vec<_> = self
            .sessions
            .lock()
            .await
            .values()
            .filter(|s| s.record.owner_client_id == owner && !s.cancel.is_cancelled())
            .map(|s| s.record.clone())
            .collect();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions
    }

    /// After a device has shut down, its serial may subsequently identify a
    /// different emulator. End every live capture and retire pending input.
    pub async fn device_stopped(&self, target: ComputerTarget, id: &str) {
        let affected: Vec<_> = self
            .sessions
            .lock()
            .await
            .values()
            .filter(|s| {
                !s.cancel.is_cancelled()
                    && s.record.target == target
                    && s.record.device_id.as_deref() == Some(id.trim())
            })
            .map(|s| s.record.id.clone())
            .collect();
        for session_id in affected {
            let _ = self.stop(&session_id).await;
        }
    }

    pub async fn get_session(&self, id: &str) -> Result<ComputerSession> {
        self.sessions
            .lock()
            .await
            .get(id)
            .map(|s| s.record.clone())
            .with_context(|| format!("unknown computer session {id}"))
    }

    /// Update mutable session settings. The permission mode is changeable on a
    /// live session so the user can tighten or relax how future actions are
    /// judged without abandoning the current task; the target is not.
    pub async fn update_session(
        &self,
        id: &str,
        permission_mode: ComputerPermissionMode,
    ) -> Result<ComputerSession> {
        let record = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(id)
                .with_context(|| format!("unknown computer session {id}"))?;
            session.record.permission_mode = permission_mode;
            session.record.updated_at = now_stamp();
            session.record.clone()
        };
        self.persist().await?;
        Ok(record)
    }

    pub async fn create_session(
        &self,
        title: Option<String>,
        target: ComputerTarget,
        model_id: Option<String>,
        permission_mode: ComputerPermissionMode,
        viewport: Option<ComputerViewport>,
    ) -> Result<ComputerSession> {
        self.create_session_owned(title, target, model_id, permission_mode, viewport, "owner")
            .await
    }

    pub async fn create_session_owned(
        &self,
        title: Option<String>,
        target: ComputerTarget,
        model_id: Option<String>,
        permission_mode: ComputerPermissionMode,
        viewport: Option<ComputerViewport>,
        owner_client_id: &str,
    ) -> Result<ComputerSession> {
        self.create_session_for_device(
            title,
            target,
            model_id,
            permission_mode,
            viewport,
            owner_client_id,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_session_for_device(
        &self,
        title: Option<String>,
        target: ComputerTarget,
        model_id: Option<String>,
        permission_mode: ComputerPermissionMode,
        viewport: Option<ComputerViewport>,
        owner_client_id: &str,
        device_id: Option<String>,
    ) -> Result<ComputerSession> {
        anyhow::ensure!(
            !owner_client_id.trim().is_empty(),
            "computer session owner is required"
        );
        let mut viewport = viewport.unwrap_or_default();
        let mut browser_id = None;
        let mut url = None;
        let mut title_page = None;
        let mut resolved_device_id = None;
        let mut resolved_device_name = None;

        match target {
            ComputerTarget::Browser => {
                let opened = self.browsers.open(viewport.clone()).await?;
                let (_, page_url, page_title) = self.browsers.snapshot(&opened).await?;
                browser_id = Some(opened);
                url = page_url;
                title_page = page_title;
            }
            ComputerTarget::Android => {
                let device = crate::computer_android::resolve_device(device_id.as_deref()).await?;
                // A guessed viewport can send the very first tap to the wrong
                // place. Fail here with the capture error instead of a blank view.
                (_, viewport) = crate::computer_android::capture_png(&device.serial).await?;
                let display = device.display_name();
                resolved_device_id = Some(device.serial);
                resolved_device_name = Some(display.clone());
                title_page = Some(display);
            }
            ComputerTarget::IosSimulator => {
                let device = crate::computer_ios::resolve_device(device_id.as_deref()).await?;
                (_, viewport) = crate::computer_ios::capture_png(&device.udid).await?;
                let display = device.display_name();
                resolved_device_id = Some(device.udid);
                resolved_device_name = Some(display.clone());
                title_page = Some(display);
            }
            ComputerTarget::Desktop | ComputerTarget::Isolated => {}
        }

        let default_title = match target {
            ComputerTarget::Android => format!(
                "Android · {}",
                resolved_device_name.as_deref().unwrap_or("Device")
            ),
            ComputerTarget::IosSimulator => format!(
                "iOS · {}",
                resolved_device_name.as_deref().unwrap_or("Simulator")
            ),
            ComputerTarget::Isolated => "Isolated desktop".into(),
            ComputerTarget::Browser | ComputerTarget::Desktop => "Computer task".into(),
        };
        let now = now_stamp();
        let id = Uuid::new_v4().to_string();
        let record = ComputerSession {
            id: id.clone(),
            owner_client_id: owner_client_id.to_owned(),
            title: title.unwrap_or(default_title),
            target,
            model_id,
            permission_mode,
            viewport,
            created_at: now.clone(),
            updated_at: now,
            url,
            title_page,
            device_id: resolved_device_id,
            device_name: resolved_device_name,
            running: false,
            memories: Vec::new(),
        };
        self.sessions.lock().await.insert(
            id,
            LiveSession {
                record: record.clone(),
                browser_id,
                isolated: None,
                steps: Vec::new(),
                pending: HashMap::new(),
                action_gate: Arc::new(Mutex::new(())),
                desktop_authorized: false,
                cancel: Arc::new(ActionCancel::new()),
            },
        );
        self.persist().await?;
        Ok(record)
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        let session = self
            .sessions
            .lock()
            .await
            .remove(id)
            .with_context(|| format!("unknown computer session {id}"))?;
        if let Some(browser_id) = session.browser_id {
            self.browsers.close(&browser_id).await;
        }
        session.cancel.trip();
        if let Some(desktop) = session.isolated {
            desktop.stop().await;
        }
        self.screencasts.lock().await.remove(id);
        self.persist().await
    }

    /// Subscribe to a session's live screencast frames (base64 JPEG for browser
    /// sessions, base64 PNG for Android, iOS Simulator, and isolated desktops).
    /// Starts the relay on first use and fans every subscriber out from one
    /// capture loop per session.
    pub async fn subscribe_screencast(
        &self,
        session_id: &str,
    ) -> Result<tokio::sync::watch::Receiver<Option<String>>> {
        enum PollSource {
            Android(String),
            IosSimulator(String),
            Isolated(Arc<IsolatedDesktop>, ComputerViewport),
        }

        let _start = self.screencast_start.lock().await;
        let (target, device_id, viewport, cancel, gate) = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            anyhow::ensure!(
                !session.cancel.is_cancelled(),
                "Session stopped. Send a new task to continue."
            );
            (
                session.record.target,
                session.record.device_id.clone(),
                session.record.viewport.clone(),
                Arc::clone(&session.cancel),
                Arc::clone(&session.action_gate),
            )
        };

        if let Some(tx) = self.screencasts.lock().await.get(session_id) {
            let mut rx = tx.subscribe();
            // A static page can send a single frame. Give new viewers the
            // latest one immediately, with no gap between cache and stream.
            rx.mark_changed();
            return Ok(rx);
        }
        // Only the most recent frame matters. A lagging client should never
        // retain a queue of multi-megabyte PNGs or replay an old screen.
        let (frames, rx) = tokio::sync::watch::channel(None);

        match target {
            ComputerTarget::Browser => {
                let browser_id = self.ensure_browser(session_id).await?;
                let mut relay = self
                    .browsers
                    .start_screencast(&browser_id, frames.clone())
                    .await?;
                let tx = frames.clone();
                let browsers = self.browsers.clone();
                let screencasts = self.screencasts.clone();
                let start = self.screencast_start.clone();
                let sid = session_id.to_owned();
                tokio::spawn(async move {
                    loop {
                        let ended = tokio::select! {
                            _ = tx.closed() => false,
                            _ = &mut relay => true,
                        };
                        // A subscriber may have returned while we waited for
                        // the lock. Never stop a replacement relay.
                        let _start = start.lock().await;
                        let mut map = screencasts.lock().await;
                        if map
                            .get(&sid)
                            .is_none_or(|current| !current.same_channel(&tx))
                        {
                            relay.abort();
                            break;
                        }
                        if !ended && tx.receiver_count() > 0 {
                            continue;
                        }
                        map.remove(&sid);
                        drop(map);
                        relay.abort();
                        let _ = browsers.stop_screencast(&browser_id).await;
                        break;
                    }
                });
            }
            ComputerTarget::Android | ComputerTarget::IosSimulator | ComputerTarget::Isolated => {
                let source = match target {
                    ComputerTarget::Android => {
                        let serial = match device_id {
                            Some(serial) => serial,
                            None => crate::computer_android::resolve_device(None).await?.serial,
                        };
                        PollSource::Android(serial)
                    }
                    ComputerTarget::IosSimulator => {
                        let udid = match device_id {
                            Some(udid) => udid,
                            None => crate::computer_ios::resolve_device(None).await?.udid,
                        };
                        PollSource::IosSimulator(udid)
                    }
                    ComputerTarget::Isolated => {
                        let desktop = self.ensure_isolated(session_id).await?;
                        PollSource::Isolated(desktop, viewport)
                    }
                    _ => unreachable!(),
                };
                let screencasts = Arc::clone(&self.screencasts);
                let sessions = Arc::clone(&self.sessions);
                let sid = session_id.to_owned();
                let tx = frames.clone();
                tokio::spawn(async move {
                    use base64::{Engine as _, engine::general_purpose::STANDARD};
                    use std::{
                        collections::hash_map::DefaultHasher,
                        hash::{Hash, Hasher},
                        time::Duration,
                    };
                    let mut last_hash: Option<u64> = None;
                    let mut idle_ticks: u32 = 0;
                    let mut consecutive_errors: u32 = 0;
                    loop {
                        if cancel.is_cancelled() || tx.receiver_count() == 0 {
                            break;
                        }
                        let captured: Result<Vec<u8>> = match &source {
                            PollSource::Android(_) | PollSource::IosSimulator(_) => {
                                let _g = gate.lock().await;
                                if cancel.is_cancelled() || tx.receiver_count() == 0 {
                                    break;
                                }
                                let frame = match &source {
                                    PollSource::Android(serial) => {
                                        crate::computer_android::capture_png(serial).await
                                    }
                                    PollSource::IosSimulator(udid) => {
                                        crate::computer_ios::capture_png(udid).await
                                    }
                                    PollSource::Isolated(..) => unreachable!(),
                                };
                                if let Ok((_, viewport)) = &frame
                                    && let Some(session) = sessions.lock().await.get_mut(&sid)
                                {
                                    // Keep the next normalized tap aligned with rotations
                                    // seen on the stream, even with no intervening action.
                                    session.record.viewport = viewport.clone();
                                }
                                frame.map(|(png, _)| png)
                            }
                            PollSource::Isolated(desktop, vp) => {
                                if !desktop.is_alive().await {
                                    Err(anyhow::anyhow!("isolated desktop stopped"))
                                } else {
                                    let _g = gate.lock().await;
                                    let res = desktop
                                        .execute(
                                            &ComputerAction::Screenshot,
                                            vp,
                                            0,
                                            Some(cancel.as_ref()),
                                        )
                                        .await;
                                    match res.screenshot_base64 {
                                        Some(b64) => {
                                            STANDARD.decode(b64).context("decode isolated frame")
                                        }
                                        None => {
                                            Err(anyhow::anyhow!(res.message.unwrap_or_else(|| {
                                                "isolated desktop capture failed".into()
                                            })))
                                        }
                                    }
                                }
                            }
                        };
                        if cancel.is_cancelled() || tx.receiver_count() == 0 {
                            break;
                        }
                        match captured {
                            Ok(png) => {
                                consecutive_errors = 0;
                                let mut hasher = DefaultHasher::new();
                                png.hash(&mut hasher);
                                let hash = hasher.finish();
                                if last_hash != Some(hash) {
                                    last_hash = Some(hash);
                                    idle_ticks = 0;
                                    let _ = tx.send(Some(STANDARD.encode(&png)));
                                } else {
                                    idle_ticks = idle_ticks.saturating_add(1);
                                }
                            }
                            Err(_) => {
                                consecutive_errors = consecutive_errors.saturating_add(1);
                                if consecutive_errors >= 8 {
                                    break;
                                }
                            }
                        }
                        if cancel.is_cancelled() || tx.receiver_count() == 0 {
                            break;
                        }
                        let delay_ms = if consecutive_errors > 0 {
                            1_000
                        } else if idle_ticks < 6 {
                            350
                        } else {
                            850
                        };
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    let mut map = screencasts.lock().await;
                    if map
                        .get(&sid)
                        .is_some_and(|existing| existing.same_channel(&tx))
                    {
                        map.remove(&sid);
                    }
                });
            }
            ComputerTarget::Desktop => {
                bail!("Live screencast is not available for host desktop sessions.");
            }
        }

        self.screencasts
            .lock()
            .await
            .insert(session_id.to_owned(), frames);
        Ok(rx)
    }
    pub async fn list_steps(&self, id: &str) -> Result<Vec<ComputerStep>> {
        let sessions = self.sessions.lock().await;
        let session = sessions
            .get(id)
            .with_context(|| format!("unknown computer session {id}"))?;
        let mut steps = session.steps.clone();
        for step in &mut steps {
            if let Some(result) = &mut step.result
                && result.status == ComputerActionStatus::NeedsApproval
                && result
                    .approval_id
                    .as_ref()
                    .is_none_or(|id| session.pending.get(id).is_none_or(approval_is_expired))
            {
                let message = "This approval expired or was cancelled.";
                result.status = ComputerActionStatus::Refused;
                result.needs_approval = false;
                result.message = Some(message.into());
                step.content = message.into();
            }
        }
        Ok(steps)
    }

    /// Replace or edit the session's remembered facts (the `memorize` action
    /// appends to the same list).
    pub async fn set_memories(
        &self,
        session_id: &str,
        memories: Vec<String>,
    ) -> Result<Vec<String>> {
        let cleaned: Vec<String> = memories
            .into_iter()
            .map(|fact| fact.trim().to_owned())
            .filter(|fact| !fact.is_empty())
            .fold(Vec::new(), |mut acc, fact| {
                if !acc.contains(&fact) && acc.len() < 200 {
                    acc.push(fact);
                }
                acc
            });
        {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            session.record.memories = cleaned.clone();
            session.record.updated_at = now_stamp();
        }
        self.persist().await?;
        Ok(cleaned)
    }

    pub async fn add_memory(&self, session_id: &str, fact: &str) -> Result<Vec<String>> {
        let fact = fact.trim();
        anyhow::ensure!(!fact.is_empty(), "memory fact must not be empty");
        let mut sessions = self.sessions.lock().await;
        let session = sessions
            .get_mut(session_id)
            .with_context(|| format!("unknown computer session {session_id}"))?;
        if !session
            .record
            .memories
            .iter()
            .any(|existing| existing == fact)
        {
            anyhow::ensure!(
                session.record.memories.len() < 200,
                "session memory limit reached (200 entries)"
            );
            session.record.memories.push(fact.to_owned());
        }
        session.record.updated_at = now_stamp();
        let memories = session.record.memories.clone();
        drop(sessions);
        self.persist().await?;
        Ok(memories)
    }

    /// Only narrative/user/model steps should use this. Tool results are
    /// recorded by `execute`, including denied and refused actions.
    pub async fn append_step(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        thought: Option<String>,
        action: Option<ComputerAction>,
        result: Option<ComputerActionResult>,
    ) -> Result<ComputerStep> {
        if role == "tool" || action.is_some() || result.is_some() {
            bail!(
                "tool/action steps are recorded by the computer broker; append only narrative steps"
            );
        }
        let step = ComputerStep {
            id: Uuid::new_v4().to_string(),
            session_id: session_id.to_owned(),
            role: role.to_owned(),
            content: content.to_owned(),
            thought,
            action: None,
            result: None,
            created_at: now_stamp(),
        };
        {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            if role == "user" {
                session.cancel.reset();
            }
            session.record.updated_at = step.created_at.clone();
            session.steps.push(step.clone());
        }
        self.persist().await?;
        Ok(step)
    }

    async fn action_gate(&self, session_id: &str) -> Result<Arc<Mutex<()>>> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .map(|s| Arc::clone(&s.action_gate))
            .with_context(|| format!("unknown computer session {session_id}"))
    }
    async fn clear_dead_browser(&self, session_id: &str, browser_id: &str) {
        self.browsers.close(browser_id).await;
        self.screencasts.lock().await.remove(session_id);
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get_mut(session_id)
            && session.browser_id.as_deref() == Some(browser_id)
        {
            session.browser_id = None;
        }
    }

    async fn ensure_browser(&self, session_id: &str) -> Result<String> {
        let current = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(session_id)
                .context("Unknown browser session")?;
            anyhow::ensure!(
                session.record.target == ComputerTarget::Browser,
                "This session has no browser."
            );
            anyhow::ensure!(
                !session.cancel.is_cancelled(),
                "Session stopped. Send a new task to continue."
            );
            session.browser_id.clone()
        };
        if let Some(id) = current {
            if self.browsers.is_alive(&id).await {
                return Ok(id);
            }
            self.clear_dead_browser(session_id, &id).await;
        }
        let viewport = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .with_context(|| format!("unknown computer session {session_id}"))?
            .record
            .viewport
            .clone();
        let id = self.browsers.open(viewport).await?;
        let mut sessions = self.sessions.lock().await;
        let Some(session) = sessions.get_mut(session_id) else {
            drop(sessions);
            self.browsers.close(&id).await;
            bail!("session disappeared while starting browser");
        };
        if session.cancel.is_cancelled() {
            drop(sessions);
            self.browsers.close(&id).await;
            bail!("Session stopped while starting browser");
        }
        if let Some(existing) = session.browser_id.clone() {
            drop(sessions);
            self.browsers.close(&id).await;
            return Ok(existing);
        }
        session.browser_id = Some(id.clone());
        Ok(id)
    }

    async fn ensure_isolated(&self, session_id: &str) -> Result<Arc<IsolatedDesktop>> {
        let (current, viewport) = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            (session.isolated.clone(), session.record.viewport.clone())
        };
        if let Some(desktop) = current {
            if desktop.is_alive().await {
                return Ok(desktop);
            }
            desktop.stop().await;
        }
        let desktop = Arc::new(
            IsolatedDesktop::start(&viewport)
                .await
                .map_err(anyhow::Error::msg)?,
        );
        {
            // The session may have been stopped or deleted meanwhile, and then
            // nothing else would end this desktop.
            let mut sessions = self.sessions.lock().await;
            if let Some(session) = sessions.get_mut(session_id)
                && !session.cancel.is_cancelled()
            {
                session.isolated = Some(desktop.clone());
                return Ok(desktop);
            }
        }
        desktop.stop().await;
        bail!("Session stopped while starting the isolated desktop")
    }

    fn refusal(reason: impl Into<String>) -> ComputerActionResult {
        ComputerActionResult {
            status: ComputerActionStatus::Refused,
            message: Some(reason.into()),
            screenshot_base64: None,
            mime_type: None,
            viewport: None,
            url: None,
            title: None,
            needs_approval: false,
            approval_id: None,
            execution_location: None,
            decided_by_client_id: None,
        }
    }

    fn located_result(&self, mut result: ComputerActionResult) -> ComputerActionResult {
        result.execution_location = Some(self.execution_location.clone());
        result
    }
    async fn record(
        &self,
        session_id: &str,
        action: ComputerAction,
        result: ComputerActionResult,
    ) -> Result<()> {
        self.record_with_role(session_id, "tool", action, result)
            .await
    }

    async fn record_with_role(
        &self,
        session_id: &str,
        role: &str,
        action: ComputerAction,
        result: ComputerActionResult,
    ) -> Result<()> {
        {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            if let Some(url) = &result.url {
                session.record.url = Some(url.clone());
            }
            if let Some(title) = &result.title {
                session.record.title_page = Some(title.clone());
            }
            if let Some(viewport) = &result.viewport {
                session.record.viewport = viewport.clone();
            }
            if let ComputerAction::Memorize { fact } = &action
                && !session.record.memories.contains(fact)
            {
                session.record.memories.push(fact.clone());
            }
            session.record.running = false;
            session.record.updated_at = now_stamp();
            session.steps.push(ComputerStep {
                id: Uuid::new_v4().to_string(),
                session_id: session_id.to_owned(),
                role: role.to_owned(),
                content: result
                    .message
                    .clone()
                    .unwrap_or_else(|| action.kind().into()),
                thought: None,
                action: Some(action),
                result: Some(result),
                created_at: session.record.updated_at.clone(),
            });
        }
        self.persist().await
    }

    pub async fn execute(&self, request: ComputerExecRequest) -> Result<ComputerActionResult> {
        let gate = self.action_gate(&request.session_id).await?;
        let _gate = gate.lock().await;
        let (target, mode, viewport, desktop_authorized, device_id) = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(&request.session_id)
                .with_context(|| format!("unknown computer session {}", request.session_id))?;
            if session.cancel.is_cancelled() {
                return Ok(self.located_result(Self::refusal("Computer Use was stopped.")));
            }
            (
                session.record.target,
                session.record.permission_mode,
                session.record.viewport.clone(),
                session.desktop_authorized,
                session.record.device_id.clone(),
            )
        };
        let direct_user_input = request.user_initiated && target != ComputerTarget::Desktop;
        let step_role = if direct_user_input {
            "user_input"
        } else {
            "tool"
        };
        if let Err(reason) = request.action.check_points() {
            let result = self.located_result(ComputerActionResult {
                status: ComputerActionStatus::Error,
                ..Self::refusal(reason)
            });
            self.record_with_role(
                &request.session_id,
                step_role,
                request.action,
                result.clone(),
            )
            .await?;
            return Ok(result);
        }
        let needs_desktop_authority = target == ComputerTarget::Desktop
            && !matches!(
                &request.action,
                ComputerAction::Memorize { .. }
                    | ComputerAction::AskUser { .. }
                    | ComputerAction::Terminate { .. }
            );
        if needs_desktop_authority && !desktop_authorized {
            let result = self.located_result(Self::refusal(
                "Desktop control is locked because the always-visible safety overlay and emergency stop are not active.",
            ));
            self.record(&request.session_id, request.action, result.clone())
                .await?;
            return Ok(result);
        }
        let decision = computer_policy::decide(&ComputerPolicyRequest {
            target,
            mode,
            action: &request.action,
            desktop_permitted: target == ComputerTarget::Desktop
                && desktop_permitted(&self.os_permissions()),
        });
        let mut consumed_approval_id = None;
        let mut decided_by_client_id = None;
        let mut result_location = self.execution_location.clone();
        match decision {
            ComputerPolicyDecision::Refuse(reason) => {
                let detail = if target == ComputerTarget::Desktop
                    && reason == "Desktop capture or input permission is missing."
                {
                    self.os_permissions()
                        .detail
                        .unwrap_or_else(|| reason.into())
                } else {
                    reason.into()
                };
                let result = self.located_result(Self::refusal(detail));
                self.record_with_role(
                    &request.session_id,
                    step_role,
                    request.action,
                    result.clone(),
                )
                .await?;
                return Ok(result);
            }
            ComputerPolicyDecision::Ask if direct_user_input => {}
            ComputerPolicyDecision::Ask if request.approval_id.is_none() => {
                let approval_id = Uuid::new_v4().to_string();
                let pending = PendingComputerApproval {
                    id: approval_id.clone(),
                    session_id: request.session_id.clone(),
                    action: request.action.clone(),
                    created_at: now_stamp(),
                    execution_location: Some(self.execution_location.clone()),
                    approved: None,
                    decided_at: None,
                    decided_by_client_id: None,
                    consumed_at: None,
                };
                let result = {
                    let mut sessions = self.sessions.lock().await;
                    let session = sessions
                        .get_mut(&request.session_id)
                        .context("session disappeared")?;
                    session.pending.insert(approval_id.clone(), pending);
                    ComputerActionResult {
                        status: ComputerActionStatus::NeedsApproval,
                        message: Some(format!("Approval required for {}", request.action.kind())),
                        screenshot_base64: None,
                        mime_type: None,
                        viewport: Some(session.record.viewport.clone()),
                        url: session.record.url.clone(),
                        title: session.record.title_page.clone(),
                        needs_approval: true,
                        approval_id: Some(approval_id),
                        execution_location: Some(self.execution_location.clone()),
                        decided_by_client_id: None,
                    }
                };
                // Record the request so a reconnected renderer can recover the
                // pending approval while this daemon is still running.
                self.record(&request.session_id, request.action, result.clone())
                    .await?;
                return Ok(result);
            }
            ComputerPolicyDecision::Ask => {
                let mut sessions = self.sessions.lock().await;
                let session = sessions
                    .get_mut(&request.session_id)
                    .context("session disappeared")?;
                let approval_id = request.approval_id.as_deref().unwrap_or("");
                let Some(pending) = session.pending.get_mut(approval_id) else {
                    bail!("approval not found or already spent");
                };
                if pending.action != request.action {
                    bail!("approval does not match action");
                }
                if pending.approved != Some(true) {
                    bail!("approval has not been approved through the decision endpoint");
                }
                if pending.consumed_at.is_some() || approval_is_expired(pending) {
                    bail!("approval not found or already spent");
                }
                pending.consumed_at = Some(now_stamp());
                decided_by_client_id = pending.decided_by_client_id.clone();
                if let Some(location) = &pending.execution_location {
                    result_location = location.clone();
                }
                consumed_approval_id = Some(approval_id.to_owned());
            }
            ComputerPolicyDecision::Allow => {}
        }
        {
            let mut sessions = self.sessions.lock().await;
            sessions
                .get_mut(&request.session_id)
                .context("session disappeared")?
                .record
                .running = true;
        }
        self.persist().await?;
        // The durable trajectory retains Fara's model-space coordinates. The
        // final conversion is intentionally here, after a screenshot has
        // updated the session viewport and immediately before an OS/browser
        // driver receives the action.
        let driver_action = request.action.scaled_for_viewport(&viewport);
        let cancel = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(&request.session_id)
                .context("session disappeared")?;
            if session.cancel.is_cancelled() {
                session.record.running = false;
                drop(sessions);
                let _ = self.persist().await;
                return Ok(self.located_result(Self::refusal("Computer Use was stopped.")));
            }
            session.cancel.clone()
        };
        let executed = match &request.action {
            ComputerAction::Memorize { fact } => Ok(ComputerActionResult {
                status: ComputerActionStatus::Ok,
                message: Some(format!("Memorized: {fact}")),
                screenshot_base64: None,
                mime_type: None,
                viewport: None,
                url: None,
                title: None,
                needs_approval: false,
                approval_id: None,
                execution_location: None,
                decided_by_client_id: None,
            }),
            ComputerAction::AskUser { question } => Ok(ComputerActionResult {
                status: ComputerActionStatus::WaitingForUser,
                message: Some(question.clone()),
                screenshot_base64: None,
                mime_type: None,
                viewport: None,
                url: None,
                title: None,
                needs_approval: false,
                approval_id: None,
                execution_location: None,
                decided_by_client_id: None,
            }),
            ComputerAction::Terminate { response } => Ok(ComputerActionResult {
                status: ComputerActionStatus::Finished,
                message: response.clone().or_else(|| Some("Task finished.".into())),
                screenshot_base64: None,
                mime_type: None,
                viewport: None,
                url: None,
                title: None,
                needs_approval: false,
                approval_id: None,
                execution_location: None,
                decided_by_client_id: None,
            }),
            _ => match target {
                ComputerTarget::Browser => match self.ensure_browser(&request.session_id).await {
                    Ok(id) => {
                        let res = self
                            .browsers
                            .execute(
                                &id,
                                &driver_action,
                                request
                                    .settle_delay_ms
                                    .unwrap_or_else(|| self.action_settle_delay_ms()),
                                Some(cancel.as_ref()),
                            )
                            .await;
                        if res.is_err() && !self.browsers.is_alive(&id).await {
                            self.clear_dead_browser(&request.session_id, &id).await;
                        }
                        res
                    }
                    Err(error) => Err(error),
                },
                ComputerTarget::Desktop => Ok(computer_desktop::execute_desktop_action(
                    &driver_action,
                    &viewport,
                    request
                        .settle_delay_ms
                        .unwrap_or_else(|| self.action_settle_delay_ms()),
                    Some(cancel.as_ref()),
                )
                .await),
                ComputerTarget::Isolated => match self.ensure_isolated(&request.session_id).await {
                    Ok(desktop) => Ok(desktop
                        .execute(
                            &driver_action,
                            &viewport,
                            request
                                .settle_delay_ms
                                .unwrap_or_else(|| self.action_settle_delay_ms()),
                            Some(cancel.as_ref()),
                        )
                        .await),
                    Err(error) => Err(error),
                },
                ComputerTarget::Android => {
                    let resolved = match device_id {
                        Some(serial) => Ok(serial),
                        None => crate::computer_android::resolve_device(None)
                            .await
                            .map(|d| d.serial),
                    };
                    match resolved {
                        Ok(serial) => {
                            crate::computer_android::execute_android_action(
                                &serial,
                                &driver_action,
                                &viewport,
                                request
                                    .settle_delay_ms
                                    .unwrap_or_else(|| self.action_settle_delay_ms()),
                                Some(cancel.as_ref()),
                            )
                            .await
                        }
                        Err(error) => Err(error),
                    }
                }
                ComputerTarget::IosSimulator => {
                    let resolved = match device_id {
                        Some(udid) => Ok(udid),
                        None => crate::computer_ios::resolve_device(None)
                            .await
                            .map(|d| d.udid),
                    };
                    match resolved {
                        Ok(udid) => {
                            crate::computer_ios::execute_ios_action(
                                &udid,
                                &driver_action,
                                &viewport,
                                request
                                    .settle_delay_ms
                                    .unwrap_or_else(|| self.action_settle_delay_ms()),
                                Some(cancel.as_ref()),
                            )
                            .await
                        }
                        Err(error) => Err(error),
                    }
                }
            },
        };
        match executed {
            Ok(mut result) => {
                result.approval_id = consumed_approval_id.clone();
                result.execution_location = Some(result_location);
                result.decided_by_client_id = decided_by_client_id;
                // The caller receives the full image. Streamed targets have
                // a non-recording preview and the model keeps its own frames.
                // Do not clone and rewrite every PNG on every subsequent step.
                let frame = result.screenshot_base64.take();
                let mut step_result = result.clone();
                if target == ComputerTarget::Desktop {
                    step_result.screenshot_base64 = frame.clone();
                }
                result.screenshot_base64 = frame;
                self.record_with_role(&request.session_id, step_role, request.action, step_result)
                    .await?;
                Ok(result)
            }
            Err(error) => {
                let result = ComputerActionResult {
                    status: ComputerActionStatus::Error,
                    message: Some(format!("{error:#}")),
                    screenshot_base64: None,
                    mime_type: None,
                    viewport: None,
                    url: None,
                    title: None,
                    needs_approval: false,
                    approval_id: consumed_approval_id,
                    execution_location: Some(result_location),
                    decided_by_client_id,
                };
                self.record_with_role(
                    &request.session_id,
                    step_role,
                    request.action,
                    result.clone(),
                )
                .await?;
                Ok(result)
            }
        }
    }

    pub async fn decide_approval(
        &self,
        approval_id: &str,
        approve: bool,
        expected_execution_location: Option<&ExecutionLocation>,
        decided_by_client_id: &str,
    ) -> Result<Option<ComputerActionResult>> {
        let (session_id, action, execution_location) = {
            let mut sessions = self.sessions.lock().await;
            let Some((session_id, pending)) = sessions.values_mut().find_map(|session| {
                session
                    .pending
                    .get_mut(approval_id)
                    .map(|pending| (session.record.id.clone(), pending))
            }) else {
                bail!("unknown approval");
            };
            anyhow::ensure!(pending.approved.is_none(), "approval was already decided");
            if approval_is_expired(pending) {
                let id = approval_id.to_owned();
                if let Some(session) = sessions.get_mut(&session_id) {
                    session.pending.remove(&id);
                }
                drop(sessions);
                let _ = self.persist().await;
                bail!("approval expired");
            }
            if let Some(expected) = expected_execution_location {
                anyhow::ensure!(
                    pending.execution_location.as_ref() == Some(expected),
                    "the approval execution location no longer matches the location shown to the user"
                );
            }
            if approve {
                anyhow::ensure!(
                    pending.execution_location.is_some(),
                    "legacy approval has no recorded execution host and cannot be approved"
                );
            }
            pending.approved = Some(approve);
            pending.decided_at = Some(now_stamp());
            pending.decided_by_client_id = Some(decided_by_client_id.to_owned());
            (
                pending.session_id.clone(),
                pending.action.clone(),
                pending.execution_location.clone(),
            )
        };
        self.persist().await?;
        if !approve {
            let mut result = Self::refusal("User denied the action.");
            result.approval_id = Some(approval_id.into());
            result.execution_location = execution_location;
            result.decided_by_client_id = Some(decided_by_client_id.to_owned());
            self.record(&session_id, action, result.clone()).await?;
            self.approvals_changed.notify_waiters();
            return Ok(Some(result));
        }
        let result = self
            .execute(ComputerExecRequest {
                session_id,
                action,
                approval_id: Some(approval_id.into()),
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await?;
        self.approvals_changed.notify_waiters();
        Ok(Some(result))
    }

    /// Only the live broker can attest that a session decision is outstanding.
    /// Step history can contain client-supplied results and expired requests.
    pub async fn pending_browser_approval(&self, id: &str) -> Option<PendingComputerApproval> {
        let sessions = self.sessions.lock().await;
        let session = sessions.get(id)?;
        if session.record.target == ComputerTarget::Desktop || session.cancel.is_cancelled() {
            return None;
        }
        session
            .pending
            .values()
            .filter(|p| {
                p.session_id == id
                    && p.approved.is_none()
                    && p.consumed_at.is_none()
                    && p.execution_location.is_some()
                    && p.action
                        .requires_approval_on(session.record.target, session.record.permission_mode)
                    && !approval_is_expired(p)
            })
            .min_by_key(|p| (&p.created_at, &p.id))
            .cloned()
    }

    pub async fn approval_session_id(&self, approval_id: &str) -> Result<String> {
        self.sessions
            .lock()
            .await
            .values()
            .find_map(|session| session.pending.get(approval_id))
            .map(|approval| approval.session_id.clone())
            .context("unknown approval")
    }
    pub async fn screenshot(&self, session_id: &str) -> Result<ComputerActionResult> {
        self.execute(ComputerExecRequest {
            session_id: session_id.into(),
            action: ComputerAction::Screenshot,
            approval_id: None,
            settle_delay_ms: None,
            user_initiated: false,
        })
        .await
    }

    /// Capture the current viewport without appending a durable step.
    ///
    /// The renderer polls this while a session is idle so the viewport updates
    /// live under the user's cursor rather than only after an action. Unlike
    /// `screenshot`, nothing is recorded: live previews must not leak into the
    /// model's trajectory or flood the step log.
    pub async fn live_screenshot(&self, session_id: &str) -> Result<ComputerActionResult> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let gate = self.action_gate(session_id).await?;
        let _gate = gate.lock().await;
        let (target, device_id, device_name, viewport, cancelled) = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            (
                session.record.target,
                session.record.device_id.clone(),
                session.record.device_name.clone(),
                session.record.viewport.clone(),
                session.cancel.is_cancelled(),
            )
        };
        anyhow::ensure!(!cancelled, "Session stopped. Send a new task to continue.");
        let result = match target {
            ComputerTarget::Browser => {
                let id = self.ensure_browser(session_id).await?;
                self.browsers
                    .execute(&id, &ComputerAction::Screenshot, 0, None)
                    .await?
            }
            ComputerTarget::Android => {
                let serial = match device_id {
                    Some(serial) => serial,
                    None => crate::computer_android::resolve_device(None).await?.serial,
                };
                let (png, actual_viewport) = crate::computer_android::capture_png(&serial).await?;
                if let Some(session) = self.sessions.lock().await.get_mut(session_id) {
                    session.record.viewport = actual_viewport.clone();
                }
                ComputerActionResult {
                    status: ComputerActionStatus::Ok,
                    message: None,
                    screenshot_base64: Some(STANDARD.encode(&png)),
                    mime_type: Some("image/png".into()),
                    viewport: Some(actual_viewport),
                    url: None,
                    title: device_name.or(Some(serial)),
                    needs_approval: false,
                    approval_id: None,
                    execution_location: None,
                    decided_by_client_id: None,
                }
            }
            ComputerTarget::IosSimulator => {
                let udid = match device_id {
                    Some(udid) => udid,
                    None => crate::computer_ios::resolve_device(None).await?.udid,
                };
                let (png, actual_viewport) = crate::computer_ios::capture_png(&udid).await?;
                if let Some(session) = self.sessions.lock().await.get_mut(session_id) {
                    session.record.viewport = actual_viewport.clone();
                }
                ComputerActionResult {
                    status: ComputerActionStatus::Ok,
                    message: None,
                    screenshot_base64: Some(STANDARD.encode(&png)),
                    mime_type: Some("image/png".into()),
                    viewport: Some(actual_viewport),
                    url: None,
                    title: device_name.or(Some(udid)),
                    needs_approval: false,
                    approval_id: None,
                    execution_location: None,
                    decided_by_client_id: None,
                }
            }
            ComputerTarget::Isolated => {
                let desktop = self.ensure_isolated(session_id).await?;
                desktop
                    .execute(&ComputerAction::Screenshot, &viewport, 0, None)
                    .await
            }
            ComputerTarget::Desktop => {
                bail!("Live preview is not available for host desktop sessions.");
            }
        };
        Ok(self.located_result(result))
    }

    /// Revoke host-desktop authority immediately. The renderer calls this for
    /// its global Escape hatch in addition to aborting the model request.
    pub async fn stop(&self, session_id: &str) -> Result<()> {
        let mut denied: Vec<(String, ComputerAction)> = Vec::new();
        let (target, browser, isolated) = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(session_id)
                .with_context(|| format!("unknown computer session {session_id}"))?;
            session.record.running = false;
            session.desktop_authorized = false;
            session.cancel.trip();
            let now = now_stamp();
            for pending in session.pending.values_mut() {
                if pending.approved.is_none() {
                    pending.approved = Some(false);
                    pending.decided_at = Some(now.clone());
                    denied.push((pending.id.clone(), pending.action.clone()));
                }
            }
            (
                session.record.target,
                session.browser_id.take(),
                session.isolated.take(),
            )
        };
        if let Some(desktop) = isolated {
            desktop.stop().await;
        }
        if let Some(browser) = browser {
            self.browsers.close(&browser).await;
        }
        self.screencasts.lock().await.remove(session_id);
        #[cfg(target_os = "linux")]
        if target == ComputerTarget::Desktop && std::env::var_os("WAYLAND_DISPLAY").is_some() {
            crate::computer_portal::host().close_session().await;
            crate::computer_portal::clear_restore_token();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = target;
        for (approval_id, action) in denied {
            let mut result = Self::refusal("Computer Use was stopped.");
            result.approval_id = Some(approval_id);
            self.record(session_id, action, result).await?;
        }
        self.persist().await
    }

    /// Revoke desktop authority on every session. Used by the Electron main
    /// process Esc hatch so a wedged renderer cannot leave injection live.
    pub async fn revoke_all_desktop_authority(&self) -> Result<()> {
        let mut had_desktop = false;
        {
            let mut sessions = self.sessions.lock().await;
            for session in sessions.values_mut() {
                if session.record.target == ComputerTarget::Desktop || session.desktop_authorized {
                    session.desktop_authorized = false;
                    session.record.running = false;
                    session.cancel.trip();
                    session.pending.retain(|_, item| item.approved.is_some());
                    had_desktop = true;
                }
            }
        }
        #[cfg(target_os = "linux")]
        if had_desktop && std::env::var_os("WAYLAND_DISPLAY").is_some() {
            crate::computer_portal::host().close_session().await;
            crate::computer_portal::clear_restore_token();
        }
        let _ = had_desktop;
        self.persist().await
    }

    /// Gate every host desktop action behind the independently established
    /// native safety indicator. This lease is deliberately never persisted.
    pub async fn set_desktop_authority(&self, session_id: &str, authorized: bool) -> Result<()> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions
            .get_mut(session_id)
            .with_context(|| format!("unknown computer session {session_id}"))?;
        if authorized && session.record.target != ComputerTarget::Desktop {
            bail!("desktop safety authority can only be granted to a desktop session");
        }
        session.desktop_authorized = authorized;
        if authorized {
            session.cancel.reset();
        } else {
            session.record.running = false;
        }
        Ok(())
    }
}

/// Marker file written by the desktop main process only after the native
/// overlay and Esc hatch report READY. Remote API clients cannot create this
/// file over HTTP, so granting desktop authority requires a live local safety
/// surface — not merely a bearer token.
pub fn safety_overlay_marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join("computer-safety-overlay.ready")
}

pub fn safety_overlay_is_ready(data_dir: &Path) -> bool {
    safety_overlay_marker_path(data_dir).is_file()
}

pub fn write_safety_overlay_marker(data_dir: &Path) -> Result<()> {
    let path = safety_overlay_marker_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "create safety overlay marker directory {}",
                parent.display()
            )
        })?;
    }
    std::fs::write(&path, b"ready\n")
        .with_context(|| format!("write safety overlay marker {}", path.display()))
}

pub fn clear_safety_overlay_marker(data_dir: &Path) {
    let path = safety_overlay_marker_path(data_dir);
    let _ = std::fs::remove_file(path);
}
impl Default for ComputerBroker {
    fn default() -> Self {
        Self::new()
    }
}
const COMPUTER_APPROVAL_TTL_MS: u128 = 15 * 60 * 1_000;

fn now_millis() -> u128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn now_stamp() -> String {
    now_millis().to_string()
}

fn approval_is_expired(pending: &PendingComputerApproval) -> bool {
    let Ok(created) = pending.created_at.parse::<u128>() else {
        return false;
    };
    now_millis().saturating_sub(created) > COMPUTER_APPROVAL_TTL_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_settle_delay_defaults_and_is_bounded() {
        let broker = ComputerBroker::new();
        assert_eq!(broker.action_settle_delay_ms(), 750);
        broker.set_action_settle_delay_ms(1_250);
        assert_eq!(broker.action_settle_delay_ms(), 1_250);
        broker.set_action_settle_delay_ms(MAX_ACTION_SETTLE_DELAY_MS + 1);
        assert_eq!(broker.action_settle_delay_ms(), MAX_ACTION_SETTLE_DELAY_MS);
    }

    #[tokio::test]
    async fn shutdown_retires_only_sessions_attached_to_the_stopped_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("computer.json");
        let location = ExecutionLocation::daemon("host", "Test host");
        let broker = ComputerBroker::open_at(&path, location.clone())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for serial in ["emulator-5554", "emulator-5556"] {
            let record = broker
                .create_session(
                    None,
                    ComputerTarget::Desktop,
                    None,
                    ComputerPermissionMode::Ask,
                    None,
                )
                .await
                .unwrap();
            let mut sessions = broker.sessions.lock().await;
            let live = sessions.get_mut(&record.id).unwrap();
            live.record.target = ComputerTarget::Android;
            live.record.device_id = Some(serial.into());
            ids.push(record.id);
        }
        broker
            .device_stopped(ComputerTarget::Android, "emulator-5554")
            .await;
        assert_eq!(broker.list_sessions().await.len(), 2);
        let active = broker.active_sessions_for("owner").await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, ids[1]);
        assert!(broker.subscribe_screencast(&ids[0]).await.is_err());
        assert!(broker.live_screenshot(&ids[0]).await.is_err());
        let restored = ComputerBroker::open_at(&path, location).await.unwrap();
        let active = restored.active_sessions_for("owner").await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, ids[1]);
        assert!(restored.subscribe_screencast(&ids[0]).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn computer_static_browser_replays_to_late_viewers_and_stops_when_detached() -> Result<()>
    {
        use tokio::time::{Duration, timeout};
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Browser,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await?;
        let mut first = broker.subscribe_screencast(&session.id).await?;
        timeout(Duration::from_secs(8), first.changed()).await??;
        assert!(first.borrow().as_ref().is_some_and(|data| !data.is_empty()));
        let mut second = broker.subscribe_screencast(&session.id).await?;
        assert!(first.same_channel(&second));
        timeout(Duration::from_secs(1), second.changed()).await??;
        assert!(second.borrow().is_some());
        drop(first);
        assert!(broker.screencasts.lock().await.contains_key(&session.id));
        drop(second);
        timeout(Duration::from_secs(5), async {
            while broker.screencasts.lock().await.contains_key(&session.id) {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let mut resumed = broker.subscribe_screencast(&session.id).await?;
        timeout(Duration::from_secs(8), resumed.changed()).await??;
        assert!(resumed.borrow().is_some());
        broker.delete_session(&session.id).await?;
        Ok(())
    }

    #[tokio::test]
    async fn permission_mode_is_changeable_on_a_live_session() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();
        let updated = broker
            .update_session(&session.id, ComputerPermissionMode::BrowserOnly)
            .await
            .unwrap();
        assert_eq!(updated.permission_mode, ComputerPermissionMode::BrowserOnly);
        assert_eq!(
            broker
                .get_session(&session.id)
                .await
                .unwrap()
                .permission_mode,
            ComputerPermissionMode::BrowserOnly
        );
    }

    #[tokio::test]
    async fn persistent_session_keeps_approval_location_and_actor_audit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("computer.json");
        let location = ExecutionLocation::daemon("daemon-42", "Studio Mac");
        let broker = ComputerBroker::open_at(&path, location.clone())
            .await
            .unwrap();
        let session = broker
            .create_session_owned(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::Ask,
                None,
                "paired-client-42",
            )
            .await
            .unwrap();
        broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::Memorize {
                    fact: "persist me".into(),
                },
                approval_id: None,
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .unwrap();
        let approval_id = Uuid::new_v4().to_string();
        {
            let mut sessions = broker.sessions.lock().await;
            sessions.get_mut(&session.id).unwrap().pending.insert(
                approval_id.clone(),
                PendingComputerApproval {
                    id: approval_id.clone(),
                    session_id: session.id.clone(),
                    action: ComputerAction::LeftClick { x: 1.0, y: 1.0 },
                    created_at: now_stamp(),
                    execution_location: Some(broker.execution_location.clone()),
                    approved: None,
                    decided_at: None,
                    decided_by_client_id: None,
                    consumed_at: None,
                },
            );
        }
        let stale_id = Uuid::new_v4().to_string();
        {
            let mut sessions = broker.sessions.lock().await;
            let pending = &mut sessions.get_mut(&session.id).unwrap().pending;
            let mut stale = pending[&approval_id].clone();
            stale.id = stale_id.clone();
            pending.insert(stale_id.clone(), stale);
        }
        assert!(
            broker
                .decide_approval(&approval_id, false, Some(&location), "desktop-client")
                .await
                .unwrap()
                .is_some()
        );
        drop(broker);

        let recovered = ComputerBroker::open_at(
            &path,
            ExecutionLocation::daemon("different-daemon", "Different daemon"),
        )
        .await
        .unwrap();
        let restored_session = recovered.get_session(&session.id).await.unwrap();
        assert_eq!(restored_session.owner_client_id, "paired-client-42");
        assert!(!restored_session.running);
        assert_eq!(restored_session.memories, vec!["persist me"]);
        assert_eq!(recovered.list_steps(&session.id).await.unwrap().len(), 2);
        let sessions = recovered.sessions.lock().await;
        assert!(!sessions[&session.id].pending.contains_key(&stale_id));
        let audit = &sessions[&session.id].pending[&approval_id];
        assert_eq!(audit.approved, Some(false));
        assert_eq!(
            audit.decided_by_client_id.as_deref(),
            Some("desktop-client")
        );
        assert_eq!(audit.execution_location.as_ref(), Some(&location));
        let result = sessions[&session.id]
            .steps
            .last()
            .and_then(|step| step.result.as_ref())
            .expect("durable denial result");
        assert_eq!(result.execution_location.as_ref(), Some(&location));
        assert_eq!(
            result.decided_by_client_id.as_deref(),
            Some("desktop-client")
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_isolated_session_asks_before_a_command_and_stops_its_desktop() {
        if let Some(missing) = crate::computer_isolated::missing_requirement() {
            eprintln!("skipped: {missing}");
            return;
        }
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Isolated,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();
        let made = tempfile::tempdir().unwrap();
        let file = made.path().join("ran");
        let asked = broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::LaunchApp {
                    command: format!("touch '{}'", file.display()),
                },
                approval_id: None,
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .unwrap();
        assert_eq!(asked.status, ComputerActionStatus::NeedsApproval);
        // Asking starts nothing.
        assert!(broker.sessions.lock().await[&session.id].isolated.is_none());

        let ran = broker
            .decide_approval(&asked.approval_id.unwrap(), true, None, "owner")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ran.status, ComputerActionStatus::Ok, "{:?}", ran.message);
        assert!(ran.screenshot_base64.is_some());
        assert!(file.exists());

        let desktop = broker.sessions.lock().await[&session.id]
            .isolated
            .clone()
            .unwrap();
        assert!(desktop.is_alive().await);
        broker.stop(&session.id).await.unwrap();
        assert!(!desktop.is_alive().await);
        let refused = broker.screenshot(&session.id).await.unwrap();
        assert_eq!(refused.status, ComputerActionStatus::Refused);
        assert!(broker.subscribe_screencast(&session.id).await.is_err());
    }

    #[tokio::test]
    async fn desktop_authority_is_ephemeral_and_stop_revokes_it() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::AllowAll,
                None,
            )
            .await
            .unwrap();

        let refused = broker.screenshot(&session.id).await.unwrap();
        assert_eq!(refused.status, ComputerActionStatus::Refused);
        assert!(
            refused
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("safety overlay")
        );

        broker
            .set_desktop_authority(&session.id, true)
            .await
            .unwrap();
        assert!(broker.sessions.lock().await[&session.id].desktop_authorized);
        broker.stop(&session.id).await.unwrap();
        assert!(!broker.sessions.lock().await[&session.id].desktop_authorized);
    }

    #[tokio::test]
    async fn revoke_all_clears_every_desktop_session() {
        let broker = ComputerBroker::new();
        let first = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::AllowAll,
                None,
            )
            .await
            .unwrap();
        let second = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::AllowAll,
                None,
            )
            .await
            .unwrap();
        broker.set_desktop_authority(&first.id, true).await.unwrap();
        broker
            .set_desktop_authority(&second.id, true)
            .await
            .unwrap();
        broker.revoke_all_desktop_authority().await.unwrap();
        let sessions = broker.sessions.lock().await;
        assert!(!sessions[&first.id].desktop_authorized);
        assert!(!sessions[&second.id].desktop_authorized);
    }
    #[tokio::test]
    async fn refused_actions_are_recorded_once() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::BrowserOnly,
                None,
            )
            .await
            .unwrap();
        let result = broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::LeftClick { x: 1.0, y: 1.0 },
                approval_id: None,
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .unwrap();
        assert_eq!(result.status, ComputerActionStatus::Refused);
        assert_eq!(broker.list_steps(&session.id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pending_browser_approval_survives_modes_that_still_require_it() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();
        broker
            .sessions
            .lock()
            .await
            .get_mut(&session.id)
            .unwrap()
            .record
            .target = ComputerTarget::Browser;
        let result = broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::LeftClick { x: 1., y: 1. },
                approval_id: None,
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .unwrap();
        assert!(result.needs_approval);
        for mode in [
            ComputerPermissionMode::Ask,
            ComputerPermissionMode::BrowserOnly,
            ComputerPermissionMode::SkipPermissions,
        ] {
            broker.update_session(&session.id, mode).await.unwrap();
            assert_eq!(
                broker
                    .pending_browser_approval(&session.id)
                    .await
                    .unwrap()
                    .id,
                result.approval_id.as_deref().unwrap()
            );
        }
        broker
            .update_session(&session.id, ComputerPermissionMode::AllowAll)
            .await
            .unwrap();
        assert!(broker.pending_browser_approval(&session.id).await.is_none());
    }

    #[tokio::test]
    async fn an_approval_id_cannot_bypass_the_decision_endpoint() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();
        let approval_id = Uuid::new_v4().to_string();
        let action = ComputerAction::VisitUrl {
            url: "https://example.com".into(),
        };
        {
            let mut sessions = broker.sessions.lock().await;
            let live = sessions.get_mut(&session.id).unwrap();
            // Avoid opening Chromium: approval validation happens before a
            // browser driver is needed.
            live.record.target = ComputerTarget::Browser;
            live.pending.insert(
                approval_id.clone(),
                PendingComputerApproval {
                    id: approval_id.clone(),
                    session_id: session.id.clone(),
                    action: action.clone(),
                    created_at: now_stamp(),
                    execution_location: Some(broker.execution_location.clone()),
                    approved: None,
                    decided_at: None,
                    decided_by_client_id: None,
                    consumed_at: None,
                },
            );
        }
        let error = broker
            .execute(ComputerExecRequest {
                session_id: session.id,
                action,
                approval_id: Some(approval_id),
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .expect_err("an undecided id must not authorize execution");
        assert!(error.to_string().contains("decision endpoint"));
    }

    #[tokio::test]
    #[ignore = "requires a working Chromium and local TCP loopback"]
    async fn approved_result_references_the_consumed_approval() {
        if !crate::computer_browser::chromium_available() {
            return;
        }
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Browser,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();
        let pending = broker
            .execute(ComputerExecRequest {
                session_id: session.id,
                action: ComputerAction::LeftClick { x: 1.0, y: 1.0 },
                approval_id: None,
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .unwrap();
        let approval_id = pending.approval_id.unwrap();
        let approved = broker
            .decide_approval(&approval_id, true, None, "desktop-client")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approved.approval_id.as_deref(), Some(approval_id.as_str()));
    }

    #[tokio::test]
    async fn stop_persists_until_a_new_user_turn_or_desktop_authority_resumes() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();

        broker.stop(&session.id).await.unwrap();
        {
            let sessions = broker.sessions.lock().await;
            assert!(
                sessions.get(&session.id).unwrap().cancel.is_cancelled(),
                "stop must latch cancel on the session"
            );
        }

        // Appending an assistant step must not clear a latched stop.
        broker
            .append_step(&session.id, "assistant", "stopped", None, None, None)
            .await
            .unwrap();
        {
            let sessions = broker.sessions.lock().await;
            assert!(sessions.get(&session.id).unwrap().cancel.is_cancelled());
        }

        // Starting a new user turn clears the latched stop.
        broker
            .append_step(&session.id, "user", "continue", None, None, None)
            .await
            .unwrap();
        {
            let sessions = broker.sessions.lock().await;
            assert!(!sessions.get(&session.id).unwrap().cancel.is_cancelled());
        }

        // Granting desktop authority also clears a latched stop.
        broker.stop(&session.id).await.unwrap();
        broker
            .set_desktop_authority(&session.id, true)
            .await
            .unwrap();
        {
            let sessions = broker.sessions.lock().await;
            assert!(!sessions.get(&session.id).unwrap().cancel.is_cancelled());
        }
    }

    #[tokio::test]
    async fn user_initiated_bypasses_ask_for_non_desktop_and_records_user_input_role() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::Ask,
                None,
            )
            .await
            .unwrap();
        // Flip to Android in-memory so the test exercises policy & role
        // recording without requiring a physical device.
        broker
            .sessions
            .lock()
            .await
            .get_mut(&session.id)
            .unwrap()
            .record
            .target = ComputerTarget::Android;

        // Model-initiated actions still require approval in Ask mode.
        let model_res = broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::LeftClick { x: 100.0, y: 200.0 },
                approval_id: None,
                settle_delay_ms: None,
                user_initiated: false,
            })
            .await
            .unwrap();
        assert_eq!(model_res.status, ComputerActionStatus::NeedsApproval);
        assert!(broker.pending_browser_approval(&session.id).await.is_some());

        // Direct user input bypasses Ask (runs Memorize cleanly) and records role "user_input".
        let user_res = broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::Memorize {
                    fact: "direct-input".into(),
                },
                approval_id: None,
                settle_delay_ms: Some(0),
                user_initiated: true,
            })
            .await
            .unwrap();
        assert_eq!(user_res.status, ComputerActionStatus::Ok);
        let steps = broker.list_steps(&session.id).await.unwrap();
        assert_eq!(steps.last().unwrap().role, "user_input");

        // Hard refusals (BrowserOnly on Android) are STILL enforced even when user_initiated.
        broker
            .update_session(&session.id, ComputerPermissionMode::BrowserOnly)
            .await
            .unwrap();
        let refused = broker
            .execute(ComputerExecRequest {
                session_id: session.id.clone(),
                action: ComputerAction::LeftClick { x: 100.0, y: 200.0 },
                approval_id: None,
                settle_delay_ms: Some(0),
                user_initiated: true,
            })
            .await
            .unwrap();
        assert_eq!(refused.status, ComputerActionStatus::Refused);
    }

    #[tokio::test]
    async fn user_initiated_never_bypasses_desktop_safety_overlay() {
        let broker = ComputerBroker::new();
        let session = broker
            .create_session(
                None,
                ComputerTarget::Desktop,
                None,
                ComputerPermissionMode::AllowAll,
                None,
            )
            .await
            .unwrap();
        let refused = broker
            .execute(ComputerExecRequest {
                session_id: session.id,
                action: ComputerAction::LeftClick { x: 10.0, y: 10.0 },
                approval_id: None,
                settle_delay_ms: Some(0),
                user_initiated: true,
            })
            .await
            .unwrap();
        assert_eq!(refused.status, ComputerActionStatus::Refused);
        assert!(
            refused
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("safety overlay")
        );
    }
}
