//! `brazierd pair`: invite a device from a terminal, for hosts without the
//! desktop app. It talks to the running daemon as its owner over loopback.

use std::path::Path;

use anyhow::{Context as _, bail, ensure};
use serde_json::{Value, json};

use crate::client_auth::ClientScope;

pub struct Invite {
    pub name: String,
    pub scopes: Vec<ClientScope>,
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The running daemon's loopback address and an owner key for it.
fn running(data_dir: &Path, configured_key: Option<String>) -> anyhow::Result<(String, String)> {
    let desktop = read_json(&data_dir.join("desktop-ready.json"));
    let ready = desktop
        .clone()
        .or_else(|| read_json(&crate::service::ready_path(data_dir)))
        .context(
            "no running Brazier host was found for this data directory; start `brazierd --service --host 0.0.0.0`, or pass its --data-dir",
        )?;
    let key = configured_key
        .or_else(|| desktop.and_then(|ready| ready["api_key"].as_str().map(str::to_owned)))
        .map_or_else(
            || {
                std::fs::read_to_string(crate::service::api_key_path(data_dir))
                    .map(|key| key.trim().to_owned())
                    .context("read this host's owner key; pass it as BRAZIER_API_KEY if you set your own")
            },
            Ok,
        )?;
    let address = ready["address"]
        .as_str()
        .context("the readiness file names no address")?;
    let mut url = reqwest::Url::parse(address).context("read the host's address")?;
    if matches!(url.host_str(), Some("0.0.0.0" | "[::]")) {
        url.set_host(Some("127.0.0.1"))?;
    }
    Ok((url.as_str().trim_end_matches('/').to_owned(), key))
}

pub async fn run(
    data_dir: &Path,
    configured_key: Option<String>,
    invite: Invite,
) -> anyhow::Result<()> {
    let (address, key) = running(data_dir, configured_key)?;
    let body = request_invitation(&address, &key, &invite).await?;
    print!("{}", instructions(&body)?);
    Ok(())
}

async fn request_invitation(address: &str, key: &str, invite: &Invite) -> anyhow::Result<Value> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("{address}/api/v1/auth/pairings"))
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(15))
        .json(&json!({ "client_name": invite.name, "scopes": invite.scopes }))
        .send()
        .await
        .context("reach the Brazier host; is it still running?")?;
    let status = response.status();
    if status.is_success() {
        return response.json().await.context("read the host's invitation");
    }
    // A refusal is JSON from the API, but plain text from the listener itself
    // (426 when plain HTTP arrives from what it sees as another device).
    let text = response.text().await.unwrap_or_default();
    let host = reqwest::Url::parse(address).ok().and_then(|url| {
        let name = url
            .host_str()?
            .trim_start_matches('[')
            .trim_end_matches(']');
        let loopback = name.eq_ignore_ascii_case("localhost")
            || name
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback());
        Some((name.to_owned(), loopback))
    });
    if let Some((ip, loopback)) = host
        && (status == reqwest::StatusCode::UPGRADE_REQUIRED || !loopback)
    {
        bail!(
            "the Brazier host listens only on {ip}, so this terminal reaches it as another device ({status}: {}); restart it with --host 0.0.0.0 or --host 127.0.0.1 to pair from this terminal",
            text.trim()
        );
    }
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|body| body["error"]["message"].as_str().map(str::to_owned));
    bail!(
        "{}",
        message.unwrap_or_else(|| format!(
            "the host refused to create an invitation ({status}): {}",
            text.trim()
        ))
    );
}

fn instructions(body: &Value) -> anyhow::Result<String> {
    let reach = &body["preview_reachability"];
    ensure!(
        reach["listening"] == true,
        "this host only serves this computer; restart it with --host 0.0.0.0, or create the invitation in the desktop app"
    );
    let code = body["short_code"]
        .as_str()
        .context("too many invitations are waiting; try again in a few minutes")?;
    let mut text = format!(
        "Pairing code: {code}\n\n\
         On the other computer, open Connections > Pair, choose this host and type the code.\n\
         It works once, for the next five minutes.\n"
    );
    let addresses: Vec<_> = reach["addresses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["url"].as_str())
        .filter_map(|url| url.strip_prefix("https://"))
        .collect();
    if !addresses.is_empty() {
        text += "\nIf this host is not listed there, enter its address:\n";
        for address in addresses {
            text += &format!("  {address}\n");
        }
    }
    for warning in body["warnings"].as_array().into_iter().flatten() {
        if let Some(message) = warning["message"].as_str() {
            text += &format!("\nWarning: {message}\n");
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_the_code_and_where_to_type_it_without_the_long_secret() {
        let mut body = json!({
            "code":"LONG-SECRET", "short_code":"123-456-789",
            "preview_reachability":{"listening":true,"addresses":[{"url":"https://192.168.1.9:7614"}]},
            "warnings":[{"message":"Agent can run commands."}]
        });
        let text = instructions(&body).unwrap();
        assert!(text.contains("123-456-789") && text.contains("  192.168.1.9:7614\n"));
        assert!(text.contains("Agent can run commands.") && !text.contains("LONG-SECRET"));
        body["preview_reachability"]["listening"] = json!(false);
        assert!(instructions(&body).is_err());
    }

    // A daemon bound to a LAN address sees this terminal as another device
    // and answers plain HTTP with a text/plain 426, not the API's JSON.
    #[tokio::test]
    async fn explains_a_lan_only_bind_instead_of_a_generic_refusal() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await;
            let body = "This Brazier daemon requires HTTPS from other devices.\n";
            let response = format!(
                "HTTP/1.1 426 Upgrade Required\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });
        let invite = Invite {
            name: "Tablet".into(),
            scopes: vec![ClientScope::Inference],
        };
        let error = request_invitation(&address, "owner", &invite)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("listens only on 127.0.0.1"), "{error}");
        assert!(error.contains("--host 0.0.0.0"), "{error}");
        assert!(error.contains("requires HTTPS"), "{error}");
        server.await.unwrap();
    }

    #[test]
    fn finds_a_service_by_its_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(running(dir.path(), None).is_err());
        std::fs::create_dir_all(dir.path().join("service")).unwrap();
        std::fs::write(
            crate::service::ready_path(dir.path()),
            br#"{"address":"http://0.0.0.0:7614"}"#,
        )
        .unwrap();
        std::fs::write(crate::service::api_key_path(dir.path()), "owner\n").unwrap();
        assert_eq!(
            running(dir.path(), None).unwrap(),
            ("http://127.0.0.1:7614".to_owned(), "owner".to_owned())
        );
        assert_eq!(running(dir.path(), Some("mine".into())).unwrap().1, "mine");
    }
}
