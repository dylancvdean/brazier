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
    pub tls_advertised_address: Option<std::net::IpAddr>,
    pub tls_address_mismatch: bool,
    /// The launching app opened the network listener itself; change it there.
    pub managed_by_launcher: bool,
    pub bound_to_single_address: bool,
}

struct Open {
    port: u16,
    certificate: tls::LiveCertificate,
    task: JoinHandle<()>,
    accept_task: JoinHandle<()>,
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

struct Loopback {
    port: u16,
    require_key: Arc<AtomicBool>,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<()>,
}

pub struct RemoteAccess {
    loopback: Mutex<Option<Loopback>>,
    data_dir: PathBuf,
    router: axum::Router,
    /// The main listener's port and certificate when it already serves other devices.
    primary: Option<(SocketAddr, tls::LiveCertificate)>,
    discovery: Option<DiscoveryPublisher>,
    open: Mutex<Option<Open>>,
    configuring: Mutex<()>,
    network_listening: Arc<AtomicBool>,
    allow_remote_plaintext: tls::PlaintextPolicy,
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
        primary: Option<(SocketAddr, tls::LiveCertificate)>,
        discovery: Option<DiscoveryPublisher>,
    ) -> Self {
        let network_listening = Arc::new(AtomicBool::new(primary.is_some()));
        Self {
            data_dir,
            router,
            primary,
            discovery,
            open: Mutex::new(None),
            loopback: Mutex::new(None),
            configuring: Mutex::new(()),
            network_listening,
            allow_remote_plaintext: tls::PlaintextPolicy::new(false),
        }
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
        if let Some(mut previous) = active.take() {
            previous.require_key.store(true, Ordering::SeqCst);
            // Stop accepting connections and drain keep-alive clients. A long
            // in-flight generation may still finish after the port is closed.
            let _ = previous.shutdown.send(());
            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), &mut previous.task)
                .await;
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
                        if no_key {
                            req.extensions_mut().insert(NoKeyLoopback);
                            next.run(req).await
                        } else if req.uri().path().starts_with("/v1/") {
                            next.run(req).await
                        } else {
                            axum::http::StatusCode::NOT_FOUND.into_response()
                        }
                    }
                },
            ));
            let (shutdown, stop) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                if let Err(error) = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
                {
                    tracing::warn!(%error, "local API stopped");
                }
            });
            *active = Some(Loopback {
                port,
                require_key,
                shutdown,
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
        if let Some((address, _)) = &self.primary {
            anyhow::bail!(
                "This listener is managed by the app that started the daemon on port {}.",
                address.port()
            );
        }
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
            self.allow_remote_plaintext
                .set(settings.allow_insecure_remote);
            self.set_loopback(db, None).await?;
        } else {
            self.allow_remote_plaintext.set(false);
            if !paired && status.enabled {
                self.disable().await?;
            }
            let port = (settings.enabled && (!paired || status.port != Some(settings.port)))
                .then_some(settings.port);
            self.set_loopback_auth(db, port, settings.require_api_key)
                .await?;
        }
        Ok(())
    }

    pub async fn status(&self) -> Status {
        let saved = load(&self.data_dir);
        if let Some((address, certificate)) = &self.primary {
            let (advertised, certified, mismatch) = certificate.address_status(address.ip());
            return Status {
                enabled: true,
                listening: true,
                port: Some(address.port()),
                tls_certificate_sha256: Some(certificate.fingerprint()),
                tls_local_addresses: certified,
                tls_advertised_address: advertised,
                tls_address_mismatch: mismatch,
                managed_by_launcher: true,
                bound_to_single_address: !address.ip().is_unspecified(),
            };
        }
        let open = self.open.lock().await;
        let (advertised, certified, mismatch) = open.as_ref().map_or_else(
            || (None, Vec::new(), false),
            |open| {
                open.certificate
                    .address_status(Ipv4Addr::UNSPECIFIED.into())
            },
        );
        Status {
            enabled: saved.enabled,
            listening: open.is_some(),
            port: Some(open.as_ref().map_or(saved.port, |open| open.port)),
            tls_certificate_sha256: open.as_ref().map(|open| open.certificate.fingerprint()),
            tls_local_addresses: certified,
            tls_advertised_address: advertised,
            tls_address_mismatch: mismatch,
            managed_by_launcher: false,
            bound_to_single_address: false,
        }
    }

    /// The certificate other devices are currently served, if any.
    pub async fn certificate(&self) -> Option<String> {
        self.status().await.tls_certificate_sha256
    }

    pub async fn reissue_certificate(&self) -> anyhow::Result<Status> {
        let _guard = self.configuring.lock().await;
        if let Some((address, certificate)) = &self.primary {
            certificate.reissue(&self.data_dir, address.ip())?;
        } else {
            let open = self.open.lock().await;
            let open = open
                .as_ref()
                .context("Start the network listener before re-issuing its certificate")?;
            open.certificate
                .reissue(&self.data_dir, Ipv4Addr::UNSPECIFIED.into())?;
        }
        self.republish().await;
        Ok(self.status().await)
    }

    pub async fn enable(&self, port: Option<u16>) -> anyhow::Result<Status> {
        if self.primary.is_some() {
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
                let certificate = tls::LiveCertificate::new(tls::load_or_create(
                    &self.data_dir,
                    listener.local_addr()?.ip(),
                )?);
                let sha256 = certificate.fingerprint();
                let mut listener = tls::DaemonListener::with_plaintext_policy(
                    listener,
                    Some(certificate.clone()),
                    self.allow_remote_plaintext.clone(),
                )?;
                let accept_task = listener.take_accept_task();
                self.network_listening.store(true, Ordering::SeqCst);
                let router = self.router.clone();
                let task = tokio::spawn(async move {
                    if let Err(error) = axum::serve(
                        axum::serve::ListenerExt::tap_io(listener, |_| {}),
                        router.into_make_service_with_connect_info::<SocketAddr>(),
                    )
                    .await
                    {
                        tracing::warn!(%error, "pairing listener stopped");
                    }
                });
                if let Some(previous) = open.replace(Open {
                    port,
                    certificate,
                    task,
                    accept_task,
                }) {
                    previous.task.abort();
                    previous.accept_task.abort();
                }
                tracing::info!(port, %sha256, "serving HTTPS to other devices for pairing");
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
        if self.primary.is_none() {
            let mut active = self.open.lock().await;
            if let Some(open) = active.take() {
                open.accept_task.abort();
                open.task.abort();
                let _ = open.accept_task.await;
                let _ = open.task.await;
            }
            self.network_listening.store(false, Ordering::SeqCst);
            self.allow_remote_plaintext.set(false);
            drop(active);
            self.republish().await;
        }
        Ok(self.status().await)
    }

    pub async fn disable_from_connections(&self, db: &Database) -> anyhow::Result<Status> {
        let _guard = self.configuring.lock().await;
        if self.primary.is_none() {
            let mut settings = self.server_settings(db).await?;
            if settings.enabled && !settings.localhost_only {
                settings.enabled = false;
                settings.allow_insecure_remote = false;
                db.set_application_preference(OPENAI_SERVER, &serde_json::to_value(settings)?)
                    .await?;
            }
        }
        self.disable().await
    }

    /// Reopen the saved listener at launch, or forget it once nothing needs it.
    pub async fn restore(&self, db: &Database) {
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

    async fn republish(&self) {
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
            Some((
                "127.0.0.1:7614".parse().unwrap(),
                tls::LiveCertificate::new(
                    tls::load_or_create(dir.path(), Ipv4Addr::LOCALHOST.into()).unwrap(),
                ),
            )),
            None,
        );
        let status = controller.disable().await.unwrap();
        assert!(status.listening && status.managed_by_launcher);
        assert_eq!(status.port, Some(7614));
    }
}
