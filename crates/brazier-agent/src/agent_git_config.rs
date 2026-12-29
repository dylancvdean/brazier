//! `git_config`: the one way an agent changes a repository's Git config.
//!
//! The sandbox keeps `.git/config`, `.git/hooks`, `.git/info` and
//! `.git/commondir` read-only, because Git runs commands named there (clean
//! and smudge filters, `core.fsmonitor`, hooks, `core.sshCommand`) whenever
//! anyone uses the repository, Brazier and the user included. Agents still
//! need to add a remote or set the commit author, so this tool makes such a
//! change on the host, after the user approves the exact command every time.
//!
//! Only keys that name data are accepted. A key or value that could make Git
//! run a program is refused before the approval is ever shown.

use std::path::Path;

use anyhow::{Context, bail, ensure};
use serde_json::Value;

/// A validated change, ready to show for approval and to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitConfigChange {
    /// Arguments after `git`, without the hardening options.
    pub args: Vec<String>,
}

impl GitConfigChange {
    /// The command as the approval shows it.
    pub fn command_line(&self) -> String {
        std::iter::once("git".to_owned())
            .chain(self.args.iter().map(|argument| display_argument(argument)))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn display_argument(argument: &str) -> String {
    if !argument.is_empty()
        && argument
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@+=,~".contains(c))
    {
        argument.to_owned()
    } else {
        format!("'{}'", argument.replace('\'', "'\\''"))
    }
}

/// Read and check a `git_config` call. Refuses anything outside the
/// allow-list, so an unsafe change never reaches an approval prompt.
pub fn parse(arguments: &Value) -> anyhow::Result<GitConfigChange> {
    let text = |field: &str| {
        arguments
            .get(field)
            .and_then(Value::as_str)
            .with_context(|| format!("`{field}` is required"))
    };
    let action = text("action")?;
    let args = match action {
        "set" => {
            let key = text("key")?;
            let value = text("value")?;
            let key = check_key(key)?;
            check_value(&key, value)?;
            vec![
                "config".to_owned(),
                "--local".to_owned(),
                key,
                value.to_owned(),
            ]
        }
        "unset" => {
            let key = check_key(text("key")?)?;
            vec![
                "config".to_owned(),
                "--local".to_owned(),
                "--unset-all".to_owned(),
                key,
            ]
        }
        "add_remote" => {
            let name = text("name")?;
            let url = text("url")?;
            check_name(name, "remote name")?;
            check_url(url)?;
            vec![
                "remote".to_owned(),
                "add".to_owned(),
                "--".to_owned(),
                name.to_owned(),
                url.to_owned(),
            ]
        }
        other => bail!("unknown action `{other}`; use set, unset or add_remote"),
    };
    Ok(GitConfigChange { args })
}

/// The keys an agent may change, with Git's case rules: the section and the
/// variable name are case-insensitive, a subsection is not.
fn check_key(key: &str) -> anyhow::Result<String> {
    let refuse = || {
        anyhow::anyhow!(
            "`{key}` cannot be changed by an agent. Allowed: user.name, user.email, \
             pull.rebase, push.default, init.defaultBranch, remote.<name>.url, \
             remote.<name>.pushurl, remote.<name>.fetch, remote.<name>.push, \
             branch.<name>.remote, branch.<name>.merge and branch.<name>.rebase."
        )
    };
    let (section, rest) = key.split_once('.').ok_or_else(refuse)?;
    let section = section.to_ascii_lowercase();
    match rest.rsplit_once('.') {
        None => {
            let variable = rest.to_ascii_lowercase();
            let allowed = matches!(
                (section.as_str(), variable.as_str()),
                ("user", "name" | "email")
                    | ("pull", "rebase")
                    | ("push", "default")
                    | ("init", "defaultbranch")
            );
            ensure!(allowed, refuse());
            Ok(format!("{section}.{variable}"))
        }
        Some((subsection, variable)) => {
            let variable = variable.to_ascii_lowercase();
            let allowed = matches!(
                (section.as_str(), variable.as_str()),
                ("remote", "url" | "pushurl" | "fetch" | "push")
                    | ("branch", "remote" | "merge" | "rebase")
            );
            ensure!(allowed, refuse());
            check_name(
                subsection,
                if section == "remote" {
                    "remote name"
                } else {
                    "branch name"
                },
            )?;
            Ok(format!("{section}.{subsection}.{variable}"))
        }
    }
}

fn check_name(name: &str, what: &str) -> anyhow::Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 200
            && !name.starts_with(['-', '.'])
            && !name.contains("..")
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)),
        "`{name}` is not an acceptable {what}"
    );
    Ok(())
}

fn check_value(key: &str, value: &str) -> anyhow::Result<()> {
    ensure!(
        !value.chars().any(char::is_control),
        "the value for `{key}` must be one line of text"
    );
    ensure!(
        !value.starts_with('-'),
        "the value for `{key}` must not start with `-`"
    );
    let variable = key.rsplit('.').next().unwrap_or_default();
    match (key.split('.').next().unwrap_or_default(), variable) {
        ("user", _) => ensure!(
            !value.trim().is_empty() && value.len() <= 200,
            "`{key}` must be 1 to 200 characters"
        ),
        ("pull", "rebase") | ("branch", "rebase") => ensure!(
            matches!(value, "true" | "false" | "merges"),
            "`{key}` must be true, false or merges"
        ),
        ("push", "default") => ensure!(
            matches!(
                value,
                "nothing" | "current" | "upstream" | "simple" | "matching"
            ),
            "`{key}` must be nothing, current, upstream, simple or matching"
        ),
        ("init", _) | ("branch", "merge") | ("branch", "remote") => {
            check_name(value, "branch or remote name")?
        }
        ("remote", "url" | "pushurl") => check_url(value)?,
        ("remote", "fetch" | "push") => check_refspec(value)?,
        _ => bail!("`{key}` cannot be changed by an agent"),
    }
    Ok(())
}

/// A remote URL Git reaches without running a helper the URL names. The
/// `ext::` and `fd::` transports, and any other `<helper>::` form, run or
/// talk to a program, so they are refused.
fn check_url(url: &str) -> anyhow::Result<()> {
    ensure!(
        !url.is_empty()
            && url.len() <= 2048
            && !url.starts_with('-')
            && !url.chars().any(|c| c.is_control() || c.is_whitespace()),
        "`{url}` is not an acceptable remote URL"
    );
    let lower = url.to_ascii_lowercase();
    let scheme = ["https://", "http://", "ssh://", "git://", "file://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme));
    let local = url.starts_with('/') || url.starts_with("./") || url.starts_with("../");
    // `user@host:path` or `host:path`, with no `::` helper and no scheme.
    let scp = !url.contains("://")
        && url.split_once(':').is_some_and(|(host, path)| {
            !host.is_empty()
                && !path.is_empty()
                && !path.starts_with(':')
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
        });
    ensure!(
        !url.contains("::") && (scheme || local || scp),
        "`{url}` is not an acceptable remote URL: use https://, ssh://, git@host:path or a local path"
    );
    Ok(())
}

fn check_refspec(refspec: &str) -> anyhow::Result<()> {
    let body = refspec.strip_prefix('+').unwrap_or(refspec);
    let (source, destination) = body.split_once(':').unwrap_or((body, ""));
    let part = |part: &str| {
        part.is_empty()
            || (part.starts_with("refs/")
                && !part.contains("..")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./*".contains(c)))
    };
    ensure!(
        !source.is_empty() && part(source) && part(destination),
        "`{refspec}` is not an acceptable refspec"
    );
    Ok(())
}

/// Options that keep Brazier's own Git from running anything a repository
/// names: hooks and fsmonitor are off, and submodules are not entered.
pub fn hardening_args() -> Vec<String> {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    vec![
        "-c".to_owned(),
        format!("core.hooksPath={null}"),
        "-c".to_owned(),
        "core.fsmonitor=false".to_owned(),
        "-c".to_owned(),
        "submodule.recurse=false".to_owned(),
    ]
}

/// Run an approved change on the host, in `repository`.
pub async fn run(repository: &Path, change: &GitConfigChange) -> anyhow::Result<String> {
    let mut command = brazier_protocol::desktop::background_command("git");
    command
        .args(hardening_args())
        .args(&change.args)
        .current_dir(repository)
        .stdin(std::process::Stdio::null());
    let output = tokio::process::Command::from(command)
        .output()
        .await
        .context("run git")?;
    ensure!(
        output.status.success(),
        "{} failed: {}",
        change.command_line(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(format!("Ran `{}`.", change.command_line()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(key: &str, value: &str) -> anyhow::Result<GitConfigChange> {
        parse(&json!({"action":"set","key":key,"value":value}))
    }

    #[test]
    fn data_keys_are_accepted() {
        let change = set("remote.origin.url", "https://github.com/a/b.git").unwrap();
        assert_eq!(
            change.command_line(),
            "git config --local remote.origin.url https://github.com/a/b.git"
        );
        assert!(set("user.email", "dev@example.com").is_ok());
        assert!(set("User.Name", "Dana Lee").is_ok());
        assert!(set("remote.upstream.url", "git@github.com:a/b.git").is_ok());
        assert!(set("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*").is_ok());
        assert!(set("branch.main.merge", "refs/heads/main").is_ok());
        assert!(set("pull.rebase", "true").is_ok());
        let add = parse(&json!({"action":"add_remote","name":"fork","url":"ssh://git@host/x.git"}))
            .unwrap();
        assert_eq!(
            add.args,
            ["remote", "add", "--", "fork", "ssh://git@host/x.git"]
        );
    }

    #[test]
    fn keys_and_values_that_run_programs_are_refused() {
        for key in [
            "filter.x.clean",
            "filter.x.smudge",
            "diff.x.textconv",
            "merge.x.driver",
            "core.fsmonitor",
            "core.hooksPath",
            "core.sshCommand",
            "core.pager",
            "core.editor",
            "core.askPass",
            "credential.helper",
            "gpg.program",
            "sequence.editor",
            "alias.st",
            "include.path",
            "includeIf.gitdir:/x.path",
            "url.ext::sh.insteadOf",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "remote.origin.proxy",
            "protocol.ext.allow",
            "core.worktree",
        ] {
            assert!(set(key, "x").is_err(), "{key} must be refused");
        }
        for url in [
            "ext::sh -c touch% /tmp/pwned",
            "fd::7",
            "transport::https://x",
            "-uhttps://x",
            "https://x\nfilter",
            "",
            "C:",
        ] {
            assert!(
                set("remote.origin.url", url).is_err(),
                "{url:?} must be refused"
            );
            assert!(
                parse(&json!({"action":"add_remote","name":"x","url":url})).is_err(),
                "{url:?} must be refused"
            );
        }
        assert!(set("remote.--upload-pack=x.url", "https://x").is_err());
        assert!(set("remote.origin.fetch", "refs/heads/*:../../x").is_err());
        assert!(set("user.name", "--global").is_err());
        assert!(set("pull.rebase", "interactive").is_err());
        assert!(parse(&json!({"action":"add_remote","name":"-x","url":"https://x"})).is_err());
        assert!(parse(&json!({"action":"replace","key":"user.name"})).is_err());
    }

    #[tokio::test]
    async fn an_approved_change_is_written_to_the_local_config() {
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI must have git for this test"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let change = parse(
            &json!({"action":"add_remote","name":"origin","url":"https://example.com/r.git"}),
        )
        .unwrap();
        run(dir.path(), &change).await.unwrap();
        let config = std::fs::read_to_string(dir.path().join(".git/config")).unwrap();
        assert!(
            config.contains("url = https://example.com/r.git"),
            "{config}"
        );
    }
}
