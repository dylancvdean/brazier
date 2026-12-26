//! Remote MCP servers over Streamable HTTP, with an access token or OAuth.
//!
//! Credentials live apart from the server list, which clients can read, and
//! belong to one server address: changing the address drops them.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::StreamExt as _;
use reqwest::{Client, Response, StatusCode, Url, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const PROTOCOL_VERSION: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Credential {
    url: String,
    #[serde(flatten)]
    kind: CredentialKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum CredentialKind {
    Token { token: String },
    OAuth(OAuth),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct OAuth {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    /// Seconds since the epoch.
    #[serde(default)]
    expires_at: Option<u64>,
    client: OAuthClient,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct OAuthClient {
    token_endpoint: String,
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    /// Whether the secret goes in an `Authorization` header.
    #[serde(default)]
    basic: bool,
    resource: String,
}

type Credentials = BTreeMap<String, Credential>;

/// Holds access tokens, so agents must never read it.
pub use brazier_protocol::desktop::MCP_CREDENTIALS_FILE as CREDENTIALS_FILE;

fn credentials_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CREDENTIALS_FILE)
}

fn credentials_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(Default::default)
}

fn load(data_dir: &Path) -> Credentials {
    std::fs::read(credentials_path(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn credential(data_dir: &Path, id: &str, url: &str) -> Option<CredentialKind> {
    load(data_dir)
        .remove(id)
        .filter(|credential| credential.url == url)
        .map(|credential| credential.kind)
}

async fn store(data_dir: &Path, id: &str, credential: Option<Credential>) -> anyhow::Result<()> {
    let _guard = credentials_lock().lock().await;
    let mut all = load(data_dir);
    let changed = match credential {
        Some(credential) => all.insert(id.to_owned(), credential.clone()) != Some(credential),
        None => all.remove(id).is_some(),
    };
    if changed {
        crate::persistence::write_json(&credentials_path(data_dir), &all, "MCP credentials")
            .await?;
    }
    Ok(())
}

/// What the server list may say about a server's credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    None,
    Token,
    SignedIn,
}

pub fn access(data_dir: &Path, id: &str, url: &str) -> Access {
    match credential(data_dir, id, url) {
        None => Access::None,
        Some(CredentialKind::Token { .. }) => Access::Token,
        Some(CredentialKind::OAuth(_)) => Access::SignedIn,
    }
}

/// Safe non-secret digest of an OAuth session so clients can detect when
/// "Sign In Again" completes even though `signed_in` remained `true`.
pub fn signed_in_revision(data_dir: &Path, id: &str, url: &str) -> Option<String> {
    match credential(data_dir, id, url) {
        Some(CredentialKind::OAuth(oauth)) => {
            let mut hasher = Sha256::new();
            hasher.update(oauth.access_token.as_bytes());
            if let Some(expires_at) = oauth.expires_at {
                hasher.update(expires_at.to_le_bytes());
            }
            if let Some(refresh) = &oauth.refresh_token {
                hasher.update(refresh.as_bytes());
            }
            let digest = hasher.finalize();
            Some(hex::encode(&digest[..8]))
        }
        _ => None,
    }
}

/// Saves an access token for a server, or forgets every credential it has.
pub async fn set_token(
    data_dir: &Path,
    id: &str,
    url: &str,
    token: Option<&str>,
) -> anyhow::Result<()> {
    let credential = token.map(|token| Credential {
        url: url.to_owned(),
        kind: CredentialKind::Token {
            token: token.to_owned(),
        },
    });
    store(data_dir, id, credential).await
}

/// A server address: HTTPS, or plain HTTP to a name the user chose.
pub fn parse_url(url: &str) -> anyhow::Result<Url> {
    let url = Url::parse(url.trim()).context("Enter the server's full address.")?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "The server address must start with https:// or http://."
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Put the access token in its own field, not in the address."
    );
    Ok(url)
}

fn is_loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Sign-in endpoints carry secrets, so they need HTTPS unless they are local.
fn secure(url: &str) -> anyhow::Result<Url> {
    let url = Url::parse(url).with_context(|| format!("invalid sign-in address `{url}`"))?;
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)),
        "the sign-in address {url} does not use HTTPS"
    );
    Ok(url)
}

fn http() -> anyhow::Result<Client> {
    Ok(Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("Brazier/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

async fn read_body(response: Response, limit: usize) -> anyhow::Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk?);
        ensure!(body.len() <= limit, "the server sent too much data");
    }
    Ok(body)
}

pub(crate) struct RemoteClient {
    http: Client,
    data_dir: PathBuf,
    id: String,
    name: String,
    url: String,
    session: Option<String>,
    version: Option<String>,
    next_id: u64,
}

impl RemoteClient {
    pub(crate) async fn connect(
        data_dir: &Path,
        id: &str,
        name: &str,
        url: &str,
    ) -> anyhow::Result<Self> {
        parse_url(url)?;
        let mut client = Self {
            http: http()?,
            data_dir: data_dir.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            url: url.to_owned(),
            session: None,
            version: None,
            next_id: 1,
        };
        let result = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "brazier", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        client.version = Some(
            result["protocolVersion"]
                .as_str()
                .unwrap_or(PROTOCOL_VERSION)
                .to_owned(),
        );
        client
            .send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        Ok(client)
    }

    async fn bearer(&self) -> anyhow::Result<Option<String>> {
        Ok(match credential(&self.data_dir, &self.id, &self.url) {
            None => None,
            Some(CredentialKind::Token { token }) => Some(token),
            Some(CredentialKind::OAuth(oauth)) => {
                if oauth.expires_at.is_some_and(|at| at <= now() + 30) {
                    self.refresh(&oauth.access_token).await?
                } else {
                    Some(oauth.access_token)
                }
            }
        })
    }

    /// A new access token in place of `stale`, or `None` when the user has to
    /// sign in again.
    async fn refresh(&self, stale: &str) -> anyhow::Result<Option<String>> {
        // One at a time: servers may accept a refresh token only once.
        let _guard = credentials_lock().lock().await;
        let mut all = load(&self.data_dir);
        let Some(Credential {
            url,
            kind: CredentialKind::OAuth(oauth),
        }) = all.get_mut(&self.id)
        else {
            return Ok(None);
        };
        if *url != self.url {
            return Ok(None);
        }
        if oauth.access_token != stale {
            return Ok(Some(oauth.access_token.clone()));
        }
        let Some(refresh) = oauth.refresh_token.clone() else {
            return Ok(None);
        };
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
        ];
        let Ok(tokens) = request_tokens(&self.http, &oauth.client, &form).await else {
            return Ok(None);
        };
        *oauth = OAuth {
            refresh_token: tokens.refresh_token.or(Some(refresh)),
            access_token: tokens.access_token,
            expires_at: tokens.expires_in.map(|seconds| now() + seconds),
            client: oauth.client.clone(),
        };
        let token = oauth.access_token.clone();
        crate::persistence::write_json(&credentials_path(&self.data_dir), &all, "MCP credentials")
            .await?;
        Ok(Some(token))
    }

    async fn post(&self, message: &Value, token: Option<&str>) -> anyhow::Result<Response> {
        let mut request = self
            .http
            .post(&self.url)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .json(message);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        if let Some(version) = &self.version {
            request = request.header("MCP-Protocol-Version", version);
        }
        request.send().await.map_err(|error| {
            anyhow::anyhow!("cannot reach `{}`: {}", self.name, root_cause(&error))
        })
    }

    async fn send(&mut self, message: &Value) -> anyhow::Result<Response> {
        let token = self.bearer().await?;
        let mut response = self.post(message, token.as_deref()).await?;
        if response.status() == StatusCode::UNAUTHORIZED
            && let Some(stale) = &token
            && let Some(fresh) = self.refresh(stale).await?
            && fresh != *stale
        {
            response = self.post(message, Some(&fresh)).await?;
        }
        let status = response.status();
        if let Some(session) = response.headers().get("mcp-session-id") {
            self.session = Some(
                session
                    .to_str()
                    .context("invalid MCP session ID")?
                    .to_owned(),
            );
        }
        if status.is_success() {
            return Ok(response);
        }
        if status == StatusCode::UNAUTHORIZED {
            bail!(
                "`{}` needs {}. Open Manage → MCP Servers on this host.",
                self.name,
                match access(&self.data_dir, &self.id, &self.url) {
                    Access::None => "you to sign in, or an access token",
                    Access::Token => "a different access token",
                    Access::SignedIn => "you to sign in again",
                }
            );
        }
        let body = read_body(response, MAX_METADATA_BYTES)
            .await
            .unwrap_or_default();
        let detail: String = String::from_utf8_lossy(&body)
            .trim()
            .chars()
            .take(300)
            .collect();
        bail!("`{}` returned HTTP {status}. {detail}", self.name)
    }

    pub(crate) async fn request(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let timeout = if method == "initialize" {
            INITIALIZE_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        tokio::time::timeout(timeout, self.exchange(method, params))
            .await
            .map_err(|_| anyhow::anyhow!("MCP `{method}` timed out after {}s", timeout.as_secs()))?
    }

    async fn exchange(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let response = self
            .send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        let streams = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        if !streams {
            let body = read_body(response, MAX_RESPONSE_BYTES).await?;
            let message = serde_json::from_slice(&body)
                .context("the server's reply is not MCP. Check the address.")?;
            return take_result(message, id)?.context("the server did not answer the request");
        }
        let mut stream = response.bytes_stream();
        let mut events = SseDecoder::default();
        let mut received = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            received += chunk.len();
            ensure!(
                received <= MAX_RESPONSE_BYTES,
                "the server sent too much data"
            );
            for data in events.push(&chunk) {
                let Ok(message) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                if message["method"].is_string() {
                    // An unanswered request would stall the server. Brazier
                    // implements none of them.
                    if !message["id"].is_null() {
                        self.send(&json!({
                            "jsonrpc": "2.0",
                            "id": message["id"],
                            "error": {"code": -32601, "message": "Method not found"}
                        }))
                        .await?;
                    }
                } else if let Some(result) = take_result(message, id)? {
                    return Ok(result);
                }
            }
        }
        bail!("`{}` closed the connection before it answered", self.name)
    }

    /// Tells the server its session is over. Servers may ignore it.
    pub(crate) async fn close(self) {
        let Some(session) = &self.session else { return };
        let mut request = self
            .http
            .delete(&self.url)
            .timeout(Duration::from_secs(5))
            .header("Mcp-Session-Id", session);
        if let Some(version) = &self.version {
            request = request.header("MCP-Protocol-Version", version);
        }
        if let Ok(Some(token)) = self.bearer().await {
            request = request.bearer_auth(token);
        }
        let _ = request.send().await;
    }
}

fn root_cause(error: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

fn take_result(mut message: Value, id: u64) -> anyhow::Result<Option<Value>> {
    if message["id"] != json!(id) {
        return Ok(None);
    }
    if let Some(error) = message.get("error") {
        bail!("MCP error: {error}");
    }
    Ok(Some(message["result"].take()))
}

/// Joins the `data` lines of server-sent events, which chunks may split.
#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    data: String,
}

impl SseDecoder {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut events = Vec::new();
        for &byte in chunk {
            if byte != b'\n' {
                self.line.push(byte);
                continue;
            }
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned();
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
            }
        }
        events
    }
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

async fn request_tokens(
    http: &Client,
    client: &OAuthClient,
    form: &[(&str, &str)],
) -> anyhow::Result<Tokens> {
    let mut form = form.to_vec();
    form.push(("resource", &client.resource));
    form.push(("client_id", &client.client_id));
    let mut request = http
        .post(secure(&client.token_endpoint)?)
        .timeout(INITIALIZE_TIMEOUT)
        .header(header::ACCEPT, "application/json");
    match &client.client_secret {
        Some(secret) if client.basic => {
            request = request.basic_auth(&client.client_id, Some(secret));
        }
        Some(secret) => form.push(("client_secret", secret)),
        None => {}
    }
    let response = request.form(&form).send().await?;
    let status = response.status();
    let body = read_body(response, MAX_METADATA_BYTES).await?;
    if !status.is_success() {
        let error: Value = serde_json::from_slice(&body).unwrap_or_default();
        let reason = error["error_description"]
            .as_str()
            .or(error["error"].as_str());
        bail!("sign-in failed: {}", reason.unwrap_or(status.as_str()));
    }
    serde_json::from_slice(&body).context("the sign-in server sent no access token")
}

async fn metadata(http: &Client, url: &Url) -> Option<Value> {
    let response = http
        .get(secure(url.as_str()).ok()?)
        .timeout(CONNECT_TIMEOUT)
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = read_body(response, MAX_METADATA_BYTES).await.ok()?;
    serde_json::from_slice::<Value>(&body)
        .ok()
        .filter(Value::is_object)
}

/// `/.well-known/{name}` addresses for `url`: with its path, then without.
fn well_known(url: &Url, name: &str) -> Vec<Url> {
    let path = url.path().trim_end_matches('/');
    let mut paths = vec![format!("/.well-known/{name}{path}")];
    if !path.is_empty() {
        paths.push(format!("/.well-known/{name}"));
    }
    paths
        .into_iter()
        .map(|path| {
            let mut url = url.clone();
            url.set_path(&path);
            url.set_query(None);
            url.set_fragment(None);
            url
        })
        .collect()
}

/// A quoted or bare parameter of a `WWW-Authenticate` header.
fn challenge_parameter(challenge: &str, name: &str) -> Option<String> {
    let at = challenge.match_indices(name).find_map(|(at, _)| {
        let before = challenge[..at].chars().next_back();
        let after = &challenge[at + name.len()..];
        (before.is_none_or(|c| c == ' ' || c == ',') && after.starts_with('=')).then_some(after)
    })?;
    let value = &at[1..];
    Some(match value.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?.to_owned(),
        None => value.split([',', ' ']).next()?.to_owned(),
    })
}

struct Discovery {
    authorize: Url,
    token_endpoint: String,
    registration: String,
    resource: String,
    scope: Option<String>,
}

async fn discover(http: &Client, server: &Url) -> anyhow::Result<Discovery> {
    let probe = http
        .post(server.clone())
        .timeout(INITIALIZE_TIMEOUT)
        .header(header::ACCEPT, "application/json, text/event-stream")
        .json(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": PROTOCOL_VERSION, "capabilities": {},
                "clientInfo": {"name": "brazier", "version": env!("CARGO_PKG_VERSION")}
            }}),
        )
        .send()
        .await
        .map_err(|error| anyhow::anyhow!("cannot reach the server: {}", root_cause(&error)))?;
    ensure!(
        !probe.status().is_success(),
        "This server does not ask for a sign-in. Refresh its tools instead."
    );
    let challenge = probe
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let mut candidates = well_known(server, "oauth-protected-resource");
    if let Some(url) = challenge_parameter(&challenge, "resource_metadata")
        .and_then(|url| Url::parse(&url).ok())
        .filter(|url| url.origin() == server.origin())
    {
        candidates.insert(0, url);
    }
    let mut resource = Value::Null;
    for url in &candidates {
        if let Some(found) = metadata(http, url).await {
            resource = found;
            break;
        }
    }
    // Servers from before protected resource metadata sign in at their own origin.
    let mut origin = server.clone();
    origin.set_path("/");
    origin.set_query(None);
    let issuer = match resource["authorization_servers"][0].as_str() {
        Some(issuer) => secure(issuer)?,
        None => origin,
    };
    let mut found = None;
    for name in ["oauth-authorization-server", "openid-configuration"] {
        for url in well_known(&issuer, name) {
            if let Some(data) = metadata(http, &url).await {
                found = Some(data);
                break;
            }
        }
        if found.is_some() {
            break;
        }
    }
    let found = found.context(
        "This server does not describe how to sign in. If it uses access tokens, enter one instead.",
    )?;
    let endpoint = |key: &str| found[key].as_str().map(str::to_owned);
    ensure!(
        found["code_challenge_methods_supported"]
            .as_array()
            .is_none_or(|methods| methods.iter().any(|method| method == "S256")),
        "This server's sign-in does not support PKCE, which Brazier requires."
    );
    Ok(Discovery {
        authorize: secure(
            &endpoint("authorization_endpoint").context("the sign-in page address is missing")?,
        )?,
        token_endpoint: endpoint("token_endpoint").context("the token address is missing")?,
        registration: endpoint("registration_endpoint").context(
            "This server does not let apps register themselves. Create an access token with the provider and enter it instead.",
        )?,
        resource: resource["resource"]
            .as_str()
            .map_or_else(|| server.to_string(), str::to_owned),
        scope: challenge_parameter(&challenge, "scope").or_else(|| {
            let scopes = resource["scopes_supported"].as_array()?;
            Some(scopes.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        }),
    })
}

/// Starts a sign-in and returns the page to open in a browser on this host.
/// `signed_in` runs once the credentials are saved.
pub async fn sign_in<F>(
    data_dir: &Path,
    id: &str,
    url: &str,
    signed_in: impl FnOnce() -> F + Send + 'static,
) -> anyhow::Result<String>
where
    F: Future<Output = ()> + Send + 'static,
{
    let http = http()?;
    let found = discover(&http, &parse_url(url)?).await?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let registered = http
        .post(secure(&found.registration)?)
        .timeout(INITIALIZE_TIMEOUT)
        .json(&json!({
            "client_name": "Brazier",
            "redirect_uris": [redirect],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }))
        .send()
        .await?;
    ensure!(
        registered.status().is_success(),
        "The server refused to register Brazier (HTTP {}). Enter an access token instead.",
        registered.status()
    );
    let registered: Value =
        serde_json::from_slice(&read_body(registered, MAX_METADATA_BYTES).await?)?;
    let client = OAuthClient {
        token_endpoint: found.token_endpoint,
        client_id: registered["client_id"]
            .as_str()
            .context("the server registered no client ID")?
            .to_owned(),
        client_secret: registered["client_secret"].as_str().map(str::to_owned),
        basic: registered["token_endpoint_auth_method"] == "client_secret_basic",
        resource: found.resource,
    };
    let secret = || {
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        format!("{}{}", a.simple(), b.simple())
    };
    let (state, verifier) = (secret(), secret());
    let mut page = found.authorize;
    page.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .append_pair("resource", &client.resource)
        .append_pair("code_challenge_method", "S256")
        .append_pair(
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        );
    if let Some(scope) = found.scope.filter(|scope| !scope.is_empty()) {
        page.query_pairs_mut().append_pair("scope", &scope);
    }

    let (data_dir, id, url) = (data_dir.to_owned(), id.to_owned(), url.to_owned());
    tokio::spawn(async move {
        let work = async {
            let (code, mut browser) = wait_for_code(&listener, &state).await?;
            let form = [
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("code_verifier", verifier.as_str()),
            ];
            let result = match request_tokens(&http, &client, &form).await {
                Ok(tokens) => {
                    let kind = CredentialKind::OAuth(OAuth {
                        access_token: tokens.access_token,
                        refresh_token: tokens.refresh_token,
                        expires_at: tokens.expires_in.map(|seconds| now() + seconds),
                        client,
                    });
                    store(&data_dir, &id, Some(Credential { url, kind })).await
                }
                Err(error) => Err(error),
            };
            let message = match &result {
                Ok(()) => "You are signed in. You can close this page and return to Brazier.",
                Err(_) => "Brazier could not finish signing in. Close this page and try again.",
            };
            reply(&mut browser, "200 OK", message).await;
            result
        };
        match tokio::time::timeout(SIGN_IN_TIMEOUT, work).await {
            Ok(Ok(())) => signed_in().await,
            Ok(Err(error)) => tracing::warn!(error = %format!("{error:#}"), "MCP sign-in failed"),
            Err(_) => {}
        }
    });
    Ok(page.into())
}

async fn reply(browser: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Brazier</title><p style=\"font:16px system-ui;margin:3em\">{message}</p>"
    );
    let _ = browser
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
    let _ = browser.shutdown().await;
}

/// Waits for the browser to come back with this sign-in's code. Other local
/// programs can reach the port, so anything without the right state is refused.
async fn wait_for_code(listener: &TcpListener, state: &str) -> anyhow::Result<(String, TcpStream)> {
    loop {
        let (mut browser, _) = listener.accept().await?;
        let mut head = Vec::new();
        let read = async {
            let mut chunk = [0; 2048];
            while !head.windows(2).any(|end| end == b"\r\n") && head.len() < 16 * 1024 {
                match browser.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => head.extend_from_slice(&chunk[..count]),
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .is_err()
        {
            continue;
        }
        let head = String::from_utf8_lossy(&head);
        let target = head
            .strip_prefix("GET ")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|path| Url::parse(&format!("http://127.0.0.1{path}")).ok())
            .filter(|url| url.path() == "/callback");
        let parameter = |name: &str| {
            let url = target.as_ref()?;
            let found = url.query_pairs().find(|(key, _)| key == name)?;
            Some(found.1.into_owned())
        };
        if parameter("state").as_deref() != Some(state) {
            reply(&mut browser, "404 Not Found", "Nothing here.").await;
            continue;
        }
        if let Some(code) = parameter("code") {
            return Ok((code, browser));
        }
        let reason = parameter("error_description").or_else(|| parameter("error"));
        reply(
            &mut browser,
            "200 OK",
            "The sign-in was cancelled. You can close this page.",
        )
        .await;
        bail!(
            "sign-in refused: {}",
            reason.as_deref().unwrap_or("no reason given")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Form, Json, Router,
        extract::State,
        http::HeaderMap,
        response::IntoResponse,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;

    #[test]
    fn events_survive_any_chunking() {
        let text = "event: message\r\ndata: {\"a\":\r\ndata: 1}\r\n\r\n: ping\n\ndata:x\n\n";
        for size in [1, 3, 7, text.len()] {
            let mut decoder = SseDecoder::default();
            let events: Vec<_> = text
                .as_bytes()
                .chunks(size)
                .flat_map(|chunk| decoder.push(chunk))
                .collect();
            assert_eq!(events, ["{\"a\":\n1}", "x"]);
        }
    }

    #[test]
    fn sign_in_addresses_are_found_and_must_be_secure() {
        let url = Url::parse("https://a.test/v1/mcp?x=1").unwrap();
        let urls: Vec<_> = well_known(&url, "n").iter().map(Url::to_string).collect();
        assert_eq!(
            urls,
            [
                "https://a.test/.well-known/n/v1/mcp",
                "https://a.test/.well-known/n"
            ]
        );
        let challenge = "Bearer error=\"x\", resource_metadata=\"https://a.test/m\", scope=read";
        let parameter = |name| challenge_parameter(challenge, name);
        assert_eq!(parameter("resource_metadata").unwrap(), "https://a.test/m");
        assert_eq!(parameter("scope").unwrap(), "read");
        assert_eq!(parameter("metadata"), None);
        assert!(secure("http://a.test/token").is_err());
        assert!(secure("http://127.0.0.1:1/token").is_ok());
        assert!(parse_url("https://user:pass@a.test").is_err() && parse_url("file:///x").is_err());
    }

    #[derive(Default)]
    struct Server {
        origin: String,
        /// The access token the server accepts now.
        token: String,
        grants: Vec<String>,
    }

    type Shared = Arc<Mutex<Server>>;

    async fn rpc(
        State(server): State<Shared>,
        headers: HeaderMap,
        Json(message): Json<Value>,
    ) -> axum::response::Response {
        let (origin, token) = {
            let server = server.lock().unwrap();
            (server.origin.clone(), server.token.clone())
        };
        let sent = headers.get("authorization").and_then(|v| v.to_str().ok());
        if sent != Some(&format!("Bearer {token}")) {
            let challenge = format!("Bearer resource_metadata=\"{origin}/meta\"");
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                [("www-authenticate", challenge)],
            )
                .into_response();
        }
        let id = &message["id"];
        match message["method"].as_str() {
            Some("initialize") => (
                [("mcp-session-id", "s1")],
                Json(json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-03-26"}})),
            )
                .into_response(),
            Some("tools/list") => {
                assert_eq!(headers["mcp-session-id"], "s1");
                assert_eq!(headers["mcp-protocol-version"], "2025-03-26");
                let result = json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}});
                let ask = json!({"jsonrpc":"2.0","id":"r","method":"roots/list"});
                (
                    [("content-type", "text/event-stream")],
                    format!("data: {ask}\n\ndata: {result}\n\n"),
                )
                    .into_response()
            }
            _ => axum::http::StatusCode::ACCEPTED.into_response(),
        }
    }

    async fn token(
        State(server): State<Shared>,
        Form(form): Form<BTreeMap<String, String>>,
    ) -> Json<Value> {
        let mut server = server.lock().unwrap();
        assert_eq!(form["client_id"], "c1");
        if form["grant_type"] == "authorization_code" {
            assert_eq!(form["code"], "the-code");
            assert_eq!(form["code_verifier"].len(), 64);
        } else {
            assert_eq!(form["refresh_token"], "r1");
        }
        server.grants.push(form["grant_type"].clone());
        server.token = format!("t{}", server.grants.len());
        Json(json!({"access_token":server.token,"refresh_token":"r1","expires_in":3600}))
    }

    #[tokio::test]
    async fn signs_in_lists_tools_and_refreshes_an_expired_token() {
        let dir = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let shared = Shared::default();
        *shared.lock().unwrap() = Server {
            origin: origin.clone(),
            token: "none".into(),
            grants: Vec::new(),
        };
        let (meta, auth) = (
            json!({"resource":format!("{origin}/mcp"),"authorization_servers":[origin]}),
            json!({"authorization_endpoint":format!("{origin}/authorize"),
                "token_endpoint":format!("{origin}/token"),
                "registration_endpoint":format!("{origin}/register")}),
        );
        let app = Router::new()
            .route("/mcp", post(rpc))
            .route("/meta", get(async || Json(meta)))
            .route(
                "/.well-known/oauth-authorization-server",
                get(async || Json(auth)),
            )
            .route("/register", post(async || Json(json!({"client_id":"c1"}))))
            .route("/token", post(token))
            .with_state(shared.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let url = format!("{origin}/mcp");
        let connect = || RemoteClient::connect(dir.path(), "demo", "Demo", &url);
        let error = connect().await.err().unwrap().to_string();
        assert!(error.contains("sign in"), "{error}");

        let (done, finished) = tokio::sync::oneshot::channel();
        let page = sign_in(dir.path(), "demo", &url, || async {
            done.send(()).unwrap()
        })
        .await
        .unwrap();
        let page = Url::parse(&page).unwrap();
        let query: BTreeMap<_, _> = page.query_pairs().into_owned().collect();
        assert_eq!(query["resource"], url);
        let callback = |state: &str| {
            let target = format!("{}?code=the-code&state={state}", query["redirect_uri"]);
            async move { reqwest::get(target).await.unwrap().status() }
        };
        assert_eq!(callback("forged").await, 404);
        assert_eq!(callback(&query["state"]).await, 200);
        finished.await.unwrap();
        assert_eq!(access(dir.path(), "demo", &url), Access::SignedIn);
        assert_eq!(
            access(dir.path(), "demo", "https://other.test"),
            Access::None
        );

        let mut client = connect().await.unwrap();
        let tools = client.request("tools/list", json!({})).await.unwrap();
        assert_eq!(tools, json!({"tools":[]}));
        client.close().await;

        // The server forgets the token before it was due to expire.
        shared.lock().unwrap().token = "revoked".into();
        connect().await.unwrap();
        assert_eq!(
            shared.lock().unwrap().grants,
            ["authorization_code", "refresh_token"]
        );

        set_token(dir.path(), "demo", &url, Some("wrong"))
            .await
            .unwrap();
        let error = connect().await.err().unwrap().to_string();
        assert!(error.contains("different access token"), "{error}");
        set_token(dir.path(), "demo", &url, None).await.unwrap();
        assert_eq!(access(dir.path(), "demo", &url), Access::None);
    }
}
