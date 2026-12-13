use std::{net::IpAddr, process::Stdio, sync::Arc, time::Duration};

use rustls::{ClientConfig, RootCertStore, pki_types::CertificateDer};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpStream,
    process::Command,
    time::timeout,
};
use tokio_rustls::TlsConnector;

async fn handshake(ip: IpAddr, port: u16, der: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(der))?;
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let stream = TlsConnector::from(Arc::new(config))
        .connect(ip.into(), TcpStream::connect((ip, port)).await?)
        .await?;
    Ok(stream.get_ref().1.peer_certificates().unwrap()[0].to_vec())
}

#[tokio::test]
async fn confirmed_owner_request_replaces_the_leaf_on_the_running_listener() -> anyhow::Result<()> {
    let Some(ip) = if_addrs::get_if_addrs()?
        .into_iter()
        .find(|interface| {
            interface.is_oper_up() && !interface.is_loopback() && interface.ip().is_ipv4()
        })
        .map(|interface| interface.ip())
    else {
        eprintln!("Skipping explicit-host test: no non-loopback IPv4 interface");
        return Ok(());
    };
    let directory = tempfile::tempdir()?;
    let original = brazierd::tls::load_or_create(directory.path(), "192.0.2.1".parse()?)?;
    let leaf = directory.path().join("tls/daemon-certificate-v3.der");
    let old_der = std::fs::read(&leaf)?;
    let port = std::net::TcpListener::bind((ip, 0))?.local_addr()?.port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_brazierd"))
        .args([
            "--desktop",
            "--host",
            &ip.to_string(),
            "--port",
            &port.to_string(),
            "--data-dir",
        ])
        .arg(directory.path())
        .env_remove("BRAZIER_API_KEY")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready: Value = timeout(Duration::from_secs(30), async {
        while let Some(line) = stdout.next_line().await? {
            if let Some(payload) = line.strip_prefix("BRAZIER_READY ") {
                return Ok::<Value, anyhow::Error>(serde_json::from_str(payload)?);
            }
        }
        anyhow::bail!("daemon exited before announcing readiness")
    })
    .await??;
    assert_eq!(ready["tls_certificate_sha256"], original.sha256);
    let client = reqwest::Client::builder().no_proxy().build()?;
    let origin = ready["address"].as_str().unwrap();
    let url = format!("{origin}/api/v1/daemon/reissue-certificate");
    let key = ready["api_key"].as_str().unwrap();
    let auth = || client.post(&url).bearer_auth(key);
    let status = client
        .get(format!("{origin}/api/v1/daemon/remote-access"))
        .bearer_auth(key)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(status["tls_advertised_address"], ip.to_string());
    assert_eq!(status["tls_address_mismatch"], true);
    assert_eq!(
        auth()
            .json(&json!({"confirm_repair": true}))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let rotated = auth()
        .header(
            "x-brazier-local-control",
            ready["local_control_key"].as_str().unwrap(),
        )
        .json(&json!({"confirm_repair": true}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_ne!(rotated["tls_certificate_sha256"], original.sha256);
    assert_eq!(rotated["tls_address_mismatch"], false);
    assert_eq!(rotated["tls_local_addresses"], json!([ip]));
    let new_der = std::fs::read(leaf)?;
    let served = timeout(Duration::from_secs(5), handshake(ip, port, new_der.clone())).await??;
    assert_eq!(served, new_der);
    assert_ne!(
        served, old_der,
        "the old leaf fingerprint must no longer match"
    );
    Ok(())
}
