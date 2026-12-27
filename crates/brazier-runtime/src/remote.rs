//! Remote OpenAI-compatible connections.
//!
//! Brazier runs models locally, and that is the point of it. But an
//! OpenAI-compatible server someone already has — vLLM on a workstation down the
//! hall, llama-server on another machine, an Ollama box — is the same wire
//! protocol the local engines speak, and refusing to talk to it means keeping a
//! second application open for the same conversation.
//!
//! Connections are explicit and named: a base URL, an optional key, and a label.
//! Nothing is discovered, nothing is contacted until it is configured, and a
//! remote model's id says where it came from, so a conversation's run history
//! records that the answer was produced somewhere else.
//!
//! Keys are stored beside the connection list, with the file mode restricted on
//! Unix, and are never included in what the API returns — the UI is told whether
//! a key is set, never what it is.

use std::path::{Path, PathBuf};

use anyhow::Context;
use futures::{StreamExt, stream};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::{ModelCapabilities, ModelDescriptor};

pub const ENGINE: &str = "remote";

/// `remote:{connection}/{model}` — the model id a conversation records.
const PREFIX: &str = "remote:";

/// A configured server, as stored. The key never leaves the daemon.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredConnection {
    pub id: String,
    pub label: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// When true, treat this server as llama.cpp and send `cache_prompt` /
    /// `id_slot` on chat requests (for KV slot pinning with parallel subagents).
    #[serde(default)]
    pub llama_cpp_compatible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_sha256: Option<String>,
}

fn default_true() -> bool {
    true
}

/// A connection as reported over the API: same fields, minus the secret.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PublicConnection {
    pub id: String,
    pub label: String,
    pub base_url: String,
    pub enabled: bool,
    /// Whether a key is stored. Never the key itself.
    pub has_api_key: bool,
    pub llama_cpp_compatible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certificate_sha256: Option<String>,
}

impl From<&StoredConnection> for PublicConnection {
    fn from(connection: &StoredConnection) -> Self {
        Self {
            id: connection.id.clone(),
            label: connection.label.clone(),
            base_url: connection.base_url.clone(),
            enabled: connection.enabled,
            has_api_key: connection.api_key.is_some(),
            llama_cpp_compatible: connection.llama_cpp_compatible,
            certificate_sha256: connection.certificate_sha256.clone(),
        }
    }
}

pub fn connections_file(data_dir: &Path) -> PathBuf {
    data_dir.join("remote").join("connections.json")
}

pub fn load(data_dir: &Path) -> Vec<StoredConnection> {
    let path = connections_file(data_dir);
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub async fn save(data_dir: &Path, connections: &[StoredConnection]) -> anyhow::Result<()> {
    let path = connections_file(data_dir);
    crate::persistence::write_json(&path, connections, "remote connections").await
}

/// Add or replace one connection, keeping a stored key when none is supplied.
///
/// Editing a label or a URL should not require retyping a secret, and a UI that
/// cannot read the key back cannot resend it.
pub async fn upsert(data_dir: &Path, connection: StoredConnection) -> anyhow::Result<()> {
    let mut connection = connection;
    connection.id = normalize_id(&connection.id)?;
    connection.base_url = normalize_base_url(&connection.base_url)?;
    if connection.label.trim().is_empty() {
        connection.label = connection.id.clone();
    }
    let mut connections = load(data_dir);
    if let Some(existing) = connections
        .iter()
        .find(|entry| entry.id == connection.id)
        .cloned()
    {
        if connection.api_key.is_none() {
            connection.api_key = existing.api_key;
        }
        if connection.certificate_sha256.is_none() {
            connection.certificate_sha256 = existing.certificate_sha256;
            if connection.certificate_sha256.is_some() {
                anyhow::ensure!(
                    reqwest::Url::parse(&connection.base_url)?.origin()
                        == reqwest::Url::parse(&existing.base_url)?.origin(),
                    "changing the origin of a pinned connection requires an explicit certificate pin",
                );
            }
        }
    }
    connection.certificate_sha256 = connection
        .certificate_sha256
        .map(|pin| pin.trim().to_ascii_lowercase())
        .filter(|pin| !pin.is_empty());
    connection.api_key = connection
        .api_key
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty());
    validate_connection_transport(&connection)?;
    connections.retain(|entry| entry.id != connection.id);
    connections.push(connection);
    connections.sort_by(|a, b| a.id.cmp(&b.id));
    save(data_dir, &connections).await
}

pub async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    let mut connections = load(data_dir);
    let before = connections.len();
    connections.retain(|entry| entry.id != id);
    anyhow::ensure!(connections.len() < before, "no remote connection `{id}`");
    save(data_dir, &connections).await
}

pub fn find(data_dir: &Path, id: &str) -> Option<StoredConnection> {
    load(data_dir)
        .into_iter()
        .find(|entry| entry.id == id && validate_connection_transport(entry).is_ok())
}

/// Ids appear in model ids and in URLs, so they are kept to a boring alphabet.
pub fn normalize_id(id: &str) -> anyhow::Result<String> {
    let id = id.trim().to_ascii_lowercase();
    anyhow::ensure!(!id.is_empty(), "a connection id is required");
    anyhow::ensure!(
        id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "a connection id may only contain letters, digits, `-`, and `_`"
    );
    Ok(id)
}

/// Accept what someone would paste, and refuse what cannot be a server.
///
/// A trailing `/v1` is removed because every call site appends its own path;
/// leaving it produced `/v1/v1/chat/completions`, which fails with a 404 that
/// says nothing about the cause.
pub fn normalize_base_url(url: &str) -> anyhow::Result<String> {
    let url = url.trim().trim_end_matches('/');
    anyhow::ensure!(!url.is_empty(), "a base URL is required");
    anyhow::ensure!(
        url.starts_with("http://") || url.starts_with("https://"),
        "a base URL must start with http:// or https://"
    );
    let parsed = reqwest::Url::parse(url).context("that base URL could not be parsed")?;
    anyhow::ensure!(parsed.host_str().is_some(), "that base URL has no host");
    anyhow::ensure!(
        parsed.username().is_empty() && parsed.password().is_none(),
        "put credentials in the API key field, not in the base URL"
    );
    anyhow::ensure!(
        parsed.query().is_none() && parsed.fragment().is_none(),
        "a base URL cannot contain a query or fragment"
    );
    Ok(url.trim_end_matches("/v1").trim_end_matches('/').to_owned())
}

pub fn validate_connection_transport(connection: &StoredConnection) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(&connection.base_url)?;
    if let Some(pin) = connection.certificate_sha256.as_deref() {
        anyhow::ensure!(
            parsed.scheme() == "https",
            "certificate pinning requires HTTPS"
        );
        parse_pin(pin)?;
    }
    if connection.api_key.is_none() || parsed.scheme() == "https" {
        return Ok(());
    }
    let host = parsed.host_str().context("that base URL has no host")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    let private = host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
        std::net::IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
        }
        std::net::IpAddr::V6(ip) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
    });
    anyhow::ensure!(
        private,
        "an API key requires HTTPS unless the remote server is a private address literal"
    );
    Ok(())
}

fn parse_pin(pin: &str) -> anyhow::Result<[u8; 32]> {
    let mut hash = [0; 32];
    hex::decode_to_slice(pin, &mut hash)
        .context("certificate_sha256 must be a 64-character hex SHA-256 fingerprint")?;
    Ok(hash)
}

#[derive(Debug)]
struct PinnedCertificate {
    expected: [u8; 32],
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _chain: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if Sha256::digest(leaf.as_ref())[..] == self.expected[..] {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "remote TLS certificate fingerprint mismatch".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

pub(crate) fn client(pin: Option<&str>) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if let Some(pin) = pin {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let verifier = PinnedCertificate {
            expected: parse_pin(pin)?,
            algorithms: provider.signature_verification_algorithms,
        };
        let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(provider))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(verifier))
            .with_no_client_auth();
        builder = builder.https_only(true).use_preconfigured_tls(tls);
    }
    Ok(builder.build()?)
}

/// The model id a conversation stores for a model served remotely.
pub fn model_id(connection_id: &str, model: &str) -> String {
    format!("{PREFIX}{connection_id}/{model}")
}

/// Split a remote model id back into its connection and the server's own name.
pub fn parse_model_id(model_id: &str) -> Option<(String, String)> {
    let rest = model_id.strip_prefix(PREFIX)?;
    let (connection, model) = rest.split_once('/')?;
    if connection.is_empty() || model.is_empty() {
        return None;
    }
    Some((connection.to_owned(), model.to_owned()))
}

pub fn is_remote_model(model_id: &str) -> bool {
    parse_model_id(model_id).is_some()
}

/// Capabilities claimed for a remote model.
///
/// Deliberately plain: the protocol says nothing about what a server supports,
/// so this advertises what an OpenAI-compatible endpoint is expected to do and
/// nothing more. Claiming vision here would send image parts to a server that
/// may reject them, and the honest failure is better than a silent one.
/// The Vision switch in the model's settings is how the user says otherwise.
pub fn capabilities() -> ModelCapabilities {
    ModelCapabilities {
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
        streaming: true,
        tools: true,
        reasoning: false,
        max_context_length: None,
        reasoning_modes: Vec::new(),
        harmony: false,
        audio_input: None,
        computer_use: false,
    }
}

/// Model names a server reports, from `GET {base}/v1/models`.
pub async fn fetch_model_names(
    _http: &reqwest::Client,
    connection: &StoredConnection,
) -> anyhow::Result<Vec<String>> {
    validate_connection_transport(connection)?;
    let no_redirects = client(connection.certificate_sha256.as_deref())?;
    let mut request = no_redirects
        .get(format!("{}/v1/models", connection.base_url))
        .timeout(std::time::Duration::from_secs(15));
    if let Some(key) = connection.api_key.as_deref() {
        request = request.bearer_auth(key);
    }
    let mut response = request
        .send()
        .await
        .with_context(|| format!("could not reach {}", connection.base_url))?;
    let status = response.status();
    anyhow::ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= 4 * 1024 * 1024),
        "{} returned a response larger than 4 MiB",
        connection.base_url
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 4 * 1024 * 1024,
            "remote model list response exceeds 4 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&bytes);
    anyhow::ensure!(
        status.is_success(),
        "{} returned {status}: {}",
        connection.base_url,
        body.chars().take(200).collect::<String>()
    );
    let payload: serde_json::Value =
        serde_json::from_str(&body).context("that server's model list was not JSON")?;
    let names = payload
        .get("data")
        .and_then(|data| data.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("id").and_then(|id| id.as_str()))
                .map(|id| id.to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(names)
}

/// Every enabled connection's models, as descriptors.
///
/// One unreachable server must not empty the model list: a machine that is
/// asleep is a normal state for a remote, and the local models are still there.
pub async fn list_models(http: &reqwest::Client, data_dir: &Path) -> Vec<ModelDescriptor> {
    let mut models = Vec::new();
    // A sleeping server shouldn't delay connecting to every other host.
    // Bound the number of simultaneous requests and sort the final result.
    let enabled = load(data_dir).into_iter().filter(|entry| entry.enabled);
    let mut listings = stream::iter(enabled)
        .map(|connection| async move {
            let result = fetch_model_names(http, &connection).await;
            (connection, result)
        })
        .buffer_unordered(4);
    while let Some((connection, result)) = listings.next().await {
        match result {
            Ok(names) => {
                for name in names {
                    let mut caps = capabilities();
                    if crate::models_store::looks_like_computer_use_model(&name) {
                        // Fara-class remotes need vision + CU even though generic
                        // remotes stay text-only by default.
                        if !caps.input_modalities.iter().any(|m| m == "image") {
                            caps.input_modalities.push("image".into());
                        }
                        caps.computer_use = true;
                    }
                    models.push(ModelDescriptor {
                        operations: vec!["chat".into()],
                        id: model_id(&connection.id, &name),
                        name: format!("{} · {name}", connection.label),
                        engine: ENGINE.to_owned(),
                        capabilities: caps,
                        size_bytes: None,
                        read_only: true,
                        library_label: Some(connection.label.clone()),
                    });
                }
            }
            Err(error) => {
                tracing::debug!(connection = %connection.id, %error, "remote model list failed");
            }
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ids_round_trip() {
        let id = model_id("workstation", "Qwen/Qwen3-8B");
        assert_eq!(id, "remote:workstation/Qwen/Qwen3-8B");
        let (connection, model) = parse_model_id(&id).unwrap();
        assert_eq!(connection, "workstation");
        // Only the first slash separates them: model names contain slashes.
        assert_eq!(model, "Qwen/Qwen3-8B");
        assert!(parse_model_id("gguf:acme/demo.gguf").is_none());
        assert!(parse_model_id("remote:workstation").is_none());
    }

    #[test]
    fn base_urls_are_normalized_not_guessed() {
        assert_eq!(
            normalize_base_url("http://10.0.0.4:8000/v1/").unwrap(),
            "http://10.0.0.4:8000"
        );
        assert_eq!(
            normalize_base_url(" https://api.example.com ").unwrap(),
            "https://api.example.com"
        );
        for bad in [
            "",
            "example.com:8000",
            "ftp://example.com",
            "http://",
            "https://user@example.com",
            "https://user:secret@example.com",
            "https://example.com?token=secret",
            "https://example.com/#fragment",
        ] {
            assert!(normalize_base_url(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn api_keys_require_confidential_transport_or_a_private_ip_literal() {
        let connection = |base_url: &str| StoredConnection {
            id: "work".into(),
            label: "Workstation".into(),
            base_url: base_url.into(),
            api_key: Some("secret".into()),
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        };

        assert!(validate_connection_transport(&connection("https://api.example.com")).is_ok());
        assert!(validate_connection_transport(&connection("http://127.0.0.1:8080")).is_ok());
        assert!(validate_connection_transport(&connection("http://10.0.0.4:8080")).is_ok());
        assert!(validate_connection_transport(&connection("http://api.example.com")).is_err());
        assert!(validate_connection_transport(&connection("http://labbox.local")).is_err());
    }

    #[test]
    fn ids_stay_boring() {
        assert_eq!(normalize_id(" Workstation ").unwrap(), "workstation");
        for bad in ["", "has space", "has/slash", "has:colon"] {
            assert!(normalize_id(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn llama_cpp_compatible_defaults_off() {
        let connection: StoredConnection = serde_json::from_str(
            r#"{"id":"work","label":"Work","base_url":"http://127.0.0.1:8080"}"#,
        )
        .unwrap();
        assert!(!connection.llama_cpp_compatible);
        let public = PublicConnection::from(&connection);
        assert!(!public.llama_cpp_compatible);
    }

    #[tokio::test]
    async fn editing_a_connection_keeps_the_key_it_was_not_told() {
        let dir = tempfile::tempdir().unwrap();
        upsert(
            dir.path(),
            StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url: "http://10.0.0.4:8000".into(),
                api_key: Some("secret".into()),
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        upsert(
            dir.path(),
            StoredConnection {
                id: "work".into(),
                label: "Renamed".into(),
                base_url: "http://10.0.0.5:8000/v1".into(),
                api_key: None,
                enabled: false,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();

        let stored = find(dir.path(), "work").unwrap();
        assert_eq!(stored.label, "Renamed");
        assert_eq!(stored.base_url, "http://10.0.0.5:8000");
        assert!(!stored.enabled);
        assert_eq!(stored.api_key.as_deref(), Some("secret"));
        // What the API would report carries no secret.
        let public = PublicConnection::from(&stored);
        assert!(public.has_api_key);
        let json = serde_json::to_string(&public).unwrap();
        assert!(!json.contains("secret"), "{json}");
    }

    #[tokio::test]
    async fn clearing_a_key_is_possible() {
        let dir = tempfile::tempdir().unwrap();
        let connection = StoredConnection {
            id: "work".into(),
            label: "Workstation".into(),
            base_url: "http://10.0.0.4:8000".into(),
            api_key: Some("secret".into()),
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        };
        upsert(dir.path(), connection.clone()).await.unwrap();
        upsert(
            dir.path(),
            StoredConnection {
                api_key: Some("   ".into()),
                ..connection
            },
        )
        .await
        .unwrap();
        assert_eq!(find(dir.path(), "work").unwrap().api_key, None);
    }

    #[tokio::test]
    async fn removing_something_that_is_not_there_says_so() {
        let dir = tempfile::tempdir().unwrap();
        assert!(remove(dir.path(), "ghost").await.is_err());
    }

    /// A stub OpenAI-compatible server that records the Authorization header.
    async fn stub_server(
        body: &'static str,
        status: axum::http::StatusCode,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Option<String>>>) {
        use axum::{extract::State, routing::get};
        type Seen = std::sync::Arc<std::sync::Mutex<Option<String>>>;
        let seen: Seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let router = axum::Router::new()
            .route(
                "/v1/models",
                get(
                    move |State(seen): State<Seen>, headers: axum::http::HeaderMap| async move {
                        *seen.lock().unwrap() = headers
                            .get("authorization")
                            .and_then(|value| value.to_str().ok())
                            .map(|value| value.to_owned());
                        (status, body)
                    },
                ),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://127.0.0.1:{port}"), seen)
    }

    #[tokio::test]
    async fn lists_what_a_server_says_it_serves_and_sends_the_key() {
        let (base_url, seen) = stub_server(
            r#"{"object":"list","data":[{"id":"qwen3-8b"},{"id":"llama-3.1-8b"}]}"#,
            axum::http::StatusCode::OK,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        upsert(
            dir.path(),
            StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url,
                api_key: Some("sk-test".into()),
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();

        let models = list_models(&reqwest::Client::new(), dir.path()).await;
        assert_eq!(
            models.iter().map(|model| &model.id).collect::<Vec<_>>(),
            vec!["remote:work/llama-3.1-8b", "remote:work/qwen3-8b"]
        );
        assert!(models.iter().all(|model| model.engine == ENGINE));
        assert_eq!(seen.lock().unwrap().as_deref(), Some("Bearer sk-test"));
    }

    #[tokio::test]
    async fn remote_listings_overlap_and_keep_stable_order() {
        // Neither listing can complete before both requests have arrived.
        let gate = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move || {
                let gate = gate.clone();
                async move {
                    gate.wait().await;
                    axum::Json(serde_json::json!({"data":[{"id":"demo"}]}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let connections = ["second", "first"].map(|id| StoredConnection {
            id: id.into(),
            label: id.into(),
            base_url: format!("http://{address}"),
            api_key: None,
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        });
        save(dir.path(), &connections).await.unwrap();
        let models = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            list_models(&reqwest::Client::new(), dir.path()),
        )
        .await
        .unwrap();
        server.abort();
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["remote:first/demo", "remote:second/demo"]
        );
    }

    /// A machine that is asleep is a normal state for a remote. It must cost the
    /// model list nothing but its own entries.
    #[tokio::test]
    async fn a_server_that_refuses_does_not_empty_the_list() {
        let (base_url, _) =
            stub_server(r#"{"error":"nope"}"#, axum::http::StatusCode::FORBIDDEN).await;
        let dir = tempfile::tempdir().unwrap();
        upsert(
            dir.path(),
            StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url: base_url.clone(),
                api_key: None,
                enabled: true,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        assert!(
            list_models(&reqwest::Client::new(), dir.path())
                .await
                .is_empty()
        );

        let connection = find(dir.path(), "work").unwrap();
        let error = fetch_model_names(&reqwest::Client::new(), &connection)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("403"), "{error}");
    }

    #[tokio::test]
    async fn a_connection_switched_off_is_not_contacted() {
        let (base_url, seen) =
            stub_server(r#"{"data":[{"id":"a"}]}"#, axum::http::StatusCode::OK).await;
        let dir = tempfile::tempdir().unwrap();
        upsert(
            dir.path(),
            StoredConnection {
                id: "work".into(),
                label: "Workstation".into(),
                base_url,
                api_key: None,
                enabled: false,
                llama_cpp_compatible: false,
                certificate_sha256: None,
            },
        )
        .await
        .unwrap();
        assert!(
            list_models(&reqwest::Client::new(), dir.path())
                .await
                .is_empty()
        );
        assert!(seen.lock().unwrap().is_none(), "it must not be contacted");
    }
}
