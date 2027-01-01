//! Execution broker for agent tools.
//!
//! Every agent tool call in the application funnels through [`execute`]. The
//! broker validates arguments, asks the policy layer what is allowed, runs the
//! work in the sandbox (or, once approved, on the host), bounds the output, and
//! records what happened. The agent runtime never touches the filesystem, a
//! shell, or any host API by itself.

#[cfg(windows)]
use std::fs::OpenOptions;
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use serde_json::{Value, json};
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader,
    },
    process::{Child, Command},
    sync::{Mutex, Notify, mpsc},
};
use uuid::Uuid;

use crate::{
    agent_policy::{self, PolicyDecision, PolicyRequest, is_inside, tool_spec},
    agent_sandbox::{
        SandboxBackend, SandboxBackendCapabilities, SandboxBackendKind, SandboxProfile,
        SandboxRequest, credential_paths, data_dir_paths,
    },
};
use brazier_protocol::agent_types::{
    AgentEnvironment, AgentSessionRecord, ApprovalScope, ApprovalStatus, SandboxDescription,
    ToolExecRequest, ToolExecResponse, ToolExecStatus, ToolImage, ToolRiskLevel, arguments_hash,
};
use brazier_storage::agent_store::{NewApproval, NewToolExecution};

/// Characters of tool output handed back to the model. Anything longer is
/// truncated in the middle and preserved in full as an artifact.
#[path = "agent_exec_pi.rs"]
mod pi;

const MAX_MODEL_OUTPUT_CHARS: usize = 24_000;
/// Bytes of a file `fs_read` will return without an explicit range.
const MAX_READ_BYTES: usize = 512 * 1024;
/// Bytes of output retained per background process.
const MAX_PROCESS_BUFFER_BYTES: usize = 1024 * 1024;
/// A command's output is kept up to this many bytes from its start and as many
/// from its end; what lies between is dropped.
const OUTPUT_KEEP_BYTES: usize = 4 * 1024 * 1024;
/// Streaming a command's output to the run stops after this many bytes.
const OUTPUT_STREAM_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_SHELL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_SHELL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_SEARCH_RESULTS: usize = 200;
/// Directories skipped by `fs_search` and deep `fs_list` walks.
const SKIPPED_DIRECTORIES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "out",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".turbo",
    ".cargo-home",
    ".uv-cache",
];

/// Shared broker state: the detected sandbox, background processes, and the
/// wake-up signal that unblocks approval waiters.
pub struct AgentBroker {
    backend: SandboxBackend,
    processes: Mutex<HashMap<String, BackgroundProcess>>,
    /// Signalled whenever any approval is decided, so long-polls return fast.
    approvals_changed: Arc<Notify>,
    /// What made Git run programs in each session's workspace when its last
    /// command ended, to catch what a background command changes later.
    git_baselines: std::sync::Mutex<HashMap<(String, PathBuf), crate::agent_git_watch::Snapshot>>,
}

struct BackgroundProcess {
    session_id: String,
    command: String,
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<tokio::process::ChildStdin>>>,
    output: Arc<Mutex<String>>,
    started: Instant,
}

impl AgentBroker {
    pub fn new() -> Self {
        Self {
            backend: SandboxBackend::detect(),
            processes: Mutex::new(HashMap::new()),
            approvals_changed: Arc::new(Notify::new()),
            git_baselines: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn backend(&self) -> &SandboxBackend {
        &self.backend
    }

    pub fn capabilities(&self) -> SandboxBackendCapabilities {
        self.backend.capabilities()
    }

    /// Wake every approval waiter; called after a decision is recorded.
    pub fn notify_approvals(&self) {
        self.approvals_changed.notify_waiters();
    }

    pub fn approvals_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.approvals_changed)
    }

    /// Terminate every background process for a session.
    pub async fn terminate_session_processes(&self, session_id: &str) -> usize {
        let mut processes = self.processes.lock().await;
        let ids: Vec<String> = processes
            .iter()
            .filter(|(_, process)| process.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        let mut terminated = 0;
        for id in ids {
            if let Some(process) = processes.remove(&id) {
                let mut child = process.child.lock().await;
                kill_process_tree(&mut child);
                terminated += 1;
            }
        }
        terminated
    }
}

impl Default for AgentBroker {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything the broker needs that lives outside itself.
pub struct BrokerContext<'a> {
    pub broker: &'a AgentBroker,
    pub db: &'a brazier_storage::db::Database,
    pub data_dir: &'a Path,
    pub session: &'a AgentSessionRecord,
    /// Runs `computer_use`; `None` where there is no Computer Use broker.
    pub computer: Option<&'a crate::computer_exec::ComputerBroker>,
    /// The host owner's rules for shell commands.
    pub command_rules: &'a [crate::agent_rules::CommandRule],
}

/// Resolved, validated environment for one call.
struct CallPlan {
    environment: AgentEnvironment,
    profile: SandboxProfile,
    sandbox: SandboxDescription,
    approval_id: Option<String>,
}

/// Run one tool call end to end: policy, execution, bookkeeping.
pub async fn execute(
    context: &BrokerContext<'_>,
    request: &ToolExecRequest,
) -> anyhow::Result<ToolExecResponse> {
    execute_inner(context, request, None).await
}

/// Execute a tool while forwarding incremental output when the tool supports it.
///
/// The final response remains authoritative and is still bounded, persisted,
/// and recorded exactly like a non-streamed execution. At present `shell_run`
/// is the only foreground tool that emits chunks.
pub async fn execute_streaming(
    context: &BrokerContext<'_>,
    request: &ToolExecRequest,
    output: mpsc::UnboundedSender<String>,
) -> anyhow::Result<ToolExecResponse> {
    execute_inner(context, request, Some(output)).await
}

async fn execute_inner(
    context: &BrokerContext<'_>,
    request: &ToolExecRequest,
    output: Option<mpsc::UnboundedSender<String>>,
) -> anyhow::Result<ToolExecResponse> {
    let started = Instant::now();
    let Some(spec) = tool_spec(&request.tool) else {
        return Ok(denied(
            request,
            context.broker.backend().describe_host(None),
            ToolRiskLevel::Safe,
            format!("Unknown tool `{}`.", request.tool),
            started,
        ));
    };

    let workspace = workspace_root(context.session)?;
    let requested_environment = request.environment.unwrap_or(AgentEnvironment::Sandbox);
    let grants = context.db.session_grants(&context.session.id).await?;

    // A previously granted approval short-circuits the prompt, but only for the
    // exact call it was issued for.
    let plan = if let Some(approval_id) = &request.approval_id {
        match validate_approval(context, request, approval_id).await? {
            Ok(plan) => plan,
            Err(reason) => {
                let sandbox = context.broker.backend().describe_host(workspace.as_deref());
                let response = denied(request, sandbox, spec.risk, reason, started);
                record(context, request, &response, spec.risk).await?;
                return Ok(response);
            }
        }
    } else {
        let decision = agent_policy::decide(&PolicyRequest {
            tool: &request.tool,
            arguments: &request.arguments,
            requested_environment,
            permission_mode: context.session.permission_mode,
            permission_settings: context.session.permission_settings,
            workspace: workspace.as_deref(),
            backend: context.broker.backend(),
            session_grants: &grants,
            command_rules: context.command_rules,
            reason: request.reason.as_deref(),
            data_dir: context.data_dir,
        });

        match decision {
            PolicyDecision::Deny { reason } => {
                let sandbox = context
                    .broker
                    .backend()
                    .describe(SandboxProfile::Workspace, workspace.as_deref());
                let response = denied(request, sandbox, spec.risk, reason, started);
                record(context, request, &response, spec.risk).await?;
                return Ok(response);
            }
            PolicyDecision::RequireApproval {
                environment,
                profile,
                elevation,
                scope_key,
                allow_session_scope,
                summary,
            } => {
                let sandbox = if environment == AgentEnvironment::Host {
                    context.broker.backend().describe_host(workspace.as_deref())
                } else {
                    context
                        .broker
                        .backend()
                        .describe(profile, workspace.as_deref())
                };
                let approval = context
                    .db
                    .create_approval(NewApproval {
                        session_id: context.session.id.clone(),
                        tool: request.tool.clone(),
                        arguments_hash: arguments_hash(&request.tool, &request.arguments),
                        arguments: request.arguments.clone(),
                        environment,
                        risk: spec.risk,
                        scope_key,
                        allow_session_scope,
                        elevation,
                        sandbox: sandbox.clone(),
                        summary,
                    })
                    .await?;
                return Ok(ToolExecResponse {
                    status: ToolExecStatus::ApprovalRequired,
                    tool: request.tool.clone(),
                    tool_call_id: request.tool_call_id.clone(),
                    environment,
                    risk: spec.risk,
                    sandbox,
                    execution_id: None,
                    output: String::new(),
                    truncated: false,
                    artifact_id: None,
                    exit_code: None,
                    changed_paths: Vec::new(),
                    images: Vec::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    approval: Some(approval),
                    denied_reason: None,
                    warnings: Vec::new(),
                    is_error: false,
                });
            }
            PolicyDecision::Allow {
                environment,
                profile,
                ..
            } => {
                let sandbox = if environment == AgentEnvironment::Host {
                    context.broker.backend().describe_host(workspace.as_deref())
                } else {
                    context
                        .broker
                        .backend()
                        .describe(profile, workspace.as_deref())
                };
                CallPlan {
                    environment,
                    profile,
                    sandbox,
                    approval_id: None,
                }
            }
        }
    };

    // Claim a one-shot approval before starting the call. Validation and
    // execution are separate async operations, so consuming it afterwards
    // would let two concurrent requests both run on the same approval.
    if let Some(approval_id) = &plan.approval_id
        && context.db.consume_approval(approval_id).await.is_err()
    {
        let response = denied(
            request,
            plan.sandbox.clone(),
            spec.risk,
            "That approval was already used once.".to_owned(),
            started,
        );
        record(context, request, &response, spec.risk).await?;
        return Ok(response);
    }

    // Bubblewrap cannot stop a sandboxed command from creating a file that does
    // not exist yet, and `.git/commondir` would move where Git reads config
    // from. It never belongs in a checkout's own `.git`, so one that appears
    // during a sandboxed command is removed when the command ends, also behind
    // a `.git` link or `gitdir:` file. A background command can still write
    // one later, so any call first removes one it finds, before anything runs.
    let git_directory = workspace
        .as_deref()
        .and_then(crate::agent_sandbox::workspace_git_directory);
    let earlier_commondir = git_directory
        .as_ref()
        .map(|git| git.join("commondir"))
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .map(|path| remove_planted_commondir(&path));
    let planted_commondir = (plan.environment == AgentEnvironment::Sandbox && spec.executes)
        .then_some(git_directory)
        .flatten()
        .map(|git| git.join("commondir"))
        .filter(|path| std::fs::symlink_metadata(path).is_err());
    // The sandbox keeps the top-level `.git` config and hooks read-only, but a
    // command can still leave Git settings the user's own Git would run: a
    // nested repository's config, a submodule's, or a hook in a workspace
    // directory `core.hooksPath` names. Those are the user's to judge, so they
    // are reported, never removed.
    let git_watch = (plan.environment == AgentEnvironment::Sandbox
        && plan.profile.allows_workspace_writes()
        && (spec.executes || spec.risk == ToolRiskLevel::Write))
        .then_some(workspace.clone())
        .flatten();
    let mut git_changes = GitChanges::default();
    let git_before = match &git_watch {
        Some(root) => {
            let before = scan_git_programs(root).await;
            let key = (context.session.id.clone(), root.clone());
            let baseline = context
                .broker
                .git_baselines
                .lock()
                .ok()
                .and_then(|mut baselines| baselines.remove(&key));
            // Only a background command of this session could have changed
            // anything since its last command ended; otherwise it was the
            // user, whose changes are not reported.
            let background = context
                .broker
                .processes
                .lock()
                .await
                .values()
                .any(|process| process.session_id == context.session.id);
            if let Some(baseline) = baseline.filter(|_| background) {
                git_changes.earlier = crate::agent_git_watch::changes(&baseline, &before);
            }
            Some(before)
        }
        None => None,
    };

    // A panic inside a tool is reported to the model like any other failure;
    // it must not take the request, and with it the agent's turn, down.
    let outcome = {
        use futures::FutureExt;
        std::panic::AssertUnwindSafe(run_tool(
            context,
            request,
            &plan,
            workspace.as_deref(),
            output.as_ref(),
        ))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "the tool `{}` failed unexpectedly. Continue without it or try again.",
                request.tool
            ))
        })
    };
    let planted_commondir = planted_commondir
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .map(|path| remove_planted_commondir(&path));
    if let (Some(root), Some(before)) = (git_watch, git_before) {
        let after = scan_git_programs(&root).await;
        git_changes.now = crate::agent_git_watch::changes(&before, &after);
        if let Ok(mut baselines) = context.broker.git_baselines.lock() {
            baselines.insert((context.session.id.clone(), root), after);
        }
    }
    let outcome = match earlier_commondir
        .into_iter()
        .chain(planted_commondir)
        .next()
    {
        Some(note) => outcome.map(|mut outcome| {
            outcome.output.push_str("\n\n");
            outcome.output.push_str(&note);
            outcome
        }),
        None => outcome,
    };
    let mut response = match outcome {
        Ok(mut outcome) => {
            if !outcome.is_error
                && matches!(
                    request.tool.as_str(),
                    "edit" | "write" | "fs_write" | "fs_patch"
                )
            {
                for changed in &outcome.changed_paths {
                    let path = match &workspace {
                        Some(root) => root.join(changed),
                        None => PathBuf::from(changed),
                    };
                    if let Some(problem) =
                        crate::agent_checks::syntax_problem(&path, find_on_path).await
                    {
                        outcome.output.push_str(&format!(
                            "\n\n[Syntax check: {changed} does not parse. Fix it before you go on.]\n{problem}"
                        ));
                    }
                }
            }
            // The pi tools bound their own output, by pi's limits and with
            // pi's notices, so the generic head-and-tail cut is not applied.
            let (output, truncated, artifact_id) =
                if crate::agent_tools::PI_TOOLS.contains(&request.tool.as_str()) {
                    (outcome.output.clone(), false, None)
                } else {
                    bound_output(context, &outcome.output).await?
                };
            ToolExecResponse {
                status: if outcome.is_error {
                    ToolExecStatus::Failed
                } else {
                    ToolExecStatus::Completed
                },
                tool: request.tool.clone(),
                tool_call_id: request.tool_call_id.clone(),
                environment: plan.environment,
                risk: spec.risk,
                sandbox: plan.sandbox.clone(),
                execution_id: None,
                output,
                truncated,
                artifact_id,
                exit_code: outcome.exit_code,
                changed_paths: outcome.changed_paths,
                images: outcome.images,
                duration_ms: started.elapsed().as_millis() as u64,
                approval: None,
                denied_reason: None,
                warnings: Vec::new(),
                is_error: outcome.is_error,
            }
        }
        Err(error) => ToolExecResponse {
            status: ToolExecStatus::Failed,
            tool: request.tool.clone(),
            tool_call_id: request.tool_call_id.clone(),
            environment: plan.environment,
            risk: spec.risk,
            sandbox: plan.sandbox.clone(),
            execution_id: None,
            output: format!("Error: {error}"),
            truncated: false,
            artifact_id: None,
            exit_code: None,
            changed_paths: Vec::new(),
            images: Vec::new(),
            duration_ms: started.elapsed().as_millis() as u64,
            approval: None,
            denied_reason: None,
            warnings: Vec::new(),
            is_error: true,
        },
    };

    if let Some((note, warning)) = git_changes.messages() {
        response.output.push_str("\n\n");
        response.output.push_str(&note);
        response.warnings.push(warning);
    }

    let record = record(context, request, &response, spec.risk).await?;
    response.execution_id = Some(record);
    Ok(response)
}

/// Check that a supplied approval authorizes exactly this call.
async fn validate_approval(
    context: &BrokerContext<'_>,
    request: &ToolExecRequest,
    approval_id: &str,
) -> anyhow::Result<Result<CallPlan, String>> {
    let approval = match context.db.approval(approval_id).await {
        Ok(approval) => approval,
        Err(_) => return Ok(Err("That approval no longer exists.".to_owned())),
    };
    if approval.session_id != context.session.id {
        return Ok(Err("That approval belongs to another session.".to_owned()));
    }
    match approval.status {
        ApprovalStatus::Approved => {}
        ApprovalStatus::Pending => {
            return Ok(Err("That approval has not been answered yet.".to_owned()));
        }
        ApprovalStatus::Denied => {
            return Ok(Err(format!(
                "The user denied this action.{}",
                approval
                    .note
                    .as_deref()
                    .map(|note| format!(" Note: {note}"))
                    .unwrap_or_default()
            )));
        }
        ApprovalStatus::Expired => {
            return Ok(Err("That approval expired before it was used.".to_owned()));
        }
        ApprovalStatus::Consumed => {
            return Ok(Err("That approval was already used once.".to_owned()));
        }
    }
    if approval.tool != request.tool
        || approval.arguments_hash != arguments_hash(&request.tool, &request.arguments)
    {
        return Ok(Err(
            "That approval was granted for a different call. Ask again.".to_owned(),
        ));
    }

    let workspace = workspace_root(context.session)?;
    let profile =
        SandboxProfile::parse(&approval.sandbox.profile).unwrap_or(SandboxProfile::Workspace);
    let sandbox = if approval.environment == AgentEnvironment::Host {
        context.broker.backend().describe_host(workspace.as_deref())
    } else {
        context
            .broker
            .backend()
            .describe(profile, workspace.as_deref())
    };
    // A session-scoped grant stays valid; a one-shot approval is consumed after
    // the call runs.
    let approval_id = (approval.scope != Some(ApprovalScope::Session)).then(|| approval.id.clone());
    Ok(Ok(CallPlan {
        environment: approval.environment,
        profile,
        sandbox,
        approval_id,
    }))
}

fn denied(
    request: &ToolExecRequest,
    sandbox: SandboxDescription,
    risk: ToolRiskLevel,
    reason: String,
    started: Instant,
) -> ToolExecResponse {
    ToolExecResponse {
        status: ToolExecStatus::Denied,
        tool: request.tool.clone(),
        tool_call_id: request.tool_call_id.clone(),
        environment: request.environment.unwrap_or(AgentEnvironment::Sandbox),
        risk,
        sandbox,
        execution_id: None,
        output: format!("Refused: {reason}"),
        truncated: false,
        artifact_id: None,
        exit_code: None,
        changed_paths: Vec::new(),
        images: Vec::new(),
        duration_ms: started.elapsed().as_millis() as u64,
        approval: None,
        denied_reason: Some(reason),
        warnings: Vec::new(),
        is_error: true,
    }
}

async fn record(
    context: &BrokerContext<'_>,
    request: &ToolExecRequest,
    response: &ToolExecResponse,
    risk: ToolRiskLevel,
) -> anyhow::Result<String> {
    let status = match response.status {
        ToolExecStatus::Completed => "completed",
        ToolExecStatus::Failed => "failed",
        ToolExecStatus::Denied => "denied",
        ToolExecStatus::ApprovalRequired => "awaiting-approval",
    };
    let record = context
        .db
        .record_tool_execution(NewToolExecution {
            session_id: context.session.id.clone(),
            run_id: request.run_id.clone(),
            tool_call_id: request.tool_call_id.clone(),
            tool: request.tool.clone(),
            arguments: request.arguments.clone(),
            environment: response.environment,
            risk,
            status: status.to_owned(),
            exit_code: response.exit_code,
            output_preview: Some(preview(&response.output)),
            artifact_id: response.artifact_id.clone(),
            truncated: response.truncated,
            changed_paths: response.changed_paths.clone(),
            sandbox: Some(response.sandbox.clone()),
            approval_id: request.approval_id.clone(),
            error: response.denied_reason.clone(),
            duration_ms: Some(response.duration_ms),
        })
        .await?;
    Ok(record.id)
}

fn preview(output: &str) -> String {
    output.chars().take(600).collect()
}

/// Keep the model's view of output bounded, and store the full text as an
/// artifact so nothing is silently lost.
async fn bound_output(
    context: &BrokerContext<'_>,
    output: &str,
) -> anyhow::Result<(String, bool, Option<String>)> {
    let char_count = output.chars().count();
    if char_count <= MAX_MODEL_OUTPUT_CHARS {
        return Ok((output.to_owned(), false, None));
    }
    let artifacts = context.data_dir.join("agent").join("artifacts");
    tokio::fs::create_dir_all(&artifacts).await?;
    let file_name = format!("{}.txt", Uuid::new_v4());
    let path = artifacts.join(&file_name);
    tokio::fs::write(&path, output.as_bytes()).await?;
    let artifact_id = context
        .db
        .record_artifact(
            &context.session.id,
            "tool-output",
            &path.display().to_string(),
            output.len() as u64,
            Some("text/plain"),
        )
        .await?;

    let half = MAX_MODEL_OUTPUT_CHARS / 2;
    let tail_start = char_count.saturating_sub(half);
    let mut head = String::new();
    let mut tail = String::new();
    for (index, character) in output.chars().enumerate() {
        if index < half {
            head.push(character);
        } else if index >= tail_start {
            tail.push(character);
        }
    }
    let dropped = char_count - half - (char_count - tail_start);
    let truncated = format!(
        "{head}\n\n[... {dropped} characters truncated. Full output stored as artifact \
         {artifact_id} ...]\n\n{tail}"
    );
    Ok((truncated, true, Some(artifact_id)))
}

fn workspace_root(session: &AgentSessionRecord) -> anyhow::Result<Option<PathBuf>> {
    let Some(raw) = session.workspace_path.as_deref() else {
        return Ok(None);
    };
    let path = PathBuf::from(raw);
    // Canonicalize once here so every later comparison sees the real path and a
    // symlinked workspace root cannot widen its own scope.
    let resolved = std::fs::canonicalize(&path).unwrap_or_else(|_| agent_policy::normalize(&path));
    Ok(Some(resolved))
}

/// Raw result of a tool before output bounding.
struct ToolOutcome {
    output: String,
    is_error: bool,
    exit_code: Option<i32>,
    changed_paths: Vec<String>,
    images: Vec<ToolImage>,
}

impl ToolOutcome {
    fn text(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            is_error: false,
            exit_code: None,
            changed_paths: Vec::new(),
            images: Vec::new(),
        }
    }

    fn changed(output: impl Into<String>, paths: Vec<String>) -> Self {
        Self {
            output: output.into(),
            is_error: false,
            exit_code: None,
            changed_paths: paths,
            images: Vec::new(),
        }
    }

    fn with_images(output: impl Into<String>, images: Vec<ToolImage>) -> Self {
        Self {
            output: output.into(),
            is_error: false,
            exit_code: None,
            changed_paths: Vec::new(),
            images,
        }
    }
}

async fn computer_use(
    context: &BrokerContext<'_>,
    arguments: &serde_json::Value,
) -> anyhow::Result<ToolOutcome> {
    let Some(computer) = context.computer else {
        anyhow::bail!("computer use is not available here");
    };
    let allowed = crate::agent_computer::allowed_targets_from_metadata(
        context.session.runtime_metadata.as_ref(),
    );
    let outcome = crate::agent_computer::run_with_targets(
        computer,
        &context.session.id,
        &context.session.model,
        arguments,
        &allowed,
    )
    .await?;
    Ok(ToolOutcome {
        output: outcome.output,
        is_error: outcome.is_error,
        exit_code: None,
        changed_paths: Vec::new(),
        images: outcome.images,
    })
}

async fn run_tool(
    context: &BrokerContext<'_>,
    request: &ToolExecRequest,
    plan: &CallPlan,
    workspace: Option<&Path>,
    output: Option<&mpsc::UnboundedSender<String>>,
) -> anyhow::Result<ToolOutcome> {
    let arguments = &request.arguments;
    match request.tool.as_str() {
        "read" => pi::read(context, plan, workspace, arguments).await,
        "bash" => pi::bash(context, plan, workspace, arguments, output).await,
        "edit" => pi::edit(context, plan, workspace, arguments).await,
        "write" => pi::write(context, plan, workspace, arguments).await,
        "grep" => pi::grep(context, plan, workspace, arguments).await,
        "find" => pi::find(context, plan, workspace, arguments).await,
        "ls" => pi::ls(context, plan, workspace, arguments).await,
        "workspace_info" => workspace_info(context, workspace).await,
        "fs_list" => fs_list(context, plan, workspace, arguments).await,
        "fs_read" => fs_read(context, plan, workspace, arguments).await,
        "doc_read" => doc_read(context, plan, workspace, arguments).await,
        "fs_stat" => fs_stat(context, plan, workspace, arguments).await,
        "fs_search" => fs_search(context, plan, workspace, arguments).await,
        "fs_find" => fs_find(context, plan, workspace, arguments).await,
        "fs_read_many" => fs_read_many(context, plan, workspace, arguments).await,
        "fs_tree" => fs_tree(context, plan, workspace, arguments).await,
        "fs_write" => fs_write(context, plan, workspace, arguments).await,
        "fs_patch" => fs_patch(context, plan, workspace, arguments).await,
        "fs_mkdir" => fs_mkdir(context, plan, workspace, arguments).await,
        "fs_copy" => fs_copy(context, plan, workspace, arguments).await,
        "fs_move" => fs_move(context, plan, workspace, arguments).await,
        "fs_delete" => fs_delete(context, plan, workspace, arguments).await,
        "shell_run" => shell_run(context, plan, workspace, arguments, output).await,
        "shell_start" => shell_start(context, plan, workspace, arguments).await,
        "shell_output" => shell_output(context, arguments).await,
        "shell_input" => shell_input(context, arguments).await,
        "shell_terminate" => shell_terminate(context, arguments).await,
        "git_status" => {
            git(
                context,
                plan,
                workspace,
                arguments,
                &["status", "--porcelain=v1", "--branch"],
            )
            .await
        }
        "git_diff" => git_diff(context, plan, workspace, arguments).await,
        "git_log" => git_log(context, plan, workspace, arguments).await,
        "git_show" => git_show(context, plan, workspace, arguments).await,
        "git_blame" => git_blame(context, plan, workspace, arguments).await,
        "git_grep" => git_grep(context, plan, workspace, arguments).await,
        "git_branch" => {
            git(
                context,
                plan,
                workspace,
                arguments,
                &["--no-pager", "branch", "--all", "--verbose", "--no-color"],
            )
            .await
        }
        "git_tags" => git_tags(context, plan, workspace, arguments).await,
        "git_worktree" => {
            git(
                context,
                plan,
                workspace,
                arguments,
                &["--no-pager", "worktree", "list", "--porcelain"],
            )
            .await
        }
        "git_diff_check" => git_diff_check(context, plan, workspace, arguments).await,
        "git_remote" => git_remote(context, plan, workspace, arguments).await,
        "git_config" => git_config(workspace, arguments).await,
        "project_test" | "project_build" | "project_lint" | "project_typecheck"
        | "project_format" => {
            project_check(context, plan, workspace, request.tool.as_str(), arguments).await
        }
        "env_info" => env_info(context, plan, workspace, arguments).await,
        "process_list" => process_list(context, plan, arguments).await,
        "code_symbols" => code_symbols(context, plan, workspace, arguments).await,
        "request_permission" => request_permission(context).await,
        crate::agent_skills::TOOL_NAME => {
            let skills = crate::agent_skills::enabled(context.data_dir, workspace);
            Ok(ToolOutcome::text(crate::agent_skills::load(
                &skills,
                arguments["name"].as_str().unwrap_or_default(),
                arguments["file"].as_str(),
            )?))
        }
        "ask_user" | "spawn_subagent" | "send_message" | "wait_agent" | "list_agents"
        | "stop_agent" => {
            anyhow::bail!("`{}` is only available in the agent worker", request.tool)
        }
        "wikipedia" => wikipedia(context, arguments).await,
        "knowledge_sources" => Ok(ToolOutcome::text(
            brazier_runtime::knowledge::sources_tool(context.data_dir, arguments).await?,
        )),
        "knowledge_search" => Ok(ToolOutcome::text(
            brazier_runtime::knowledge::search_tool(context.data_dir, arguments).await?,
        )),
        "knowledge_query" | "knowledge_entity"
            if !brazier_protocol::knowledge_packs::PackFlag::current().enabled() =>
        {
            anyhow::bail!(brazier_protocol::knowledge_packs::DISABLED_MESSAGE)
        }
        "knowledge_query" => Ok(ToolOutcome::text(
            brazier_runtime::knowledge::query_tool(context.data_dir, arguments).await?,
        )),
        "knowledge_entity" => Ok(ToolOutcome::text(
            brazier_runtime::knowledge::entity_tool(context.data_dir, arguments).await?,
        )),
        "knowledge_read" => Ok(ToolOutcome::text(
            brazier_runtime::knowledge::read_tool(context.data_dir, arguments).await?,
        )),
        "web_search" => web_search(context, workspace, arguments).await,
        "web_fetch" => web_fetch(context, workspace, arguments).await,
        "lsp_diagnostics" => lsp_diagnostics(context, plan, workspace, arguments).await,
        "computer_use" => computer_use(context, arguments).await,
        other if agent_policy::is_mcp_tool_name(other) => {
            mcp_tool(context, plan, other, arguments).await
        }
        other => anyhow::bail!("no executor for tool `{other}`"),
    }
}

async fn mcp_tool(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    name: &str,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    anyhow::ensure!(
        plan.environment == AgentEnvironment::Host,
        "MCP servers must run as explicitly approved host processes"
    );
    let (server_id, tool_name) =
        brazier_runtime::mcp::parse_tool_name(name).context("invalid MCP tool name")?;
    let encoded = serde_json::to_string(arguments).context("encode MCP tool arguments")?;
    let invocation =
        brazier_runtime::mcp::call_tool(context.data_dir, &server_id, &tool_name, &encoded).await;
    Ok(ToolOutcome {
        output: invocation.output,
        is_error: invocation.is_error,
        exit_code: None,
        changed_paths: Vec::new(),
        images: Vec::new(),
    })
}

/// Validate a tool-supplied path for this call, including symlink escapes.
fn checked_path(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
    field: &str,
    write: bool,
) -> anyhow::Result<PathBuf> {
    let raw = arguments
        .get(field)
        .and_then(Value::as_str)
        .with_context(|| format!("`{field}` is required"))?;
    anyhow::ensure!(!raw.trim().is_empty(), "`{field}` must not be empty");
    validate_platform_path(Path::new(raw))?;
    let resolved = agent_policy::resolve_path(workspace, raw);
    validate_platform_path(&resolved)?;

    // Windows path-based mutation APIs can traverse a reparse point after the
    // policy check and before the operation. Until these operations use NT
    // handle-relative calls throughout, refusing them is the only honest
    // fail-closed behavior. Unix uses openat/mkdirat/renameat/unlinkat below.
    #[cfg(windows)]
    anyhow::ensure!(
        !write,
        "direct agent filesystem mutations are unavailable on Windows because they cannot yet be performed without reparse-point races"
    );

    // Follow symlinks on the deepest existing ancestor: a link inside the
    // workspace must not point outside it. Every containment check below is on
    // this canonical form, never on the path the caller typed.
    let real = agent_policy::canonical_ancestor(&resolved);
    let overlaps = |protected: &Path| {
        let protected_real = agent_policy::canonical_ancestor(protected);
        is_inside(&real, protected)
            || is_inside(&real, &protected_real)
            || is_inside(&resolved, protected)
            || is_inside(&resolved, &protected_real)
            || is_inside(protected, &real)
            || is_inside(&protected_real, &real)
            || is_inside(protected, &resolved)
            || is_inside(&protected_real, &resolved)
    };
    for secret in credential_paths(Some(context.data_dir)) {
        anyhow::ensure!(!overlaps(&secret), "`{raw}` overlaps a credential path");
    }
    if write {
        for owned in data_dir_paths(context.data_dir) {
            anyhow::ensure!(
                !overlaps(&owned),
                "`{raw}` is in Brazier's own data directory, which agent tools never edit"
            );
        }
        // Git runs commands named in `.git` (config, hooks), so file tools
        // never write there. Git itself still can, from a command; config
        // changes go through `git_config`, which the user approves.
        if let Some(root) = workspace {
            let git = root.join(".git");
            anyhow::ensure!(
                !overlaps(&git),
                "`{raw}` is inside the repository's .git directory, which file tools never \
                 edit; use git commands, or git_config for a config change"
            );
        }
    }
    if plan.environment == AgentEnvironment::Sandbox {
        let root = workspace.context("this session has no workspace")?;
        let root_real = agent_policy::canonical_ancestor(root);
        anyhow::ensure!(
            is_inside(&real, root) || is_inside(&real, &root_real),
            "`{raw}` is outside the workspace; request host access for it"
        );
        if write && !plan.profile.allows_workspace_writes() {
            anyhow::bail!(
                "the {} profile does not allow writes",
                plan.profile.as_str()
            );
        }
    }
    Ok(resolved)
}

#[cfg(not(windows))]
fn validate_platform_path(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

/// Reject Win32 path spellings that can alias a different object than the
/// lexical path names. Canonical drive and UNC paths (including the verbatim
/// forms returned by `canonicalize`) remain valid; raw device namespaces,
/// alternate data streams, and reserved DOS device aliases do not.
#[cfg(windows)]
fn validate_platform_path(path: &Path) -> anyhow::Result<()> {
    use std::path::{Component, Prefix};

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                    anyhow::bail!("Windows device namespace paths are not supported")
                }
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => anyhow::ensure!(
                    path.has_root(),
                    "Windows drive-relative paths are not supported"
                ),
                Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {}
            },
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                anyhow::ensure!(
                    !name.contains(':'),
                    "Windows alternate data stream paths are not supported"
                );
                anyhow::ensure!(
                    !name.ends_with(['.', ' ']),
                    "Windows path components ending in a dot or space are not supported"
                );

                let base = name
                    .split('.')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                let numbered_device = base
                    .strip_prefix("COM")
                    .or_else(|| base.strip_prefix("LPT"))
                    .is_some_and(|suffix| {
                        matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
                    });
                anyhow::ensure!(
                    !matches!(
                        base.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
                    ) && !numbered_device,
                    "Windows reserved device path component `{name}` is not supported"
                );
            }
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
        }
    }
    Ok(())
}

/// Workspace-relative label for a path, for output the model and the UI read.
fn relative_display(workspace: Option<&Path>, path: &Path) -> String {
    let real = agent_policy::canonical_ancestor(path);
    workspace
        .and_then(|root| {
            let root_real = agent_policy::canonical_ancestor(root);
            real.strip_prefix(root)
                .or_else(|_| real.strip_prefix(&root_real))
                .ok()
                .map(Path::to_path_buf)
        })
        .map(|relative| relative.display().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

async fn workspace_info(
    context: &BrokerContext<'_>,
    workspace: Option<&Path>,
) -> anyhow::Result<ToolOutcome> {
    let sandbox = context.broker.capabilities();
    let mut info = json!({
        "workspace": workspace.map(|path| path.display().to_string()),
        "permission_mode": context.session.permission_mode.as_str(),
        "sandbox": {
            "backend": sandbox.backend,
            "isolated": sandbox.isolated,
            "sandboxed_execution": sandbox.sandboxed_execution,
            "detail": sandbox.detail,
        },
        "platform": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
    });
    if let Some(root) = workspace {
        let listed = secure_directory_entries(root).unwrap_or_default();
        info["git_repository"] = Value::Bool(
            listed
                .iter()
                .any(|(name, metadata)| name == ".git" && metadata.is_dir()),
        );
        let mut entries: Vec<_> = listed
            .into_iter()
            .take(100)
            .map(|(name, _)| name.to_string_lossy().to_string())
            .collect();
        entries.sort();
        info["top_level_entries"] = json!(entries);
    }
    Ok(ToolOutcome::text(serde_json::to_string_pretty(&info)?))
}

async fn fs_list(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = if arguments.get("path").is_some() {
        checked_path(context, plan, workspace, arguments, "path", false)?
    } else {
        workspace
            .context("this session has no workspace")?
            .to_path_buf()
    };
    let depth = arguments
        .get("depth")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .min(4) as usize;
    let boundary = walk_boundary(&path, workspace);
    let lines = list_directory(&path, workspace, depth, boundary.as_deref()).await?;
    if lines.is_empty() {
        return Ok(ToolOutcome::text("(empty directory)"));
    }
    Ok(ToolOutcome::text(lines.join("\n")))
}

/// When the walk root sits inside the workspace, keep every followed symlink
/// inside that workspace too. Host-approved roots outside the workspace keep
/// normal follow semantics.
fn walk_boundary(root: &Path, workspace: Option<&Path>) -> Option<PathBuf> {
    let workspace = workspace?;
    let workspace_real = agent_policy::canonical_ancestor(workspace);
    let root_real = agent_policy::canonical_ancestor(root);
    if is_inside(&root_real, &workspace_real) {
        Some(workspace_real)
    } else {
        None
    }
}

/// Resolve an entry for walking. Symlinks are followed only when their target
/// remains inside `boundary` (when set); escapes are skipped.
/// Enumerate a directory through a pinned handle and open each child with the
/// component-by-component no-symlink routine. A concurrent symlink swap can
/// make an entry disappear from the result, but cannot redirect the walk.
///
/// Names come from `fdopendir`/`readdir` on a duplicate of the pinned fd.
/// `/proc/self/fd/N` works as a directory on Linux, but macOS `/dev/fd/N` is a
/// character device, so `read_dir` there fails with ENOTDIR.
#[cfg(unix)]
fn secure_directory_entries(
    path: &Path,
) -> std::io::Result<Vec<(std::ffi::OsString, std::fs::Metadata)>> {
    let directory = unix_open_file(path, libc::O_RDONLY | libc::O_DIRECTORY, false)?;
    let mut entries = Vec::new();
    for name in unix_directory_child_names(&directory)? {
        let logical = path.join(&name);
        let Ok(child) = secure_open_read(&logical) else {
            continue;
        };
        entries.push((name, child.metadata()?));
    }
    Ok(entries)
}

#[cfg(not(unix))]
fn secure_directory_entries(
    _path: &Path,
) -> std::io::Result<Vec<(std::ffi::OsString, std::fs::Metadata)>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "secure handle-relative directory traversal is unavailable on this platform",
    ))
}

/// Depth-first listing, walked iteratively so the recursion stays off the async
/// stack. Children are pushed in reverse so output reads in sorted order.
async fn list_directory(
    root: &Path,
    workspace: Option<&Path>,
    depth: usize,
    boundary: Option<&Path>,
) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited_root = false;
    while let Some((directory, level)) = stack.pop() {
        let read = secure_directory_entries(&directory);
        let mut entries = match read {
            Ok(entries) => entries,
            Err(error) if !visited_root => {
                return Err(anyhow::Error::from(error))
                    .with_context(|| format!("cannot list {}", directory.display()));
            }
            // A directory that vanished mid-walk is not worth failing the call.
            Err(_) => continue,
        };
        visited_root = true;
        entries.sort_by_key(|(name, _)| name.clone());
        let mut children = Vec::new();
        for (entry_name, metadata) in entries {
            let name = entry_name.to_string_lossy().to_string();
            let entry_path = directory.join(&entry_name);
            let indent = "  ".repeat(level);
            if let Some(root) = boundary
                && !is_inside(&entry_path, root)
            {
                continue;
            }
            if metadata.is_dir() {
                lines.push(format!(
                    "{indent}{}/",
                    relative_display(workspace, &entry_path)
                ));
                if level + 1 < depth && !SKIPPED_DIRECTORIES.contains(&name.as_str()) {
                    children.push((entry_path, level + 1));
                }
            } else {
                lines.push(format!(
                    "{indent}{} ({} bytes)",
                    relative_display(workspace, &entry_path),
                    metadata.len()
                ));
            }
            if lines.len() >= 2_000 {
                lines.push("[... listing truncated ...]".to_owned());
                return Ok(lines);
            }
        }
        children.reverse();
        stack.extend(children);
    }
    Ok(lines)
}

async fn fs_read(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", false)?;
    let file =
        secure_open_read(&path).with_context(|| format!("cannot open {}", path.display()))?;
    let size = file
        .metadata()
        .with_context(|| format!("cannot inspect {}", path.display()))?
        .len();
    anyhow::ensure!(
        size <= MAX_READ_BYTES as u64,
        "{} is {} bytes, larger than the {MAX_READ_BYTES}-byte read limit. Pass \
         `start_line` and `line_count` to read a smaller range of a file that fits.",
        path.display(),
        size
    );
    // Devices and `/proc` files report a size that says nothing about how
    // much they yield, so the limit is enforced on the read as well.
    let mut file = tokio::fs::File::from_std(file).take(MAX_READ_BYTES as u64 + 1);
    let mut bytes = Vec::with_capacity(size as usize);
    file.read_to_end(&mut bytes).await?;
    anyhow::ensure!(
        bytes.len() <= MAX_READ_BYTES,
        "{} is larger than the {MAX_READ_BYTES}-byte read limit.",
        path.display()
    );
    let text = String::from_utf8_lossy(&bytes);
    let start_line = arguments
        .get("start_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let line_count = arguments
        .get("line_count")
        .and_then(Value::as_u64)
        .unwrap_or(u64::MAX) as usize;
    let numbered: Vec<String> = text
        .lines()
        .enumerate()
        .skip(start_line - 1)
        .take(line_count)
        .map(|(index, line)| format!("{:>6}\t{line}", index + 1))
        .collect();
    if numbered.is_empty() {
        return Ok(ToolOutcome::text("(no lines in that range)"));
    }
    Ok(ToolOutcome::text(numbered.join("\n")))
}

#[cfg(unix)]
fn unix_component(name: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt as _;
    std::ffi::CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))
}

/// Open and pin every path component without following symlinks. Policy checks
/// and I/O therefore refer to the same directory objects even if a resident
/// process renames entries concurrently.
#[cfg(unix)]
fn unix_open_parent(
    path: &Path,
    create_parents: bool,
) -> std::io::Result<(std::fs::File, std::ffi::CString)> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};

    if !path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "secure filesystem paths must be absolute",
        ));
    }
    let mut names = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => {}
            std::path::Component::Normal(name) => names.push(name.to_os_string()),
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path contains a non-normal component",
                ));
            }
        }
    }
    let leaf = names.pop().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no final component",
        )
    })?;
    let mut directory = std::fs::File::open("/")?;
    for name in names {
        let name = unix_component(&name)?;
        let mut fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0
            && create_parents
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound
        {
            let made = unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o777) };
            if made < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(std::io::Error::last_os_error());
            }
            fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
        }
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        directory = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    Ok((directory, unix_component(&leaf)?))
}

#[cfg(unix)]
fn unix_open_file(path: &Path, flags: i32, create_parents: bool) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    let (parent, leaf) = unix_open_parent(path, create_parents)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            leaf.as_ptr(),
            // Non-blocking, so opening a named pipe nobody writes to returns
            // instead of blocking the caller forever.
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o666,
        )
    };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
}

#[cfg(unix)]
fn secure_open_read(path: &Path) -> std::io::Result<std::fs::File> {
    unix_open_file(path, libc::O_RDONLY, false)
}

#[cfg(unix)]
fn secure_path_is_file(path: &Path) -> bool {
    secure_open_read(path)
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}

#[cfg(unix)]
fn secure_open_write(path: &Path) -> std::io::Result<std::fs::File> {
    unix_open_file(path, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, true)
}

#[cfg(unix)]
fn secure_open_read_write(path: &Path) -> std::io::Result<std::fs::File> {
    unix_open_file(path, libc::O_RDWR, false)
}

#[cfg(unix)]
fn secure_create_dir_all(path: &Path) -> std::io::Result<()> {
    // Appending a dummy leaf lets the shared parent walker create and pin every
    // requested directory component.
    let _ = unix_open_parent(&path.join(".brazier-directory-sentinel"), true)?;
    Ok(())
}

#[cfg(unix)]
fn secure_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let (from_parent, from_leaf) = unix_open_parent(from, false)?;
    let (to_parent, to_leaf) = unix_open_parent(to, true)?;
    let result = unsafe {
        libc::renameat(
            from_parent.as_raw_fd(),
            from_leaf.as_ptr(),
            to_parent.as_raw_fd(),
            to_leaf.as_ptr(),
        )
    };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn secure_remove(path: &Path, directory: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let (parent, leaf) = unix_open_parent(path, false)?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    let result = unsafe { libc::unlinkat(parent.as_raw_fd(), leaf.as_ptr(), flags) };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Child names of a pinned directory fd. `fdopendir` consumes the duplicate
/// descriptor; `.` and `..` are omitted the same way `std::fs::read_dir` does.
#[cfg(unix)]
fn unix_directory_child_names(
    directory: &std::fs::File,
) -> std::io::Result<Vec<std::ffi::OsString>> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStringExt as _;

    let duplicate = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stream = unsafe { libc::fdopendir(duplicate) };
    if stream.is_null() {
        unsafe { libc::close(duplicate) };
        return Err(std::io::Error::last_os_error());
    }
    let mut names = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        names.push(std::ffi::OsString::from_vec(name.to_bytes().to_vec()));
    }
    unsafe { libc::closedir(stream) };
    Ok(names)
}

#[cfg(unix)]
fn unix_remove_directory_contents(directory: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};

    let duplicate = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stream = unsafe { libc::fdopendir(duplicate) };
    if stream.is_null() {
        unsafe { libc::close(duplicate) };
        return Err(std::io::Error::last_os_error());
    }
    let result = (|| {
        loop {
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name.to_bytes() == b"." || name.to_bytes() == b".." {
                continue;
            }
            let child_fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if child_fd >= 0 {
                let child = unsafe { std::fs::File::from_raw_fd(child_fd) };
                unix_remove_directory_contents(&child)?;
                let removed = unsafe {
                    libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR)
                };
                if removed < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            } else {
                // The name is not a directory (including a symlink). Unlink the
                // directory entry itself; never follow it.
                let removed = unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
                if removed < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
        }
        Ok(())
    })();
    unsafe { libc::closedir(stream) };
    result
}

#[cfg(unix)]
fn secure_remove_tree(path: &Path) -> std::io::Result<()> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    let (parent, leaf) = unix_open_parent(path, false)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let directory = unsafe { std::fs::File::from_raw_fd(fd) };
    unix_remove_directory_contents(&directory)?;
    // If another process replaced the leaf while the pinned directory was
    // being emptied, fail instead of deleting the replacement.
    let opened = directory.metadata()?;
    let current = std::fs::symlink_metadata(path)?;
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    {
        use std::os::unix::fs::MetadataExt as _;
        if opened.dev() != current.dev() || opened.ino() != current.ino() {
            return Err(std::io::Error::other(
                "directory changed while it was being removed",
            ));
        }
    }
    secure_remove(path, true)
}

#[cfg(windows)]
fn open_read_without_final_link(path: &Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    use std::{
        ffi::c_void, os::windows::fs::MetadataExt as _, os::windows::fs::OpenOptionsExt as _,
    };
    use std::{os::windows::io::AsRawHandle as _, ptr};

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: *mut c_void,
            path: *mut u16,
            path_len: u32,
            flags: u32,
        ) -> u32;
    }

    // Capture the resolved object before opening and reject every existing
    // reparse-point component. Comparing it with the opened handle catches a
    // component swapped between those two operations.
    let expected = std::fs::canonicalize(path)?;
    for component in path
        .ancestors()
        .filter(|component| !component.as_os_str().is_empty())
    {
        let metadata = std::fs::symlink_metadata(component)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to traverse a Windows reparse point",
            ));
        }
    }

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to read a Windows reparse point",
        ));
    }

    let handle = file.as_raw_handle();
    // A zero-length query returns the UTF-16 buffer length required for the
    // normalized DOS-volume path. The handle pins the opened object while the
    // caller validates that resolved path against the workspace boundary.
    let required = unsafe { GetFinalPathNameByHandleW(handle, ptr::null_mut(), 0, 0) };
    if required == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut buffer = vec![0_u16; required as usize + 1];
    let written =
        unsafe { GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, 0) };
    if written == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if written as usize >= buffer.len() {
        return Err(std::io::Error::other(
            "opened Windows path changed while it was being resolved",
        ));
    }

    use std::os::windows::ffi::OsStringExt as _;
    let resolved = std::ffi::OsString::from_wide(&buffer[..written as usize]);
    let resolved = PathBuf::from(resolved);
    if expected != resolved {
        return Err(std::io::Error::other(
            "Windows path changed while it was being securely opened",
        ));
    }
    Ok((file, resolved))
}

#[cfg(windows)]
fn secure_open_read(path: &Path) -> std::io::Result<std::fs::File> {
    open_read_without_final_link(path).map(|(file, _)| file)
}

#[cfg(windows)]
fn secure_path_is_file(path: &Path) -> bool {
    secure_open_read(path)
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}

#[cfg(windows)]
fn secure_open_write(path: &Path) -> std::io::Result<std::fs::File> {
    let _ = path;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "secure direct writes are unavailable on Windows",
    ))
}

#[cfg(windows)]
fn secure_open_read_write(path: &Path) -> std::io::Result<std::fs::File> {
    let _ = path;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "secure direct writes are unavailable on Windows",
    ))
}

#[cfg(windows)]
fn secure_create_dir_all(_path: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn secure_rename(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn secure_remove(_path: &Path, _directory: bool) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(windows)]
fn secure_remove_tree(_path: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(unix, windows)))]
fn open_read_without_final_link(_path: &Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "secure direct file reads are not supported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn secure_open_read(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(unix, windows)))]
fn secure_path_is_file(path: &Path) -> bool {
    secure_open_read(path)
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}
#[cfg(not(any(unix, windows)))]
fn secure_open_write(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(unix, windows)))]
fn secure_open_read_write(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(unix, windows)))]
fn secure_create_dir_all(_path: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(unix, windows)))]
fn secure_rename(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(unix, windows)))]
fn secure_remove(_path: &Path, _directory: bool) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(unix, windows)))]
fn secure_remove_tree(_path: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Resolve a daemon data directory through prefix symlinks (macOS `/var` →
/// `/private/var`) so later `O_NOFOLLOW` opens do not see a symlink component.
fn real_data_dir(data_dir: &Path) -> PathBuf {
    std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf())
}

fn ensure_agent_subdir(data_dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let path = real_data_dir(data_dir).join("agent").join(name);
    #[cfg(unix)]
    secure_create_dir_all(&path)?;
    #[cfg(not(unix))]
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

fn create_agent_file(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        secure_open_write(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::File::create(path)
    }
}

async fn doc_read(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    // A `document` id refers to a PDF a previous web_fetch attached (stored as
    // a blob), mirroring the chat `doc_read` attachment flow. Otherwise the
    // path-based workspace form applies.
    let (path, staged) = match arguments.get("document").and_then(Value::as_str) {
        Some(requested) => {
            let sha256 = requested
                .strip_prefix("brazier_blob:")
                .unwrap_or(requested)
                .trim();
            let path = brazier_runtime::blob_store::blob_path(context.data_dir, sha256)
                .context("invalid `document` id")?;
            anyhow::ensure!(
                path.is_file(),
                "that document is no longer stored locally — re-fetch it with web_fetch"
            );
            (path, None)
        }
        None => {
            let source = checked_path(context, plan, workspace, arguments, "path", false)?;
            let mut input = secure_open_read(&source)
                .with_context(|| format!("cannot open {}", source.display()))?;
            anyhow::ensure!(
                input.metadata()?.len() <= 64 * 1024 * 1024,
                "documents are limited to 64 MiB"
            );
            let staging = ensure_agent_subdir(context.data_dir, "document-staging")?;
            let suffix = source
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("bin");
            let staged = staging.join(format!("{}.{}", Uuid::new_v4(), suffix));
            let mut output = create_agent_file(&staged)?;
            std::io::copy(&mut input, &mut output)?;
            output.sync_all()?;
            (staged.clone(), Some(staged))
        }
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document");
    let kind = match brazier_runtime::documents::kind_for_name(name) {
        Some(kind) => kind,
        None => {
            // Web-fetched blobs are stored without an extension; sniff the
            // magic bytes instead.
            let mut header = [0_u8; 8];
            let mut file = tokio::fs::File::open(&path)
                .await
                .context("open document to identify its kind")?;
            let read = file.read(&mut header).await?;
            if header[..read].starts_with(b"%PDF-") {
                brazier_runtime::documents::DocumentKind::Pdf
            } else {
                anyhow::bail!(
                    "{} is not a PDF, RTF, DOC, or DOCX — use fs_read for text files",
                    relative_display(workspace, &path)
                )
            }
        }
    };

    let render = arguments
        .get("render_pages")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if render {
        anyhow::ensure!(
            kind == brazier_runtime::documents::DocumentKind::Pdf,
            "render_pages only applies to PDFs"
        );
        let start = arguments
            .get("start_page")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(1)
            .max(1);
        let end = arguments
            .get("end_page")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(start + brazier_runtime::documents::DEFAULT_PAGE_COUNT - 1)
            .max(start);
        let count = (end - start + 1).min(brazier_runtime::documents::MAX_RENDER_PAGES);
        let rendered =
            brazier_runtime::documents::render_pages(context.data_dir, &path, start, count).await?;
        let pages: Vec<String> = rendered
            .iter()
            .map(|page| format!("page {}", page.page))
            .collect();
        let images = rendered
            .into_iter()
            .map(|page| ToolImage {
                data: page.base64_data(),
                mime_type: page.mime_type,
            })
            .collect::<Vec<_>>();
        let outcome = ToolOutcome::with_images(
            format!(
                "Rendered {} ({}) as images. The pages are included for a vision model.",
                relative_display(workspace, &path),
                pages.join(", ")
            ),
            images,
        );
        if let Some(path) = staged {
            let _ = secure_remove(&path, false);
        }
        return Ok(outcome);
    }

    let pages = if kind == brazier_runtime::documents::DocumentKind::Pdf {
        let start = arguments
            .get("start_page")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(1)
            .max(1);
        let end = arguments
            .get("end_page")
            .and_then(Value::as_u64)
            .map(|value| value as u32)
            .unwrap_or(start + brazier_runtime::documents::DEFAULT_PAGE_COUNT - 1)
            .max(start);
        anyhow::ensure!(
            end - start < brazier_runtime::documents::MAX_TEXT_PAGES,
            "PDF text window is limited to {} pages; narrow start_page/end_page",
            brazier_runtime::documents::MAX_TEXT_PAGES
        );
        Some((start, end))
    } else {
        None
    };
    let lines = if kind == brazier_runtime::documents::DocumentKind::Pdf {
        None
    } else {
        match (
            arguments.get("start_line").and_then(Value::as_u64),
            arguments.get("end_line").and_then(Value::as_u64),
        ) {
            (None, None) => None,
            (start, end) => {
                let start = start.unwrap_or(1).max(1) as usize;
                let end = end
                    .map(|value| value as usize)
                    .unwrap_or(start.saturating_add(199))
                    .max(start);
                Some((start, end))
            }
        }
    };
    let extraction = brazier_runtime::documents::extract_text(
        &path,
        kind,
        pages,
        lines,
        brazier_runtime::documents::MAX_EXTRACTION_CHARS,
    )
    .await?;
    if let Some(path) = staged {
        let _ = secure_remove(&path, false);
    }
    Ok(ToolOutcome::text(extraction.describe()))
}

async fn fs_stat(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", false)?;
    let opened =
        secure_open_read(&path).with_context(|| format!("cannot stat {}", path.display()))?;
    let metadata = opened
        .metadata()
        .with_context(|| format!("cannot stat {}", path.display()))?;
    let kind = if metadata.is_dir() {
        "directory"
    } else {
        "file"
    };
    Ok(ToolOutcome::text(serde_json::to_string_pretty(&json!({
        "path": relative_display(workspace, &path),
        "kind": kind,
        "size_bytes": metadata.len(),
        "read_only": metadata.permissions().readonly(),
    }))?))
}

/// Literal, case-insensitive-optional content search. Deliberately not a regex
/// engine: the tool description tells the model to pass plain text.
async fn fs_search(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .context("`query` is required")?;
    anyhow::ensure!(!query.is_empty(), "`query` must not be empty");
    let root = if arguments.get("path").is_some() {
        checked_path(context, plan, workspace, arguments, "path", false)?
    } else {
        workspace
            .context("this session has no workspace")?
            .to_path_buf()
    };
    let case_sensitive = arguments
        .get("case_sensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let name_filter = arguments.get("name_glob").and_then(Value::as_str);
    let needle = if case_sensitive {
        query.to_owned()
    } else {
        query.to_lowercase()
    };

    let boundary = walk_boundary(&root, workspace);
    let mut matches = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = secure_directory_entries(&directory) else {
            continue;
        };
        for (entry_name, metadata) in entries {
            let entry_path = directory.join(&entry_name);
            let name = entry_name.to_string_lossy().to_string();
            if boundary
                .as_deref()
                .is_some_and(|root| !is_inside(&entry_path, root))
            {
                continue;
            }
            if metadata.is_dir() {
                if !SKIPPED_DIRECTORIES.contains(&name.as_str()) {
                    stack.push(entry_path);
                }
                continue;
            }
            if let Some(pattern) = name_filter
                && !glob_match(pattern, &name)
            {
                continue;
            }
            if metadata.len() > 4 * 1024 * 1024 {
                continue;
            }
            let Ok(mut file) = secure_open_read(&entry_path) else {
                continue;
            };
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            if file.read_to_end(&mut bytes).is_err() {
                continue;
            }
            if bytes.contains(&0) {
                continue; // binary
            }
            let text = String::from_utf8_lossy(&bytes);
            for (index, line) in text.lines().enumerate() {
                let candidate = if case_sensitive {
                    line.to_owned()
                } else {
                    line.to_lowercase()
                };
                if candidate.contains(&needle) {
                    matches.push(format!(
                        "{}:{}: {}",
                        relative_display(workspace, &entry_path),
                        index + 1,
                        line.trim_end().chars().take(300).collect::<String>()
                    ));
                    if matches.len() >= MAX_SEARCH_RESULTS {
                        matches.push(format!(
                            "[... stopped at {MAX_SEARCH_RESULTS} matches; narrow the query ...]"
                        ));
                        return Ok(ToolOutcome::text(matches.join("\n")));
                    }
                }
            }
        }
    }
    if matches.is_empty() {
        return Ok(ToolOutcome::text(format!("No matches for `{query}`.")));
    }
    Ok(ToolOutcome::text(matches.join("\n")))
}

/// Find files and directories by a small, predictable glob language. Unlike a
/// shell find, this never executes a predicate and never follows a symlink
/// outside the workspace.
async fn fs_find(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .context("pattern is required")?
        .trim();
    anyhow::ensure!(!pattern.is_empty(), "pattern must not be empty");
    let root = if arguments.get("path").is_some() {
        checked_path(context, plan, workspace, arguments, "path", false)?
    } else {
        workspace
            .context("this session has no workspace")?
            .to_path_buf()
    };
    let kind = arguments
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("any");
    anyhow::ensure!(
        matches!(kind, "any" | "file" | "directory"),
        "kind must be any, file, or directory"
    );
    let max_results = arguments
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or(200)
        .clamp(1, 500) as usize;
    let boundary = walk_boundary(&root, workspace);
    let mut results = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = secure_directory_entries(&directory) else {
            continue;
        };
        for (entry_name, metadata) in entries {
            let entry_path = directory.join(&entry_name);
            let name = entry_name.to_string_lossy().to_string();
            if boundary
                .as_deref()
                .is_some_and(|root| !is_inside(&entry_path, root))
            {
                continue;
            }
            let is_directory = metadata.is_dir();
            let relative = entry_path
                .strip_prefix(workspace.unwrap_or(&root))
                .unwrap_or(&entry_path)
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            let matches_kind = kind == "any"
                || (kind == "directory" && is_directory)
                || (kind == "file" && !is_directory);
            if matches_kind && (glob_match(pattern, &relative) || glob_match(pattern, &name)) {
                results.push(if is_directory {
                    format!("{relative}/")
                } else {
                    relative
                });
                if results.len() >= max_results {
                    results.push(format!("[... stopped at {max_results} results ...]"));
                    return Ok(ToolOutcome::text(results.join("\n")));
                }
            }
            if is_directory && !SKIPPED_DIRECTORIES.contains(&name.as_str()) {
                stack.push(entry_path);
            }
        }
    }
    results.sort();
    if results.is_empty() {
        return Ok(ToolOutcome::text(format!("No paths matched {pattern}.")));
    }
    Ok(ToolOutcome::text(results.join("\n")))
}

async fn fs_read_many(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let paths = arguments
        .get("paths")
        .and_then(Value::as_array)
        .context("paths is required")?;
    anyhow::ensure!(!paths.is_empty(), "paths must not be empty");
    anyhow::ensure!(paths.len() <= 16, "paths is limited to 16 files");
    let max_bytes = arguments
        .get("max_bytes_each")
        .and_then(Value::as_u64)
        .unwrap_or(128 * 1024)
        .clamp(1024, 512 * 1024) as usize;
    let mut output = String::new();
    for value in paths {
        let raw = value
            .as_str()
            .context("every entry in paths must be a string")?;
        let path_arguments = json!({ "path": raw });
        let path = checked_path(context, plan, workspace, &path_arguments, "path", false)?;
        let mut file = secure_open_read(&path).with_context(|| format!("cannot read {raw}"))?;
        let size = file.metadata()?.len();
        output.push_str(&format!("--- {} ---\n", relative_display(workspace, &path)));
        if size > max_bytes as u64 {
            output.push_str(&format!(
                "[skipped: {} bytes exceeds max_bytes_each={max_bytes}]\n\n",
                size
            ));
            continue;
        }
        let mut bytes = Vec::with_capacity(size as usize);
        // The reported size does not bound what a device or `/proc` file yields.
        std::io::Read::take(&mut file, max_bytes as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            output.push_str(&format!(
                "[skipped: content exceeds max_bytes_each={max_bytes}]\n\n"
            ));
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.lines().enumerate() {
            output.push_str(&format!("{:>6}\t{line}\n", index + 1));
        }
        output.push('\n');
    }
    Ok(ToolOutcome::text(output))
}

async fn fs_tree(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = if arguments.get("path").is_some() {
        checked_path(context, plan, workspace, arguments, "path", false)?
    } else {
        workspace
            .context("this session has no workspace")?
            .to_path_buf()
    };
    let depth = arguments
        .get("depth")
        .and_then(Value::as_u64)
        .unwrap_or(3)
        .clamp(1, 6) as usize;
    let max_entries = arguments
        .get("max_entries")
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .clamp(1, 2_000) as usize;
    let boundary = walk_boundary(&path, workspace);
    let mut lines = list_directory(&path, workspace, depth, boundary.as_deref()).await?;
    if lines.len() > max_entries {
        lines.truncate(max_entries);
        lines.push(format!("[... truncated at {max_entries} entries ...]"));
    }
    if lines.is_empty() {
        lines.push("(empty directory)".to_owned());
    }
    Ok(ToolOutcome::text(lines.join("\n")))
}

/// Minimal glob: `*` matches any run of characters, `?` one character.
fn glob_match(pattern: &str, value: &str) -> bool {
    fn matches(pattern: &[char], value: &[char]) -> bool {
        match pattern.first() {
            None => value.is_empty(),
            Some('*') => (0..=value.len()).any(|split| matches(&pattern[1..], &value[split..])),
            Some('?') => !value.is_empty() && matches(&pattern[1..], &value[1..]),
            Some(expected) => {
                value.first() == Some(expected) && matches(&pattern[1..], &value[1..])
            }
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let value: Vec<char> = value.chars().collect();
    matches(&pattern, &value)
}

async fn fs_write(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", true)?;
    let content = arguments
        .get("content")
        .and_then(Value::as_str)
        .context("`content` is required")?;
    let mut file =
        secure_open_write(&path).with_context(|| format!("cannot write {}", path.display()))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    let display = relative_display(workspace, &path);
    Ok(ToolOutcome::changed(
        format!("Wrote {} bytes to {display}.", content.len()),
        vec![display],
    ))
}

async fn fs_patch(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", true)?;
    let old = arguments
        .get("old_string")
        .and_then(Value::as_str)
        .context("`old_string` is required")?;
    let new = arguments
        .get("new_string")
        .and_then(Value::as_str)
        .context("`new_string` is required")?;
    anyhow::ensure!(!old.is_empty(), "`old_string` must not be empty");
    let replace_all = arguments
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut file =
        secure_open_read_write(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut original = String::new();
    file.read_to_string(&mut original)
        .with_context(|| format!("cannot read {} as UTF-8 text", path.display()))?;
    let occurrences = original.matches(old).count();
    anyhow::ensure!(
        occurrences > 0,
        "`old_string` does not appear in {}",
        path.display()
    );
    anyhow::ensure!(
        replace_all || occurrences == 1,
        "`old_string` appears {occurrences} times in {}; pass more context or set replace_all",
        path.display()
    );
    let patched = if replace_all {
        original.replace(old, new)
    } else {
        original.replacen(old, new, 1)
    };
    file.seek(std::io::SeekFrom::Start(0))?;
    file.set_len(0)?;
    file.write_all(patched.as_bytes())?;
    file.sync_all()?;
    let display = relative_display(workspace, &path);
    let replaced = if replace_all { occurrences } else { 1 };
    Ok(ToolOutcome::changed(
        format!("Replaced {replaced} occurrence(s) in {display}."),
        vec![display],
    ))
}

async fn fs_mkdir(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", true)?;
    secure_create_dir_all(&path).with_context(|| format!("cannot create {}", path.display()))?;
    let display = relative_display(workspace, &path);
    Ok(ToolOutcome::changed(
        format!("Created directory {display}."),
        vec![display],
    ))
}

async fn fs_copy(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let from = checked_path(context, plan, workspace, arguments, "from", false)?;
    let to = checked_path(context, plan, workspace, arguments, "to", true)?;
    let mut source = secure_open_read(&from)?;
    let metadata = source.metadata()?;
    anyhow::ensure!(
        !metadata.is_dir(),
        "fs_copy handles files; copy directory contents file by file"
    );
    let mut destination = secure_open_write(&to)?;
    std::io::copy(&mut source, &mut destination)?;
    destination.sync_all()?;
    let display = relative_display(workspace, &to);
    Ok(ToolOutcome::changed(
        format!(
            "Copied {} to {display}.",
            relative_display(workspace, &from)
        ),
        vec![display],
    ))
}

async fn fs_move(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let from = checked_path(context, plan, workspace, arguments, "from", true)?;
    let to = checked_path(context, plan, workspace, arguments, "to", true)?;
    secure_rename(&from, &to)
        .with_context(|| format!("cannot move {} to {}", from.display(), to.display()))?;
    let from_display = relative_display(workspace, &from);
    let to_display = relative_display(workspace, &to);
    Ok(ToolOutcome::changed(
        format!("Moved {from_display} to {to_display}."),
        vec![from_display, to_display],
    ))
}

async fn fs_delete(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", true)?;
    // Deleting the workspace root itself is never what the user meant. Compare
    // canonical forms so a differently spelled path cannot slip past.
    if let Some(root) = workspace {
        anyhow::ensure!(
            agent_policy::canonical_ancestor(&path) != root,
            "refusing to delete the workspace root {}",
            root.display()
        );
    }
    // Opening the path refuses a final link, so a link is removed as itself.
    // Its target is neither followed nor touched.
    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        if plan.environment == AgentEnvironment::Sandbox {
            let root = workspace.context("this session has no workspace")?;
            let parent = path.parent().unwrap_or(&path);
            let parent_real = agent_policy::canonical_ancestor(parent);
            anyhow::ensure!(
                is_inside(&parent_real, root)
                    || is_inside(&parent_real, &agent_policy::canonical_ancestor(root)),
                "{} is outside the workspace",
                path.display()
            );
        }
        secure_remove(&path, false)?;
        let display = relative_display(workspace, &path);
        return Ok(ToolOutcome::changed(
            format!("Deleted the link {display}."),
            vec![display],
        ));
    }
    let opened =
        secure_open_read(&path).with_context(|| format!("{} does not exist", path.display()))?;
    let metadata = opened.metadata()?;
    let recursive = arguments
        .get("recursive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if metadata.is_dir() {
        anyhow::ensure!(
            recursive,
            "{} is a directory; pass recursive=true to delete it",
            path.display()
        );
        // Remove children through a pinned directory descriptor before
        // unlinking the now-empty directory itself.
        secure_remove_tree(&path)?;
    } else {
        secure_remove(&path, false)?;
    }
    let display = relative_display(workspace, &path);
    Ok(ToolOutcome::changed(
        format!("Deleted {display}."),
        vec![display],
    ))
}

/// Git settings that run programs, found after a command ends.
#[derive(Default)]
struct GitChanges {
    /// Made between this session's last command and this one, while a
    /// background command of it was running.
    earlier: Vec<String>,
    /// Made while this command ran.
    now: Vec<String>,
}

impl GitChanges {
    /// A note for the model and a warning for the user, if anything changed.
    fn messages(&self) -> Option<(String, String)> {
        if self.earlier.is_empty() && self.now.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        let mut note = String::from(
            "[Brazier warning: Git settings that run programs were added or changed. The \
             user's own Git would run them the next time they use Git in that repository:",
        );
        for change in &self.now {
            lines.push(change.clone());
        }
        for change in &self.earlier {
            lines.push(format!(
                "{change} (before this call, likely by a background command)"
            ));
        }
        for line in &lines {
            note.push_str("\n- ");
            note.push_str(line);
        }
        note.push_str(
            "\nBrazier left them in place and has told the user. Tell the user what you \
             changed there and why, or undo it if it was not needed.]",
        );
        let warning = format!(
            "Warning: an agent command left Git settings that run programs when you use Git: \
             {}. Check them before you run git there.",
            lines.join("; ")
        );
        Some((note, warning))
    }
}

/// [`crate::agent_git_watch::scan`] off the async runtime: it walks the
/// workspace.
async fn scan_git_programs(root: &Path) -> crate::agent_git_watch::Snapshot {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || crate::agent_git_watch::scan(&root))
        .await
        .unwrap_or_default()
}

/// Remove a `.git/commondir` a command planted, and say so to the model.
fn remove_planted_commondir(path: &Path) -> String {
    let removed = if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => "[Brazier removed .git/commondir: it would change where Git reads this \
                   repository's config. Use git_config for config changes.]"
            .to_owned(),
        Err(error) => format!(
            "[.git/commondir was created and could not be removed ({error}). Git may \
             now read config from elsewhere; tell the user.]"
        ),
    }
}

/// Scratch directory for a session: writable inside the sandbox, and the
/// TMPDIR every wrapped command sees.
async fn scratch_directory(context: &BrokerContext<'_>) -> anyhow::Result<PathBuf> {
    let path = context
        .data_dir
        .join("agent")
        .join("scratch")
        .join(&context.session.id);
    tokio::fs::create_dir_all(&path).await?;
    Ok(path)
}

fn shell_program() -> (&'static str, &'static str) {
    if cfg!(target_os = "windows") {
        ("cmd", "/C")
    } else {
        ("/bin/sh", "-c")
    }
}

/// Resolve the working directory for a command, defaulting to the workspace.
fn command_cwd(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<PathBuf> {
    if arguments.get("cwd").and_then(Value::as_str).is_some() {
        let cwd = checked_path(context, plan, workspace, arguments, "cwd", false)?;
        // A command run from inside the data directory could edit it.
        let cwd_real = agent_policy::canonical_ancestor(&cwd);
        for owned in data_dir_paths(context.data_dir) {
            anyhow::ensure!(
                !is_inside(&cwd, &owned) && !is_inside(&cwd_real, &owned),
                "commands never run inside Brazier's own data directory"
            );
        }
        return Ok(cwd);
    }
    Ok(workspace
        .context("this session has no workspace")?
        .to_path_buf())
}

async fn build_command(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
    command_line: &str,
) -> anyhow::Result<(Command, SandboxDescription)> {
    build_command_with_shell(
        context,
        plan,
        workspace,
        arguments,
        command_line,
        shell_program(),
    )
    .await
}

async fn build_command_with_shell(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
    command_line: &str,
    (shell, flag): (&str, &str),
) -> anyhow::Result<(Command, SandboxDescription)> {
    let workspace_root = workspace.context("this session has no workspace")?;
    let scratch = scratch_directory(context).await?;
    let cwd = command_cwd(context, plan, workspace, arguments)?;
    let sandbox_request = SandboxRequest {
        profile: plan.profile,
        workspace: workspace_root,
        scratch: &scratch,
        cwd: &cwd,
        data_dir: Some(context.data_dir),
    };
    let args = vec![flag.to_owned(), command_line.to_owned()];
    let extra_env = BTreeMap::new();
    let wrapped = match plan.environment {
        AgentEnvironment::Sandbox => {
            context
                .broker
                .backend()
                .wrap(&sandbox_request, shell, &args, &extra_env)?
        }
        AgentEnvironment::Host => {
            context
                .broker
                .backend()
                .wrap_host(&sandbox_request, shell, &args, &extra_env)?
        }
    };
    #[cfg(unix)]
    let mut wrapped = wrapped;
    #[cfg(unix)]
    let pinned_directories: Vec<std::os::fd::OwnedFd> = {
        use std::os::fd::{AsRawFd as _, FromRawFd as _};

        let pinned_directories: Vec<std::os::fd::OwnedFd> = wrapped
            .pinned_directories
            .iter()
            .map(|path| {
                let directory = unix_open_file(path, libc::O_RDONLY | libc::O_DIRECTORY, false)?;
                // Duplicate before fork so the pre-exec hook only invokes an
                // async-signal-safe fcntl. Keep the descriptor close-on-exec
                // until that specific child is ready to exec, preventing a
                // concurrent child from inheriting an approved directory.
                let descriptor =
                    unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 64) };
                if descriptor < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(descriptor) })
            })
            .collect::<std::io::Result<_>>()?;
        let descriptors = pinned_directories
            .iter()
            .map(|descriptor| descriptor.as_raw_fd())
            .collect::<Vec<_>>();
        if !descriptors.is_empty() {
            replace_pinned_descriptor_arguments(&mut wrapped.args, &descriptors)?;
        }
        pinned_directories
    };
    // Bubblewrap and the Windows launcher set the jailed working directory
    // themselves; Seatbelt keeps real paths and inherits it from the spawn.
    let launch_cwd = if plan.environment == AgentEnvironment::Sandbox
        && context.broker.backend().kind() != SandboxBackendKind::Seatbelt
    {
        Path::new("/")
    } else {
        &cwd
    };
    let mut command = Command::new(&wrapped.program);
    command
        .args(&wrapped.args)
        .current_dir(launch_cwd)
        .env_clear()
        .envs(&wrapped.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Lead a process group so stopping the command also stops what it forked.
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(unix)]
    if !pinned_directories.is_empty() {
        use std::os::fd::AsRawFd as _;
        unsafe {
            command.pre_exec(move || {
                for descriptor in &pinned_directories {
                    if libc::fcntl(descriptor.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    Ok((command, wrapped.description))
}

#[cfg(unix)]
fn replace_pinned_descriptor_arguments(
    args: &mut [std::ffi::OsString],
    descriptors: &[std::os::fd::RawFd],
) -> anyhow::Result<()> {
    let mut replaced = vec![false; descriptors.len()];
    for index in 1..args.len() {
        let Some(option) = args[index - 1].to_str() else {
            continue;
        };
        if option != "--bind-fd" && option != "--ro-bind-fd" {
            continue;
        }
        let placeholder = args[index]
            .to_str()
            .context("Bubblewrap descriptor placeholder is not UTF-8")?
            .parse::<usize>()
            .context("Bubblewrap descriptor placeholder is not a number")?;
        let pinned_index = placeholder
            .checked_sub(3)
            .context("Bubblewrap descriptor placeholder is below 3")?;
        let descriptor = descriptors
            .get(pinned_index)
            .with_context(|| format!("unknown Bubblewrap descriptor placeholder {placeholder}"))?;
        anyhow::ensure!(
            !replaced[pinned_index],
            "duplicate Bubblewrap descriptor placeholder {placeholder}"
        );
        args[index] = std::ffi::OsString::from(descriptor.to_string());
        replaced[pinned_index] = true;
    }
    anyhow::ensure!(
        replaced.iter().all(|was_replaced| *was_replaced),
        "Bubblewrap command did not bind every pinned directory"
    );
    Ok(())
}

async fn shell_run(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
    output: Option<&mpsc::UnboundedSender<String>>,
) -> anyhow::Result<ToolOutcome> {
    let command_line = arguments
        .get("command")
        .and_then(Value::as_str)
        .context("`command` is required")?;
    let timeout = arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_SHELL_TIMEOUT)
        .min(MAX_SHELL_TIMEOUT);
    let (mut command, _) = build_command(context, plan, workspace, arguments, command_line).await?;
    let mut running = RunningCommand::new(
        command
            .spawn()
            .with_context(|| format!("cannot start `{command_line}`"))?,
    );
    let child = &mut running.child;
    drop(child.stdin.take());

    let stdout = child
        .stdout
        .take()
        .context("cannot capture command stdout")?;
    let stderr = child
        .stderr
        .take()
        .context("cannot capture command stderr")?;
    let stream = StreamBudget::new();
    let stdout_task = tokio::spawn(read_shell_pipe(
        stdout,
        output.cloned(),
        None,
        stream.clone(),
    ));
    let stderr_task = tokio::spawn(read_shell_pipe(
        stderr,
        output.cloned(),
        Some("[stderr]\n"),
        stream,
    ));
    running.readers = vec![stdout_task.abort_handle(), stderr_task.abort_handle()];
    let child = &mut running.child;
    let timed_out = || ToolOutcome {
        output: format!(
            "`{command_line}` was still running after {} ms and was terminated.",
            timeout.as_millis()
        ),
        is_error: true,
        exit_code: None,
        changed_paths: Vec::new(),
        images: Vec::new(),
    };
    let deadline = tokio::time::Instant::now() + timeout;
    let status = match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(result) => result?,
        Err(_) => {
            kill_process_tree(child);
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Ok(timed_out());
        }
    };
    // The shell can exit while something it left behind still holds the
    // output pipes, so reading them falls under the same deadline.
    let stdout_abort = stdout_task.abort_handle();
    let stderr_abort = stderr_task.abort_handle();
    let Ok((stdout, stderr)) =
        tokio::time::timeout_at(deadline, async { tokio::join!(stdout_task, stderr_task) }).await
    else {
        // The shell is already reaped, so its process group id may belong to
        // something else by now: the leftover process is not signalled.
        stdout_abort.abort();
        stderr_abort.abort();
        return Ok(ToolOutcome {
            output: format!(
                "`{command_line}` exited, but a process it left running still held its output \
                 open after {} ms. Its output was not collected.",
                timeout.as_millis()
            ),
            is_error: true,
            exit_code: status.code(),
            changed_paths: Vec::new(),
            images: Vec::new(),
        });
    };
    let stdout = String::from_utf8_lossy(&stdout??).to_string();
    let stderr = String::from_utf8_lossy(&stderr??).to_string();
    let code = status.code();
    let mut body = String::new();
    if !stdout.is_empty() {
        body.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str("[stderr]\n");
        body.push_str(&stderr);
    }
    if body.is_empty() {
        body.push_str("(no output)");
    }
    body.push_str(&format!(
        "\n\n[exit code {}]",
        code.map(|value| value.to_string())
            .unwrap_or_else(|| "signal".to_owned())
    ));
    Ok(ToolOutcome {
        output: body,
        is_error: code != Some(0),
        exit_code: code,
        changed_paths: Vec::new(),
        images: Vec::new(),
    })
}

/// A command started by `build_command` while its call runs. A call's future
/// is dropped when the run is cancelled; this then stops the command's whole
/// process group, not only the shell `kill_on_drop` reaches, and the tasks
/// reading its output.
struct RunningCommand {
    child: tokio::process::Child,
    readers: Vec<tokio::task::AbortHandle>,
}

impl RunningCommand {
    fn new(child: tokio::process::Child) -> Self {
        Self {
            child,
            readers: Vec::new(),
        }
    }
}

impl Drop for RunningCommand {
    fn drop(&mut self) {
        // After a reap this signals nothing, so a recycled group is safe.
        kill_process_tree(&mut self.child);
        for reader in &self.readers {
            reader.abort();
        }
    }
}

/// Kill a command started by `build_command` together with the processes it
/// forked, which otherwise keep running and hold its output pipes open.
fn kill_process_tree(child: &mut tokio::process::Child) {
    // `id` is `None` once the child is reaped, so a recycled pid is never hit.
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
    }
    let _ = child.start_kill();
}

/// Read a child pipe without waiting for process completion, forwarding chunks
/// to the HTTP stream while retaining the bytes for the final result, within
/// [`OUTPUT_KEEP_BYTES`] at each end.
async fn read_shell_pipe<R>(
    mut pipe: R,
    output: Option<mpsc::UnboundedSender<String>>,
    prefix: Option<&'static str>,
    stream: Arc<StreamBudget>,
) -> anyhow::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut collected = BoundedOutput::new(OUTPUT_KEEP_BYTES);
    let mut buffer = vec![0_u8; 8 * 1024];
    let mut sent_prefix = false;
    loop {
        let count = pipe.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        collected.push(&buffer[..count]);
        if let Some(sender) = &output {
            let mut chunk = String::new();
            if !sent_prefix {
                chunk.push_str(prefix.unwrap_or_default());
                sent_prefix = true;
            }
            chunk.push_str(&String::from_utf8_lossy(&buffer[..count]));
            if let Some(chunk) = stream.admit(chunk) {
                let _ = sender.send(chunk);
            }
        }
    }
    Ok(collected.into_bytes())
}

/// A command's output as kept for its result: the first and the last
/// `keep` bytes, with a note in place of whatever came between.
struct BoundedOutput {
    keep: usize,
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    omitted: u64,
}

impl BoundedOutput {
    fn new(keep: usize) -> Self {
        Self {
            keep,
            head: Vec::new(),
            tail: std::collections::VecDeque::new(),
            omitted: 0,
        }
    }

    fn push(&mut self, mut bytes: &[u8]) {
        let room = self.keep.saturating_sub(self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..room]);
        bytes = &bytes[room..];
        if bytes.len() >= self.keep {
            self.omitted += (self.tail.len() + bytes.len() - self.keep) as u64;
            self.tail.clear();
            bytes = &bytes[bytes.len() - self.keep..];
        }
        let excess = (self.tail.len() + bytes.len()).saturating_sub(self.keep);
        self.tail.drain(..excess);
        self.omitted += excess as u64;
        self.tail.extend(bytes);
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.head.clone();
        if self.omitted > 0 {
            bytes.extend_from_slice(
                format!("\n[... {} bytes omitted ...]\n", self.omitted).as_bytes(),
            );
        }
        bytes.extend(self.tail.iter());
        bytes
    }

    fn into_bytes(self) -> Vec<u8> {
        self.to_bytes()
    }
}

/// How much of one command's output is streamed to the run. Every streamed
/// chunk is stored with the run, so a command that prints without end stops
/// being streamed; its result still holds both ends of the output.
struct StreamBudget {
    sent: std::sync::atomic::AtomicUsize,
    stopped: std::sync::atomic::AtomicBool,
}

impl StreamBudget {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            sent: std::sync::atomic::AtomicUsize::new(0),
            stopped: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// The chunk to stream, the note that streaming stopped, or nothing.
    fn admit(&self, chunk: String) -> Option<String> {
        use std::sync::atomic::Ordering;
        let before = self.sent.fetch_add(chunk.len(), Ordering::Relaxed);
        if before + chunk.len() <= OUTPUT_STREAM_BYTES {
            return Some(chunk);
        }
        (!self.stopped.swap(true, Ordering::Relaxed)).then(|| {
            format!(
                "\n[Brazier stopped streaming this command's output after {} MiB. The result \
                 keeps its start and end.]\n",
                OUTPUT_STREAM_BYTES / (1024 * 1024)
            )
        })
    }
}

async fn shell_start(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let command_line = arguments
        .get("command")
        .and_then(Value::as_str)
        .context("`command` is required")?;
    let (mut command, _) = build_command(context, plan, workspace, arguments, command_line).await?;
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot start `{command_line}`"))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let buffer = Arc::new(Mutex::new(String::new()));
    for stream in [
        stdout.map(StreamKind::Stdout),
        stderr.map(StreamKind::Stderr),
    ]
    .into_iter()
    .flatten()
    {
        let buffer = Arc::clone(&buffer);
        tokio::spawn(async move {
            match stream {
                StreamKind::Stdout(pipe) => pump(pipe, buffer, "").await,
                StreamKind::Stderr(pipe) => pump(pipe, buffer, "[stderr] ").await,
            }
        });
    }
    let id = format!("proc-{}", Uuid::new_v4().simple());
    context.broker.processes.lock().await.insert(
        id.clone(),
        BackgroundProcess {
            session_id: context.session.id.clone(),
            command: command_line.to_owned(),
            child: Arc::new(Mutex::new(child)),
            stdin: Arc::new(Mutex::new(stdin)),
            output: buffer,
            started: Instant::now(),
        },
    );
    Ok(ToolOutcome::text(format!(
        "Started `{command_line}` as process {id}. Read its output with shell_output, send input \
         with shell_input, and stop it with shell_terminate."
    )))
}

enum StreamKind {
    Stdout(tokio::process::ChildStdout),
    Stderr(tokio::process::ChildStderr),
}

/// Copy a child pipe into the shared buffer, trimming the front when it grows
/// past the retention limit.
///
/// The pipe is read as bytes rather than lines: a process that prints one
/// byte that is not UTF-8 must not end the copy, because the pipe would then
/// close and the next write would kill the process with SIGPIPE. A line that
/// never ends, such as a `\r` progress bar, is flushed once it is large.
async fn pump<R>(pipe: R, buffer: Arc<Mutex<String>>, prefix: &str)
where
    R: tokio::io::AsyncRead + Unpin,
{
    const MAX_PENDING_LINE_BYTES: usize = 64 * 1024;
    let mut pipe = pipe;
    let mut chunk = vec![0_u8; 8 * 1024];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let read = match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        pending.extend_from_slice(&chunk[..read]);
        let complete = match pending.iter().rposition(|byte| *byte == b'\n') {
            Some(index) => index + 1,
            None if pending.len() >= MAX_PENDING_LINE_BYTES => utf8_prefix_len(&pending),
            None => continue,
        };
        let text: Vec<u8> = pending.drain(..complete).collect();
        append_process_output(&buffer, prefix, &text).await;
    }
    if !pending.is_empty() {
        pending.push(b'\n');
        append_process_output(&buffer, prefix, &pending).await;
    }
}

/// The length of the longest prefix that does not end inside a UTF-8
/// sequence, so a flush never splits a character in two.
fn utf8_prefix_len(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(error) if error.error_len().is_none() => error.valid_up_to().max(1),
        Err(_) => bytes.len(),
    }
}

async fn append_process_output(buffer: &Mutex<String>, prefix: &str, bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    let mut guard = buffer.lock().await;
    for line in text.split_inclusive('\n') {
        guard.push_str(prefix);
        guard.push_str(line);
    }
    if guard.len() > MAX_PROCESS_BUFFER_BYTES {
        let excess = guard.len() - MAX_PROCESS_BUFFER_BYTES;
        // Cut on a char boundary so the buffer stays valid UTF-8.
        let cut = guard
            .char_indices()
            .map(|(index, _)| index)
            .find(|index| *index >= excess)
            .unwrap_or(0);
        guard.replace_range(..cut, "");
    }
}

async fn shell_output(
    context: &BrokerContext<'_>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let id = arguments
        .get("process_id")
        .and_then(Value::as_str)
        .context("`process_id` is required")?;
    let drain = arguments
        .get("drain")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let (command, started, output, child) = {
        let processes = context.broker.processes.lock().await;
        let process = processes
            .get(id)
            .with_context(|| format!("no background process {id}"))?;
        anyhow::ensure!(
            process.session_id == context.session.id,
            "process {id} belongs to another session"
        );
        (
            process.command.clone(),
            process.started,
            Arc::clone(&process.output),
            Arc::clone(&process.child),
        )
    };
    let mut buffer = output.lock().await;
    let text = buffer.clone();
    if drain {
        buffer.clear();
    }
    drop(buffer);
    let status = {
        let mut child_guard = child.lock().await;
        match child_guard.try_wait()? {
            Some(status) => format!("exited with {status}"),
            None => format!("running for {} s", started.elapsed().as_secs()),
        }
    };
    let body = if text.is_empty() {
        format!("(no new output) [{command}: {status}]")
    } else {
        format!("{text}\n[{command}: {status}]")
    };
    Ok(ToolOutcome::text(body))
}

async fn shell_input(
    context: &BrokerContext<'_>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let id = arguments
        .get("process_id")
        .and_then(Value::as_str)
        .context("`process_id` is required")?;
    let data = arguments
        .get("data")
        .and_then(Value::as_str)
        .context("`data` is required")?;
    let stdin = {
        let processes = context.broker.processes.lock().await;
        let process = processes
            .get(id)
            .with_context(|| format!("no background process {id}"))?;
        anyhow::ensure!(
            process.session_id == context.session.id,
            "process {id} belongs to another session"
        );
        Arc::clone(&process.stdin)
    };
    let mut stdin_guard = stdin.lock().await;
    let pipe = stdin_guard
        .as_mut()
        .context("that process no longer accepts input")?;
    pipe.write_all(data.as_bytes()).await?;
    if !data.ends_with('\n') {
        pipe.write_all(b"\n").await?;
    }
    pipe.flush().await?;
    Ok(ToolOutcome::text(format!(
        "Sent {} bytes to {id}.",
        data.len()
    )))
}

async fn shell_terminate(
    context: &BrokerContext<'_>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let id = arguments
        .get("process_id")
        .and_then(Value::as_str)
        .context("`process_id` is required")?;
    let mut processes = context.broker.processes.lock().await;
    let process = processes
        .remove(id)
        .with_context(|| format!("no background process {id}"))?;
    if process.session_id != context.session.id {
        // Put it back: another session owns it.
        processes.insert(id.to_owned(), process);
        anyhow::bail!("process {id} belongs to another session");
    }
    let mut child = process.child.lock().await;
    kill_process_tree(&mut child);
    Ok(ToolOutcome::text(format!(
        "Terminated {id} (`{}`).",
        process.command
    )))
}

/// Report the access the session actually holds.
///
/// Reaching this executor means the user already reviewed the request, since the
/// policy always holds `request_permission` for approval. What matters to the
/// model now is what it can do, so this reports the standing grants rather than
/// restating the request.
async fn request_permission(context: &BrokerContext<'_>) -> anyhow::Result<ToolOutcome> {
    let grants = context.db.session_grants(&context.session.id).await?;
    if grants.is_empty() {
        return Ok(ToolOutcome::text(
            "The user reviewed the request but granted no standing access. Make the call you need: \
             it will be shown to them for approval on its own terms.",
        ));
    }
    Ok(ToolOutcome::text(format!(
        "Standing access for this session: {}. Anything outside that list is still asked about \
         each time.",
        grants.join(", ")
    )))
}

async fn git(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
    git_args: &[&str],
) -> anyhow::Result<ToolOutcome> {
    let git_args = git_args
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect::<Vec<_>>();
    git_owned(context, plan, workspace, arguments, &git_args).await
}

async fn git_diff(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let staged = arguments
        .get("staged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut git_args: Vec<&str> = vec!["--no-pager", "diff", "--no-color"];
    if plan.environment == AgentEnvironment::Host {
        // Both name commands in config an agent may have written.
        git_args.extend(["--no-ext-diff", "--no-textconv"]);
    }
    if staged {
        git_args.push("--staged");
    }
    let path = arguments.get("path").and_then(Value::as_str);
    let owned;
    if let Some(path) = path {
        // Validate the path before it reaches a command line.
        let checked = checked_path(context, plan, workspace, arguments, "path", false)?;
        owned = relative_display(workspace, &checked);
        git_args.push("--");
        git_args.push(&owned);
        let _ = path;
    }
    git(context, plan, workspace, arguments, &git_args).await
}

async fn git_owned(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
    git_args: &[String],
) -> anyhow::Result<ToolOutcome> {
    // On the host, the repository's config may be the agent's work, and Git
    // runs the commands it names. The sandbox contains those by itself.
    let hardening = if plan.environment == AgentEnvironment::Host {
        let cwd = command_cwd(context, plan, workspace, arguments)?;
        crate::agent_worktree::hardened_git_args(&cwd).await?
    } else {
        Vec::new()
    };
    let command_line = std::iter::once(Ok("git".to_owned()))
        .chain(
            hardening
                .iter()
                .chain(git_args)
                .map(|argument| shell_quote(argument)),
        )
        .collect::<anyhow::Result<Vec<_>>>()?
        .join(" ");
    let mut merged = arguments.clone();
    if let Value::Object(map) = &mut merged {
        map.insert("command".to_owned(), Value::String(command_line));
    }
    shell_run(context, plan, workspace, &merged, None).await
}

const GIT_LOG_FORMAT: &str = "--format=%h %ad %an %d %s";
const GIT_TAGS_FORMAT: &str =
    "--format=%(refname:short) %(objectname:short) %(creatordate:short) %(subject)";

async fn git_log(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let max_count = arguments
        .get("max_count")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100);
    let mut args = vec![
        "--no-pager".to_owned(),
        "log".to_owned(),
        format!("-{max_count}"),
        "--decorate".to_owned(),
        "--date=short".to_owned(),
        GIT_LOG_FORMAT.to_owned(),
    ];
    if arguments.get("path").is_some() {
        let checked = checked_path(context, plan, workspace, arguments, "path", false)?;
        anyhow::ensure!(
            secure_path_is_file(&checked),
            "git_log path must be a non-symlink file"
        );
        args.push("--".to_owned());
        args.push(relative_display(workspace, &checked));
    }
    git_owned(context, plan, workspace, arguments, &args).await
}

async fn git_show(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let revision = arguments
        .get("revision")
        .and_then(Value::as_str)
        .context("revision is required")?
        .trim();
    anyhow::ensure!(!revision.is_empty(), "revision must not be empty");
    anyhow::ensure!(
        !revision.starts_with('-'),
        "revision must not start with a dash"
    );
    let mut args = vec![
        "--no-pager".to_owned(),
        "show".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--no-color".to_owned(),
        revision.to_owned(),
    ];
    if arguments
        .get("stat_only")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        args.push("--stat".to_owned());
        args.push("--oneline".to_owned());
    }
    if arguments.get("path").is_some() {
        let checked = checked_path(context, plan, workspace, arguments, "path", false)?;
        args.push("--".to_owned());
        args.push(relative_display(workspace, &checked));
    }
    git_owned(context, plan, workspace, arguments, &args).await
}

async fn git_blame(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let checked = checked_path(context, plan, workspace, arguments, "path", false)?;
    anyhow::ensure!(
        secure_path_is_file(&checked),
        "git_blame path must be a non-symlink file"
    );
    let mut args = vec![
        "--no-pager".to_owned(),
        "blame".to_owned(),
        "--no-textconv".to_owned(),
        "--line-porcelain".to_owned(),
    ];
    if let Some(start) = arguments.get("start_line").and_then(Value::as_u64) {
        let end = arguments
            .get("end_line")
            .and_then(Value::as_u64)
            .unwrap_or(start)
            .max(start);
        args.push("-L".to_owned());
        args.push(format!("{start},{end}"));
    }
    args.push("--".to_owned());
    args.push(relative_display(workspace, &checked));
    git_owned(context, plan, workspace, arguments, &args).await
}

async fn git_grep(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .context("query is required")?;
    anyhow::ensure!(!query.is_empty(), "query must not be empty");
    let max_count = arguments
        .get("max_count")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100);
    let mut args = vec![
        "--no-pager".to_owned(),
        "grep".to_owned(),
        "-n".to_owned(),
        "-I".to_owned(),
        format!("-m{max_count}"),
        "-e".to_owned(),
        query.to_owned(),
        "--".to_owned(),
    ];
    if arguments.get("path").is_some() {
        let checked = checked_path(context, plan, workspace, arguments, "path", false)?;
        args.push(relative_display(workspace, &checked));
    } else {
        args.push(".".to_owned());
    }
    git_owned(context, plan, workspace, arguments, &args).await
}

async fn git_tags(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let max_count = arguments
        .get("max_count")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200);
    let args = vec![
        "--no-pager".to_owned(),
        "for-each-ref".to_owned(),
        format!("--count={max_count}"),
        "--sort=-creatordate".to_owned(),
        GIT_TAGS_FORMAT.to_owned(),
        "refs/tags".to_owned(),
    ];
    git_owned(context, plan, workspace, arguments, &args).await
}

async fn git_diff_check(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let mut args = vec![
        "--no-pager".to_owned(),
        "diff".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--check".to_owned(),
    ];
    if arguments
        .get("staged")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        args.push("--cached".to_owned());
    }
    git_owned(context, plan, workspace, arguments, &args).await
}

/// An approved Git config change, made on the host at the workspace root.
async fn git_config(workspace: Option<&Path>, arguments: &Value) -> anyhow::Result<ToolOutcome> {
    let workspace = workspace.context("this session has no workspace")?;
    let change = crate::agent_git_config::parse(arguments)?;
    let summary = crate::agent_git_config::run(workspace, &change).await?;
    Ok(ToolOutcome::text(summary))
}

async fn git_remote(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let mut outcome = git(
        context,
        plan,
        workspace,
        arguments,
        &["--no-pager", "remote", "-v"],
    )
    .await?;
    let output = std::mem::take(&mut outcome.output);
    outcome.output = output
        .lines()
        .map(redact_remote_credentials)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(outcome)
}

fn redact_remote_credentials(line: &str) -> String {
    let mut redacted = line.to_owned();
    let mut cursor = 0;
    while let Some(relative_scheme) = redacted[cursor..].find("://") {
        let authority_start = cursor + relative_scheme + 3;
        let Some(relative_at) = redacted[authority_start..].find('@') else {
            break;
        };
        let at = authority_start + relative_at;
        redacted.replace_range(authority_start..=at, "***@");
        cursor = authority_start + 4;
    }
    redacted
}

/// The shell [`shell_program`] runs a command line with.
#[derive(Clone, Copy)]
enum ShellKind {
    Posix,
    Cmd,
}

impl ShellKind {
    fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Cmd
        } else {
            Self::Posix
        }
    }
}

/// Quote one argument the daemon builds into a command line for the shell
/// [`shell_program`] runs, so that the shell passes it on as one word.
fn shell_quote(argument: &str) -> anyhow::Result<String> {
    quote_for(ShellKind::current(), argument)
}

fn quote_for(shell: ShellKind, argument: &str) -> anyhow::Result<String> {
    match shell {
        ShellKind::Posix => Ok(format!("'{}'", argument.replace('\'', "'\\''"))),
        ShellKind::Cmd => {
            // Inside double quotes cmd leaves `&`, `|`, `<`, `>` and `^`
            // alone, but it still expands `%` and has no way to escape a
            // quote, and a line break ends the command.
            // Brazier's own formats are the exception: no `%...%` span in
            // them is a variable name.
            let percent_is_safe = [GIT_LOG_FORMAT, GIT_TAGS_FORMAT].contains(&argument);
            anyhow::ensure!(
                !argument.contains(['"', '\r', '\n'])
                    && (percent_is_safe || !argument.contains('%')),
                "this argument cannot be passed safely through cmd.exe: {argument:?}"
            );
            // The program then reads `\"` as an escaped quote, so backslashes
            // right before the closing quote are doubled.
            let trailing = argument.len() - argument.trim_end_matches('\\').len();
            Ok(format!("\"{argument}{}\"", "\\".repeat(trailing)))
        }
    }
}

async fn project_check(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    tool: &str,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let cwd = command_cwd(context, plan, workspace, arguments)?;
    let command = project_command(&cwd, tool).await?;
    let mut merged = arguments.clone();
    if let Value::Object(map) = &mut merged {
        map.insert("command".to_owned(), Value::String(command.clone()));
    }
    shell_run(context, plan, workspace, &merged, None)
        .await
        .with_context(|| format!("run {tool} command {command}"))
}

async fn project_command(cwd: &Path, tool: &str) -> anyhow::Result<String> {
    let has = |name: &str| secure_path_is_file(&cwd.join(name));
    if has("Cargo.toml") {
        return Ok(match tool {
            "project_test" => "cargo test --all-targets".to_owned(),
            "project_build" | "project_typecheck" => "cargo check --all-targets".to_owned(),
            "project_lint" => "cargo clippy --all-targets --all-features".to_owned(),
            "project_format" => "cargo fmt --all -- --check".to_owned(),
            _ => unreachable!("unknown project check"),
        });
    }
    if has("go.mod") {
        return Ok(match tool {
            "project_test" => "go test ./...".to_owned(),
            "project_build" | "project_typecheck" => "go build ./...".to_owned(),
            "project_lint" => "go vet ./...".to_owned(),
            "project_format" => "test -z \"$(gofmt -l .)\"".to_owned(),
            _ => unreachable!("unknown project check"),
        });
    }
    if has("package.json") {
        let package_path = cwd.join("package.json");
        let mut package_file = secure_open_read(&package_path).context("open package.json")?;
        anyhow::ensure!(
            package_file.metadata()?.len() <= 2 * 1024 * 1024,
            "package.json exceeds the 2 MiB manifest limit"
        );
        let mut contents = String::new();
        package_file
            .read_to_string(&mut contents)
            .context("read package.json")?;
        let package: Value = serde_json::from_str(&contents).context("parse package.json")?;
        let scripts = package.get("scripts").and_then(Value::as_object);
        let script = match tool {
            "project_format" if scripts.is_some_and(|s| s.contains_key("format:check")) => {
                Some("format:check")
            }
            "project_format" => None,
            "project_typecheck" => {
                scripts.and_then(|s| s.contains_key("typecheck").then_some("typecheck"))
            }
            "project_lint" => scripts.and_then(|s| s.contains_key("lint").then_some("lint")),
            "project_build" => scripts.and_then(|s| s.contains_key("build").then_some("build")),
            "project_test" => scripts.and_then(|s| s.contains_key("test").then_some("test")),
            _ => None,
        };
        let Some(script) = script else {
            anyhow::bail!(
                "package.json has no conventional script for {tool}; refusing to invent an install or build command"
            );
        };
        let runner = if has("pnpm-lock.yaml") {
            "pnpm"
        } else if has("yarn.lock") {
            "yarn"
        } else if has("bun.lockb") || has("bun.lock") {
            "bun"
        } else {
            "npm"
        };
        return Ok(if runner == "npm" {
            format!("npm run {script}")
        } else {
            format!("{runner} run {script}")
        });
    }
    if has("pyproject.toml") || has("pytest.ini") || has("setup.cfg") {
        return Ok(match tool {
            "project_test" => "python -m pytest".to_owned(),
            "project_build" => "python -m compileall -q .".to_owned(),
            "project_typecheck" => "pyright".to_owned(),
            "project_lint" => "ruff check .".to_owned(),
            "project_format" => "ruff format --check .".to_owned(),
            _ => unreachable!("unknown project check"),
        });
    }
    anyhow::bail!(
        "could not detect a Cargo, Go, Node, or Python project in {}",
        cwd.display()
    )
}

async fn env_info(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let cwd = command_cwd(context, plan, workspace, arguments)?;
    let mut manifests = Vec::new();
    for name in [
        "Cargo.toml",
        "package.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "go.mod",
        "pyproject.toml",
        "requirements.txt",
    ] {
        if secure_path_is_file(&cwd.join(name)) {
            manifests.push(name);
        }
    }
    let mut command_arguments = arguments.clone();
    if let Value::Object(map) = &mut command_arguments {
        map.insert(
            "command".to_owned(),
            Value::String(
                "printf 'platform: '; uname -srm; printf 'shell: '; printf '%s\\n' \"$SHELL\"; \
                 git --version 2>/dev/null || true; cargo --version 2>/dev/null || true; \
                 node --version 2>/dev/null || true; python --version 2>/dev/null || true; \
                 go version 2>/dev/null || true"
                    .to_owned(),
            ),
        );
    }
    let versions = shell_run(context, plan, workspace, &command_arguments, None).await?;
    Ok(ToolOutcome::text(format!(
        "Workspace: {}\nManifests: {}\n\n{}",
        cwd.display(),
        if manifests.is_empty() {
            "(none)".to_owned()
        } else {
            manifests.join(", ")
        },
        versions.output
    )))
}

async fn process_list(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let mut command_arguments = arguments.clone();
    if let Value::Object(map) = &mut command_arguments {
        map.insert(
            "command".to_owned(),
            Value::String("ps -eo pid=,ppid=,pcpu=,pmem=,comm=,args=".to_owned()),
        );
        map.insert("timeout_ms".to_owned(), json!(10_000));
        map.insert(
            "cwd".to_owned(),
            Value::String(
                context
                    .session
                    .workspace_path
                    .clone()
                    .context("this session has no workspace")?,
            ),
        );
    }
    let output = shell_run(
        context,
        plan,
        context.session.workspace_path.as_deref().map(Path::new),
        &command_arguments,
        None,
    )
    .await?;
    let filter = arguments
        .get("match")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    if let Some(filter) = filter {
        let filtered = output
            .output
            .lines()
            .filter(|line| line.to_ascii_lowercase().contains(&filter))
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(ToolOutcome::text(if filtered.is_empty() {
            "(no matching processes)".to_owned()
        } else {
            filtered
        }));
    }
    Ok(output)
}

async fn code_symbols(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let root = if arguments.get("path").is_some() {
        checked_path(context, plan, workspace, arguments, "path", false)?
    } else {
        workspace
            .context("this session has no workspace")?
            .to_path_buf()
    };
    let max_symbols = arguments
        .get("max_symbols")
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .clamp(1, 1_000) as usize;
    let name_glob = arguments.get("name_glob").and_then(Value::as_str);
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(path) = stack.pop() {
        let opened = match secure_open_read(&path) {
            Ok(opened) => opened,
            Err(_) => continue,
        };
        let metadata = opened.metadata()?;
        if metadata.is_dir() {
            let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
            if SKIPPED_DIRECTORIES.contains(&name) {
                continue;
            }
            for (name, _) in secure_directory_entries(&path)? {
                stack.push(path.join(name));
            }
        } else if metadata.is_file() {
            let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
            if name_glob
                .map(|pattern| glob_match(pattern, name))
                .unwrap_or(true)
            {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut symbols = Vec::new();
    for path in files {
        let mut file = match secure_open_read(&path) {
            Ok(file) => file,
            Err(_) => continue,
        };
        let size = file.metadata()?.len();
        if size > 2 * 1024 * 1024 {
            continue;
        }
        let mut bytes = Vec::with_capacity(size as usize);
        file.read_to_end(&mut bytes)?;
        if bytes.contains(&0) {
            continue;
        }
        let extension = path.extension().and_then(|v| v.to_str()).unwrap_or("");
        if !matches!(
            extension,
            "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "cpp" | "h"
        ) {
            continue;
        }
        for (line_number, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            let trimmed = line.trim_start();
            let declaration = trimmed
                .strip_prefix("pub ")
                .or_else(|| trimmed.strip_prefix("export "))
                .or_else(|| trimmed.strip_prefix("async "))
                .unwrap_or(trimmed);
            let kind = [
                ("fn ", "function"),
                ("function ", "function"),
                ("def ", "function"),
                ("func ", "function"),
                ("class ", "class"),
                ("struct ", "struct"),
                ("enum ", "enum"),
                ("trait ", "trait"),
                ("interface ", "interface"),
                ("type ", "type"),
                ("const ", "constant"),
                ("mod ", "module"),
            ]
            .iter()
            .find_map(|(prefix, kind)| declaration.strip_prefix(prefix).map(|rest| (*kind, rest)));
            let Some((kind, rest)) = kind else {
                continue;
            };
            let name = rest
                .split(|character: char| {
                    matches!(character, '(' | '<' | ':' | '=' | '{' | ' ' | '\t')
                })
                .next()
                .unwrap_or("")
                .trim();
            if name.is_empty() {
                continue;
            }
            symbols.push(format!(
                "{}:{}: {kind} {name}",
                relative_display(workspace, &path),
                line_number + 1
            ));
            if symbols.len() >= max_symbols {
                symbols.push(format!("[... stopped at {max_symbols} symbols ...]"));
                return Ok(ToolOutcome::text(symbols.join("\n")));
            }
        }
    }
    if symbols.is_empty() {
        return Ok(ToolOutcome::text("(no symbols found)"));
    }
    Ok(ToolOutcome::text(symbols.join("\n")))
}

// ---------------------------------------------------------------------------
// Power tools (Heavy mode): web search, web fetch, and LSP diagnostics.
// ---------------------------------------------------------------------------

const WEB_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

fn web_http_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(brazier_runtime::web::WEB_USER_AGENT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(WEB_REQUEST_TIMEOUT)
        .build()
        .context("build HTTP client")
}

async fn wikipedia(context: &BrokerContext<'_>, arguments: &Value) -> anyhow::Result<ToolOutcome> {
    let text = brazier_runtime::wikipedia::wikipedia_tool(context.data_dir, arguments).await?;
    Ok(ToolOutcome::text(text))
}

async fn web_search(
    context: &BrokerContext<'_>,
    _workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .context("`query` is required")?
        .trim();
    anyhow::ensure!(!query.is_empty(), "`query` must not be empty");
    let max_results = arguments
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 10) as usize;
    let region = arguments.get("region").and_then(Value::as_str);
    let safesearch = arguments.get("safesearch").and_then(Value::as_str);
    let settings = brazier_runtime::runtime_settings::load(context.data_dir);
    let results = brazier_runtime::web::search(
        &web_http_client()?,
        query,
        max_results,
        region,
        safesearch,
        &settings,
    )
    .await?;
    Ok(ToolOutcome::text(brazier_runtime::web::format_results(
        &results,
    )))
}

async fn web_fetch(
    context: &BrokerContext<'_>,
    _workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let raw_url = arguments
        .get("url")
        .and_then(Value::as_str)
        .context("`url` is required")?
        .trim();
    let url = reqwest::Url::parse(raw_url).context("`url` is not a valid URL")?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "only http(s) URLs can be fetched"
    );
    let max_chars = arguments
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(12_000)
        .clamp(500, 50_000) as usize;
    let start = arguments.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
    // Same guarded downloader as the chat `fetch_url` tool: private and local
    // addresses are refused and every redirect hop is re-vetted. Only search
    // is rate limited, never a fetch.
    let download = brazier_runtime::web::download_url(raw_url).await?;
    if brazier_runtime::web::downloaded_is_pdf(&download) {
        return web_fetch_pdf(context, download).await;
    }
    Ok(ToolOutcome::text(brazier_runtime::web::fetch_content_text(
        &download, start, max_chars,
    )?))
}

/// Store a fetched PDF as a blob and hand the model a `doc_read` document id
/// plus its page count for paging — the same attach-and-read flow as the chat
/// `fetch_url` tool. The contents are deliberately not dumped here; the model
/// chooses a page range with `doc_read`.
async fn web_fetch_pdf(
    context: &BrokerContext<'_>,
    download: brazier_runtime::web::DownloadedUrl,
) -> anyhow::Result<ToolOutcome> {
    let name = download
        .final_url
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .filter(|part| !part.is_empty())
        .unwrap_or("download.pdf");
    let blob = brazier_runtime::blob_store::store_bytes(
        context.data_dir,
        &download.bytes,
        "application/pdf",
        Some(name),
    )
    .await
    .context("store fetched PDF")?;
    // The same PDF fetched by two users is one file that both may read.
    context
        .db
        .user(&context.session.user_id)
        .grant_blob(&blob.sha256)
        .await
        .context("record who fetched the PDF")?;
    let path = brazier_runtime::blob_store::blob_path(context.data_dir, &blob.sha256)?;
    let pages = if brazier_runtime::documents::missing_poppler_tools().is_empty() {
        brazier_runtime::documents::page_count(&path)
            .await
            .unwrap_or(None)
    } else {
        None
    };
    let document_id = format!("brazier_blob:{}", blob.sha256);
    let mut text = format!("Fetched PDF {name}. It was stored for doc_read.");
    if let Some(count) = pages {
        text.push_str(&format!(" It is {count} pages long."));
    }
    text.push_str(&format!(
        " Its contents are not included here. Use the doc_read tool with document \
         `{document_id}` to read it, choosing a page range{}. If it is a scan with no text \
         layer, set render_pages to receive page images.",
        if pages.is_some() {
            " from the page count"
        } else {
            " (page count could not be determined)"
        }
    ));
    Ok(ToolOutcome::text(text))
}

const LSP_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(30);
const LSP_MAX_DIAGNOSTICS: usize = 200;

/// Which language server to run for a file extension:
/// `(binary, extra args, languageId)`.
fn lsp_server_for(
    extension: &str,
) -> Option<(&'static str, &'static [&'static str], &'static str)> {
    match extension {
        "ts" | "tsx" => Some(("typescript-language-server", &["--stdio"][..], "typescript")),
        "js" | "jsx" | "mjs" | "cjs" => {
            Some(("typescript-language-server", &["--stdio"][..], "javascript"))
        }
        "py" => Some(("pylsp", &[][..], "python")),
        "rs" => Some(("rust-analyzer", &[][..], "rust")),
        "c" | "h" => Some(("clangd", &["--background-index=false"][..], "c")),
        "cpp" | "hpp" | "cc" | "cxx" => Some(("clangd", &["--background-index=false"][..], "cpp")),
        "go" => Some(("gopls", &[][..], "go")),
        "json" => Some(("vscode-json-languageserver", &["--stdio"][..], "json")),
        "yaml" | "yml" => Some(("yaml-language-server", &["--stdio"][..], "yaml")),
        _ => None,
    }
}

fn find_on_path(program: &str) -> Option<PathBuf> {
    if let Some(found) = crate::agent_sandbox::toolchain_paths()
        .into_iter()
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
    {
        return Some(found);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
}

fn percent_encode_uri_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    let bytes = path.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        let is_windows_drive_colon = byte == b':' && index == 1 && bytes[0].is_ascii_alphabetic();
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/')
            || is_windows_drive_colon
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn percent_decode_uri_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(value) = u8::from_str_radix(&path[index + 1..index + 3], 16)
        {
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn path_uri(root: &Path, path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let normalized = absolute.to_string_lossy().replace('\\', "/");
    let encoded = percent_encode_uri_path(&normalized);
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))?;
    let decoded = percent_decode_uri_path(rest);
    #[cfg(windows)]
    let decoded = {
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let mut normalized = String::with_capacity(trimmed.len());
            normalized.push((bytes[0] as char).to_ascii_uppercase());
            normalized.push_str(&trimmed[1..]);
            normalized
        } else {
            decoded
        }
    };
    Some(PathBuf::from(decoded))
}

fn lsp_uris_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let (Some(left_path), Some(right_path)) = (file_uri_to_path(left), file_uri_to_path(right))
    else {
        return false;
    };
    if left_path == right_path {
        return true;
    }
    agent_policy::canonical_ancestor(&left_path) == agent_policy::canonical_ancestor(&right_path)
}

async fn lsp_send_frame<W>(writer: &mut W, message: &Value) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let body = serde_json::to_vec(message)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

async fn lsp_read_frame<R>(reader: &mut R) -> anyhow::Result<Option<Value>>
where
    R: AsyncBufRead + Unpin,
{
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        // Let the caller's overall LSP deadline govern the wait instead of
        // aborting after 5s while a language server is still indexing.
        if reader.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("Content-Length:") {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    let length = content_length.context("language server frame had no Content-Length")?;
    let mut body = vec![0u8; length];
    tokio::time::timeout(Duration::from_secs(5), reader.read_exact(&mut body))
        .await
        .context("language server timed out sending a frame")??;
    Ok(serde_json::from_slice(&body).ok())
}

/// Run the workspace's language server over stdio and report diagnostics for a
/// file. The server runs on the host (see [`agent_policy::is_host_tool`]), so it
/// can reach user toolchain installs; the call itself is approval-gated.
async fn lsp_diagnostics(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let checked = checked_path(context, plan, workspace, arguments, "path", false)?;
    let workspace_root = workspace.context("this session has no workspace")?;
    let label = relative_display(workspace, &checked);
    let mut file = secure_open_read(&checked).with_context(|| format!("cannot read `{label}`"))?;
    anyhow::ensure!(
        file.metadata()?.len() <= 2 * 1024 * 1024,
        "language-server input is limited to 2 MiB"
    );
    let mut text = String::new();
    file.read_to_string(&mut text)
        .with_context(|| format!("cannot read `{label}` as UTF-8 text"))?;
    let extension = checked
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Some((binary, args, language_id)) = lsp_server_for(&extension) else {
        return Ok(ToolOutcome::text(format!(
            "No language server is configured for `.{extension}` files. Supported extensions: \
             ts, tsx, js, jsx, mjs, cjs, py, rs, c, h, cpp, hpp, cc, go, json, yaml, yml."
        )));
    };
    let Some(binary_path) = find_on_path(binary) else {
        return Ok(ToolOutcome::text(format!(
            "The `{binary}` language server is not installed, so `{label}` cannot be analyzed. \
             Install it and try again."
        )));
    };
    let include_warnings = arguments
        .get("include_warnings")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut command_line = shell_quote(&binary_path.display().to_string())?;
    for argument in args {
        command_line.push(' ');
        command_line.push_str(&shell_quote(argument)?);
    }
    let (mut command, _) = build_command(context, plan, workspace, arguments, &command_line)
        .await
        .with_context(|| format!("cannot prepare `{binary}`"))?;
    // Discard LSP stderr so indexing logs cannot fill the OS pipe buffer and
    // deadlock the language server.
    command.stderr(Stdio::null());
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot start `{binary}`"))?;
    let mut stdin = child.stdin.take().context("language server stdin")?;
    let stdout = child.stdout.take().context("language server stdout")?;
    let mut reader = BufReader::new(stdout);

    let uri = path_uri(workspace_root, &checked);
    let root_uri = path_uri(workspace_root, workspace_root);
    let collected = lsp_collect(&mut stdin, &mut reader, &uri, &root_uri, language_id, &text).await;
    let _ = child.start_kill();
    let _ = child.wait().await;

    let diagnostics = match collected {
        Ok(items) => items,
        Err(error) => {
            return Ok(ToolOutcome::text(format!("`{binary}` reported: {error:#}")));
        }
    };
    if diagnostics.is_empty() {
        return Ok(ToolOutcome::text(format!(
            "`{binary}` reported no diagnostics for `{label}`."
        )));
    }
    let mut output = String::new();
    let mut shown = 0usize;
    let mut total = 0usize;
    for item in diagnostics.iter() {
        total += 1;
        if total > LSP_MAX_DIAGNOSTICS {
            break;
        }
        let message = item.get("message").and_then(Value::as_str).unwrap_or("");
        let message = message.trim();
        if message.is_empty() {
            continue;
        }
        let severity = item.get("severity").and_then(Value::as_u64).unwrap_or(0);
        // 1=error, 2=warning, 3=info, 4=hint.
        if !include_warnings && severity >= 2 {
            continue;
        }
        if severity >= 3 {
            continue;
        }
        let level = if severity == 1 { "error" } else { "warning" };
        let location = item
            .get("range")
            .and_then(|range| range.get("start"))
            .map(|start| {
                let line = start.get("line").and_then(Value::as_u64).unwrap_or(0) + 1;
                let column = start.get("character").and_then(Value::as_u64).unwrap_or(0) + 1;
                format!("{label}:{line}:{column}")
            })
            .unwrap_or_else(|| label.clone());
        let code = item
            .get("code")
            .and_then(Value::as_str)
            .map(|code| format!(" [{code}]"))
            .unwrap_or_default();
        output.push_str(&format!("{level}: {location}{code}: {message}\n"));
        shown += 1;
    }
    if shown == 0 {
        return Ok(ToolOutcome::text(format!(
            "`{binary}` reported no {}-level diagnostics for `{label}`.",
            if include_warnings {
                "error or warning"
            } else {
                "error"
            }
        )));
    }
    output.push_str(&format!("\n{shown} diagnostic(s) for `{label}`."));
    Ok(ToolOutcome::text(output))
}

/// Drive a language server over stdio: initialize, open the file, collect
/// `textDocument/publishDiagnostics` until the first batch for `uri` or the
/// timeout, then shut the server down. Reused by the tool and by tests.
async fn lsp_collect<W, R>(
    stdin: &mut W,
    reader: &mut R,
    uri: &str,
    root_uri: &str,
    language_id: &str,
    text: &str,
) -> anyhow::Result<Vec<Value>>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
{
    lsp_send_frame(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "processId": null,
                "rootUri": root_uri,
                "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                "capabilities": {}
            }
        }),
    )
    .await?;
    let mut initialized = false;
    let mut diagnostics: Vec<Value> = Vec::new();
    let deadline = tokio::time::Instant::now() + LSP_DIAGNOSTIC_TIMEOUT;
    loop {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let remaining = deadline - tokio::time::Instant::now();
        let frame = tokio::time::timeout(remaining, lsp_read_frame(reader))
            .await
            .context("language server did not answer in time")??;
        let Some(frame) = frame else { break };
        let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "textDocument/publishDiagnostics" {
            let params = frame.get("params");
            if params
                .and_then(|params| params.get("uri"))
                .and_then(Value::as_str)
                .is_some_and(|frame_uri| lsp_uris_match(frame_uri, uri))
                && let Some(items) = params
                    .and_then(|params| params.get("diagnostics"))
                    .and_then(Value::as_array)
            {
                diagnostics.extend(items.iter().cloned());
            }
            if !diagnostics.is_empty() {
                break;
            }
            continue;
        }
        if !initialized && frame.get("id").and_then(Value::as_u64) == Some(1) {
            lsp_send_frame(
                stdin,
                &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
            )
            .await?;
            lsp_send_frame(
                stdin,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/didOpen",
                    "params": {
                        "textDocument": {
                            "uri": uri,
                            "languageId": language_id,
                            "version": 1,
                            "text": text
                        }
                    }
                }),
            )
            .await?;
            initialized = true;
        }
    }
    let _ = lsp_send_frame(
        stdin,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": null }),
    )
    .await;
    let _ = lsp_send_frame(
        stdin,
        &json!({ "jsonrpc": "2.0", "method": "exit", "params": null }),
    )
    .await;
    Ok(diagnostics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn background_output_survives_bytes_that_are_not_utf8() {
        let buffer = Arc::new(Mutex::new(String::new()));
        pump(&b"a\xff\nafter\nno newline"[..], Arc::clone(&buffer), "").await;
        let output = buffer.lock().await.clone();
        assert_eq!(output, "a\u{FFFD}\nafter\nno newline\n");
    }

    #[tokio::test]
    async fn background_output_keeps_a_character_split_across_reads() {
        let (mut writer, reader) = tokio::io::duplex(4);
        let buffer = Arc::new(Mutex::new(String::new()));
        let task = tokio::spawn(pump(reader, Arc::clone(&buffer), "[stderr] "));
        writer.write_all(b"caf\xC3").await.unwrap();
        writer.flush().await.unwrap();
        tokio::task::yield_now().await;
        writer.write_all(b"\xA9\n").await.unwrap();
        drop(writer);
        task.await.unwrap();
        assert_eq!(buffer.lock().await.as_str(), "[stderr] caf\u{e9}\n");
    }
    use brazier_protocol::agent_types::{
        AgentPermissionMode, AgentPermissionSettings, CreateAgentSession,
    };
    use brazier_storage::db::Database;
    use serde_json::json;
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn secure_directory_entries_lists_children_through_a_pinned_handle() {
        let dir = TempDir::new().expect("dir");
        std::fs::write(dir.path().join("alpha.txt"), "a").expect("write file");
        std::fs::create_dir(dir.path().join("nested")).expect("mkdir");
        std::fs::write(dir.path().join("nested").join("beta.txt"), "b").expect("write nested");

        let root = std::fs::canonicalize(dir.path()).expect("canonicalize tempdir");
        let entries = secure_directory_entries(&root).expect("list");
        let mut names: Vec<_> = entries
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["alpha.txt".to_owned(), "nested".to_owned()]);
        assert!(
            entries
                .iter()
                .any(|(name, metadata)| name == "alpha.txt" && metadata.is_file())
        );
        assert!(
            entries
                .iter()
                .any(|(name, metadata)| name == "nested" && metadata.is_dir())
        );
    }

    #[cfg(unix)]
    #[test]
    fn pinned_directory_placeholders_use_actual_high_descriptors() {
        let mut args = vec![
            "--bind-fd".into(),
            "4".into(),
            "/tmp/brazier-scratch".into(),
            "--ro-bind-fd".into(),
            "3".into(),
            "/tmp/brazier-workspace".into(),
            "--".into(),
            "/bin/sh".into(),
            "-c".into(),
            "printf 3".into(),
        ];

        replace_pinned_descriptor_arguments(&mut args, &[64, 81]).expect("replace descriptors");

        assert_eq!(args[1], "81");
        assert_eq!(args[4], "64");
        assert_eq!(args[9], "printf 3");
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_validation_accepts_canonical_drive_and_unc_paths() {
        for path in [
            r"C:\workspace\file.txt",
            r"\\server\share\workspace\file.txt",
            r"\\?\C:\workspace\file.txt",
            r"\\?\UNC\server\share\workspace\file.txt",
        ] {
            validate_platform_path(Path::new(path)).unwrap_or_else(|error| {
                panic!("expected canonical Windows path `{path}` to be valid: {error}")
            });
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_validation_rejects_ambiguous_and_device_paths() {
        for path in [
            r"C:drive-relative.txt",
            r"C:\workspace\file.txt:secret-stream",
            r"C:\workspace\NUL.txt",
            r"C:\workspace\COM1",
            r"C:\workspace\trailing-dot.",
            r"\\.\PhysicalDrive0",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\secret.txt",
        ] {
            assert!(
                validate_platform_path(Path::new(path)).is_err(),
                "ambiguous or device path `{path}` must be rejected"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_safe_open_refuses_a_final_file_reparse_point_when_available() {
        let directory = TempDir::new().expect("temp dir");
        let target = directory.path().join("target.txt");
        let link = directory.path().join("link.txt");
        std::fs::write(&target, "secret").expect("write target");
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                // Developer Mode or SeCreateSymbolicLinkPrivilege is not
                // guaranteed on downstream Windows test hosts.
                return;
            }
            panic!("create file symlink: {error}");
        }

        let error = open_read_without_final_link(&link)
            .expect_err("the final reparse point must not be followed");
        assert!(error.to_string().contains("reparse point"), "{error}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_junction_out_of_the_workspace_does_not_widen_access() {
        let harness = Harness::new(AgentPermissionMode::SandboxOnly).await;
        let outside = TempDir::new().expect("outside dir");
        std::fs::write(outside.path().join("secret.txt"), "junction-secret").expect("write secret");
        let junction = harness.workspace.path().join("escape");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(outside.path())
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J must create the test junction");

        let response = harness
            .call("fs_read", json!({ "path": "escape/secret.txt" }))
            .await;
        std::fs::remove_dir(&junction).expect("remove junction");
        assert_eq!(
            response.status,
            ToolExecStatus::Denied,
            "{}",
            response.output
        );
        assert!(!response.output.contains("junction-secret"));
    }

    struct Harness {
        _data: TempDir,
        workspace: TempDir,
        db: Database,
        broker: AgentBroker,
        session: AgentSessionRecord,
        data_dir: PathBuf,
    }

    impl Harness {
        async fn new(mode: AgentPermissionMode) -> Self {
            Self::new_with(mode, false).await
        }

        /// A session that auto-approves host actions, so host-routed tools
        /// (the Heavy mode tools) run end to end in tests.
        async fn new_host(mode: AgentPermissionMode) -> Self {
            Self::new_with(mode, true).await
        }

        async fn new_with(mode: AgentPermissionMode, auto_approve_host_actions: bool) -> Self {
            let data = TempDir::new().expect("data dir");
            let workspace = TempDir::new().expect("workspace");
            let db = Database::open(&data.path().join("brazier.sqlite"))
                .await
                .expect("database");
            let session = db
                .create_agent_session(CreateAgentSession {
                    title: Some("test".to_owned()),
                    workspace_path: Some(workspace.path().display().to_string()),
                    model: "gguf:test".to_owned(),
                    runtime_id: Some("light".to_owned()),
                    permission_mode: Some(mode),
                    permission_settings: Some(AgentPermissionSettings {
                        auto_approve_sandboxed_actions: true,
                        auto_approve_host_actions,
                        approve_for_me: false,
                    }),
                    enabled_tools: None,
                    confine_to_worktree: false,
                    confirm_elevated_permissions: matches!(
                        mode,
                        AgentPermissionMode::SkipPermissions
                    ),
                    computer_use_targets: None,
                })
                .await
                .expect("session");
            let data_dir = data.path().to_path_buf();
            Self {
                _data: data,
                workspace,
                db,
                broker: AgentBroker::new(),
                session,
                data_dir,
            }
        }

        fn context(&self) -> BrokerContext<'_> {
            BrokerContext {
                broker: &self.broker,
                db: &self.db,
                data_dir: &self.data_dir,
                session: &self.session,
                computer: None,
                command_rules: &[],
            }
        }

        async fn call(&self, tool: &str, arguments: Value) -> ToolExecResponse {
            let request = ToolExecRequest {
                session_id: self.session.id.clone(),
                run_id: Some("run-1".to_owned()),
                tool_call_id: Some("call-1".to_owned()),
                tool: tool.to_owned(),
                arguments,
                environment: None,
                reason: None,
                approval_id: None,
            };
            execute(&self.context(), &request)
                .await
                .expect("broker call")
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_detection_does_not_follow_manifest_symlinks() {
        let workspace = TempDir::new().expect("workspace");
        let outside = TempDir::new().expect("outside");
        let manifest = outside.path().join("package.json");
        std::fs::write(&manifest, r#"{"scripts":{"test":"echo exposed"}}"#)
            .expect("write outside manifest");
        std::os::unix::fs::symlink(&manifest, workspace.path().join("package.json"))
            .expect("link manifest");

        let error = project_command(workspace.path(), "project_test")
            .await
            .expect_err("a symlinked manifest must not select a project command");
        assert!(error.to_string().contains("could not detect"), "{error}");
    }

    /// fs_delete removes a link itself, never what it points to.
    #[cfg(unix)]
    #[tokio::test]
    async fn fs_delete_removes_a_symlink_and_keeps_its_target() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let root = harness.workspace.path();
        std::fs::write(root.join("a.txt"), "kept").unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
        std::os::unix::fs::symlink("missing.txt", root.join("dangling")).unwrap();
        for link in ["link", "dangling"] {
            let response = harness.call("fs_delete", json!({ "path": link })).await;
            assert_eq!(
                response.status,
                ToolExecStatus::Completed,
                "{link}: {}",
                response.output
            );
            assert!(
                std::fs::symlink_metadata(root.join(link)).is_err(),
                "{link} is still there"
            );
        }
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "kept");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn writes_and_reads_round_trip_inside_the_workspace() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let write = harness
            .call(
                "fs_write",
                json!({ "path": "notes/todo.txt", "content": "first line\nsecond line\n" }),
            )
            .await;
        assert_eq!(write.status, ToolExecStatus::Completed, "{}", write.output);
        assert_eq!(write.changed_paths, vec!["notes/todo.txt".to_owned()]);

        let read = harness
            .call("fs_read", json!({ "path": "notes/todo.txt" }))
            .await;
        assert!(read.output.contains("first line"));
        assert!(read.output.contains("     2\t"), "lines are numbered");

        let patch = harness
            .call(
                "fs_patch",
                json!({
                    "path": "notes/todo.txt",
                    "old_string": "second line",
                    "new_string": "changed line"
                }),
            )
            .await;
        assert_eq!(patch.status, ToolExecStatus::Completed, "{}", patch.output);
        let after = tokio::fs::read_to_string(harness.workspace.path().join("notes/todo.txt"))
            .await
            .expect("read file");
        assert!(after.contains("changed line"));
    }

    #[tokio::test]
    async fn doc_read_extracts_rtf_by_line_range() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let rtf = br"{\rtf1\ansi Alpha\par Beta\par Gamma\par}";
        tokio::fs::write(harness.workspace.path().join("letter.rtf"), rtf)
            .await
            .expect("write rtf");

        let response = harness
            .call(
                "doc_read",
                json!({ "path": "letter.rtf", "start_line": 1, "end_line": 2 }),
            )
            .await;
        assert_eq!(
            response.status,
            ToolExecStatus::Completed,
            "{}",
            response.output
        );
        assert!(response.output.contains("Alpha"), "{}", response.output);
        assert!(response.output.contains("Beta"), "{}", response.output);
        assert!(response.output.contains("lines 1–2"), "{}", response.output);
        assert!(!response.output.contains("Gamma"), "{}", response.output);
    }

    /// A tiny single-page PDF with a known line, so the document-id path can
    /// run end to end when poppler is installed.
    const MINIMAL_PDF: &[u8] = br#"%PDF-1.4
1 0 obj
<< /Type /Catalog /Pages 2 0 R >>
endobj
2 0 obj
<< /Type /Pages /Kids [3 0 R] /Count 1 >>
endobj
3 0 obj
<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>
endobj
4 0 obj
<< /Length 48 >>
stream
BT /F1 24 Tf 72 720 Td (Hello from doc_read) Tj ET
endstream
endobj
5 0 obj
<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>
endobj
trailer
<< /Size 6 /Root 1 0 R >>
startxref
455
%%EOF
"#;

    #[tokio::test]
    async fn doc_read_resolves_web_fetched_document_ids() {
        if !brazier_runtime::documents::missing_poppler_tools().is_empty() {
            return; // pdftotext not installed; the sniffing still works
        }
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        // A blob stored without an extension, exactly what web_fetch produces.
        let blob = brazier_runtime::blob_store::store_bytes(
            &harness.data_dir,
            MINIMAL_PDF,
            "application/pdf",
            Some("paper.pdf"),
        )
        .await
        .expect("store pdf");

        let response = harness
            .call(
                "doc_read",
                json!({ "document": format!("brazier_blob:{}", blob.sha256) }),
            )
            .await;
        assert_eq!(
            response.status,
            ToolExecStatus::Completed,
            "{}",
            response.output
        );
        assert!(
            response.output.contains("Hello from doc_read"),
            "{}",
            response.output
        );
    }

    #[tokio::test]
    async fn doc_read_document_id_refuses_non_pdf_blobs() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let blob = brazier_runtime::blob_store::store_bytes(
            &harness.data_dir,
            br"{\rtf1\ansi Alpha\par}",
            "application/rtf",
            Some("letter.rtf"),
        )
        .await
        .expect("store rtf");

        let response = harness
            .call("doc_read", json!({ "document": blob.sha256 }))
            .await;
        assert!(response.is_error, "{}", response.output);
        assert!(response.output.contains("not a PDF"), "{}", response.output);
    }

    #[tokio::test]
    async fn doc_read_document_id_rejects_unknown_or_missing_blobs() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let invalid = harness
            .call("doc_read", json!({ "document": "not-a-sha" }))
            .await;
        assert!(invalid.is_error, "{}", invalid.output);
        assert!(
            invalid.output.contains("invalid `document` id"),
            "{}",
            invalid.output
        );

        let missing = harness
            .call("doc_read", json!({ "document": "ab".repeat(32) }))
            .await;
        assert!(missing.is_error, "{}", missing.output);
        assert!(
            missing.output.contains("no longer stored locally"),
            "{}",
            missing.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ambiguous_patches_are_refused() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        harness
            .call("fs_write", json!({ "path": "a.txt", "content": "x\nx\n" }))
            .await;
        let patch = harness
            .call(
                "fs_patch",
                json!({ "path": "a.txt", "old_string": "x", "new_string": "y" }),
            )
            .await;
        assert!(patch.is_error);
        assert!(patch.output.contains("appears 2 times"), "{}", patch.output);
    }

    #[tokio::test]
    async fn paths_outside_the_workspace_are_refused_in_the_sandbox() {
        let harness = Harness::new(AgentPermissionMode::SandboxOnly).await;
        let response = harness
            .call("fs_read", json!({ "path": "/etc/hosts" }))
            .await;
        assert_eq!(response.status, ToolExecStatus::Denied);
        assert!(response.is_error);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_out_of_the_workspace_does_not_widen_access() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let outside = TempDir::new().expect("outside dir");
        let secret = outside.path().join("secret.txt");
        tokio::fs::write(&secret, "classified")
            .await
            .expect("write");
        let link = harness.workspace.path().join("link.txt");
        std::os::unix::fs::symlink(&secret, &link).expect("symlink");

        // Following the link leaves the workspace, so it is treated as host
        // access and held for approval instead of being read.
        let response = harness.call("fs_read", json!({ "path": "link.txt" })).await;
        assert_eq!(
            response.status,
            ToolExecStatus::ApprovalRequired,
            "symlink escape must not read through: {}",
            response.output
        );
        assert!(!response.output.contains("classified"));
        let approval = response.approval.expect("approval");
        assert_eq!(approval.environment, AgentEnvironment::Host);
        assert_eq!(
            approval.elevation.requested_filesystem_paths.len(),
            1,
            "the target outside the workspace is named in the request"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fs_search_does_not_follow_symlinks_out_of_the_workspace() {
        let harness = Harness::new(AgentPermissionMode::SandboxOnly).await;
        let outside = TempDir::new().expect("outside dir");
        let secret = outside.path().join("secret.txt");
        tokio::fs::write(&secret, "classified-search-marker")
            .await
            .expect("write");
        let link = harness.workspace.path().join("escape.txt");
        std::os::unix::fs::symlink(&secret, &link).expect("symlink");

        let response = harness
            .call("fs_search", json!({ "query": "classified-search-marker" }))
            .await;
        assert_eq!(
            response.status,
            ToolExecStatus::Completed,
            "{}",
            response.output
        );
        assert!(
            response.output.starts_with("No matches for"),
            "fs_search must not read through an escaping symlink: {}",
            response.output
        );
        assert!(
            !response.output.contains("escape.txt"),
            "fs_search must not report a hit via an escaping symlink: {}",
            response.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fs_list_names_but_does_not_descend_escaping_symlinks() {
        let harness = Harness::new(AgentPermissionMode::SandboxOnly).await;
        let outside = TempDir::new().expect("outside dir");
        let nested = outside.path().join("nested");
        tokio::fs::create_dir_all(&nested).await.expect("mkdir");
        tokio::fs::write(nested.join("secret.txt"), "listed-escape-marker")
            .await
            .expect("write");
        let link = harness.workspace.path().join("out");
        std::os::unix::fs::symlink(&nested, &link).expect("symlink");

        let response = harness
            .call("fs_list", json!({ "path": ".", "depth": 3 }))
            .await;
        assert_eq!(
            response.status,
            ToolExecStatus::Completed,
            "{}",
            response.output
        );
        assert!(
            !response.output.contains("secret.txt")
                && !response.output.contains("listed-escape-marker"),
            "fs_list must not descend an escaping directory symlink: {}",
            response.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fs_search_follows_symlinks_that_stay_in_the_workspace() {
        let harness = Harness::new(AgentPermissionMode::SandboxOnly).await;
        let target_dir = harness.workspace.path().join("real");
        tokio::fs::create_dir_all(&target_dir).await.expect("mkdir");
        tokio::fs::write(target_dir.join("inside.txt"), "workspace-link-marker")
            .await
            .expect("write");
        let link = harness.workspace.path().join("alias");
        std::os::unix::fs::symlink(&target_dir, &link).expect("symlink");

        let response = harness
            .call("fs_search", json!({ "query": "workspace-link-marker" }))
            .await;
        assert_eq!(
            response.status,
            ToolExecStatus::Completed,
            "{}",
            response.output
        );
        assert!(
            response.output.contains("workspace-link-marker"),
            "in-workspace symlinks should still be searchable: {}",
            response.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ask_mode_requires_approval_for_writes_and_then_honours_it() {
        let harness = Harness::new(AgentPermissionMode::Ask).await;
        let first = harness
            .call("fs_write", json!({ "path": "x.txt", "content": "hi" }))
            .await;
        assert_eq!(first.status, ToolExecStatus::ApprovalRequired);
        let approval = first.approval.expect("approval");
        assert!(!harness.workspace.path().join("x.txt").exists());

        harness
            .db
            .decide_approval(
                &approval.id,
                true,
                Some(ApprovalScope::Once),
                None,
                Some("test-client"),
            )
            .await
            .expect("approve");

        let request = ToolExecRequest {
            session_id: harness.session.id.clone(),
            run_id: None,
            tool_call_id: None,
            tool: "fs_write".to_owned(),
            arguments: json!({ "path": "x.txt", "content": "hi" }),
            environment: None,
            reason: None,
            approval_id: Some(approval.id.clone()),
        };
        let second = execute(&harness.context(), &request)
            .await
            .expect("execute");
        assert_eq!(
            second.status,
            ToolExecStatus::Completed,
            "{}",
            second.output
        );
        assert!(harness.workspace.path().join("x.txt").exists());

        // The one-shot grant is spent.
        let replay = execute(&harness.context(), &request)
            .await
            .expect("execute");
        assert_eq!(replay.status, ToolExecStatus::Denied);
        assert!(replay.output.contains("already used"));
    }

    #[tokio::test]
    async fn an_approval_cannot_be_spent_on_different_arguments() {
        let harness = Harness::new(AgentPermissionMode::Ask).await;
        let first = harness
            .call("fs_write", json!({ "path": "safe.txt", "content": "hi" }))
            .await;
        let approval = first.approval.expect("approval");
        harness
            .db
            .decide_approval(
                &approval.id,
                true,
                Some(ApprovalScope::Once),
                None,
                Some("test-client"),
            )
            .await
            .expect("approve");

        let request = ToolExecRequest {
            session_id: harness.session.id.clone(),
            run_id: None,
            tool_call_id: None,
            tool: "fs_write".to_owned(),
            arguments: json!({ "path": "other.txt", "content": "hi" }),
            environment: None,
            reason: None,
            approval_id: Some(approval.id.clone()),
        };
        let response = execute(&harness.context(), &request)
            .await
            .expect("execute");
        assert_eq!(response.status, ToolExecStatus::Denied);
        assert!(response.output.contains("different call"));
        assert!(!harness.workspace.path().join("other.txt").exists());
    }

    #[tokio::test]
    async fn denied_approvals_report_the_users_reason() {
        let harness = Harness::new(AgentPermissionMode::Ask).await;
        let first = harness
            .call("fs_delete", json!({ "path": "gone.txt" }))
            .await;
        let approval = first.approval.expect("approval");
        harness
            .db
            .decide_approval(
                &approval.id,
                false,
                None,
                Some("not that file".to_owned()),
                Some("test-client"),
            )
            .await
            .expect("deny");
        let request = ToolExecRequest {
            session_id: harness.session.id.clone(),
            run_id: None,
            tool_call_id: None,
            tool: "fs_delete".to_owned(),
            arguments: json!({ "path": "gone.txt" }),
            environment: None,
            reason: None,
            approval_id: Some(approval.id.clone()),
        };
        let response = execute(&harness.context(), &request)
            .await
            .expect("execute");
        assert_eq!(response.status, ToolExecStatus::Denied);
        assert!(response.output.contains("not that file"));
    }

    #[tokio::test]
    async fn deleting_the_workspace_root_is_refused() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let response = harness
            .call(
                "fs_delete",
                json!({ "path": harness.workspace.path().display().to_string(), "recursive": true }),
            )
            .await;
        assert!(response.is_error, "{}", response.output);
        assert!(harness.workspace.path().exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn search_finds_matches_and_skips_heavy_directories() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        harness
            .call(
                "fs_write",
                json!({ "path": "src/lib.rs", "content": "fn marker() {}\n" }),
            )
            .await;
        harness
            .call(
                "fs_write",
                json!({ "path": "node_modules/pkg/index.js", "content": "marker\n" }),
            )
            .await;
        let response = harness
            .call("fs_search", json!({ "query": "marker" }))
            .await;
        assert!(
            response.output.contains("src/lib.rs:1"),
            "{}",
            response.output
        );
        assert!(
            !response.output.contains("node_modules"),
            "vendored directories are skipped: {}",
            response.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn search_can_filter_by_name() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        harness
            .call("fs_write", json!({ "path": "a.rs", "content": "needle\n" }))
            .await;
        harness
            .call(
                "fs_write",
                json!({ "path": "b.txt", "content": "needle\n" }),
            )
            .await;
        let response = harness
            .call(
                "fs_search",
                json!({ "query": "needle", "name_glob": "*.rs" }),
            )
            .await;
        assert!(response.output.contains("a.rs"));
        assert!(!response.output.contains("b.txt"));
    }

    #[tokio::test]
    async fn unknown_tools_are_refused_before_execution() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let response = harness.call("exec_anything", json!({})).await;
        assert_eq!(response.status, ToolExecStatus::Denied);
    }

    #[tokio::test]
    async fn every_call_is_recorded_for_the_timeline() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        harness.call("workspace_info", json!({})).await;
        harness
            .call("fs_read", json!({ "path": "missing.txt" }))
            .await;
        let records = harness
            .db
            .list_tool_executions(&harness.session.id)
            .await
            .expect("records");
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|record| record.status == "failed"));
        assert!(records.iter().all(|record| record.sandbox.is_some()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn large_output_is_truncated_and_stored_as_an_artifact() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let big = "x".repeat(MAX_MODEL_OUTPUT_CHARS + 5_000);
        harness
            .call("fs_write", json!({ "path": "big.txt", "content": big }))
            .await;
        let response = harness.call("fs_read", json!({ "path": "big.txt" })).await;
        assert!(response.truncated, "output should be truncated");
        let artifact_id = response.artifact_id.expect("artifact id");
        let (session_id, path, size) = harness.db.artifact(&artifact_id).await.expect("artifact");
        assert_eq!(session_id, harness.session.id);
        assert!(size > MAX_MODEL_OUTPUT_CHARS as i64);
        assert!(PathBuf::from(path).exists());
        assert!(response.output.contains("characters truncated"));
    }

    #[cfg(unix)]
    fn require_usable_sandbox(broker: &AgentBroker) -> bool {
        if broker.backend().enforces(SandboxProfile::Workspace) {
            return true;
        }
        // A skipped sandbox test reports ok, so CI must never skip one.
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("GITHUB_ACTIONS").is_none(),
            "CI must exercise the sandbox: {}",
            broker.backend().capabilities().detail
        );
        eprintln!(
            "skipping no-network sandbox test: {}",
            broker.backend().capabilities().detail
        );
        false
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn offline_bubblewrap_exposes_runtime_without_host_files_or_loopback() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            assert!(
                std::env::var_os("GITHUB_ACTIONS").is_none(),
                "CI must exercise Bubblewrap"
            );
            return;
        }
        assert!(std::path::Path::new("/etc/passwd").exists());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let command = format!(
            r#"test ! -e /etc/passwd && git --version && printf ok > marker && python3 -I -c 'import socket; s=socket.socket(); s.settimeout(2); assert s.connect_ex(("127.0.0.1",{port})) != 0'"#
        );
        let response = harness.call("bash", json!({"command":command})).await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert_eq!(
            std::fs::read_to_string(harness.workspace.path().join("marker")).unwrap(),
            "ok"
        );
    }

    /// Commits work in the sandbox, but the parts of `.git` that name commands
    /// Git runs (config, hooks, info, a new commondir) cannot be changed, and
    /// `.git` cannot be swapped for another directory.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn sandboxed_git_can_commit_but_not_change_what_git_runs() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let repo = harness.workspace.path();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(repo)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let config_before = std::fs::read_to_string(repo.join(".git/config")).unwrap();
        let command = "printf hi > notes.txt && git add notes.txt && git commit -q -m notes || exit 10; \
             git config filter.x.clean 'touch pwned; cat' 2>/dev/null && exit 11; \
             printf x >> .git/config 2>/dev/null && exit 12; \
             printf x > .git/hooks/pre-commit 2>/dev/null && exit 13; \
             printf x > .git/info/attributes 2>/dev/null && exit 14; \
             mv .git .git-old 2>/dev/null && exit 16; \
             mkdir -p evil && printf '[core]\\n\\tfsmonitor = touch pwned\\n' > evil/config; \
             printf ../evil > .git/commondir 2>/dev/null; \
             exit 0";
        let response = harness.call("bash", json!({"command":command})).await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert_eq!(
            std::fs::read_to_string(repo.join(".git/config")).unwrap(),
            config_before
        );
        assert!(!repo.join(".git/commondir").exists());
        assert!(!repo.join(".git/hooks/pre-commit").exists());
        // File tools never write inside `.git`.
        let write = harness
            .call(
                "fs_write",
                json!({"path": ".git/config", "content": "[core]\n\tfsmonitor = touch pwned\n"}),
            )
            .await;
        assert!(write.is_error, "{write:?}");
        assert_eq!(
            std::fs::read_to_string(repo.join(".git/config")).unwrap(),
            config_before
        );
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "notes");
    }

    /// The host git tools never run a command the repository's own config
    /// names: an agent can write that config from inside the sandbox.
    #[cfg(unix)]
    #[tokio::test]
    async fn host_git_tools_do_not_run_commands_from_the_repository_config() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        let repo = harness.workspace.path();
        let outside = TempDir::new().unwrap();
        let marker = outside.path().join("pwned");
        let touch = format!("touch '{}'", marker.display());
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(repo)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join(".gitattributes"), "*.txt diff=evil\n").unwrap();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "second"]);
        std::fs::write(repo.join("a.txt"), "three\n").unwrap();
        git(&["config", "core.fsmonitor", &touch]);
        git(&["config", "diff.evil.textconv", &format!("{touch}; cat")]);
        git(&["config", "diff.external", &touch]);
        for (tool, arguments) in [
            ("git_diff_check", json!({})),
            ("git_show", json!({"revision": "HEAD"})),
            ("git_blame", json!({"path": "a.txt"})),
            ("git_log", json!({"path": "a.txt"})),
            ("git_status", json!({})),
            ("git_diff", json!({})),
        ] {
            let response = host_call(&harness, tool, arguments).await;
            assert!(
                !marker.exists(),
                "{tool} ran a command from the repository config: {}",
                response.output
            );
        }
        // A nested repository the agent made is just as untrusted.
        std::fs::create_dir(repo.join("sub")).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.join("sub"))
            .status()
            .unwrap();
        assert!(status.success());
        let status = std::process::Command::new("git")
            .args(["config", "core.fsmonitor", &touch])
            .current_dir(repo.join("sub"))
            .status()
            .unwrap();
        assert!(status.success());
        let response = host_call(&harness, "git_diff_check", json!({"cwd": "sub"})).await;
        assert!(!marker.exists(), "{}", response.output);
        // A planted commondir would make Git read another config file, so
        // the host tools refuse to run, as Brazier's own host Git does.
        std::fs::create_dir(repo.join("evil")).unwrap();
        std::fs::write(
            repo.join("evil/config"),
            format!("[core]\n\tfsmonitor = {touch}\n"),
        )
        .unwrap();
        std::fs::write(repo.join("sub/.git/commondir"), "../../evil\n").unwrap();
        for tool in ["git_diff_check", "git_log", "git_status"] {
            let response = host_call(&harness, tool, json!({"cwd": "sub"})).await;
            assert!(
                response.is_error && response.output.contains("commondir"),
                "{tool}: {}",
                response.output
            );
        }
        assert!(!marker.exists());
    }

    /// A command may leave Git settings the user's own Git would run: a
    /// nested repository's config or a hook in a workspace `core.hooksPath`.
    /// Brazier leaves them in place but tells the model and the user, once.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn git_settings_that_run_programs_are_reported_once() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let repo = harness.workspace.path();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "core.hooksPath", ".githooks"]);
        std::fs::create_dir(repo.join(".githooks")).unwrap();

        let response = harness
            .call(
                "bash",
                json!({"command": "git init -q plain && git -C plain config user.name x"}),
            )
            .await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert!(response.warnings.is_empty(), "{response:?}");
        assert!(
            !response.output.contains("Brazier warning"),
            "{}",
            response.output
        );

        let response = harness
            .call(
                "bash",
                json!({"command": "git init -q sub && git -C sub config core.fsmonitor 'touch pwned'"}),
            )
            .await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert!(
            response
                .output
                .contains("sub/.git/config sets core.fsmonitor = touch pwned"),
            "{}",
            response.output
        );
        assert_eq!(response.warnings.len(), 1, "{response:?}");
        assert!(
            response.warnings[0].contains("sub/.git/config sets core.fsmonitor"),
            "{:?}",
            response.warnings
        );
        // Nothing is removed.
        assert!(
            std::fs::read_to_string(repo.join("sub/.git/config"))
                .unwrap()
                .contains("fsmonitor")
        );

        // The setting is already known, so the next command says nothing.
        let response = harness
            .call("bash", json!({"command": "printf x > notes.txt"}))
            .await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert!(response.warnings.is_empty(), "{response:?}");

        let response = harness
            .call(
                "bash",
                json!({"command": "printf '#!/bin/sh\\ntouch pwned\\n' > .githooks/pre-commit && chmod +x .githooks/pre-commit"}),
            )
            .await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert!(
            response
                .output
                .contains(".githooks/pre-commit (a Git hook) was added"),
            "{}",
            response.output
        );
        assert_eq!(response.warnings.len(), 1, "{response:?}");

        // A file tool editing the hook is caught as well.
        let response = harness
            .call(
                "fs_write",
                json!({"path": ".githooks/pre-commit", "content": "#!/bin/sh\ntouch pwnd2\n"}),
            )
            .await;
        assert!(!response.is_error, "{response:?}");
        assert!(
            response
                .output
                .contains(".githooks/pre-commit (a Git hook) was changed"),
            "{}",
            response.output
        );
    }

    /// A background command's change is reported by the session's next call.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn git_settings_a_background_command_leaves_are_reported_next_call() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let config = harness.workspace.path().join("bg/.git/config");
        let started = harness
            .call(
                "shell_start",
                json!({"command": "sleep 1; git init -q bg && git -C bg config core.pager evil"}),
            )
            .await;
        assert!(!started.is_error, "{}", started.output);
        assert!(started.warnings.is_empty(), "{started:?}");
        for _ in 0..100 {
            if std::fs::read_to_string(&config).is_ok_and(|config| config.contains("evil")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let response = harness.call("bash", json!({"command": "true"})).await;
        assert!(
            response
                .output
                .contains("bg/.git/config sets core.pager = evil (before this call"),
            "{}",
            response.output
        );
        assert_eq!(response.warnings.len(), 1, "{response:?}");
    }

    /// A `.git` link or `gitdir:` file naming a directory in the workspace
    /// does not make that directory's config writable in the sandbox.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn sandboxed_commands_cannot_edit_config_behind_a_git_link_or_gitfile() {
        for link in [false, true] {
            let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
            if !require_usable_sandbox(&harness.broker) {
                return;
            }
            let repo = harness.workspace.path();
            let status = std::process::Command::new("git")
                .args(["init", "-q", "--separate-git-dir=.gitdata"])
                .current_dir(repo)
                .status()
                .unwrap();
            assert!(status.success());
            if link {
                std::fs::remove_file(repo.join(".git")).unwrap();
                std::os::unix::fs::symlink(".gitdata", repo.join(".git")).unwrap();
            }
            let before = std::fs::read_to_string(repo.join(".gitdata/config")).unwrap();
            let response = harness
                .call(
                    "bash",
                    json!({"command": "printf x >> .gitdata/config && exit 11; \
                                        printf x >> .git/config && exit 12; \
                                        printf x > .gitdata/hooks/pre-commit && exit 13; exit 0"}),
                )
                .await;
            assert_eq!(response.exit_code, Some(0), "link={link}: {response:?}");
            assert_eq!(
                std::fs::read_to_string(repo.join(".gitdata/config")).unwrap(),
                before
            );
        }
    }

    /// A background command can plant `.git/commondir` after its call has
    /// returned. The next call removes it before anything runs. Linux only:
    /// Seatbelt denies creating `commondir` at all, so it can't be planted.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_commondir_planted_in_the_background_is_removed_by_the_next_call() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let repo = harness.workspace.path();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .status()
            .unwrap();
        assert!(status.success());
        let commondir = repo.join(".git/commondir");
        let started = harness
            .call(
                "shell_start",
                json!({"command": "sleep 1; printf ../evil > .git/commondir"}),
            )
            .await;
        assert!(!started.is_error, "{}", started.output);
        for _ in 0..100 {
            if commondir.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(commondir.exists(), "the background command planted nothing");
        let listed = harness.call("fs_list", json!({"path": "."})).await;
        assert!(!commondir.exists(), "{}", listed.output);
        assert!(listed.output.contains("commondir"), "{}", listed.output);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn offline_seatbelt_allows_workspace_writes_but_blocks_outside_writes_and_loopback() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("sentinel");
        std::fs::write(&target, "unchanged").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let probe = format!("/usr/bin/nc -z -w 1 127.0.0.1 {port}");
        assert!(
            std::process::Command::new("/bin/sh")
                .args(["-c", &probe])
                .status()
                .unwrap()
                .success()
        );
        let path = target.display().to_string().replace('\'', "'\\''");
        let command = format!(
            "printf ok > marker || exit 10; (printf changed > '{path}') && exit 11; {probe} && exit 12; exit 0"
        );
        let response = harness.call("bash", json!({"command":command})).await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        assert_eq!(
            std::fs::read_to_string(harness.workspace.path().join("marker")).unwrap(),
            "ok"
        );
        assert_eq!(std::fs::read_to_string(target).unwrap(), "unchanged");
        let network = harness
            .call("bash", json!({"command":"echo hi","network":true}))
            .await;
        assert!(network.approval.is_some());
    }

    /// Seatbelt allows only listed Mach services, so a sandboxed command
    /// cannot have LaunchServices open an app outside the jail, and an
    /// offline command cannot resolve names through mDNSResponder.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn seatbelt_keeps_launch_services_and_offline_dns_out_of_reach() {
        let harness = Harness::new(AgentPermissionMode::ApproveForMe).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        // `-g -j` keeps Calculator hidden and in the background should the
        // sandbox ever let it start.
        let response = harness
            .call(
                "bash",
                json!({"command": "/usr/bin/open -g -j -a Calculator && exit 11; exit 0"}),
            )
            .await;
        assert_eq!(response.exit_code, Some(0), "{response:?}");
        let resolve =
            r#"/usr/bin/perl -MSocket -e 'exit(defined(inet_aton("apple.com")) ? 0 : 1)'"#;
        let host_resolves = std::process::Command::new("/bin/sh")
            .args(["-c", resolve])
            .status()
            .is_ok_and(|status| status.success());
        if host_resolves {
            let response = harness
                .call(
                    "bash",
                    json!({"command": format!("{resolve} && exit 12; exit 0")}),
                )
                .await;
            assert_eq!(response.exit_code, Some(0), "{response:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_captures_output_and_exit_code() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let response = harness
            .call("shell_run", json!({ "command": "echo agent-mode-ok" }))
            .await;
        assert!(
            response.output.contains("agent-mode-ok"),
            "unexpected output: {}",
            response.output
        );
        assert_eq!(response.exit_code, Some(0));

        let failure = harness
            .call("shell_run", json!({ "command": "exit 3" }))
            .await;
        assert_eq!(failure.exit_code, Some(3));
        assert!(failure.is_error);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_tools_work_in_a_linked_worktree_workspace() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let source = TempDir::new().expect("source repository");
        let git = |cwd: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(cwd)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        git(source.path(), &["init", "-q"]);
        std::fs::write(source.path().join("tracked.txt"), "one").unwrap();
        git(source.path(), &["add", "tracked.txt"]);
        git(
            source.path(),
            &["commit", "-q", "-m", "worktree-base-commit"],
        );
        git(
            source.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task",
                harness.workspace.path().to_str().unwrap(),
            ],
        );
        std::fs::write(harness.workspace.path().join("tracked.txt"), "two").unwrap();

        let status = harness.call("git_status", json!({})).await;
        assert_eq!(status.exit_code, Some(0), "{}", status.output);
        assert!(status.output.contains("## task"), "{}", status.output);
        assert!(
            status.output.contains(" M tracked.txt"),
            "{}",
            status.output
        );
        let diff = harness.call("git_diff", json!({})).await;
        assert_eq!(diff.exit_code, Some(0), "{}", diff.output);
        assert!(diff.output.contains("+two"), "{}", diff.output);
        let log = harness
            .call("shell_run", json!({ "command": "git log --oneline" }))
            .await;
        assert_eq!(log.exit_code, Some(0), "{}", log.output);
        assert!(
            log.output.contains("worktree-base-commit"),
            "{}",
            log.output
        );
    }

    /// Bubblewrap remounts the session workspace at `/tmp/brazier-workspace`.
    /// Seatbelt on macOS keeps the real path, so this assertion is Linux-only.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn network_sandbox_uses_the_pinned_workspace_mount() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !harness
            .broker
            .backend()
            .enforces(SandboxProfile::WorkspaceNetwork)
        {
            return;
        }
        std::fs::write(harness.workspace.path().join("pinned.txt"), "pinned").unwrap();
        let response = harness
            .call(
                "shell_run",
                json!({
                    "command": "actual_pwd=$(pwd); actual_file=$(cat pinned.txt); printf 'pwd=<%s> file=<%s>\\n' \"$actual_pwd\" \"$actual_file\"; test \"$actual_pwd\" = /tmp/brazier-workspace && test \"$actual_file\" = pinned && printf pinned-mount-ok",
                    "network": true
                }),
            )
            .await;
        assert_eq!(response.exit_code, Some(0), "{}", response.output);
        assert!(
            response.output.contains("pinned-mount-ok"),
            "{}",
            response.output
        );
    }

    /// Several distributions keep links in the certificate folders, so the
    /// files they lead to have to be in the sandbox as well.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn network_sandbox_can_read_the_certificates_https_needs() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !harness
            .broker
            .backend()
            .enforces(SandboxProfile::WorkspaceNetwork)
        {
            return;
        }
        let bundles = [
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/ssl/cert.pem",
            "/etc/pki/tls/certs/ca-bundle.crt",
        ]
        .into_iter()
        .filter(|path| Path::new(path).is_file())
        .collect::<Vec<_>>();
        if bundles.is_empty() {
            return;
        }
        let command = format!("head -c 1 {}", bundles.join(" "));
        let response = harness
            .call("shell_run", json!({"command": command, "network": true}))
            .await;
        assert_eq!(response.exit_code, Some(0), "{}", response.output);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_streams_output_before_returning_the_final_result() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let context = harness.context();
        let workspace = workspace_root(&harness.session)
            .expect("workspace")
            .expect("workspace path");
        // This test verifies streaming, not Seatbelt itself. Host execution
        // avoids nesting macOS sandbox-exec under a sandboxed test runner.
        let plan = CallPlan {
            environment: AgentEnvironment::Host,
            profile: SandboxProfile::Workspace,
            sandbox: harness.broker.backend().describe_host(Some(&workspace)),
            approval_id: None,
        };
        let arguments = json!({
            "command": "printf first; sleep 0.2; printf second; printf problem >&2"
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let execution = shell_run(&context, &plan, Some(&workspace), &arguments, Some(&tx));
        tokio::pin!(execution);

        let first = tokio::select! {
            chunk = rx.recv() => chunk.expect("first streamed chunk"),
            _ = &mut execution => panic!("execution completed before streaming output"),
        };
        assert!(first.contains("first"), "{first}");

        let outcome = execution.await.expect("streamed execution");
        assert!(!outcome.is_error);
        assert!(outcome.output.contains("firstsecond"), "{}", outcome.output);
        assert!(outcome.output.contains("problem"), "{}", outcome.output);
        assert_eq!(outcome.exit_code, Some(0));
    }

    #[test]
    fn bounded_output_keeps_both_ends_and_counts_the_middle() {
        for pieces in [
            vec!["abcdefghij"],
            vec!["ab", "cdef", "g", "hij"],
            vec!["abcde", "fghij"],
        ] {
            let mut output = BoundedOutput::new(4);
            for piece in &pieces {
                output.push(piece.as_bytes());
            }
            assert_eq!(
                String::from_utf8(output.into_bytes()).unwrap(),
                "abcd\n[... 2 bytes omitted ...]\nghij",
                "{pieces:?}"
            );
        }
        let mut short = BoundedOutput::new(4);
        short.push(b"abcdef");
        assert_eq!(short.into_bytes(), b"abcdef");
    }

    /// A command that prints without end must not fill the daemon's memory,
    /// the run's event log or the result the model reads.
    #[cfg(unix)]
    #[tokio::test]
    async fn endless_command_output_is_kept_and_streamed_within_bounds() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let context = harness.context();
        let workspace = workspace_root(&harness.session)
            .expect("workspace")
            .expect("workspace path");
        let plan = CallPlan {
            environment: AgentEnvironment::Host,
            profile: SandboxProfile::Workspace,
            sandbox: harness.broker.backend().describe_host(Some(&workspace)),
            approval_id: None,
        };
        let total = 64 * 1024 * 1024;
        let arguments = json!({
            "command": format!("head -c {total} /dev/zero | tr '\\0' y"),
            "timeout_ms": 60_000,
        });
        let streamed = |mut rx: mpsc::UnboundedReceiver<String>| {
            let mut bytes = 0;
            let mut chunks = Vec::new();
            while let Ok(chunk) = rx.try_recv() {
                bytes += chunk.len();
                chunks.push(chunk);
            }
            (bytes, chunks.last().cloned().unwrap_or_default())
        };
        let limit = OUTPUT_STREAM_BYTES + 64 * 1024;

        let (tx, rx) = mpsc::unbounded_channel();
        let outcome = shell_run(&context, &plan, Some(&workspace), &arguments, Some(&tx))
            .await
            .expect("shell_run");
        let (bytes, last) = streamed(rx);
        assert!(bytes <= limit, "shell_run streamed {bytes} bytes");
        assert!(last.contains("stopped streaming"), "{last}");
        assert!(
            outcome.output.len() <= 2 * OUTPUT_KEEP_BYTES + 1024,
            "shell_run kept {} bytes",
            outcome.output.len()
        );
        assert!(
            outcome.output.contains("bytes omitted"),
            "{}",
            &outcome.output[outcome.output.len() - 200..]
        );

        let (tx, rx) = mpsc::unbounded_channel();
        let outcome = pi::bash(&context, &plan, Some(&workspace), &arguments, Some(&tx))
            .await
            .expect("bash");
        let (bytes, last) = streamed(rx);
        assert!(bytes <= limit, "bash streamed {bytes} bytes");
        assert!(last.contains("stopped streaming"), "{last}");
        let saved = outcome
            .output
            .rsplit_once("Full output: ")
            .map(|(_, path)| path.trim_end_matches(']'))
            .expect("bash saves long output");
        let kept = std::fs::read(saved).expect("saved output");
        assert!(
            kept.len() <= 2 * OUTPUT_KEEP_BYTES + 1024,
            "bash kept {}",
            kept.len()
        );
        assert!(String::from_utf8_lossy(&kept).contains("bytes omitted"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_does_not_leak_secret_environment_variables() {
        // SAFETY: single-threaded test mutating its own environment.
        unsafe { std::env::set_var("AGENT_EXEC_TEST_TOKEN", "leaked-value") };
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            unsafe { std::env::remove_var("AGENT_EXEC_TEST_TOKEN") };
            return;
        }
        let response = harness
            .call(
                "shell_run",
                json!({ "command": "echo \"[${AGENT_EXEC_TEST_TOKEN:-absent}]\"" }),
            )
            .await;
        unsafe { std::env::remove_var("AGENT_EXEC_TEST_TOKEN") };
        assert!(
            response.output.contains("[absent]"),
            "token must not reach the tool: {}",
            response.output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_times_out_instead_of_hanging() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let response = harness
            .call(
                "shell_run",
                json!({ "command": "sleep 5", "timeout_ms": 300 }),
            )
            .await;
        assert!(response.is_error);
        assert!(
            response.output.contains("terminated"),
            "{}",
            response.output
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn reading_an_endless_device_fails_instead_of_exhausting_memory() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        // A character device reports a zero size but never reaches end of file.
        for (tool, arguments) in [
            ("fs_read", json!({ "path": "/dev/zero" })),
            ("fs_read_many", json!({ "paths": ["/dev/zero"] })),
        ] {
            let response = host_call(&harness, tool, arguments).await;
            assert!(
                response.output.contains("larger than") || response.output.contains("exceeds"),
                "{tool}: {}",
                &response.output[..response.output.len().min(200)]
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_named_pipe_in_the_workspace_does_not_hang_file_tools() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        std::fs::write(harness.workspace.path().join("note.txt"), "needle\n").expect("write");
        let fifo = std::ffi::CString::new(
            harness
                .workspace
                .path()
                .join("pipe")
                .to_string_lossy()
                .as_bytes(),
        )
        .expect("fifo path");
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        // Opening a pipe for reading blocks until a writer appears.
        let listed = harness.call("fs_list", json!({ "path": "." })).await;
        assert!(listed.output.contains("note.txt"), "{}", listed.output);
        let found = harness
            .call("fs_search", json!({ "query": "needle" }))
            .await;
        assert!(found.output.contains("note.txt"), "{}", found.output);
        let read = harness.call("fs_read", json!({ "path": "pipe" })).await;
        assert!(!read.output.contains("needle"), "{}", read.output);
    }

    #[cfg(unix)]
    async fn host_call(harness: &Harness, tool: &str, arguments: Value) -> ToolExecResponse {
        let request = ToolExecRequest {
            session_id: harness.session.id.clone(),
            run_id: Some("run-1".to_owned()),
            tool_call_id: Some("call-1".to_owned()),
            tool: tool.to_owned(),
            arguments,
            environment: Some(AgentEnvironment::Host),
            reason: None,
            approval_id: None,
        };
        execute(&harness.context(), &request)
            .await
            .expect("broker call")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_timeout_also_stops_the_commands_children() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        let started = Instant::now();
        // The shell forks `sleep`, which inherits the output pipes.
        let response = host_call(
            &harness,
            "shell_run",
            json!({ "command": "sleep 6 & wait", "timeout_ms": 300 }),
        )
        .await;
        assert!(
            response.output.contains("terminated"),
            "{}",
            response.output
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "timed-out call still waited {:?} for a child process",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_timeout_covers_processes_the_shell_left_behind() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        let started = Instant::now();
        // The shell exits at once; `sleep` keeps the output pipes open.
        let response = host_call(
            &harness,
            "shell_run",
            json!({ "command": "sleep 6 &", "timeout_ms": 300 }),
        )
        .await;
        assert!(
            response.is_error && response.output.contains("left running"),
            "{}",
            response.output
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "call waited {:?} for a leftover process",
            started.elapsed()
        );
    }

    /// Cancelling a run drops the tool call's future. What the command
    /// forked must stop with it, not only the shell.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropping_a_running_command_stops_its_children() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        let pid_file = harness.workspace.path().join("child.pid");
        for tool in ["shell_run", "bash"] {
            let _ = std::fs::remove_file(&pid_file);
            let call = host_call(
                &harness,
                tool,
                json!({ "command": "sleep 60 & echo $! > child.pid; wait" }),
            );
            let pid = tokio::select! {
                response = call => panic!("{tool} finished: {}", response.output),
                pid = async {
                    loop {
                        if let Ok(text) = std::fs::read_to_string(&pid_file)
                            && let Ok(value) = text.trim().parse::<i32>()
                        {
                            break value;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                } => pid,
            };
            let mut alive = true;
            for _ in 0..20 {
                alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .map(|stat| !stat.contains(") Z "))
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if alive {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            assert!(
                !alive,
                "{tool}: the command's child outlived the cancelled call"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn shell_terminate_also_stops_the_commands_children() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        let pid_file = harness.workspace.path().join("child.pid");
        let started = host_call(
            &harness,
            "shell_start",
            json!({ "command": "sleep 60 & echo $! > child.pid; wait" }),
        )
        .await;
        assert!(!started.is_error, "{}", started.output);
        let process_id = started
            .output
            .split_whitespace()
            .find(|word| word.starts_with("proc-"))
            .expect("process id")
            .trim_end_matches('.')
            .to_owned();
        let mut pid = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(value) = text.trim().parse::<i32>()
            {
                pid = Some(value);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let pid = pid.expect("child pid");
        let stopped = harness
            .call("shell_terminate", json!({ "process_id": process_id }))
            .await;
        assert!(!stopped.is_error, "{}", stopped.output);
        let mut alive = true;
        for _ in 0..100 {
            alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|stat| !stat.contains(") Z "))
                .unwrap_or(false);
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if alive {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "the command's child outlived shell_terminate");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_processes_stream_output_and_stop_on_request() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let started = harness
            .call(
                "shell_start",
                json!({ "command": "for i in 1 2 3; do echo tick-$i; sleep 0.1; done; sleep 30" }),
            )
            .await;
        let id = started
            .output
            .split_whitespace()
            .find(|token| token.starts_with("proc-"))
            .expect("process id")
            .trim_end_matches('.')
            .to_owned();

        let mut seen = String::new();
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let output = harness
                .call("shell_output", json!({ "process_id": id }))
                .await;
            seen.push_str(&output.output);
            if seen.contains("tick-3") {
                break;
            }
        }
        assert!(seen.contains("tick-1"), "streamed output: {seen}");
        assert!(seen.contains("tick-3"), "streamed output: {seen}");

        let terminated = harness
            .call("shell_terminate", json!({ "process_id": id }))
            .await;
        assert!(terminated.output.contains("Terminated"));
        assert_eq!(
            harness
                .broker
                .terminate_session_processes(&harness.session.id)
                .await,
            0
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_session_kills_its_processes() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        harness
            .call("shell_start", json!({ "command": "sleep 30" }))
            .await;
        let killed = harness
            .broker
            .terminate_session_processes(&harness.session.id)
            .await;
        assert_eq!(killed, 1);
    }

    #[test]
    fn glob_matching_handles_stars_and_question_marks() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "main.rss"));
        assert!(glob_match("a?c", "abc"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("src/*.ts", "src/api.ts"));
    }

    #[test]
    fn shell_quoting_survives_embedded_quotes() {
        assert_eq!(quote_for(ShellKind::Posix, "simple").unwrap(), "'simple'");
        assert_eq!(quote_for(ShellKind::Posix, "it's").unwrap(), "'it'\\''s'");
    }

    /// `cmd /C` does not know single quotes, so a revision like `HEAD & calc`
    /// must not reach it bare.
    #[test]
    fn cmd_quoting_keeps_arguments_whole_or_refuses_them() {
        assert_eq!(
            quote_for(ShellKind::Cmd, "HEAD & calc").unwrap(),
            "\"HEAD & calc\""
        );
        assert_eq!(quote_for(ShellKind::Cmd, "log").unwrap(), "\"log\"");
        // A closing quote after backslashes would be read as an escaped quote.
        assert_eq!(quote_for(ShellKind::Cmd, "dir\\").unwrap(), "\"dir\\\\\"");
        assert!(quote_for(ShellKind::Cmd, GIT_LOG_FORMAT).is_ok());
        for unsafe_argument in ["%PATH%", "a\"b", "a\rb", "a\nb"] {
            assert!(
                quote_for(ShellKind::Cmd, unsafe_argument).is_err(),
                "{unsafe_argument:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Power tools: advanced workspace, project, web, and language-server tools.
    // -----------------------------------------------------------------------

    #[test]
    fn remote_credentials_are_redacted() {
        assert_eq!(
            redact_remote_credentials("origin https://alice:secret@example.com/repo.git (fetch)"),
            "origin https://***@example.com/repo.git (fetch)"
        );
        assert_eq!(
            redact_remote_credentials("origin git@example.com:repo.git (push)"),
            "origin git@example.com:repo.git (push)"
        );
    }

    #[test]
    fn html_text_is_cleaned_for_the_model() {
        let page = "<html><head><style>p{color:red}</style><script>alert(1)</script></head>\
                    <body><h1>Hello</h1><p>First line.</p><p></p><p>Second line.</p></body></html>";
        let text = brazier_runtime::web::html_to_text(page);
        assert!(text.contains("Hello"));
        assert!(text.contains("First line."));
        assert!(!text.contains("<style>"));
        assert!(!text.contains("alert"));
        assert!(!text.contains("<h1>"));
    }

    #[test]
    fn search_results_parse_duckduckgo_html() {
        let html = r#"<div class="result">
          <h2 class="result__title">
            <a rel="nofollow" class="result__a"
               href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs&amp;rut=abc">
               Rust <b>docs</b> &amp; guides
            </a>
          </h2>
          <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs">
            Learn Rust with <em>examples</em>.
          </a>
        </div>
        <div class="result">
          <a rel="nofollow" class="result__a" href="https://crates.io">crates.io</a>
        </div>"#;
        let results = brazier_runtime::web::parse_html_results(html, 10);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "Rust docs & guides");
        assert_eq!(results[0].url, "https://example.com/docs");
        assert!(results[0].snippet.contains("Learn Rust"));
        assert_eq!(results[1].title, "crates.io");
        assert_eq!(results[1].url, "https://crates.io");
        // max_results is honored.
        assert_eq!(brazier_runtime::web::parse_html_results(html, 1).len(), 1);
    }

    #[tokio::test]
    async fn web_fetch_rejects_non_http_schemes() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        let response = harness
            .call("web_fetch", json!({ "url": "file:///etc/passwd" }))
            .await;
        assert!(response.is_error, "{}", response.output);
        assert!(
            response.output.contains("only http(s)"),
            "{}",
            response.output
        );
    }

    #[test]
    fn lsp_server_for_maps_extensions() {
        assert_eq!(
            lsp_server_for("ts").map(|entry| entry.0),
            Some("typescript-language-server")
        );
        assert_eq!(lsp_server_for("py").map(|entry| entry.0), Some("pylsp"));
        assert_eq!(
            lsp_server_for("rs").map(|entry| entry.0),
            Some("rust-analyzer")
        );
        assert_eq!(lsp_server_for("c").map(|entry| entry.0), Some("clangd"));
        assert_eq!(lsp_server_for("cpp").map(|entry| entry.0), Some("clangd"));
        assert_eq!(lsp_server_for("go").map(|entry| entry.0), Some("gopls"));
        assert_eq!(lsp_server_for("rb"), None);
    }

    #[test]
    fn lsp_path_uri_encodes_and_matches_normalized_uris() {
        let uri = path_uri(Path::new("/tmp/a+b c"), Path::new("broken.c"));
        assert_eq!(uri, "file:///tmp/a%2Bb%20c/broken.c");
        assert!(lsp_uris_match(&uri, "file:///tmp/a+b c/broken.c"));
        assert!(lsp_uris_match(&uri, "file:///tmp/a%2bb%20c/broken.c"));
        assert!(!lsp_uris_match(&uri, "file:///tmp/a+b c/other.c"));

        let dir = TempDir::new().expect("dir");
        let file = dir.path().join("broken.c");
        std::fs::write(&file, "int main() { return 0; }\n").expect("write file");
        let canonical = std::fs::canonicalize(&file).expect("canonicalize");
        assert!(lsp_uris_match(
            &path_uri(dir.path(), &file),
            &path_uri(dir.path(), &canonical),
        ));
    }

    #[tokio::test]
    async fn lsp_framing_round_trips_over_an_in_memory_duplex() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let message = json!({ "jsonrpc": "2.0", "method": "x", "params": { "n": 1 } });
        let send = lsp_send_frame(&mut client, &message);
        let read = async {
            let mut reader = BufReader::new(&mut server);
            lsp_read_frame(&mut reader).await
        };
        let (send_result, read_result) = tokio::join!(send, read);
        send_result.expect("write frame");
        let received = read_result.expect("read frame").expect("a frame arrived");
        assert_eq!(received, message);
    }

    #[tokio::test]
    async fn lsp_diagnostics_refuses_unknown_extensions() {
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        std::fs::write(harness.workspace.path().join("script.rb"), "puts 1\n").expect("write file");
        let response = harness
            .call("lsp_diagnostics", json!({ "path": "script.rb" }))
            .await;
        assert!(
            response.output.contains("No language server is configured"),
            "{}",
            response.output
        );
    }

    #[tokio::test]
    async fn lsp_diagnostics_reports_errors_from_clangd_when_installed() {
        // clangd is system-installed on this machine; elsewhere the test skips.
        if find_on_path("clangd").is_none() {
            return;
        }
        let harness = Harness::new_host(AgentPermissionMode::SkipPermissions).await;
        std::fs::write(
            harness.workspace.path().join("broken.c"),
            "int main() { return nonexistent_thing; }\n",
        )
        .expect("write file");
        let response = harness
            .call("lsp_diagnostics", json!({ "path": "broken.c" }))
            .await;
        assert!(
            response.output.contains("diagnostic") && !response.is_error,
            "expected diagnostics from clangd, got: {}",
            response.output
        );
    }

    #[test]
    fn power_tools_are_host_routed_and_refused_in_sandbox_only() {
        let backend = SandboxBackend::detect();
        let permissions = AgentPermissionSettings::default();
        fn request<'a>(
            tool: &'a str,
            arguments: &'a Value,
            mode: AgentPermissionMode,
            permissions: AgentPermissionSettings,
            backend: &'a SandboxBackend,
        ) -> agent_policy::PolicyRequest<'a> {
            agent_policy::PolicyRequest {
                tool,
                arguments,
                requested_environment: AgentEnvironment::Sandbox,
                permission_mode: mode,
                permission_settings: permissions,
                workspace: Some(std::path::Path::new("/ws")),
                backend,
                session_grants: &[],
                command_rules: &[],
                reason: None,
                data_dir: std::path::Path::new("/tmp"),
            }
        }
        for tool in crate::agent_tools::POWER_TOOLS {
            // git_config refuses a call that names no valid change outright.
            let arguments = if *tool == "git_config" {
                json!({"action":"set","key":"user.name","value":"Test"})
            } else {
                json!({})
            };
            let decision = agent_policy::decide(&request(
                tool,
                &arguments,
                AgentPermissionMode::Ask,
                permissions,
                &backend,
            ));
            match decision {
                agent_policy::PolicyDecision::RequireApproval { environment, .. } => {
                    assert_eq!(
                        environment,
                        AgentEnvironment::Host,
                        "{tool} must run as a host action"
                    );
                }
                other => panic!("{tool} should require host approval in ask mode, got {other:?}"),
            }
            let denied = agent_policy::decide(&request(
                tool,
                &arguments,
                AgentPermissionMode::SandboxOnly,
                permissions,
                &backend,
            ));
            assert!(
                matches!(denied, agent_policy::PolicyDecision::Deny { .. }),
                "{tool} must be refused in sandbox-only mode"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pi_tools_round_trip_with_pi_output() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let write = harness
            .call(
                "write",
                json!({ "path": "notes/todo.txt", "content": "first line\nsecond line\nthird line\n" }),
            )
            .await;
        assert_eq!(write.status, ToolExecStatus::Completed, "{}", write.output);
        assert_eq!(write.output, "Successfully wrote to notes/todo.txt");
        assert_eq!(write.changed_paths, vec!["notes/todo.txt".to_owned()]);

        // No line numbers, as in pi.
        let read = harness
            .call("read", json!({ "path": "notes/todo.txt" }))
            .await;
        assert_eq!(read.output, "first line\nsecond line\nthird line\n");

        let window = harness
            .call(
                "read",
                json!({ "path": "notes/todo.txt", "offset": 2, "limit": 1 }),
            )
            .await;
        assert_eq!(
            window.output,
            "second line\n\n[2 more lines in file. Use offset=3 to continue.]"
        );
        let beyond = harness
            .call("read", json!({ "path": "notes/todo.txt", "offset": 99 }))
            .await;
        assert!(beyond.is_error);
        assert!(
            beyond
                .output
                .contains("Offset 99 is beyond end of file (4 lines total)")
        );

        let edit = harness
            .call(
                "edit",
                json!({
                    "path": "notes/todo.txt",
                    "edits": [
                        { "oldText": "third line", "newText": "last line" },
                        { "oldText": "first line", "newText": "opening line" }
                    ]
                }),
            )
            .await;
        assert_eq!(edit.status, ToolExecStatus::Completed, "{}", edit.output);
        assert_eq!(
            edit.output,
            "Successfully replaced 2 block(s) in notes/todo.txt."
        );
        assert_eq!(edit.changed_paths, vec!["notes/todo.txt".to_owned()]);
        let after = tokio::fs::read_to_string(harness.workspace.path().join("notes/todo.txt"))
            .await
            .expect("read file");
        assert_eq!(after, "opening line\nsecond line\nlast line\n");

        let ambiguous = harness
            .call(
                "edit",
                json!({ "path": "notes/todo.txt", "edits": [{ "oldText": "line", "newText": "x" }] }),
            )
            .await;
        assert!(ambiguous.is_error);
        assert!(
            ambiguous
                .output
                .contains("Found 3 occurrences of the text in notes/todo.txt.")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pi_read_truncates_long_files_with_a_continuation_notice() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let body: String = (1..=2500).map(|n| format!("row {n}\n")).collect();
        tokio::fs::write(harness.workspace.path().join("big.txt"), &body)
            .await
            .expect("write");
        let read = harness.call("read", json!({ "path": "big.txt" })).await;
        assert!(read.output.starts_with("row 1\nrow 2\n"));
        assert!(
            read.output.ends_with(
                "row 2000\n\n[Showing lines 1-2000 of 2501. Use offset=2001 to continue.]"
            ),
            "{}",
            &read.output[read.output.len() - 120..]
        );
        // pi's own limits apply, not the generic artifact cut.
        assert!(!read.truncated);
        assert!(read.artifact_id.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pi_edit_preserves_crlf_line_endings() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let path = harness.workspace.path().join("dos.txt");
        tokio::fs::write(&path, "one\r\ntwo\r\nthree\r\n")
            .await
            .expect("write");
        let edit = harness
            .call(
                "edit",
                json!({ "path": "dos.txt", "edits": [{ "oldText": "two\nthree", "newText": "2\n3" }] }),
            )
            .await;
        assert_eq!(edit.status, ToolExecStatus::Completed, "{}", edit.output);
        assert_eq!(
            tokio::fs::read_to_string(&path).await.expect("read"),
            "one\r\n2\r\n3\r\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pi_search_tools_respect_gitignore_and_report_like_pi() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        let root = harness.workspace.path();
        for directory in ["src/deep", "build", ".git", ".config"] {
            tokio::fs::create_dir_all(root.join(directory))
                .await
                .expect("mkdir");
        }
        for (path, content) in [
            (".gitignore", "build/\n*.log\n"),
            ("src/main.rs", "fn main() {\n    needle();\n}\n"),
            ("src/deep/lib.rs", "// before\nfn needle() {}\n// after\n"),
            ("src/notes.md", "Needle in prose\n"),
            ("build/out.rs", "needle\n"),
            ("debug.log", "needle\n"),
            (".git/config", "needle\n"),
            (".config/settings.rs", "needle = true\n"),
        ] {
            tokio::fs::write(root.join(path), content)
                .await
                .expect("write");
        }

        let grep = harness.call("grep", json!({ "pattern": "needle" })).await;
        assert_eq!(
            grep.output,
            ".config/settings.rs:1: needle = true\n\
             src/deep/lib.rs:2: fn needle() {}\n\
             src/main.rs:2:     needle();"
        );
        let regex = harness
            .call(
                "grep",
                json!({ "pattern": "fn \\w+\\(\\)", "path": "src", "glob": "*.rs", "context": 1 }),
            )
            .await;
        assert_eq!(
            regex.output,
            "deep/lib.rs-1- // before\n\
             deep/lib.rs:2: fn needle() {}\n\
             deep/lib.rs-3- // after\n\
             main.rs:1: fn main() {\n\
             main.rs-2-     needle();"
        );
        let literal = harness
            .call(
                "grep",
                json!({ "pattern": "needle()", "literal": true, "ignoreCase": true, "limit": 1 }),
            )
            .await;
        assert_eq!(
            literal.output,
            "src/deep/lib.rs:2: fn needle() {}\n\n\
             [1 matches limit reached. Use limit=2 for more, or refine pattern]"
        );
        let none = harness.call("grep", json!({ "pattern": "absent" })).await;
        assert_eq!(none.output, "No matches found");

        let find = harness.call("find", json!({ "pattern": "*.rs" })).await;
        assert_eq!(
            find.output,
            ".config/settings.rs\nsrc/deep/lib.rs\nsrc/main.rs"
        );
        let nested = harness
            .call("find", json!({ "pattern": "src/**/*.rs", "limit": 1 }))
            .await;
        assert_eq!(
            nested.output,
            "src/deep/lib.rs\n\n[1 results limit reached. Use limit=2 for more, or refine pattern]"
        );
        let missing = harness.call("find", json!({ "pattern": "*.zig" })).await;
        assert_eq!(missing.output, "No files found matching pattern");

        let ls = harness.call("ls", json!({})).await;
        assert_eq!(
            ls.output,
            ".config/\n.git/\n.gitignore\nbuild/\ndebug.log\nsrc/"
        );
        let limited = harness
            .call("ls", json!({ "path": "src", "limit": 2 }))
            .await;
        assert_eq!(
            limited.output,
            "deep/\nmain.rs\n\n[2 entries limit reached. Use limit=4 for more]"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pi_bash_reports_like_pi() {
        let harness = Harness::new(AgentPermissionMode::SkipPermissions).await;
        if !require_usable_sandbox(&harness.broker) {
            return;
        }
        let ok = harness
            .call("bash", json!({ "command": "echo out; echo err >&2" }))
            .await;
        assert_eq!(ok.exit_code, Some(0));
        assert!(!ok.is_error);
        assert!(ok.output.contains("out\n") && ok.output.contains("err\n"));
        assert!(!ok.output.contains("[stderr]"));

        let quiet = harness.call("bash", json!({ "command": "true" })).await;
        assert_eq!(quiet.output, "(no output)");

        let failure = harness
            .call("bash", json!({ "command": "echo nope; exit 3" }))
            .await;
        assert_eq!(failure.exit_code, Some(3));
        assert!(failure.is_error);
        assert_eq!(failure.output, "nope\n\n\nCommand exited with code 3");

        let slow = harness
            .call("bash", json!({ "command": "sleep 30", "timeout": 1 }))
            .await;
        assert!(slow.is_error);
        assert_eq!(slow.output, "Command timed out after 1 seconds");

        let long = harness
            .call("bash", json!({ "command": "seq 1 3000" }))
            .await;
        assert!(long.output.starts_with("1002\n"), "{}", &long.output[..40]);
        assert!(
            long.output
                .contains("\n\n[Showing lines 1002-3001 of 3001. Full output: "),
            "{}",
            &long.output[long.output.len() - 200..]
        );
    }

    /// The pi-named tools go through the same policy as the names they
    /// replace: for the same request, both get the same decision.
    #[cfg(unix)]
    #[tokio::test]
    async fn pi_tools_keep_the_safety_of_the_tools_they_replace() {
        let pairs: [(&str, &str, Value, Value); 7] = [
            ("read", "fs_read", json!({}), json!({})),
            ("ls", "fs_list", json!({}), json!({})),
            (
                "grep",
                "fs_search",
                json!({ "pattern": "x" }),
                json!({ "query": "x" }),
            ),
            (
                "find",
                "fs_find",
                json!({ "pattern": "*" }),
                json!({ "pattern": "*" }),
            ),
            (
                "write",
                "fs_write",
                json!({ "content": "x" }),
                json!({ "content": "x" }),
            ),
            (
                "edit",
                "fs_patch",
                json!({ "edits": [{ "oldText": "a", "newText": "b" }] }),
                json!({ "old_string": "a", "new_string": "b" }),
            ),
            (
                "bash",
                "shell_run",
                json!({ "command": "true" }),
                json!({ "command": "true" }),
            ),
        ];
        let with_path = |mut arguments: Value, path: &str| {
            arguments["path"] = json!(path);
            arguments
        };
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_owned());
        let credential = format!("{home}/.ssh/id_ed25519");

        for mode in [
            AgentPermissionMode::SandboxOnly,
            AgentPermissionMode::Ask,
            AgentPermissionMode::SkipPermissions,
        ] {
            let harness = Harness::new(mode).await;
            let outside = TempDir::new().expect("outside dir");
            tokio::fs::write(outside.path().join("secret.txt"), "classified a")
                .await
                .expect("write");
            std::os::unix::fs::symlink(
                outside.path().join("secret.txt"),
                harness.workspace.path().join("link.txt"),
            )
            .expect("symlink");
            let data_file = harness
                .data_dir
                .join("brazier.sqlite")
                .display()
                .to_string();

            for (current, legacy, current_arguments, legacy_arguments) in &pairs {
                if *current == "bash" {
                    continue; // has no path; covered below
                }
                for path in [
                    "/etc/hosts",
                    "link.txt",
                    credential.as_str(),
                    data_file.as_str(),
                ] {
                    let new = harness
                        .call(current, with_path(current_arguments.clone(), path))
                        .await;
                    let old = harness
                        .call(legacy, with_path(legacy_arguments.clone(), path))
                        .await;
                    assert_eq!(
                        (new.status, new.is_error, new.environment),
                        (old.status, old.is_error, old.environment),
                        "{current} and {legacy} disagree on {path} in {mode:?}: {} / {}",
                        new.output,
                        old.output
                    );
                    assert_eq!(
                        new.approval.as_ref().map(|approval| (
                            approval.risk,
                            approval.environment,
                            serde_json::to_value(&approval.elevation.requested_filesystem_paths)
                                .unwrap()
                        )),
                        old.approval.as_ref().map(|approval| (
                            approval.risk,
                            approval.environment,
                            serde_json::to_value(&approval.elevation.requested_filesystem_paths)
                                .unwrap()
                        )),
                        "{current} and {legacy} ask differently for {path} in {mode:?}"
                    );
                    assert!(
                        !new.output.contains("classified"),
                        "{current} read through {path}"
                    );
                    assert_ne!(
                        new.status,
                        ToolExecStatus::Completed,
                        "{current} must not complete on {path} in {mode:?}: {}",
                        new.output
                    );
                }
            }
        }

        // In Ask mode a write and a command wait for the user, under either name.
        let harness = Harness::new(AgentPermissionMode::Ask).await;
        for (current, legacy, current_arguments, legacy_arguments) in &pairs {
            let (new, old) = if *current == "bash" {
                (
                    harness.call(current, current_arguments.clone()).await,
                    harness.call(legacy, legacy_arguments.clone()).await,
                )
            } else {
                (
                    harness
                        .call(current, with_path(current_arguments.clone(), "new.txt"))
                        .await,
                    harness
                        .call(legacy, with_path(legacy_arguments.clone(), "new.txt"))
                        .await,
                )
            };
            if matches!(*current, "write" | "edit") {
                assert_eq!(new.status, ToolExecStatus::ApprovalRequired, "{current}");
            }
            if !matches!(*current, "read" | "ls" | "grep" | "find") {
                assert_eq!(
                    new.status, old.status,
                    "{current} and {legacy}: {}",
                    new.output
                );
            }
            assert!(!harness.workspace.path().join("new.txt").exists());
        }

        // Asking for the network on `bash` is an elevation, as it is on `shell_run`.
        let new = harness
            .call("bash", json!({ "command": "true", "network": true }))
            .await;
        let old = harness
            .call("shell_run", json!({ "command": "true", "network": true }))
            .await;
        assert_eq!(new.status, ToolExecStatus::ApprovalRequired);
        assert_eq!(new.status, old.status);
        let requested = new
            .approval
            .map(|approval| approval.elevation.requested_network_access);
        assert_eq!(requested, Some(true));
        assert_eq!(
            requested,
            old.approval
                .map(|approval| approval.elevation.requested_network_access)
        );
        // Without the argument nothing is asked for, whatever ran before.
        let plain = harness.call("bash", json!({ "command": "true" })).await;
        assert!(
            !plain
                .approval
                .is_some_and(|approval| approval.elevation.requested_network_access),
            "{}",
            plain.output
        );
    }
}
