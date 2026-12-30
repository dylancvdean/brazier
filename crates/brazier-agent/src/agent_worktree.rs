//! Git worktree confinement for agent sessions.
//!
//! When enabled, the session's workspace is a task-branch worktree beside the
//! source repository so the agent can edit and run commands without dirtying
//! the user's current checkout. The worktree lives outside Brazier's data
//! directory (which cannot be an agent workspace) as a sibling folder:
//! `{repo_parent}/.brazier-worktrees/{repo_name}/{session_id}`.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{io::AsyncWriteExt, process::Command};
use uuid::Uuid;

mod writer;
pub use writer::{create_writer, is_git_root, merge_writer, writer_patch};

/// Metadata stored on the session under `runtime_metadata.worktree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// Original repository the user selected.
    pub source_path: String,
    /// Absolute path of the worktree checkout (the session workspace).
    pub path: String,
    /// Branch created for this session.
    pub branch: String,
    /// Git tree last copied into the source checkout, for repeatable incremental applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_applied_tree: Option<String>,
}

/// Cheap check for prompts, which are also composed synchronously. A linked
/// worktree has a gitfile. An empty .git directory can be a sandbox mount.
pub(crate) fn has_git_metadata(path: &Path) -> bool {
    path.ancestors().any(|dir| {
        let marker = dir.join(".git");
        marker.is_file() || marker.join("HEAD").is_file()
    })
}

/// True when `path` is inside a git working tree (primary checkout or worktree).
pub async fn is_git_repository(path: &Path) -> bool {
    let output = Command::new("git")
        .args(host_git_hardening())
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(path)
        .output()
        .await;
    match output {
        Ok(result) if result.status.success() => {
            String::from_utf8_lossy(&result.stdout).trim() == "true"
        }
        _ => has_git_metadata(path),
    }
}

/// Directory that will hold the worktree for this session.
pub fn worktree_path(source: &Path, session_id: &str) -> anyhow::Result<PathBuf> {
    validate_path_component(session_id, "session id")?;
    let parent = source
        .parent()
        .with_context(|| format!("{} has no parent directory", source.display()))?;
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("repo");
    Ok(parent
        .join(".brazier-worktrees")
        .join(name)
        .join(session_id))
}

fn validate_path_component(value: &str, label: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "{label} contains unsafe characters"
    );
    Ok(())
}

fn branch_name(session_id: &str, title: &str) -> String {
    let short = session_id.chars().take(8).collect::<String>();
    let slug = title
        .chars()
        .flat_map(char::to_lowercase)
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() {
        "task".to_owned()
    } else {
        slug.chars().take(40).collect()
    };
    format!("brazier/{slug}-{short}")
}

/// Keep canonical paths for filesystem operations and ownership checks. Git
/// for Windows turns a verbatim prefix into `//?/` when parsing a worktree
/// destination, so pass ordinary drive or UNC paths on the command line.
fn git_path_argument(path: &Path) -> anyhow::Result<String> {
    let text = path.to_str().context("non-UTF8 Git path")?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(prefix)) = path.components().next() {
            match prefix.kind() {
                Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _) => {
                    return Ok(crate::agent_sandbox_windows::win32_process_path(path)
                        .display()
                        .to_string());
                }
                Prefix::Verbatim(_) | Prefix::DeviceNS(_) => bail!("unsupported Git device path"),
                _ => {}
            }
        }
    }
    Ok(text.to_owned())
}

/// Git as Brazier runs it on the host, in a repository an agent can edit.
///
/// The repository's own config is not trusted here: an agent may have
/// written it (a repository it created, or one from before the sandbox kept
/// `.git/config` read-only), and Git runs commands that config names. Hooks,
/// fsmonitor, signing and submodule recursion are switched off, and every
/// filter driver the config defines is emptied, so no clean, smudge or
/// process filter runs. Snapshots then store files as they are on disk.
async fn host_git(cwd: &Path) -> anyhow::Result<Command> {
    // A checkout's own `.git` never has a commondir. One there was planted
    // (a background command can outlive the sandbox's cleanup) and would make
    // Git read config from another place.
    if let Some(git) = cwd
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|git| git.is_dir())
    {
        anyhow::ensure!(
            !git.join("commondir").exists(),
            "refusing to run git: {} has a commondir file, which would make Git read its \
             config from somewhere else. Remove it if you did not add it.",
            git.display()
        );
    }
    let mut command = Command::new("git");
    command.args(host_git_hardening()).current_dir(cwd);
    for name in filter_drivers(cwd).await? {
        for variable in ["clean", "smudge", "process"] {
            command.arg("-c").arg(format!("filter.{name}.{variable}="));
        }
        command
            .arg("-c")
            .arg(format!("filter.{name}.required=false"));
    }
    Ok(command)
}

fn host_git_hardening() -> Vec<String> {
    let mut args = crate::agent_git_config::hardening_args();
    for setting in [
        "commit.gpgSign=false",
        "tag.gpgSign=false",
        "log.showSignature=false",
        "diff.ignoreSubmodules=all",
        "status.submoduleSummary=false",
        "core.pager=cat",
    ] {
        args.push("-c".to_owned());
        args.push(setting.to_owned());
    }
    args
}

/// Names of the filter drivers Git would see in `cwd`, from every config file
/// and include. Reading config runs nothing.
async fn filter_drivers(cwd: &Path) -> anyhow::Result<Vec<String>> {
    let output = Command::new("git")
        .args(host_git_hardening())
        .args([
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|smudge|process)$",
        ])
        .current_dir(cwd)
        .output()
        .await
        .context("failed to read git filter drivers")?;
    // Exit status 1 means no matches.
    if !output.status.success() {
        anyhow::ensure!(
            output.status.code() == Some(1),
            "could not read git filter drivers: {}",
            git_stderr(&output)
        );
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some(name) = line
            .strip_prefix("filter.")
            .and_then(|rest| rest.rsplit_once('.'))
            .map(|(name, _)| name)
        else {
            continue;
        };
        // `-c` splits at the first `=`, so such a name could not be emptied.
        anyhow::ensure!(
            !name.contains('='),
            "refusing to run git: the filter driver `{name}` cannot be switched off"
        );
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

async fn git_output(cwd: &Path, args: &[&str]) -> anyhow::Result<std::process::Output> {
    let output = host_git(cwd)
        .await?
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .with_context(|| format!("failed to run git {}", args.join(" ")))?;
    Ok(output)
}

async fn git_output_with_env(
    cwd: &Path,
    args: &[&str],
    key: &str,
    value: &Path,
) -> anyhow::Result<std::process::Output> {
    host_git(cwd)
        .await?
        .args(args)
        .env(key, value)
        .current_dir(cwd)
        .output()
        .await
        .with_context(|| format!("failed to run git {}", args.join(" ")))
}

async fn git_with_input(
    cwd: &Path,
    args: &[&str],
    input: &[u8],
) -> anyhow::Result<std::process::Output> {
    let mut child = host_git(cwd)
        .await?
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to run git {}", args.join(" ")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).await.context("write git patch")?;
    }
    child
        .wait_with_output()
        .await
        .with_context(|| format!("wait for git {}", args.join(" ")))
}

fn git_stderr(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("git exited with status {}", output.status)
    }
}

/// True when `branch` already exists in `source` (local ref).
async fn local_branch_exists(source: &Path, branch: &str) -> anyhow::Result<bool> {
    let output = git_output(
        source,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .await?;
    Ok(output.status.success())
}

/// Create a new, task-named branch worktree for `session_id` rooted at `source`.
///
/// If this session previously had a worktree cleaned up, the task branch is kept
/// on purpose — re-confine reuses that branch instead of failing on `-b`.
pub async fn create_worktree(
    source: &Path,
    session_id: &str,
    title: &str,
) -> anyhow::Result<WorktreeInfo> {
    if !is_git_repository(source).await {
        bail!("{} is not a git repository", source.display());
    }
    let path = worktree_path(source, session_id)?;
    if path.exists() {
        bail!("worktree path {} already exists", path.display());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let branch = branch_name(session_id, title);
    let path_arg = git_path_argument(&path)?;
    let output = if local_branch_exists(source, &branch).await? {
        // Re-attach after unconfine/delete cleanup that preserved the branch.
        git_output(source, &["worktree", "add", &path_arg, &branch]).await?
    } else {
        git_output(
            source,
            &["worktree", "add", "-b", &branch, &path_arg, "HEAD"],
        )
        .await?
    };
    if !output.status.success() {
        bail!("could not create worktree: {}", git_stderr(&output));
    }
    let resolved = std::fs::canonicalize(&path)
        .with_context(|| format!("worktree at {} was not created", path.display()))?;
    let base_tree = git_output(source, &["rev-parse", "HEAD^{tree}"]).await?;
    if !base_tree.status.success() {
        bail!("could not identify source tree: {}", git_stderr(&base_tree));
    }
    Ok(WorktreeInfo {
        source_path: std::fs::canonicalize(source)
            .unwrap_or_else(|_| source.to_path_buf())
            .display()
            .to_string(),
        path: resolved.display().to_string(),
        branch,
        last_applied_tree: Some(String::from_utf8_lossy(&base_tree.stdout).trim().to_owned()),
    })
}

/// Materialize the worktree's current tracked and untracked files as a Git tree.
///
/// A temporary index keeps the user's real index untouched. Ignored files are
/// intentionally excluded: build products and dependency trees are not source.
async fn snapshot_tree(path: &Path) -> anyhow::Result<String> {
    Ok(snapshot_with_index(path).await?.0)
}

/// Files on disk and staged files can contain different versions of the same
/// path. Keep both tree IDs for cleanup checks without touching the real index.
async fn snapshot_with_index(path: &Path) -> anyhow::Result<(String, String)> {
    let index_path =
        std::env::temp_dir().join(format!("brazier-worktree-index-{}", Uuid::new_v4()));
    let result = async {
        // Seed from a copy of the actual index, including force-added ignored files.
        // Re-reading its tree drops cached stat information before scanning the disk.
        let real_index = git_output(
            path,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )
        .await?;
        anyhow::ensure!(real_index.status.success(), "{}", git_stderr(&real_index));
        let real_index = std::str::from_utf8(&real_index.stdout)?.trim_end_matches(['\r', '\n']);
        let seed = if Path::new(real_index).try_exists()? {
            std::fs::copy(real_index, &index_path)?;
            let staged =
                git_output_with_env(path, &["write-tree"], "GIT_INDEX_FILE", &index_path).await?;
            anyhow::ensure!(staged.status.success(), "{}", git_stderr(&staged));
            std::fs::remove_file(&index_path)?;
            String::from_utf8(staged.stdout)?.trim().to_owned()
        } else {
            "HEAD".to_owned()
        };
        let read =
            git_output_with_env(path, &["read-tree", &seed], "GIT_INDEX_FILE", &index_path).await?;
        if !read.status.success() {
            bail!("could not prepare worktree snapshot: {}", git_stderr(&read));
        }
        let add = git_output_with_env(path, &["add", "-A"], "GIT_INDEX_FILE", &index_path).await?;
        if !add.status.success() {
            bail!("could not snapshot worktree changes: {}", git_stderr(&add));
        }
        let tree =
            git_output_with_env(path, &["write-tree"], "GIT_INDEX_FILE", &index_path).await?;
        if !tree.status.success() {
            bail!("could not write worktree snapshot: {}", git_stderr(&tree));
        }
        Ok((
            String::from_utf8_lossy(&tree.stdout).trim().to_owned(),
            seed,
        ))
    }
    .await;
    let _ = std::fs::remove_file(index_path);
    result
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyWorktreeResult {
    pub worktree: WorktreeInfo,
    pub changed_paths: Vec<String>,
    pub already_up_to_date: bool,
}

/// The exact worktree and source versions presented for review. Values sent
/// back by a client are compared with fresh host data, never used as Git arguments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeRevision {
    pub worktree: WorktreeInfo,
    base: String,
    tree: String,
    source_head: String,
}

#[derive(Debug, Serialize)]
pub struct WorktreeReview {
    pub revision: WorktreeRevision,
    pub changed_paths: Vec<String>,
    pub source_clean: bool,
}

pub async fn review_worktree(info: &WorktreeInfo) -> anyhow::Result<WorktreeReview> {
    let (revision, source_clean) = pending_revision(info).await?;
    let changed_paths =
        changed_files(Path::new(&info.path), &revision.base, &revision.tree).await?;
    Ok(WorktreeReview {
        revision,
        changed_paths,
        source_clean,
    })
}

/// Apply the worktree delta to its source checkout without committing or staging it.
///
/// Repeated calls are incremental: `last_applied_tree` is advanced only after
/// the complete patch passes preflight and applies successfully.
pub async fn apply_to_source(info: &WorktreeInfo) -> anyhow::Result<ApplyWorktreeResult> {
    apply_reviewed_to_source(info, None).await
}

pub async fn apply_reviewed_to_source(
    info: &WorktreeInfo,
    reviewed: Option<&WorktreeRevision>,
) -> anyhow::Result<ApplyWorktreeResult> {
    let (revision, clean) = pending_revision(info).await?;
    anyhow::ensure!(
        clean,
        "source checkout must be clean before applying worktree changes"
    );
    anyhow::ensure!(
        reviewed.is_none_or(|wanted| wanted == &revision),
        "The task or source checkout changed. Refresh and review the files again."
    );
    apply_delta(info, &revision.base, revision.tree).await
}

async fn pending_revision(info: &WorktreeInfo) -> anyhow::Result<(WorktreeRevision, bool)> {
    let source = PathBuf::from(&info.source_path);
    let path = PathBuf::from(&info.path);
    validate_worktree_info(&source, &path, &info.branch)?;
    anyhow::ensure!(
        source.is_dir(),
        "source checkout {} is unavailable",
        source.display()
    );
    anyhow::ensure!(path.is_dir(), "worktree {} is unavailable", path.display());
    let source_status = git_output(
        &source,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )
    .await?;
    if !source_status.status.success() {
        bail!(
            "could not inspect source checkout: {}",
            git_stderr(&source_status)
        );
    }
    let source_clean = source_status.stdout.is_empty();
    let head = git_output(&source, &["rev-parse", "HEAD"]).await?;
    anyhow::ensure!(
        head.status.success(),
        "could not identify the source checkout: {}",
        git_stderr(&head)
    );
    let source_head = String::from_utf8_lossy(&head.stdout).trim().to_owned();

    let old_tree = match &info.last_applied_tree {
        Some(tree) => tree.clone(),
        None => {
            let merge_base = git_output(&source, &["merge-base", "HEAD", &info.branch]).await?;
            if !merge_base.status.success() {
                bail!(
                    "could not find the worktree base: {}",
                    git_stderr(&merge_base)
                );
            }
            let commit = String::from_utf8_lossy(&merge_base.stdout)
                .trim()
                .to_owned();
            let tree = git_output(&source, &["rev-parse", &format!("{commit}^{{tree}}")]).await?;
            if !tree.status.success() {
                bail!(
                    "could not identify the worktree base tree: {}",
                    git_stderr(&tree)
                );
            }
            String::from_utf8_lossy(&tree.stdout).trim().to_owned()
        }
    };
    let tree = snapshot_tree(&path).await?;
    Ok((
        WorktreeRevision {
            worktree: info.clone(),
            base: old_tree,
            tree,
            source_head,
        },
        source_clean,
    ))
}

async fn changed_files(path: &Path, old_tree: &str, new_tree: &str) -> anyhow::Result<Vec<String>> {
    let names = git_output(
        path,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            old_tree,
            new_tree,
            "--",
        ],
    )
    .await?;
    if !names.status.success() {
        bail!("could not list worktree changes: {}", git_stderr(&names));
    }
    Ok(names
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| std::str::from_utf8(path).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?)
}

/// Change the files in `target` the way `old_tree` differs from `new_tree`. The
/// trees are read from `objects`. Nothing changes when any part does not fit.
async fn apply_trees(
    objects: &Path,
    target: &Path,
    old_tree: &str,
    new_tree: &str,
) -> anyhow::Result<()> {
    let patch = git_output(
        objects,
        &[
            "diff",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--binary",
            old_tree,
            new_tree,
            "--",
        ],
    )
    .await?;
    if !patch.status.success() {
        bail!("could not compare the files: {}", git_stderr(&patch));
    }
    for args in [
        &["apply", "--check", "--binary", "--whitespace=nowarn", "-"][..],
        &["apply", "--binary", "--whitespace=nowarn", "-"],
    ] {
        let output = git_with_input(target, args, &patch.stdout).await?;
        if !output.status.success() {
            bail!("{}", git_stderr(&output));
        }
    }
    Ok(())
}

/// The repository around `path` and a tree of its files as they are now.
pub async fn snapshot(path: &Path) -> anyhow::Result<(PathBuf, String)> {
    let root = git_output(path, &["rev-parse", "--show-toplevel"]).await?;
    anyhow::ensure!(root.status.success(), "{}", git_stderr(&root));
    let root = PathBuf::from(std::str::from_utf8(&root.stdout)?.trim_end_matches(['\r', '\n']));
    let tree = snapshot_tree(&root).await?;
    Ok((root, tree))
}

/// Take the files of a repository from one snapshot to another, keeping other
/// edits made since. Returns the files that changed.
pub async fn restore(root: &Path, from: &str, to: &str) -> anyhow::Result<Vec<String>> {
    let changed = changed_files(root, from, to).await?;
    if !changed.is_empty() {
        apply_trees(root, root, from, to).await?;
    }
    Ok(changed)
}

async fn apply_delta(
    info: &WorktreeInfo,
    old_tree: &str,
    new_tree: String,
) -> anyhow::Result<ApplyWorktreeResult> {
    let source = Path::new(&info.source_path);
    let path = Path::new(&info.path);
    let changed_paths = changed_files(path, old_tree, &new_tree).await?;
    if old_tree == new_tree {
        return Ok(ApplyWorktreeResult {
            worktree: info.clone(),
            changed_paths,
            already_up_to_date: true,
        });
    }

    apply_trees(path, source, old_tree, &new_tree)
        .await
        .context("source checkout has conflicting changes; no files were applied")?;

    let mut updated = info.clone();
    updated.last_applied_tree = Some(new_tree);
    Ok(ApplyWorktreeResult {
        worktree: updated,
        changed_paths,
        already_up_to_date: false,
    })
}

/// Live inspection of a managed worktree for UI confirmation before cleanup.
#[derive(Debug, Clone, Serialize)]
pub struct WorktreeStatus {
    pub source_path: String,
    pub path: String,
    pub branch: String,
    /// False when the checkout directory is already gone.
    pub exists: bool,
    /// Staged, unstaged, or untracked files present in the worktree.
    pub dirty: bool,
    /// Tree differs from the last snapshot applied into the source checkout.
    /// Committed work stays recoverable on the branch after cleanup.
    pub ahead_of_source: bool,
    /// Dirty work that is not reflected in the source checkout. Removing the
    /// worktree would discard this unless the user confirms.
    pub has_discardable_changes: bool,
    /// Only a short preview is sent to the confirmation UI.
    pub uncommitted_count: usize,
    pub uncommitted_paths: Vec<String>,
    /// An opaque comparison value for this checkout, its index and its files.
    pub cleanup_revision: String,
}

/// True when the managed worktree contains staged, unstaged, or untracked work.
pub async fn worktree_is_dirty(info: &WorktreeInfo) -> anyhow::Result<bool> {
    Ok(inspect_worktree(info).await?.dirty)
}

/// Inspect whether a worktree is safe to remove without discarding user work.
pub async fn inspect_worktree(info: &WorktreeInfo) -> anyhow::Result<WorktreeStatus> {
    let source = PathBuf::from(&info.source_path);
    let path = PathBuf::from(&info.path);
    validate_worktree_info(&source, &path, &info.branch)?;
    if !path.exists() {
        return Ok(WorktreeStatus {
            source_path: info.source_path.clone(),
            path: info.path.clone(),
            branch: info.branch.clone(),
            exists: false,
            dirty: false,
            ahead_of_source: false,
            has_discardable_changes: false,
            uncommitted_count: 0,
            uncommitted_paths: vec![],
            cleanup_revision: format!("{:x}", Sha256::digest(serde_json::to_vec(info)?)),
        });
    }
    let output = git_output(
        &path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )
    .await?;
    if !output.status.success() {
        bail!("could not inspect worktree: {}", git_stderr(&output));
    }
    let mut uncommitted_paths = Vec::new();
    let mut uncommitted_count = 0;
    let mut staged = false;
    for row in output.stdout.split(|&b| b == 0).filter(|row| row.len() > 3) {
        staged |= !matches!(row[0], b' ' | b'?' | b'!');
        uncommitted_count += 1;
        if uncommitted_paths.len() < 20 {
            uncommitted_paths.push(String::from_utf8_lossy(&row[3..]).into_owned());
        }
    }
    let dirty = !output.stdout.is_empty();
    let (current_tree, index_tree) = snapshot_with_index(&path).await?;
    let mut revision = Sha256::new();
    revision.update(serde_json::to_vec(&(info, &current_tree, &index_tree))?);
    revision.update(&output.stdout);
    let ahead_of_source = match &info.last_applied_tree {
        Some(applied) => current_tree != *applied,
        None => true,
    };
    // Applying a snapshot copies the files on disk. A different staged version
    // would still be lost even if those files match the last applied tree.
    let has_discardable_changes =
        dirty && (ahead_of_source || (staged && index_tree != current_tree));
    Ok(WorktreeStatus {
        source_path: info.source_path.clone(),
        path: info.path.clone(),
        branch: info.branch.clone(),
        exists: true,
        dirty,
        ahead_of_source,
        has_discardable_changes,
        uncommitted_count,
        uncommitted_paths,
        cleanup_revision: format!("{:x}", revision.finalize()),
    })
}

/// Remove a session worktree while preserving its branch.
///
/// Committed work remains recoverable on the task branch. Uncommitted unapplied
/// work is never discarded unless `discard_unapplied` is true — callers must
/// confirm with the user first.
pub async fn remove_worktree(info: &WorktreeInfo, discard_unapplied: bool) -> anyhow::Result<()> {
    remove_reviewed_worktree(info, discard_unapplied, None).await
}

pub async fn remove_reviewed_worktree(
    info: &WorktreeInfo,
    discard_unapplied: bool,
    reviewed: Option<&str>,
) -> anyhow::Result<()> {
    let source = PathBuf::from(&info.source_path);
    let path = PathBuf::from(&info.path);
    validate_worktree_info(&source, &path, &info.branch)?;
    let status = inspect_worktree(info).await?;
    anyhow::ensure!(
        reviewed.is_none_or(|revision| revision == status.cleanup_revision),
        "The worktree changed. Review it again before removing it."
    );
    if status.has_discardable_changes && !discard_unapplied {
        bail!(
            "worktree {} has unapplied changes; apply, commit, or discard them before cleanup",
            path.display()
        );
    }
    if source.is_dir() {
        let path_arg = git_path_argument(&path)?;
        let output = if status.dirty || discard_unapplied {
            git_output(&source, &["worktree", "remove", "--force", &path_arg]).await?
        } else {
            git_output(&source, &["worktree", "remove", &path_arg]).await?
        };
        if !output.status.success() && path.exists() {
            bail!("could not remove worktree: {}", git_stderr(&output));
        }
    } else if path.exists() {
        bail!(
            "source repository {} is unavailable; refusing to remove {}",
            source.display(),
            path.display()
        );
    }
    Ok(())
}

fn validate_worktree_info(source: &Path, path: &Path, branch: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        source.is_absolute() && path.is_absolute(),
        "worktree metadata paths must be absolute"
    );
    let parent = source
        .parent()
        .with_context(|| format!("{} has no parent directory", source.display()))?;
    let repository = source
        .file_name()
        .and_then(|value| value.to_str())
        .context("repository path has no UTF-8 name")?;
    let session_id = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("worktree path has no UTF-8 session id")?;
    validate_path_component(session_id, "worktree session id")?;
    let expected_parent = parent.join(".brazier-worktrees").join(repository);
    anyhow::ensure!(
        path.parent() == Some(expected_parent.as_path()),
        "worktree path is outside the managed worktree directory"
    );
    let branch_suffix = branch
        .strip_prefix("brazier/")
        .context("worktree branch is not managed by Brazier")?;
    validate_path_component(branch_suffix, "worktree branch suffix")?;
    Ok(())
}

/// Read worktree metadata from a session's `runtime_metadata` object.
pub fn worktree_from_metadata(metadata: Option<&serde_json::Value>) -> Option<WorktreeInfo> {
    let value = metadata?.get("worktree")?;
    serde_json::from_value(value.clone()).ok()
}

/// Merge worktree info into (or clear it from) runtime metadata.
pub fn metadata_with_worktree(
    existing: Option<serde_json::Value>,
    worktree: Option<WorktreeInfo>,
) -> serde_json::Value {
    let mut root = match existing {
        Some(serde_json::Value::Object(map)) => serde_json::Value::Object(map),
        _ => serde_json::json!({}),
    };
    if let Some(object) = root.as_object_mut() {
        match worktree {
            Some(info) => {
                object.insert(
                    "worktree".to_owned(),
                    serde_json::to_value(info).unwrap_or(serde_json::Value::Null),
                );
            }
            None => {
                object.remove("worktree");
            }
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn distinguish_empty_git_mounts_from_checkouts_and_worktrees() {
        let root = tempdir().unwrap();
        let nested = root.path().join("src");
        std::fs::create_dir(&nested).unwrap();
        let marker = root.path().join(".git");
        std::fs::create_dir(&marker).unwrap();
        assert!(!has_git_metadata(&nested));
        std::fs::write(marker.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(has_git_metadata(&nested));
        std::fs::remove_file(marker.join("HEAD")).unwrap();
        std::fs::remove_dir(&marker).unwrap();
        std::fs::write(&marker, "gitdir: /checkout/.git/worktrees/example\n").unwrap();
        assert!(has_git_metadata(&nested));
    }

    #[cfg(windows)]
    #[test]
    fn git_accepts_canonical_drive_and_share_paths_as_arguments() {
        for (canonical, expected) in [
            (r"\\?\C:\a b\repo", r"C:\a b\repo"),
            (r"\\?\UNC\host\share\repo", r"\\host\share\repo"),
            (r"C:\repo", r"C:\repo"),
        ] {
            assert_eq!(git_path_argument(Path::new(canonical)).unwrap(), expected);
        }
        assert!(git_path_argument(Path::new(r"\\?\GLOBALROOT\Device\disk")).is_err());
    }

    // An agent can write a repository's config (one it created, or before the
    // sandbox kept it read-only). Brazier's own snapshot at the end of a turn
    // runs on the host and must not run what that config names.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_snapshot_runs_no_filter_or_fsmonitor_the_repository_names() {
        let root = tempdir().unwrap();
        let repo = root.path().join("project");
        std::fs::create_dir_all(&repo).unwrap();
        let marker = root.path().join("ran");
        let command = format!("touch {}; cat", marker.display());
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["commit", "-q", "--allow-empty", "-m", "init"],
            vec!["config", "filter.x.clean", &command],
            vec!["config", "filter.x.process", &command],
            vec!["config", "core.fsmonitor", &command],
        ] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .status()
                .await
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        std::fs::write(repo.join(".gitattributes"), "* filter=x\n").unwrap();
        std::fs::write(repo.join("notes.txt"), "hello\n").unwrap();

        let (_, tree) = snapshot(&repo).await.unwrap();
        assert!(!marker.exists(), "the repository's filter ran on the host");
        let listing = git_output(&repo, &["ls-tree", "--name-only", &tree])
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&listing.stdout).contains("notes.txt"));
        assert!(!marker.exists());
    }
    #[tokio::test]
    async fn creates_and_removes_a_worktree() {
        let root = tempdir().unwrap();
        let repo = root.path().join("project");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            ["init"][..].as_ref(),
            ["config", "user.email", "test@example.com"].as_ref(),
            ["config", "user.name", "Test"].as_ref(),
            ["config", "core.autocrlf", "false"].as_ref(),
        ] {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .await
                .unwrap();
            assert!(status.success());
        }
        std::fs::write(repo.join("README.md"), "hi\n").unwrap();
        for args in [["add", "."].as_ref(), ["commit", "-m", "init"].as_ref()] {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .await
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }

        // Workspace authorization returns a canonical path, including the
        // verbatim namespace prefix on Windows.
        let repo = repo.canonicalize().unwrap();
        let info = create_worktree(&repo, "abcdef01-task", "Fix the frobnicator")
            .await
            .expect("create");
        assert!(PathBuf::from(&info.path).join("README.md").is_file());
        assert_eq!(info.branch, "brazier/fix-the-frobnicator-abcdef01");
        let expected = std::fs::canonicalize(
            root.path()
                .join(".brazier-worktrees")
                .join("project")
                .join("abcdef01-task"),
        )
        .unwrap();
        assert_eq!(PathBuf::from(&info.path), expected);

        remove_worktree(&info, false).await.expect("remove");
        assert!(!PathBuf::from(&info.path).exists());
        let branch = git_output(&repo, &["branch", "--list", &info.branch])
            .await
            .unwrap();
        assert!(!branch.stdout.is_empty(), "task branch should be preserved");

        // Re-confine must reuse the preserved branch instead of failing on `-b`.
        let recreated = create_worktree(&repo, "abcdef01-task", "Fix the frobnicator")
            .await
            .expect("recreate");
        assert_eq!(recreated.branch, info.branch);
        assert!(PathBuf::from(&recreated.path).join("README.md").is_file());
        remove_worktree(&recreated, false)
            .await
            .expect("remove again");
    }

    #[tokio::test]
    async fn refuses_to_remove_a_dirty_worktree() {
        let root = tempdir().unwrap();
        let repo = root.path().join("project");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            ["init"][..].as_ref(),
            ["config", "user.email", "test@example.com"].as_ref(),
            ["config", "user.name", "Test"].as_ref(),
            ["config", "core.autocrlf", "false"].as_ref(),
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(repo.join("README.md"), "hi\n").unwrap();
        for args in [["add", "."].as_ref(), ["commit", "-m", "init"].as_ref()] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        let info = create_worktree(&repo, "session-dirty123", "Dirty task")
            .await
            .unwrap();
        std::fs::write(PathBuf::from(&info.path).join("README.md"), "changed\n").unwrap();

        assert!(worktree_is_dirty(&info).await.unwrap());
        let status = inspect_worktree(&info).await.unwrap();
        assert!(status.has_discardable_changes);
        assert_eq!(status.uncommitted_count, 1);
        assert_eq!(status.uncommitted_paths, ["README.md"]);
        assert!(remove_worktree(&info, false).await.is_err());
        assert!(PathBuf::from(&info.path).exists());
        // Staging a second version and restoring the first leaves the working
        // files identical. Removing now would still lose the staged version.
        let path = Path::new(&info.path);
        let applied = WorktreeInfo {
            last_applied_tree: Some(snapshot_tree(path).await.unwrap()),
            ..info.clone()
        };
        let reviewed = inspect_worktree(&applied).await.unwrap();
        assert!(!reviewed.has_discardable_changes);
        std::fs::write(path.join("README.md"), "staged only\n").unwrap();
        assert!(
            git_output(path, &["add", "README.md"])
                .await
                .unwrap()
                .status
                .success()
        );
        std::fs::write(path.join("README.md"), "changed\n").unwrap();
        let current = inspect_worktree(&applied).await.unwrap();
        assert!(!current.ahead_of_source);
        assert!(current.has_discardable_changes);
        assert_ne!(reviewed.cleanup_revision, current.cleanup_revision);
        assert!(remove_worktree(&applied, false).await.is_err());
        let stale = remove_reviewed_worktree(&applied, true, Some(&reviewed.cleanup_revision))
            .await
            .unwrap_err();
        assert!(stale.to_string().contains("worktree changed"));
        assert!(path.exists());
        remove_reviewed_worktree(&applied, true, Some(&current.cleanup_revision))
            .await
            .expect("discard");
        assert!(!PathBuf::from(&info.path).exists());
    }

    #[tokio::test]
    async fn applies_committed_uncommitted_and_untracked_changes_incrementally() {
        let root = tempdir().unwrap();
        let repo = root.path().join("project");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            ["init"][..].as_ref(),
            ["config", "user.email", "test@example.com"].as_ref(),
            ["config", "user.name", "Test"].as_ref(),
            ["config", "core.autocrlf", "false"].as_ref(),
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        for args in [["add", "."].as_ref(), ["commit", "-m", "base"].as_ref()] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }

        let info = create_worktree(&repo, "apply123-task", "Apply changes")
            .await
            .unwrap();
        let worktree = PathBuf::from(&info.path);
        std::fs::write(worktree.join("tracked.txt"), "committed\n").unwrap();
        for args in [
            ["add", "tracked.txt"][..].as_ref(),
            ["commit", "-m", "agent commit"].as_ref(),
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&worktree)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(worktree.join("new.txt"), "untracked\n").unwrap();

        std::fs::write(repo.join("local-only.txt"), "do not overwrite\n").unwrap();
        let review = review_worktree(&info).await.unwrap();
        assert!(!review.source_clean);
        assert_eq!(review.changed_paths, ["new.txt", "tracked.txt"]);
        let dirty_error = apply_to_source(&info).await.unwrap_err();
        assert!(
            dirty_error
                .to_string()
                .contains("source checkout must be clean")
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "base\n"
        );
        std::fs::remove_file(repo.join("local-only.txt")).unwrap();

        let review = review_worktree(&info).await.unwrap();
        assert!(review.source_clean);
        std::fs::write(worktree.join("new.txt"), "different contents, same paths\n").unwrap();
        let stale = apply_reviewed_to_source(&info, Some(&review.revision))
            .await
            .unwrap_err();
        assert!(stale.to_string().contains("review the files again"));
        assert!(!repo.join("new.txt").exists());
        std::fs::write(worktree.join("new.txt"), "untracked\n").unwrap();
        let first = apply_reviewed_to_source(&info, Some(&review.revision))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "committed\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("new.txt")).unwrap(),
            "untracked\n"
        );
        assert_eq!(first.changed_paths, vec!["new.txt", "tracked.txt"]);

        // Applying intentionally leaves checkout changes for testing. Commit
        // them before pulling the next incremental snapshot across.
        for args in [
            ["add", "."].as_ref(),
            ["commit", "-m", "apply first"].as_ref(),
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(worktree.join("tracked.txt"), "second\n").unwrap();
        let second = apply_to_source(&first.worktree).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "second\n"
        );

        std::fs::write(worktree.join("tracked.txt"), "third\n").unwrap();
        let error = apply_to_source(&second.worktree).await.unwrap_err();
        assert!(error.to_string().contains("source checkout must be clean"));
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "second\n"
        );

        // Returning the worktree to its last-applied snapshot makes cleanup
        // safe even though that snapshot contains uncommitted files.
        std::fs::write(worktree.join("tracked.txt"), "second\n").unwrap();
        remove_worktree(&second.worktree, false).await.unwrap();
        assert!(!worktree.exists());
    }

    #[tokio::test]
    async fn snapshots_restore_files_and_keep_later_edits() {
        let root = std::env::temp_dir().join(format!("brazier-undo-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let git = |args: &'static [&'static str]| {
            let root = root.clone();
            async move {
                let output = git_output(&root, args).await.unwrap();
                assert!(output.status.success(), "{}", git_stderr(&output));
            }
        };
        git(&["init", "-q"]).await;
        git(&["config", "user.email", "t@example.com"]).await;
        git(&["config", "user.name", "T"]).await;
        git(&["config", "core.autocrlf", "false"]).await;
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        std::fs::write(root.join("gone.bin"), [0, 1, 2, 255]).unwrap();
        git(&["add", "-A"]).await;
        git(&["commit", "-qm", "start"]).await;
        std::fs::write(root.join("mine.txt"), "uncommitted\n").unwrap();

        // Taken from a subfolder, the whole repository is still covered.
        let (top, before) = snapshot(&root.join("sub")).await.unwrap();
        std::fs::write(root.join("a.txt"), "two  \n").unwrap();
        std::fs::remove_file(root.join("gone.bin")).unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        let (_, after) = snapshot(&root).await.unwrap();

        std::fs::write(root.join("mine.txt"), "edited since\n").unwrap();
        let changed = restore(&top, &after, &before).await.unwrap();
        assert_eq!(changed, ["a.txt", "gone.bin", "new.txt"]);
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"one\n");
        assert_eq!(
            std::fs::read(root.join("gone.bin")).unwrap(),
            [0, 1, 2, 255]
        );
        assert!(!root.join("new.txt").exists());
        assert_eq!(
            std::fs::read(root.join("mine.txt")).unwrap(),
            b"edited since\n"
        );

        restore(&top, &before, &after).await.unwrap();
        assert!(root.join("new.txt").exists() && !root.join("gone.bin").exists());

        // A file edited since then stops the whole step.
        std::fs::write(root.join("a.txt"), "three\n").unwrap();
        assert!(restore(&top, &after, &before).await.is_err());
        assert!(root.join("new.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metadata_round_trips() {
        let info = WorktreeInfo {
            source_path: "/src".into(),
            path: "/wt".into(),
            branch: "brazier/agent-abc".into(),
            last_applied_tree: None,
        };
        let meta = metadata_with_worktree(None, Some(info.clone()));
        assert_eq!(worktree_from_metadata(Some(&meta)), Some(info));
        let cleared = metadata_with_worktree(Some(meta), None);
        assert_eq!(worktree_from_metadata(Some(&cleared)), None);
    }

    #[test]
    fn rejects_traversal_in_session_ids_and_persisted_metadata() {
        let source = Path::new("/work/project");
        assert!(worktree_path(source, "../../escape").is_err());

        let info = WorktreeInfo {
            source_path: source.display().to_string(),
            path: "/work/other/session".to_owned(),
            branch: "brazier/agent-session".to_owned(),
            last_applied_tree: None,
        };
        assert!(
            validate_worktree_info(
                Path::new(&info.source_path),
                Path::new(&info.path),
                &info.branch
            )
            .is_err()
        );
    }
}
