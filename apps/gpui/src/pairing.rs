//! Invites carry a one-use secret and optionally the self-signed leaf fingerprint.
//! Each pinned client is private to one origin. Redirects and proxies stay off.
use crate::{
    daemon::{Daemon, checked, remote_origin},
    session::text,
};
use anyhow::{Context, Result, ensure};
use brazier_protocol::{
    nearby::Browser,
    pairing_code::{Code, Device},
};
use reqwest::{Client, Method};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Which self-signed certificate to accept.
#[derive(Debug)]
enum Leaf {
    Pinned([u8; 32]),
    /// Whichever the host shows first, then only that one. Used before a typed
    /// code is checked, which is what proves the certificate is the host's.
    First(Arc<OnceLock<[u8; 32]>>),
}
impl ServerCertVerifier for Leaf {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let seen: [u8; 32] = Sha256::digest(leaf).into();
        let expected = match self {
            Self::Pinned(hash) => hash,
            Self::First(first) => first.get_or_init(|| seen),
        };
        if seen != *expected {
            return Err(rustls::Error::General("Brazier certificate changed".into()));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(
            msg,
            cert,
            sig,
            &crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn client(pin: &Value) -> Result<Client> {
    if pin.is_null() {
        return client_trusting(None);
    }
    let mut hash = [0; 32];
    hex::decode_to_slice(pin.as_str().context("Invalid certificate pin")?, &mut hash)?;
    client_trusting(Some(Leaf::Pinned(hash)))
}

fn client_trusting(leaf: Option<Leaf>) -> Result<Client> {
    let mut builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10));
    if let Some(leaf) = leaf {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(leaf))
        .with_no_client_auth();
        builder = builder.use_preconfigured_tls(tls);
    }
    Ok(builder.build()?)
}

fn manual_origin(input: &str, allow_http: bool) -> Result<String> {
    use reqwest::Url;
    use std::net::IpAddr;
    let url = Url::parse(input.trim()).map_err(|_| anyhow::anyhow!("Enter a valid host origin"))?;
    if url.scheme() != "http" {
        return remote_origin(input.trim());
    }
    ensure!(
        allow_http,
        "Enable unencrypted HTTP for this trusted private network"
    );
    let private = match url
        .host_str()
        .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
    {
        Some(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || a == 100 && (64..=127).contains(&b)
        }
        Some(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        None => false,
    };
    ensure!(
        private,
        "HTTP requires a private IP address, not a DNS name or public address"
    );
    ensure!(
        url.port() != Some(0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter an HTTP origin without a path or credentials"
    );
    Ok(url.origin().ascii_serialization())
}

fn manual_client(origin: &str, pin: &Value) -> Result<Client> {
    if origin.starts_with("http://") {
        ensure!(pin.is_null(), "A certificate fingerprint requires HTTPS");
        return Ok(Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()?);
    }
    client(pin)
}
const PAIRS: &str = "/api/v1/auth/pairings";
/// Reserved ID that answers with the host's identity instead of an invitation.
const PROBE: &str = "00000000-0000-0000-0000-000000000000";
fn validate(invite: &Value) -> Result<String> {
    let id_ok = |v: &Value| {
        v.as_str().is_some_and(|s| {
            (1..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
    };
    ensure!(
        invite["version"] == 1 && id_ok(&invite["pairingId"]) && id_ok(&invite["code"]),
        "Invalid invitation"
    );
    ensure!(
        invite["expiresAt"].as_u64().unwrap_or_default()
            > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "Invitation expired"
    );
    remote_origin(&text(&invite["origin"]))
}

pub async fn preview(input: &str) -> Result<Value> {
    ensure!(input.len() <= 4096, "Invitation too long");
    let invite: Value = serde_json::from_str(
        input
            .strip_prefix("brazier-pairing:")
            .context("Paste a Brazier invitation")?,
    )?;
    let origin = validate(&invite)?;
    let id = text(&invite["pairingId"]);
    let data = checked(
        client(&invite["certificateSha256"])?
            .post(format!("{origin}{PAIRS}/{id}/preview"))
            .timeout(Duration::from_secs(15))
            .json(&json!({"code":invite["code"]})),
    )
    .await?
    .json::<Value>()
    .await?;
    ensure!(
        data["pairing"]["id"] == id && data["daemon"]["instance_id"].is_string(),
        "Unexpected pairing response"
    );
    Ok(json!({"invite":invite,"preview":data,"origin":origin}))
}

const HOST_PORT: u16 = 7614;

/// The origin meant by an address someone typed, such as `192.168.1.20`.
pub fn typed_origin(input: &str) -> Result<String> {
    let input = input.trim().trim_end_matches('/');
    if input.contains("://") {
        return remote_origin(input);
    }
    let mut url = reqwest::Url::parse(&format!("https://{input}"))
        .map_err(|_| anyhow::anyhow!("Enter the host’s address, such as 192.168.1.20"))?;
    // `Url` drops an explicit :443, so look at what was typed.
    if url.port().is_none() && !input.ends_with(":443") {
        url.set_port(Some(HOST_PORT))
            .map_err(|()| anyhow::anyhow!("Enter the host’s address, such as 192.168.1.20"))?;
    }
    remote_origin(url.as_str())
}

/// Exchange a short code for the host's full invitation, then preview it. The
/// code itself never leaves this computer; the host proves it knew it too.
pub async fn preview_code(code: &Code, origins: &[String]) -> Result<Value> {
    ensure!(!origins.is_empty(), "Choose a host or enter its address");
    // A host can have several addresses and this computer may reach only some.
    // Asking who is there costs none of the code's few tries.
    let probes = origins.iter().map(|origin| {
        Box::pin(async move {
            let seen = Arc::new(OnceLock::new());
            let client = client_trusting(Some(Leaf::First(seen.clone())))?;
            checked(
                client
                    .post(format!("{origin}{PAIRS}/{PROBE}/preview"))
                    .timeout(Duration::from_secs(8))
                    .json(&json!({"code":""})),
            )
            .await?;
            let certificate = seen.get().context("The host showed no certificate")?;
            anyhow::Ok((origin.clone(), client, hex::encode(certificate)))
        })
    });
    let ((origin, client, certificate), _) = futures::future::select_ok(probes).await.context(
        if cfg!(target_os = "macos") {
            "Could not reach that host. Check that both computers are on the same network, the host’s firewall allows Brazier, and System Settings > Privacy & Security > Local Network allows it on this Mac"
        } else {
            "Could not reach that host. Check that both computers are on the same network and the host’s firewall allows Brazier"
        },
    )?;
    let post = |step: &str, body: Value| {
        checked(
            client
                .post(format!("{origin}/api/v1/auth/pairing-code/{step}"))
                .timeout(Duration::from_secs(15))
                .json(&body),
        )
    };
    let (device, message) = Device::start(code);
    let reply = post("start", json!({"slot":code.slot(),"message":message}))
        .await
        .map_err(code_error)?
        .json::<Value>()
        .await?;
    let agreement = device.finish(&text(&reply["message"]), &certificate)?;
    let found = post(
        "finish",
        json!({"exchange":reply["exchange"],"proof":agreement.device_proof()}),
    )
    .await
    .map_err(code_error)?
    .json::<Value>()
    .await?;
    agreement.verify_host(&text(&found["proof"]))?;
    preview(&encode(&json!({
        "version": 1, "origin": origin, "pairingId": found["pairing_id"],
        "code": found["code"], "scopes": found["scopes"],
        "expiresAt": found["expires_at"], "certificateSha256": certificate,
    })))
    .await
}

/// Say what to do about a refused code, not which HTTP status refused it.
fn code_error(error: anyhow::Error) -> anyhow::Error {
    let detail = format!("{error:#}");
    if detail.contains("That code was not accepted") {
        anyhow::anyhow!(
            "That code was not accepted. Check the digits, or create a new invitation on the host."
        )
    } else if detail.contains("Typed codes work only") {
        anyhow::anyhow!(
            "Typed codes work only on the same network or over Tailscale. Copy the full invitation from the host and paste it here instead."
        )
    } else if detail.starts_with("404") || detail.starts_with("401") {
        anyhow::anyhow!(
            "That host runs an older Brazier without typed codes. Update it, or paste its full invitation."
        )
    } else {
        error
    }
}

/// The text behind the QR code and Copy Invitation. Only what the receiving
/// device needs: every extra field makes the QR code denser and harder to scan.
pub fn encode(invite: &Value) -> String {
    let fields: serde_json::Map<_, _> = [
        "version",
        "origin",
        "hostName",
        "pairingId",
        "code",
        "scopes",
        "expiresAt",
        "certificateSha256",
    ]
    .into_iter()
    .filter_map(|key| Some((key.to_owned(), invite.get(key)?.clone())))
    .collect();
    format!("brazier-pairing:{}", Value::Object(fields))
}

/// Only public profile information crosses into GPUI. The ID distinguishes
/// accounts that share an origin, including when a profile is renamed.
#[derive(Clone)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub origin: String,
    pub pin: String,
    #[allow(dead_code)]
    pub daemon_instance_id: Option<String>,
    pub has_key: bool,
    #[allow(dead_code)]
    pub follows_host_name: bool,
}

impl Profile {
    fn from_shared(p: &Value) -> Option<Self> {
        let origin = manual_origin(p["baseUrl"].as_str()?, p["allowPrivateHttp"] == true).ok()?;
        let id = p["id"].as_str()?.trim();
        let name = p["name"].as_str().unwrap_or_default().trim();
        (!id.is_empty()).then(|| Self {
            id: id.to_owned(),
            name: if name.is_empty() {
                origin.clone()
            } else {
                name.to_owned()
            },
            origin,
            pin: text(&p["certificateSha256"]),
            daemon_instance_id: p["daemonInstanceId"].as_str().map(str::to_owned),
            has_key: p["hasApiKey"] == true || p["apiKey"].as_str().is_some_and(|k| !k.is_empty()),
            follows_host_name: p["followsHostName"] == true,
        })
    }
}

pub struct Connected {
    pub daemon: Daemon,
    pub profile: Option<Profile>,
    pub warning: Option<String>,
}

fn device_name() -> String {
    if let Ok(name) = std::env::var("BRAZIER_DEVICE_NAME") {
        let name = name.trim();
        if !name.is_empty() {
            return name.chars().take(80).collect();
        }
    }
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            brazier_protocol::desktop::background_command("hostname")
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
        });
    host.map(|host| format!("Brazier on {}", host.chars().take(64).collect::<String>()))
        .unwrap_or_else(|| "Brazier desktop".into())
}

pub async fn claim(review: Value, save: bool) -> Result<Connected> {
    let invite = &review["invite"];
    let origin = validate(invite)?;
    let id = text(&invite["pairingId"]);
    let instance = review["preview"]["daemon"]["instance_id"]
        .as_str()
        .context("Preview the invitation first")?;
    let client = client(&invite["certificateSha256"])?;
    let body = json!({"code":invite["code"],"expected_daemon_instance_id":instance,"client_name":device_name()});
    let data = checked(
        client
            .post(format!("{origin}{PAIRS}/{id}/claim"))
            .timeout(Duration::from_secs(15))
            .json(&body),
    )
    .await?
    .json::<Value>()
    .await?;
    let key = text(&data["api_key"]);
    let (candidate, _) =
        Daemon::verified(client, origin.clone(), key.clone(), Some(instance)).await?;
    let mut connected = Connected {
        daemon: candidate,
        profile: None,
        warning: None,
    };
    if save {
        let name = text(&review["preview"]["daemon"]["display_name"]);
        let profile = json!({"id":uuid::Uuid::new_v4(),"name":name,"baseUrl":origin,
            "apiKey":key,"daemonInstanceId":instance,"certificateSha256":invite["certificateSha256"],"followsHostName":true});
        if shared(json!({"operation":"save","profile":profile}))
            .await
            .is_ok()
        {
            connected.profile = Profile::from_shared(&profile);
        } else {
            connected.warning = Some("Paired for this session only. Check your OS credential store; revoke this device on the host before pairing again.".into());
        }
    }
    Ok(connected)
}

// The existing daemon helper owns credential storage. Never forward the raw
// credential list to a UI event, an argument list or a diagnostic.
async fn shared(request: Value) -> Result<Vec<Value>> {
    use std::process::Stdio;
    use tokio::{io::AsyncWriteExt, process::Command};
    let binary = std::env::current_exe()?
        .with_file_name(format!("brazierd{}", std::env::consts::EXE_SUFFIX));
    let mut child = Command::from(brazier_protocol::desktop::background_command(binary))
        .arg("--data-dir")
        .arg(brazier_protocol::desktop::default_data_dir())
        .arg("desktop-connections")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("Missing credential pipe")?
        .write_all(&serde_json::to_vec(&request)?)
        .await?;
    let result = tokio::time::timeout(Duration::from_secs(45), child.wait_with_output()).await??;
    ensure!(
        result.status.success(),
        if cfg!(target_os = "macos") {
            "Could not access Keychain. Unlock it or connect once without saving."
        } else if cfg!(windows) {
            "Could not access Windows Credential Manager. Check access or connect once without saving."
        } else {
            "Could not access saved connections. Unlock or start your desktop keyring (Secret Service), or connect once without saving."
        }
    );
    let mut response: Value = serde_json::from_slice(&result.stdout)?;
    Ok(serde_json::from_value(response["profiles"].take())?)
}
pub async fn saved() -> Result<Vec<Profile>> {
    Ok(shared(json!({"operation":"metadata"}))
        .await?
        .iter()
        .filter_map(Profile::from_shared)
        .collect())
}
async fn lookup(id: &str) -> Result<Value> {
    shared(json!({"operation":"get","id":id}))
        .await?
        .into_iter()
        .find(|p| p["id"] == id)
        .context("Profile no longer exists")
}

pub async fn forget(id: &str) -> Result<()> {
    shared(json!({"operation":"forget","id":id})).await?;
    Ok(())
}

/// Rename a saved host locally without contacting it. Remote hosts stay
/// usable offline; switching back reconnects with the stored credential.
pub async fn rename_profile(id: &str, name: &str) -> Result<Profile> {
    let name = name.trim();
    ensure!(!name.is_empty(), "Enter a host name");
    ensure!(
        name.chars().count() <= 80,
        "Host names can be up to 80 characters"
    );
    let old = lookup(id).await?;
    let mut profile = old;
    let object = profile.as_object_mut().context("Invalid saved profile")?;
    // Save with no apiKey field so the stored credential is kept, not recreated.
    object.remove("apiKey");
    object.insert("name".into(), json!(name));
    object.insert("followsHostName".into(), json!(false));
    let saved = shared(json!({"operation":"save","profile":profile})).await?;
    saved
        .iter()
        .find(|p| p["id"] == id)
        .and_then(Profile::from_shared)
        .context("Profile no longer exists")
}

/// Remove the saved API key for a host while keeping the host profile.
pub async fn clear_api_key(id: &str) -> Result<Profile> {
    let old = lookup(id).await?;
    let profile = old;
    let name = text(&profile["name"]);
    let origin = text(&profile["baseUrl"]);
    let pin = text(&profile["certificateSha256"]);
    let instance = profile["daemonInstanceId"].as_str().map(str::to_owned);
    let profile_json = json!({
        "id": id,
        "name": if name.is_empty() { origin.clone() } else { name },
        "baseUrl": origin,
        "apiKey": "",
        "certificateSha256": if pin.is_empty() { Value::Null } else { json!(pin) },
        "daemonInstanceId": instance,
        "followsHostName": profile["followsHostName"] == true,
        "agentOnThisComputer": profile["agentOnThisComputer"] == true,
        "allowPrivateHttp": profile["allowPrivateHttp"] == true,
    });
    let saved = shared(json!({"operation":"save","profile":profile_json})).await?;
    saved
        .iter()
        .find(|p| p["id"] == id)
        .and_then(Profile::from_shared)
        .context("Profile no longer exists")
}

#[allow(dead_code)]
#[derive(Clone, PartialEq)]
pub enum HostHealth {
    Checking,
    Connected { detail: String },
    Unreachable(String),
    AccessRevoked(String),
    Forbidden(String),
    IdentityChanged(String),
    AuthRequired(String),
}

#[allow(dead_code)]
impl HostHealth {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Checking => "Checking…",
            Self::Connected { .. } => "Connected",
            Self::Unreachable(_) => "Unreachable",
            Self::AccessRevoked(_) => "Access revoked",
            Self::Forbidden(_) => "Forbidden",
            Self::IdentityChanged(_) => "Identity changed",
            Self::AuthRequired(_) => "API key required",
        }
    }
    pub fn detail(&self) -> &str {
        match self {
            Self::Checking => "Testing connection…",
            Self::Connected { detail }
            | Self::Unreachable(detail)
            | Self::AccessRevoked(detail)
            | Self::Forbidden(detail)
            | Self::IdentityChanged(detail)
            | Self::AuthRequired(detail) => detail,
        }
    }
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }
    pub fn tone(&self) -> crate::ember::Tone {
        match self {
            Self::Checking => crate::ember::Tone::Info,
            Self::Connected { .. } => crate::ember::Tone::Success,
            Self::Unreachable(_) | Self::AuthRequired(_) => crate::ember::Tone::Warning,
            Self::AccessRevoked(_) | Self::Forbidden(_) | Self::IdentityChanged(_) => {
                crate::ember::Tone::Danger
            }
        }
    }
}

#[allow(dead_code)]
fn ping_error_message(body: &Value, fallback: &str) -> String {
    body["error"]["message"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .unwrap_or(fallback)
        .to_owned()
}
#[allow(dead_code)]
fn ping_error_advice(body: &Value) -> Option<String> {
    body["error"]["advice"]
        .as_str()
        .or_else(|| body["error"]["details"]["advice"].as_str())
        .or_else(|| body["advice"].as_str())
        .map(str::to_owned)
}
#[allow(dead_code)]
fn ping_error_code(body: &Value) -> String {
    body["error"]["code"]
        .as_str()
        .or_else(|| body["code"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Classify a `/api/v1/daemon/ping` response into a user-facing connection
/// health state. Exposed for unit tests.
#[allow(dead_code)]
pub fn classify_ping_status(status: u16, body: &Value) -> HostHealth {
    let message = ping_error_message(body, "Request failed");
    let advice = ping_error_advice(body);
    let code = ping_error_code(body);
    let with_advice = |prefix: String| match advice.as_ref() {
        Some(advice) => format!("{prefix} · {advice}"),
        None => prefix,
    };
    match status {
        200..=299 => {
            let restarted = body["restarted"] == true;
            let detail = if restarted {
                body["advice"]
                    .as_str()
                    .filter(|a| !a.is_empty())
                    .unwrap_or("The host restarted since this session connected.")
                    .to_owned()
            } else {
                let user = body["user"]["name"].as_str().unwrap_or_default();
                let host = body["daemon"]["display_name"].as_str().unwrap_or_default();
                match (host.is_empty(), user.is_empty()) {
                    (false, false) => format!("{host} · {user}"),
                    (false, true) => host.to_owned(),
                    (true, false) => user.to_owned(),
                    _ => "Host reachable".to_owned(),
                }
            };
            HostHealth::Connected { detail }
        }
        401 => HostHealth::AccessRevoked(with_advice(if message.is_empty() {
            "This device's access was revoked or its API key is no longer accepted.".into()
        } else {
            message
        })),
        403 => HostHealth::Forbidden(with_advice(message)),
        409 if code == "identity_changed"
            || body["error"]["details"]["instance_id"].is_string() =>
        {
            HostHealth::IdentityChanged(with_advice(message))
        }
        409 => HostHealth::Unreachable(with_advice(message)),
        _ => HostHealth::Unreachable(with_advice(message)),
    }
}

/// Probe a saved host using the authenticated ping endpoint, validating
/// the saved host identity. A missing key surfaces as "API key required" or
/// revoked rather than a generic network error.
#[allow(dead_code)]
pub async fn ping(profile: &Profile) -> HostHealth {
    let key = match lookup(&profile.id).await {
        Ok(value) => text(&value["apiKey"]),
        Err(error) => {
            if profile.has_key {
                return HostHealth::Unreachable(format!("Could not read credential · {error:#}"));
            }
            String::new()
        }
    };
    let client = match manual_client(
        &profile.origin,
        &if profile.pin.is_empty() {
            Value::Null
        } else {
            json!(profile.pin)
        },
    ) {
        Ok(client) => client,
        Err(error) => return HostHealth::Unreachable(format!("{error:#}")),
    };
    let mut request = client
        .get(format!("{}/api/v1/daemon/ping", profile.origin))
        .timeout(Duration::from_secs(10));
    if !key.is_empty() {
        request = request.bearer_auth(&key);
    }
    if let Some(instance) = profile.daemon_instance_id.as_deref() {
        request = request.query(&[("expected_instance_id", instance)]);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let body = response.json::<Value>().await.unwrap_or_default();
            let health = classify_ping_status(status, &body);
            if key.is_empty() && matches!(health, HostHealth::AccessRevoked(_)) {
                HostHealth::AuthRequired(
                    "No API key is saved for this host. Add or replace the key to reconnect."
                        .into(),
                )
            } else {
                health
            }
        }
        Err(error) => HostHealth::Unreachable(format!("{error}")),
    }
}

/// Decode a single Brazier invitation QR code from an image on disk.
pub fn import_qr(path: &Path) -> Result<String> {
    use std::io::{Cursor, Read};
    let file = std::fs::File::open(path)?;
    ensure!(file.metadata()?.is_file(), "Choose an image file");
    let mut bytes = Vec::new();
    file.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 16 * 1024 * 1024,
        "Choose an image under 16 MB"
    );
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("Read a QR image")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    decode_qr(reader.decode().context("Read a QR image")?.into_luma8())
}

pub(crate) fn decode_qr(image: image::GrayImage) -> Result<String> {
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(
        image.width() as usize,
        image.height() as usize,
        |x, y| image[(x as u32, y as u32)][0],
    );
    let mut invites = image.detect_grids().into_iter().filter_map(|grid| {
        let (_, text) = grid.decode().ok()?;
        text.starts_with("brazier-pairing:").then_some(text)
    });
    let invite = invites
        .next()
        .context("No Brazier invitation QR code found")?;
    ensure!(
        invites.next().is_none(),
        "Choose an image with just one invitation"
    );
    Ok(invite)
}

pub struct Connection {
    pub id: Option<String>,
    pub name: String,
    pub address: String,
    pub pin: String,
    pub key: String,
    pub save: bool,
    pub allow_private_http: bool,
}

fn certificate_pin(input: &str) -> Result<Value> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(Value::Null);
    }
    ensure!(
        input.len() == 64 && input.bytes().all(|c| c.is_ascii_hexdigit()),
        "Enter a 64-character SHA-256 certificate fingerprint"
    );
    Ok(json!(input.to_ascii_lowercase()))
}

pub async fn connect(form: &Connection) -> Result<Connected> {
    let origin = manual_origin(&form.address, form.allow_private_http)?;
    let pin = certificate_pin(&form.pin)?;
    let client = manual_client(&origin, &pin)?;
    let old = match &form.id {
        Some(id) => lookup(id).await?,
        None => Value::Null,
    };
    let key = if form.key.is_empty() {
        if old.is_object() {
            ensure!(
                manual_origin(&text(&old["baseUrl"]), old["allowPrivateHttp"] == true)? == origin
                    && old["certificateSha256"] == pin,
                "Enter the API key again when changing the address or certificate"
            );
            text(&old["apiKey"])
        } else {
            String::new()
        }
    } else {
        form.key.clone()
    };
    let (candidate, identity) = Daemon::verified(
        client,
        origin.clone(),
        key.clone(),
        old["daemonInstanceId"].as_str(),
    )
    .await?;
    if !form.save {
        return Ok(Connected {
            daemon: candidate,
            profile: None,
            warning: None,
        });
    }
    ensure!(
        identity["instance_id"].is_string(),
        "Host did not return an identity"
    );
    let name = if form.name.is_empty() {
        text(&identity["display_name"])
    } else {
        form.name.clone()
    };
    let profile = json!({
        "id": form.id.clone().unwrap_or_else(||uuid::Uuid::new_v4().to_string()),
        "name": name, "baseUrl": origin, "apiKey": key, "certificateSha256": pin,
        "daemonInstanceId": identity["instance_id"], "followsHostName":form.name.is_empty(),
        "agentOnThisComputer": old["agentOnThisComputer"] == true,
        "allowPrivateHttp": origin.starts_with("http://")
    });
    shared(json!({"operation":"save", "profile":profile})).await?;
    Ok(Connected {
        daemon: candidate,
        profile: Profile::from_shared(&profile),
        warning: None,
    })
}

/// How long the saved address may stay silent before looking elsewhere too.
const MOVED_AFTER: Duration = Duration::from_millis(1500);
const SEARCH_FOR: Duration = Duration::from_secs(6);

pub async fn reconnect(id: &str) -> Result<Connected> {
    let saved = lookup(id).await?;
    let mut profile = Profile::from_shared(&saved).context("Invalid host profile")?;
    let (daemon, origin) = locate(&saved, &profile.origin).await?;
    if origin != profile.origin {
        // The next connection searches again if this cannot be stored.
        if let Err(error) = moved(id, &profile.origin, &origin).await {
            eprintln!("Could not save the host's new address: {error:#}");
        }
        profile.origin = origin;
    }
    Ok(Connected {
        daemon,
        profile: Some(profile),
        warning: None,
    })
}

/// Store a new address, unless the profile was edited or forgotten meanwhile.
async fn moved(id: &str, from: &str, to: &str) -> Result<()> {
    let mut saved = lookup(id).await?;
    if saved["baseUrl"] == from {
        saved["baseUrl"] = json!(to);
        shared(json!({"operation":"save","profile":saved})).await?;
    }
    Ok(())
}

/// The host at its saved address, or wherever it is on this network now.
async fn locate(saved: &Value, origin: &str) -> Result<(Daemon, String)> {
    use futures::future::{Either, select};
    let direct = async {
        Daemon::verified(
            manual_client(origin, &saved["certificateSha256"])?,
            origin.to_owned(),
            text(&saved["apiKey"]),
            saved["daemonInstanceId"].as_str(),
        )
        .await
        .map(|(daemon, _)| (daemon, origin.to_owned()))
    };
    let search = async {
        tokio::time::sleep(MOVED_AFTER).await;
        find_moved(saved).await
    };
    // Slow is not gone: whichever answers first wins.
    match select(Box::pin(direct), Box::pin(search)).await {
        Either::Left((Err(error), _)) if unreachable(&error) => {
            find_moved(saved).await.ok_or(error)
        }
        Either::Left((result, _)) => result,
        Either::Right((Some(found), _)) => Ok(found),
        Either::Right((None, direct)) => direct.await,
    }
}

/// Nothing there, or something that is not the host this computer paired with.
fn unreachable(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(|e| e.is_connect() || e.is_timeout())
}

/// A paired host whose address changed, found by its instance ID. The saved
/// certificate must match before the credential is sent, so another machine
/// announcing the same ID learns nothing. Hosts without a pinned certificate
/// are reached by name or proxy and do not move this way.
async fn find_moved(profile: &Value) -> Option<(Daemon, String)> {
    let instance = profile["daemonInstanceId"].as_str()?;
    let pin = &profile["certificateSha256"];
    pin.as_str().filter(|pin| !pin.is_empty())?;
    let saved = profile["baseUrl"].as_str().unwrap_or_default();
    let mut browser = Browser::new().ok()?;
    let search = async {
        loop {
            let hosts = browser.changed().await?;
            let attempts: Vec<_> = hosts
                .into_iter()
                .filter(|host| host.instance_id == instance)
                .flat_map(|host| host.origins)
                .filter(|origin| origin != saved)
                .filter_map(|origin| {
                    let client = client(pin).ok()?;
                    Some(Box::pin(async move {
                        Daemon::verified(
                            client,
                            origin.clone(),
                            text(&profile["apiKey"]),
                            Some(instance),
                        )
                        .await
                        .map(|(daemon, _)| (daemon, origin))
                    }))
                })
                .collect();
            if attempts.is_empty() {
                continue;
            }
            if let Ok((found, _)) = futures::future::select_ok(attempts).await {
                return Some(found);
            }
        }
    };
    tokio::time::timeout(SEARCH_FOR, search).await.ok()?
}

pub const USERS: &str = "/api/v1/auth/users";

pub async fn access_status(api: &Daemon) -> Result<Value> {
    Ok(checked(
        api.request(Method::GET, "/api/v1/daemon/remote-access")
            .timeout(Duration::from_secs(15)),
    )
    .await?
    .json()
    .await?)
}

pub async fn devices(api: &Daemon) -> Result<Value> {
    let status = if api.is_local() {
        access_status(api).await?
    } else {
        Value::Null
    };
    let (clients, invites, users, session) = tokio::join!(
        api.list("/api/v1/auth/clients"),
        api.list(PAIRS),
        api.list(USERS),
        api.request(Method::GET, "/api/v1/auth/session")
            .timeout(Duration::from_secs(15))
            .send()
    );
    let session = match session {
        Ok(response) if response.status().is_success() => {
            response.json::<Value>().await.unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };
    // Only administrators can enumerate accounts.
    Ok(json!({
        "access": status,
        "session": session,
        "clients": clients?,
        "invites": invites?,
        "users": users.ok()
    }))
}

pub fn remaining(invite: &Value) -> Option<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let seconds = invite["expires_at"].as_u64()?.checked_sub(now)?;
    (seconds > 0
        && invite["consumed_at"].is_null()
        && invite["revoked_at"].is_null()
        && invite["attempts"].as_u64().unwrap_or(0)
            < invite["max_attempts"].as_u64().unwrap_or(u64::MAX))
    .then_some(seconds)
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Route {
    #[default]
    Automatic,
    Lan,
    Tailscale,
}

impl Route {
    pub(crate) fn local_address(self) -> Result<std::net::Ipv4Addr> {
        self.address(
            if_addrs::get_if_addrs()?
                .into_iter()
                .filter(|i| i.is_oper_up())
                .map(|i| (i.name.clone(), i.ip())),
        )
    }

    fn address(
        self,
        interfaces: impl Iterator<Item = (String, std::net::IpAddr)>,
    ) -> Result<std::net::Ipv4Addr> {
        let mut lan = None;
        let mut tailnet = None;
        for (name, ip) in interfaces {
            let std::net::IpAddr::V4(ip) = ip else {
                continue;
            };
            let physical = if cfg!(windows) {
                ["Ethernet", "Wi-Fi"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            } else {
                ["en", "eth", "wl"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            };
            if physical && ip.is_private() {
                lan.get_or_insert(ip);
            }
            if matches!(ip.octets(), [100, 64..=127, _, _]) {
                tailnet.get_or_insert(ip);
            }
        }
        match self {
            Self::Automatic => lan.or(tailnet).context(
                "Connect to a local network or Tailscale, or enter an HTTPS address in Advanced",
            ),
            Self::Lan => lan.context("Connect to Wi-Fi or Ethernet first"),
            Self::Tailscale => {
                tailnet.context("Connect both devices to the same Tailscale network first")
            }
        }
    }
}

#[derive(Clone)]
pub struct Invitation {
    pub address: String,
    pub pin: String,
    pub route: Route,
    pub name: String,
    pub scopes: Vec<&'static str>,
    pub user: Option<String>,
}

fn shareable(address: &str) -> Result<String> {
    let origin = remote_origin(address)?;
    let url = reqwest::Url::parse(&origin)?;
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']', '.']);
    ensure!(
        !host.is_empty()
            && host != "localhost"
            && !host.ends_with(".localhost")
            && !host.starts_with("::ffff:")
            && !host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified()),
        "Enter an HTTPS address reachable from the other device"
    );
    Ok(origin)
}

pub async fn invite(api: &Daemon, form: Invitation) -> Result<Value> {
    ensure!(!form.scopes.is_empty(), "Select at least one permission");
    let mut pin = certificate_pin(&form.pin)?;
    let info = checked(api.request(Method::GET, "/api/v1/daemon/info"))
        .await?
        .json::<Value>()
        .await?;
    let daemon = &info["daemon"];
    let origin = if !form.address.is_empty() {
        shareable(&form.address)?
    } else if !api.is_local() {
        shareable(api.origin())?
    } else {
        let ip = form.route.local_address()?;
        let mut access = access_status(api).await?;
        if access["listening"] != true {
            let port = access["openai_server"]["port"]
                .as_u64()
                .or_else(|| access["port"].as_u64())
                .and_then(|port| u16::try_from(port).ok())
                .filter(|&port| port > 0)
                .unwrap_or(7614);
            api.set_network_port(true, port).await?;
            access = access_status(api).await?;
        }
        ensure!(
            access["listening"] == true,
            "Could not open the HTTPS listener"
        );
        let port = access["port"].as_u64().context("Missing HTTPS port")?;
        if pin.is_null() {
            pin = access["tls_certificate_sha256"].clone();
            ensure!(pin.is_string(), "Missing host certificate fingerprint");
        }
        format!("https://{ip}:{port}")
    };
    // Prove the advertised endpoint reaches this daemon before issuing any code.
    let probe = checked(
        client(&pin)?
            .post(format!("{origin}{PAIRS}/{PROBE}/preview"))
            .timeout(Duration::from_secs(10))
            .json(&json!({"code":""})),
    )
    .await?
    .json::<Value>()
    .await?;
    ensure!(
        probe["instance_id"].is_string() && probe["instance_id"] == daemon["instance_id"],
        "Address belongs to a different daemon"
    );
    let request = json!({
        "client_name": form.name,
        "scopes": form.scopes,
        "user_id": form.user,
        "ttl_seconds": 300
    });
    let created = checked(
        api.request(Method::POST, PAIRS)
            .timeout(Duration::from_secs(15))
            .json(&request),
    )
    .await?
    .json::<Value>()
    .await?;
    let p = &created["pairing"];
    let invite = json!({
        "version": 1, "origin": origin, "hostName": daemon["display_name"],
        "pairingId": p["id"], "code": created["code"], "scopes": p["scopes"],
        "expiresAt": p["expires_at"], "certificateSha256": pin,
        "previewReachability": created["previewReachability"].clone(),
        "warnings": created["warnings"].clone(),
        "dataScope": created["data_scope"].clone(),
        // Proves the host's own certificate, so it is no use behind a proxy.
        "shortCode": if pin.is_null() { Value::Null } else { created["short_code"].clone() }
    });
    validate(&invite)?;
    Ok(invite)
}

pub fn qr(input: &str) -> Result<Arc<gpui_kit::Image>> {
    Ok(Arc::new(gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        qr_png(input)?,
    )))
}

fn qr_png(input: &str) -> Result<Vec<u8>> {
    let code = qrcode::QrCode::new(input)?;
    let width = ((code.width() + 8) * 4) as u32;
    let mut pixels = vec![255; (width * width) as usize];
    for y in 0..code.width() * 4 {
        for x in 0..code.width() * 4 {
            if code[(x / 4, y / 4)] == qrcode::Color::Dark {
                pixels[(y + 16) * width as usize + x + 16] = 0
            }
        }
    }
    let mut bytes = vec![];
    let mut encoder = png::Encoder::new(&mut bytes, width, width);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(bytes)
}
#[cfg(mac_bundle)]
pub async fn scan_qr() -> Option<String> {
    use futures::channel::oneshot;
    use std::{
        cell::RefCell,
        ffi::{CStr, c_char},
    };

    thread_local! {
        static PENDING: RefCell<Option<oneshot::Sender<Option<String>>>> = const { RefCell::new(None) };
    }

    unsafe extern "C" {
        fn brazier_scan_pairing(completion: extern "C" fn(*const c_char));
    }

    extern "C" fn received(code: *const c_char) {
        let Some(sender) = PENDING.take() else { return };
        let text = if code.is_null() {
            None
        } else {
            // SAFETY: Swift's withCString keeps this UTF-8 buffer alive for the callback.
            unsafe { CStr::from_ptr(code) }
                .to_str()
                .ok()
                .map(str::to_owned)
        };
        let _ = sender.send(text);
    }

    if PENDING.with_borrow(Option::is_some) {
        return None;
    }
    let (sender, receiver) = oneshot::channel();
    PENDING.set(Some(sender));
    // SAFETY: called on the main thread. Swift passes nil on cancellation.
    unsafe {
        brazier_scan_pairing(received);
    }
    receiver.await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host with its own data and port: an installed Brazier may hold the
    /// usual one. Returns it with its instance ID and an invitation.
    async fn live_host(dir: &std::path::Path) -> Result<(tokio::process::Child, Daemon, Value)> {
        let bin = std::env::current_exe()?
            .ancestors()
            .map(|dir| dir.join(format!("brazierd{}", std::env::consts::EXE_SUFFIX)))
            .find(|path| path.is_file())
            .context("Build brazierd first")?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let child = tokio::process::Command::new(bin)
            .args(["--service", "--host", "0.0.0.0", "--port"])
            .arg(port.to_string())
            .arg("--data-dir")
            .arg(dir)
            .env("BRAZIER_API_KEY", "live-test-owner")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        for _ in 0..100 {
            let origin = format!("http://127.0.0.1:{port}");
            match Daemon::verified(Client::new(), origin, "live-test-owner".into(), None).await {
                Ok((host, info)) => {
                    let mut created = checked(
                        host.request(Method::POST, PAIRS)
                            .json(&json!({"client_name":"Live test","scopes":["inference"]})),
                    )
                    .await?
                    .json::<Value>()
                    .await?;
                    created["instance"] = info["instance_id"].clone();
                    return Ok((child, host, created));
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        anyhow::bail!("The host did not start")
    }

    #[tokio::test]
    #[ignore = "requires built brazierd and loopback"]
    async fn a_typed_code_pairs_with_a_live_host_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (_child, api, created) = live_host(dir.path()).await?;
        let shown = text(&created["short_code"]);
        let last = if shown.ends_with('1') { "2" } else { "1" };
        let wrong = Code::parse(&format!("{}{last}", &shown[..shown.len() - 1])).unwrap();
        let live = api.origin().replace("http://", "https://");
        // One dead address among the host's must not hold up the rest.
        let origins = ["https://127.0.0.1:1".to_owned(), live.clone()];
        let refused = preview_code(&wrong, &origins).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("not accepted"),
            "{refused:#}"
        );
        let code = Code::parse(&shown).context("No code")?;
        let review = preview_code(&code, &origins).await?;
        assert_eq!(review["invite"]["pairingId"], created["pairing"]["id"]);
        let connected = claim(review.clone(), false).await?;
        assert_eq!(connected.daemon.origin(), live);
        assert!(claim(review, false).await.is_err());
        assert!(preview_code(&code, &origins).await.is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires built brazierd and permission to use the local network"]
    async fn a_live_host_is_discovered_and_found_again_after_moving() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (_child, _api, created) = live_host(dir.path()).await?;
        let instance = text(&created["instance"]);
        let mut browser = Browser::new()?;
        let host = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let hosts = browser.changed().await.context("The search ended")?;
                if let Some(host) = hosts
                    .into_iter()
                    .find(|host| host.instance_id == instance && host.pairing_name.is_some())
                {
                    return anyhow::Ok(host);
                }
            }
        })
        .await
        .context("Not found. May this process use the local network?")??;
        let code = Code::parse(&text(&created["short_code"])).context("No code")?;
        let review = preview_code(&code, &host.origins).await?;
        let mut saved = json!({
            "daemonInstanceId":instance,"apiKey":"live-test-owner",
            "certificateSha256":review["invite"]["certificateSha256"],
            "baseUrl":"https://127.0.0.1:1"
        });
        // Refused at once, and never answering at all.
        for gone in ["https://127.0.0.1:1", "https://192.0.2.1:7614"] {
            let started = std::time::Instant::now();
            let (_, origin) = locate(&saved, gone).await?;
            println!("{gone}: found after {:?}", started.elapsed());
            assert!(host.origins.contains(&origin));
        }
        // Announcing the right ID is not enough without the right certificate.
        saved["certificateSha256"] = json!("00".repeat(32));
        assert!(locate(&saved, "https://127.0.0.1:1").await.is_err());
        Ok(())
    }

    #[test]
    fn generated_pairing_qr_can_be_imported() -> Result<()> {
        let invite = "brazier-pairing:test-invitation";
        let bytes = qr_png(invite)?;
        let image =
            image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.into_luma8();
        assert_eq!(decode_qr(image)?, invite);
        assert!(decode_qr(image::GrayImage::new(32, 32)).is_err());
        Ok(())
    }

    #[test]
    fn a_typed_address_means_the_hosts_https_port() {
        for (typed, origin) in [
            (" 192.168.1.20 ", "https://192.168.1.20:7614"),
            ("192.168.1.20:9000", "https://192.168.1.20:9000"),
            ("studio.local/", "https://studio.local:7614"),
            ("host.example:443", "https://host.example"),
            ("https://host.example", "https://host.example"),
        ] {
            assert_eq!(typed_origin(typed).unwrap(), origin);
        }
        for bad in ["", "http://192.168.1.20", "me@host", "host/path", "a b"] {
            assert!(typed_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_shared_invitation_leaves_out_what_the_receiver_does_not_need() {
        let invite = json!({
            "version":1,"origin":"https://192.168.1.20:7614","pairingId":"id","code":"secret",
            "expiresAt":4102444800u64,"shortCode":"123-456-789",
            "previewReachability":{"addresses":[]},"dataScope":{},"warnings":[]
        });
        let encoded = encode(&invite);
        let read: Value =
            serde_json::from_str(encoded.strip_prefix("brazier-pairing:").unwrap()).unwrap();
        assert!(validate(&read).is_ok());
        for extra in ["shortCode", "previewReachability", "dataScope", "warnings"] {
            assert!(read.get(extra).is_none(), "{extra}");
        }
    }

    #[test]
    fn manual_http_requires_opt_in_and_a_private_literal() {
        for origin in [
            "http://127.0.0.1:7615",
            "http://10.0.0.1",
            "http://100.64.0.1",
            "http://169.254.1.1",
            "http://172.31.0.1",
            "http://192.168.1.1",
            "http://[::1]",
            "http://[fd00::1]",
        ] {
            assert!(manual_origin(origin, false).is_err(), "{origin}");
            assert_eq!(manual_origin(origin, true).unwrap(), origin);
        }
        for origin in [
            "http://8.8.8.8",
            "http://100.128.0.1",
            "http://host.local",
            "http://192.168.1.1:0",
            "http://[2001:db8::1]",
            "http://[::ffff:8.8.8.8]",
            "http://secret@192.168.1.1",
            "http://192.168.1.1/path",
            "http://192.168.1.1?#",
        ] {
            assert!(manual_origin(origin, true).is_err(), "{origin}");
        }
        assert!(manual_client("http://127.0.0.1", &json!("f".repeat(64))).is_err());
        assert!(manual_origin("https://example.com", false).is_ok());
    }
    #[test]
    fn routes_follow_the_host_network_preference() {
        let interfaces = [
            ("utun1".to_string(), "100.100.1.1".parse().unwrap()),
            ("bridge0".to_string(), "192.168.1.3".parse().unwrap()),
            (
                if cfg!(windows) { "Wi-Fi" } else { "en0" }.to_string(),
                "10.1.2.3".parse().unwrap(),
            ),
        ];
        assert_eq!(
            Route::Automatic
                .address(interfaces.clone().into_iter())
                .unwrap()
                .octets(),
            [10, 1, 2, 3]
        );
        assert_eq!(
            Route::Tailscale
                .address(interfaces.clone().into_iter())
                .unwrap()
                .octets(),
            [100, 100, 1, 1]
        );
        assert!(Route::Lan.address(interfaces.into_iter().take(2)).is_err());
        for host in [
            "localhost.",
            "app.localhost",
            "127.0.1.3",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "0.0.0.0",
        ] {
            assert!(shareable(&format!("https://{host}")).is_err());
        }
        assert!(certificate_pin("aa").is_err());
        assert_eq!(certificate_pin(&"AB".repeat(32)).unwrap(), "ab".repeat(32));
    }

    #[test]
    fn inactive_invitations_cannot_be_shared() {
        let mut pairing = json!({"expires_at":4102444800u64,"attempts":1,"max_attempts":2});
        assert!(remaining(&pairing).is_some());
        for (key, bad) in [
            ("attempts", json!(2)),
            ("consumed_at", json!("yesterday")),
            ("expires_at", json!(1)),
        ] {
            let old = pairing[key].take();
            pairing[key] = bad;
            assert!(remaining(&pairing).is_none());
            pairing[key] = old;
        }
    }

    #[test]
    fn connectivity_probe_classifies_identity_and_permission_failures() {
        use super::{HostHealth, classify_ping_status};
        let connected = classify_ping_status(
            200,
            &json!({"daemon":{"display_name":"Studio"},"user":{"name":"Dylan"}}),
        );
        assert_eq!(connected.label(), "Connected");
        assert!(connected.is_connected());
        let restarted = classify_ping_status(
            200,
            &json!({"restarted":true,"advice":"The host restarted."}),
        );
        assert_eq!(restarted.label(), "Connected");
        assert!(restarted.detail().contains("restarted"));

        let revoked = classify_ping_status(401, &json!({"error":{"message":"Client revoked"}}));
        assert_eq!(revoked.label(), "Access revoked");
        assert!(matches!(revoked, HostHealth::AccessRevoked(_)));

        let forbidden = classify_ping_status(
            403,
            &json!({"error":{"message":"Scope required","advice":"Ask the owner for management access."}}),
        );
        assert_eq!(forbidden.label(), "Forbidden");
        assert!(forbidden.detail().contains("Ask the owner"));

        let changed = classify_ping_status(
            409,
            &json!({"error":{"code":"identity_changed","message":"Different host","details":{"advice":"Verify the host."}}}),
        );
        assert_eq!(changed.label(), "Identity changed");
        assert!(changed.detail().contains("Verify the host"));
        assert!(matches!(changed.tone(), crate::ember::Tone::Danger));

        let down = classify_ping_status(503, &json!({"error":{"message":"Starting"}}));
        assert_eq!(down.label(), "Unreachable");
    }

    #[test]
    fn reject_unsafe_invites() {
        let mut i = json!({"version":1,"origin":"https://example.com:7614","code":"123","pairingId":"a","expiresAt":4102444800u64});
        assert!(validate(&i).is_ok());
        for (k, v) in [
            ("expiresAt", json!(1)),
            ("origin", json!("http://example.org")),
            ("pairingId", json!("../admin")),
        ] {
            let old = i[k].take();
            i[k] = v;
            assert!(validate(&i).is_err());
            i[k] = old;
        }
        assert!(client(&json!("00")).is_err());
        assert!(qr("example").is_ok());
    }
}
