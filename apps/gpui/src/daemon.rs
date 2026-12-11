use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

pub struct Daemon {
    client: Client,
    origin: String,
    key: String,
    _owner: Option<Owner>,
}

struct Owner(Child);

impl Drop for Owner {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_some()) {
            return;
        }
        #[cfg(unix)]
        {
            // The child has not been reaped, so its PID cannot be reused.
            unsafe {
                libc::kill(self.0.id() as _, libc::SIGTERM);
            }
            for _ in 0..60 {
                if let Ok(Some(_)) = self.0.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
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

impl Daemon {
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
                    client,
                    origin: origin.to_owned(),
                    key,
                    _owner: owner,
                });
            }
            if !started {
                let child = Command::new(binary)
                    .arg("--desktop")
                    .arg("--data-dir")
                    .arg(dir)
                    .env_remove("BRAZIER_API_KEY")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .spawn()
                    .with_context(|| format!("Start {}", binary.display()))?;
                owner = Some(Owner(child));
                started = true;
            } else if let Some(child) = &mut owner
                && let Some(status) = child.0.try_wait()?
            {
                ensure!(status.code() == Some(73), "Daemon exited with {status}");
                owner = None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        bail!("No verified desktop daemon. Check the data directory and quit incompatible hosts.")
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.origin))
            .bearer_auth(&self.key)
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Value>> {
        let mut body = checked(
            self.request(Method::GET, path)
                .timeout(Duration::from_secs(30)),
        )
        .await?
        .json::<Value>()
        .await?;
        serde_json::from_value(body["data"].take()).context("Expected a list")
    }
}

pub async fn checked(request: RequestBuilder) -> Result<Response> {
    let response = request.send().await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.json::<Value>().await.unwrap_or_default();
        bail!(
            "{status} · {}",
            body["error"]["message"]
                .as_str()
                .unwrap_or("Request failed")
        )
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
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
