//! GitHub publishes both legacy and native installers. Only consider releases
//! with the GPUI marker, a matching architecture and a complete checksum set.
use super::{Desktop, control};
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, channel::mpsc};
use gpui_kit::{Context as ViewContext, Div, Stateful, prelude::*};
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{path::PathBuf, time::Duration};
use tokio::io::AsyncWriteExt;

enum State {
    Idle,
    Checking,
    Current,
    Available(Version),
    Downloading(u64, Option<u64>),
    Verified(PathBuf),
    Failed(String),
}

/// Installer requests have their own lifetime. Changing host or starting a chat
/// must neither cancel a download nor route its result to the active workspace.
pub struct Updater {
    runtime: tokio::runtime::Handle,
    sender: mpsc::UnboundedSender<State>,
    state: State,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Updater {
    pub fn new(runtime: tokio::runtime::Handle, cx: &mut ViewContext<Desktop>) -> Self {
        let (sender, mut events) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            while let Some(state) = events.next().await {
                if this
                    .update(cx, |v, cx| {
                        if !matches!(state, State::Downloading(..)) {
                            v.updater.cancel = None;
                        }
                        v.updater.state = state;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            runtime,
            sender,
            state: State::Idle,
            cancel: None,
        }
    }

    pub fn check_if_idle(&mut self) {
        if matches!(self.state, State::Idle) {
            self.check();
        }
    }

    pub fn check(&mut self) {
        if matches!(self.state, State::Checking | State::Downloading(..)) {
            return;
        }
        self.state = State::Checking;
        let sender = self.sender.clone();
        self.runtime.spawn(async move {
            let state = match check().await {
                Ok(Some(version)) => State::Available(version),
                Ok(None) => State::Current,
                Err(e) => State::Failed(format!("{e:#}")),
            };
            let _ = sender.unbounded_send(state);
        });
    }

    fn download(&mut self) {
        let State::Available(version) = &self.state else {
            return;
        };
        let version = version.clone();
        let sender = self.sender.clone();
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        self.cancel = Some(cancel);
        self.state = State::Downloading(0, None);
        self.runtime.spawn(async move {
            let state = tokio::select! {
                result = download(&version, &sender) => match result {
                    Ok(path) => State::Verified(path),
                    Err(e) => State::Failed(format!("{e:#}")),
                },
                _ = cancelled => State::Available(version),
            };
            let _ = sender.unbounded_send(state);
        });
    }

    pub fn panel(&self, mut body: Stateful<Div>, cx: &ViewContext<Desktop>) -> Stateful<Div> {
        match &self.state {
            State::Idle => {}
            State::Checking => return body.child("Checking for updates…"),
            State::Current => body = body.child("No newer compatible release found."),
            State::Failed(error) => body = body.child(error.clone()),
            State::Available(version) => {
                body = body
                    .child(format!("Brazier {version} is available."))
                    .child(
                        control("download-update", "Download and verify installer", true, cx)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.updater.download();
                                cx.notify();
                            })),
                    );
            }
            State::Downloading(bytes, size) => {
                let progress = match size {
                    Some(total) => format!("{} of {} MB", bytes / 1_000_000, total / 1_000_000),
                    None => format!("{} MB", bytes / 1_000_000),
                };
                return body.child(format!("Downloading · {progress}")).child(
                    control("cancel-update", "Cancel download", false, cx).on_click(cx.listener(
                        |v, _, _, _| {
                            if let Some(cancel) = v.updater.cancel.take() {
                                let _ = cancel.send(());
                            }
                        },
                    )),
                );
            }
            State::Verified(path) => {
                let path = path.clone();
                body = body
                    .child("SHA-512 checksum verified. Quit Brazier before installing.")
                    .child(
                        control("reveal", "Show installer", true, cx)
                            .on_click(move |_, _, cx| cx.reveal_path(&path)),
                    );
            }
        }
        body.child(
            control("check-updates", "Check for Updates…", true, cx).on_click(cx.listener(
                |v, _, _, cx| {
                    v.updater.check();
                    cx.notify();
                },
            )),
        )
    }
}

const REPO: &str = "dylancvdean/brazier";
fn asset() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("Brazier.dmg"),
        ("windows", "x86_64") => Ok("Brazier-Setup.exe"),
        ("linux", "x86_64") if std::env::var_os("BRAZIER_INSTALLED").is_none() => {
            Ok("Brazier.AppImage")
        }
        _ => bail!("Use your system package manager or build this version from source"),
    }
}
fn select(releases: &Value, installed: &Version, file: &str) -> Option<Version> {
    releases
        .as_array()?
        .iter()
        .filter_map(|r| {
            if r["draft"] != false {
                return None;
            }
            let version = Version::parse(r["tag_name"].as_str()?.strip_prefix('v')?).ok()?;
            if version.cmp_precedence(installed).is_le()
                || (installed.pre.is_empty()
                    && (!version.pre.is_empty() || r["prerelease"] == true))
            {
                return None;
            }
            let files = r["assets"].as_array()?;
            let complete = [file, "SHA512SUMS", "gpui.json"]
                .iter()
                .all(|name| files.iter().any(|asset| asset["name"] == *name));
            complete.then_some(version)
        })
        .max()
}
fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("Brazier/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .build()?)
}
async fn check() -> Result<Option<Version>> {
    let file = asset()?;
    let releases = client()?
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases?per_page=30"
        ))
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    Ok(select(
        &releases,
        &Version::parse(env!("CARGO_PKG_VERSION"))?,
        file,
    ))
}
fn digest(sums: &str, file: &str) -> Result<Vec<u8>> {
    let hash = sums
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(_, name)| *name == file)
        .context("Missing installer checksum")?
        .0;
    ensure!(hash.len() == 128, "Invalid SHA-512 digest");
    Ok(hex::decode(hash)?)
}
async fn download(version: &Version, sender: &mpsc::UnboundedSender<State>) -> Result<PathBuf> {
    ensure!(
        version
            .cmp_precedence(&Version::parse(env!("CARGO_PKG_VERSION"))?)
            .is_gt(),
        "Already up to date"
    );
    let file = asset()?;
    let base = format!("https://github.com/{REPO}/releases/download/v{version}");
    let client = client()?;
    let manifest = client
        .get(format!("{base}/gpui.json"))
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(
        manifest["version"] == version.to_string() && manifest["frontend"] == "gpui",
        "Wrong update package"
    );
    ensure!(
        !cfg!(windows) || manifest["windows_signed"] == true,
        "Unsigned Windows builds require manual installation"
    );
    let sums = client
        .get(format!("{base}/SHA512SUMS"))
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let expected = digest(&sums, file)?;
    let mut source = client
        .get(format!("{base}/{file}"))
        .timeout(Duration::from_secs(600))
        .send()
        .await?
        .error_for_status()?;
    let dir = std::env::home_dir()
        .context("Missing home directory")?
        .join("Downloads");
    tokio::fs::create_dir_all(&dir).await?;
    let suffix = file
        .strip_prefix("Brazier")
        .context("Unexpected installer name")?;
    let dest = dir.join(format!("Brazier-{version}{suffix}"));
    let temp = tempfile::NamedTempFile::new_in(&dir)?;
    let mut writer = tokio::fs::File::from_std(temp.reopen()?);
    let mut hash = Sha512::new();
    let mut total = 0u64;
    let size = source.content_length();
    let mut mark = 0;
    while let Some(bytes) = source.chunk().await? {
        total += bytes.len() as u64;
        ensure!(total < 1024 * 1024 * 1024, "Installer too large");
        hash.update(&bytes);
        writer.write_all(&bytes).await?;
        if total >= mark {
            let _ = sender.unbounded_send(State::Downloading(total, size));
            mark = total + 1_000_000;
        }
    }
    writer.flush().await?;
    drop(writer);
    ensure!(
        hash.finalize().as_slice() == expected,
        "Installer checksum mismatch"
    );
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    temp.persist_noclobber(&dest)
        .context("Cannot save installer. Check Downloads for an existing copy")?;
    Ok(dest)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn choose_native_only() {
        let mut release = json!({"tag_name":"v1.1.0-beta.3","draft":false,"prerelease":false,"assets":[{"name":"Brazier.dmg"},{"name":"SHA512SUMS"}]});
        let current = Version::parse("1.0.0-beta.1").unwrap();
        assert!(select(&json!([release]), &current, "Brazier.dmg").is_none());
        release["assets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"gpui.json"}));
        assert!(select(&json!([release]), &current, "Brazier.dmg").is_some());
        assert!(
            select(
                &json!([release]),
                &Version::parse("1.0.0").unwrap(),
                "Brazier.dmg"
            )
            .is_none()
        );
        assert!(select(&json!([release]), &current, "Brazier.AppImage").is_none());
        assert!(digest("bad  Brazier.dmg", "Brazier.dmg").is_err());
    }
}
