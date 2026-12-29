//! Network access for pairing, opened on demand by the local desktop app.
//!
//! A desktop daemon normally listens on loopback only. Creating a pairing
//! invite asks it to also serve the pinned self-signed HTTPS certificate on
//! the configured port of every interface, without a restart, whichever
//! desktop app started it. The choice is kept in the data directory, so the
//! next launch by either app reopens the listener while paired devices or
//! open invites remain.

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex, task::JoinHandle};

use crate::{db::Database, local_daemon::DiscoveryPublisher, tls};

pub const DEFAULT_PORT: u16 = 7614;
const STATE_FILE: &str = "remote-access.json";
/// Told whenever the listener for other devices opens, closes or changes.
pub(crate) static LISTENER_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub enabled: bool,
    pub port: u16,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_PORT,
        }
    }
}

fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join(STATE_FILE)
}

pub fn load(data_dir: &Path) -> Saved {
    std::fs::read(state_path(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
        .filter(|saved| saved.port != 0)
        .unwrap_or_default()
}

pub fn save(data_dir: &Path, saved: Saved) -> anyhow::Result<()> {
    let path = state_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&saved)?)
        .with_context(|| format!("write {}", temporary.display()))?;
    std::fs::rename(&temporary, &path).with_context(|| format!("replace {}", path.display()))
}

/// Whether any device still needs the listener: an unrevoked client or an
/// invite that can still be claimed.
pub async fn still_needed(db: &Database) -> anyhow::Result<bool> {
    if db
        .list_api_clients()
        .await?
        .iter()
        .any(|client| client.revoked_at.is_none() && !client.is_app_key())
    {
        return Ok(true);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    Ok(db.list_pairing_requests().await?.iter().any(|pairing| {
        pairing.consumed_at.is_none()
            && pairing.expires_at > now
            && pairing.attempts < pairing.max_attempts
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// Saved so later launches reopen the listener.
    pub enabled: bool,
    /// Other devices can reach this daemon now.
    pub listening: bool,
    pub port: Option<u16>,
    pub tls_certificate_sha256: Option<String>,
    pub tls_local_addresses: Vec<std::net::IpAddr>,
    /// The launching app opened the network listener itself; change it there.
    pub managed_by_launcher: bool,
    pub can_repair: bool,
    pub identity_damaged: bool,
}

struct Open {
    port: u16,
    sha256: String,
    task: JoinHandle<()>,
    accept_task: JoinHandle<()>,
    connections: Arc<tls::Connections>,
}

#[derive(Default)]
pub(crate) struct SharedApi(std::sync::Mutex<Option<(Access, tls::Connections)>>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Network,
    Loopback,
}

impl SharedApi {
    pub(crate) fn authorize(&self, connection: &tls::Connection, direct_loopback: bool) -> bool {
        let state = self.0.lock().unwrap();
        if let Some((access, connections)) = state.as_ref()
            && (*access == Access::Network || direct_loopback)
        {
            connections.insert(connection);
            true
        } else {
            false
        }
    }

    fn set_access(&self, access: Option<Access>) {
        let mut state = self.0.lock().unwrap();
        if state.as_ref().map(|(access, _)| *access) == access {
            return;
        }
        if let Some((_, connections)) = state.take() {
            connections.close();
        }
        *state = access.map(|access| (access, tls::Connections::default()));
    }
}

const LOOPBACK_PORT: &str = "desktop_loopback_port";
const OPENAI_SERVER: &str = "desktop_openai_server";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct OpenAiServer {
    pub enabled: bool,
    pub localhost_only: bool,
    pub require_api_key: bool,
    pub port: u16,
    #[serde(default)]
    pub allow_insecure_remote: bool,
}

#[derive(Clone)]
pub(crate) struct NoKeyLoopback;

/// What the local OpenAI-compatible listener does with a request.
#[derive(Debug, PartialEq, Eq)]
enum LoopbackGate {
    /// Served as the owner without a key.
    Keyless,
    /// Served, with the usual key check.
    Keyed,
    Refuse(axum::http::StatusCode),
}

/// The local listener serves the OpenAI-compatible `/v1/*` endpoints and
/// nothing else, keyless or not: a keyless request is served as the owner, so
/// it must not reach conversations, memories, users or agent approvals.
///
/// A keyless request must also name a loopback host. A web page that points
/// its own domain at 127.0.0.1 (DNS rebinding) is same-origin to the browser,
/// so CORS does not stop it, but its requests still carry that domain as Host.
fn loopback_gate(no_key: bool, req: &axum::extract::Request) -> LoopbackGate {
    if !req.uri().path().starts_with("/v1/") {
        return LoopbackGate::Refuse(axum::http::StatusCode::NOT_FOUND);
    }
    if !no_key {
        return LoopbackGate::Keyed;
    }
    let host = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| req.uri().host());
    if host.is_some_and(is_loopback_host) {
        LoopbackGate::Keyless
    } else {
        LoopbackGate::Refuse(axum::http::StatusCode::MISDIRECTED_REQUEST)
    }
}

/// `localhost`, or a loopback address, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        // [::1] or [::1]:port
        rest.split(']').next().unwrap_or_default()
    } else {
        host.rsplit_once(':')
            .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
            .map_or(host, |(name, _)| name)
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

struct Loopback {
    port: u16,
    require_key: Arc<AtomicBool>,
    connections: Arc<tls::Connections>,
    task: JoinHandle<()>,
}

pub struct RemoteAccess {
    loopback: Mutex<Option<Loopback>>,
    data_dir: PathBuf,
    router: axum::Router,
    /// The main listener's port and certificate when it already serves other devices.
    primary: Option<(u16, String)>,
    recovery_listener: Option<RecoveryListener>,
    discovery: Option<DiscoveryPublisher>,
    open: Mutex<Option<Open>>,
    configuring: Mutex<()>,
    network_listening: Arc<AtomicBool>,
    allow_remote_plaintext: tls::PlaintextPolicy,
    shared_api: Arc<SharedApi>,
}

struct RecoveryListener {
    address: SocketAddr,
    allow_remote_plaintext: bool,
    service_ready: Option<PathBuf>,
}

static CONTROLLER: OnceLock<RemoteAccess> = OnceLock::new();

pub fn install(controller: RemoteAccess) -> &'static RemoteAccess {
    CONTROLLER.get_or_init(|| controller)
}

pub fn controller() -> Option<&'static RemoteAccess> {
    CONTROLLER.get()
}

impl RemoteAccess {
    pub fn new(
        data_dir: PathBuf,
        router: axum::Router,
        primary: Option<(u16, String)>,
        discovery: Option<DiscoveryPublisher>,
    ) -> Self {
        let network_listening = Arc::new(AtomicBool::new(primary.is_some()));
        Self {
            data_dir,
            router,
            primary,
            recovery_listener: None,
            discovery,
            open: Mutex::new(None),
            loopback: Mutex::new(None),
            configuring: Mutex::new(()),
            network_listening,
            allow_remote_plaintext: tls::PlaintextPolicy::new(false),
            shared_api: Arc::default(),
        }
    }

    pub fn with_recovery_listener(
        mut self,
        address: SocketAddr,
        allow_remote_plaintext: bool,
        service_ready: Option<PathBuf>,
    ) -> Self {
        self.recovery_listener = Some(RecoveryListener {
            address,
            allow_remote_plaintext,
            service_ready,
        });
        self
    }

    pub async fn loopback_port(&self) -> Option<u16> {
        self.loopback
            .lock()
            .await
            .as_ref()
            .filter(|api| !api.task.is_finished())
            .map(|api| api.port)
    }

    /// A stable address for other apps on this computer. Keep the private desktop
    /// connection and any HTTPS pairing listener alive across port changes.
    pub async fn set_loopback(&self, db: &Database, port: Option<u16>) -> anyhow::Result<()> {
        self.set_loopback_auth(db, port, true).await
    }

    async fn set_loopback_auth(
        &self,
        db: &Database,
        port: Option<u16>,
        require_key: bool,
    ) -> anyhow::Result<()> {
        let mut active = self.loopback.lock().await;
        if let Some(current) = active.as_ref()
            && Some(current.port) == port
            && !current.task.is_finished()
        {
            current.require_key.store(require_key, Ordering::SeqCst);
            return Ok(());
        }
        let listener = if let Some(port) = port {
            anyhow::ensure!(port > 0, "choose a port between 1 and 65535");
            Some((
                port,
                tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                    .await
                    .with_context(|| format!("local port {port} is unavailable"))?,
            ))
        } else {
            None
        };
        // Bind before persisting. A port collision leaves the previous API usable.
        db.set_application_preference(LOOPBACK_PORT, &serde_json::json!({"port":port}))
            .await?;
        if let Some(previous) = active.take() {
            previous.task.abort();
            let _ = previous.task.await;
            previous.connections.close();
        }
        if let Some((port, listener)) = listener {
            let require_key = Arc::new(AtomicBool::new(require_key));
            let auth = require_key.clone();
            let network = self.network_listening.clone();
            let app = self.router.clone().layer(axum::middleware::from_fn(
                move |mut req: axum::extract::Request, next: axum::middleware::Next| {
                    let no_key = !auth.load(Ordering::SeqCst) && !network.load(Ordering::SeqCst);
                    async move {
                        use axum::response::IntoResponse;
                        match loopback_gate(no_key, &req) {
                            LoopbackGate::Keyless => {
                                req.extensions_mut().insert(NoKeyLoopback);
                                next.run(req).await
                            }
                            LoopbackGate::Keyed => next.run(req).await,
                            LoopbackGate::Refuse(status) => status.into_response(),
                        }
                    }
                },
            ));
            let listener =
                tls::TrackedListener::new(tls::DaemonListener::new(listener, None, false)?);
            let connections = listener.connections();
            let task = tokio::spawn(async move {
                if let Err(error) = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<tls::Connection>(),
                )
                .await
                {
                    tracing::warn!(%error, "local API stopped");
                }
            });
            *active = Some(Loopback {
                port,
                require_key,
                connections,
                task,
            });
        }
        Ok(())
    }

    pub async fn server_settings(&self, db: &Database) -> anyhow::Result<OpenAiServer> {
        if let Some(value) = db.application_preference(OPENAI_SERVER).await? {
            return Ok(serde_json::from_value(value)?);
        }
        let port = self.loopback_port().await;
        Ok(OpenAiServer {
            enabled: port.is_some(),
            localhost_only: true,
            require_api_key: true,
            port: port.unwrap_or(DEFAULT_PORT),
            allow_insecure_remote: false,
        })
    }

    pub async fn configure_server(
        &self,
        db: &Database,
        mut settings: OpenAiServer,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            settings.port > 0,
            "Server port must be between 1 and 65535."
        );
        anyhow::ensure!(
            !settings.enabled || settings.localhost_only || settings.require_api_key,
            "A non-loopback server must require an API key."
        );
        settings.allow_insecure_remote &= !settings.localhost_only;
        let _guard = self.configuring.lock().await;
        if let Some((port, _)) = self.primary {
            anyhow::bail!(
                "This listener is managed by the app that started the daemon on port {port}."
            );
        }
        anyhow::ensure!(
            self.recovery_listener.is_none(),
            "This listener is managed by the app that started the daemon."
        );
        let previous = self.server_settings(db).await?;
        let result = async {
            self.apply_server(db, settings).await?;
            db.set_application_preference(OPENAI_SERVER, &serde_json::to_value(settings)?)
                .await
        }
        .await;
        if let Err(error) = result {
            if let Err(rollback) = self.apply_server(db, previous).await {
                tracing::warn!(%rollback, "could not restore OpenAI server settings");
            }
            return Err(error);
        }
        Ok(())
    }

    async fn apply_server(&self, db: &Database, settings: OpenAiServer) -> anyhow::Result<()> {
        let status = self.status().await;
        let paired = status.enabled && still_needed(db).await?;
        if settings.enabled && !settings.localhost_only {
            anyhow::ensure!(
                !paired || status.port == Some(settings.port),
                "Paired devices still use port {}.",
                status.port.unwrap_or(DEFAULT_PORT)
            );
            if self.loopback_port().await == Some(settings.port) {
                self.set_loopback(db, None).await?;
            }
            if !paired && status.enabled && status.port != Some(settings.port) {
                self.disable().await?;
            }
            self.enable(Some(settings.port)).await?;
            self.shared_api.set_access(Some(Access::Network));
            self.allow_remote_plaintext
                .set(settings.allow_insecure_remote);
            self.set_loopback(db, None).await?;
        } else {
            let shared_loopback = settings.enabled && paired && status.port == Some(settings.port);
            self.shared_api
                .set_access(shared_loopback.then_some(Access::Loopback));
            self.allow_remote_plaintext.set(false);
            if !paired && status.enabled {
                self.disable().await?;
            }
            let port = (settings.enabled && !shared_loopback).then_some(settings.port);
            self.set_loopback_auth(db, port, settings.require_api_key)
                .await?;
        }
        Ok(())
    }

    pub async fn status(&self) -> Status {
        let saved = load(&self.data_dir);
        if let Some((port, sha256)) = &self.primary {
            return Status {
                enabled: true,
                listening: true,
                port: Some(*port),
                tls_certificate_sha256: Some(sha256.clone()),
                tls_local_addresses: tls::certified_local_addresses(&self.data_dir, sha256),
                managed_by_launcher: true,
                can_repair: false,
                identity_damaged: false,
            };
        }
        let open = self.open.lock().await;
        let recovery_port = self
            .recovery_listener
            .as_ref()
            .map(|recovery| recovery.address.port());
        Status {
            enabled: saved.enabled || recovery_port.is_some(),
            listening: open.is_some(),
            port: Some(
                open.as_ref()
                    .map_or(recovery_port.unwrap_or(saved.port), |open| open.port),
            ),
            tls_certificate_sha256: open.as_ref().map(|open| open.sha256.clone()),
            tls_local_addresses: open.as_ref().map_or_else(Vec::new, |open| {
                tls::certified_local_addresses(&self.data_dir, &open.sha256)
            }),
            managed_by_launcher: recovery_port.is_some(),
            can_repair: (recovery_port.is_none() || open.is_none())
                && tls::repair_available(&self.data_dir),
            identity_damaged: open.is_none() && tls::identity_damaged(&self.data_dir),
        }
    }

    /// The certificate other devices are currently served, if any.
    pub async fn certificate(&self) -> Option<String> {
        self.status().await.tls_certificate_sha256
    }

    pub async fn enable(&self, port: Option<u16>) -> anyhow::Result<Status> {
        if self.primary.is_some() || self.recovery_listener.is_some() {
            return Ok(self.status().await);
        }
        let saved = load(&self.data_dir);
        let mut open = self.open.lock().await;
        // Paired devices and open invites already point at the saved port, so a
        // requested port only applies the first time the listener is enabled.
        let mut port = match open.as_ref() {
            Some(current) => current.port,
            None if saved.enabled => saved.port,
            None => port.unwrap_or(saved.port),
        };
        anyhow::ensure!(port != 0, "choose a port between 1 and 65535");
        if open.is_none() && !saved.enabled && self.loopback_port().await == Some(port) {
            port = if port == DEFAULT_PORT {
                DEFAULT_PORT + 1
            } else {
                DEFAULT_PORT
            };
        }
        {
            if open.is_none() {
                let listener = tokio::net::TcpListener::bind(SocketAddr::new(
                    Ipv4Addr::UNSPECIFIED.into(),
                    port,
                ))
                .await
                .with_context(|| format!("port {port} is unavailable for other devices"))?;
                let router = self
                    .router
                    .clone()
                    .layer(axum::Extension(self.shared_api.clone()));
                *open = Some(self.serve_network(
                    listener,
                    router,
                    self.allow_remote_plaintext.clone(),
                )?);
            }
            save(
                &self.data_dir,
                Saved {
                    enabled: true,
                    port,
                },
            )?;
        }
        drop(open);
        self.republish().await;
        Ok(self.status().await)
    }

    pub async fn disable(&self) -> anyhow::Result<Status> {
        let saved = load(&self.data_dir);
        if saved.enabled {
            save(
                &self.data_dir,
                Saved {
                    enabled: false,
                    ..saved
                },
            )?;
        }
        if self.primary.is_none() && self.recovery_listener.is_none() {
            self.shared_api.set_access(None);
            let mut active = self.open.lock().await;
            if let Some(open) = active.take() {
                open.accept_task.abort();
                open.task.abort();
                let _ = open.accept_task.await;
                let _ = open.task.await;
                open.connections.close();
            }
            self.network_listening.store(false, Ordering::SeqCst);
            self.allow_remote_plaintext.set(false);
            drop(active);
            self.republish().await;
        }
        Ok(self.status().await)
    }

    pub(crate) async fn enable_from_connections(
        &self,
        port: Option<u16>,
    ) -> anyhow::Result<Status> {
        let _guard = self.configuring.lock().await;
        self.enable(port).await
    }

    pub async fn disable_from_connections(&self, db: &Database) -> anyhow::Result<Status> {
        let _guard = self.configuring.lock().await;
        db.cancel_pending_pairings().await?;
        let settings = self.server_settings(db).await?;
        if still_needed(db).await? || (settings.enabled && !settings.localhost_only) {
            return Ok(self.status().await);
        }
        self.disable().await
    }

    pub(crate) async fn repair(
        &self,
        db: &Database,
        requests: &crate::active_requests::ClientRequests,
        runtime: &crate::engine::Runtime,
    ) -> anyhow::Result<()> {
        let _guard = self.configuring.lock().await;
        anyhow::ensure!(
            self.primary.is_none()
                && (self.recovery_listener.is_none() || self.open.lock().await.is_none()),
            "This listener is managed by the app that started the daemon."
        );
        anyhow::ensure!(
            tls::repair_available(&self.data_dir),
            "There is no existing pairing certificate."
        );
        let (settings, recovery) = if let Some(recovery) = &self.recovery_listener {
            let listener = tokio::net::TcpListener::bind(recovery.address)
                .await
                .with_context(|| {
                    format!(
                        "restore the configured network listener on {}",
                        recovery.address
                    )
                })?;
            (None, Some((recovery, listener)))
        } else {
            (Some(self.server_settings(db).await?), None)
        };
        tls::rotate(&self.data_dir)?;
        if settings.is_some() {
            self.disable().await?;
        }
        let reset = db.reset_pairing().await;
        if let Ok(ids) = &reset {
            crate::disconnect_revoked_clients(requests, runtime, ids).await;
        }
        if let Some(settings) = settings {
            let restored = self.apply_server(db, settings).await;
            reset?;
            restored?;
        } else if let Some((recovery, listener)) = recovery {
            reset?;
            self.restore_launch_listener(recovery, listener).await?;
        }
        Ok(())
    }

    /// Reopen the saved listener at launch, or forget it once nothing needs it.
    pub async fn restore(&self, db: &Database) {
        if self.recovery_listener.is_some() {
            return;
        }
        if self.primary.is_none()
            && let Ok(Some(value)) = db.application_preference(OPENAI_SERVER).await
            && let Ok(mut settings) = serde_json::from_value::<OpenAiServer>(value)
        {
            if !settings.localhost_only && !load(&self.data_dir).enabled {
                settings.enabled = false;
            }
            if let Err(error) = self.apply_server(db, settings).await {
                tracing::warn!(%error, "could not reopen OpenAI server");
            }
            if settings.enabled && !settings.localhost_only {
                return;
            }
        } else if let Ok(Some(pref)) = db.application_preference(LOOPBACK_PORT).await
            && let Some(port) = pref["port"].as_u64().and_then(|n| u16::try_from(n).ok())
            && let Err(error) = self.set_loopback(db, Some(port)).await
        {
            tracing::warn!(%error, "could not reopen local API");
        }
        let saved = load(&self.data_dir);
        if !saved.enabled {
            return;
        }
        match still_needed(db).await {
            Ok(true) if self.primary.is_some() => {}
            Ok(true) => {
                if let Err(error) = self.enable(Some(saved.port)).await {
                    tracing::warn!(error = %format!("{error:#}"), "could not reopen the pairing listener; paired devices reconnect after it opens");
                }
            }
            Ok(false) => {
                if let Err(error) = self.disable().await {
                    tracing::warn!(%error, "could not forget the unused pairing listener");
                }
            }
            Err(error) => tracing::warn!(%error, "could not check paired devices"),
        }
    }

    async fn restore_launch_listener(
        &self,
        recovery: &RecoveryListener,
        listener: tokio::net::TcpListener,
    ) -> anyhow::Result<()> {
        let address = listener.local_addr()?;
        *self.open.lock().await = Some(self.serve_network(
            listener,
            self.router.clone(),
            tls::PlaintextPolicy::new(recovery.allow_remote_plaintext),
        )?);
        if let Some(path) = &recovery.service_ready {
            if let Err(error) =
                crate::service::write_ready_descriptor(path, &format!("http://{address}"))
            {
                tracing::warn!(%error, "could not publish recovered service readiness");
            } else if let Err(error) = std::fs::remove_file(crate::service::repair_proof_path(path))
            {
                tracing::warn!(%error, "could not remove service repair proof");
            }
        }
        self.republish().await;
        Ok(())
    }

    fn serve_network(
        &self,
        listener: tokio::net::TcpListener,
        router: axum::Router,
        plaintext: tls::PlaintextPolicy,
    ) -> anyhow::Result<Open> {
        let port = listener.local_addr()?.port();
        let certificate = tls::load_or_create(&self.data_dir)?;
        let mut listener = tls::DaemonListener::with_plaintext_policy(
            listener,
            Some(certificate.acceptor),
            plaintext,
        )?;
        let accept_task = listener.take_accept_task();
        let listener = tls::TrackedListener::new(listener);
        let connections = listener.connections();
        self.network_listening.store(true, Ordering::SeqCst);
        tracing::info!(port, sha256 = %certificate.sha256, "serving HTTPS to other devices");
        let task = tokio::spawn(async move {
            if let Err(error) = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<tls::Connection>(),
            )
            .await
            {
                tracing::warn!(%error, "network listener stopped");
            }
        });
        Ok(Open {
            port,
            sha256: certificate.sha256,
            task,
            accept_task,
            connections,
        })
    }

    async fn republish(&self) {
        LISTENER_CHANGED.notify_one();
        let Some(discovery) = &self.discovery else {
            return;
        };
        let sha256 = self.certificate().await;
        if let Err(error) = discovery.publish(sha256.as_deref()) {
            tracing::warn!(%error, "could not update the desktop readiness descriptor");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(no_key: bool, path: &str, host: Option<&str>) -> LoopbackGate {
        let mut request = axum::http::Request::builder().uri(path);
        if let Some(host) = host {
            request = request.header("host", host);
        }
        loopback_gate(no_key, &request.body(axum::body::Body::empty()).unwrap())
    }

    #[test]
    fn keyless_local_access_is_limited_to_the_model_endpoints() {
        use axum::http::StatusCode;
        assert_eq!(
            gate(true, "/v1/models", Some("127.0.0.1:7614")),
            LoopbackGate::Keyless
        );
        assert_eq!(
            gate(true, "/v1/chat/completions", Some("localhost:7614")),
            LoopbackGate::Keyless
        );
        assert_eq!(
            gate(true, "/v1/models", Some("[::1]:7614")),
            LoopbackGate::Keyless
        );
        // The management API is not served without a key.
        for path in ["/api/v1/conversations", "/api/v1/daemon/info", "/health"] {
            assert_eq!(
                gate(true, path, Some("127.0.0.1:7614")),
                LoopbackGate::Refuse(StatusCode::NOT_FOUND)
            );
        }
        // A rebinding page names its own domain as the host.
        assert_eq!(
            gate(true, "/v1/models", Some("evil.example:7614")),
            LoopbackGate::Refuse(StatusCode::MISDIRECTED_REQUEST)
        );
        assert_eq!(
            gate(true, "/v1/models", Some("127.0.0.1.evil.example")),
            LoopbackGate::Refuse(StatusCode::MISDIRECTED_REQUEST)
        );
        assert_eq!(
            gate(true, "/v1/models", None),
            LoopbackGate::Refuse(StatusCode::MISDIRECTED_REQUEST)
        );
        // With a key required, the key check decides and the host does not.
        assert_eq!(
            gate(false, "/v1/models", Some("evil.example")),
            LoopbackGate::Keyed
        );
        assert_eq!(
            gate(false, "/api/v1/conversations", Some("127.0.0.1")),
            LoopbackGate::Refuse(StatusCode::NOT_FOUND)
        );
    }

    #[test]
    fn saved_choice_round_trips_and_defaults_to_closed() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Saved::default());
        save(
            dir.path(),
            Saved {
                enabled: true,
                port: 9000,
            },
        )
        .unwrap();
        assert_eq!(
            load(dir.path()),
            Saved {
                enabled: true,
                port: 9000
            }
        );
        std::fs::write(state_path(dir.path()), b"{\"enabled\":true,\"port\":0}").unwrap();
        assert_eq!(load(dir.path()), Saved::default());
    }

    #[tokio::test]
    async fn opens_and_closes_an_https_listener_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let controller = RemoteAccess::new(dir.path().to_owned(), axum::Router::new(), None, None);
        let status = controller.enable(Some(port)).await.unwrap();
        assert!(status.enabled && status.listening);
        assert_eq!(status.port, Some(port));
        assert_eq!(
            status.tls_certificate_sha256.as_ref().map(String::len),
            Some(64)
        );
        assert!(load(dir.path()).enabled);
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let again = controller
            .enable(Some(port.wrapping_add(1).max(1)))
            .await
            .unwrap();
        assert_eq!(
            again.port,
            Some(port),
            "devices keep the port they paired on"
        );
        let closed = controller.disable().await.unwrap();
        let local = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        assert_eq!(local.local_addr().unwrap().port(), port);
        assert!(!closed.enabled && !closed.listening);
        assert_eq!(closed.tls_certificate_sha256, None);
        assert!(!load(dir.path()).enabled);
    }

    #[tokio::test]
    async fn a_launcher_owned_network_listener_is_reported_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let controller = RemoteAccess::new(
            dir.path().to_owned(),
            axum::Router::new(),
            Some((7614, "ab".repeat(32))),
            None,
        );
        let status = controller.disable().await.unwrap();
        assert!(status.listening && status.managed_by_launcher);
        assert_eq!(status.port, Some(7614));
    }

    #[tokio::test]
    async fn repair_replaces_the_pinned_identity_and_revokes_pairing_but_not_app_keys() {
        use crate::client_auth::ClientScope;
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).await.unwrap();
        let invite = db
            .create_pairing_request("Tablet", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let device = db
            .claim_pairing_request(&invite.request.id, &invite.code)
            .await
            .unwrap();
        let pending = db
            .create_pairing_request("Phone", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let app = db.create_app_key("App").await.unwrap();
        let before = tls::load_or_create(dir.path()).unwrap().sha256;
        let controller = RemoteAccess::new(dir.path().to_owned(), axum::Router::new(), None, None);
        assert!(controller.status().await.can_repair);
        let requests = crate::active_requests::ClientRequests::default();
        let runtime = crate::engine::Runtime::new(dir.path().to_owned(), reqwest::Client::new());
        let mut permit = requests.register(&device.client.id);
        controller.repair(&db, &requests, &runtime).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), permit.cancelled())
            .await
            .unwrap();
        assert_ne!(before, tls::load_or_create(dir.path()).unwrap().sha256);
        assert!(
            db.authenticate_api_client(&device.api_key)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.authenticate_api_client(&app.api_key)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.claim_pairing_request(&pending.request.id, &pending.code)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn occupied_recovery_address_preserves_the_identity_and_pairings() {
        use crate::client_auth::ClientScope;
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).await.unwrap();
        let invite = db
            .create_pairing_request("Tablet", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let device = db
            .claim_pairing_request(&invite.request.id, &invite.code)
            .await
            .unwrap();
        let pending = db
            .create_pairing_request("Phone", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        std::fs::create_dir(dir.path().join("tls")).unwrap();
        std::fs::write(dir.path().join("tls/daemon-key-v3.der"), b"damaged").unwrap();
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let controller = RemoteAccess::new(dir.path().to_owned(), axum::Router::new(), None, None)
            .with_recovery_listener(occupied.local_addr().unwrap(), false, None);
        let requests = crate::active_requests::ClientRequests::default();
        let runtime = crate::engine::Runtime::new(dir.path().to_owned(), reqwest::Client::new());
        let error = controller
            .repair(&db, &requests, &runtime)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("restore the configured network listener")
        );
        assert!(controller.status().await.identity_damaged);
        assert!(
            db.authenticate_api_client(&device.api_key)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.claim_pairing_request(&pending.request.id, &pending.code)
                .await
                .is_ok()
        );
        drop(occupied);
        controller.repair(&db, &requests, &runtime).await.unwrap();
        assert!(controller.status().await.listening);
    }

    #[tokio::test]
    async fn failed_rotation_leaves_pairing_and_the_listener_intact() {
        use crate::client_auth::ClientScope;
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).await.unwrap();
        let invite = db
            .create_pairing_request("Tablet", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let device = db
            .claim_pairing_request(&invite.request.id, &invite.code)
            .await
            .unwrap();
        let pending = db
            .create_pairing_request("Phone", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let port = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let controller = RemoteAccess::new(dir.path().to_owned(), axum::Router::new(), None, None);
        let before = controller.enable(Some(port)).await.unwrap();
        std::fs::create_dir(dir.path().join("tls/daemon-identity-v4.json")).unwrap();
        let requests = crate::active_requests::ClientRequests::default();
        let runtime = crate::engine::Runtime::new(dir.path().to_owned(), reqwest::Client::new());

        assert!(controller.repair(&db, &requests, &runtime).await.is_err());
        let after = controller.status().await;
        assert!(after.enabled && after.listening);
        assert_eq!(before.tls_certificate_sha256, after.tls_certificate_sha256);
        assert!(
            db.authenticate_api_client(&device.api_key)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.claim_pairing_request(&pending.request.id, &pending.code)
                .await
                .is_ok()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn repair_stops_a_paired_devices_voice_session_but_keeps_an_app_keys() {
        use std::os::unix::fs::PermissionsExt as _;

        use crate::client_auth::ClientScope;
        use brazier_runtime::voice::VoiceSessionRequest;

        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).await.unwrap();
        let invite = db
            .create_pairing_request("Tablet", &[ClientScope::Inference], 60)
            .await
            .unwrap();
        let device = db
            .claim_pairing_request(&invite.request.id, &invite.code)
            .await
            .unwrap();
        let app = db.create_app_key("App").await.unwrap();
        tls::load_or_create(dir.path()).unwrap();
        let controller = RemoteAccess::new(dir.path().to_owned(), axum::Router::new(), None, None);
        let requests = crate::active_requests::ClientRequests::default();
        let runtime = crate::engine::Runtime::new(dir.path().to_owned(), reqwest::Client::new());
        let interpreter = dir.path().join("fake-python");
        std::fs::write(
            &interpreter,
            r#"#!/bin/sh
if [ "$1" = "-c" ]; then
    case "$2" in
        *brazier_fish_mlx*) exit 1 ;;
    esac
    exit 0
fi
while [ "$1" != "--port" ]; do shift; done
port="$2"
exec python3 -c '
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
    def log_message(self, *args):
        pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
' "$port"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&interpreter, std::fs::Permissions::from_mode(0o700)).unwrap();

        for (owner_client_id, should_survive) in [(device.client.id, false), (app.client.id, true)]
        {
            {
                let voice = runtime.voice_state().await;
                voice
                    .sessions
                    .create_session(VoiceSessionRequest {
                        owner_client_id,
                        python: &interpreter,
                        model_path: None,
                        model_ref: None,
                        persona_text: "Test".into(),
                        hf_token: None,
                        profile: None,
                    })
                    .await
                    .unwrap();
            }
            controller.repair(&db, &requests, &runtime).await.unwrap();
            let voice = runtime.voice_state().await;
            assert_eq!(
                voice.sessions.active_session().await.is_some(),
                should_survive
            );
        }
    }
}
