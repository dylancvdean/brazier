//! Sandbox backends for agent tool execution.
//!
//! A backend wraps a command so it can only reach the session workspace and a
//! scratch directory. Three real backends ship: macOS Seatbelt
//! (`sandbox-exec`), Linux Bubblewrap (`bwrap`), and Windows AppContainer plus
//! a Job Object. When none is usable the backend reports itself as `none` with
//! `isolated: false`; the policy layer refuses to treat that as a sandbox, and
//! the UI shows the caveat verbatim. Nothing in this module may claim isolation
//! it did not apply.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

use anyhow::bail;
use brazier_protocol::agent_types::SandboxDescription;

/// Isolation profiles a session can run under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxProfile {
    /// Read the system, write only the workspace and scratch. No network.
    Workspace,
    /// `workspace` plus outbound network.
    WorkspaceNetwork,
    /// Read the workspace, write nothing.
    ReadOnly,
    /// Read-only plus network, for log and system inspection.
    Diagnostics,
}

impl SandboxProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::WorkspaceNetwork => "workspace-network",
            Self::ReadOnly => "read-only",
            Self::Diagnostics => "diagnostics",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "workspace" => Some(Self::Workspace),
            "workspace-network" => Some(Self::WorkspaceNetwork),
            "read-only" => Some(Self::ReadOnly),
            "diagnostics" => Some(Self::Diagnostics),
            _ => None,
        }
    }

    pub fn allows_network(self) -> bool {
        matches!(self, Self::WorkspaceNetwork | Self::Diagnostics)
    }

    pub fn allows_workspace_writes(self) -> bool {
        matches!(self, Self::Workspace | Self::WorkspaceNetwork)
    }
}

/// Which mechanism is available on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxBackendKind {
    /// macOS `sandbox-exec`.
    Seatbelt,
    /// Linux `bwrap`.
    Bubblewrap,
    /// Windows AppContainer plus a kill-on-close Job Object.
    AppContainer,
    /// No OS-level isolation available.
    None,
}

impl SandboxBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seatbelt => "seatbelt",
            Self::Bubblewrap => "bubblewrap",
            Self::AppContainer => "appcontainer",
            Self::None => "none",
        }
    }

    pub fn isolated(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// What the detected backend can enforce. Reported to the UI as-is.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SandboxBackendCapabilities {
    pub backend: String,
    pub isolated: bool,
    /// Whether this host can run programs under an OS-enforced sandbox. This
    /// is deliberately separate from the presence of the `sandbox-only`
    /// permission mode: direct, workspace-scoped file tools still work without
    /// a process sandbox, but command execution does not.
    pub sandboxed_execution: bool,
    pub filesystem_scoping: bool,
    pub network_isolation: bool,
    pub process_isolation: bool,
    pub profiles: Vec<String>,
    pub detail: String,
    /// Program that provides the isolation, when there is one.
    pub program: Option<String>,
}

/// A configured sandbox for one session.
#[derive(Debug, Clone)]
pub struct SandboxBackend {
    kind: SandboxBackendKind,
    program: Option<PathBuf>,
    detail: String,
    /// Whether `bwrap --unshare-net` can configure loopback on this host.
    /// Some CI images deny RTM_NEWADDR even when Bubblewrap itself is present.
    unshare_net: bool,
}

/// Everything a wrapped command needs to know about its jail.
#[derive(Debug, Clone)]
pub struct SandboxRequest<'a> {
    pub profile: SandboxProfile,
    /// Canonical workspace root on the host.
    pub workspace: &'a Path,
    /// Writable scratch directory (temp files, artifacts the tool produces).
    pub scratch: &'a Path,
    /// Working directory for the command; must be inside the workspace.
    pub cwd: &'a Path,
    /// Brazier data directory. Denied for reads/writes inside the jail so a
    /// custom `--data-dir` outside `$HOME` cannot leak the daemon DB or API key.
    pub data_dir: Option<&'a Path>,
}

/// A command ready to spawn, with isolation and environment already applied.
#[derive(Debug, Clone)]
pub struct WrappedCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub env: BTreeMap<String, String>,
    pub description: SandboxDescription,
    /// Directories the launcher must pin. Bubblewrap arguments use consecutive
    /// descriptor placeholders starting at 3; the launcher replaces them with
    /// the actual inherited descriptor numbers before spawning the command.
    /// Bubblewrap mounts those open descriptors directly, so a path rename
    /// cannot change the approved root.
    pub pinned_directories: Vec<PathBuf>,
}

/// Environment variable names that never reach a tool, matched
/// case-insensitively as substrings.
const SECRET_ENV_PATTERNS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "APIKEY",
    "API_KEY",
    "ACCESS_KEY",
    "PRIVATE_KEY",
    "SESSION_KEY",
    "AUTH",
    "COOKIE",
    "LICENSE_KEY",
];

/// Variables dropped by exact name even though they do not match a pattern.
const DENIED_ENV_NAMES: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SESSION_TOKEN",
    "AWS_PROFILE",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "NETRC",
    "NPM_CONFIG_REGISTRY",
    "PIP_INDEX_URL",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "DOCKER_CONFIG",
    "KUBECONFIG",
    "AZURE_CONFIG_DIR",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "DATABASE_URL",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
];

/// Paths under the user's home that a sandboxed command must not read.
/// Kept in one place so both backends deny the same set.
const SECRET_HOME_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".config/gh",
    ".config/gcloud",
    ".config/op",
    ".docker/config.json",
    ".cargo/credentials.toml",
    ".cargo/credentials",
    "Library/Keychains",
    "Library/Application Support/Brazier",
    "Library/Cookies",
    ".local/share/keyrings",
    ".mozilla",
    ".config/google-chrome",
];

impl SandboxBackend {
    /// Detect the best backend for this host.
    pub fn detect() -> Self {
        if cfg!(target_os = "macos") {
            let program = PathBuf::from("/usr/bin/sandbox-exec");
            if program.exists() {
                if !seatbelt_is_usable(&program) {
                    return Self::unavailable(
                        "macOS Seatbelt is present but cannot create a sandbox in this process. \
                         Agent shell commands will not be sandboxed.",
                    );
                }
                return Self {
                    kind: SandboxBackendKind::Seatbelt,
                    program: Some(program),
                    detail: "macOS Seatbelt confines writes to the workspace and blocks reads of \
                             credential paths."
                        .to_owned(),
                    unshare_net: true,
                };
            }
            return Self::unavailable(
                "macOS Seatbelt is unavailable: /usr/bin/sandbox-exec is missing.",
            );
        }
        if cfg!(target_os = "linux") {
            if let Some(program) = which("bwrap") {
                if !bubblewrap_supports_secure_fd_binds(&program) {
                    return Self::unavailable(
                        "Bubblewrap is installed but lacks secure pinned-directory mounts \
                         (`--bind-fd` and `--ro-bind-fd`). Upgrade to Bubblewrap 0.10 or newer, \
                         Bubblewrap 0.6.3, or a distribution build with the secure-FD backport.",
                    );
                }
                if !bubblewrap_is_usable(&program) {
                    return Self::unavailable(
                        "Bubblewrap is installed but the secure pinned-directory sandbox probe \
                         failed on this host. Agent shell commands will not be sandboxed.",
                    );
                }
                let unshare_net = bubblewrap_supports_unshare_net(&program);
                let detail = if unshare_net {
                    "Bubblewrap exposes system tools, scratch and the selected workspace."
                        .to_owned()
                } else {
                    "Bubblewrap limits host mounts, but \
                     network namespace isolation is unavailable on this host (loopback setup \
                     denied)."
                        .to_owned()
                };
                return Self {
                    kind: SandboxBackendKind::Bubblewrap,
                    program: Some(program),
                    detail,
                    unshare_net,
                };
            }
            return Self::unavailable(
                "No sandbox: install bubblewrap (`bwrap`) to isolate agent commands.",
            );
        }
        #[cfg(windows)]
        {
            if let Some(program) = crate::agent_sandbox_windows::usable_launcher() {
                return Self {
                    kind: SandboxBackendKind::AppContainer,
                    program: Some(program),
                    detail: "Windows AppContainer scopes filesystem and credential access; a \
                             kill-on-close Job Object contains the process tree. Network is \
                             denied unless the selected profile grants outbound Internet and \
                             private-network access."
                        .to_owned(),
                    unshare_net: true,
                };
            }
            Self::unavailable(
                "Windows AppContainer setup or the Brazier launcher probe failed. Agent shell \
                 commands will not be sandboxed.",
            )
        }
        #[cfg(not(windows))]
        Self::unavailable("No sandbox backend exists for this platform yet.")
    }

    pub(crate) fn unavailable(detail: &str) -> Self {
        Self {
            kind: SandboxBackendKind::None,
            program: None,
            detail: detail.to_owned(),
            unshare_net: false,
        }
    }

    pub fn kind(&self) -> SandboxBackendKind {
        self.kind
    }

    /// True when the backend applies real OS-level isolation.
    pub fn isolated(&self) -> bool {
        self.kind.isolated()
    }

    /// Whether this backend can enforce every restriction in `profile`.
    pub fn enforces(&self, profile: SandboxProfile) -> bool {
        let network_isolation = match self.kind {
            SandboxBackendKind::Seatbelt | SandboxBackendKind::AppContainer => true,
            SandboxBackendKind::Bubblewrap => self.unshare_net,
            SandboxBackendKind::None => false,
        };
        self.isolated() && (profile.allows_network() || network_isolation)
    }

    pub fn capabilities(&self) -> SandboxBackendCapabilities {
        SandboxBackendCapabilities {
            backend: self.kind.as_str().to_owned(),
            isolated: self.isolated(),
            sandboxed_execution: self.isolated(),
            filesystem_scoping: self.isolated(),
            network_isolation: match self.kind {
                SandboxBackendKind::Seatbelt => true,
                SandboxBackendKind::Bubblewrap => self.unshare_net,
                SandboxBackendKind::AppContainer => true,
                SandboxBackendKind::None => false,
            },
            process_isolation: matches!(
                self.kind,
                SandboxBackendKind::Bubblewrap | SandboxBackendKind::AppContainer
            ),
            profiles: [
                SandboxProfile::Workspace,
                SandboxProfile::WorkspaceNetwork,
                SandboxProfile::ReadOnly,
                SandboxProfile::Diagnostics,
            ]
            .into_iter()
            .filter(|profile| self.enforces(*profile))
            .map(|profile| profile.as_str().to_owned())
            .collect(),
            detail: self.detail.clone(),
            program: self.program.as_ref().map(|path| path.display().to_string()),
        }
    }

    /// Describe what a sandboxed call would get, without running anything.
    pub fn describe(
        &self,
        profile: SandboxProfile,
        workspace: Option<&Path>,
    ) -> SandboxDescription {
        SandboxDescription {
            backend: self.kind.as_str().to_owned(),
            profile: profile.as_str().to_owned(),
            isolated: self.isolated(),
            network: self.isolated() && profile.allows_network(),
            workspace_path: workspace.map(|path| path.display().to_string()),
            detail: self.detail.clone(),
        }
    }

    /// Describe a host (unsandboxed) call. Never claims isolation.
    pub fn describe_host(&self, workspace: Option<&Path>) -> SandboxDescription {
        SandboxDescription {
            backend: "none".to_owned(),
            profile: "host".to_owned(),
            isolated: false,
            network: true,
            workspace_path: workspace.map(|path| path.display().to_string()),
            detail: "Host execution: no sandbox, full user privileges.".to_owned(),
        }
    }

    /// Wrap a command for sandboxed execution.
    pub fn wrap(
        &self,
        request: &SandboxRequest<'_>,
        program: &str,
        args: &[String],
        extra_env: &BTreeMap<String, String>,
    ) -> anyhow::Result<WrappedCommand> {
        if !self.enforces(request.profile) {
            bail!(
                "{} cannot enforce the requested {} profile",
                self.detail,
                request.profile.as_str()
            );
        }
        let env = filtered_env(extra_env, request)?;
        let description = self.describe(request.profile, Some(request.workspace));
        match (self.kind, self.program.as_ref()) {
            (SandboxBackendKind::Seatbelt, Some(sandbox_exec)) => {
                let mut env = env;
                // Seatbelt denies `$HOME`, so git would fail with EPERM on
                // `~/.gitconfig`. Bubblewrap hides it the same way, where git
                // simply sees no global config.
                env.insert("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned());
                let mut wrapped: Vec<OsString> = vec![
                    OsString::from("-p"),
                    OsString::from(seatbelt_profile(request)),
                    OsString::from(program),
                ];
                wrapped.extend(args.iter().map(OsString::from));
                Ok(WrappedCommand {
                    program: sandbox_exec.clone().into_os_string(),
                    args: wrapped,
                    env,
                    description,
                    pinned_directories: Vec::new(),
                })
            }
            (SandboxBackendKind::Bubblewrap, Some(bwrap)) => {
                let mut env = env;
                validate_bubblewrap_roots(request)?;
                let cwd = sandbox_workspace_path(request);
                env.insert("HOME".into(), "/tmp/brazier-scratch".into());
                env.insert(
                    "PATH".into(),
                    "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into(),
                );
                env.insert("PWD".to_owned(), cwd.display().to_string());
                env.insert(
                    "XDG_CONFIG_HOME".to_owned(),
                    "/tmp/brazier-scratch/config".to_owned(),
                );
                env.insert("TMPDIR".to_owned(), "/tmp/brazier-scratch".to_owned());
                env.insert("TEMP".to_owned(), "/tmp/brazier-scratch".to_owned());
                env.insert("TMP".to_owned(), "/tmp/brazier-scratch".to_owned());
                let git = linked_git_directories(request.workspace, request.data_dir);
                let mut wrapped: Vec<OsString> =
                    bubblewrap_args_with_git(request, self.unshare_net, &git)
                        .into_iter()
                        .map(OsString::from)
                        .collect();
                wrapped.push(OsString::from("--"));
                wrapped.push(OsString::from(program));
                wrapped.extend(args.iter().map(OsString::from));
                Ok(WrappedCommand {
                    program: bwrap.clone().into_os_string(),
                    args: wrapped,
                    env,
                    description,
                    pinned_directories: [
                        request.workspace.to_path_buf(),
                        request.scratch.to_path_buf(),
                    ]
                    .into_iter()
                    .chain(git)
                    .collect(),
                })
            }
            #[cfg(windows)]
            (SandboxBackendKind::AppContainer, Some(launcher)) => Ok(WrappedCommand {
                program: launcher.clone().into_os_string(),
                args: crate::agent_sandbox_windows::launcher_args(request, program, args),
                env,
                description,
                pinned_directories: Vec::new(),
            }),
            _ => bail!("{}", self.detail),
        }
    }

    /// Build a host command: no isolation, but still a filtered environment.
    pub fn wrap_host(
        &self,
        request: &SandboxRequest<'_>,
        program: &str,
        args: &[String],
        extra_env: &BTreeMap<String, String>,
    ) -> anyhow::Result<WrappedCommand> {
        Ok(WrappedCommand {
            program: OsString::from(program),
            args: args.iter().map(OsString::from).collect(),
            env: filtered_env(extra_env, request)?,
            description: self.describe_host(Some(request.workspace)),
            pinned_directories: Vec::new(),
        })
    }
}

/// Handle the daemon's private Windows AppContainer launcher mode before its
/// normal CLI is parsed. Non-Windows callers can never enter this mode.
#[cfg(windows)]
pub fn maybe_run_windows_helper() -> Option<i32> {
    crate::agent_sandbox_windows::maybe_run_helper()
}

/// Look up an executable on `PATH`.
fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
}

/// Host toolchain directories missing from a Finder-launched app's minimal
/// PATH. On macOS this uses the active developer directory (the same
/// `/var/db/xcode_select_link` that `xcode-select` manages) and prefers its
/// real toolchain binaries over `/usr/bin`'s xcrun shims.
pub(crate) fn toolchain_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let developer = std::fs::read_link("/var/db/xcode_select_link")
            .ok()
            .filter(|path| path.is_dir())
            .or_else(|| {
                [
                    PathBuf::from("/Applications/Xcode.app/Contents/Developer"),
                    PathBuf::from("/Library/Developer/CommandLineTools"),
                ]
                .into_iter()
                .find(|path| path.is_dir())
            });
        if let Some(developer) = developer {
            for relative in ["Toolchains/XcodeDefault.xctoolchain/usr/bin", "usr/bin"] {
                let path = developer.join(relative);
                if path.is_dir() {
                    paths.push(path);
                }
            }
        }
    }
    if let Some(home) = home_directory() {
        for relative in [".cargo/bin", ".local/bin"] {
            let path = home.join(relative);
            if path.is_dir() {
                paths.push(path);
            }
        }
    }
    paths
}

/// Build the child environment: inherit, drop secrets, then apply the caller's
/// explicit additions. The secret filter also rejects names supplied via
/// `extra`: callers cannot smuggle credentials past [`is_secret_env`] or the
/// daemon-private `BRAZIER_` prefix.
pub fn filtered_env(
    extra: &BTreeMap<String, String>,
    request: &SandboxRequest<'_>,
) -> anyhow::Result<BTreeMap<String, String>> {
    filtered_env_from(std::env::vars_os(), extra, request)
}

fn filtered_env_from(
    inherited: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    extra: &BTreeMap<String, String>,
    request: &SandboxRequest<'_>,
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for (key, value) in inherited {
        // The launcher accepts Unicode. An unrelated non-Unicode host variable
        // must not panic the daemon or be lossily mapped to a different key.
        let (Ok(key), Ok(value)) = (key.into_string(), value.into_string()) else {
            continue;
        };
        #[cfg(windows)]
        let key = if key.eq_ignore_ascii_case("PATH") {
            "PATH".into()
        } else {
            key
        };
        if is_secret_env(&key) {
            continue;
        }
        // Daemon-private configuration, including its bearer token.
        if key.to_ascii_uppercase().starts_with("BRAZIER_") {
            continue;
        }
        env.insert(key, value);
    }
    // Finder-launched apps start with a minimal PATH. Prepend the user's
    // toolchains (including direct Apple toolchain paths so `/usr/bin/git` and
    // `cc` shims do not need xcrun's host cache) while keeping the inherited
    // PATH underneath.
    let current: Vec<PathBuf> = env
        .get("PATH")
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    let mut paths: Vec<PathBuf> = toolchain_paths()
        .into_iter()
        .filter(|path| !current.contains(path))
        .collect();
    if !paths.is_empty() {
        paths.extend(current);
        if let Ok(joined) = std::env::join_paths(paths) {
            env.insert("PATH".to_owned(), joined.to_string_lossy().into_owned());
        }
    }
    env.insert("PWD".to_owned(), request.cwd.display().to_string());
    // Match Bubblewrap's hidden `$HOME`: keep global tool config out of the
    // jail so Cargo/libgit2 does not probe `$HOME/.config/git` and fail on a
    // denied read. Repo-local config and `.git/info/exclude` still work.
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        request.scratch.join("config").display().to_string(),
    );
    env.insert("TMPDIR".to_owned(), request.scratch.display().to_string());
    env.insert("TEMP".to_owned(), request.scratch.display().to_string());
    env.insert("TMP".to_owned(), request.scratch.display().to_string());
    // Interactive pagers and editors hang a captured pipe forever.
    env.insert("PAGER".to_owned(), "cat".to_owned());
    env.insert("GIT_PAGER".to_owned(), "cat".to_owned());
    env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    env.insert("CI".to_owned(), "1".to_owned());
    env.insert("TERM".to_owned(), "dumb".to_owned());
    env.insert("BRAZIER_AGENT".to_owned(), "1".to_owned());
    for (key, value) in extra {
        #[cfg(windows)]
        if matches!(
            key.to_ascii_uppercase().as_str(),
            "HOME" | "USERPROFILE" | "SYSTEMROOT" | "WINDIR" | "APPDATA" | "LOCALAPPDATA"
        ) {
            bail!("cannot override launcher environment {key}");
        }
        if key.to_ascii_uppercase().starts_with("BRAZIER_") || is_secret_env(key) {
            bail!("refusing to inject secret-looking env var `{key}`");
        }
        env.insert(key.clone(), value.clone());
    }
    Ok(env)
}

/// True when a variable name looks like it carries a credential.
pub fn is_secret_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if DENIED_ENV_NAMES.iter().any(|denied| *denied == upper) {
        return true;
    }
    SECRET_ENV_PATTERNS
        .iter()
        .any(|pattern| upper.contains(pattern))
}

pub(crate) fn home_directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// Absolute paths a sandboxed command must not read.
///
/// Both the literal and the canonical form of each path are returned when they
/// differ, so a comparison against either spelling matches. On macOS the same
/// directory is reachable as `/var/...` and `/private/var/...`; missing the
/// second form would leave a hole.
pub fn secret_paths(data_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    push_with_canonical(&mut paths, home_secret_paths());
    if let Some(data_dir) = data_dir {
        push_with_canonical(&mut paths, [data_dir.to_path_buf()]);
    }
    paths
}

/// Entries of the daemon data directory that hold credentials or the
/// daemon's own database. The rest of the directory may be read like any other
/// host path; none of it may be written.
const SECRET_DATA_PATHS: &[&str] = &[
    "brazier.sqlite",
    "brazier.sqlite-wal",
    "brazier.sqlite-shm",
    "huggingface",
    "remote",
    "mcp-servers.json",
    brazier_protocol::desktop::MCP_CREDENTIALS_FILE,
];

/// Paths agent file tools must never read or write: home credential stores and
/// the credential entries of the daemon data directory. Writes to the rest of
/// the data directory are refused separately.
pub fn credential_paths(data_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    push_with_canonical(&mut paths, home_secret_paths());
    if let Some(data_dir) = data_dir {
        push_with_canonical(
            &mut paths,
            SECRET_DATA_PATHS
                .iter()
                .map(|relative| data_dir.join(relative)),
        );
    }
    paths
}

/// The data directory in both spellings, for write refusals.
pub fn data_dir_paths(data_dir: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    push_with_canonical(&mut paths, [data_dir.to_path_buf()]);
    paths
}

fn home_secret_paths() -> Vec<PathBuf> {
    let homes = home_directory().into_iter();
    #[cfg(windows)]
    let homes = homes.chain(
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute()),
    );
    homes
        .flat_map(|home| {
            SECRET_HOME_PATHS
                .iter()
                .map(move |relative| home.join(relative))
        })
        .collect()
}

fn push_with_canonical(paths: &mut Vec<PathBuf>, entries: impl IntoIterator<Item = PathBuf>) {
    for path in entries {
        if let Ok(canonical) = std::fs::canonicalize(&path)
            && canonical != path
        {
            paths.push(canonical);
        }
        paths.push(path);
    }
}

/// Git directory outside the workspace that a linked worktree checkout
/// (`git worktree add`) needs to read: the source repository's common dir,
/// which holds the worktree's private `worktrees/<id>` dir. Empty for
/// ordinary checkouts.
///
/// The workspace's `.git` file is agent-writable, so it is only trusted when
/// the private git dir it names lies outside the workspace, links back to this
/// checkout, and sits directly in `<common dir>/worktrees`. Nothing is granted
/// when either directory overlaps a protected path, which includes the
/// agent-writable scratch directory.
pub(crate) fn linked_git_directories(workspace: &Path, data_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some((git_dir, common_dir)) = resolve_linked_git_directories(workspace) else {
        return Vec::new();
    };
    let protected = secret_paths(data_dir);
    let overlaps_protected = |directory: &Path| {
        protected
            .iter()
            .any(|secret| directory.starts_with(secret) || secret.starts_with(directory))
    };
    if overlaps_protected(&git_dir) || overlaps_protected(&common_dir) {
        return Vec::new();
    }
    vec![common_dir]
}

fn resolve_linked_git_directories(workspace: &Path) -> Option<(PathBuf, PathBuf)> {
    let workspace = std::fs::canonicalize(workspace).ok()?;
    let dot_git = workspace.join(".git");
    let pointer = read_small_file(&dot_git)?;
    let git_dir = pointer.lines().next()?.strip_prefix("gitdir:")?.trim();
    let git_dir = std::fs::canonicalize(workspace.join(git_dir)).ok()?;
    if git_dir.starts_with(&workspace) {
        return None;
    }
    let back_reference = read_small_file(&git_dir.join("gitdir"))?;
    if std::fs::canonicalize(git_dir.join(back_reference.trim())).ok()? != dot_git {
        return None;
    }
    let common_dir = read_small_file(&git_dir.join("commondir"))?;
    let common_dir = std::fs::canonicalize(git_dir.join(common_dir.trim())).ok()?;
    if git_dir.parent()? != common_dir.join("worktrees")
        || common_dir.starts_with(&workspace)
        || workspace.starts_with(&common_dir)
    {
        return None;
    }
    Some((git_dir, common_dir))
}

/// Read a short regular file without following symlinks or blocking on a
/// FIFO. Git pointer files are one line; anything larger is not trusted.
fn read_small_file(path: &Path) -> Option<String> {
    use std::io::Read as _;

    const LIMIT: u64 = 4096;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    let mut contents = String::new();
    file.take(LIMIT).read_to_string(&mut contents).ok()?;
    Some(contents)
}

/// The literal and canonical spellings of a path (`/var` vs `/private/var`).
#[cfg(target_os = "macos")]
fn path_spellings(path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![path.to_path_buf()];
    if let Some(parent) = path.parent()
        && let Ok(canonical) = std::fs::canonicalize(parent)
        && let Some(name) = path.file_name()
        && canonical.join(name) != path
    {
        paths.push(canonical.join(name));
    }
    paths
}

/// `confstr(_CS_DARWIN_USER_CACHE_DIR)`: the per-user `/var/folders/.../C/`.
#[cfg(target_os = "macos")]
fn darwin_user_cache_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;

    let mut buffer = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: the buffer is valid for `buffer.len()` bytes.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if length == 0 || length > buffer.len() {
        return None;
    }
    buffer.truncate(length - 1);
    Some(PathBuf::from(OsString::from_vec(buffer)))
}

/// Quote a path for a Seatbelt profile string literal.
fn sbpl_quote(path: &Path) -> String {
    let raw = path.display().to_string();
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// System locations compilers and package managers need. Deliberately excludes
/// `$HOME` — Bubblewrap hides the home directory with a tmpfs, and Seatbelt
/// must not be weaker by granting a global `(allow file-read*)`.
const SEATBELT_SYSTEM_READ_PATHS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/opt",
    "/Library",
    "/System",
    "/Applications",
    "/dev",
    "/etc",
    "/private/etc",
    "/private/var/db",
    "/var/db",
    "/private/tmp",
    "/tmp",
];

/// Toolchain caches that commonly live under `$HOME` but are not user documents.
/// Credential files inside these trees are still denied via [`secret_paths`].
pub(crate) const HOME_TOOLCHAIN_PATHS: &[&str] = &[
    ".cargo",
    ".rustup",
    ".local/bin",
    ".local/share/uv",
    ".cache/uv",
    ".cache/pip",
    ".cache/go-build",
    ".cache/typescript",
    ".npm",
    ".node",
    ".bun",
    ".local/share/pnpm",
    "Library/Caches/ort.pyke.io",
];

/// Mach services any sandboxed command may look up. Looking a service up
/// hands the command a channel to a daemon that acts outside the sandbox with
/// its own rights, so only services that ordinary command-line tools need are
/// listed. Not listed on purpose: LaunchServices (`launchservicesd`, `lsd.*`,
/// `coreservicesd`), which `open` uses to start apps outside the jail; Apple
/// Events (`osascript`); the pasteboard; the keychain (`SecurityServer`);
/// the window server; and TCC.
const SEATBELT_MACH_SERVICES: &[&str] = &[
    // User and group lookups (`getpwuid`, `getgrouplist`): `id`, `whoami`,
    // `~` expansion, Git's author default, Node's `os.userInfo()`.
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
    // The same lookups under their older names, still used by some binaries.
    "com.apple.system.DirectoryService.libinfo_v1",
    "com.apple.system.DirectoryService.membership_v1",
    // notify(3): libc uses it to learn that caches (time zone, directory
    // lookups) changed. It carries no data.
    "com.apple.system.notification_center",
    // Logging. os_log and ASL calls stall or print errors without these.
    "com.apple.system.logger",
    "com.apple.logd",
    "com.apple.logd.events",
    "com.apple.diagnosticd",
    // CoreFoundation preferences, which xcrun and many Apple tools read at
    // startup. cfprefsd checks the caller's profile itself, and
    // `(deny default)` denies `user-preference-write`, so `defaults write`
    // still fails.
    "com.apple.cfprefsd.daemon",
    "com.apple.cfprefsd.agent",
    // Creates and names the per-user temporary and cache directories
    // (`confstr(_CS_DARWIN_USER_TEMP_DIR)`), which clang and xcrun ask for.
    "com.apple.bsd.dirhelper",
    // File watchers: cargo-watch, Node's `fs.watch`, test runners in watch
    // mode. Events only; reading the files is still up to the profile.
    "com.apple.FSEvents",
];

/// Mach services only a profile with network access may look up. Without
/// them, name resolution and certificate checks fail, which is what an
/// offline profile wants: DNS through `mDNSResponder` would otherwise leave
/// the machine even under `(deny network*)`.
const SEATBELT_NETWORK_MACH_SERVICES: &[&str] = &[
    // DNS (`getaddrinfo`).
    "com.apple.mDNSResponder",
    "com.apple.dnssd.service",
    // TLS certificate trust and revocation checks (Security.framework, as
    // used by the system curl, Git over HTTPS, and Swift package fetches).
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.ocspd",
    // Proxy and resolver configuration.
    "com.apple.SystemConfiguration.configd",
    "com.apple.SystemConfiguration.DNSConfiguration",
    // Network path state, which libnetwork-based resolvers consult.
    "com.apple.networkd",
];

/// The profile's one `mach-lookup` rule, as an allow-list of global names.
fn seatbelt_mach_lookup(network: bool) -> String {
    let mut rule = String::from("(allow mach-lookup");
    let network_services = if network {
        SEATBELT_NETWORK_MACH_SERVICES
    } else {
        &[]
    };
    for service in SEATBELT_MACH_SERVICES.iter().chain(network_services) {
        rule.push_str(&format!("\n    (global-name \"{service}\")"));
    }
    rule.push_str(")\n");
    rule
}

/// Generate a Seatbelt profile.
///
/// Rule order is the whole security argument, because the last matching SBPL
/// rule wins:
///
/// 1. deny everything,
/// 2. allow reads of system paths, the workspace, scratch, and known toolchain
///    caches (not the rest of `$HOME`),
/// 3. deny credential paths, overriding those reads,
/// 4. allow writes to the workspace and the session scratch directory last, so
///    they survive step 3 — the scratch directory lives under Brazier's data
///    directory, which step 3 denies wholesale.
///
/// Nothing else on the filesystem is writable. `/tmp` deliberately is not:
/// `TMPDIR` already points at the scratch directory, so a tool that honours it
/// works, and one that hardcodes `/tmp` fails visibly instead of writing
/// outside the jail.
pub fn seatbelt_profile(request: &SandboxRequest<'_>) -> String {
    let mut profile = String::from("(version 1)\n(deny default)\n");
    profile.push_str("(allow process-fork)\n(allow process-exec)\n");
    profile.push_str("(allow signal)\n(allow sysctl-read)\n");
    profile.push_str(&seatbelt_mach_lookup(request.profile.allows_network()));
    profile.push_str("(allow ipc-posix-shm)\n");
    profile.push_str("(allow file-read-metadata)\n");
    // macOS `/bin/sh` reads the root directory itself during startup and
    // aborts (rather than returning an ordinary permission error) when that
    // single operation is denied. Grant only the root directory object, not a
    // recursive root subpath; content below it remains governed by the
    // explicit system, toolchain, workspace, and scratch rules.
    profile.push_str("(allow file-read-data (literal \"/\"))\n");
    for path in SEATBELT_SYSTEM_READ_PATHS {
        profile.push_str(&format!(
            "(allow file-read* (subpath {}))\n",
            sbpl_quote(Path::new(path))
        ));
    }
    profile.push_str(&format!(
        "(allow file-read* (subpath {}))\n",
        sbpl_quote(request.workspace)
    ));
    for directory in linked_git_directories(request.workspace, request.data_dir) {
        profile.push_str(&format!(
            "(allow file-read* (subpath {}))\n",
            sbpl_quote(&directory)
        ));
    }
    if let Some(home) = home_directory() {
        for relative in HOME_TOOLCHAIN_PATHS {
            profile.push_str(&format!(
                "(allow file-read* (subpath {}))\n",
                sbpl_quote(&home.join(relative))
            ));
        }
    }
    // `/usr/bin/git` and other Xcode shims resolve through xcrun's per-user
    // cache. Read-only: a writable cache could redirect host tool lookups.
    #[cfg(target_os = "macos")]
    if let Some(cache) = darwin_user_cache_dir() {
        for path in path_spellings(&cache.join("xcrun_db")) {
            profile.push_str(&format!(
                "(allow file-read* (literal {}))\n",
                sbpl_quote(&path)
            ));
        }
    }
    // /dev is needed for null, tty, and random; it holds no user content.
    profile.push_str("(allow file-write* (subpath \"/dev\"))\n");
    profile.push_str("(allow file-ioctl (subpath \"/dev\"))\n");

    if request.profile.allows_network() {
        profile.push_str("(allow network-outbound)\n(allow network-bind)\n");
        profile.push_str("(allow system-socket)\n");
    } else {
        profile.push_str("(deny network*)\n");
    }

    // Credential denials come after the read allowances they override.
    for secret in secret_paths(request.data_dir) {
        profile.push_str(&format!(
            "(deny file-read* file-write* (subpath {}))\n",
            sbpl_quote(&secret)
        ));
    }

    // Writable paths come last so no earlier denial can shadow them.
    if request.profile.allows_workspace_writes() {
        profile.push_str(&format!(
            "(allow file-write* (subpath {}))\n",
            sbpl_quote(request.workspace)
        ));
        // Except the parts of `.git` that name commands Git runs, which come
        // after the grant so they win. `.git` itself may not be removed or
        // replaced; files inside it (objects, refs, index) stay writable.
        // Seatbelt can deny paths that do not exist yet, so `commondir`
        // cannot be created either.
        if let Some(git) = workspace_git_directory(request.workspace) {
            // A `.git` link or `gitdir:` file may not be changed to name
            // another directory either.
            let dot_git = request.workspace.join(".git");
            if dot_git != git {
                profile.push_str(&format!(
                    "(deny file-write* (literal {}))\n",
                    sbpl_quote(&dot_git)
                ));
            }
            profile.push_str(&format!(
                "(deny file-write-create file-write-unlink (literal {}))\n",
                sbpl_quote(&git)
            ));
            for name in ["config", "commondir", "config.worktree"] {
                profile.push_str(&format!(
                    "(deny file-write* (literal {}))\n",
                    sbpl_quote(&git.join(name))
                ));
            }
            for name in ["hooks", "info"] {
                profile.push_str(&format!(
                    "(deny file-write* (subpath {}))\n",
                    sbpl_quote(&git.join(name))
                ));
            }
        }
    }
    profile.push_str(&format!(
        "(allow file-read* file-write* (subpath {}))\n",
        sbpl_quote(request.scratch)
    ));
    profile
}

fn cached_probe<F>(
    cache: &'static std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>>,
    binary: &Path,
    probe: F,
) -> bool
where
    F: FnOnce(&Path) -> bool,
{
    let map = cache.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(guard) = map.lock()
        && let Some(&result) = guard.get(binary)
    {
        return result;
    }
    let result = probe(binary);
    if let Ok(mut guard) = map.lock() {
        guard.insert(binary.to_path_buf(), result);
    }
    result
}

/// Secure workspace pinning requires Bubblewrap's native descriptor mount
/// options. Older versions close or reuse inherited descriptors while
/// resolving `/proc/self/fd/*`, which can mount the wrong directory or make
/// every command fail after the startup probe claimed the backend was usable.
fn bubblewrap_supports_secure_fd_binds(bwrap: &Path) -> bool {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>> =
        std::sync::OnceLock::new();
    cached_probe(&CACHE, bwrap, |bwrap| {
        let Ok(output) = std::process::Command::new(bwrap).arg("--help").output() else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        [stdout.as_ref(), stderr.as_ref()]
            .iter()
            .any(|help| bubblewrap_help_supports_secure_fd_binds(help))
    })
}

fn bubblewrap_help_supports_secure_fd_binds(help: &str) -> bool {
    help.contains("--bind-fd") && help.contains("--ro-bind-fd")
}

/// Exercise the same open-directory mount primitive used for real commands.
/// Merely checking `--help` would let a broken or policy-blocked installation
/// advertise isolation it cannot actually apply.
#[cfg(unix)]
fn bubblewrap_fd_probe(bwrap: &Path, extra: &[&str]) -> bool {
    use std::os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::process::CommandExt as _,
    };

    let Ok(directory) = std::fs::File::open("/usr/bin") else {
        return false;
    };
    // Use the real high descriptor in the Bubblewrap argument rather than
    // remapping it onto fd 3, where it can collide with child-process plumbing.
    // Keep it close-on-exec until this specific child is ready to exec so a
    // concurrently spawned child cannot inherit the directory.
    let descriptor = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 64) };
    if descriptor < 0 {
        return false;
    }
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };

    let mut command = std::process::Command::new(bwrap);
    command
        .arg("--die-with-parent")
        .args(extra)
        .args(runtime_mounts(false))
        .args([
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/tmp/brazier-fd-probe",
            "--ro-bind-fd",
        ])
        .arg(descriptor.as_raw_fd().to_string())
        .args(["/tmp/brazier-fd-probe", "--", "/usr/bin/true"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(descriptor.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn bubblewrap_fd_probe(_bwrap: &Path, _extra: &[&str]) -> bool {
    false
}

/// Probe whether this process can create a nested Seatbelt sandbox. Merely
/// finding `sandbox-exec` is not sufficient: packaged hosts, CI runners, and
/// other parent sandboxes can deny profile creation. In that case reporting an
/// isolated backend would make every command abort while the UI claimed the
/// sandbox was healthy.
fn seatbelt_is_usable(sandbox_exec: &Path) -> bool {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>> =
        std::sync::OnceLock::new();
    cached_probe(&CACHE, sandbox_exec, |sandbox_exec| {
        std::process::Command::new(sandbox_exec)
            .args([
                "-p",
                "(version 1)\n(deny default)\n(allow process*)\n(allow file-read*)\n",
                "/usr/bin/true",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    })
}

/// Probe whether Bubblewrap can enter a user namespace on this host at all.
fn bubblewrap_is_usable(bwrap: &Path) -> bool {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>> =
        std::sync::OnceLock::new();
    cached_probe(&CACHE, bwrap, |bwrap| bubblewrap_fd_probe(bwrap, &[]))
}

/// Probe whether Bubblewrap can create a network namespace on this host.
fn bubblewrap_supports_unshare_net(bwrap: &Path) -> bool {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>> =
        std::sync::OnceLock::new();
    cached_probe(&CACHE, bwrap, |bwrap| {
        bubblewrap_fd_probe(bwrap, &["--unshare-net"])
    })
}

// Start with Bubblewrap's empty filesystem. Keep the probe and launcher in
// sync so missing loaders or unusable mounts fail the capability check.
fn runtime_paths(network: bool) -> Vec<&'static str> {
    let mut paths = vec![
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/usr/bin",
        "/usr/sbin",
        "/usr/lib",
        "/usr/lib64",
        "/usr/libexec",
        "/usr/include",
        "/usr/share",
        "/usr/local/bin",
        "/usr/local/lib",
        "/usr/local/share",
        "/usr/local/include",
        "/etc/ld.so.cache",
        "/etc/alternatives",
        "/etc/localtime",
    ];
    if network {
        paths.extend([
            "/etc/hosts",
            "/etc/resolv.conf",
            "/etc/nsswitch.conf",
            "/etc/ssl/certs",
            "/etc/pki/tls/certs",
            // Arch and Fedora keep only links to these in the folders above.
            "/etc/ssl/cert.pem",
            "/etc/ca-certificates/extracted",
            "/etc/pki/ca-trust/extracted",
        ]);
    }
    paths
}

fn validate_bubblewrap_roots(request: &SandboxRequest<'_>) -> anyhow::Result<()> {
    use crate::agent_policy::canonical_ancestor;
    let canonical = |paths: Vec<PathBuf>| {
        paths
            .iter()
            .map(|p| canonical_ancestor(p))
            .collect::<Vec<_>>()
    };
    let protected = canonical(secret_paths(request.data_dir));
    let overlaps = |root: &Path, secrets: &[PathBuf]| {
        let root = canonical_ancestor(root);
        secrets
            .iter()
            .any(|secret| root.starts_with(secret) || secret.starts_with(&root))
    };
    anyhow::ensure!(
        !overlaps(request.workspace, &protected),
        "workspace overlaps protected data"
    );
    anyhow::ensure!(
        !overlaps(
            request.scratch,
            &canonical(credential_paths(request.data_dir))
        ),
        "scratch overlaps credentials"
    );
    for path in runtime_paths(request.profile.allows_network()) {
        anyhow::ensure!(
            !overlaps(Path::new(path), &protected),
            "runtime mount {path} overlaps protected data"
        );
    }
    Ok(())
}

fn runtime_mounts(network: bool) -> Vec<String> {
    runtime_paths(network)
        .into_iter()
        .flat_map(|path| ["--ro-bind-try", path, path])
        .map(String::from)
        .collect()
}

/// Generate Bubblewrap arguments. Workspaces are rejected when they overlap a
/// protected path, so their later bind cannot uncover a credential mask.
pub fn bubblewrap_args(request: &SandboxRequest<'_>, unshare_net: bool) -> Vec<String> {
    bubblewrap_args_with_git(
        request,
        unshare_net,
        &linked_git_directories(request.workspace, request.data_dir),
    )
}

fn bubblewrap_args_with_git(
    request: &SandboxRequest<'_>,
    unshare_net: bool,
    git: &[PathBuf],
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--unshare-pid".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        // `/run` contains user/session D-Bus, keyring, container, and desktop
        // control sockets. A read-only root bind does not make Unix sockets
        // harmless, so hide the entire runtime tree.
        "--tmpfs".into(),
        "/run".into(),
    ];

    args.extend(runtime_mounts(request.profile.allows_network()));

    // Bound at their real paths because the worktree's `.git` file names them
    // absolutely. Read-only: hooks and config there run on the host.
    for (index, directory) in git.iter().enumerate() {
        args.extend([
            "--ro-bind-fd".into(),
            (5 + index).to_string(),
            directory.display().to_string(),
        ]);
    }

    args.extend([
        "--dir".into(),
        "/tmp/brazier-workspace".into(),
        "--dir".into(),
        "/tmp/brazier-scratch".into(),
        "--bind-fd".into(),
        "4".into(),
        "/tmp/brazier-scratch".into(),
    ]);

    if request.profile.allows_workspace_writes() {
        args.push("--bind-fd".into());
    } else {
        args.push("--ro-bind-fd".into());
    }
    args.push("3".into());
    args.push("/tmp/brazier-workspace".into());

    if request.profile.allows_workspace_writes() {
        args.extend(git_metadata_binds(request.workspace));
    }

    if !request.profile.allows_network() && unshare_net {
        args.push("--unshare-net".into());
    }

    args.push("--chdir".into());
    args.push(sandbox_workspace_path(request).display().to_string());
    args
}

/// The Git directory of a checkout at the workspace root, when it is inside
/// the workspace: `.git` itself, or the directory a `.git` link or a
/// `gitdir:` file names. A linked worktree's is left out.
pub(crate) fn workspace_git_directory(workspace: &Path) -> Option<PathBuf> {
    use std::io::Read as _;

    let git = workspace.join(".git");
    let metadata = std::fs::symlink_metadata(&git).ok()?;
    if metadata.is_dir() {
        return Some(git);
    }
    let named = if metadata.file_type().is_symlink() {
        git
    } else if metadata.is_file() {
        let mut text = String::new();
        std::fs::File::open(&git)
            .ok()?
            .take(4096)
            .read_to_string(&mut text)
            .ok()?;
        workspace.join(text.lines().next()?.strip_prefix("gitdir:")?.trim())
    } else {
        return None;
    };
    let real = std::fs::canonicalize(named).ok()?;
    let root = std::fs::canonicalize(workspace).ok()?;
    let relative = real.strip_prefix(&root).ok()?;
    // A linked worktree's own directory, `<git>/worktrees/<name>`, holds a
    // commondir of right; it is left as it was.
    let linked_worktree = real
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "worktrees");
    (!relative.as_os_str().is_empty() && !linked_worktree && real.is_dir())
        .then(|| workspace.join(relative))
}

/// The parts of a checkout's Git directory that name commands Git runs:
/// config (filters, fsmonitor, sshCommand), hooks, info (attributes) and
/// commondir (which moves where config is read from), as paths relative to the
/// workspace. They are read-only in the sandbox, and the Git directory is
/// bound onto itself so it cannot be renamed and replaced; a `gitdir:` file
/// is read-only too. Objects, refs, the index and logs stay writable, so
/// commits work.
///
/// Only a Git directory inside the workspace is covered: a linked worktree's
/// metadata is outside the workspace and already read-only.
pub(crate) fn protected_git_metadata(workspace: &Path) -> Vec<(PathBuf, bool)> {
    let Some(git) = workspace_git_directory(workspace) else {
        return Vec::new();
    };
    let Ok(relative) = git.strip_prefix(workspace) else {
        return Vec::new();
    };
    let mut parts = vec![(relative.to_path_buf(), false)];
    // A link itself cannot be bound; the directory it names is.
    if std::fs::symlink_metadata(workspace.join(".git")).is_ok_and(|metadata| metadata.is_file()) {
        parts.push((PathBuf::from(".git"), true));
    }
    for (name, directory) in [
        ("config", false),
        ("hooks", true),
        ("info", true),
        ("commondir", false),
        ("config.worktree", false),
    ] {
        let path = git.join(name);
        // Git creates hooks and info itself; an empty one changes nothing and
        // gives the read-only bind a place to go.
        if directory && !path.exists() {
            let _ = std::fs::create_dir(&path);
        }
        // A symlink would make the bind follow it somewhere else.
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_symlink())
        {
            parts.push((relative.join(name), true));
        }
    }
    parts
}

fn git_metadata_binds(workspace: &Path) -> Vec<String> {
    let mut args = Vec::new();
    for (relative, read_only) in protected_git_metadata(workspace) {
        // The jailed side is always a Linux path, whatever this host is.
        let jailed = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .fold("/tmp/brazier-workspace".to_owned(), |path, part| {
                format!("{path}/{part}")
            });
        args.push(if read_only { "--ro-bind" } else { "--bind" }.into());
        args.push(workspace.join(&relative).display().to_string());
        args.push(jailed);
    }
    args
}

fn sandbox_workspace_path(request: &SandboxRequest<'_>) -> PathBuf {
    let root = PathBuf::from("/tmp/brazier-workspace");
    // The workspace is canonical, but a working directory the agent named can
    // reach it through a symlink (`/home` linked to another disk). Compared as
    // written it is not inside the workspace, and the command would quietly
    // run at the workspace root instead of where it was asked to.
    let relative = request
        .cwd
        .strip_prefix(request.workspace)
        .map(Path::to_path_buf)
        .ok()
        .or_else(|| {
            let cwd = std::fs::canonicalize(request.cwd).ok()?;
            cwd.strip_prefix(request.workspace)
                .ok()
                .map(Path::to_path_buf)
        });
    match relative {
        Some(relative) if !relative.as_os_str().is_empty() => root.join(relative),
        _ => root,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request<'a>(
        profile: SandboxProfile,
        workspace: &'a Path,
        scratch: &'a Path,
    ) -> SandboxRequest<'a> {
        request_with_data_dir(profile, workspace, scratch, None)
    }

    fn request_with_data_dir<'a>(
        profile: SandboxProfile,
        workspace: &'a Path,
        scratch: &'a Path,
        data_dir: Option<&'a Path>,
    ) -> SandboxRequest<'a> {
        SandboxRequest {
            profile,
            workspace,
            scratch,
            cwd: workspace,
            data_dir,
        }
    }

    #[test]
    fn sandbox_workspace_root_has_no_trailing_separator() {
        let request = request(
            SandboxProfile::Workspace,
            Path::new("/host/workspace"),
            Path::new("/host/scratch"),
        );

        assert_eq!(
            sandbox_workspace_path(&request).to_str(),
            Some("/tmp/brazier-workspace")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_working_directory_reached_through_a_symlink_keeps_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(dir.path()).unwrap().join("workspace");
        std::fs::create_dir_all(workspace.join("sub")).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&workspace, &link).unwrap();
        let cwd = link.join("sub");
        let mut request = request(SandboxProfile::Workspace, &workspace, &workspace);
        request.cwd = &cwd;
        assert_eq!(
            sandbox_workspace_path(&request),
            Path::new("/tmp/brazier-workspace/sub")
        );
    }

    /// A `.git` that is a link or a gitfile naming a directory inside the
    /// workspace gets the same protection as a `.git` directory.
    #[cfg(unix)]
    #[test]
    fn git_metadata_behind_a_link_or_gitfile_is_read_only_in_the_sandbox() {
        #[derive(Debug)]
        enum Kind {
            Link,
            Gitfile,
        }
        for kind in [Kind::Link, Kind::Gitfile] {
            let dir = tempfile::tempdir().unwrap();
            let workspace = std::fs::canonicalize(dir.path()).unwrap();
            let data = workspace.join(".gitdata");
            std::fs::create_dir_all(data.join("objects")).unwrap();
            std::fs::write(data.join("config"), "[core]\n").unwrap();
            match kind {
                Kind::Link => {
                    std::os::unix::fs::symlink(".gitdata", workspace.join(".git")).unwrap()
                }
                Kind::Gitfile => {
                    std::fs::write(workspace.join(".git"), "gitdir: .gitdata\n").unwrap()
                }
            }
            let scratch = workspace.join("scratch");
            let args = bubblewrap_args_with_git(
                &request(SandboxProfile::Workspace, &workspace, &scratch),
                true,
                &[],
            );
            let has = |kind: &str, host: &Path, jailed: &str| {
                args.windows(3).any(|window| {
                    window[0] == kind
                        && window[1] == host.display().to_string()
                        && window[2] == jailed
                })
            };
            assert!(
                has("--bind", &data, "/tmp/brazier-workspace/.gitdata"),
                "{kind:?}: {args:?}"
            );
            for name in ["config", "hooks", "info"] {
                assert!(
                    has(
                        "--ro-bind",
                        &data.join(name),
                        &format!("/tmp/brazier-workspace/.gitdata/{name}")
                    ),
                    "{kind:?} {name}: {args:?}"
                );
            }
            let profile =
                seatbelt_profile(&request(SandboxProfile::Workspace, &workspace, &scratch));
            assert!(
                profile.contains(&format!(
                    "(deny file-write* (literal {}))",
                    sbpl_quote(&data.join("config"))
                )),
                "{kind:?}: {profile}"
            );
        }
    }

    #[test]
    fn git_metadata_that_runs_commands_is_read_only_in_the_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(workspace.join(".git/objects")).unwrap();
        std::fs::write(workspace.join(".git/config"), "[core]\n").unwrap();
        let scratch = workspace.join("scratch");

        let args = bubblewrap_args_with_git(
            &request(SandboxProfile::Workspace, &workspace, &scratch),
            true,
            &[],
        );
        let has = |kind: &str, host: &Path, jailed: &str| {
            args.windows(3).any(|window| {
                window[0] == kind && window[1] == host.display().to_string() && window[2] == jailed
            })
        };
        let git = workspace.join(".git");
        assert!(has("--bind", &git, "/tmp/brazier-workspace/.git"));
        assert!(has(
            "--ro-bind",
            &git.join("config"),
            "/tmp/brazier-workspace/.git/config"
        ));
        assert!(has(
            "--ro-bind",
            &git.join("hooks"),
            "/tmp/brazier-workspace/.git/hooks"
        ));
        assert!(has(
            "--ro-bind",
            &git.join("info"),
            "/tmp/brazier-workspace/.git/info"
        ));
        // The read-only binds come after the workspace and .git binds they cover.
        let workspace_bind = args
            .iter()
            .position(|arg| arg == "/tmp/brazier-workspace")
            .unwrap();
        let config_bind = args
            .iter()
            .position(|arg| arg == "/tmp/brazier-workspace/.git/config")
            .unwrap();
        assert!(config_bind > workspace_bind);

        // A read-only session needs no extra binds.
        let read_only = bubblewrap_args_with_git(
            &request(SandboxProfile::ReadOnly, &workspace, &scratch),
            true,
            &[],
        );
        assert!(!read_only.iter().any(|arg| arg.ends_with("/.git/config")));

        let profile = seatbelt_profile(&request(SandboxProfile::Workspace, &workspace, &scratch));
        let grant = profile
            .find(&format!(
                "(allow file-write* (subpath {}))",
                sbpl_quote(&workspace)
            ))
            .unwrap();
        let deny = profile
            .find(&format!(
                "(deny file-write* (literal {}))",
                sbpl_quote(&git.join("config"))
            ))
            .expect("config is denied");
        assert!(
            deny > grant,
            "the denial must follow the workspace grant to win"
        );
        assert!(profile.contains(&format!(
            "(deny file-write* (literal {}))",
            sbpl_quote(&git.join("commondir"))
        )));
        assert!(profile.contains(&format!(
            "(deny file-write* (subpath {}))",
            sbpl_quote(&git.join("hooks"))
        )));
    }

    #[test]
    fn secret_env_names_are_rejected_case_insensitively() {
        assert!(is_secret_env("HF_TOKEN"));
        assert!(is_secret_env("hf_token"));
        assert!(is_secret_env("OPENAI_API_KEY"));
        assert!(is_secret_env("MY_SECRET_THING"));
        assert!(is_secret_env("SSH_AUTH_SOCK"));
        assert!(!is_secret_env("PATH"));
        assert!(!is_secret_env("HOME"));
        assert!(!is_secret_env("CARGO_HOME"));
    }

    #[test]
    fn bubblewrap_requires_both_secure_fd_bind_options() {
        assert!(bubblewrap_help_supports_secure_fd_binds(
            "--bind-fd FD DEST\n--ro-bind-fd FD DEST\n"
        ));
        assert!(!bubblewrap_help_supports_secure_fd_binds(
            "--bind SRC DEST\n--ro-bind SRC DEST\n"
        ));
        assert!(!bubblewrap_help_supports_secure_fd_binds(
            "--bind-fd FD DEST\n"
        ));
    }

    #[test]
    fn filtered_env_drops_secrets_and_daemon_config() {
        let workspace = std::env::temp_dir().join("ws");
        let scratch = std::env::temp_dir().join("scratch");
        let env = filtered_env_from(
            [
                ("BRAZIER_TEST_MARKER".into(), "1".into()),
                ("Brazier_Private".into(), "1".into()),
                ("TEST_ACCESS_KEY".into(), "shh".into()),
                ("AGENT_SANDBOX_PLAIN".into(), "fine".into()),
            ],
            &BTreeMap::new(),
            &request(SandboxProfile::Workspace, &workspace, &scratch),
        )
        .expect("plain env filters");
        assert!(!env.contains_key("BRAZIER_TEST_MARKER"));
        assert!(!env.contains_key("Brazier_Private"));
        assert!(!env.contains_key("TEST_ACCESS_KEY"));
        assert_eq!(
            env.get("AGENT_SANDBOX_PLAIN").map(String::as_str),
            Some("fine")
        );
        // Scratch replaces the host temp and config directories.
        assert_eq!(PathBuf::from(&env["TMPDIR"]), scratch);
        assert_eq!(
            PathBuf::from(&env["XDG_CONFIG_HOME"]),
            scratch.join("config")
        );
        assert_eq!(
            env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn explicit_env_cannot_override_the_secret_filter() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let mut extra = BTreeMap::new();
        extra.insert("GITHUB_TOKEN".to_owned(), "granted".to_owned());
        let err = filtered_env(
            &extra,
            &request(SandboxProfile::Workspace, &workspace, &scratch),
        )
        .expect_err("secret-looking extra env must be rejected");
        assert!(
            err.to_string().contains("GITHUB_TOKEN"),
            "error should name the offending key"
        );

        let mut brazier = BTreeMap::new();
        brazier.insert("BRAZIER_INTERNAL".to_owned(), "leak".to_owned());
        filtered_env(
            &brazier,
            &request(SandboxProfile::Workspace, &workspace, &scratch),
        )
        .expect_err("BRAZIER_-prefixed extra env must be rejected");

        let mut plain = BTreeMap::new();
        plain.insert("AGENT_TOOL_FLAG".to_owned(), "ok".to_owned());
        let env = filtered_env(
            &plain,
            &request(SandboxProfile::Workspace, &workspace, &scratch),
        )
        .expect("non-secret extra env is allowed");
        assert_eq!(env.get("AGENT_TOOL_FLAG").map(String::as_str), Some("ok"));
    }

    #[test]
    fn seatbelt_profile_denies_network_and_scopes_writes() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let profile = seatbelt_profile(&request(SandboxProfile::Workspace, &workspace, &scratch));
        assert!(profile.starts_with("(version 1)\n(deny default)"));
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(allow file-write* (subpath \"/tmp/ws\"))"));
        assert!(profile.contains("(allow file-read* (subpath \"/usr\"))"));
        assert!(profile.contains("(allow file-read-data (literal \"/\"))"));
        assert!(profile.contains("(allow file-read* (subpath \"/tmp/ws\"))"));
        // No blanket home read — only explicit system/toolchain/workspace paths.
        assert!(!profile.contains("(allow file-read*)\n"));
        // Credential denials must come after the read allowances they override.
        let read_usr = profile
            .find("(allow file-read* (subpath \"/usr\"))")
            .expect("system read rule");
        let deny_secret = profile
            .find("(deny file-read* file-write* (subpath")
            .unwrap_or(usize::MAX);
        assert!(deny_secret > read_usr, "secret denials must override reads");
    }

    /// Mach services are an allow-list: a blanket `mach-lookup` lets a
    /// command ask LaunchServices to open an app outside the jail or read
    /// the pasteboard, and lets an offline command resolve names.
    #[test]
    fn seatbelt_mach_lookups_are_an_allow_list_scoped_by_network() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let network_only = [
            "com.apple.mDNSResponder",
            "com.apple.dnssd.service",
            "com.apple.trustd",
            "com.apple.trustd.agent",
            "com.apple.ocspd",
            "com.apple.SystemConfiguration.configd",
            "com.apple.SystemConfiguration.DNSConfiguration",
        ];
        for profile in [
            SandboxProfile::Workspace,
            SandboxProfile::WorkspaceNetwork,
            SandboxProfile::ReadOnly,
            SandboxProfile::Diagnostics,
        ] {
            let text = seatbelt_profile(&request(profile, &workspace, &scratch));
            assert!(!text.contains("(allow mach-lookup)"), "{profile:?}: {text}");
            assert!(
                !text.lines().any(|line| line.trim() == "(allow mach*)"),
                "{profile:?}: {text}"
            );
            // Exactly one mach-lookup rule, and every name in it is global.
            assert_eq!(text.matches("mach-lookup").count(), 1, "{profile:?}");
            for name in [
                "com.apple.system.opendirectoryd.libinfo",
                "com.apple.cfprefsd.daemon",
                "com.apple.bsd.dirhelper",
            ] {
                assert!(
                    text.contains(&format!("(global-name \"{name}\")")),
                    "{profile:?} lacks {name}"
                );
            }
            for denied in [
                "launchservicesd",
                "com.apple.lsd",
                "coreservicesd",
                "pasteboard",
                "SecurityServer",
                "securityd",
                "windowserver",
                "tccd",
                "appleevents",
                "com.apple.xpc.launchd",
            ] {
                assert!(
                    !text.to_lowercase().contains(&denied.to_lowercase()),
                    "{profile:?} allows {denied}"
                );
            }
            for name in network_only {
                assert_eq!(
                    text.contains(&format!("(global-name \"{name}\")")),
                    profile.allows_network(),
                    "{profile:?}: {name}"
                );
            }
        }
    }

    #[test]
    fn read_only_profile_grants_no_workspace_writes() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let profile = seatbelt_profile(&request(SandboxProfile::ReadOnly, &workspace, &scratch));
        assert!(!profile.contains("(allow file-write* (subpath \"/tmp/ws\"))"));
        // Scratch stays writable so tools can still produce artifacts.
        assert!(profile.contains("(allow file-read* file-write* (subpath \"/tmp/scratch\"))"));
    }

    #[test]
    fn the_profile_grants_no_blanket_temp_writes() {
        // TMPDIR points at the session scratch directory, so a broad /tmp grant
        // would only widen the jail. A live test caught exactly that escape.
        let workspace = PathBuf::from("/ws");
        let scratch = PathBuf::from("/data/agent/scratch/s1");
        let profile = seatbelt_profile(&request(SandboxProfile::Workspace, &workspace, &scratch));
        assert!(!profile.contains("(allow file-write* (subpath \"/tmp\"))"));
        assert!(!profile.contains("(allow file-write* (subpath \"/private/tmp\"))"));
        assert!(!profile.contains("(subpath \"/private/var/folders\")"));
    }

    #[test]
    fn the_scratch_grant_survives_the_data_directory_denial() {
        // The scratch directory lives inside Brazier's data directory, which is
        // denied wholesale. Because the last matching SBPL rule wins, the grant
        // has to come after that denial or the sandbox cannot write its own
        // temporary files.
        let workspace = PathBuf::from("/ws");
        let scratch = PathBuf::from("/data/agent/scratch/s1");
        let data_dir = PathBuf::from("/data");
        let profile = seatbelt_profile(&request_with_data_dir(
            SandboxProfile::Workspace,
            &workspace,
            &scratch,
            Some(&data_dir),
        ));
        assert!(profile.contains("(deny file-read* file-write* (subpath \"/data\"))"));
        let last_deny = profile
            .rfind("(deny file-read* file-write* (subpath")
            .expect("credential denials present");
        let scratch_allow = profile
            .find("(allow file-read* file-write* (subpath \"/data/agent/scratch/s1\"))")
            .expect("scratch grant present");
        assert!(
            scratch_allow > last_deny,
            "the scratch grant must come after every denial"
        );
    }

    // Only the Unix backends grant linked git directories.
    #[cfg(unix)]
    fn git(cwd: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(cwd)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    #[cfg(unix)]
    fn linked_worktrees_expose_only_their_source_git_directory() {
        let root = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let source = root.join("source");
        let worktree = root.join("worktree");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q"]);
        git(&source, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(
            &source,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        );

        assert_eq!(
            linked_git_directories(&worktree, None),
            vec![source.join(".git")]
        );
        assert!(linked_git_directories(&source, None).is_empty());
        let args = bubblewrap_args(
            &request(SandboxProfile::Workspace, &worktree, &root.join("scratch")),
            true,
        );
        let git = source.join(".git").display().to_string();
        assert!(
            args.windows(3)
                .any(|w| w == ["--ro-bind-fd", "5", git.as_str()])
        );
        // Protected paths are never granted, even for a genuine worktree.
        assert!(linked_git_directories(&worktree, Some(&root)).is_empty());

        // An agent-rewritten `.git` cannot point the grant somewhere else.
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", elsewhere.display()),
        )
        .unwrap();
        assert!(linked_git_directories(&worktree, None).is_empty());
        std::fs::write(
            elsewhere.join("gitdir"),
            worktree.join(".git").display().to_string(),
        )
        .unwrap();
        std::fs::write(elsewhere.join("commondir"), "/").unwrap();
        // A common dir that does not hold the private git dir is never granted.
        assert!(linked_git_directories(&worktree, None).is_empty());
        // Nor is one named from a protected (agent-writable) location.
        let forged = root.join("data/agent/scratch/worktrees/x");
        std::fs::create_dir_all(&forged).unwrap();
        std::fs::write(
            forged.join("gitdir"),
            worktree.join(".git").display().to_string(),
        )
        .unwrap();
        std::fs::write(forged.join("commondir"), "../..").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", forged.display()),
        )
        .unwrap();
        let data_dir = root.join("data");
        assert_eq!(
            linked_git_directories(&worktree, None),
            vec![root.join("data/agent/scratch")]
        );
        assert!(linked_git_directories(&worktree, Some(&data_dir)).is_empty());
        std::fs::create_dir(worktree.join("forged")).unwrap();
        std::fs::write(worktree.join("forged/gitdir"), "../.git").unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: forged\n").unwrap();
        assert!(linked_git_directories(&worktree, None).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn bubblewrap_rejects_protected_mounts() {
        for data in ["/usr/share/brazier", "/tmp/ws/secrets"] {
            let req = request_with_data_dir(
                SandboxProfile::Workspace,
                Path::new("/tmp/ws"),
                Path::new("/tmp/scratch"),
                Some(Path::new(data)),
            );
            assert!(validate_bubblewrap_roots(&req).is_err());
        }
    }

    #[test]
    fn bubblewrap_hides_a_custom_data_dir_outside_home() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/var/lib/brazier/agent/scratch/s1");
        let data_dir = PathBuf::from("/var/lib/brazier");
        let args = bubblewrap_args(
            &request_with_data_dir(
                SandboxProfile::Workspace,
                &workspace,
                &scratch,
                Some(&data_dir),
            ),
            true,
        );
        let joined = args.join(" ");
        assert!(!joined.contains("/var/lib/brazier"));
        assert!(joined.contains("--bind-fd 4 /tmp/brazier-scratch"));
    }

    #[test]
    fn network_profile_allows_outbound() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let profile = seatbelt_profile(&request(
            SandboxProfile::WorkspaceNetwork,
            &workspace,
            &scratch,
        ));
        assert!(profile.contains("(allow network-outbound)"));
        assert!(!profile.contains("(deny network*)"));
    }

    #[test]
    fn bubblewrap_exposes_only_selected_runtime_and_workspace() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let args = bubblewrap_args(
            &request(SandboxProfile::Workspace, &workspace, &scratch),
            true,
        );
        let joined = args.join(" ");
        assert!(!joined.contains("--ro-bind / /"));
        assert!(joined.contains("--ro-bind-try /usr/bin /usr/bin"));
        assert!(!joined.contains("/etc/resolv.conf"));
        for mount in args
            .windows(3)
            .filter(|w| w[0] == "--ro-bind" || w[0] == "--ro-bind-try")
        {
            assert!(!matches!(
                mount[1].as_str(),
                "/" | "/etc" | "/home" | "/usr" | "/var" | "/run"
            ));
        }
        let online = bubblewrap_args(
            &request(SandboxProfile::WorkspaceNetwork, &workspace, &scratch),
            true,
        );
        assert!(online.iter().any(|arg| arg == "/etc/resolv.conf"));
        assert!(!online.iter().any(|arg| arg == "--unshare-net"));
        assert!(joined.contains("--unshare-net"));
        assert!(joined.contains("--bind-fd 3 /tmp/brazier-workspace"));
        assert!(joined.contains("--tmpfs /run"));
        let without_net = bubblewrap_args(
            &request(SandboxProfile::Workspace, &workspace, &scratch),
            false,
        )
        .join(" ");
        assert!(!without_net.contains("--unshare-net"));
    }

    #[test]
    fn read_only_bubblewrap_binds_workspace_read_only() {
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let args = bubblewrap_args(
            &request(SandboxProfile::ReadOnly, &workspace, &scratch),
            true,
        );
        let joined = args.join(" ");
        assert!(joined.contains("--ro-bind-fd 3 /tmp/brazier-workspace"));
    }

    #[test]
    fn an_unavailable_backend_never_claims_isolation() {
        let backend = SandboxBackend::unavailable("nothing here");
        assert!(!backend.isolated());
        let described = backend.describe(SandboxProfile::Workspace, None);
        assert_eq!(described.backend, "none");
        assert!(!described.isolated);
        let capabilities = backend.capabilities();
        assert!(!capabilities.sandboxed_execution);
        assert!(!capabilities.filesystem_scoping);
        assert!(!capabilities.network_isolation);
    }

    #[test]
    fn host_description_is_always_unisolated() {
        let backend = SandboxBackend::detect();
        let workspace = PathBuf::from("/tmp/ws");
        let described = backend.describe_host(Some(&workspace));
        assert!(!described.isolated);
        assert_eq!(described.profile, "host");
    }

    #[test]
    fn wrapping_without_a_backend_fails_closed() {
        let backend = SandboxBackend::unavailable("no backend");
        let workspace = PathBuf::from("/tmp/ws");
        let scratch = PathBuf::from("/tmp/scratch");
        let error = backend
            .wrap(
                &request(SandboxProfile::Workspace, &workspace, &scratch),
                "echo",
                &["hello".to_owned()],
                &BTreeMap::new(),
            )
            .expect_err("an unavailable sandbox must not run the command directly");
        assert!(error.to_string().contains("no backend"));
    }
}
