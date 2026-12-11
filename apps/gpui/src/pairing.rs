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

pub async fn claim(review: Value, save: bool) -> Result<Daemon> {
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
    let candidate = Daemon::verified(client, origin.clone(), key.clone(), Some(instance)).await?;
    if save {
        let name = text(&review["preview"]["daemon"]["display_name"]);
        let profile = json!({"id":uuid::Uuid::new_v4(),"name":name,"baseUrl":origin,
            "apiKey":key,"daemonInstanceId":instance,"certificateSha256":invite["certificateSha256"],"followsHostName":true});
        shared(json!({"operation":"upsert","profile":profile}))
            .await
            .context(
                "Paired but could not save. Revoke this device on the host before pairing again",
            )?;
    }
    Ok(candidate)
}

// The existing daemon helper owns Keychain access. Never forward the raw
// credential list to a UI event, an argument list or a diagnostic.
async fn shared(request: Value) -> Result<Vec<Value>> {
    use std::process::Stdio;
    use tokio::{io::AsyncWriteExt, process::Command};
    ensure!(cfg!(target_os = "macos"), "Keychain profiles require macOS");
    let binary = std::env::current_exe()?.with_file_name("brazierd");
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
        "Could not access shared connections. Check Keychain access."
    );
    let mut response: Value = serde_json::from_slice(&result.stdout)?;
    Ok(serde_json::from_value(response["profiles"].take())?)
}
pub async fn saved() -> Result<Value> {
    let mut profiles = vec![];
    for p in shared(json!({"operation":"list"})).await? {
        if remote_origin(&text(&p["baseUrl"])).is_ok() {
            profiles.push(json!({"id":p["id"],"name":p["name"],"origin":p["baseUrl"]}));
        }
    }
    Ok(json!({"profiles":profiles}))
}
pub async fn reconnect(id: &str) -> Result<Daemon> {
    let p = shared(json!({"operation":"list"}))
        .await?
        .into_iter()
        .find(|p| p["id"] == id)
        .context("Profile no longer exists")?;
    let origin = remote_origin(&text(&p["baseUrl"]))?;
    Daemon::verified(
        client(&p["certificateSha256"])?,
        origin,
        text(&p["apiKey"]),
        p["daemonInstanceId"].as_str(),
    )
    .await
}

pub async fn devices(api: &Daemon) -> Result<Value> {
    let status = checked(api.request(Method::GET, "/api/v1/daemon/remote-access"))
        .await?
        .json::<Value>()
        .await?;
    let clients = api.list("/api/v1/auth/clients").await?;
    let invites = api.list(PAIRS).await?;
    Ok(json!({"access":status,"clients":clients,"invites":invites}))
}

pub async fn invite(api: &Daemon, address: String, management: bool) -> Result<String> {
    let origin = remote_origin(&address)?;
    let host = reqwest::Url::parse(&origin)?;
    ensure!(
        !matches!(
            host.host_str(),
            None | Some("localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")
        ),
        "Enter this computer’s network address"
    );
    let info = checked(api.request(Method::GET, "/api/v1/daemon/info"))
        .await?
        .json::<Value>()
        .await?;
    let daemon = &info["daemon"];
    let status = checked(api.request(Method::GET, "/api/v1/daemon/remote-access"))
        .await?
        .json::<Value>()
        .await?;
    let pin = &status["tls_certificate_sha256"];
    ensure!(
        status["listening"] == true && pin.is_string(),
        "Enable HTTPS access first"
    );
    let probe = checked(
        client(pin)?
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
    let scopes = if management {
        json!(["inference", "management"])
    } else {
        json!(["inference"])
    };
    let created = checked(
        api.request(Method::POST, PAIRS)
            .json(&json!({"client_name":"Paired device","scopes":scopes,"ttl_seconds":300})),
    )
    .await?
    .json::<Value>()
    .await?;
    let p = &created["pairing"];
    let invite = json!({"version":1,"origin":origin,"hostName":daemon["display_name"],"pairingId":p["id"],"code":created["code"],"scopes":p["scopes"],"expiresAt":p["expires_at"],"certificateSha256":pin});
    validate(&invite)?;
    Ok(format!("brazier-pairing:{invite}"))
}

pub fn qr(input: &str) -> Result<Arc<gpui_kit::Image>> {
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
    Ok(Arc::new(gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        bytes,
    )))
}
#[cfg(test)]
mod tests {
    use super::*;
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
