//! Reviewed external engines and their local model bindings.

pub mod catalog;
pub mod embeddings;
pub mod index;
mod local_binary;
mod server;
pub mod settings;
mod setup;
pub use server::Server;

use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    hardware, persistence,
    types::{ModelCapabilities, ModelDescriptor},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub id: String,
    pub publisher: String,
    pub display_name: String,
    pub version: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    pub platforms: Vec<Platform>,
    pub kinds: Vec<String>,
    pub install: Install,
    pub launch: Launch,
    pub protocol: Protocol,
    pub capabilities: ModelCapabilities,
    #[serde(default)]
    pub settings: settings::Settings,
    #[serde(default)]
    pub models: catalog::Models,
    #[serde(default)]
    pub secrets: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    pub os: String,
    pub arch: String,
    #[serde(default)]
    pub accelerators: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<setup::Setup>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    pub method: String,
    #[serde(default)]
    pub assets: BTreeMap<String, String>,
    #[serde(default)]
    pub source_revision: Option<String>,
    /// When set, launch from an operator-supplied checkout at source_revision.
    #[serde(default)]
    pub requires_checkout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Protocol {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub model_alias: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub health: Health,
    #[serde(default = "one")]
    pub models_per_process: u32,
}

fn one() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub path: String,
    pub ready_timeout_secs: u64,
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub fn validate_id(id: &str) -> anyhow::Result<()> {
    let (publisher, name) = id
        .split_once('.')
        .context("expected publisher.name engine id")?;
    ensure!(
        id.len() <= 128
            && segment(publisher)
            && segment(name)
            && crate::engine_registry::runtime_slot(id).is_none(),
        "invalid or reserved engine id"
    );
    // Windows treats device names as reserved even when they have an extension.
    ensure!(
        !matches!(publisher, "con" | "prn" | "aux" | "nul")
            && !["com", "lpt"].iter().any(|p| publisher
                .strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())),
        "reserved engine path"
    );
    Ok(())
}

pub fn render(
    template: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> anyhow::Result<String> {
    let mut result = String::new();
    let mut tail = template;
    while let Some((literal, rest)) = tail.split_once('{') {
        ensure!(
            !literal.contains('}'),
            "unmatched closing brace in template"
        );
        let (name, next) = rest.split_once('}').context("unterminated placeholder")?;
        result.push_str(literal);
        result.push_str(&resolve(name).with_context(|| format!("unknown placeholder {{{name}}}"))?);
        tail = next;
    }
    ensure!(!tail.contains('}'), "unmatched closing brace in template");
    result.push_str(tail);
    Ok(result)
}

impl Manifest {
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.manifest_version == 1,
            "unsupported manifest version {}; update Brazier to use this engine",
            self.manifest_version
        );
        validate_id(&self.id)?;
        self.models.validate()?;
        for entry in &self.models.catalog {
            for preset in &entry.presets {
                catalog::Bundle::from_manifest(
                    self,
                    catalog::Selection {
                        model: entry.id.clone(),
                        choices: preset.choices.clone(),
                    },
                )
                .with_context(|| format!("invalid preset {}", preset.label))?;
            }
        }
        self.settings.validate()?;
        for platform in &self.platforms {
            if self.install.method == "recipe" {
                let setup = platform
                    .setup
                    .as_ref()
                    .context("recipe requires setup for every platform")?;
                setup.validate()?;
                ensure!(
                    !self
                        .launch
                        .argv
                        .iter()
                        .any(|a| a.contains("{native_executable}"))
                        || setup.native_executable.is_some(),
                    "setup must provide the native executable used by launch"
                );
            } else {
                ensure!(
                    platform.setup.is_none(),
                    "setup requires recipe install method"
                );
            }
            if self.install.method == "local-binary" {
                ensure!(
                    platform
                        .executable_sha256
                        .as_ref()
                        .is_some_and(|s| s.len() == 64
                            && s.bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
                    "local-binary requires a lowercase executable_sha256 per platform"
                );
            } else {
                ensure!(
                    platform.executable_sha256.is_none(),
                    "executable_sha256 requires local-binary"
                );
            }
        }
        ensure!(
            self.id.split_once('.').unwrap().0 == self.publisher,
            "publisher must own the engine id"
        );
        ensure!(
            !self.display_name.trim().is_empty() && !self.version.trim().is_empty(),
            "name and version are required"
        );
        ensure!(
            matches!(
                self.install.method.as_str(),
                "external" | "local-binary" | "recipe"
            ),
            "expected external, local-binary or recipe install method"
        );
        if self.install.method == "recipe" {
            let url = reqwest::Url::parse(
                self.install
                    .repository
                    .as_deref()
                    .context("recipe requires repository")?,
            )?;
            ensure!(
                url.scheme() == "https"
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "recipe repository must be HTTPS"
            );
            ensure!(
                self.install.source_revision.is_some(),
                "recipe requires a pinned source revision"
            );
        } else {
            ensure!(
                self.install.repository.is_none(),
                "repository requires recipe install method"
            );
        }
        ensure!(
            !self.kinds.is_empty()
                && self
                    .kinds
                    .iter()
                    .all(|k| matches!(k.as_str(), "chat" | "embeddings"))
                && self.protocol.kind == "openai-chat",
            "expected chat or embeddings over openai-chat"
        );
        ensure!(
            self.secrets.is_empty(),
            "credential grants are unavailable for external engines"
        );
        ensure!(
            !self.capabilities.computer_use,
            "computer use requires a qualification report"
        );
        ensure!(
            !self.platforms.is_empty(),
            "at least one platform is required"
        );
        for p in &self.platforms {
            ensure!(
                matches!(p.os.as_str(), "macos" | "windows" | "linux")
                    && matches!(p.arch.as_str(), "aarch64" | "x86_64"),
                "unsupported platform {}/{}",
                p.os,
                p.arch
            );
        }
        if let Some(revision) = &self.install.source_revision {
            ensure!(
                revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected an immutable upstream commit"
            );
        }
        ensure!(
            !self.install.requires_checkout || self.install.source_revision.is_some(),
            "checkout needs a pinned upstream revision"
        );
        for (name, hash) in &self.install.assets {
            ensure!(
                name.len() <= 160
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                    && !name.starts_with('.')
                    && !name.ends_with('.'),
                "invalid package asset name"
            );
            crate::blob_store::validate_sha256(hash)?;
        }
        let launch = &self.launch;
        ensure!(
            launch.models_per_process == 1,
            "expected one model per process"
        );
        ensure!(
            launch.argv.first().is_some_and(|arg| arg == "{executable}"),
            "external launch argv must start with {executable}",
            executable = "{executable}"
        );
        ensure!(
            launch.argv.iter().any(|a| a.contains("{port}")),
            "launch must accept the daemon port"
        );
        ensure!(
            launch.health.path.starts_with('/')
                && !launch.health.path.starts_with("//")
                && !launch.health.path.contains(['\\', '\r', '\n', '#']),
            "invalid health path"
        );
        ensure!(
            (1..=3600).contains(&launch.health.ready_timeout_secs),
            "invalid readiness timeout"
        );
        for key in launch.env.keys() {
            ensure!(
                !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid environment name"
            );
        }
        for arg in launch.argv.iter().chain(launch.env.values()) {
            ensure!(!arg.contains('\0'), "NUL in launch template");
            if let Some(key) = arg
                .strip_prefix("{settings.")
                .and_then(|x| x.strip_suffix("...}"))
            {
                ensure!(
                    launch.argv.contains(arg)
                        && !launch.env.values().any(|v| v == arg)
                        && self
                            .settings
                            .property(key)
                            .is_some_and(|p| p.kind == "array"),
                    "argument spread requires a declared list"
                );
                continue;
            }
            render(arg, |name| {
                if let Some(key) = name.strip_prefix("settings.") {
                    return self
                        .settings
                        .property(key)
                        .filter(|p| p.kind != "array")
                        .map(|_| String::new());
                }
                matches!(
                    name,
                    "executable"
                        | "native_executable"
                        | "package_dir"
                        | "work_dir"
                        | "port"
                        | "model_path"
                        | "model_ref"
                        | "context_size"
                        | "threads"
                        | "batch_size"
                        | "gpu_layers"
                )
                .then(String::new)
            })?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalModel {
    pub model_ref: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallRequest {
    pub manifest: Manifest,
    #[serde(default)]
    pub executable: PathBuf,
    #[serde(default)]
    pub native_executable: Option<PathBuf>,
    #[serde(default)]
    pub assets: BTreeMap<String, String>,
    #[serde(default)]
    pub engine_dir: Option<PathBuf>,
    pub models: Vec<LocalModel>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Package {
    pub request: InstallRequest,
    pub executable_sha256: String,
    #[serde(default)]
    pub native_sha256: Option<String>,
    pub platform_index: usize,
}

impl Package {
    pub fn models(&self, data_dir: &Path) -> anyhow::Result<Vec<LocalModel>> {
        let mut models = self.request.models.clone();
        models.extend(catalog::downloaded(data_dir, self)?);
        Ok(models)
    }

    pub fn descriptor(&self, model: &LocalModel) -> ModelDescriptor {
        let manifest = &self.request.manifest;
        ModelDescriptor {
            operations: manifest.kinds.clone(),
            id: format!("ext:{}/{}", manifest.id, model.model_ref),
            name: model.model_ref.clone(),
            engine: manifest.id.clone(),
            capabilities: manifest.capabilities.clone(),
            size_bytes: None,
            read_only: true,
            library_label: Some(manifest.display_name.clone()),
        }
    }
}

pub fn file_hash(path: &Path) -> anyhow::Result<String> {
    ensure!(
        path.is_file(),
        "expected a regular file at {}",
        path.display()
    );
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
    }
    Ok(hex::encode(hash.finalize()))
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub package: Package,
    pub setup: Vec<setup::Command>,
    pub warning: &'static str,
    pub plan_hash: String,
}

fn registry_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("engines").join("extensions")
}

pub fn installed(data_dir: &Path, id: &str) -> anyhow::Result<Package> {
    validate_id(id)?;
    let bytes = std::fs::read(registry_dir(data_dir).join(format!("{id}.json")))
        .with_context(|| format!("engine {id} is not installed"))?;
    let package: Package = serde_json::from_slice(&bytes)?;
    ensure!(
        package.request.manifest.id == id,
        "engine registration id mismatch"
    );
    package.request.manifest.validate()?;
    Ok(package)
}

pub fn list(data_dir: &Path) -> anyhow::Result<Vec<Package>> {
    let entries = match std::fs::read_dir(registry_dir(data_dir)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut packages = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|s| s == "json")
            && let Some(id) = path.file_stem().and_then(|s| s.to_str())
        {
            match installed(data_dir, id) {
                Ok(p) => packages.push(p),
                Err(error) => tracing::warn!(%id,%error,"invalid engine registration"),
            }
        }
    }
    packages.sort_by(|a, b| a.request.manifest.id.cmp(&b.request.manifest.id));
    Ok(packages)
}

pub(super) fn verify_checkout(dir: &Path, revision: &str) -> anyhow::Result<()> {
    ensure!(
        dir.is_absolute() && dir.is_dir(),
        "expected an absolute engine checkout"
    );
    let git = |args: &[&str]| -> anyhow::Result<String> {
        let output = brazier_protocol::desktop::background_command("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()?;
        ensure!(output.status.success(), "unable to verify engine checkout");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    ensure!(
        git(&["rev-parse", "HEAD"])? == revision
            && git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty(),
        "engine checkout differs from its pinned revision"
    );
    Ok(())
}

pub fn plan(data_dir: &Path, mut request: InstallRequest) -> anyhow::Result<Plan> {
    request.manifest.validate()?;
    let matching = index::known(data_dir)?
        .into_iter()
        .find(|m| m.id == request.manifest.id);
    if let Some(listed) = &matching {
        ensure!(
            catalog::digest(listed)? == catalog::digest(&request.manifest)?,
            "this recipe id is reserved for its published manifest"
        );
    }
    let host = hardware::detect();
    let platform_index = request
        .manifest
        .platforms
        .iter()
        .position(|p| {
            p.os == host.os
                && p.arch == host.architecture
                && (p.accelerators.is_empty()
                    || host
                        .targets
                        .iter()
                        .any(|t| t.available && p.accelerators.iter().any(|a| a == t.id.as_str())))
        })
        .context("no compatible engine platform on this host")?;
    let managed = request.manifest.install.method == "recipe";
    let setup = if managed {
        setup::prepare(data_dir, &mut request, platform_index)?
    } else {
        Vec::new()
    };
    let id = &request.manifest.id;
    ensure!(
        request.executable.is_absolute(),
        "expected absolute executable path"
    );
    // Preserve a virtual environment interpreter's invocation path.
    if !managed && request.manifest.install.requires_checkout {
        let directory = request
            .engine_dir
            .as_deref()
            .context("a pinned engine checkout is required")?;
        verify_checkout(
            directory,
            request
                .manifest
                .install
                .source_revision
                .as_deref()
                .context("missing revision")?,
        )?;
    }
    if !managed && let Some(dir) = &request.engine_dir {
        ensure!(
            dir.is_absolute() && dir.is_dir(),
            "expected an absolute engine checkout directory"
        );
        request.engine_dir = Some(dir.canonicalize()?);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            request.manifest.install.method == "local-binary"
                || managed
                || request.executable.metadata()?.permissions().mode() & 0o111 != 0,
            "file is not executable"
        );
    }
    let bundled_adapter = include_str!("../../../../engine-extensions/strata/serve.py");
    let bundled_hash = catalog::digest_bytes(bundled_adapter.as_bytes());
    for (name, hash) in &request.manifest.install.assets {
        if hash == &bundled_hash {
            request
                .assets
                .entry(name.clone())
                .or_insert_with(|| bundled_adapter.to_owned());
        }
        let src = request.assets.get(name).context("missing recipe asset")?;
        ensure!(
            catalog::digest_bytes(src.as_bytes()) == *hash,
            "package asset {name} differs from its pinned digest"
        );
    }
    ensure!(
        request.assets.len() == request.manifest.install.assets.len(),
        "unreviewed recipe asset"
    );
    if !managed
        && request
            .manifest
            .launch
            .argv
            .iter()
            .any(|a| a.contains("{native_executable}"))
    {
        ensure!(
            request
                .native_executable
                .as_ref()
                .is_some_and(|p| p.is_absolute() && p.is_file()),
            "an absolute native engine executable is required"
        );
    }
    let mut refs = std::collections::HashSet::new();
    for model in &mut request.models {
        crate::vllm::model_id(&model.model_ref)?;
        ensure!(
            refs.insert(model.model_ref.clone()),
            "duplicate model reference"
        );
        ensure!(
            model.path.is_absolute(),
            "expected absolute local weights path"
        );
        model.path = model.path.canonicalize()?;
    }
    let path = registry_dir(data_dir).join(format!("{id}.json"));
    let current = match std::fs::read(path) {
        Ok(bytes) => Some(hex::encode(Sha256::digest(bytes))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let executable_sha256 = if managed {
        String::new()
    } else {
        file_hash(&request.executable)?
    };
    if let Some(expected) = &request.manifest.platforms[platform_index].executable_sha256 {
        ensure!(
            &executable_sha256 == expected,
            "executable differs from the platform SHA-256"
        );
    }
    let package = Package {
        native_sha256: if managed {
            None
        } else {
            request
                .native_executable
                .as_deref()
                .map(file_hash)
                .transpose()?
        },
        executable_sha256,
        request,
        platform_index,
    };
    let plan_hash = hex::encode(Sha256::digest(serde_json::to_vec(&(&package, current))?));
    Ok(Plan {
        package,
        setup,
        plan_hash,
        warning: if matching.is_some() {
            "This recipe executes native code with access to your account and network."
        } else {
            "This unlisted engine executes native code with access to your account and network."
        },
    })
}

static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn confirm(
    data_dir: PathBuf,
    request: InstallRequest,
    hash: String,
) -> anyhow::Result<Package> {
    let _guard = WRITER.lock().await;
    let dir = data_dir.clone();
    let mut plan = tokio::task::spawn_blocking(move || plan(&dir, request)).await??;
    ensure!(
        plan.plan_hash == hash,
        "engine install plan changed; review it again"
    );
    let path = registry_dir(&data_dir).join(format!("{}.json", plan.package.request.manifest.id));
    ensure!(!path.try_exists()?, "engine already installed");
    setup::stage(&data_dir, &mut plan.package, &plan.setup).await?;
    local_binary::stage(&data_dir, &plan.package).await?;
    persistence::write_json(&path, &plan.package, "installed engine").await?;
    Ok(plan.package)
}

pub fn resolve(data_dir: &Path, model_id: &str) -> anyhow::Result<(Package, LocalModel)> {
    let (id, reference) = model_id
        .strip_prefix("ext:")
        .and_then(|s| s.split_once('/'))
        .context("expected ext:publisher.engine/model")?;
    let package = installed(data_dir, id)?;
    let model = package
        .models(data_dir)?
        .into_iter()
        .find(|m| m.model_ref == reference)
        .context("model is not registered with this engine")?;
    Ok((package, model))
}

/// Check the staged version against the real response decoder before publishing it.
pub async fn smoke(data_dir: &Path, package: &Package, model: &LocalModel) -> anyhow::Result<()> {
    let mut server = Server::start(data_dir, package, model, &Default::default(), None).await?;
    if !package.request.manifest.kinds.iter().any(|k| k == "chat") {
        let request = embeddings::Request {
            model: server.model_id.clone(),
            input: serde_json::json!("hello"),
            dimensions: None,
            encoding_format: None,
            user: None,
        };
        let result = embeddings::generate(
            &server.client,
            &server.base_url,
            &server.model_ref,
            &request,
        )
        .await;
        server.stop().await;
        return result.map(|_| ());
    }
    let body = serde_json::json!({"model":server.model_ref,"messages":[{"role":"user","content":"Say hello."}],"max_tokens":16,"stream":false});
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        crate::llama::chat_once(&server.client, &server.base_url, None, &body),
    )
    .await;
    server.stop().await;
    let response = response.context("engine smoke chat timed out")??;
    ensure!(
        ["content", "reasoning_content"]
            .iter()
            .any(|key| response["choices"][0]["message"][key]
                .as_str()
                .is_some_and(|s| !s.is_empty())),
        "smoke chat returned no content"
    );
    Ok(())
}

pub async fn upgrade(
    data_dir: PathBuf,
    request: InstallRequest,
    hash: String,
    model_ref: &str,
) -> anyhow::Result<Package> {
    let _guard = WRITER.lock().await;
    let dir = data_dir.clone();
    let mut reviewed = tokio::task::spawn_blocking(move || plan(&dir, request)).await??;
    ensure!(
        reviewed.plan_hash == hash,
        "upgrade plan changed; review it again"
    );
    let id = reviewed.package.request.manifest.id.clone();
    let previous = installed(&data_dir, &id)?;
    let model = reviewed
        .package
        .models(&data_dir)?
        .into_iter()
        .find(|m| m.model_ref == model_ref)
        .context("select a locally available model for the upgrade smoke test")?;
    setup::stage(&data_dir, &mut reviewed.package, &reviewed.setup).await?;
    local_binary::stage(&data_dir, &reviewed.package).await?;
    if let Err(error) = smoke(&data_dir, &reviewed.package, &model).await {
        local_binary::prune(&data_dir, &id).await;
        return Err(error);
    }
    let root = registry_dir(&data_dir);
    persistence::write_json(
        &root.join(format!("{id}.previous")),
        &previous,
        "previous engine",
    )
    .await?;
    persistence::write_json(
        &root.join(format!("{id}.json")),
        &reviewed.package,
        "current engine",
    )
    .await?;
    local_binary::prune(&data_dir, &id).await;
    Ok(reviewed.package)
}

pub async fn rollback(data_dir: &Path, id: &str) -> anyhow::Result<Package> {
    let _guard = WRITER.lock().await;
    installed(data_dir, id)?;
    let root = registry_dir(data_dir);
    let old_path = root.join(format!("{id}.previous"));
    let previous: Package = serde_json::from_slice(
        &tokio::fs::read(&old_path)
            .await
            .context("no previous engine version")?,
    )?;
    ensure!(
        previous.request.manifest.id == id,
        "invalid rollback record"
    );
    let bin = previous.launch_executable(data_dir);
    ensure!(
        tokio::task::spawn_blocking(move || file_hash(&bin)).await?? == previous.executable_sha256,
        "previous executable changed; restore it before rollback"
    );
    persistence::write_json(
        &root.join(format!("{id}.json")),
        &previous,
        "current engine",
    )
    .await?;
    tokio::fs::remove_file(old_path).await?;
    local_binary::prune(data_dir, id).await;
    Ok(previous)
}

pub async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    let _guard = WRITER.lock().await;
    validate_id(id)?;
    let root = registry_dir(data_dir);
    let previous = root.join(format!("{id}.previous"));
    if previous.try_exists()? {
        tokio::fs::remove_file(previous).await?;
    }
    settings::remove(data_dir, id).await?;
    tokio::fs::remove_file(root.join(format!("{id}.json"))).await?;
    local_binary::remove(data_dir, id).await?;
    setup::remove(data_dir, id).await
}

pub fn bundled() -> anyhow::Result<Vec<Manifest>> {
    [
        include_str!("../../../../engine-extensions/rapid-mlx/engine.json"),
        include_str!("../../../../engine-extensions/strata/engine.json"),
    ]
    .iter()
    .map(|source| {
        let m: Manifest = serde_json::from_str(source)?;
        m.validate()?;
        Ok(m)
    })
    .collect()
}
