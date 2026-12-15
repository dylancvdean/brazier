//! GitHub publishes both legacy and native installers. Only consider releases
//! with the GPUI marker, a matching architecture and a complete checksum set.
use super::{Desktop, control, row};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, channel::mpsc};
use gpui_kit::component::{ActiveTheme, Disableable};
use gpui_kit::{Context as ViewContext, Div, Stateful, div, prelude::*, px, relative};
use semver::Version;
use serde::{Deserialize, Serialize};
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
    Verified(Package),
    Failed(String),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct UpdatePreferences {
    check_on_startup: bool,
    auto_download: bool,
}

impl Default for UpdatePreferences {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            auto_download: false,
        }
    }
}

impl UpdatePreferences {
    fn load(path: &std::path::Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, path: &std::path::Path) -> Result<()> {
        let directory = path.parent().context("Missing update settings folder")?;
        std::fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.persist(path)?;
        Ok(())
    }
}

/// Installer requests have their own lifetime. Changing host or starting a chat
/// must neither cancel a download nor route its result to the active workspace.
pub struct Updater {
    runtime: tokio::runtime::Handle,
    sender: mpsc::UnboundedSender<State>,
    state: State,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    preferences: UpdatePreferences,
    path: PathBuf,
    preference_error: Option<String>,
}

impl Updater {
    pub fn new(runtime: tokio::runtime::Handle, cx: &mut ViewContext<Desktop>) -> Self {
        let (sender, mut events) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            while let Some(state) = events.next().await {
                if this
                    .update(cx, |v, cx| {
                        let auto_download = matches!(v.updater.state, State::Checking)
                            && matches!(state, State::Available(_))
                            && v.updater.preferences.auto_download;
                        if !matches!(state, State::Downloading(..)) {
                            v.updater.cancel = None;
                        }
                        v.updater.state = state;
                        if auto_download {
                            v.updater.download();
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let path = brazier_protocol::desktop::default_data_dir().join("gpui-update-settings.json");
        let (preferences, preference_error) = match UpdatePreferences::load(&path) {
            Ok(value) => (value, None),
            Err(_) => (
                UpdatePreferences {
                    check_on_startup: false,
                    auto_download: false,
                },
                Some("Could not read desktop update preferences.".into()),
            ),
        };
        let mut updater = Self {
            runtime,
            sender,
            state: State::Idle,
            cancel: None,
            preferences,
            path,
            preference_error,
        };
        if updater.preferences.check_on_startup && asset().is_ok() {
            updater.check();
        }
        updater
    }

    fn toggle_preference(&mut self, startup: bool) {
        let mut next = self.preferences.clone();
        if startup {
            next.check_on_startup = !next.check_on_startup;
            if !next.check_on_startup {
                next.auto_download = false;
            }
        } else {
            next.auto_download = !next.auto_download;
        }
        match next.save(&self.path) {
            Ok(()) => {
                self.preferences = next;
                self.preference_error = None;
            }
            Err(_) => {
                self.preference_error = Some("Could not save desktop update preferences.".into())
            }
        }
    }

    pub fn check(&mut self) {
        if matches!(
            self.state,
            State::Checking | State::Downloading(..) | State::Verified(_)
        ) {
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
        if let Err(error) = asset() {
            return body.child(crate::ember::notice_kind(
                error.to_string(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        let prefs = crate::ember::section_card(cx)
            .child(crate::heading("Update Preferences"))
            .child(crate::ember::caption(
                "Downloads are signature-checked. You choose when to install and restart.",
                cx,
            ))
            .child(
                crate::ember::toggle("update-check-on-startup")
                    .label("Check for updates on startup")
                    .checked(self.preferences.check_on_startup)
                    .disabled(matches!(
                        self.state,
                        State::Checking | State::Downloading(..)
                    ))
                    .on_change(cx.listener(|v, _, _, cx| {
                        v.updater.toggle_preference(true);
                        cx.notify();
                    })),
            )
            .child(
                crate::ember::toggle("update-auto-download")
                    .label("Download available updates automatically")
                    .checked(self.preferences.auto_download)
                    .disabled(
                        !self.preferences.check_on_startup
                            || matches!(self.state, State::Checking | State::Downloading(..)),
                    )
                    .on_change(cx.listener(|v, _, _, cx| {
                        v.updater.toggle_preference(false);
                        cx.notify();
                    })),
            )
            .when(!self.preferences.check_on_startup, |d| {
                d.child(crate::ember::caption(
                    "Turn on startup checks before enabling automatic downloads.",
                    cx,
                ))
            });
        body = body.child(prefs.when_some(self.preference_error.as_ref(), |d, error| {
            d.child(crate::ember::notice_kind(
                error.clone(),
                crate::ember::NoticeKind::Error,
                cx,
            ))
        }));
        let installed = format!("Installed version · v{}", env!("CARGO_PKG_VERSION"));
        let mut status = crate::ember::section_card(cx)
            .child(crate::heading("Desktop updates"))
            .child(crate::ember::caption(installed, cx));
        match &self.state {
            State::Idle => {
                status = status.child(crate::ember::caption("No update check has run yet.", cx));
            }
            State::Checking => {
                status = status.child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(crate::ember::spinner(cx))
                        .child("Checking for updates…"),
                );
            }
            State::Current => {
                status = status.child(crate::ember::notice_kind(
                    "Brazier Desktop is up to date.",
                    crate::ember::NoticeKind::Success,
                    cx,
                ));
            }
            State::Failed(error) => {
                status = status.child(crate::ember::notice_kind(
                    error.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ));
            }
            State::Available(version) => {
                status = status
                    .child(format!("Brazier {version} is available."))
                    .child(
                        control("download-update", "Download update", true, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.updater.download();
                                cx.notify();
                            }),
                        ),
                    );
            }
            State::Downloading(bytes, size) => {
                let progress = match size {
                    Some(total) => format!("{} of {} MB", bytes / 1_000_000, total / 1_000_000),
                    None => format!("{} MB", bytes / 1_000_000),
                };
                let frac = match size {
                    Some(total) if *total > 0 => {
                        Some((*bytes as f32 / *total as f32).clamp(0.0, 1.0))
                    }
                    _ => None,
                };
                status = status
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(crate::ember::spinner(cx))
                            .child(format!("Downloading · {progress}")),
                    )
                    .when_some(frac, |d, frac| {
                        d.child(
                            div()
                                .h(px(5.))
                                .w_full()
                                .rounded_full()
                                .bg(cx.theme().secondary)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(cx.theme().primary),
                                ),
                        )
                    })
                    .child(
                        control("cancel-update", "Cancel download", false, cx).on_click(
                            cx.listener(|v, _, _, _| {
                                if let Some(cancel) = v.updater.cancel.take() {
                                    let _ = cancel.send(());
                                }
                            }),
                        ),
                    );
            }
            State::Verified(_) => {
                status = status
                    .child(crate::ember::notice_kind(
                        "Update verified. Save your work before restarting.",
                        crate::ember::NoticeKind::Info,
                        cx,
                    ))
                    .child(
                        control("install-update", "Install and restart", true, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                if v.busy {
                                    v.status =
                                        "Wait for the current task to finish before restarting."
                                            .into();
                                } else if let State::Verified(package) =
                                    std::mem::replace(&mut v.updater.state, State::Idle)
                                {
                                    match package.install() {
                                        Ok(()) => cx.quit(),
                                        Err(error) => {
                                            v.updater.state = State::Failed(format!("{error:#}"));
                                        }
                                    }
                                }
                                cx.notify();
                            }),
                        ),
                    );
            }
        }
        let checking = matches!(self.state, State::Checking | State::Downloading(..));
        status = status.child(
            control(
                "check-updates",
                if checking {
                    "Checking…"
                } else {
                    "Check for Updates…"
                },
                true,
                cx,
            )
            .disabled(checking)
            .on_click(cx.listener(|v, _, _, cx| {
                v.updater.check();
                cx.notify();
            })),
        );
        body.child(status)
    }
}

const REPO: &str = "dylancvdean/brazier";
fn asset() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => bail!("In-place updates require the Brazier release app bundle."),
        ("windows", "x86_64") => {
            ensure!(
                std::env::current_exe()?
                    .with_file_name("Uninstall Brazier.exe")
                    .is_file(),
                "Use the installed Windows application to update."
            );
            Ok("Brazier-Setup.exe")
        }
        ("linux", "x86_64") if std::env::var_os("BRAZIER_INSTALLED").is_none() => {
            appimage()?;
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
            let complete = [file, "gpui.json.sig", "gpui.json"]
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
fn appimage() -> Result<PathBuf> {
    let path =
        PathBuf::from(std::env::var_os("APPIMAGE").context("Run the Brazier AppImage to update.")?)
            .canonicalize()?;
    let root = PathBuf::from(std::env::var_os("APPDIR").context("Missing AppImage mount")?)
        .canonicalize()?;
    ensure!(
        path.is_file() && std::env::current_exe()?.starts_with(root),
        "Not running from the AppImage"
    );
    Ok(path)
}

fn verified_digest(
    key: &[u8],
    manifest: &[u8],
    signature: &str,
    version: &Version,
    file: &str,
) -> Result<Vec<u8>> {
    use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
    UnparsedPublicKey::new(&ED25519, key)
        .verify(manifest, &STANDARD.decode(signature.trim())?)
        .map_err(|_| anyhow::anyhow!("Invalid update signature"))?;
    let data: Value = serde_json::from_slice(manifest)?;
    ensure!(
        data["version"] == version.to_string() && data["frontend"] == "gpui",
        "Wrong update package"
    );
    let hash = data["sha512"][file]
        .as_str()
        .context("Missing package checksum")?;
    ensure!(hash.len() == 128, "Invalid SHA-512 digest");
    Ok(hex::decode(hash)?)
}

struct Package {
    staged: tempfile::TempPath,
    #[cfg(windows)]
    digest: String,
}

async fn download(version: &Version, sender: &mpsc::UnboundedSender<State>) -> Result<Package> {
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
        .bytes()
        .await?;
    let signature = client
        .get(format!("{base}/gpui.json.sig"))
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let key = STANDARD.decode(include_str!("../update-key.txt").trim())?;
    let expected = verified_digest(&key, &manifest, &signature, version, file)?;
    let mut source = client
        .get(format!("{base}/{file}"))
        .timeout(Duration::from_secs(600))
        .send()
        .await?
        .error_for_status()?;
    let dir = if cfg!(target_os = "linux") {
        appimage()?
            .parent()
            .context("Missing AppImage directory")?
            .to_owned()
    } else {
        std::env::temp_dir()
    };
    let temp = tempfile::Builder::new()
        .prefix(".brazier-update-")
        .suffix(if cfg!(windows) { ".exe" } else { ".tmp" })
        .tempfile_in(dir)?;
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
    writer.sync_all().await?;
    drop(writer);
    ensure!(
        hash.finalize().as_slice() == expected,
        "Installer checksum mismatch"
    );
    Ok(Package {
        staged: temp.into_temp_path(),
        #[cfg(windows)]
        digest: hex::encode(expected),
    })
}

impl Package {
    #[cfg(target_os = "linux")]
    fn install(self) -> Result<()> {
        let target = appimage()?;
        replace_image(self.staged, &target)?;
        let _ = RESTART.set(target);
        Ok(())
    }

    #[cfg(windows)]
    fn install(self) -> Result<()> {
        use std::os::windows::process::CommandExt;
        let executable = std::env::current_exe()?;
        let system =
            PathBuf::from(std::env::var_os("SystemRoot").context("Missing Windows directory")?);
        let path = self.staged.keep()?;
        let result = std::process::Command::new(
            system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        )
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("../install-update.ps1"),
        ])
        .env("BRAZIER_PARENT", std::process::id().to_string())
        .env("BRAZIER_SETUP", &path)
        .env("BRAZIER_SHA512", self.digest)
        .env(
            "BRAZIER_ROOT",
            executable
                .parent()
                .context("Missing installation directory")?,
        )
        .spawn();
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result.context("Cannot start Windows updater")?;
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn install(self) -> Result<()> {
        drop(self.staged);
        bail!("Use the release app bundle")
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn replace_image(staged: tempfile::TempPath, target: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(target)?.permissions().mode() & 0o777;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode | 0o700))?;
    staged
        .persist(target)
        .context("Cannot replace the AppImage")?;
    Ok(())
}

#[cfg(target_os = "linux")]
static RESTART: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
pub fn restart_after_shutdown() {
    if let Some(path) = RESTART.get() {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(path)
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env_remove("ARGV0")
            .env_remove("LD_LIBRARY_PATH")
            .exec();
        eprintln!("Could not restart Brazier: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_preferences_round_trip_with_secure_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("updates.json");
        let defaults = UpdatePreferences::load(&path)?;
        assert!(defaults.check_on_startup);
        assert!(!defaults.auto_download);
        UpdatePreferences {
            check_on_startup: false,
            auto_download: true,
        }
        .save(&path)?;
        let saved = UpdatePreferences::load(&path)?;
        assert!(!saved.check_on_startup);
        assert!(saved.auto_download);
        Ok(())
    }
    use serde_json::json;
    #[test]
    fn choose_native_only() {
        let mut release = json!({"tag_name":"v1.1.0-beta.3","draft":false,"prerelease":false,"assets":[{"name":"Brazier.dmg"},{"name":"gpui.json.sig"}]});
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
    }

    #[test]
    fn signature_binds_version_platform_and_hash() {
        use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key = pair.public_key().as_ref();
        let file = "Brazier-Setup.exe";
        let version = Version::new(1, 2, 3);
        let manifest =
            json!({"frontend":"gpui","version":"1.2.3","sha512":{(file):"ab".repeat(64)}})
                .to_string();
        let bytes = manifest.as_bytes();
        let sig = STANDARD.encode(pair.sign(bytes).as_ref());
        assert_eq!(
            verified_digest(key, bytes, &sig, &version, file).unwrap(),
            vec![0xab; 64]
        );
        assert!(verified_digest(key, bytes, &sig, &Version::new(1, 2, 4), file).is_err());
        assert!(verified_digest(key, bytes, &sig, &version, "Brazier.AppImage").is_err());
        assert!(
            verified_digest(
                key,
                manifest.replace("ab", "cd").as_bytes(),
                &sig,
                &version,
                file
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn image_replacement_preserves_running_copy_and_executable_mode() {
        use std::{
            io::{Read, Write},
            os::unix::fs::PermissionsExt,
        };
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("My Brazier.AppImage");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut running = std::fs::File::open(&target).unwrap();
        let mut staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(b"new").unwrap();
        replace_image(staged.into_temp_path(), &target).unwrap();
        let mut data = String::new();
        running.read_to_string(&mut data).unwrap();
        assert_eq!(data, "old");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(
            std::fs::metadata(target).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
