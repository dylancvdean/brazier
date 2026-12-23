use anyhow::Result;
use serde::Serialize;

#[derive(Default, Serialize)]
pub(crate) struct InputGuardStatus {
    supported: bool,
    installed: bool,
    secure: bool,
    ready: bool,
    current: bool,
    version: Option<String>,
    detail: String,
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn status() -> InputGuardStatus {
    InputGuardStatus {
        detail: "The privileged keyboard safety fallback is only used on Linux.".into(),
        ..Default::default()
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) async fn setup() -> Result<InputGuardStatus> {
    anyhow::bail!("The input guard is only available on Linux.")
}

#[cfg(target_os = "linux")]
pub(super) use linux::setup;
#[cfg(target_os = "linux")]
pub(crate) use linux::status;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::{Context as _, ensure};
    use std::{fs::File, io, os::unix::fs::MetadataExt as _, path::Path, process::Stdio, time::Duration};
    use tokio::{process::Command, time::timeout};

    const INSTALLED_PATH: &str = "/usr/lib/brazier-input-guard";
    const VERSION: &str = env!("CARGO_PKG_VERSION");

    fn secure_metadata(file: bool, uid: u32, mode: u32) -> bool {
        file && uid == 0 && mode & 0o2000 != 0 && mode & 0o022 == 0
    }

    fn classify_probe(success: bool, stdout: &str, stderr: &str) -> InputGuardStatus {
        let version = stdout.lines()
            .filter_map(|line| line.strip_prefix("READY "))
            .map(str::trim)
            .find(|version| !version.is_empty());
        let ready = success && version.is_some();
        let current = version == Some(VERSION);
        let detail = match (ready, current, version) {
            (true, true, _) => "Ready. It runs only while Computer Use is active and reports only Ctrl+Shift+Esc.".into(),
            (true, false, Some(version)) => format!("Version {version} is installed; update it to match Brazier {VERSION}."),
            _ if !stderr.trim().is_empty() => stderr.trim().into(),
            _ => "The installed fallback could not open a keyboard input device.".into(),
        };
        InputGuardStatus {
            supported: true, installed: true, secure: true, ready, current,
            version: version.map(str::to_owned), detail,
        }
    }

    pub(crate) async fn status() -> InputGuardStatus {
        let mut status = InputGuardStatus { supported: true, ..Default::default() };
        let metadata = match std::fs::symlink_metadata(INSTALLED_PATH) {
            Ok(metadata) => metadata,
            Err(error) => {
                status.detail = if error.kind() == std::io::ErrorKind::NotFound {
                    "Not installed. The Wayland portal remains the preferred emergency shortcut.".into()
                } else {
                    format!("Could not inspect {INSTALLED_PATH}: {error}")
                };
                return status;
            }
        };
        status.installed = true;
        status.secure = secure_metadata(metadata.file_type().is_file(), metadata.uid(), metadata.mode());
        if !status.secure {
            status.detail = format!("{INSTALLED_PATH} has unsafe ownership or permissions. Repair the installation before using it.");
            return status;
        }
        let output = timeout(
            Duration::from_secs(5),
            Command::new(INSTALLED_PATH).arg("--probe").stdin(Stdio::null()).kill_on_drop(true).output(),
        ).await;
        match output {
            Ok(Ok(output)) => classify_probe(
                output.status.success(),
                &String::from_utf8_lossy(&output.stdout),
                &String::from_utf8_lossy(&output.stderr),
            ),
            Ok(Err(error)) => {
                status.detail = format!("Could not probe the Input Guard: {error}");
                status
            }
            Err(_) => {
                status.detail = "The Input Guard probe timed out.".into();
                status
            }
        }
    }

    fn stage_helper(source: &Path) -> Result<tempfile::NamedTempFile> {
        let mut helper = File::open(source).context("Open the bundled Input Guard")?;
        let mut staged = tempfile::NamedTempFile::new().context("Create a temporary Input Guard file")?;
        io::copy(&mut helper, staged.as_file_mut()).context("Stage the bundled Input Guard")?;
        Ok(staged)
    }

    /// Whether a file is on a FUSE mount, as everything in an AppImage is.
    fn on_fuse(path: &Path) -> Result<bool> {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: the path is NUL-terminated, and statfs fills the buffer when it returns 0.
        let stats = unsafe {
            if libc::statfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error()).context("Inspect the bundled Input Guard");
            }
            stats.assume_init()
        };
        Ok(stats.f_type == libc::FUSE_SUPER_MAGIC)
    }

    fn needs_staging(uid: u32, mode: u32, fuse: bool) -> Result<bool> {
        // Root cannot read another user's FUSE mount, whoever its files claim to belong to.
        if uid != 0 || fuse {
            return Ok(true);
        }
        ensure!(mode & 0o022 == 0, "The root-owned Input Guard must not be writable by group or other users.");
        Ok(false)
    }

    pub(in crate::domains::computer) async fn setup() -> Result<InputGuardStatus> {
        let source = std::env::current_exe()?.with_file_name("brazier-input-guard");
        let metadata = std::fs::metadata(&source).context("Find the bundled Input Guard. For a development build, run cargo build -p brazier-input-guard")?;
        ensure!(metadata.is_file(), "The bundled Input Guard is not a regular file.");
        let staged = if needs_staging(metadata.uid(), metadata.mode(), on_fuse(&source)?)? {
            Some(stage_helper(&source)?)
        } else {
            None
        };
        let install_source = staged.as_ref().map_or(source.as_path(), tempfile::NamedTempFile::path);
        let pkexec = if Path::new("/usr/bin/pkexec").is_file() { "/usr/bin/pkexec" } else { "pkexec" };
        let output = timeout(
            Duration::from_secs(120),
            Command::new(pkexec)
                .args(["/usr/bin/install", "-o", "root", "-g", "input", "-m", "2755"])
                .arg(install_source)
                .arg(INSTALLED_PATH)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        ).await.context("Input Guard installation timed out")?
            .context("Launch pkexec to install the Input Guard")?;
        if !output.status.success() {
            anyhow::bail!(install_failure(output.status.code(), &String::from_utf8_lossy(&output.stderr)));
        }
        let status = status().await;
        ensure!(status.ready, "The keyboard safety fallback was installed but is not working: {}", status.detail);
        Ok(status)
    }

    fn install_failure(code: Option<i32>, stderr: &str) -> String {
        // pkexec exits with 126 when the password prompt is dismissed.
        if code == Some(126) {
            return "The keyboard safety fallback was not changed because administrator approval was cancelled.".into();
        }
        let reason = match stderr.trim() {
            "" => "the installer gave no reason",
            stderr => stderr,
        };
        format!("Could not install the keyboard safety fallback to {INSTALLED_PATH}: {reason}")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn stages_what_root_cannot_read_and_rejects_writable_root_sources() -> Result<()> {
            assert!(!needs_staging(0, 0o755, false)?);
            assert!(needs_staging(1000, 0o755, false)?);
            // An AppImage shows its files as root-owned.
            assert!(needs_staging(0, 0o755, true)?);
            for mode in [0o775, 0o757] {
                assert!(needs_staging(0, mode, false).is_err());
            }
            Ok(())
        }

        #[test]
        fn install_failures_say_what_happened() {
            assert!(install_failure(Some(126), "Error executing command").contains("approval was cancelled"));
            let failed = install_failure(Some(1), "install: cannot stat 'x'\n");
            assert!(failed.starts_with("Could not install the keyboard safety fallback"));
            assert!(failed.ends_with("install: cannot stat 'x'"));
            assert!(install_failure(None, "").ends_with("gave no reason"));
        }

        #[test]
        fn staged_helper_copies_bytes_and_is_removed_on_drop() -> Result<()> {
            let source = tempfile::NamedTempFile::new()?;
            std::fs::write(source.path(), b"bundled helper bytes")?;
            let staged = stage_helper(source.path())?;
            let path = staged.path().to_path_buf();
            assert_ne!(path, source.path());
            assert_eq!(std::fs::read(&path)?, b"bundled helper bytes");
            assert_eq!(staged.as_file().metadata()?.mode() & 0o077, 0);
            drop(staged);
            assert!(!path.exists());
            assert!(stage_helper(&path).is_err());
            Ok(())
        }

        #[test]
        fn only_secure_regular_root_owned_setgid_files_pass() {
            assert!(secure_metadata(true, 0, 0o2755));
            assert!(!secure_metadata(false, 0, 0o2755));
            assert!(!secure_metadata(true, 1000, 0o2755));
            for mode in [0o755, 0o2775, 0o2757] {
                assert!(!secure_metadata(true, 0, mode));
            }
        }

        #[test]
        fn probe_requires_success_and_a_version() {
            let ready = classify_probe(true, &format!("READY {VERSION}\n"), "");
            assert!(ready.ready && ready.current);
            let outdated = classify_probe(true, "READY 0.0.1\n", "");
            assert!(outdated.ready && !outdated.current);
            assert_eq!(outdated.version.as_deref(), Some("0.0.1"));
            assert!(!classify_probe(true, "READY \n", "").ready);
            let failed = classify_probe(false, &format!("READY {VERSION}\n"), "device unavailable\n");
            assert!(!failed.ready);
            assert_eq!(failed.detail, "device unavailable");
        }
    }
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fallback_is_unavailable_outside_linux() {
        let status = status().await;
        assert!(!status.supported && !status.installed && !status.ready);
        assert_eq!(status.detail, "The privileged keyboard safety fallback is only used on Linux.");
        assert!(setup().await.is_err());
    }
}
