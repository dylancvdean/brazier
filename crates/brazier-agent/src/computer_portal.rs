//! Native XDG desktop-portal client for Wayland Computer Use.
//!
//! It talks D-Bus directly: no `grim`, `ydotool`, `gdbus`, or privileged helper.

use std::{
    collections::HashMap, io::Write as _, os::unix::fs::OpenOptionsExt as _, sync::OnceLock,
    time::Duration,
};

use brazier_protocol::computer_types::ComputerViewport;
use futures::StreamExt;
use tokio::sync::Mutex;
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Str},
};

use crate::computer_keys::{Chord, character_keysym, wheel_clicks};
use crate::computer_outputs::{Rect, desktop_bounds};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const KDE_BACKEND: &str = "org.freedesktop.impl.portal.desktop.kde";
const ROOT: &str = "/org/freedesktop/portal/desktop";
/// Requests the desktop answers by itself.
const ANSWER: Duration = Duration::from_secs(20);
/// A person has to read the dialog and choose a screen.
const CONSENT: Duration = Duration::from_secs(120);

struct PortalSession {
    connection: Connection,
    path: OwnedObjectPath,
    stream: Stream,
}

/// The shared monitor, or the whole desktop. Pointer positions are given in
/// its logical size, counted from its own corner.
#[derive(Clone, Debug)]
struct Stream {
    node: u32,
    /// Where it is in the desktop. Absent when all of the desktop is shared.
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}
/// The desktop a [`Portal`] looks at and controls.
enum Desktop {
    /// The one the person is logged in to.
    Host,
    /// One that Brazier started, reached through its own sockets.
    Isolated {
        bus: String,
        wayland: std::path::PathBuf,
    },
}

/// A client of one desktop's portals, and its remote-control session.
pub struct Portal {
    desktop: Desktop,
    session: Mutex<Option<PortalSession>>,
}

/// The portals of the desktop the person is logged in to.
pub fn host() -> &'static Portal {
    static HOST: OnceLock<Portal> = OnceLock::new();
    HOST.get_or_init(|| Portal {
        desktop: Desktop::Host,
        session: Mutex::new(None),
    })
}

fn restore_token_path() -> Option<std::path::PathBuf> {
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local/state"))
        })?;
    Some(
        state_home
            .join("brazier")
            .join("wayland-remote-desktop-token"),
    )
}

fn load_restore_token() -> Option<String> {
    restore_token_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

fn save_restore_token(token: &str) {
    let Some(path) = restore_token_path() else {
        return;
    };
    let Some(parent) = path.parent() else { return };
    if std::fs::create_dir_all(parent).is_ok() {
        // The token lets Brazier control the desktop again without asking.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        if let Ok(mut file) = options.open(path) {
            let _ = file.write_all(token.as_bytes());
        }
    }
}

/// Drop the persisted RemoteDesktop restore token so the person's desktop must
/// ask for consent again. Called from Esc / stop paths.
pub fn clear_restore_token() {
    if let Some(path) = restore_token_path() {
        let _ = std::fs::remove_file(path);
    }
}

async fn proxy<'a>(
    connection: &'a Connection,
    path: &'a str,
    interface: &'a str,
) -> Result<Proxy<'a>, String> {
    Proxy::new(connection, DESKTOP, path, interface)
        .await
        .map_err(|e| e.to_string())
}

async fn portal_connection() -> Result<Connection, String> {
    let connection = Connection::session()
        .await
        .map_err(|e| format!("connect to session D-Bus: {e}"))?;
    let registry = proxy(&connection, ROOT, "org.freedesktop.host.portal.Registry")
        .await
        .map_err(|error| format!("register Brazier portal identity: {error}"))?;
    let app_id = std::env::var("BRAZIER_PORTAL_APP_ID").unwrap_or_else(|_| "brazier".to_owned());
    registry
        .call::<_, _, ()>("Register", &(app_id, HashMap::<String, OwnedValue>::new()))
        .await
        .map_err(|error| format!("register Brazier portal identity: {error}"))?;
    Ok(connection)
}

async fn response_from(
    mut responses: zbus::proxy::SignalStream<'_>,
    wait: Duration,
) -> Result<HashMap<String, OwnedValue>, String> {
    let message = tokio::time::timeout(wait, responses.next()).await
        .map_err(|_| "Timed out waiting for the desktop portal. If no consent dialog was presented, check that a ScreenCast/RemoteDesktop portal backend and PipeWire are running.".to_owned())?
        .ok_or_else(|| "desktop portal closed the request without a response".to_owned())?;
    let (code, results): (u32, HashMap<String, OwnedValue>) =
        message.body().deserialize().map_err(|e| e.to_string())?;
    match code {
        0 => Ok(results),
        1 => Err("Desktop portal request was cancelled by the user.".into()),
        _ => Err(format!(
            "Desktop portal request failed (response code {code})."
        )),
    }
}

fn expected_request_path(connection: &Connection, token: &str) -> Result<String, String> {
    let sender = connection
        .unique_name()
        .ok_or("session D-Bus did not assign Brazier a unique name")?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    Ok(format!("{ROOT}/request/{sender}/{token}"))
}

fn token(prefix: &str) -> String {
    // Portal object paths are derived from these tokens. Older portal releases
    // assert rather than return an error when a RemoteDesktop session lacks one.
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}
fn string_value(value: &str) -> OwnedValue {
    OwnedValue::from(Str::from(value))
}
fn options() -> HashMap<String, OwnedValue> {
    let mut options = HashMap::new();
    let handle = token("brazier");
    options.insert("handle_token".into(), string_value(&handle));
    options
}
fn request_options() -> (HashMap<String, OwnedValue>, String) {
    let token = token("brazier");
    let mut options = HashMap::new();
    options.insert("handle_token".into(), string_value(&token));
    (options, token)
}
async fn response_listener<'a>(
    connection: &'a Connection,
    token: &str,
) -> Result<zbus::proxy::SignalStream<'a>, String> {
    let path = expected_request_path(connection, token)?;
    proxy(connection, &path, "org.freedesktop.portal.Request")
        .await?
        .receive_signal("Response")
        .await
        .map_err(|e| e.to_string())
}
fn value<T: TryFrom<OwnedValue>>(
    results: &mut HashMap<String, OwnedValue>,
    key: &str,
) -> Result<T, String> {
    results
        .remove(key)
        .ok_or_else(|| format!("desktop portal response omitted {key}"))?
        .try_into()
        .map_err(|_| format!("desktop portal response has an invalid {key}"))
}

/// The one monitor that a started session shares.
fn shared_stream(results: &mut HashMap<String, OwnedValue>) -> Result<Stream, String> {
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = value(results, "streams")?;
    let (node, properties) = streams
        .into_iter()
        .next()
        .ok_or("no monitor was selected in the desktop portal")?;
    let pair = |key: &str| {
        let value = properties.get(key)?.try_clone().ok()?;
        <(i32, i32)>::try_from(value).ok()
    };
    Ok(Stream {
        node,
        position: pair("position"),
        size: pair("size"),
    })
}

/// A new object of an isolated desktop's portal.
fn object_path(kind: &str) -> Result<OwnedObjectPath, String> {
    OwnedObjectPath::try_from(format!("{ROOT}/{kind}/brazier/{}", token("brazier")))
        .map_err(|error| error.to_string())
}

/// Ask the person's desktop for a screenshot, and return where it put it.
async fn host_screenshot() -> Result<String, String> {
    let connection = portal_connection().await?;
    let screenshot = proxy(&connection, ROOT, "org.freedesktop.portal.Screenshot").await?;
    let (options, token) = request_options();
    let response = response_listener(&connection, &token).await?;
    let _: OwnedObjectPath = screenshot
        .call("Screenshot", &("", options))
        .await
        .map_err(|e| e.to_string())?;
    let mut results = response_from(response, CONSENT).await?;
    value(&mut results, "uri")
}

impl Portal {
    /// The portals of a desktop that Brazier started, given its bus address and
    /// Wayland socket.
    pub(crate) fn isolated(bus: String, wayland: std::path::PathBuf) -> Self {
        Self {
            desktop: Desktop::Isolated { bus, wayland },
            session: Mutex::new(None),
        }
    }

    pub(crate) async fn bus(&self) -> Result<Connection, String> {
        match &self.desktop {
            Desktop::Host => Connection::session().await,
            Desktop::Isolated { bus, .. } => match zbus::connection::Builder::address(bus.as_str())
            {
                Ok(builder) => builder.build().await,
                Err(error) => Err(error),
            },
        }
        .map_err(|e| format!("connect to session D-Bus: {e}"))
    }

    /// Call the isolated desktop's KDE portal backend. The portal itself would
    /// refuse: it looks up its caller's process, and Brazier's is outside the
    /// process namespace of that desktop. The backend has the same input calls,
    /// and answers a request directly.
    async fn backend<T: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        bus: &Connection,
        interface: &str,
        method: &str,
        body: &T,
    ) -> Result<HashMap<String, OwnedValue>, String> {
        let interface = format!("org.freedesktop.impl.portal.{interface}");
        let backend = Proxy::new(bus, KDE_BACKEND, ROOT, interface.as_str())
            .await
            .map_err(|error| error.to_string())?;
        let answer = tokio::time::timeout(ANSWER, backend.call::<_, _, (u32, _)>(method, body));
        match answer.await {
            Ok(Ok((0, results))) => Ok(results),
            Ok(Ok((code, _))) => Err(format!("{method}: refused with code {code}")),
            Ok(Err(error)) => Err(format!("{method}: {error}")),
            Err(_) => Err(format!("{method}: no answer")),
        }
    }

    async fn create_isolated_session(&self) -> Result<PortalSession, String> {
        let connection = self.bus().await?;
        let path = object_path("session")?;
        let app = "brazier";
        let sources = HashMap::from([
            ("types", OwnedValue::from(1_u32)),
            ("multiple", OwnedValue::from(false)),
        ]);
        let devices = HashMap::from([("types", OwnedValue::from(3_u32))]);
        let none = HashMap::<&str, OwnedValue>::new();
        for (interface, method, options) in [
            ("RemoteDesktop", "CreateSession", &none),
            ("ScreenCast", "SelectSources", &sources),
            ("RemoteDesktop", "SelectDevices", &devices),
        ] {
            let body = (object_path("request")?, &path, app, options);
            self.backend(&connection, interface, method, &body).await?;
        }
        let body = (object_path("request")?, &path, app, "", &none);
        let mut results = self
            .backend(&connection, "RemoteDesktop", "Start", &body)
            .await?;
        let stream = shared_stream(&mut results)?;
        Ok(PortalSession {
            connection,
            path,
            stream,
        })
    }

    async fn isolated_screenshot(&self) -> Result<String, String> {
        // The backend asks in a dialog unless its caller has checked already.
        let options = HashMap::from([("permission_store_checked", OwnedValue::from(true))]);
        let body = (object_path("request")?, "brazier", "", options);
        let mut results = self
            .backend(&self.bus().await?, "Screenshot", "Screenshot", &body)
            .await?;
        value(&mut results, "uri")
    }

    fn is_host(&self) -> bool {
        matches!(self.desktop, Desktop::Host)
    }

    /// Ask the compositor for a still image through the Screenshot portal.
    pub async fn screenshot(&self) -> Result<Vec<u8>, String> {
        let uri = if self.is_host() {
            host_screenshot().await?
        } else {
            self.isolated_screenshot().await?
        };
        let path = reqwest::Url::parse(&uri)
            .ok()
            .filter(|uri| uri.scheme() == "file")
            .and_then(|uri| uri.to_file_path().ok())
            .ok_or("desktop portal returned a non-file screenshot URI")?;
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| format!("read portal screenshot: {e}"));
        // The file was made for this request, and desktops put it in the person's
        // Pictures folder. Left there, every step would add a picture of the screen.
        let _ = tokio::fs::remove_file(&path).await;
        bytes
    }

    async fn create_session_attempt(
        &self,
        restore_token: Option<&str>,
    ) -> Result<PortalSession, String> {
        let connection = portal_connection().await?;
        let remote = proxy(&connection, ROOT, "org.freedesktop.portal.RemoteDesktop").await?;
        let session_token = token("brazier_session");
        let create_token = token("brazier");
        let mut create_options: HashMap<String, OwnedValue> = HashMap::new();
        create_options.insert("handle_token".into(), string_value(&create_token));
        create_options.insert("session_handle_token".into(), string_value(&session_token));
        // The portal API explicitly requires subscribing before the method call:
        // KDE may emit Response before the call reply is processed.
        let expected = expected_request_path(&connection, &create_token)?;
        let request_proxy = proxy(&connection, &expected, "org.freedesktop.portal.Request").await?;
        let responses = request_proxy
            .receive_signal("Response")
            .await
            .map_err(|e| e.to_string())?;
        let request: OwnedObjectPath = remote
            .call("CreateSession", &create_options)
            .await
            .map_err(|e| e.to_string())?;
        if request.as_str() != expected {
            return Err(format!(
                "desktop portal returned unexpected request handle {}",
                request.as_str()
            ));
        }
        let mut results = response_from(responses, ANSWER)
            .await
            .map_err(|error| format!("CreateSession: {error}"))?;
        // The portal specification preserves this result as a string for backward
        // compatibility, even though its content is an object path.
        let path: String = value(&mut results, "session_handle")?;
        let path = OwnedObjectPath::try_from(path)
            .map_err(|error| format!("invalid portal session handle: {error}"))?;

        // Sharing ScreenCast and RemoteDesktop gives absolute pointer coordinates
        // the same monitor mapping as the screenshot the model observed.
        let screencast = proxy(&connection, ROOT, "org.freedesktop.portal.ScreenCast").await?;
        let (mut source_options, source_token) = request_options();
        source_options.insert("types".into(), OwnedValue::from(1_u32));
        source_options.insert("multiple".into(), OwnedValue::from(false));
        let source_response = response_listener(&connection, &source_token).await?;
        let request: OwnedObjectPath = screencast
            .call("SelectSources", &(path.clone(), source_options))
            .await
            .map_err(|e| e.to_string())?;
        if request.as_str() != expected_request_path(&connection, &source_token)? {
            return Err("desktop portal returned an unexpected SelectSources handle".into());
        }
        response_from(source_response, ANSWER)
            .await
            .map_err(|error| format!("SelectSources: {error}"))?;

        let (mut device_options, device_token) = request_options();
        device_options.insert("types".into(), OwnedValue::from(3_u32));
        device_options.insert("persist_mode".into(), OwnedValue::from(2_u32));
        if let Some(restore_token) = restore_token {
            device_options.insert("restore_token".into(), string_value(restore_token));
        }
        let device_response = response_listener(&connection, &device_token).await?;
        let request: OwnedObjectPath = remote
            .call("SelectDevices", &(path.clone(), device_options))
            .await
            .map_err(|e| e.to_string())?;
        if request.as_str() != expected_request_path(&connection, &device_token)? {
            return Err("desktop portal returned an unexpected SelectDevices handle".into());
        }
        response_from(device_response, ANSWER)
            .await
            .map_err(|error| format!("SelectDevices: {error}"))?;
        let (start_options, start_token) = request_options();
        let start_response = response_listener(&connection, &start_token).await?;
        let request: OwnedObjectPath = remote
            .call("Start", &(path.clone(), "", start_options))
            .await
            .map_err(|e| e.to_string())?;
        if request.as_str() != expected_request_path(&connection, &start_token)? {
            return Err("desktop portal returned an unexpected Start handle".into());
        }
        let mut results = response_from(
            start_response,
            // A stale saved permission can leave this unanswered, so do not hold
            // up the fresh request that follows for as long as a person may take.
            if restore_token.is_some() {
                ANSWER
            } else {
                CONSENT
            },
        )
        .await
        .map_err(|error| format!("Start: {error}"))?;
        if let Ok(restore_token) = value::<String>(&mut results, "restore_token") {
            save_restore_token(&restore_token);
        }
        let stream = shared_stream(&mut results)?;
        Ok(PortalSession {
            connection,
            path,
            stream,
        })
    }

    async fn create_session(&self) -> Result<PortalSession, String> {
        if !self.is_host() {
            return self.create_isolated_session().await;
        }
        let restore_token = load_restore_token();
        let first = self.create_session_attempt(restore_token.as_deref()).await;
        let Err(restored_error) = first else {
            return first;
        };

        // KDE can retain a restore token after the corresponding permission-store
        // entry has disappeared. Some portal versions then leave SelectDevices or
        // Start unanswered instead of rejecting the stale token. Retry once without
        // restoration so the compositor can present a fresh consent dialog. The
        // existing token is deliberately kept until a successful Start replaces it.
        if restore_token.is_some()
            && (restored_error.starts_with("SelectDevices:")
                || restored_error.starts_with("Start:"))
        {
            return self.create_session_attempt(None).await.map_err(|fresh_error| {
            format!(
                "Restoring the saved Wayland permission failed ({restored_error}). Retrying with a fresh consent request also failed ({fresh_error})"
            )
        });
        }

        Err(restored_error)
    }

    async fn with_session<T>(
        &self,
        operation: impl FnOnce(&PortalSession) -> T,
    ) -> Result<T, String> {
        let mut guard = self.session.lock().await;
        if guard.is_none() {
            *guard = Some(self.create_session().await?);
        }
        Ok(operation(guard.as_ref().expect("session inserted")))
    }

    /// Begin the compositor's combined screen-share and remote-desktop consent
    /// flow. The session stays alive after approval, so the first computer action
    /// does not need to surprise the user with a second prompt.
    pub async fn request_permissions(&self) -> Result<(), String> {
        self.with_session(|_| ()).await
    }

    async fn remote_call<T: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        method: &str,
        body: &T,
    ) -> Result<(), String> {
        let (connection, _) = self
            .with_session(|s| (s.connection.clone(), s.path.clone()))
            .await?;
        let (service, interface) = if self.is_host() {
            (DESKTOP, "org.freedesktop.portal.RemoteDesktop")
        } else {
            (KDE_BACKEND, "org.freedesktop.impl.portal.RemoteDesktop")
        };
        let remote = Proxy::new(&connection, service, ROOT, interface)
            .await
            .map_err(|e| e.to_string())?;
        remote
            .call::<_, _, ()>(method, body)
            .await
            .map_err(|e| e.to_string())
    }

    /// Where a screenshot pixel is in the shared stream.
    pub async fn stream_point(
        &self,
        viewport: &ComputerViewport,
        x: f64,
        y: f64,
    ) -> Result<(f64, f64), String> {
        let stream = self.with_session(|s| s.stream.clone()).await?;
        let socket = match &self.desktop {
            Desktop::Host => None,
            Desktop::Isolated { wayland, .. } => Some(wayland.clone()),
        };
        let desktop = tokio::task::spawn_blocking(move || desktop_bounds(socket.as_deref()))
            .await
            .map_err(|error| error.to_string())?;
        map_to_stream(viewport, &stream, desktop, (x, y))
    }

    pub async fn pointer_motion(&self, (x, y): (f64, f64)) -> Result<(), String> {
        let (path, stream) = self
            .with_session(|s| (s.path.clone(), s.stream.node))
            .await?;
        self.remote_call(
            "NotifyPointerMotionAbsolute",
            &(path, options(), stream, x, y),
        )
        .await
    }
    pub async fn pointer_button(
        &self,
        point: (f64, f64),
        button: i32,
        clicks: usize,
    ) -> Result<(), String> {
        self.pointer_motion(point).await?;
        let path = self.with_session(|s| s.path.clone()).await?;
        for _ in 0..clicks {
            for state in [1_u32, 0] {
                self.remote_call(
                    "NotifyPointerButton",
                    &(path.clone(), options(), button, state),
                )
                .await?;
            }
        }
        Ok(())
    }
    pub async fn pointer_drag(&self, start: (f64, f64), end: (f64, f64)) -> Result<(), String> {
        self.pointer_motion(start).await?;
        let path = self.with_session(|s| s.path.clone()).await?;
        self.remote_call(
            "NotifyPointerButton",
            &(path.clone(), options(), 272_i32, 1_u32),
        )
        .await?;
        let moved = self.pointer_motion(end).await;
        let released = self
            .remote_call("NotifyPointerButton", &(path, options(), 272_i32, 0_u32))
            .await;
        moved.and(released)
    }
    /// Scroll over a point by a distance in browser pixels.
    pub async fn scroll(
        &self,
        point: (f64, f64),
        delta_x: f64,
        delta_y: f64,
    ) -> Result<(), String> {
        self.pointer_motion(point).await?;
        let path = self.with_session(|s| s.path.clone()).await?;
        // NotifyPointerAxis would take the distance itself, but KDE scrolls up for
        // a positive one, against the portal's own documentation.
        // The isolated desktop is always KDE's.
        let kde = !self.is_host()
            || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|names| {
                names
                    .split(':')
                    .any(|name| name.eq_ignore_ascii_case("kde"))
            });
        for (axis, pixels) in [(0_u32, delta_y), (1, delta_x)] {
            let steps = wheel_steps(pixels, kde);
            if steps != 0 {
                self.remote_call(
                    "NotifyPointerAxisDiscrete",
                    &(path.clone(), options(), axis, steps),
                )
                .await?;
            }
        }
        Ok(())
    }
    async fn key_state(
        &self,
        path: &OwnedObjectPath,
        keysym: u32,
        pressed: bool,
    ) -> Result<(), String> {
        let keysym = i32::try_from(keysym).map_err(|_| "invalid keyboard keysym")?;
        self.remote_call(
            "NotifyKeyboardKeysym",
            &(path.clone(), options(), keysym, u32::from(pressed)),
        )
        .await
    }
    async fn tap(&self, path: &OwnedObjectPath, keysym: u32) -> Result<(), String> {
        self.key_state(path, keysym, true).await?;
        self.key_state(path, keysym, false).await
    }
    /// Press a chord. Its modifiers are let go even when a key fails, since a stuck
    /// one would break the person's own typing.
    pub(crate) async fn press(&self, chord: &Chord) -> Result<(), String> {
        let path = self.with_session(|s| s.path.clone()).await?;
        let mut result = Ok(());
        let mut held = Vec::new();
        for modifier in &chord.modifiers {
            result = self.key_state(&path, *modifier, true).await;
            if result.is_err() {
                break;
            }
            held.push(*modifier);
        }
        for keysym in &chord.keys {
            if result.is_ok() {
                result = self.tap(&path, *keysym).await;
            }
        }
        for modifier in held.iter().rev() {
            result = result.and(self.key_state(&path, *modifier, false).await);
        }
        result
    }
    pub async fn type_text(
        &self,
        text: &str,
        cancel: Option<&crate::computer_browser::ActionCancel>,
    ) -> Result<(), String> {
        let path = self.with_session(|s| s.path.clone()).await?;
        for character in text.chars() {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                return Err("computer action cancelled".into());
            }
            self.tap(&path, character_keysym(character)).await?;
        }
        Ok(())
    }
    pub async fn close_session(&self) {
        let Some(session) = self.session.lock().await.take() else {
            return;
        };
        if let Ok(portal_session) = proxy(
            &session.connection,
            session.path.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        {
            let _: Result<(), _> = portal_session.call("Close", &()).await;
        }
        // Esc/stop closes the live session; keep the restore token until an
        // explicit clear so Settings "Request access" can reconnect without a
        // second prompt. Emergency stop paths call [`clear_restore_token`].
    }
}

/// A step is one click of the wheel, except that KDE makes it a tenth of one.
fn wheel_steps(pixels: f64, kde: bool) -> i32 {
    if kde {
        wheel_clicks(pixels * 10.0)
    } else {
        wheel_clicks(pixels)
    }
}
/// A screenshot shows the whole desktop in physical pixels. The stream is the
/// part of the desktop that was shared, in logical ones.
fn map_to_stream(
    viewport: &ComputerViewport,
    stream: &Stream,
    desktop: Option<Rect>,
    (x, y): (f64, f64),
) -> Result<(f64, f64), String> {
    let Some((width, height)) = stream.size.filter(|(w, h)| *w > 0 && *h > 0) else {
        return Ok((x, y));
    };
    let shared = stream.position.map(|(left, top)| Rect {
        x: left,
        y: top,
        width,
        height,
    });
    let desktop = desktop.or(shared).unwrap_or(Rect {
        x: 0,
        y: 0,
        width,
        height,
    });
    let shared = shared.unwrap_or(desktop);
    let scale =
        |logical: i32, physical: u32| f64::from(logical.max(1)) / f64::from(physical.max(1));
    let x = f64::from(desktop.x - shared.x) + x * scale(desktop.width, viewport.width);
    let y = f64::from(desktop.y - shared.y) + y * scale(desktop.height, viewport.height);
    let (width, height) = (f64::from(shared.width), f64::from(shared.height));
    // Sizes are rounded, so the far edge may be a pixel out.
    if !(-1.0..=width + 1.0).contains(&x) || !(-1.0..=height + 1.0).contains(&y) {
        return Err(
            "that point is on a screen that was not shared with Brazier. Request access again and share the whole workspace"
                .into(),
        );
    }
    Ok((x.clamp(0.0, width - 1.0), y.clamp(0.0, height - 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport(width: u32, height: u32) -> ComputerViewport {
        ComputerViewport {
            width,
            height,
            device_pixel_ratio: None,
        }
    }

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn kde_steps_are_tenths_of_a_wheel_click() {
        assert_eq!(wheel_steps(400.0, false), 3);
        assert_eq!(wheel_steps(400.0, true), 33);
        assert_eq!(wheel_steps(-120.0, true), -10);
    }

    #[test]
    fn screenshot_pixels_become_logical_stream_positions() {
        let shared = |position, size| Stream {
            node: 1,
            position,
            size: Some(size),
        };
        // One monitor at 200%.
        let stream = shared(Some((0, 0)), (640, 400));
        for desktop in [Some(rect(0, 0, 640, 400)), None] {
            assert_eq!(
                map_to_stream(&viewport(1280, 800), &stream, desktop, (320.0, 200.0)),
                Ok((160.0, 100.0))
            );
        }
        // The whole desktop: its largest scale, 150%, applies to all of it.
        assert_eq!(
            map_to_stream(
                &viewport(3840, 1200),
                &shared(None, (2560, 800)),
                Some(rect(0, 0, 2560, 800)),
                (3000.0, 600.0)
            ),
            Ok((2000.0, 400.0))
        );
        // Only the right one of two monitors.
        let right = shared(Some((1280, 0)), (1280, 800));
        let both = Some(rect(0, 0, 2560, 800));
        assert_eq!(
            map_to_stream(&viewport(2560, 800), &right, both, (1400.0, 50.0)),
            Ok((120.0, 50.0))
        );
        assert!(map_to_stream(&viewport(2560, 800), &right, both, (600.0, 50.0)).is_err());
        // The far edge stays on the screen.
        assert_eq!(
            map_to_stream(&viewport(1280, 800), &stream, None, (1280.0, 800.0)),
            Ok((639.0, 399.0))
        );
    }
}
