//! Download and set up recipe-owned environments before publishing a registration.
use super::{InstallRequest, Package, catalog, file_hash, render};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub python: String,
    /// Paths are relative to the managed installation root (source/ and venv/).
    pub executable: String,
    #[serde(default)]
    pub native_executable: Option<String>,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Command {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    pub directory: PathBuf,
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', '\0'])
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

impl Setup {
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.python.is_empty() && self.python.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
            "expected a Python version"
        );
        ensure!(
            relative(&self.executable) && self.native_executable.as_deref().is_none_or(relative),
            "setup executable must be a relative path inside the installation"
        );
        ensure!(!self.steps.is_empty(), "setup requires at least one step");
        for step in &self.steps {
            ensure!(!step.label.trim().is_empty(), "setup step needs a label");
            ensure!(
                matches!(step.program.as_str(), "{python}" | "{uv}")
                    || step.program.strip_prefix("{venv}/").is_some_and(relative),
                "setup program must use the managed environment"
            );
            for value in std::iter::once(&step.program).chain(&step.args) {
                ensure!(!value.contains('\0'), "NUL in setup command");
                render(value, |key| {
                    matches!(key, "python" | "uv" | "source" | "venv").then(String::new)
                })?;
            }
        }
        Ok(())
    }
}

fn directory(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("engines/managed").join(id)
}

fn root(data_dir: &Path, request: &InstallRequest, platform: usize) -> anyhow::Result<PathBuf> {
    Ok(
        std::path::absolute(directory(data_dir, &request.manifest.id))?
            .join(catalog::digest(&(&request.manifest, platform))?),
    )
}

/// Planning never fetches source, creates an environment, or runs recipe code.
pub(super) fn prepare(
    data_dir: &Path,
    request: &mut InstallRequest,
    platform: usize,
) -> anyhow::Result<Vec<Command>> {
    let setup = request.manifest.platforms[platform]
        .setup
        .as_ref()
        .context("missing platform setup")?;
    let root = root(data_dir, request, platform)?;
    let source = root.join("source");
    let venv = root.join("venv");
    let python = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    request.executable = root.join(&setup.executable);
    request.native_executable = setup.native_executable.as_ref().map(|p| root.join(p));
    request.engine_dir = Some(source.clone());
    let command = |label: &str, program: &str, args: Vec<String>, directory: &Path| Command {
        label: label.into(),
        program: program.into(),
        args,
        directory: directory.into(),
    };
    let mut commands = vec![
        command(
            "Download pinned engine source",
            "git",
            vec![
                "-c".into(),
                "core.hooksPath=".into(),
                "clone".into(),
                "--no-checkout".into(),
                "--filter=blob:none".into(),
                request
                    .manifest
                    .install
                    .repository
                    .clone()
                    .context("missing repository")?,
                source.display().to_string(),
            ],
            &root,
        ),
        command(
            "Checkout reviewed revision",
            "git",
            vec![
                "-c".into(),
                "core.hooksPath=".into(),
                "-C".into(),
                source.display().to_string(),
                "checkout".into(),
                "--detach".into(),
                request
                    .manifest
                    .install
                    .source_revision
                    .clone()
                    .context("missing revision")?,
                "--".into(),
            ],
            &root,
        ),
        command(
            "Initialize pinned source submodules",
            "git",
            vec![
                "-c".into(),
                "core.hooksPath=".into(),
                "-C".into(),
                source.display().to_string(),
                "submodule".into(),
                "update".into(),
                "--init".into(),
                "--recursive".into(),
            ],
            &root,
        ),
        command(
            "Create isolated Python environment",
            "uv",
            vec![
                "venv".into(),
                "--python".into(),
                setup.python.clone(),
                "--managed-python".into(),
                "--seed".into(),
                venv.display().to_string(),
            ],
            &root,
        ),
    ];
    for step in &setup.steps {
        let resolve = |value: &str| {
            render(value, |key| {
                Some(match key {
                    "uv" => "uv".into(),
                    "python" => python.display().to_string(),
                    "source" => source.display().to_string(),
                    "venv" => venv.display().to_string(),
                    _ => return None,
                })
            })
        };
        commands.push(command(
            &step.label,
            &resolve(&step.program)?,
            step.args
                .iter()
                .map(|a| resolve(a))
                .collect::<anyhow::Result<_>>()?,
            &source,
        ));
    }
    Ok(commands)
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    executable: String,
    native: Option<String>,
}

#[cfg(unix)]
struct ProcessGroup(u32);

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // Build tools may spawn compilers. A timeout or cancelled request must
        // stop the entire step before a retry can remove its working directory.
        unsafe {
            libc::kill(-(self.0 as i32), libc::SIGKILL);
        }
    }
}

fn verify(package: &Package) -> anyhow::Result<Receipt> {
    let root = package
        .request
        .engine_dir
        .as_deref()
        .context("missing source directory")?
        .parent()
        .context("missing install root")?;
    for path in
        std::iter::once(&package.request.executable).chain(package.request.native_executable.iter())
    {
        // uv's interpreter is a symlink into its managed Python distribution.
        let interpreter = root.join(if cfg!(windows) {
            "venv/Scripts/python.exe"
        } else {
            "venv/bin/python"
        });
        ensure!(
            path == &interpreter || path.canonicalize()?.starts_with(root.canonicalize()?),
            "setup output escapes the managed installation"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                path.metadata()?.permissions().mode() & 0o111 != 0,
                "setup output is not executable"
            );
        }
    }
    super::verify_checkout(
        package.request.engine_dir.as_deref().unwrap(),
        package
            .request
            .manifest
            .install
            .source_revision
            .as_deref()
            .context("missing revision")?,
    )?;
    Ok(Receipt {
        executable: file_hash(&package.request.executable)?,
        native: package
            .request
            .native_executable
            .as_deref()
            .map(file_hash)
            .transpose()?,
    })
}

pub(super) async fn stage(
    data_dir: &Path,
    package: &mut Package,
    commands: &[Command],
) -> anyhow::Result<()> {
    if package.request.manifest.install.method != "recipe" {
        return Ok(());
    }
    let root = root(data_dir, &package.request, package.platform_index)?;
    let receipt_path = root.join("installed.json");
    if receipt_path.exists() {
        let expected: Receipt = serde_json::from_slice(&tokio::fs::read(&receipt_path).await?)?;
        let checked = package.clone();
        let actual = tokio::task::spawn_blocking(move || verify(&checked)).await??;
        ensure!(
            expected.executable == actual.executable && expected.native == actual.native,
            "managed setup changed; remove it before reinstalling"
        );
        package.executable_sha256 = actual.executable;
        package.native_sha256 = actual.native;
        return Ok(());
    }
    // Check tools before removing an interrupted install. No system packages are modified.
    for tool in ["git", "uv"] {
        ensure!(
            crate::builds::command_path(tool).is_some(),
            "install {tool} on the inference host before setting up this engine"
        );
    }
    if root.exists() {
        tokio::fs::remove_dir_all(&root).await?;
    }
    tokio::fs::create_dir_all(&root).await?;
    let log = std::fs::File::create(root.join("setup.log"))?;
    let mut environment = BTreeMap::new();
    for key in [
        "HOME",
        "TMPDIR",
        "SystemRoot",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CC",
        "CXX",
        "CUDAHOSTCXX",
        "CUDA_HOME",
        "CUDA_PATH",
    ] {
        if let Some(value) = std::env::var_os(key) {
            environment.insert(key, value);
        }
    }
    let mut paths = vec![
        root.join("venv/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    environment.insert("PATH", std::env::join_paths(paths)?);
    for step in commands {
        tracing::info!(engine = %package.request.manifest.id, step = %step.label, "setting up engine");
        let program = crate::builds::command_path(&step.program)
            .with_context(|| format!("setup program unavailable: {}", step.program))?;
        let mut command = tokio::process::Command::new(program);
        command
            .args(&step.args)
            .current_dir(&step.directory)
            .env_clear()
            .envs(&environment)
            .env("UV_NO_PROGRESS", "1")
            .env("UV_NO_CONFIG", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .with_context(|| format!("start setup step {}", step.label))?;
        #[cfg(unix)]
        let _group = ProcessGroup(child.id().context("missing setup process id")?);
        let status = tokio::time::timeout(Duration::from_secs(3600), child.wait())
            .await
            .with_context(|| {
                format!(
                    "{} timed out; see {}",
                    step.label,
                    root.join("setup.log").display()
                )
            })??;
        ensure!(
            status.success(),
            "{} failed ({status}); see {}",
            step.label,
            root.join("setup.log").display()
        );
    }
    let checked = package.clone();
    let receipt = tokio::task::spawn_blocking(move || verify(&checked)).await??;
    crate::persistence::write_json(&receipt_path, &receipt, "engine setup receipt").await?;
    package.executable_sha256 = receipt.executable;
    package.native_sha256 = receipt.native;
    Ok(())
}

pub(super) async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    match tokio::fs::remove_dir_all(directory(data_dir, id)).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{self, Manifest};

    fn request() -> InstallRequest {
        let mut manifest: Manifest =
            serde_json::from_str(include_str!("../../tests/fixtures/chat-engine/engine.json"))
                .unwrap();
        manifest.install.method = "recipe".into();
        manifest.install.repository = Some("https://github.com/example/fixture.git".into());
        manifest.install.source_revision = Some("a".repeat(40));
        for platform in &mut manifest.platforms {
            platform.setup = Some(Setup {
                python: "3.12".into(),
                executable: "venv/bin/fixture".into(),
                native_executable: None,
                steps: vec![Step {
                    label: "Install fixture".into(),
                    program: "{uv}".into(),
                    args: vec![
                        "pip".into(),
                        "install".into(),
                        "--python".into(),
                        "{python}".into(),
                        "{source}".into(),
                    ],
                }],
            });
        }
        InstallRequest {
            manifest,
            executable: PathBuf::new(),
            native_executable: None,
            assets: Default::default(),
            engine_dir: None,
            models: Vec::new(),
        }
    }

    #[test]
    fn bundled_recipes_cover_the_release_hosts_with_complete_setup() {
        let bundled = extensions::bundled().unwrap();
        assert_eq!(bundled.len(), 2);
        for manifest in bundled {
            assert_eq!(manifest.install.method, "recipe");
            assert!(!manifest.models.catalog.is_empty());
            let hosts: Vec<_> = manifest
                .platforms
                .iter()
                .map(|p| (p.os.as_str(), p.arch.as_str()))
                .collect();
            assert!(hosts.contains(&("macos", "aarch64")));
            if manifest.id == "brazier.strata" {
                assert!(hosts.contains(&("linux", "x86_64")));
            }
            for platform in &manifest.platforms {
                let setup = platform.setup.as_ref().unwrap();
                assert!(setup.steps.iter().all(|s| s.program != "sh"));
                if manifest.id == "brazier.strata" {
                    assert!(setup.native_executable.is_some());
                }
            }
        }
    }

    #[test]
    fn planning_is_offline_and_round_trips_without_host_paths() {
        let data = tempfile::tempdir().unwrap();
        let request = request();
        let parsed: InstallRequest =
            serde_json::from_value(serde_json::json!({"manifest": request.manifest, "models": []}))
                .unwrap();
        let plan = extensions::plan(data.path(), parsed).unwrap();
        assert!(plan.package.request.executable.is_absolute());
        assert!(plan.package.request.executable.starts_with(data.path()));
        assert!(plan.package.executable_sha256.is_empty());
        assert!(
            plan.setup[1].args.contains(
                plan.package
                    .request
                    .manifest
                    .install
                    .source_revision
                    .as_ref()
                    .unwrap()
            )
        );
        let again = extensions::plan(data.path(), plan.package.request.clone()).unwrap();
        assert_eq!(plan.plan_hash, again.plan_hash);
        assert!(std::fs::read_dir(data.path()).unwrap().next().is_none());
    }

    #[test]
    fn setup_rejects_escaping_outputs_unknown_templates_and_unpinned_sources() {
        for path in [
            "../fixture",
            "/bin/fixture",
            "venv/../../fixture",
            "C:\\fixture",
        ] {
            let mut request = request();
            request.manifest.platforms[0]
                .setup
                .as_mut()
                .unwrap()
                .executable = path.into();
            assert!(request.manifest.validate().is_err(), "accepted {path}");
        }
        let mut request = request();
        request.manifest.platforms[0].setup.as_mut().unwrap().steps[0]
            .args
            .push("{unknown}".into());
        assert!(request.manifest.validate().is_err());
        request.manifest.platforms[0].setup.as_mut().unwrap().steps[0]
            .args
            .pop();
        request.manifest.install.source_revision = Some("main".into());
        assert!(request.manifest.validate().is_err());
    }

    #[tokio::test]
    async fn stale_confirmation_cannot_start_setup_or_register_an_engine() {
        let data = tempfile::tempdir().unwrap();
        let plan = extensions::plan(data.path(), request()).unwrap();
        let mut changed = plan.package.request;
        changed.manifest.version = "2".into();
        let err = extensions::confirm(data.path().into(), changed, plan.plan_hash)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("plan changed"));
        assert!(std::fs::read_dir(data.path()).unwrap().next().is_none());
    }

    #[cfg(unix)]
    fn completed(data: &Path) -> extensions::Plan {
        use std::os::unix::fs::PermissionsExt;
        let mut request = request();
        // Build a local source fixture; reuse must verify it without fetching anything.
        let seed = data.join("seed");
        std::fs::create_dir(&seed).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&seed)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ]);
        request.manifest.install.source_revision = Some(git(&["rev-parse", "HEAD"]));
        let plan = extensions::plan(data, request).unwrap();
        let source = plan.package.request.engine_dir.as_ref().unwrap();
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::rename(seed, source).unwrap();
        let executable = &plan.package.request.executable;
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(executable, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let receipt = verify(&plan.package).unwrap();
        std::fs::write(
            source.parent().unwrap().join("installed.json"),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        plan
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn completed_setup_is_reused_offline_and_removed_with_registration() {
        let data = tempfile::tempdir().unwrap();
        let plan = completed(data.path());
        let package = extensions::confirm(data.path().into(), plan.package.request, plan.plan_hash)
            .await
            .unwrap();
        assert_eq!(
            package.executable_sha256,
            file_hash(&package.request.executable).unwrap()
        );
        assert_eq!(
            extensions::installed(data.path(), &package.request.manifest.id)
                .unwrap()
                .executable_sha256,
            package.executable_sha256
        );
        let executable = package.request.executable.clone();
        extensions::remove(data.path(), &package.request.manifest.id)
            .await
            .unwrap();
        assert!(!executable.exists());
        assert!(extensions::list(data.path()).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn changed_setup_output_is_never_published() {
        let data = tempfile::tempdir().unwrap();
        let plan = completed(data.path());
        std::fs::write(&plan.package.request.executable, b"changed").unwrap();
        let err = extensions::confirm(data.path().into(), plan.package.request, plan.plan_hash)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("managed setup changed"));
        assert!(extensions::list(data.path()).unwrap().is_empty());
    }
}
