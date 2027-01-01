use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    path::Path,
    process::{Child, Stdio},
    sync::{Mutex, PoisonError},
    time::Duration,
};

/// Deserialize list responses once, skipping unused pagination and metadata.
#[derive(serde::Deserialize)]
pub(crate) struct ListResponse {
    pub data: Vec<Value>,
}

pub struct Daemon {
    pub(crate) generation: u64,
    client: Client,
    origin: String,
    key: String,
    is_local: bool,
    local_control: Option<String>,
    _owner: Option<Owner>,
}

struct Owner(Option<Child>);

/// How long a dropped daemon gets to finish its own shutdown (prompt cache
/// flush, agents, runtime) before it is killed.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(25);

/// Threads waiting for dropped daemons to exit.
static SHUTDOWNS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

impl Owner {
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match &mut self.0 {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            return;
        }
        // Closing stdin asks the daemon to shut down; it takes SIGTERM as the
        // same request.
        drop(child.stdin.take());
        #[cfg(unix)]
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: the child has not been reaped, so the pid is still ours.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        // Its shutdown can take SHUTDOWN_LIMIT, so it is waited for on a
        // thread of its own: a drop while the app runs (a lost connection)
        // must not stall the session worker. A restart and quitting wait for
        // these threads with wait_for_shutdowns. If the app exits before one
        // finishes, the daemon still shuts down on its own because its stdin
        // is closed; the kill is only a backstop for one that hangs.
        let waiter = std::thread::Builder::new()
            .name("brazierd-shutdown".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                while started.elapsed() < SHUTDOWN_LIMIT {
                    if !matches!(child.try_wait(), Ok(None)) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        if let Ok(waiter) = waiter {
            let mut waiters = SHUTDOWNS.lock().unwrap_or_else(PoisonError::into_inner);
            waiters.retain(|waiter| !waiter.is_finished());
            waiters.push(waiter);
        }
    }
}

/// Wait for dropped daemons to exit, each for at most SHUTDOWN_LIMIT.
pub fn wait_for_shutdowns() {
    let waiters = std::mem::take(&mut *SHUTDOWNS.lock().unwrap_or_else(PoisonError::into_inner));
    for waiter in waiters {
        let _ = waiter.join();
    }
}

fn descriptor(dir: &Path) -> Result<Value> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(dir.join("desktop-ready.json"))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 8192,
        "Invalid daemon descriptor"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() },
            "Unsafe daemon permissions"
        );
    }
    Ok(serde_json::from_reader(file)?)
}

fn local_origin(address: &str) -> bool {
    address
        .strip_prefix("http://")
        .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|a| a.port() != 0 && a.ip().is_loopback() && address == format!("http://{a}"))
}

pub(crate) fn remote_origin(input: &str) -> Result<String> {
    let url = reqwest::Url::parse(input)?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.port() != Some(0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter a trusted HTTPS origin without a path or credentials"
    );
    Ok(url.origin().ascii_serialization())
}

impl Daemon {
    pub(crate) async fn verified(
        client: Client,
        origin: String,
        key: String,
        expected: Option<&str>,
    ) -> Result<(Self, Value)> {
        let api = Self {
            generation: 0,
            local_control: None,
            client,
            origin,
            key,
            is_local: false,
            _owner: None,
        };
        let info = checked(
            api.request(Method::GET, "/api/v1/daemon/info")
                .timeout(Duration::from_secs(15)),
        )
        .await?
        .json::<Value>()
        .await?;
        ensure!(
            info["product"] == "brazier" && info["management_api"]["major"] == 1,
            "Unsupported Brazier host"
        );
        if let Some(instance) = expected {
            ensure!(
                info["daemon"]["instance_id"] == instance,
                "Unexpected host identity"
            );
        }
        Ok((api, info["daemon"].clone()))
    }
    /// Shared HTTP connection pool, without process ownership or desktop authority.
    pub fn background_client(&self) -> Self {
        Self {
            generation: self.generation,
            client: self.client.clone(),
            origin: self.origin.clone(),
            key: self.key.clone(),
            is_local: self.is_local,
            local_control: None,
            _owner: None,
        }
    }

    pub(crate) fn computer_client(&self) -> Self {
        Self {
            local_control: self.local_control.clone(),
            ..self.background_client()
        }
    }

    pub fn preference_scope(&self) -> String {
        if self.is_local() {
            return "local".into();
        }
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.origin.as_bytes());
        hash.update([0]);
        hash.update(self.key.as_bytes());
        hex::encode(hash.finalize())
    }
    pub fn owns_child(&self) -> bool {
        self._owner.is_some()
    }
    pub fn is_local(&self) -> bool {
        self.is_local
    }
    pub fn origin(&self) -> &str {
        &self.origin
    }
    pub async fn connect(dir: &Path, binary: &Path) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut owner: Option<Owner> = None;
        let mut started = false;
        for _ in 0..150 {
            if let Ok(info) = descriptor(dir)
                && info["product"] == "brazier"
                && let Some(origin) = info["address"].as_str().filter(|o| local_origin(o))
                && info["boot_id"]
                    .as_str()
                    .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
                && let Ok(response) = client
                    .get(format!("{origin}/health"))
                    .timeout(Duration::from_secs(1))
                    .send()
                    .await
                && response.status().is_success()
                && let Ok(health) = response.json::<Value>().await
                && health["status"] == "healthy"
                && health["boot_id"] == info["boot_id"]
            {
                ensure!(
                    info["management_api"]["major"] == 1,
                    "Incompatible Brazier daemon"
                );
                let key = info["api_key"]
                    .as_str()
                    .context("Missing desktop key")?
                    .to_owned();
                return Ok(Self {
                    generation: 0,
                    client,
                    origin: origin.to_owned(),
                    key,
                    is_local: true,
                    local_control: info["local_control_key"].as_str().map(str::to_owned),
                    _owner: owner,
                });
            }
            if !started {
                let child = brazier_protocol::desktop::background_command(binary)
                    .arg("--desktop")
                    .arg("--shutdown-on-stdin-close")
                    .arg("--data-dir")
                    .arg(dir)
                    .env_remove("BRAZIER_API_KEY")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .with_context(|| format!("Start {}", binary.display()))?;
                owner = Some(Owner(Some(child)));
                started = true;
            } else if let Some(child) = &mut owner
                && let Some(status) = child.try_wait()?
            {
                ensure!(status.code() == Some(73), "Daemon exited with {status}");
                owner = None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        bail!("No verified desktop daemon. Check the data directory and quit incompatible hosts.")
    }

    pub fn local_request(&self, path: &str) -> Result<RequestBuilder> {
        self.local_control_request(Method::POST, path)
    }
    pub fn has_local_control(&self) -> bool {
        self.local_control.is_some()
    }
    #[cfg(test)]
    pub fn test_daemon(proof: Option<&str>) -> Self {
        Self {
            generation: 0,
            client: Client::new(),
            origin: "http://127.0.0.1:1234".into(),
            key: "fixture".into(),
            is_local: true,
            local_control: proof.map(str::to_owned),
            _owner: None,
        }
    }
    #[cfg(test)]
    pub fn test_daemon_at(origin: String) -> Self {
        Self {
            origin,
            client: Client::builder().no_proxy().build().unwrap(),
            ..Self::test_daemon(None)
        }
    }
    pub fn local_control_request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let proof = self
            .local_control
            .as_ref()
            .context("Desktop control works only on this computer")?;
        Ok(self
            .request(method, path)
            .header("x-brazier-local-control", proof))
    }
    pub async fn access(&self, enabled: bool) -> Result<()> {
        self.set_network_port(enabled, 7614).await
    }
    pub async fn set_network_port(&self, enabled: bool, port: u16) -> Result<()> {
        let proof = self
            .local_control
            .as_ref()
            .context("Requires this computer")?;
        checked(
            self.request(Method::PUT, "/api/v1/daemon/remote-access")
                .header("x-brazier-local-control", proof)
                .json(&serde_json::json!({"enabled":enabled,"port":port})),
        )
        .await?;
        Ok(())
    }
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}{path}", self.origin));
        if self.key.is_empty() {
            request
        } else {
            request.bearer_auth(&self.key)
        }
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Value>> {
        let body = checked(
            self.request(Method::GET, path)
                .timeout(Duration::from_secs(30)),
        )
        .await?
        .json::<ListResponse>()
        .await
        .context("Expected a list")?;
        Ok(body.data)
    }
}

pub async fn checked(request: RequestBuilder) -> Result<Response> {
    let response = request.send().await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.json::<Value>().await.unwrap_or_default();
        let message = body["error"]["message"]
            .as_str()
            .unwrap_or("Request failed");
        return Err(host_error(format!("{status} · {message}"), &body));
    }
    Ok(response)
}

/// A model the host could not load, with the runtime forks its README links.
#[derive(Debug)]
pub struct NeedsFork {
    message: String,
    pub forks: Vec<Value>,
}

impl std::fmt::Display for NeedsFork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NeedsFork {}

/// The error a host reported in `body`, keeping any forks it suggested.
pub fn host_error(message: String, body: &Value) -> anyhow::Error {
    match body["brazier"]["fork_hints"].as_array() {
        Some(forks) if !forks.is_empty() => NeedsFork {
            // The same forks spelled out as text; the app has a button instead.
            message: message
                .split_once("\n\nThe model README links custom runtime forks:")
                .map_or(message.as_str(), |(cause, _)| cause)
                .to_owned(),
            forks: forks.clone(),
        }
        .into(),
        _ => anyhow::Error::msg(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn background_child_has_no_visible_console() {
        use windows_sys::Win32::{
            System::Console::GetConsoleWindow, UI::WindowsAndMessaging::IsWindowVisible,
        };
        const PROBE: &str = "BRAZIER_TEST_CONSOLE_CHILD";
        if std::env::var_os(PROBE).is_some() {
            // SAFETY: The handle belongs to this child's console, if any.
            let window = unsafe { GetConsoleWindow() };
            assert!(window.is_null() || unsafe { IsWindowVisible(window) } == 0);
            println!("console probe passed");
            return;
        }
        let output =
            brazier_protocol::desktop::background_command(std::env::current_exe().unwrap())
                .env(PROBE, "1")
                .args(["background_child_has_no_visible_console", "--nocapture"])
                .output()
                .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("console probe passed"));
    }

    // The daemon flushes its prompt cache and stops its agents when asked to
    // shut down, which can take longer than the old 3 s before it was killed.
    #[cfg(unix)]
    #[test]
    fn dropping_the_owner_lets_the_daemon_finish_shutting_down() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("finished");
        let ready = dir.path().join("ready");
        // Like the daemon, it shuts down when stdin closes and takes SIGTERM
        // as the same request rather than dying.
        let child = std::process::Command::new("sh")
            .args([
                "-c",
                "trap '' TERM; touch \"$2\"; cat >/dev/null; sleep 5; touch \"$1\"",
                "_",
            ])
            .arg(&marker)
            .arg(&ready)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        while !ready.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(Owner(Some(child)));
        let dropped = std::time::Instant::now();
        while !marker.exists() {
            assert!(
                dropped.elapsed() < Duration::from_secs(15),
                "the daemon was stopped before it finished shutting down"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn remote_must_be_https_origin() {
        assert_eq!(
            remote_origin("https://example.org:443/").unwrap(),
            "https://example.org"
        );
        for bad in [
            "http://example.org",
            "https://evil@example.org",
            "https://example.org/path",
            "https://example.org/?key=x",
        ] {
            assert!(remote_origin(bad).is_err())
        }
    }
    #[test]
    fn accepts_only_local_origins() {
        assert!(local_origin("http://127.0.0.1:3344"));
        assert!(local_origin("http://[::1]:4444"));
        for bad in [
            "http://localhost:2",
            "http://127.0.0.1:2@evil.net",
            "http://192.168.1.1:3",
            "http://127.0.0.1:0",
        ] {
            assert!(!local_origin(bad));
        }
    }
}
