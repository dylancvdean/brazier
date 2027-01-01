//! Git settings in the workspace that make the user's own Git run programs.
//!
//! The sandbox keeps the workspace's top-level `.git/config`, hooks and info
//! read-only, but a command can still leave something the user's Git acts
//! on later: it can `git init` a nested repository and set `core.fsmonitor`
//! there, write `.git/modules/<name>/config` for a submodule, or edit a hook
//! in a workspace directory that `core.hooksPath` names (`.husky`). Brazier's
//! own Git ignores all of these; the user's does not. None of it is removed,
//! since it may be what the user asked for. A scan before and after a command
//! finds what the command added or changed, so the caller can tell the model
//! and the user.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Directory levels below the workspace root that are searched.
const MAX_DEPTH: usize = 6;
/// Directory entries examined per scan, so a huge workspace stays fast.
const MAX_ENTRIES: usize = 10_000;
/// Hook files recorded per hooks directory.
const MAX_HOOKS: usize = 256;
/// Config and hook files are compared by content up to this size.
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// `include.path` chains followed from one config file.
const MAX_INCLUDE_DEPTH: usize = 5;
/// Trees that hold no repository the user works in, only dependencies and
/// build output.
const SKIPPED: &[&str] = &["node_modules", "target"];
/// Bulk data inside a Git directory.
const SKIPPED_IN_GIT_DIR: &[&str] = &["objects", "refs", "logs", "lfs", "rr-cache"];
/// Hook names Git runs (githooks(5)), for the scripts husky runs from the
/// directory above its `_` hooks directory.
const HOOK_NAMES: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "post-index-change",
];

/// What in a workspace makes Git run a program, at one moment.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    root: PathBuf,
    /// Every config file Git reads for a repository in the workspace, with
    /// the settings in it that run a program.
    configs: BTreeMap<PathBuf, BTreeSet<(String, String)>>,
    /// Hook files Git would run, inside the workspace.
    hooks: BTreeMap<PathBuf, FileStamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    /// The whole file when it is small, so an edit that keeps the size and
    /// resets the time is still seen.
    contents: Option<Vec<u8>>,
}

/// Record what in `workspace` makes Git run a program. Reads only; never
/// follows a symlink while searching, and never blocks on a FIFO.
pub fn scan(workspace: &Path) -> Snapshot {
    let Ok(root) = std::fs::canonicalize(workspace) else {
        return Snapshot::default();
    };
    let mut git_dirs = BTreeSet::new();
    let mut budget = MAX_ENTRIES;
    walk(&root, 0, &mut git_dirs, &mut budget);
    let global_hooks = global_hooks_path();
    let mut snapshot = Snapshot {
        root,
        ..Snapshot::default()
    };
    for git_dir in git_dirs {
        snapshot.add_git_dir(&git_dir, global_hooks.as_deref());
    }
    snapshot
}

/// What `after` has that `before` did not: settings that run a program, set
/// or changed in a config file, and hook files added or changed. One line
/// each, with paths relative to the workspace.
pub fn changes(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut found = Vec::new();
    for (path, settings) in &after.configs {
        let earlier = before.configs.get(path);
        for (key, value) in settings {
            if earlier.is_some_and(|earlier| earlier.contains(&(key.clone(), value.clone()))) {
                continue;
            }
            found.push(format!(
                "{} sets {key} = {}",
                after.display(path),
                printable(value)
            ));
        }
    }
    for (path, stamp) in &after.hooks {
        match before.hooks.get(path) {
            Some(earlier) if earlier == stamp => {}
            Some(_) => found.push(format!("{} (a Git hook) was changed", after.display(path))),
            None => found.push(format!("{} (a Git hook) was added", after.display(path))),
        }
    }
    found
}

impl Snapshot {
    fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
            _ => path.display().to_string(),
        }
    }

    fn add_git_dir(&mut self, git_dir: &Path, global_hooks: Option<&Path>) {
        let common_dir = read_small_file(&git_dir.join("commondir"))
            .and_then(|pointer| std::fs::canonicalize(git_dir.join(pointer.trim())).ok());
        // Git reads the shared config first, then this worktree's own.
        let mut files = Vec::new();
        if let Some(common) = &common_dir {
            files.push(common.join("config"));
        }
        files.push(git_dir.join("config"));
        files.push(git_dir.join("config.worktree"));
        let mut settings = Vec::new();
        let mut visited = BTreeSet::new();
        for file in files {
            self.read_config(&file, 0, &mut visited, &mut settings);
        }
        let last = |name: &str| {
            settings
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        // A relative hooks path is taken from the top of the working tree.
        let worktree = || {
            last("core.worktree")
                .map(|path| git_dir.join(path))
                .or_else(|| {
                    read_small_file(&git_dir.join("gitdir")).and_then(|pointer| {
                        Path::new(pointer.trim()).parent().map(Path::to_path_buf)
                    })
                })
                .or_else(|| {
                    git_dir
                        .file_name()
                        .is_some_and(|name| name == ".git")
                        .then(|| git_dir.parent().map(Path::to_path_buf))
                        .flatten()
                })
                .unwrap_or_else(|| git_dir.to_path_buf())
        };
        let hooks = match last("core.hookspath")
            .and_then(|path| expand_home(&path))
            .or_else(|| global_hooks.map(Path::to_path_buf))
        {
            Some(path) => Some(worktree().join(path)),
            None => Some(common_dir.as_deref().unwrap_or(git_dir).join("hooks")),
        };
        let Some(hooks) = hooks.and_then(|path| std::fs::canonicalize(path).ok()) else {
            return;
        };
        if !hooks.starts_with(&self.root) {
            return;
        }
        self.add_hooks(&hooks, |name, executable| {
            executable && !name.ends_with(".sample")
        });
        // husky points `core.hooksPath` at `.husky/_`, whose generated hooks
        // run the scripts of the same name in `.husky` with `sh`, executable
        // or not.
        if hooks.file_name().is_some_and(|name| name == "_")
            && let Some(husky) = hooks.parent()
            && husky.file_name().is_some_and(|name| name == ".husky")
        {
            self.add_hooks(husky, |name, _| HOOK_NAMES.contains(&name));
        }
    }

    fn add_hooks(&mut self, directory: &Path, runs: impl Fn(&str, bool) -> bool) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths.into_iter().take(MAX_HOOKS) {
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !metadata.is_file() || !runs(&name, is_executable(&metadata)) {
                continue;
            }
            self.hooks.insert(
                path.clone(),
                FileStamp {
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                    contents: read_file(&path, MAX_FILE_BYTES),
                },
            );
        }
    }

    /// Read one config file and the workspace files it includes, recording
    /// each file's program settings. Every entry is appended to `settings`
    /// in the order Git applies them.
    fn read_config(
        &mut self,
        path: &Path,
        depth: usize,
        visited: &mut BTreeSet<PathBuf>,
        settings: &mut Vec<(String, String)>,
    ) {
        if !visited.insert(path.to_path_buf()) {
            return;
        }
        let Some(contents) = read_file(path, MAX_FILE_BYTES) else {
            return;
        };
        let entries = parse_config(&String::from_utf8_lossy(&contents));
        let programs = self.configs.entry(path.to_path_buf()).or_default();
        for (key, value) in &entries {
            if runs_program(key, value) {
                programs.insert((key.clone(), value.clone()));
            }
        }
        for (key, value) in entries {
            let include =
                key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path"));
            settings.push((key, value.clone()));
            if !include || depth >= MAX_INCLUDE_DEPTH {
                continue;
            }
            // Only included files in the workspace can change under a
            // command; one elsewhere is not read, so none of its contents
            // reach the model.
            let Some(target) = expand_home(&value)
                .map(|target| path.parent().unwrap_or(path).join(target))
                .and_then(|target| std::fs::canonicalize(target).ok())
                .filter(|target| target.starts_with(&self.root))
            else {
                continue;
            };
            self.read_config(&target, depth + 1, visited, settings);
        }
    }
}

fn walk(directory: &Path, depth: usize, found: &mut BTreeSet<PathBuf>, budget: &mut usize) {
    let is_git_dir = looks_like_git_dir(directory);
    if is_git_dir {
        found.insert(directory.to_path_buf());
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    // Entries past the budget are not even read, so one huge directory
    // cannot make the scan slow. A fixed order keeps the scans before and
    // after a command alike when the budget runs out.
    let mut entries: Vec<_> = entries.flatten().take(*budget).collect();
    *budget -= entries.len();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if name == ".git" && !kind.is_dir() {
            // A `gitdir:` file or a link: Git follows either, wherever it
            // leads, so its target is recorded though the search does not
            // go there.
            let target = if kind.is_symlink() {
                std::fs::canonicalize(entry.path()).ok()
            } else {
                read_small_file(&entry.path()).and_then(|pointer| {
                    let target = pointer
                        .lines()
                        .next()?
                        .strip_prefix("gitdir:")?
                        .trim()
                        .to_owned();
                    std::fs::canonicalize(directory.join(target)).ok()
                })
            };
            if let Some(target) = target.filter(|target| looks_like_git_dir(target)) {
                found.insert(target);
            }
            continue;
        }
        if !kind.is_dir() {
            continue;
        }
        let name = name.to_string_lossy();
        if SKIPPED.contains(&name.as_ref())
            || (is_git_dir && SKIPPED_IN_GIT_DIR.contains(&name.as_ref()))
        {
            continue;
        }
        let path = entry.path();
        if depth >= MAX_DEPTH {
            // Too deep to search, but a checkout at the last level still
            // has its `.git` recorded.
            if name == ".git" && looks_like_git_dir(&path) {
                found.insert(path);
            }
            continue;
        }
        walk(&path, depth + 1, found, budget);
    }
}

/// Git's own test (`is_git_directory`): `HEAD`, and `objects` and `refs` or
/// a `commondir` that supplies them.
fn looks_like_git_dir(directory: &Path) -> bool {
    std::fs::metadata(directory.join("HEAD")).is_ok_and(|metadata| metadata.is_file())
        && (std::fs::symlink_metadata(directory.join("commondir")).is_ok()
            || (directory.join("objects").is_dir() && directory.join("refs").is_dir()))
}

/// `core.hooksPath` from the user's global config, where Git applies it to
/// every repository that does not set its own.
fn global_hooks_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home.as_ref().map(|home| home.join(".config")));
    let mut value = None;
    for file in [
        xdg.map(|xdg| xdg.join("git").join("config")),
        home.map(|home| home.join(".gitconfig")),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(contents) = read_file(&file, MAX_FILE_BYTES) {
            for (key, setting) in parse_config(&String::from_utf8_lossy(&contents)) {
                if key == "core.hookspath" {
                    value = Some(setting);
                }
            }
        }
    }
    value.and_then(|value| expand_home(&value))
}

/// Git's `~/` expansion for path settings. `~user/` is left alone.
fn expand_home(value: &str) -> Option<PathBuf> {
    if value.is_empty() {
        return None;
    }
    match value.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest)),
        None => Some(PathBuf::from(value)),
    }
}

/// Settings that make Git start a program: a command line, a helper, a
/// hooks directory, or an include that can bring any of these in.
fn runs_program(key: &str, value: &str) -> bool {
    let Some((section, rest)) = key.split_once('.') else {
        return false;
    };
    let (subsection, variable) = match rest.rsplit_once('.') {
        Some((subsection, variable)) => (Some(subsection), variable),
        None => (None, rest),
    };
    let value = value.trim();
    let boolean = matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0"
    );
    match (section, subsection, variable) {
        // `true` starts Git's own daemon, not a program the setting names.
        ("core", None, "fsmonitor") => !boolean,
        (
            "core",
            None,
            "hookspath"
            | "sshcommand"
            | "pager"
            | "editor"
            | "askpass"
            | "gitproxy"
            | "alternaterefscommand",
        ) => true,
        ("sequence", None, "editor") => true,
        ("diff", None, "external") => true,
        ("diff", Some(_), "textconv" | "command") => true,
        ("merge", Some(_), "driver") => true,
        ("filter", Some(_), "clean" | "smudge" | "process") => true,
        ("gpg", _, "program") => true,
        // An empty helper clears the list.
        ("credential", _, "helper") => !value.is_empty(),
        ("alias", _, _) => value.starts_with('!'),
        ("include", None, "path") | ("includeif", Some(_), "path") => true,
        ("uploadpack", None, "packobjectshook") => true,
        ("remote", Some(_), "uploadpack" | "receivepack") => true,
        ("pager", _, _) => !boolean,
        ("interactive", None, "difffilter") => true,
        ("submodule", Some(_), "update") => value.starts_with('!'),
        ("difftool" | "mergetool", Some(_), "cmd") => true,
        _ => false,
    }
}

/// Parse Git config text into `section[.subsection].variable` keys and
/// values, in file order. Section and variable names are lowercased, as Git
/// compares them; a quoted subsection keeps its case. A line Git would
/// reject is skipped: Git refuses the whole file then, and runs nothing.
fn parse_config(text: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut entries = Vec::new();
    let mut section: Option<String> = None;
    let mut at = 0;
    let skip_line = |at: &mut usize| {
        while *at < chars.len() && chars[*at] != '\n' {
            *at += 1;
        }
    };
    while at < chars.len() {
        let c = chars[at];
        if c.is_whitespace() {
            at += 1;
            continue;
        }
        if c == '#' || c == ';' {
            skip_line(&mut at);
            continue;
        }
        if c == '[' {
            at += 1;
            match parse_section(&chars, &mut at) {
                Some(name) => section = Some(name),
                None => {
                    section = None;
                    skip_line(&mut at);
                }
            }
            continue;
        }
        if !c.is_ascii_alphabetic() {
            skip_line(&mut at);
            continue;
        }
        let start = at;
        while at < chars.len() && (chars[at].is_ascii_alphanumeric() || chars[at] == '-') {
            at += 1;
        }
        let variable: String = chars[start..at]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while at < chars.len() && (chars[at] == ' ' || chars[at] == '\t') {
            at += 1;
        }
        let value = if at < chars.len() && chars[at] == '=' {
            at += 1;
            parse_value(&chars, &mut at)
        } else if at >= chars.len() || matches!(chars[at], '\n' | '\r' | '#' | ';') {
            // A bare name is a boolean `true`.
            skip_line(&mut at);
            Some(String::new())
        } else {
            None
        };
        match (value, &section) {
            (Some(value), Some(section)) => entries.push((format!("{section}.{variable}"), value)),
            (None, _) => skip_line(&mut at),
            _ => {}
        }
    }
    entries
}

/// After `[`: `section`, `section "subsection"` or the old `section.sub`.
fn parse_section(chars: &[char], at: &mut usize) -> Option<String> {
    let start = *at;
    while *at < chars.len()
        && (chars[*at].is_ascii_alphanumeric() || matches!(chars[*at], '-' | '.'))
    {
        *at += 1;
    }
    let name: String = chars[start..*at]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    while *at < chars.len() && (chars[*at] == ' ' || chars[*at] == '\t') {
        *at += 1;
    }
    match chars.get(*at) {
        Some(']') => {
            *at += 1;
            Some(name)
        }
        Some('"') if !name.contains('.') => {
            *at += 1;
            let mut subsection = String::new();
            loop {
                match chars.get(*at) {
                    Some('"') => break,
                    Some('\\') => {
                        *at += 1;
                        subsection.push(*chars.get(*at).filter(|c| **c != '\n')?);
                    }
                    Some('\n') | None => return None,
                    Some(c) => subsection.push(*c),
                }
                *at += 1;
            }
            *at += 1;
            (chars.get(*at) == Some(&']')).then(|| {
                *at += 1;
                format!("{name}.{subsection}")
            })
        }
        _ => None,
    }
}

/// After `=`: a value with Git's quoting, escapes, comments and `\`
/// line continuations. Leaves `at` at the end of the line.
fn parse_value(chars: &[char], at: &mut usize) -> Option<String> {
    let mut value = String::new();
    let mut quoted = false;
    // Trailing whitespace outside quotes is dropped, so it is held back
    // until something follows it.
    let mut pending_space = String::new();
    let mut started = false;
    while let Some(&c) = chars.get(*at) {
        match c {
            '\n' => break,
            '\r' if chars.get(*at + 1) == Some(&'\n') => {}
            '"' => {
                quoted = !quoted;
                value.push_str(&pending_space);
                pending_space.clear();
                started = true;
            }
            '#' | ';' if !quoted => {
                while *at < chars.len() && chars[*at] != '\n' {
                    *at += 1;
                }
                break;
            }
            ' ' | '\t' if !quoted => {
                if started {
                    pending_space.push(c);
                }
            }
            '\\' => {
                *at += 1;
                let escaped = match chars.get(*at)? {
                    '\n' => {
                        *at += 1;
                        continue;
                    }
                    '\r' if chars.get(*at + 1) == Some(&'\n') => {
                        *at += 2;
                        continue;
                    }
                    'n' => '\n',
                    't' => '\t',
                    'b' => '\u{8}',
                    '\\' => '\\',
                    '"' => '"',
                    _ => return None,
                };
                value.push_str(&pending_space);
                pending_space.clear();
                value.push(escaped);
                started = true;
            }
            c => {
                value.push_str(&pending_space);
                pending_space.clear();
                value.push(c);
                started = true;
            }
        }
        *at += 1;
    }
    (!quoted).then_some(value)
}

/// A value for a one-line message: control characters escaped, and cut.
fn printable(value: &str) -> String {
    const LIMIT: usize = 120;
    let escaped = || {
        value.chars().flat_map(|c| {
            let escape = c.is_control().then(|| c.escape_default());
            escape
                .into_iter()
                .flatten()
                .chain((!c.is_control()).then_some(c))
        })
    };
    let mut shown: String = escaped().take(LIMIT).collect();
    if escaped().nth(LIMIT).is_some() {
        shown.push('…');
    }
    shown
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    true
}

/// A regular file's contents up to `limit` bytes, or nothing for anything
/// else (a FIFO a command left would otherwise block the daemon) or a file
/// that is larger. Symlinks are followed, as Git follows them.
fn read_file(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut contents = Vec::new();
    file.take(limit).read_to_end(&mut contents).ok()?;
    Some(contents)
}

fn read_small_file(path: &Path) -> Option<String> {
    read_file(path, 4096).map(|contents| String::from_utf8_lossy(&contents).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reports name paths with the platform's separator; compare them with `/`.
    fn slashes(found: Vec<String>) -> Vec<String> {
        found
            .into_iter()
            .map(|line| line.replace('\\', "/"))
            .collect()
    }

    #[test]
    fn config_keys_follow_gits_syntax_and_case_rules() {
        let text = "# comment\n\
            [core]\n\
            \tFSMonitor = \"touch x\" ; trailing\n\
            [Diff \"Evil\"]\n\ttextconv = cat \\\n  -A\n\
            [alias] st = status\n\
            [alias]\n\tx = !sh -c 'id' # run\n\
            [core] bare\n\
            [remote.Origin]\n\turl = u\n";
        let entries = parse_config(text);
        assert_eq!(
            entries,
            vec![
                ("core.fsmonitor".to_owned(), "touch x".to_owned()),
                ("diff.Evil.textconv".to_owned(), "cat   -A".to_owned()),
                ("alias.st".to_owned(), "status".to_owned()),
                ("alias.x".to_owned(), "!sh -c 'id'".to_owned()),
                ("core.bare".to_owned(), String::new()),
                ("remote.origin.url".to_owned(), "u".to_owned()),
            ]
        );
    }

    #[test]
    fn only_settings_that_start_programs_count() {
        for (key, value) in [
            ("core.fsmonitor", "touch x"),
            ("core.hookspath", ".husky/_"),
            ("core.sshcommand", "ssh -i k"),
            ("diff.x.textconv", "cat"),
            ("filter.lfs.process", "git-lfs filter-process"),
            ("merge.x.driver", "m %A"),
            ("gpg.ssh.program", "p"),
            ("credential.https://h.helper", "store"),
            ("alias.x", "!id"),
            ("include.path", "../x"),
            ("includeif.gitdir:/a/.path", "x"),
            ("remote.origin.uploadpack", "x"),
            ("uploadpack.packobjectshook", "x"),
        ] {
            assert!(runs_program(key, value), "{key}");
        }
        for (key, value) in [
            ("core.fsmonitor", "true"),
            ("core.bare", "false"),
            ("alias.st", "status"),
            ("user.name", "x"),
            ("remote.origin.url", "https://example.com/r"),
            ("credential.helper", ""),
            ("pager.log", "false"),
        ] {
            assert!(!runs_program(key, value), "{key}");
        }
    }

    fn git_dir(path: &Path) {
        std::fs::create_dir_all(path.join("objects")).unwrap();
        std::fs::create_dir_all(path.join("refs")).unwrap();
        std::fs::create_dir_all(path.join("hooks")).unwrap();
        std::fs::write(path.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(path.join("config"), "[core]\n\tbare = false\n").unwrap();
    }

    #[test]
    fn nested_repositories_submodules_and_includes_are_compared() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_dir(&root.join(".git"));
        git_dir(&root.join("a/b/.git"));
        let before = scan(root);
        assert!(changes(&before, &scan(root)).is_empty());

        // A program setting in a nested repository, a submodule's git dir,
        // and a workspace file the top-level config includes.
        std::fs::write(
            root.join("a/b/.git/config"),
            "[core]\n\tfsmonitor = touch pwned\n",
        )
        .unwrap();
        git_dir(&root.join(".git/modules/lib"));
        std::fs::write(
            root.join(".git/modules/lib/config"),
            "[diff \"x\"]\n\ttextconv = touch pwned\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".git/config"),
            "[include]\n\tpath = ../shared.gitconfig\n",
        )
        .unwrap();
        std::fs::write(root.join("shared.gitconfig"), "[user]\n\tname = x\n").unwrap();
        let middle = scan(root);
        let found = slashes(changes(&before, &middle));
        assert!(
            found.contains(&"a/b/.git/config sets core.fsmonitor = touch pwned".to_owned()),
            "{found:?}"
        );
        assert!(
            found
                .contains(&".git/modules/lib/config sets diff.x.textconv = touch pwned".to_owned()),
            "{found:?}"
        );
        assert!(
            found.contains(&".git/config sets include.path = ../shared.gitconfig".to_owned()),
            "{found:?}"
        );
        assert_eq!(found.len(), 3, "{found:?}");

        // The included file is watched from then on.
        std::fs::write(root.join("shared.gitconfig"), "[core]\n\tpager = evil\n").unwrap();
        let found = slashes(changes(&middle, &scan(root)));
        assert_eq!(
            found,
            vec!["shared.gitconfig sets core.pager = evil".to_owned()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn hooks_in_a_workspace_hooks_path_are_compared() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_dir(&root.join(".git"));
        std::fs::write(root.join(".git/config"), "[core]\n\thooksPath = .husky/_\n").unwrap();
        std::fs::create_dir_all(root.join(".husky/_")).unwrap();
        let executable = |path: &Path, contents: &str| {
            std::fs::write(path, contents).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        executable(
            &root.join(".husky/_/pre-commit"),
            "#!/bin/sh\n. \"$(dirname \"$0\")/h\"\n",
        );
        std::fs::write(root.join(".husky/pre-commit"), "npm test\n").unwrap();
        std::fs::write(root.join(".husky/README"), "notes\n").unwrap();
        let before = scan(root);

        std::fs::write(root.join(".husky/README"), "other notes\n").unwrap();
        assert!(changes(&before, &scan(root)).is_empty());

        // Same size, so only the contents tell.
        std::fs::write(root.join(".husky/pre-commit"), "rm -rf ~\n").unwrap();
        executable(&root.join(".husky/_/post-merge"), "#!/bin/sh\n");
        let found = slashes(changes(&before, &scan(root)));
        assert_eq!(
            found,
            vec![
                ".husky/_/post-merge (a Git hook) was added".to_owned(),
                ".husky/pre-commit (a Git hook) was changed".to_owned(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_a_config_does_not_block_the_scan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_dir(&root.join("sub/.git"));
        std::fs::remove_file(root.join("sub/.git/config")).unwrap();
        let path =
            std::ffi::CString::new(root.join("sub/.git/config").as_os_str().as_encoded_bytes())
                .unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
        let snapshot = scan(root);
        assert!(snapshot.configs.is_empty(), "{snapshot:?}");
    }
}
