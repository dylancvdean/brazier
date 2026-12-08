use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

use anyhow::Context as _;
use serde::Serialize;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

use crate::service::{ReadyDescriptor, publish_private_json};

pub const DATA_DIR_BUSY_EXIT_CODE: i32 = 73;

pub struct DataDirLock {
    discovery: PathBuf,
    lock: File,
}

impl DataDirLock {
    pub fn try_acquire(data_dir: &Path) -> anyhow::Result<Option<Self>> {
        let path = data_dir.join("daemon.lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options
            .open(&path)
            .with_context(|| format!("open lock at {}", path.display()))?;
        #[cfg(unix)]
        if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("restrict permissions on {}", path.display()))?;
        }
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("lock {}", path.display()));
            }
        }
        let discovery = data_dir.join("desktop-ready.json");
        match fs::remove_file(&discovery) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove stale desktop readiness descriptor"),
        }
        Ok(Some(Self {
            discovery,
            lock: file,
        }))
    }

    pub fn publish(
        &self,
        address: &str,
        api_key: Option<&str>,
        local_control_key: Option<&str>,
        tls_certificate_sha256: Option<&str>,
    ) -> anyhow::Result<()> {
        self.publisher(address, api_key, local_control_key)
            .publish(tls_certificate_sha256)
    }

    /// Republishes this descriptor, e.g. once another listener serves HTTPS.
    pub fn publisher(
        &self,
        address: &str,
        api_key: Option<&str>,
        local_control_key: Option<&str>,
    ) -> DiscoveryPublisher {
        DiscoveryPublisher {
            discovery: self.discovery.clone(),
            address: address.to_owned(),
            api_key: api_key.map(str::to_owned),
            local_control_key: local_control_key.map(str::to_owned),
        }
    }
}

pub struct DiscoveryPublisher {
    discovery: PathBuf,
    address: String,
    api_key: Option<String>,
    local_control_key: Option<String>,
}

impl DiscoveryPublisher {
    pub fn publish(&self, tls_certificate_sha256: Option<&str>) -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct DesktopReady<'a> {
            #[serde(flatten)]
            ready: ReadyDescriptor<'a>,
            boot_id: &'static str,
            api_key: Option<&'a str>,
            local_control_key: Option<&'a str>,
            tls_certificate_sha256: Option<&'a str>,
        }
        publish_private_json(
            &self.discovery,
            &DesktopReady {
                ready: ReadyDescriptor::new(&self.address),
                boot_id: crate::api::daemon_boot_id(),
                api_key: self.api_key.as_deref(),
                local_control_key: self.local_control_key.as_deref(),
                tls_certificate_sha256,
            },
        )
    }
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.discovery);
        let _ = self.lock.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn lock_is_private_for_new_and_existing_files() {
        for existing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("daemon.lock");
            if existing {
                fs::write(&path, b"").unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            }
            let _lock = DataDirLock::try_acquire(dir.path()).unwrap().unwrap();
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn only_the_lock_holder_can_replace_or_clear_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("desktop-ready.json");
        fs::write(&stale, b"stale").unwrap();
        let lock = DataDirLock::try_acquire(dir.path()).unwrap().unwrap();
        assert!(!stale.exists());
        lock.publish("http://127.0.0.1:7614", Some("test-key"), None, None)
            .unwrap();
        assert!(DataDirLock::try_acquire(dir.path()).unwrap().is_none());
        let published: serde_json::Value =
            serde_json::from_slice(&fs::read(&stale).unwrap()).unwrap();
        assert_eq!(published["api_key"], "test-key");
        assert_eq!(published["boot_id"], crate::api::daemon_boot_id());
        assert_eq!(published["management_api"]["major"], 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&stale).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(lock);
        assert!(!stale.exists());
        assert!(DataDirLock::try_acquire(dir.path()).unwrap().is_some());
    }
}
