//! Commands the host owner runs around agent work. They come only from
//! Brazier's own settings, never from a workspace, and run outside the sandbox.

use std::{path::Path, process::Stdio, time::Duration};

use serde_json::Value;
use tokio::io::AsyncWriteExt;

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_OUTPUT_CHARS: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// Before a tool runs. A failing hook stops the tool.
    Before,
    /// After a tool succeeds. What the hook prints is added to the result.
    After,
    /// After the agent finishes a turn.
    Finish,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    event: HookEvent,
    tool: Option<String>,
    command: String,
}

/// Read one hook per line: `before bash: command`, `after edit: command`,
/// `after: command` for every tool, or `finish: command`.
pub fn parse(text: &str) -> Result<Vec<Hook>, String> {
    let mut hooks = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let error = || {
            format!(
                "Hook on line {} must look like “after edit: command”, using before, after or finish.",
                index + 1
            )
        };
        let (head, command) = line.split_once(':').ok_or_else(error)?;
        let mut head = head.split_whitespace();
        let event = match head.next() {
            Some("before") => HookEvent::Before,
            Some("after") => HookEvent::After,
            Some("finish") => HookEvent::Finish,
            _ => return Err(error()),
        };
        let tool = head.next().map(str::to_owned);
        let command = command.trim();
        if command.is_empty()
            || head.next().is_some()
            || (event == HookEvent::Finish && tool.is_some())
        {
            return Err(error());
        }
        hooks.push(Hook {
            event,
            tool,
            command: command.to_owned(),
        });
    }
    Ok(hooks)
}

/// Run the hooks for one event in order. `Err` carries the first failure of a
/// `before` hook; other failures are reported in the text.
pub async fn run(
    hooks: &[Hook],
    event: HookEvent,
    tool: Option<&str>,
    workspace: &Path,
    input: &Value,
) -> Result<String, String> {
    let mut report = String::new();
    for hook in hooks.iter().filter(|hook| {
        hook.event == event && hook.tool.as_deref().is_none_or(|name| Some(name) == tool)
    }) {
        match run_one(&hook.command, workspace, input).await {
            Ok(output) => add(&mut report, &output),
            Err(problem) => {
                let problem = format!("Hook `{}` failed: {problem}", hook.command);
                if event == HookEvent::Before {
                    return Err(problem);
                }
                add(&mut report, &problem);
            }
        }
    }
    Ok(report)
}

fn add(report: &mut String, text: &str) {
    if !report.is_empty() && !text.is_empty() {
        report.push('\n');
    }
    report.push_str(text);
}

async fn run_one(command: &str, workspace: &Path, input: &Value) -> Result<String, String> {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    #[cfg(feature = "execution")]
    let mut process = brazier_runtime::runtime_process::command(shell);
    #[cfg(not(feature = "execution"))]
    let mut process =
        tokio::process::Command::from(brazier_protocol::desktop::background_command(shell));
    let mut child = process
        .arg(flag)
        .arg(command)
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| error.to_string())?;
    let stdin = child.stdin.take();
    let input = input.to_string();
    let work = async {
        let write = async {
            if let Some(mut stdin) = stdin {
                // A hook that ignores its input closes the pipe early.
                let _ = stdin.write_all(input.as_bytes()).await;
            }
        };
        tokio::join!(write, child.wait_with_output()).1
    };
    let output = tokio::time::timeout(TIMEOUT, work)
        .await
        .map_err(|_| "it took longer than 60 seconds".to_owned())?
        .map_err(|error| error.to_string())?;
    let text = |bytes: &[u8]| -> String {
        String::from_utf8_lossy(bytes)
            .trim()
            .chars()
            .take(MAX_OUTPUT_CHARS)
            .collect()
    };
    if output.status.success() {
        return Ok(text(&output.stdout));
    }
    let mut problem = text(&output.stderr);
    if problem.is_empty() {
        problem = text(&output.stdout);
    }
    if problem.is_empty() {
        problem = output.status.to_string();
    }
    Err(problem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hooks_are_read_one_per_line() {
        let hooks =
            parse("# format\nafter edit: fmt: fast\nbefore: check\nfinish: say done").unwrap();
        assert_eq!(hooks.len(), 3);
        assert_eq!(hooks[0].tool.as_deref(), Some("edit"));
        assert_eq!(hooks[0].command, "fmt: fast");
        for bad in [
            "after edit",
            "later: x",
            "after:",
            "finish edit: x",
            "after a b: x",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn before_hooks_block_and_after_hooks_add_output() {
        let hooks = parse(
            "before bash: grep -q forbidden && { echo no way >&2; exit 1; } || true\n\
             after edit: echo formatted\nafter edit: echo broken; false",
        )
        .unwrap();
        let dir = std::env::temp_dir();
        let run = |event, tool, input| {
            let (hooks, dir) = (hooks.clone(), dir.clone());
            async move { run(&hooks, event, Some(tool), &dir, &input).await }
        };
        let blocked = run(HookEvent::Before, "bash", json!({"command":"forbidden"})).await;
        assert!(blocked.unwrap_err().ends_with("no way"));
        assert_eq!(
            run(HookEvent::Before, "bash", json!({"command":"ls"})).await,
            Ok(String::new())
        );
        assert_eq!(
            run(HookEvent::Before, "edit", json!("forbidden")).await,
            Ok(String::new())
        );
        let after = run(HookEvent::After, "edit", json!({})).await.unwrap();
        assert!(
            after.starts_with("formatted") && after.ends_with("broken"),
            "{after}"
        );
    }
}
