//! Invites carry a one-use secret and optionally the self-signed leaf fingerprint.
//! Each pinned client is private to one origin. Redirects and proxies stay off.
use crate::{
    daemon::{Daemon, checked, remote_origin},
    session::text,
};
use anyhow::{Context, Result, ensure};
use reqwest::{Client, Method};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
struct Leaf([u8; 32]);
impl ServerCertVerifier for Leaf {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if Sha256::digest(leaf).as_slice() != self.0 {
            return Err(rustls::Error::General(
                "The saved Brazier certificate no longer matches. Verify the change with the host owner, then ask for a new invitation and re-pair in Connections → Pair.".into(),
            ));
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
    let mut builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10));
    if !pin.is_null() {
        let mut hash = [0; 32];
        hex::decode_to_slice(pin.as_str().context("Invalid certificate pin")?, &mut hash)?;
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Leaf(hash)))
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

/// Only public profile information crosses into GPUI. The ID distinguishes
/// accounts that share an origin, including when a profile is renamed.
#[derive(Clone)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub origin: String,
    pub pin: String,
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
        })
    }
}

pub struct Connected {
    pub daemon: Daemon,
    pub profile: Option<Profile>,
    pub warning: Option<String>,
}

pub async fn claim(review: Value, save: bool) -> Result<Connected> {
    let invite = &review["invite"];
    let origin = validate(invite)?;
    let id = text(&invite["pairingId"]);
    let instance = review["preview"]["daemon"]["instance_id"]
        .as_str()
        .context("Preview the invitation first")?;
    let client = client(&invite["certificateSha256"])?;
    let body = json!({"code":invite["code"],"expected_daemon_instance_id":instance,"client_name":"Brazier desktop"});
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
    let mut child = Command::new(binary)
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
        ensure!(
            manual_origin(&text(&old["baseUrl"]), old["allowPrivateHttp"] == true)? == origin
                && old["certificateSha256"] == pin,
            "Enter the API key again when changing the address or certificate"
        );
        text(&old["apiKey"])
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

pub async fn reconnect(id: &str) -> Result<Connected> {
    let p = lookup(id).await?;
    let profile = Profile::from_shared(&p).context("Invalid host profile")?;
    let (candidate, _) = Daemon::verified(
        manual_client(&profile.origin, &p["certificateSha256"])?,
        profile.origin.clone(),
        text(&p["apiKey"]),
        p["daemonInstanceId"].as_str(),
    )
    .await?;
    Ok(Connected {
        daemon: candidate,
        profile: Some(profile),
        warning: None,
    })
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
    let (clients, invites, users) = tokio::join!(
        api.list("/api/v1/auth/clients"),
        api.list(PAIRS),
        api.list(USERS)
    );
    // Only administrators can enumerate accounts.
    Ok(json!({"access":status, "clients":clients?, "invites":invites?, "users":users.ok()}))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvitationEndpoint {
    LocalListener,
    External,
}

fn invitation_address(
    access: &Value,
    route: Route,
    local_address: impl FnOnce(Route) -> Result<std::net::IpAddr>,
) -> Result<std::net::IpAddr> {
    if (access["bound_to_single_address"] == true || route == Route::Automatic)
        && let Some(ip) = access["tls_advertised_address"]
            .as_str()
            .and_then(|ip| ip.parse().ok())
    {
        return Ok(ip);
    }
    local_address(route)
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

pub async fn invite(api: &Daemon, form: Invitation) -> Result<(Value, InvitationEndpoint)> {
    invite_with_address(api, form, |route| route.local_address().map(Into::into)).await
}

pub(crate) async fn invite_with_address(
    api: &Daemon,
    form: Invitation,
    local_address: impl FnOnce(Route) -> Result<std::net::IpAddr>,
) -> Result<(Value, InvitationEndpoint)> {
    ensure!(!form.scopes.is_empty(), "Select at least one permission");
    let mut pin = certificate_pin(&form.pin)?;
    let info = checked(api.request(Method::GET, "/api/v1/daemon/info"))
        .await?
        .json::<Value>()
        .await?;
    let daemon = &info["daemon"];
    let (origin, endpoint) = if !form.address.is_empty() {
        (shareable(&form.address)?, InvitationEndpoint::External)
    } else if !api.is_local() {
        (shareable(api.origin())?, InvitationEndpoint::External)
    } else {
        let mut access = access_status(api).await?;
        let mut ip = invitation_address(&access, form.route, local_address)?;
        if access["listening"] != true {
            api.access(true).await?;
            access = access_status(api).await?;
            ip = invitation_address(&access, form.route, |_| Ok(ip))?;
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
        let port = u16::try_from(port)?;
        (
            format!("https://{}", std::net::SocketAddr::new(ip, port)),
            InvitationEndpoint::LocalListener,
        )
    };
    // Prove the advertised endpoint reaches this daemon before issuing any code.
    let probe = checked(
        client(&pin)?
            .post(format!(
                "{origin}{PAIRS}/00000000-0000-0000-0000-000000000000/preview"
            ))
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
        "expiresAt": p["expires_at"], "certificateSha256": pin
    });
    validate(&invite)?;
    Ok((invite, endpoint))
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
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_pairing_qr_can_be_imported() -> Result<()> {
        let invite = "brazier-pairing:test-invitation";
        let bytes = qr_png(invite)?;
        let image =
            image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.into_luma8();
        assert_eq!(crate::scanner::decode(image)?, invite);
        assert!(crate::scanner::decode(image::GrayImage::new(32, 32)).is_err());
        Ok(())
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
    #[cfg(target_os = "macos")]
    #[ignore = "requires macOS Vision and the Swift compiler"]
    fn qr_image_survives_the_camera_decoder() -> Result<()> {
        use std::process::Command;
        let temp = tempfile::tempdir()?;
        let path = temp.path();
        let sample = json!({
            "version":1,"origin":"https://host.example:7614","hostName":"Studio Mac",
            "pairingId":uuid::Uuid::new_v4(),"code":"a".repeat(48),"scopes":["inference","agent"],
            "expiresAt":4102444800_u64,"certificateSha256":"01".repeat(32)
        });
        validate(&sample)?;
        let encoded = format!("brazier-pairing:{sample}");
        std::fs::write(path.join("invite.png"), qr_png(&encoded)?)?;
        std::fs::write(
            path.join("main.swift"),
            r#"
            import Foundation
            import Vision
            let image = VNImageRequestHandler(url: URL(fileURLWithPath: "invite.png"))
            if let text = try QRCodeCapture.readQRCode(from: image) {
                FileHandle.standardOutput.write(Data(text.utf8))
            }
        "#,
        )?;
        let decoder = path.join("decode");
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../macos/Sources/BrazierMac/Connections/PairingScanner.swift");
        ensure!(
            Command::new("swiftc")
                .current_dir(path)
                .arg(source)
                .args(["main.swift", "-o"])
                .arg(&decoder)
                .status()?
                .success(),
            "Could not build scanner probe"
        );
        let output = Command::new(decoder).current_dir(path).output()?;
        ensure!(
            output.status.success(),
            "Vision failed to decode the test image"
        );
        assert_eq!(String::from_utf8(output.stdout)?, encoded);
        Ok(())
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
    fn wildcard_launcher_listener_honors_explicit_tailscale_route() {
        let mut access = json!({
            "managed_by_launcher":true,"bound_to_single_address":false,
            "tls_advertised_address":"192.168.0.2"
        });
        let resolve = |route: Route| {
            route
                .address([("tailscale0".into(), "100.64.0.2".parse().unwrap())].into_iter())
                .map(Into::into)
        };
        assert_eq!(
            invitation_address(&access, Route::Tailscale, resolve)
                .unwrap()
                .to_string(),
            "100.64.0.2"
        );
        assert_eq!(
            invitation_address(&access, Route::Automatic, resolve)
                .unwrap()
                .to_string(),
            "192.168.0.2"
        );
        access["bound_to_single_address"] = json!(true);
        assert_eq!(
            invitation_address(&access, Route::Tailscale, resolve)
                .unwrap()
                .to_string(),
            "192.168.0.2"
        );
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
