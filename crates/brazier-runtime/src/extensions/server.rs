use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, ensure};
use tokio::{
    net::TcpListener,
    process::Child,
    time::{sleep, timeout},
};

use super::{LocalModel, Package};
use crate::{model_settings::TextProfile, runtime_settings::RuntimeSettings};

// On Linux another thread may fork while the installer is writing a staged
// binary. Until that process execs, its inherited descriptor can cause ETXTBSY
// even after persist() has closed our own copy. Never retry a started child.
async fn launch_engine<T>(
    mut spawn: impl FnMut() -> std::io::Result<T>,
    executable: &Path,
    expected: &str,
) -> anyhow::Result<T> {
    let mut delays = [10, 25, 50, 100, 200].into_iter();
    loop {
        match spawn() {
            Ok(child) => return Ok(child),
            Err(error) => {
                let Some(delay) = delays
                    .next()
                    .filter(|_| error.kind() == std::io::ErrorKind::ExecutableFileBusy)
                else {
                    let message = format!("launch external engine: {error}");
                    return Err(error).context(message);
                };
                sleep(Duration::from_millis(delay)).await;
                let path = executable.to_owned();
                let digest = tokio::task::spawn_blocking(move || super::file_hash(&path)).await??;
                ensure!(
                    digest == expected,
                    "external executable changed before launch retry"
                );
            }
        }
    }
}

pub struct Server {
    child: Child,
    #[cfg(unix)]
    group: i32,
    pub model_id: String,
    pub model_ref: String,
    pub base_url: String,
    pub client: reqwest::Client,
    pub launch_key: String,
}

impl Server {
    pub fn launch_key(
        settings: &RuntimeSettings,
        profile: Option<&TextProfile>,
        values: &super::settings::Values,
    ) -> anyhow::Result<String> {
        super::catalog::digest(&(
            profile
                .and_then(|p| p.context_size)
                .unwrap_or(settings.context_size),
            profile
                .and_then(|p| p.batch_size)
                .unwrap_or(settings.batch_size),
            profile
                .and_then(|p| p.gpu_layers)
                .unwrap_or(settings.gpu_layers),
            profile.and_then(|p| p.threads).or(settings.threads),
            values,
            profile.map(|p| &p.engine_options),
        ))
    }

    pub async fn start(
        data_dir: &Path,
        package: &Package,
        model: &LocalModel,
        settings: &RuntimeSettings,
        profile: Option<&TextProfile>,
    ) -> anyhow::Result<Self> {
        let package_dir = data_dir
            .join("engines/extension-assets")
            .join(super::catalog::digest(
                &package.request.manifest.install.assets,
            )?);
        for (name, text) in &package.request.assets {
            let expected = package
                .request
                .manifest
                .install
                .assets
                .get(name)
                .context("undeclared package asset")?;
            ensure!(
                &super::catalog::digest_bytes(text.as_bytes()) == expected,
                "package asset changed"
            );
            let path = package_dir.join(name);
            if tokio::fs::read(&path).await.ok().as_deref() != Some(text.as_bytes()) {
                crate::persistence::write(&path, text.as_bytes(), "package asset").await?;
            }
        }
        let work_dir = data_dir
            .join("engines/extension-work")
            .join(&package.request.manifest.id)
            .join(super::catalog::digest(&(
                model,
                &package.request.manifest.version,
            ))?);
        tokio::fs::create_dir_all(&work_dir).await?;
        let native = package
            .request
            .native_executable
            .clone()
            .zip(package.native_sha256.clone());
        let executable = package.launch_executable(data_dir);
        let path = executable.clone();
        let checkout = package
            .request
            .engine_dir
            .clone()
            .zip(package.request.manifest.install.source_revision.clone());
        let digest = tokio::task::spawn_blocking(move || {
            if let Some((file, hash)) = native {
                ensure!(
                    super::file_hash(&file)? == hash,
                    "native engine executable changed since install"
                );
            }
            if let Some((dir, revision)) = checkout {
                super::verify_checkout(&dir, &revision)?;
            }
            super::file_hash(&path)
        })
        .await??;
        ensure!(
            digest == package.executable_sha256,
            "external executable changed after installation"
        );
        ensure!(
            model.path.exists(),
            "local weights are missing at {}",
            model.path.display()
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let manifest = &package.request.manifest;
        let saved = super::settings::load(data_dir, &manifest.id)?;
        let launch_key = Self::launch_key(settings, profile, &saved)?;
        let mut values = manifest.settings.engine.values(&saved)?;
        let empty = Default::default();
        let overrides = profile
            .and_then(|p| p.engine_options.get(&manifest.id))
            .unwrap_or(&empty);
        values.extend(manifest.settings.model.values(overrides)?);
        let launch = &manifest.launch;
        let render = |template: &str| {
            super::render(template, |key| {
                if let Some(name) = key.strip_prefix("settings.") {
                    return values.get(name).and_then(super::settings::scalar);
                }
                Some(match key {
                    "package_dir" => package_dir.to_str()?.into(),
                    "work_dir" => work_dir.to_str()?.into(),
                    "native_executable" => package
                        .request
                        .native_executable
                        .as_deref()?
                        .to_str()?
                        .into(),
                    "executable" => executable.to_str()?.into(),
                    "model_path" => model.path.to_str()?.into(),
                    "model_ref" => model.model_ref.clone(),
                    "port" => port.to_string(),
                    "context_size" => profile
                        .and_then(|p| p.context_size)
                        .unwrap_or(settings.context_size)
                        .to_string(),
                    "gpu_layers" => profile
                        .and_then(|p| p.gpu_layers)
                        .unwrap_or(settings.gpu_layers)
                        .to_string(),
                    "batch_size" => profile
                        .and_then(|p| p.batch_size)
                        .unwrap_or(settings.batch_size)
                        .to_string(),
                    "threads" => profile
                        .and_then(|p| p.threads)
                        .or(settings.threads)
                        .map(usize::from)
                        .unwrap_or_else(|| {
                            std::thread::available_parallelism()
                                .map(usize::from)
                                .unwrap_or(1)
                        })
                        .to_string(),
                    _ => return None,
                })
            })
        };
        let mut command = crate::runtime_process::command(&executable);
        command
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command.current_dir(
            package
                .request
                .engine_dir
                .as_deref()
                .or_else(|| executable.parent())
                .unwrap_or(Path::new(".")),
        );
        for arg in &launch.argv[1..] {
            if let Some(key) = arg
                .strip_prefix("{settings.")
                .and_then(|s| s.strip_suffix("...}"))
            {
                for item in values
                    .get(key)
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    command.arg(item.as_str().context("invalid list item")?);
                }
            } else {
                command.arg(render(arg)?);
            }
        }
        for (k, v) in &launch.env {
            command.env(k, render(v)?);
        }
        for (key, value) in &values {
            let prop = manifest
                .settings
                .property(key)
                .context("undeclared setting")?;
            if let Some(name) = &prop.env {
                command.env(
                    name,
                    super::settings::scalar(value).context("environment setting must be scalar")?,
                );
            }
            if value == &serde_json::Value::Bool(false)
                && !prop.arg.iter().any(|a| a.contains("{value}"))
            {
                continue;
            }
            for arg in &prop.arg {
                if arg == "{value}"
                    && let Some(items) = value.as_array()
                {
                    for item in items {
                        command.arg(item.as_str().context("invalid list item")?);
                    }
                } else {
                    command.arg(super::render(arg, |k| {
                        (k == "value")
                            .then(|| super::settings::scalar(value))
                            .flatten()
                    })?);
                }
            }
        }
        #[cfg(unix)]
        command.process_group(0);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        drop(listener);
        let mut child =
            launch_engine(|| command.spawn(), &executable, &package.executable_sha256).await?;
        let (stderr, _drain) = crate::llama::spawn_stderr_drain(
            child.stderr.take().context("capture engine diagnostics")?,
        );
        let mut server = Self {
            #[cfg(unix)]
            group: child.id().context("missing process group")? as i32,
            child,
            launch_key,
            model_id: package.descriptor(model).id,
            model_ref: package
                .request
                .manifest
                .protocol
                .model_alias
                .clone()
                .unwrap_or_else(|| model.model_ref.clone()),
            base_url: format!("http://127.0.0.1:{port}"),
            client,
        };
        let ready = async {
            loop {
                if let Some(status) = server.child.try_wait()? {
                    let log = stderr.lock().unwrap_or_else(|e| e.into_inner());
                    anyhow::bail!(
                        "engine exited with {status}: {}",
                        String::from_utf8_lossy(&log)
                    );
                }
                if server
                    .client
                    .get(format!("{}{}", server.base_url, launch.health.path))
                    .timeout(Duration::from_secs(2))
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    return Ok(());
                }
                sleep(Duration::from_millis(100)).await;
            }
        };
        timeout(Duration::from_secs(launch.health.ready_timeout_secs), ready)
            .await
            .context("engine readiness timed out")??;
        Ok(server)
    }

    pub fn running(&mut self) -> bool {
        self.child.try_wait().is_ok_and(|s| s.is_none())
    }

    fn terminate(&mut self) {
        #[cfg(unix)]
        if self.group > 0 {
            // spawn created a dedicated group whose id is its leader's pid.
            unsafe {
                libc::killpg(self.group, libc::SIGKILL);
            }
            self.group = 0;
        }
        let _ = self.child.start_kill();
    }

    pub async fn stop(&mut self) {
        self.terminate();
        let _ = self.child.wait().await;
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[tokio::test]
    async fn launch_retries_only_busy_unchanged_executables() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path();
        let digest = crate::extensions::file_hash(path).unwrap();
        let mut calls = 0;
        launch_engine(
            || {
                calls += 1;
                if calls == 1 {
                    Err(ErrorKind::ExecutableFileBusy.into())
                } else {
                    Ok(())
                }
            },
            path,
            &digest,
        )
        .await
        .unwrap();
        assert_eq!(calls, 2);

        let error = launch_engine::<()>(
            || {
                calls += 1;
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "fixture denied",
                ))
            },
            path,
            &digest,
        )
        .await
        .unwrap_err();
        assert_eq!(calls, 3);
        assert!(error.to_string().contains("fixture denied"));

        let error = launch_engine::<()>(
            || {
                calls += 1;
                std::fs::write(path, "changed").unwrap();
                Err(ErrorKind::ExecutableFileBusy.into())
            },
            path,
            &digest,
        )
        .await
        .unwrap_err();
        assert_eq!(calls, 4);
        assert!(error.to_string().contains("changed before launch retry"));
    }
}
