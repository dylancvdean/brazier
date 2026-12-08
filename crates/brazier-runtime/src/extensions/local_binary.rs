//! Install a reviewed standalone executable from a host-local file.
use super::{Package, file_hash};
use anyhow::{Context, ensure};
use std::path::{Path, PathBuf};

fn directory(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("engines/local-binaries").join(id)
}

impl Package {
    pub fn launch_executable(&self, data_dir: &Path) -> PathBuf {
        if self.request.manifest.install.method == "local-binary" {
            let name = format!("{}{}", self.executable_sha256, std::env::consts::EXE_SUFFIX);
            directory(data_dir, &self.request.manifest.id).join(name)
        } else {
            self.request.executable.clone()
        }
    }
}

pub(super) async fn stage(data_dir: &Path, package: &Package) -> anyhow::Result<()> {
    if package.request.manifest.install.method != "local-binary" {
        return Ok(());
    }
    let source = package.request.executable.clone();
    let destination = package.launch_executable(data_dir);
    let expected = package.executable_sha256.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let parent = destination
            .parent()
            .context("missing executable directory")?;
        std::fs::create_dir_all(parent)?;
        if destination.is_file() && file_hash(&destination)? == expected {
            return Ok(());
        }
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        std::io::copy(&mut std::fs::File::open(source)?, staged.as_file_mut())?;
        ensure!(
            file_hash(staged.path())? == expected,
            "source executable changed during installation"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
        staged.as_file().sync_all()?;
        staged.persist(destination)?;
        Ok(())
    })
    .await?
}

// Only current and rollback registrations own binaries. Consult both on disk so
// a failed candidate that reuses a rollback digest cannot evict that version.
pub(super) async fn prune(data_dir: &Path, id: &str) {
    let result = async {
        let root = directory(data_dir, id);
        let mut files = match tokio::fs::read_dir(&root).await {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let mut keep = Vec::new();
        for ext in ["json", "previous"] {
            let record = super::registry_dir(data_dir).join(format!("{id}.{ext}"));
            match tokio::fs::read(record).await {
                Ok(bytes) => {
                    let package: Package = serde_json::from_slice(&bytes)?;
                    keep.push(package.launch_executable(data_dir));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        while let Some(entry) = files.next_entry().await? {
            if !keep.contains(&entry.path()) && entry.file_type().await?.is_file() {
                tokio::fs::remove_file(entry.path()).await?;
            }
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%id, %error, "could not clean up unused installed executables");
    }
}

pub(super) async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    match tokio::fs::remove_dir_all(directory(data_dir, id)).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
