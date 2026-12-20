use std::collections::BTreeMap;

use brazier_storage::db::Database;
use serde::Serialize;
use serde_json::{Value, json};

use super::RunSummary;

const MAX_FILES: usize = 32;
const MAX_COMMANDS: usize = 8;

#[derive(Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChildReport {
    pub agent_id: String,
    #[serde(default)]
    pub child_run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    pub status: String,
    pub summary: String,
    pub files_changed: Vec<String>,
    commands_run: Vec<String>,
    verification: Vec<Value>,
    failures: Vec<String>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merged: bool,
    // Keep the complete list for detecting overlaps beyond the display limit.
    #[serde(skip)]
    pub(crate) all_paths: Vec<String>,
}

fn clip(mut text: String, limit: usize, truncated: &mut bool) -> String {
    if let Some((index, _)) = text.char_indices().nth(limit) {
        text.truncate(index);
        text.push('…');
        *truncated = true;
    }
    text
}

fn paths_for_display<'a>(
    paths: impl Iterator<Item = &'a String>,
    truncated: &mut bool,
) -> Vec<String> {
    // Never publish a partial filename as if it were a real path.
    let mut shown = Vec::new();
    for path in paths {
        if path.len() > 512 || shown.len() >= MAX_FILES {
            *truncated = true;
        } else {
            shown.push(path.clone());
        }
    }
    shown
}

fn verification_command(command: &str) -> bool {
    let mut words = command.split_whitespace();
    let program = words
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default();
    match program {
        "cargo" => matches!(words.next(), Some("test" | "check" | "clippy")),
        "go" => words.next() == Some("test"),
        "npm" | "yarn" | "pnpm" | "bun" | "uv" => {
            let mut task = words.next();
            if task == Some("run") {
                task = words.next();
            }
            matches!(
                task,
                Some("test" | "lint" | "check" | "pytest" | "typecheck")
            )
        }
        "python" | "python3" => {
            words.next() == Some("-m") && matches!(words.next(), Some("pytest" | "unittest"))
        }
        "pytest" | "jest" | "vitest" => true,
        _ => false,
    }
}

impl ChildReport {
    pub fn record_paths(&mut self, paths: Vec<String>) {
        for path in paths {
            if !self.all_paths.contains(&path) {
                self.all_paths.push(path);
            }
        }
        self.files_changed = paths_for_display(self.all_paths.iter(), &mut self.truncated);
    }
    pub fn new(status: &str, summary: String, events: &[Value]) -> Self {
        let mut run = RunSummary::default();
        observe(&mut run, events);
        Self::from_run(status, summary, run)
    }

    fn from_run(status: &str, summary: String, mut run: RunSummary) -> Self {
        let mut truncated =
            run.commands_run.len() > MAX_COMMANDS || run.failures.len() > MAX_COMMANDS;
        let files_changed = paths_for_display(run.files_changed.iter(), &mut truncated);
        let mut verification = Vec::new();
        for call in &run.tool_call_list {
            let check = match call["tool"].as_str() {
                Some("bash" | "shell_run") => call["args"]["command"]
                    .as_str()
                    .filter(|command| verification_command(command)),
                Some(
                    tool @ ("project_test" | "project_build" | "project_lint" | "project_typecheck"
                    | "git_diff_check"),
                ) => Some(tool),
                _ => None,
            };
            if let Some(command) = check {
                if verification.len() == MAX_COMMANDS {
                    truncated = true;
                    break;
                }
                verification.push(json!({
                    "command": clip(command.into(), 256, &mut truncated),
                    "status": call["status"],
                    "exitCode": call["exitCode"],
                }));
            }
        }
        run.failures.truncate(MAX_COMMANDS);
        Self {
            agent_id: String::new(),
            child_run_id: String::new(),
            worktree_path: None,
            status: status.into(),
            summary: clip(summary, 3000, &mut truncated),
            commands_run: run
                .commands_run
                .into_iter()
                .take(MAX_COMMANDS)
                .map(|command| clip(command, 256, &mut truncated))
                .collect(),
            verification,
            failures: run
                .failures
                .into_iter()
                .map(|line| clip(line, 256, &mut truncated))
                .collect(),
            files_changed,
            all_paths: run.files_changed,
            truncated,
            merged: false,
        }
    }
}

fn observe(run: &mut RunSummary, events: &[Value]) {
    for event in events {
        let kind = event["type"].as_str().unwrap_or_default();
        run.observe(kind, event);
        if matches!(kind, "tool-completed" | "tool-failed")
            && event["exitCode"].is_number()
            && let Some(entry) = run.tool_entry_mut(event)
        {
            entry["exitCode"] = event["exitCode"].clone();
        }
    }
}

pub(crate) async fn load(
    db: &Database,
    run_id: &str,
    status: &str,
    summary: String,
) -> anyhow::Result<ChildReport> {
    let mut run = RunSummary::default();
    let mut after = 0;
    loop {
        let page = db.agent_run_events(run_id, after).await?;
        let Some(last) = page.last() else { break };
        after = last["sequence"]
            .as_i64()
            .filter(|&n| n > after)
            .ok_or_else(|| anyhow::anyhow!("Invalid child event sequence"))?;
        observe(&mut run, &page);
    }
    Ok(ChildReport::from_run(status, summary, run))
}

#[derive(Default)]
pub(crate) struct Changes {
    owners: BTreeMap<String, Vec<String>>,
    integrated: std::collections::BTreeSet<String>,
}

impl Changes {
    pub fn record(&mut self, report: &ChildReport) {
        let id = &report.agent_id;
        for path in &report.all_paths {
            let path = path.trim_start_matches("./");
            if report.worktree_path.is_none() || report.merged {
                self.integrated.insert(path.into());
            }
            let agents = self.owners.entry(path.into()).or_default();
            if !agents.contains(id) {
                agents.push(id.clone());
            }
        }
    }
    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.integrated.iter()
    }

    pub fn batch(&self, reports: &[ChildReport], parent_paths: &[String]) -> Value {
        let mut truncated = reports.iter().any(|report| report.truncated);
        let owners = &self.owners;
        let parent = parent_paths
            .iter()
            .map(|p| p.trim_start_matches("./"))
            .collect::<std::collections::HashSet<_>>();
        let changed = paths_for_display(self.paths(), &mut truncated);
        let conflicts = paths_for_display(
            owners
                .iter()
                .filter(|(path, ids)| ids.len() > 1 || parent.contains(path.as_str()))
                .map(|(path, _)| path),
            &mut truncated,
        )
        .into_iter()
        .map(|path| {
            let mut agents = owners[&path].clone();
            if parent.contains(path.as_str()) {
                agents.push("parent".into());
            }
            json!({"path":path,"agents":agents})
        })
        .collect::<Vec<_>>();
        json!({"reports":reports,"changedPaths":changed,"conflicts":conflicts,"truncated":truncated})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_observed_checks_and_failures() {
        let report = ChildReport::new(
            "completed",
            "done".into(),
            &[
                json!({"type":"tool-started","tool":"bash","toolCallId":"1","args":{"command":"cargo test"}}),
                json!({"type":"tool-completed","tool":"bash","toolCallId":"1","exitCode":0}),
                json!({"type":"tool-started","tool":"bash","toolCallId":"2","args":{"command":"echo test"}}),
                json!({"type":"tool-failed","tool":"bash","toolCallId":"2","error":"denied\nmore"}),
                json!({"type":"tool-started","tool":"project_test","toolCallId":"3"}),
                json!({"type":"tool-failed","tool":"project_test","toolCallId":"3","exitCode":1,"error":"failed"}),
            ],
        );
        assert_eq!(report.commands_run, ["cargo test", "echo test"]);
        assert_eq!(
            report.verification,
            [
                json!({"command":"cargo test","status":"completed","exitCode":0}),
                json!({"command":"project_test","status":"failed","exitCode":1})
            ]
        );
        assert_eq!(report.failures, ["bash: denied", "project_test: failed"]);
    }

    #[test]
    fn detects_conflicts_even_when_reports_are_clipped() {
        let mut paths: Vec<_> = (0..MAX_FILES).map(|n| format!("a{n}")).collect();
        paths.push("./shared".into());
        let mut first = ChildReport::new(
            "failed",
            "✓".repeat(4000),
            &[json!({"type":"tool-completed","changedPaths":paths})],
        );
        assert!(first.summary.ends_with('…'));
        let mut second = ChildReport::new(
            "completed",
            String::new(),
            &[json!({"type":"tool-completed","changedPaths":["shared","shared"]})],
        );
        first.agent_id = "1".into();
        second.agent_id = "2".into();
        let mut changes = Changes::default();
        changes.record(&first);
        changes.record(&second);
        let batch = changes.batch(&[second], &["shared".into(), "unrelated".into()]);
        assert_eq!(batch["truncated"], true);
        assert_eq!(batch["changedPaths"].as_array().unwrap().len(), MAX_FILES);
        assert_eq!(
            batch["conflicts"],
            json!([{"path":"shared","agents":["1","2","parent"]}])
        );
    }
}
