//! HTTPS for non-loopback listeners.
//!
//! The daemon keeps one self-signed certificate per data directory. Clients
//! never rely on a CA for it: pairing invites carry the certificate's SHA-256
//! fingerprint, and paired clients pin that exact certificate. The only key
//! exchange offered is the X25519 and ML-KEM-768 hybrid, so a recorded session
//! stays private unless both are broken. Each accepted
//! connection is sniffed so the same port also serves plaintext HTTP to
//! loopback callers (the desktop app) and, only when explicitly allowed, to
//! other devices.

use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::{Arc, Weak},
    task::{Context, Poll},
    time::Duration,
};

use anyhow::Context as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, watch},
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

const CERTIFICATE_FILE: &str = "daemon-certificate-v3.der";
const PREVIOUS_CERTIFICATE_FILE: &str = "daemon-certificate-v2.der";
const KEY_FILE: &str = "daemon-key-v3.der";
const PREVIOUS_KEY_FILE: &str = "daemon-key-v2.der";
const ROTATED_IDENTITY_FILE: &str = "daemon-identity-v4.json";
/// The certificate served while the key exchange was elliptic-curve only.
const CLASSICAL_FILES: [&str; 2] = ["daemon-certificate.der", "daemon-key.der"];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE_RECORD: u8 = 0x16;
const MAX_PENDING_HANDSHAKES: usize = 256;

pub struct DaemonCertificate {
    pub sha256: String,
    pub acceptor: TlsAcceptor,
}

/// Load the data directory's certificate, creating it on first use.
pub fn load_or_create(data_dir: &Path) -> anyhow::Result<DaemonCertificate> {
    let directory = data_dir.join("tls");
    let (certificate, key) = if repair_available(data_dir) {
        read_identity(&directory)
            .context("read daemon TLS identity; use Re-pair in Connections to replace it")?
    } else {
        std::fs::create_dir_all(&directory)?;
        let (certificate, key) = generate(advertised_address(
            active_interfaces().map(|interface| (interface.ip(), interface.name)),
        ))?;
        crate::service::write_new_private(&directory.join(KEY_FILE), &key)?;
        std::fs::write(directory.join(CERTIFICATE_FILE), &certificate)?;
        (certificate, key)
    };
    build_identity(certificate, key)
        .context("invalid daemon TLS identity; use Re-pair in Connections to replace it")
}

fn build_identity(certificate: Vec<u8>, key: Vec<u8>) -> anyhow::Result<DaemonCertificate> {
    let sha256 = hex::encode(Sha256::digest(&certificate));
    let provider = Arc::new(rustls::crypto::CryptoProvider {
        kx_groups: vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768],
        ..rustls::crypto::aws_lc_rs::default_provider()
    });
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("configure TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certificate)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )
        .context("load daemon TLS certificate")?;
    Ok(DaemonCertificate {
        sha256,
        acceptor: TlsAcceptor::from(Arc::new(config)),
    })
}

fn read_identity(directory: &Path) -> io::Result<(Vec<u8>, Vec<u8>)> {
    match std::fs::read(directory.join(ROTATED_IDENTITY_FILE)) {
        Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match std::fs::read(directory.join(CERTIFICATE_FILE)) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && !directory.join(KEY_FILE).exists() =>
        {
            Ok((
                std::fs::read(directory.join(PREVIOUS_CERTIFICATE_FILE))?,
                std::fs::read(directory.join(PREVIOUS_KEY_FILE))?,
            ))
        }
        Ok(der) => Ok((der, std::fs::read(directory.join(KEY_FILE))?)),
        Err(error) => Err(error),
    }
}

pub fn repair_available(data_dir: &Path) -> bool {
    [
        ROTATED_IDENTITY_FILE,
        CERTIFICATE_FILE,
        KEY_FILE,
        PREVIOUS_CERTIFICATE_FILE,
        PREVIOUS_KEY_FILE,
    ]
    .iter()
    .any(|name| data_dir.join("tls").join(name).symlink_metadata().is_ok())
}

pub(crate) fn identity_damaged(data_dir: &Path) -> bool {
    repair_available(data_dir)
        && read_identity(&data_dir.join("tls"))
            .map_err(anyhow::Error::from)
            .and_then(|(certificate, key)| build_identity(certificate, key))
            .is_err()
}

pub(crate) fn rotate(data_dir: &Path) -> anyhow::Result<()> {
    let directory = data_dir.join("tls");
    std::fs::create_dir_all(&directory)?;
    let identity = generate(advertised_address(
        active_interfaces().map(|interface| (interface.ip(), interface.name)),
    ))?;
    let mut file =
        tempfile::Builder::new().make_in(&directory, crate::service::open_new_private)?;
    serde_json::to_writer(file.as_file_mut(), &identity)?;
    file.as_file().sync_all()?;
    file.into_temp_path()
        .persist(directory.join(ROTATED_IDENTITY_FILE))?;
    Ok(())
}

/// Whether the certificate from before the hybrid key exchange is still on
/// disk. Credentials sent under it may have been recorded: revoke them, then
/// call `forget_classical`.
pub fn classical_remains(data_dir: &Path) -> bool {
    CLASSICAL_FILES
        .iter()
        .any(|name| data_dir.join("tls").join(name).exists())
}

/// Removes the certificate from before the hybrid key exchange.
pub fn forget_classical(data_dir: &Path) -> anyhow::Result<()> {
    for name in CLASSICAL_FILES {
        let path = data_dir.join("tls").join(name);
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

fn active_interfaces() -> impl Iterator<Item = if_addrs::Interface> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| interface.is_oper_up() && !interface.is_loopback())
}

fn advertised_address(mut interfaces: impl Iterator<Item = (IpAddr, String)>) -> Option<Ipv4Addr> {
    interfaces.find_map(|(ip, name)| {
        let prefixes: &[_] = if cfg!(windows) {
            &["Ethernet", "Wi-Fi"]
        } else {
            &["en", "eth", "wl"]
        };
        let IpAddr::V4(ip) = ip else { return None };
        (ip.is_private() && prefixes.iter().any(|prefix| name.starts_with(prefix))).then_some(ip)
    })
}

pub(crate) fn certified_local_addresses(data_dir: &Path, fingerprint: &str) -> Vec<IpAddr> {
    let Ok((der, _)) = read_identity(&data_dir.join("tls")) else {
        return Vec::new();
    };
    if hex::encode(Sha256::digest(&der)) != fingerprint {
        return Vec::new();
    }
    let der = CertificateDer::from(der);
    let Ok(cert) = rustls::server::ParsedCertificate::try_from(&der) else {
        return Vec::new();
    };
    active_interfaces()
        .map(|interface| interface.ip())
        .filter(|ip| rustls::client::verify_server_name(&cert, &(*ip).into()).is_ok())
        .collect()
}

fn generate(address: Option<Ipv4Addr>) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let key = rcgen::KeyPair::generate().context("generate daemon TLS key")?;
    let mut params = rcgen::CertificateParams::new(vec!["brazier.local".to_owned()])
        .context("build daemon TLS certificate")?;
    if let Some(ip) = address {
        params
            .subject_alt_names
            .push(rcgen::SanType::IpAddress(ip.into()));
    }
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Brazier daemon");
    params.not_before = rcgen::date_time_ymd(2024, 1, 1);
    params.not_after = rcgen::date_time_ymd(2124, 1, 1);
    let certificate = params
        .self_signed(&key)
        .context("sign daemon TLS certificate")?;
    Ok((certificate.der().to_vec(), key.serialize_der()))
}

pub enum DaemonStream {
    Plain(TcpStream),
    RemotePlain(TcpStream, Pin<Box<dyn Future<Output = ()> + Send>>, bool),
    Tls(Box<TlsStream<TcpStream>>),
}

#[derive(Clone, Debug)]
pub struct Connection {
    pub addr: SocketAddr,
    pub(crate) close: Arc<watch::Sender<bool>>,
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, TrackedListener>>
    for Connection
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, TrackedListener>) -> Self {
        stream.remote_addr().clone()
    }
}

#[derive(Default)]
pub(crate) struct Connections(std::sync::Mutex<Vec<Weak<watch::Sender<bool>>>>);

impl Connections {
    pub(crate) fn insert(&self, connection: &Connection) {
        let mut connections = self.0.lock().unwrap();
        connections.retain(|close| close.strong_count() != 0);
        let close = Arc::downgrade(&connection.close);
        if !connections.iter().any(|entry| entry.ptr_eq(&close)) {
            connections.push(close);
        }
    }

    pub(crate) fn close(&self) {
        for connection in self
            .0
            .lock()
            .unwrap()
            .drain(..)
            .filter_map(|weak| weak.upgrade())
        {
            connection.send_replace(true);
        }
    }
}

pub struct TrackedListener {
    listener: DaemonListener,
    connections: Arc<Connections>,
}

impl TrackedListener {
    pub fn new(listener: DaemonListener) -> Self {
        Self {
            listener,
            connections: Arc::default(),
        }
    }

    pub(crate) fn connections(&self) -> Arc<Connections> {
        self.connections.clone()
    }
}

pub struct TrackedStream {
    stream: DaemonStream,
    _close: Arc<watch::Sender<bool>>,
    revoked: Pin<Box<dyn Future<Output = ()> + Send>>,
    closed: bool,
}

impl axum::serve::Listener for TrackedListener {
    type Io = TrackedStream;
    type Addr = Connection;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = self.listener.accept().await;
        let (close, mut revoked) = watch::channel(false);
        let connection = Connection {
            addr,
            close: Arc::new(close),
        };
        self.connections.insert(&connection);
        (
            TrackedStream {
                stream,
                _close: connection.close.clone(),
                revoked: Box::pin(async move {
                    let _ = revoked.wait_for(|closed| *closed).await;
                }),
                closed: false,
            },
            connection,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(Connection {
            addr: self.listener.local_addr()?,
            close: Arc::new(watch::channel(false).0),
        })
    }
}

impl AsyncRead for TrackedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.as_mut().get_mut();
        check_connection(&mut this.revoked, &mut this.closed, cx)?;
        Pin::new(&mut this.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for TrackedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        check_connection(&mut this.revoked, &mut this.closed, cx)?;
        Pin::new(&mut this.stream).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        check_connection(&mut this.revoked, &mut this.closed, cx)?;
        Pin::new(&mut this.stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.stream).poll_shutdown(cx)
    }
}

fn check_connection(
    revoked: &mut Pin<Box<dyn Future<Output = ()> + Send>>,
    closed: &mut bool,
    cx: &mut Context<'_>,
) -> io::Result<()> {
    *closed = *closed || revoked.as_mut().poll(cx).is_ready();
    if *closed {
        Err(io::Error::from(io::ErrorKind::ConnectionAborted))
    } else {
        Ok(())
    }
}

fn check_plaintext_policy(
    revoked: &mut Pin<Box<dyn Future<Output = ()> + Send>>,
    closed: &mut bool,
    cx: &mut Context<'_>,
) -> io::Result<()> {
    *closed = *closed || revoked.as_mut().poll(cx).is_ready();
    if *closed {
        Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "Remote HTTP was disabled",
        ))
    } else {
        Ok(())
    }
}

impl AsyncRead for DaemonStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::RemotePlain(stream, revoked, closed) => {
                check_plaintext_policy(revoked, closed, cx)?;
                Pin::new(stream).poll_read(cx, buf)
            }
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for DaemonStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::RemotePlain(stream, revoked, closed) => {
                check_plaintext_policy(revoked, closed, cx)?;
                Pin::new(stream).poll_write(cx, buf)
            }
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::RemotePlain(stream, revoked, closed) => {
                check_plaintext_policy(revoked, closed, cx)?;
                Pin::new(stream).poll_flush(cx)
            }
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::RemotePlain(stream, ..) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

#[derive(Clone)]
pub(crate) struct PlaintextPolicy(watch::Sender<(bool, u64)>);

impl PlaintextPolicy {
    pub(crate) fn new(allowed: bool) -> Self {
        Self(watch::channel((allowed, 0)).0)
    }

    pub(crate) fn set(&self, allowed: bool) {
        self.0.send_if_modified(|state| {
            if state.0 == allowed {
                return false;
            }
            *state = (allowed, state.1.wrapping_add(1));
            true
        });
    }

    fn remote_stream(&self, stream: TcpStream) -> Result<DaemonStream, TcpStream> {
        let mut policy = self.0.subscribe();
        let (allowed, version) = *policy.borrow_and_update();
        if !allowed {
            return Err(stream);
        }
        Ok(DaemonStream::RemotePlain(
            stream,
            Box::pin(async move {
                let _ = policy.wait_for(|state| state.1 != version).await;
            }),
            false,
        ))
    }
}

/// Accepts TCP connections and completes TLS handshakes off the accept path,
/// so one slow or silent client cannot stall other connections.
pub struct DaemonListener {
    local_addr: SocketAddr,
    accepted: mpsc::Receiver<(DaemonStream, SocketAddr)>,
    accept_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for DaemonListener {
    fn drop(&mut self) {
        if let Some(task) = &self.accept_task {
            task.abort();
        }
    }
}

impl DaemonListener {
    /// Without an acceptor every connection is plaintext; callers only do that
    /// on a loopback listener. With one, plaintext is limited to loopback peers
    /// unless `allow_remote_plaintext` is set.
    pub fn new(
        listener: TcpListener,
        acceptor: Option<TlsAcceptor>,
        allow_remote_plaintext: bool,
    ) -> io::Result<Self> {
        Self::with_plaintext_policy(
            listener,
            acceptor,
            PlaintextPolicy::new(allow_remote_plaintext),
        )
    }

    pub(crate) fn with_plaintext_policy(
        listener: TcpListener,
        acceptor: Option<TlsAcceptor>,
        allow_remote_plaintext: PlaintextPolicy,
    ) -> io::Result<Self> {
        let local_addr = listener.local_addr()?;
        let (sender, accepted) = mpsc::channel(64);
        let pending = Arc::new(Semaphore::new(MAX_PENDING_HANDSHAKES));
        let accept_task = tokio::spawn(async move {
            loop {
                let (stream, peer) = match listener.accept().await {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::debug!(%error, "accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Some(acceptor) = acceptor.clone() else {
                    if sender
                        .send((DaemonStream::Plain(stream), peer))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                };
                // Bound unauthenticated remote connections that are still being
                // classified so silent peers cannot exhaust tasks and sockets.
                // Loopback callers (the desktop app) are never held back by them.
                let loopback = peer.ip().to_canonical().is_loopback();
                let permit = if loopback {
                    None
                } else {
                    match pending.clone().try_acquire_owned() {
                        Ok(permit) => Some(permit),
                        Err(_) => continue,
                    }
                };
                let sender = sender.clone();
                let allow_remote_plaintext = allow_remote_plaintext.clone();
                tokio::spawn(async move {
                    let classified =
                        classify(stream, acceptor, &allow_remote_plaintext, loopback).await;
                    drop(permit);
                    if let Some(stream) = classified {
                        let _ = sender.send((stream, peer)).await;
                    }
                });
            }
        });
        Ok(Self {
            local_addr,
            accepted,
            accept_task: Some(accept_task),
        })
    }

    pub(crate) fn take_accept_task(&mut self) -> tokio::task::JoinHandle<()> {
        self.accept_task
            .take()
            .expect("listener has an accept task")
    }
}

async fn classify(
    stream: TcpStream,
    acceptor: TlsAcceptor,
    allow_remote_plaintext: &PlaintextPolicy,
    loopback: bool,
) -> Option<DaemonStream> {
    let mut first = [0_u8; 1];
    let peeked = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.peek(&mut first)).await;
    if !matches!(peeked, Ok(Ok(1))) {
        return None;
    }
    if first[0] == TLS_HANDSHAKE_RECORD {
        return match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
            Ok(Ok(stream)) => Some(DaemonStream::Tls(Box::new(stream))),
            Ok(Err(error)) => {
                tracing::debug!(%error, "TLS handshake failed");
                None
            }
            Err(_) => None,
        };
    }
    if loopback {
        return Some(DaemonStream::Plain(stream));
    }
    let mut stream = match allow_remote_plaintext.remote_stream(stream) {
        Ok(stream) => return Some(stream),
        Err(stream) => stream,
    };
    let body = "This Brazier daemon requires HTTPS from other devices.\n";
    let response = format!(
        "HTTP/1.1 426 Upgrade Required\r\nUpgrade: TLS/1.2, HTTP/1.1\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.write_all(response.as_bytes())).await;
    let _ = stream.shutdown().await;
    None
}

impl axum::serve::Listener for DaemonListener {
    type Io = DaemonStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local_addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_is_created_once_and_reused() {
        let directory = tempfile::tempdir().unwrap();
        let first = load_or_create(directory.path()).unwrap();
        let second = load_or_create(directory.path()).unwrap();
        assert_eq!(first.sha256, second.sha256);
        assert_eq!(first.sha256.len(), 64);
        assert!(
            first
                .sha256
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn certificate_covers_only_the_configured_ip_addresses_and_brazier_hostname() {
        let ip: Ipv4Addr = "192.168.1.5".parse().unwrap();
        let other: IpAddr = "192.168.1.7".parse().unwrap();
        let (der, _) = generate(Some(ip)).unwrap();
        let der = CertificateDer::from(der);
        let cert = rustls::server::ParsedCertificate::try_from(&der).unwrap();
        assert!(rustls::client::verify_server_name(&cert, &ip.into()).is_ok());
        assert!(rustls::client::verify_server_name(&cert, &other.into()).is_err());
        assert!(
            rustls::client::verify_server_name(&cert, &"brazier.local".try_into().unwrap()).is_ok()
        );
    }

    #[test]
    fn both_legacy_san_policies_keep_their_fingerprint() {
        for ip in [None, Some(Ipv4Addr::new(192, 168, 1, 5))] {
            let directory = tempfile::tempdir().unwrap();
            let tls = directory.path().join("tls");
            std::fs::create_dir(&tls).unwrap();
            let (der, key) = generate(ip).unwrap();
            let original = hex::encode(Sha256::digest(&der));
            std::fs::write(tls.join(PREVIOUS_CERTIFICATE_FILE), der).unwrap();
            std::fs::write(tls.join(PREVIOUS_KEY_FILE), key).unwrap();
            let certificate = load_or_create(directory.path()).unwrap();
            assert_eq!(certificate.sha256, original);
        }
    }

    #[test]
    fn advertised_address_skips_vpn_and_selects_one_lan_address() {
        let physical = if cfg!(windows) { "Wi-Fi" } else { "eth0" };
        let ip = Ipv4Addr::new(192, 168, 1, 5);
        let vpn = ("10.21.0.5".parse().unwrap(), "utun0".into());
        assert_eq!(advertised_address([vpn.clone()].into_iter()), None);
        assert_eq!(
            advertised_address(
                [
                    vpn,
                    (ip.into(), physical.into()),
                    ("192.168.2.6".parse().unwrap(), physical.into())
                ]
                .into_iter()
            ),
            Some(ip)
        );
    }

    #[test]
    fn an_incomplete_identity_is_replaced_only_on_explicit_rotation() {
        let directory = tempfile::tempdir().unwrap();
        let first = load_or_create(directory.path()).unwrap();
        std::fs::remove_file(directory.path().join("tls").join(KEY_FILE)).unwrap();
        assert!(load_or_create(directory.path()).is_err());
        rotate(directory.path()).unwrap();
        let second = load_or_create(directory.path()).unwrap();
        assert_ne!(first.sha256, second.sha256);
        assert_eq!(
            second.sha256,
            load_or_create(directory.path()).unwrap().sha256
        );
    }

    #[test]
    fn a_certificate_from_before_the_hybrid_key_exchange_is_reported_until_forgotten() {
        let directory = tempfile::tempdir().unwrap();
        let tls = directory.path().join("tls");
        std::fs::create_dir_all(&tls).unwrap();
        for name in CLASSICAL_FILES {
            std::fs::write(tls.join(name), b"old").unwrap();
        }
        load_or_create(directory.path()).unwrap();
        assert!(classical_remains(directory.path()));
        forget_classical(directory.path()).unwrap();
        assert!(!classical_remains(directory.path()));
    }

    async fn handshake(groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>) -> bool {
        let directory = tempfile::tempdir().unwrap();
        let certificate = load_or_create(directory.path()).unwrap();
        let der = std::fs::read(directory.path().join("tls").join(CERTIFICATE_FILE)).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(der)).unwrap();
        let provider = rustls::crypto::CryptoProvider {
            kx_groups: groups,
            ..rustls::crypto::aws_lc_rs::default_provider()
        };
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let (near, far) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move { certificate.acceptor.accept(far).await.is_ok() });
        let name = rustls::pki_types::ServerName::try_from("brazier.local").unwrap();
        let connected = tokio_rustls::TlsConnector::from(Arc::new(client))
            .connect(name, near)
            .await;
        // The client stays open while the server finishes its side.
        let accepted = server.await.unwrap();
        connected.is_ok() && accepted
    }

    #[tokio::test]
    async fn disabling_http_revokes_an_existing_remote_stream() {
        use tokio::io::AsyncReadExt as _;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let policy = PlaintextPolicy::new(true);
        let mut stream = policy.remote_stream(socket).unwrap();
        peer.write_all(b"a").await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), b'a');
        policy.set(false);
        policy.set(true);
        assert_eq!(
            stream.read_u8().await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            stream.write_all(b"b").await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }

    #[tokio::test]
    async fn only_the_hybrid_key_exchange_is_accepted() {
        use rustls::crypto::aws_lc_rs::kx_group::{SECP256R1, X25519, X25519MLKEM768};
        assert!(handshake(vec![X25519MLKEM768]).await);
        assert!(handshake(vec![X25519, X25519MLKEM768]).await);
        assert!(!handshake(vec![X25519, SECP256R1]).await);
    }
}
