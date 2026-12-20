//! Short-lived worktrees for delegated writers. Unlike ordinary session worktrees
//! these start with the parent's unstaged files and can merge into a dirty tree.
use super::*;
use anyhow::ensure;
use std::fs;

const BASE: &str = "refs/worktree/brazier-base";
const START: &str = "refs/worktree/brazier-start";

async fn git(path: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = git_output(path, args).await?;
    ensure!(output.status.success(), "{}", git_stderr(&output));
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

pub async fn is_git_root(path: &Path) -> bool {
    let Ok(root) = git(path, &["rev-parse", "--show-toplevel"]).await else {
        return false;
    };
    if !matches!((path.canonicalize(), Path::new(&root).canonicalize()), (Ok(a), Ok(b)) if a == b) {
        return false;
    }
    // Unborn repositories (e.g. fresh `git init` with no commits) cannot
    // snapshot HEAD into a private writer checkout yet.
    git(path, &["rev-parse", "--verify", "HEAD"]).await.is_ok()
}

// Serialize snapshots and applies across worker processes. The OS releases
// this advisory lock even if the daemon dies in the middle of a merge.
async fn lock(source: &Path) -> anyhow::Result<fs::File> {
    let dir = git(source, &["rev-parse", "--absolute-git-dir"]).await?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(Path::new(&dir).join("brazier-writer.lock"))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

pub async fn create_writer(source: &Path) -> anyhow::Result<WorktreeInfo> {
    let source = source.canonicalize()?;
    ensure!(
        is_git_root(&source).await,
        "writer requires a Git repository root"
    );
    let _lock = lock(&source).await?;
    let id = Uuid::new_v4().simple().to_string();
    let path = worktree_path(&source, &id)?;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    ensure!(
        parent.canonicalize()? == parent,
        "redirected writer directory"
    );
    let branch = format!("brazier/writer-{id}");
    let base = snapshot_tree(&source).await?;
    let start = git(&source, &["rev-parse", "--verify", "HEAD"]).await?;
    let info = WorktreeInfo {
        path: path.to_str().context("non-UTF8 worktree path")?.into(),
        source_path: source.to_str().context("non-UTF8 source path")?.into(),
        branch,
        last_applied_tree: Some(base.clone()),
    };
    // A linked worktree lets a child edit the parent's refs, hooks and config.
    // Build a private shallow repository instead. Pack just the two snapshots
    // directly to disk, without sharing alternates or hard-linked objects.
    fs::create_dir(&path)?;
    let setup = async {
        let format = git(&source, &["rev-parse", "--show-object-format"]).await?;
        git(
            &path,
            &[
                "init",
                "--quiet",
                "--template=",
                &format!("--object-format={format}"),
                "--initial-branch",
                &info.branch,
            ],
        )
        .await?;
        let head_tree = git(&source, &["rev-parse", &format!("{start}^{{tree}}")]).await?;
        let pack = path.join(".git/objects/pack/pack");
        let packed = git_with_input(
            &source,
            &[
                "pack-objects",
                "--revs",
                "--window=0",
                "--compression=1",
                pack.to_str().context("invalid pack path")?,
            ],
            format!("{head_tree}\n{base}\n").as_bytes(),
        )
        .await?;
        ensure!(packed.status.success(), "{}", git_stderr(&packed));
        let commit = git_output(&source, &["cat-file", "commit", &start]).await?;
        ensure!(commit.status.success(), "{}", git_stderr(&commit));
        let copied = git_with_input(
            &path,
            &["hash-object", "-w", "-t", "commit", "--stdin"],
            &commit.stdout,
        )
        .await?;
        ensure!(
            copied.status.success() && std::str::from_utf8(&copied.stdout)?.trim() == start,
            "writer HEAD did not round-trip"
        );
        fs::write(path.join(".git/shallow"), format!("{start}\n"))?;
        fs::write(path.join(".git/brazier-writer"), &info.source_path)?;
        git(&path, &["update-ref", "HEAD", &start]).await?;
        git(&path, &["update-ref", BASE, &base]).await?;
        git(&path, &["update-ref", START, &start]).await?;
        git(&path, &["read-tree", "--reset", "-u", &base]).await?;
        ensure!(
            snapshot_tree(&path).await? == base,
            "writer snapshot did not round-trip"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = setup {
        // Not handed to any child yet.
        remove_writer(&path)?;
        return Err(error);
    }
    Ok(info)
}

fn remove_writer(path: &Path) -> std::io::Result<()> {
    let result = fs::remove_dir_all(path);
    #[cfg(windows)]
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
    {
        make_writable(path)?;
        return fs::remove_dir_all(path);
    }
    result
}

// Git marks pack files read-only. Windows does not allow remove_dir_all to
// delete those files, even though deleting the checkout is otherwise valid.
#[cfg(windows)]
fn make_writable(path: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            make_writable(&entry.path())?;
        }
        let mut permissions = entry.metadata()?.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            fs::set_permissions(entry.path(), permissions)?;
        }
    }
    Ok(())
}

async fn delete_empty_branch(info: &WorktreeInfo, start: &str) {
    // Compare-and-delete keeps any child commits on a recoverable branch.
    let _ = git(
        Path::new(&info.source_path),
        &[
            "update-ref",
            "-d",
            &format!("refs/heads/{}", info.branch),
            start,
        ],
    )
    .await;
}

async fn checked_base(info: &WorktreeInfo) -> anyhow::Result<String> {
    let source = Path::new(&info.source_path);
    let path = Path::new(&info.path);
    validate_worktree_info(source, path, &info.branch)?;
    ensure!(
        source.canonicalize()? == source && path.canonicalize()? == path,
        "redirected writer path"
    );
    ensure!(
        is_git_root(source).await && is_git_root(path).await,
        "missing writer repository"
    );
    ensure!(
        info.branch
            == format!(
                "brazier/writer-{}",
                path.file_name().unwrap().to_string_lossy()
            )
            && git(path, &["symbolic-ref", "HEAD"]).await? == format!("refs/heads/{}", info.branch),
        "writer branch changed"
    );
    if path.join(".git").is_dir() {
        ensure!(
            fs::read_to_string(path.join(".git/brazier-writer"))? == info.source_path,
            "writer ownership mismatch"
        );
    }
    let base = git(path, &["rev-parse", "--verify", BASE]).await?;
    ensure!(
        info.last_applied_tree.as_ref() == Some(&base),
        "writer base mismatch"
    );
    Ok(base)
}

pub async fn writer_patch(info: &WorktreeInfo) -> anyhow::Result<Vec<String>> {
    let base = checked_base(info).await?;
    let path = Path::new(&info.path);
    changed_files(path, &base, &snapshot_tree(path).await?).await
}

pub async fn merge_writer(info: &WorktreeInfo) -> anyhow::Result<ApplyWorktreeResult> {
    let source = Path::new(&info.source_path);
    let path = Path::new(&info.path);
    let base = checked_base(info).await?;
    let _lock = lock(source).await?;
    let start = git(path, &["rev-parse", "--verify", START]).await?;
    let new_tree = snapshot_tree(path).await?;
    let current = snapshot_tree(source).await?;
    if current != base {
        let drift: std::collections::HashSet<_> = changed_files(source, &base, &current)
            .await?
            .into_iter()
            .collect();
        for file in changed_files(path, &base, &new_tree).await? {
            ensure!(
                !drift.contains(&file),
                "writer conflict on {file}; retained {}",
                info.path
            );
        }
    }
    let applied = apply_delta(info, &base, new_tree.clone()).await?;
    ensure!(
        snapshot_tree(path).await? == new_tree,
        "writer changed during merge; retained {}",
        info.path
    );
    if path.join(".git").is_dir() {
        // Preserve commits and other new refs for inspection after applying files.
        let refs = git(
            path,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads",
                "refs/tags",
                "refs/stash",
            ],
        )
        .await?;
        if git(path, &["rev-parse", "HEAD"]).await? == start
            && refs == format!("refs/heads/{}", info.branch)
        {
            checked_base(info).await?;
            remove_writer(path).context("writer applied but cleanup failed")?;
        }
        return Ok(applied);
    }
    // Recovery of a linked checkout created by an earlier daemon.
    remove_worktree(&applied.worktree, false)
        .await
        .context("writer applied but cleanup failed")?;
    delete_empty_branch(info, &start).await;
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writers_merge_distinct_files_without_touching_index_or_losing_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("project");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init"]).await.unwrap();
        git(&repo, &["config", "user.name", "Test"]).await.unwrap();
        git(&repo, &["config", "user.email", "test@example.com"])
            .await
            .unwrap();
        fs::write(repo.join("tracked"), "first").unwrap();
        git(&repo, &["add", "."]).await.unwrap();
        git(&repo, &["commit", "-m", "base"]).await.unwrap();
        fs::write(repo.join("tracked"), "staged").unwrap();
        git(&repo, &["add", "."]).await.unwrap();
        fs::write(repo.join("tracked"), "dirty").unwrap();
        fs::write(repo.join("extra"), "untracked").unwrap();
        fs::write(repo.join(".gitignore"), "forced\nignored\n").unwrap();
        fs::write(repo.join("forced"), "included").unwrap();
        fs::write(repo.join("ignored"), "excluded").unwrap();
        git(&repo, &["add", "-f", "forced"]).await.unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        let committed = create_writer(&repo).await.unwrap();
        let checkout = Path::new(&committed.path);
        fs::write(checkout.join("new"), "saved").unwrap();
        git(checkout, &["add", "new"]).await.unwrap();
        git(
            checkout,
            &[
                "-c",
                "user.name=Child",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "private",
            ],
        )
        .await
        .unwrap();
        merge_writer(&committed).await.unwrap();
        assert_eq!(fs::read_to_string(repo.join("new")).unwrap(), "saved");
        assert_eq!(
            git(checkout, &["log", "-1", "--format=%s"]).await.unwrap(),
            "private"
        );
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%s"]).await.unwrap(),
            "base"
        );
        let a = create_writer(&repo).await.unwrap();
        let b = create_writer(&repo).await.unwrap();
        let c = create_writer(&repo).await.unwrap();
        let child = Path::new(&a.path);
        assert_eq!(
            fs::read_to_string(child.join("forced")).unwrap(),
            "included"
        );
        assert!(!child.join("ignored").exists());
        assert_eq!(fs::read_to_string(child.join("tracked")).unwrap(), "dirty");
        assert_eq!(
            fs::read_to_string(child.join("extra")).unwrap(),
            "untracked"
        );
        git(child, &["config", "user.name", "Child"]).await.unwrap();
        assert_eq!(git(&repo, &["config", "user.name"]).await.unwrap(), "Test");
        assert!(
            !git(&repo, &["branch", "--list"])
                .await
                .unwrap()
                .contains("writer-")
        );
        git(Path::new(&c.path), &["branch", "child-only"])
            .await
            .unwrap();
        assert!(
            git(&repo, &["branch", "--list", "child-only"])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!child.join(".git/objects/info/alternates").exists());
        fs::write(child.join("tracked"), "writer").unwrap();
        fs::write(Path::new(&b.path).join("extra"), "second").unwrap();
        fs::write(Path::new(&c.path).join("tracked"), "third").unwrap();
        assert_eq!(writer_patch(&a).await.unwrap(), ["tracked"]);
        let (first, second) = tokio::join!(merge_writer(&a), merge_writer(&b));
        first.unwrap();
        second.unwrap();
        assert!(!child.exists());
        assert!(!Path::new(&b.path).exists());
        assert!(
            merge_writer(&c)
                .await
                .unwrap_err()
                .to_string()
                .contains("conflict")
        );
        assert!(Path::new(&c.path).exists());
        assert_eq!(fs::read_to_string(repo.join("tracked")).unwrap(), "writer");
        assert_eq!(fs::read_to_string(repo.join("extra")).unwrap(), "second");
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        fs::create_dir(repo.join("nested")).unwrap();
        assert!(!is_git_root(&repo.join("nested")).await);
    }
}
