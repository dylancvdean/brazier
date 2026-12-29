//! Agent tool definitions and the agent system prompt.
//!
//! The daemon owns both: the runtime adapter fetches this catalog and hands it
//! to whatever framework it drives, so adding a tool never requires a change
//! outside this file, and the schema a model sees always matches the executor
//! and policy that back it.

use serde_json::{Value, json};

use crate::{
    agent_policy::{TOOL_SPECS, is_legacy_tool_name, tool_spec},
    agent_sandbox::SandboxBackendCapabilities,
};
use brazier_protocol::agent_types::{AgentPermissionMode, AgentSessionRecord};
use brazier_protocol::knowledge_packs::PackFlag;

pub const SUBAGENT_CONTROLS: &[&str] = &["send_message", "wait_agent", "list_agents", "stop_agent"];

/// Full catalog: JSON Schema for the model, risk metadata for the UI.
pub fn definitions() -> Value {
    definitions_with(&PackFlag::current())
}

/// The catalog without the tools a turned-off knowledge packs flag hides.
pub fn definitions_with(flag: &PackFlag) -> Value {
    let entries: Vec<Value> = raw_definitions()
        .into_iter()
        // Legacy names stay executable but are never offered to a model.
        .filter(|(name, ..)| flag.allows_tool(name) && !is_legacy_tool_name(name))
        // Computer Use is not available on Windows.
        .filter(|(name, ..)| cfg!(unix) || *name != crate::agent_computer::TOOL_NAME)
        .map(|(name, description, schema)| {
            let spec = tool_spec(name).expect("every definition has a policy spec");
            json!({
                "name": name,
                "label": label(name),
                "description": description,
                // `description` is written for the model; this is for people.
                "summary": prompt_snippet(name),
                "input_schema": schema,
                "risk": spec.risk.as_str(),
                "executes": spec.executes,
                "needs_workspace": spec.needs_workspace,
                // Power tools need real egress or user toolchain access, so the
                // policy runs them as host actions (see `agent_policy`).
                "default_environment": if POWER_TOOLS.contains(&name) {
                    "host"
                } else {
                    "sandbox"
                },
                // The optional "Heavy" mode surface. Light mode never exposes
                // it; the Manage → Agent page toggles it.
                "power_tool": POWER_TOOLS.contains(&name) || EXTRA_TOOLS.contains(&name),
                // The pi-shaped core.
                "pi_tool": PI_TOOLS.contains(&name),
                // Offered in Light mode (computer_use stays off by default in Light).
                "light_tool": LIGHT_TOOLS.contains(&name),
                // Off by default in Light; on by default in Heavy when the sandbox is trusted.
                "opt_in": OPT_IN_TOOLS.contains(&name),
                // Subcategories of Computer Use (browser, android, ios_simulator, isolated).
                "subcategories": if name == crate::agent_computer::TOOL_NAME {
                    json!(crate::agent_computer::TARGETS)
                } else {
                    Value::Null
                },
                // Returns screenshots, so only a model with image input can use it.
                "needs_vision": name == crate::agent_computer::TOOL_NAME,
            })
        })
        .collect();
    json!({ "data": entries })
}

/// Human label for the activity timeline.
fn label(name: &str) -> &'static str {
    match name {
        "read" => "Read",
        "bash" => "Run",
        "edit" => "Edit",
        "write" => "Write",
        "grep" => "Search",
        "find" => "Find files",
        "ls" => "List",
        "workspace_info" => "Workspace",
        "fs_list" => "List",
        "fs_read" => "Read",
        "doc_read" => "Read document",
        "fs_stat" => "Stat",
        "fs_search" => "Search",
        "fs_find" => "Find paths",
        "fs_read_many" => "Read files",
        "fs_tree" => "Tree",
        "fs_write" => "Write",
        "fs_patch" => "Edit",
        "fs_mkdir" => "Make directory",
        "fs_copy" => "Copy",
        "fs_move" => "Move",
        "fs_delete" => "Delete",
        "shell_run" => "Run",
        "shell_start" => "Start process",
        "shell_output" => "Process output",
        "shell_input" => "Process input",
        "shell_terminate" => "Stop process",
        "git_status" => "Git status",
        "git_diff" => "Git diff",
        "git_log" => "Git log",
        "git_show" => "Git show",
        "git_blame" => "Git blame",
        "git_grep" => "Git grep",
        "git_branch" => "Git branches",
        "git_tags" => "Git tags",
        "git_worktree" => "Git worktrees",
        "git_diff_check" => "Git diff check",
        "git_remote" => "Git remotes",
        "git_config" => "Git config",
        "project_test" => "Run tests",
        "project_build" => "Build project",
        "project_lint" => "Lint project",
        "project_typecheck" => "Type-check project",
        "project_format" => "Format check",
        "env_info" => "Environment",
        "process_list" => "Processes",
        "code_symbols" => "Symbols",
        "request_permission" => "Request access",
        "skill" => "Skill",
        "ask_user" => "Question",
        "spawn_subagent" => "Spawn subagent",
        "send_message" => "Message subagent",
        "wait_agent" => "Wait for subagents",
        "list_agents" => "List subagents",
        "stop_agent" => "Stop subagent",
        "wikipedia" => "Wikipedia",
        "knowledge_sources" => "Knowledge sources",
        "knowledge_search" => "Knowledge search",
        "knowledge_read" => "Knowledge reader",
        "knowledge_query" => "Knowledge query",
        "knowledge_entity" => "Knowledge graph",
        "web_search" => "Search web",
        "web_fetch" => "Fetch URL",
        "lsp_diagnostics" => "LSP diagnostics",
        "computer_use" => "Computer use",
        _ => "Tool",
    }
}

fn object(properties: Value, required: Vec<&str>) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// Like [`object`], plus the optional `reason` every tool that can prompt should
/// accept. The approval dialog shows it, so the user sees why the agent wants
/// this rather than only what it is about to do.
fn object_with_reason(properties: Value, required: Vec<&str>) -> Value {
    let mut schema = object(properties, required);
    schema["properties"]["reason"] = json!({
        "type": "string",
        "description": "Why this call is needed, in one sentence. Shown to the user if they are \
                        asked to approve it."
    });
    schema
}

fn path_property(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

type RawDefinition = (&'static str, &'static str, Value);

/// pi's output limits, which its tool descriptions quote to the model.
pub const PI_MAX_LINES: usize = 2000;
pub const PI_MAX_BYTES: usize = 50 * 1024;
pub const PI_GREP_MAX_LINE_LENGTH: usize = 500;
pub const PI_GREP_DEFAULT_LIMIT: usize = 100;
pub const PI_FIND_DEFAULT_LIMIT: usize = 1000;
pub const PI_LS_DEFAULT_LIMIT: usize = 500;

/// The pi-shaped core. Names, argument names and descriptions are pi's
/// (`packages/coding-agent/src/core/tools` in badlogic/pi-mono), so a model
/// tuned on pi sees the interface it was tuned on. Order is pi's.
pub const PI_TOOLS: &[&str] = &["read", "bash", "edit", "write", "grep", "find", "ls"];

/// Everything Light mode offers: the pi core, permission and question tools,
/// and delegation so a task can split independent work without switching modes.
pub const LIGHT_TOOLS: &[&str] = &[
    "read",
    "bash",
    "edit",
    "write",
    "grep",
    "find",
    "ls",
    "skill",
    "ask_user",
    "request_permission",
    "spawn_subagent",
];

/// pi's one-line prompt snippet for a tool, shown in the `<tools>` section.
/// Brazier's own tools get a short snippet in the same voice.
pub fn prompt_snippet(name: &str) -> Option<&'static str> {
    Some(match name {
        "read" => "Read file contents",
        "bash" => "Execute bash commands (ls, grep, find, etc.)",
        "edit" => {
            "Make precise file edits with exact text replacement, including multiple disjoint \
             edits in one call"
        }
        "write" => "Create or overwrite files",
        "grep" => "Search file contents for patterns (respects .gitignore)",
        "find" => "Find files by glob pattern (respects .gitignore)",
        "ls" => "List directory contents",
        "request_permission" => "Ask the user for access outside the workspace or the sandbox",
        "skill" => "Load the instructions of a skill listed in this prompt",
        "ask_user" => "Ask the user a question and wait for the answer",
        "workspace_info" => "Describe the workspace, sandbox and permission mode",
        "doc_read" => "Read PDF, RTF, DOC and DOCX documents",
        "fs_stat" => "Report a path's type and size",
        "fs_read_many" => "Read several small files in one call",
        "fs_tree" => "Render a directory tree",
        "fs_mkdir" => "Create directories",
        "fs_copy" => "Copy files and directories",
        "fs_move" => "Move or rename files and directories",
        "fs_delete" => "Delete files and directories",
        "shell_start" => "Start a long-running command in the background",
        "shell_output" => "Read output from a background process",
        "shell_input" => "Send input to a background process",
        "shell_terminate" => "Stop a background process",
        "git_status" => "Show git status",
        "git_diff" => "Show the working-tree or staged diff",
        "git_log" => "Show commit history",
        "git_show" => "Show a commit, tag or object",
        "git_blame" => "Show line-by-line commit attribution",
        "git_grep" => "Search tracked files",
        "git_branch" => "List branches",
        "git_tags" => "List tags",
        "git_worktree" => "List worktrees",
        "git_diff_check" => "Check a diff for whitespace errors",
        "git_remote" => "List git remotes",
        "git_config" => "Change repository Git config, with approval",
        "project_test" => "Run the project's tests",
        "project_build" => "Run the project's build",
        "project_lint" => "Run the project's linter",
        "project_typecheck" => "Run the project's type check",
        "project_format" => "Check the project's formatting",
        "env_info" => "Report platform, tool versions and project manifests",
        "process_list" => "List the user's processes",
        "code_symbols" => "Extract a symbol index from source files",
        "spawn_subagent" => "Run focused tasks in parallel child agents",
        "send_message" => "Guide a child or give it a follow-up task",
        "wait_agent" => "Collect child results",
        "list_agents" => "Check child IDs and status",
        "stop_agent" => "Cancel a child task",
        "wikipedia" => "Look up an article in the offline Wikipedia archives",
        "knowledge_sources" => "List the offline knowledge sources installed",
        "knowledge_search" => "Search offline knowledge sources by title",
        "knowledge_read" => "Read a document from an offline knowledge source",
        "knowledge_query" => "Run SQL over an offline knowledge pack's tables",
        "knowledge_entity" => "Look up facts about a named thing offline",
        "web_search" => "Search the web",
        "web_fetch" => "Fetch a URL as text",
        "lsp_diagnostics" => "Get language-server diagnostics for a file",
        "computer_use" => {
            "See and control a web browser, Android emulator/device, iOS Simulator, or isolated desktop (including listing and booting simulators)"
        }
        _ => return None,
    })
}

/// Rule bullets a tool contributes to the `<rules>` section. The pi tools
/// carry pi's guidelines verbatim; pi's `bash` guideline about `PI_*`
/// environment variables is left out because Brazier sets none.
pub fn prompt_guidelines(name: &str) -> &'static [&'static str] {
    match name {
        "read" => &["Use read to examine files instead of cat or sed."],
        "edit" => &[
            "Use edit for targeted changes. Batch changes to one file in a single call.",
            "Each edits[].oldText must exactly and uniquely match the original file. Keep matches \
             short and non-overlapping; merge nearby changes without including large unchanged \
             regions.",
        ],
        "write" => &["Use write only for new files or complete rewrites."],
        "doc_read" => &[
            "Use doc_read for PDF, RTF, DOC and DOCX files, by path and never by URL: fetch a \
             PDF link with web_fetch and pass the document id it returns.",
        ],
        "wikipedia" => &[
            "Use wikipedia for encyclopedic facts from the offline archives on this machine. \
             Pass the article title as query; it is a title lookup, not a full-text search.",
        ],
        "knowledge_search" => &[
            "Use knowledge_search and knowledge_read for facts from the offline knowledge \
             sources on this machine, and say which source and snapshot date a fact came from. \
             For exact figures prefer knowledge_query or knowledge_entity over recalling a \
             number.",
        ],
        "ask_user" => &[
            "Use ask_user only when the answer changes what you do next and you cannot find it in \
             the workspace. Otherwise pick a sensible default and say which you chose.",
        ],
        "spawn_subagent" => &[
            "Batch independent tasks in prompts. Children share your workspace. Give each writer exclusive paths and verify the combined diff.",
        ],
        _ => &[],
    }
}

fn pi_definitions() -> Vec<OwnedDefinition> {
    let kb = PI_MAX_BYTES / 1024;
    vec![
        (
            "read",
            (format!(
                "Read text or attach a JPG, PNG, GIF, WebP or BMP. Text stops at {PI_MAX_LINES} lines or {kb}KB. Continue with offset."
            )),
            object(
                json!({
                    "path": { "type": "string", "description": "Path to the file to read (relative or absolute)" },
                    "offset": { "type": "number", "description": "Line number to start reading from (1-indexed)" },
                    "limit": { "type": "number", "description": "Maximum number of lines to read" }
                }),
                vec!["path"],
            ),
        ),
        (
            "bash",
            (format!(
                "Run bash in the working directory. Returns the last {PI_MAX_LINES} lines or {kb}KB of stdout and stderr, with a temp file for overflow. Network requires approval."
            )),
            object(
                json!({
                    "command": { "type": "string", "description": "Shell command to execute" },
                    "timeout": { "type": "number", "description": "Timeout in seconds (optional, no default timeout)" },
                    // Brazier's one addition to pi's schema: the sandbox has
                    // no network unless a command asks for it.
                    "network": { "type": "boolean", "description": "Request outbound network access for this command (optional, default false)" }
                }),
                vec!["command"],
            ),
        ),
        (
            "edit",
            "Replace exact text in one file. Match all edits against the original. Merge overlapping edits. Include a reason explaining how this file change serves the task."
                .to_owned(),
            object_with_reason(
                json!({
                    "path": { "type": "string", "description": "Path to the file to edit (relative or absolute)" },
                    "edits": {
                        "type": "array",
                        "description": "Non-overlapping replacements.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": { "type": "string", "description": "Exact text unique in the original file." },
                                "newText": { "type": "string", "description": "Replacement text." }
                            },
                            "required": ["oldText", "newText"],
                            "additionalProperties": false
                        }
                    }
                }),
                vec!["path", "edits"],
            ),
        ),
        (
            "write",
            "Create or overwrite a file, creating missing parent directories. Include a reason explaining how this file change serves the task."
                .to_owned(),
            object_with_reason(
                json!({
                    "path": { "type": "string", "description": "Path to the file to write (relative or absolute)" },
                    "content": { "type": "string", "description": "Content to write to the file" }
                }),
                vec!["path", "content"],
            ),
        ),
        (
            "grep",
            (format!(
                "Find matching lines with paths and line numbers. Honors .gitignore. Limits: {PI_GREP_DEFAULT_LIMIT} matches, {kb}KB, {PI_GREP_MAX_LINE_LENGTH} chars per line."
            )),
            object(
                json!({
                    "pattern": { "type": "string", "description": "Search pattern (regex or literal string)" },
                    "path": { "type": "string", "description": "Directory or file to search (default: current directory)" },
                    "glob": { "type": "string", "description": "Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth" },
                    "ignoreCase": { "type": "boolean", "description": "Case-insensitive search (default: false)" },
                    "literal": { "type": "boolean", "description": "Treat pattern as literal string instead of regex (default: false)" },
                    "context": { "type": "number", "description": "Number of lines to show before and after each match (default: 0)" },
                    "limit": { "type": "number", "description": "Maximum number of matches to return (default: 100)" }
                }),
                vec!["pattern"],
            ),
        ),
        (
            "find",
            (format!(
                "Find relative paths by glob. Honors .gitignore. Stops at {PI_FIND_DEFAULT_LIMIT} results or {kb}KB."
            )),
            object(
                json!({
                    "pattern": { "type": "string", "description": "Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth" },
                    "path": { "type": "string", "description": "Directory to search in (default: current directory)" },
                    "limit": { "type": "number", "description": "Maximum number of results (default: 1000)" }
                }),
                vec!["pattern"],
            ),
        ),
        (
            "ls",
            (format!(
                "List sorted entries including dotfiles. Directories end in /. Stops at {PI_LS_DEFAULT_LIMIT} entries or {kb}KB."
            )),
            object(
                json!({
                    "path": { "type": "string", "description": "Directory to list (default: current directory)" },
                    "limit": { "type": "number", "description": "Maximum number of entries to return (default: 500)" }
                }),
                vec![],
            ),
        ),
    ]
}

/// A definition whose description is built at run time.
type OwnedDefinition = (&'static str, String, Value);

fn raw_definitions() -> Vec<OwnedDefinition> {
    let mut definitions = pi_definitions();
    definitions.extend(
        brazier_definitions()
            .into_iter()
            .map(|(name, description, schema)| (name, description.to_owned(), schema)),
    );
    definitions
}

fn brazier_definitions() -> Vec<RawDefinition> {
    let workspace_relative =
        "Path relative to the workspace root. Absolute paths outside the workspace need approval.";
    vec![
        (
            "workspace_info",
            "Describe the workspace: root path, whether it is a git repository, top-level \
             entries, the sandbox in force, and the current permission mode. Call this first when \
             you do not know the layout.",
            object(json!({}), vec![]),
        ),
        (
            "fs_list",
            "List directory entries with sizes. Vendored directories such as node_modules, \
             target, and .git are skipped below the first level.",
            object(
                json!({
                    "path": path_property(workspace_relative),
                    "depth": {
                        "type": "integer",
                        "description": "Levels to descend, 1-4. Default 1.",
                        "minimum": 1,
                        "maximum": 4
                    }
                }),
                vec![],
            ),
        ),
        (
            "fs_read",
            "Read a text file with line numbers. Pass start_line and line_count to read part of \
             a large file.",
            object(
                json!({
                    "path": path_property(workspace_relative),
                    "start_line": { "type": "integer", "description": "First line to return, 1-based.", "minimum": 1 },
                    "line_count": { "type": "integer", "description": "How many lines to return.", "minimum": 1 }
                }),
                vec!["path"],
            ),
        ),
        (
            "doc_read",
            "Read workspace PDF pages or RTF/DOC/DOCX lines. For PDF links use web_fetch first, then its document id. PDFs default to three pages. Use render_pages for scans and layout.",
            object(
                json!({
                    "path": path_property(workspace_relative),
                    "start_page": { "type": "integer", "description": "First PDF page, 1-based. Default 1.", "minimum": 1 },
                    "end_page": { "type": "integer", "description": "Last PDF page, inclusive. Defaults to start_page + 2.", "minimum": 1 },
                    "start_line": { "type": "integer", "description": "First line for non-PDF documents, 1-based.", "minimum": 1 },
                    "end_line": { "type": "integer", "description": "Last line for non-PDF documents, inclusive.", "minimum": 1 },
                    "render_pages": { "type": "boolean", "description": "Render PDF pages as images instead of extracting text. Max 4 pages." }
                }),
                vec!["path"],
            ),
        ),
        (
            "fs_stat",
            "Report whether a path is a file, directory, or symlink, plus its size.",
            object(
                json!({ "path": path_property(workspace_relative) }),
                vec!["path"],
            ),
        ),
        (
            "fs_search",
            "Search file contents for literal text. This is not a regular-expression engine: \
             pass plain text. Filter filenames with name_glob (`*` and `?` wildcards).",
            object(
                json!({
                    "query": { "type": "string", "description": "Literal text to find." },
                    "path": path_property("Directory to search. Defaults to the workspace root."),
                    "name_glob": { "type": "string", "description": "Only search files whose name matches, e.g. `*.rs`." },
                    "case_sensitive": { "type": "boolean", "description": "Default false." }
                }),
                vec!["query"],
            ),
        ),
        (
            "fs_find",
            "Find files and directories by a glob pattern. Results are workspace-relative, \
             symlinks that leave the workspace are skipped, and common generated directories \
             are ignored. Prefer this over shelling out to find.",
            object(
                json!({
                    "pattern": { "type": "string", "description": "Glob such as `src/**/*.rs`, `*.toml`, or `tests` ." },
                    "path": path_property("Directory to search. Defaults to the workspace root."),
                    "kind": { "type": "string", "enum": ["any", "file", "directory"], "description": "Filter result type. Default any." },
                    "max_results": { "type": "integer", "description": "Maximum results. Default 200.", "minimum": 1, "maximum": 500 }
                }),
                vec!["pattern"],
            ),
        ),
        (
            "fs_read_many",
            "Read several small text files in one call. Each file is labeled and line-numbered; \
             use fs_read for a large file or a precise range.",
            object(
                json!({
                    "paths": { "type": "array", "description": "Workspace-relative files, up to 16.", "items": path_property("File to read."), "minItems": 1, "maxItems": 16 },
                    "max_bytes_each": { "type": "integer", "description": "Per-file byte limit. Default 131072.", "minimum": 1024, "maximum": 524288 }
                }),
                vec!["paths"],
            ),
        ),
        (
            "fs_tree",
            "Render a compact directory tree with files, directories, and sizes. Generated and \
             vendored directories are skipped; use fs_list when you need a single directory's \
             detailed listing.",
            object(
                json!({
                    "path": path_property("Directory to render. Defaults to the workspace root."),
                    "depth": { "type": "integer", "description": "Levels to descend, 1-6. Default 3.", "minimum": 1, "maximum": 6 },
                    "max_entries": { "type": "integer", "description": "Maximum entries. Default 500.", "minimum": 1, "maximum": 2000 }
                }),
                vec![],
            ),
        ),
        (
            "fs_write",
            "Create or overwrite a file with the given content. Parent directories are created. \
             Prefer fs_patch when editing an existing file.",
            object_with_reason(
                json!({
                    "path": path_property(workspace_relative),
                    "content": { "type": "string", "description": "Complete new file content." }
                }),
                vec!["path", "content"],
            ),
        ),
        (
            "fs_patch",
            "Replace an exact string in a file. old_string must appear exactly once unless \
             replace_all is true; include surrounding context to make it unique.",
            object_with_reason(
                json!({
                    "path": path_property(workspace_relative),
                    "old_string": { "type": "string", "description": "Exact text to replace, including indentation." },
                    "new_string": { "type": "string", "description": "Replacement text." },
                    "replace_all": { "type": "boolean", "description": "Replace every occurrence. Default false." }
                }),
                vec!["path", "old_string", "new_string"],
            ),
        ),
        (
            "fs_mkdir",
            "Create a directory, including missing parents.",
            object_with_reason(
                json!({ "path": path_property(workspace_relative) }),
                vec!["path"],
            ),
        ),
        (
            "fs_copy",
            "Copy one file to another path.",
            object_with_reason(
                json!({
                    "from": path_property(workspace_relative),
                    "to": path_property(workspace_relative)
                }),
                vec!["from", "to"],
            ),
        ),
        (
            "fs_move",
            "Move or rename a file or directory.",
            object_with_reason(
                json!({
                    "from": path_property(workspace_relative),
                    "to": path_property(workspace_relative)
                }),
                vec!["from", "to"],
            ),
        ),
        (
            "fs_delete",
            "Delete a file, or a directory when recursive is true. Always destructive: the user \
             is asked every time.",
            object_with_reason(
                json!({
                    "path": path_property(workspace_relative),
                    "recursive": { "type": "boolean", "description": "Required to delete a directory." }
                }),
                vec!["path"],
            ),
        ),
        (
            "shell_run",
            "Run a shell command in the workspace and wait for it to finish. Output is captured \
             and truncated; the exit code is reported. Commands run sandboxed with no network \
             unless you set network to true, which needs approval. Do not use this for \
             interactive programs; use shell_start instead.",
            object_with_reason(
                json!({
                    "command": { "type": "string", "description": "Command line, run through the system shell." },
                    "cwd": path_property("Working directory. Defaults to the workspace root."),
                    "timeout_ms": { "type": "integer", "description": "Kill the command after this long. Default 120000, maximum 600000.", "minimum": 1000 },
                    "network": { "type": "boolean", "description": "Request outbound network access for this command." }
                }),
                vec!["command"],
            ),
        ),
        (
            "shell_start",
            "Start a long-running command in the background and return a process id. Use \
             shell_output to read what it printed, shell_input to send it stdin, and \
             shell_terminate to stop it.",
            object_with_reason(
                json!({
                    "command": { "type": "string", "description": "Command line to start." },
                    "cwd": path_property("Working directory. Defaults to the workspace root."),
                    "network": { "type": "boolean", "description": "Request outbound network access." }
                }),
                vec!["command"],
            ),
        ),
        (
            "shell_output",
            "Read buffered output from a background process. Output is consumed unless drain is \
             false.",
            object(
                json!({
                    "process_id": { "type": "string", "description": "Id returned by shell_start." },
                    "drain": { "type": "boolean", "description": "Clear the buffer after reading. Default true." }
                }),
                vec!["process_id"],
            ),
        ),
        (
            "shell_input",
            "Send a line of input to a background process's stdin.",
            object(
                json!({
                    "process_id": { "type": "string", "description": "Id returned by shell_start." },
                    "data": { "type": "string", "description": "Text to write. A newline is added if missing." }
                }),
                vec!["process_id", "data"],
            ),
        ),
        (
            "shell_terminate",
            "Stop a background process started with shell_start.",
            object(
                json!({ "process_id": { "type": "string", "description": "Id returned by shell_start." } }),
                vec!["process_id"],
            ),
        ),
        (
            "git_status",
            "Show `git status --porcelain` with branch information for the workspace.",
            object(
                json!({ "cwd": path_property("Repository directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "git_diff",
            "Show the working-tree diff, or the staged diff when staged is true.",
            object(
                json!({
                    "staged": { "type": "boolean", "description": "Diff the index instead of the working tree." },
                    "path": path_property("Limit the diff to one path."),
                    "cwd": path_property("Repository directory. Defaults to the workspace root.")
                }),
                vec![],
            ),
        ),
        (
            "git_log",
            "Show concise commit history, optionally limited to a path. This is read-only and \
             includes commit ids, decorations, authors, dates, and subjects.",
            object(
                json!({
                    "max_count": { "type": "integer", "description": "Number of commits. Default 20.", "minimum": 1, "maximum": 100 },
                    "path": path_property("Limit history to one path."),
                    "cwd": path_property("Repository directory. Defaults to the workspace root.")
                }),
                vec![],
            ),
        ),
        (
            "git_show",
            "Show a commit, tag, or object with a bounded patch. Use this to inspect history \
             without constructing an arbitrary shell command.",
            object(
                json!({
                    "revision": { "type": "string", "description": "Commit, tag, or object name, e.g. `HEAD~2`." },
                    "path": path_property("Limit the object diff to one path."),
                    "stat_only": { "type": "boolean", "description": "Show only the change summary. Default false." },
                    "cwd": path_property("Repository directory. Defaults to the workspace root.")
                }),
                vec!["revision"],
            ),
        ),
        (
            "git_blame",
            "Show line-by-line commit attribution for a file, optionally narrowed to a line \
             range.",
            object(
                json!({
                    "path": path_property("File to attribute."),
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 },
                    "cwd": path_property("Repository directory. Defaults to the workspace root.")
                }),
                vec!["path"],
            ),
        ),
        (
            "git_grep",
            "Search tracked files with Git's text-aware grep and return matching lines with \
             paths and line numbers.",
            object(
                json!({
                    "query": { "type": "string", "description": "Literal or regular-expression pattern accepted by git grep." },
                    "path": path_property("Limit the search to one path."),
                    "max_count": { "type": "integer", "description": "Maximum matches per file. Default 20.", "minimum": 1, "maximum": 100 },
                    "cwd": path_property("Repository directory. Defaults to the workspace root.")
                }),
                vec!["query"],
            ),
        ),
        (
            "git_branch",
            "List local and remote branches with their upstream and latest commit.",
            object(
                json!({ "cwd": path_property("Repository directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "git_tags",
            "List tags sorted by creation date, with the referenced object and subject.",
            object(
                json!({ "max_count": { "type": "integer", "minimum": 1, "maximum": 200 }, "cwd": path_property("Repository directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "git_worktree",
            "List worktrees and their branch or detached commit state.",
            object(
                json!({ "cwd": path_property("Repository directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "git_diff_check",
            "Check the working tree or index for whitespace errors and malformed patches.",
            object(
                json!({ "staged": { "type": "boolean", "description": "Check the index instead of the working tree." }, "cwd": path_property("Repository directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "git_config",
            "Change this repository's own Git config, which is read-only inside the sandbox. \
             The user approves each change. action=set changes a key (user.name, user.email, \
             pull.rebase, push.default, init.defaultBranch, remote.<name>.url/pushurl/fetch/push, \
             branch.<name>.remote/merge/rebase); action=unset removes one; action=add_remote \
             adds a remote. Keys that run programs (filters, hooks, fsmonitor, sshCommand, \
             aliases) are refused.",
            object_with_reason(
                json!({
                    "action": { "type": "string", "enum": ["set", "unset", "add_remote"] },
                    "key": { "type": "string", "description": "Config key, for set and unset." },
                    "value": { "type": "string", "description": "New value, for set." },
                    "name": { "type": "string", "description": "Remote name, for add_remote." },
                    "url": { "type": "string", "description": "Remote URL, for add_remote." }
                }),
                vec!["action"],
            ),
        ),
        (
            "git_remote",
            "List configured Git remotes and their fetch/push URLs without exposing credentials \
             embedded in URLs.",
            object(
                json!({ "cwd": path_property("Repository directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "project_test",
            "Run the repository's conventional test command, detected from Cargo, Node, Python, \
             or Go project files. This never installs dependencies.",
            object_with_reason(
                json!({ "cwd": path_property("Project directory. Defaults to the workspace root."), "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000 } }),
                vec![],
            ),
        ),
        (
            "project_build",
            "Run the repository's conventional build or compile check, detected from Cargo, \
             Node, Python, or Go project files. This never installs dependencies.",
            object_with_reason(
                json!({ "cwd": path_property("Project directory. Defaults to the workspace root."), "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000 } }),
                vec![],
            ),
        ),
        (
            "project_lint",
            "Run the repository's configured lint command when it can be detected from Cargo, \
             Node, Python, or Go project files. Missing linters are reported clearly.",
            object_with_reason(
                json!({ "cwd": path_property("Project directory. Defaults to the workspace root."), "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000 } }),
                vec![],
            ),
        ),
        (
            "project_typecheck",
            "Run a non-mutating type-check or compiler check detected from the project files.",
            object_with_reason(
                json!({ "cwd": path_property("Project directory. Defaults to the workspace root."), "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000 } }),
                vec![],
            ),
        ),
        (
            "project_format",
            "Check formatting without changing files, using the repository's conventional \
             formatter for Rust, Node, Python, or Go.",
            object_with_reason(
                json!({ "cwd": path_property("Project directory. Defaults to the workspace root."), "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000 } }),
                vec![],
            ),
        ),
        (
            "env_info",
            "Report non-secret host and workspace facts useful for choosing a build command: \
             platform, architecture, shell, tool versions, and detected project manifests. \
             Credential values are never returned.",
            object(
                json!({ "cwd": path_property("Project directory. Defaults to the workspace root.") }),
                vec![],
            ),
        ),
        (
            "process_list",
            "List processes owned by the current user with pid, parent pid, CPU, memory, and \
             command. Use this to diagnose a stuck build or server.",
            object_with_reason(
                json!({ "match": { "type": "string", "description": "Optional case-insensitive substring filter." } }),
                vec![],
            ),
        ),
        (
            "code_symbols",
            "Extract a compact symbol index from source files using common declaration forms. \
             This is a fast fallback when no language server is available; it is not a semantic \
             cross-reference engine.",
            object(
                json!({
                    "path": path_property("File or directory to index. Defaults to the workspace root."),
                    "name_glob": { "type": "string", "description": "Optional filename filter, e.g. `*.rs`." },
                    "max_symbols": { "type": "integer", "minimum": 1, "maximum": 1000 }
                }),
                vec![],
            ),
        ),
        (
            crate::agent_skills::TOOL_NAME,
            "Load a skill's instructions by its name in the <skills> list. Pass `file` to read \
             another file the skill mentions.",
            object(
                json!({
                    "name": { "type": "string", "description": "The skill's name." },
                    "file": { "type": "string", "description": "A file in the skill's folder, by relative path." }
                }),
                vec!["name"],
            ),
        ),
        (
            "ask_user",
            "Ask the user one question and wait for the answer. Offer up to six short options when \
             the likely answers are known; the user can always write their own.",
            object(
                json!({
                    "question": { "type": "string", "description": "The question, complete on its own." },
                    "options": {
                        "type": "array",
                        "description": "Suggested answers, most recommended first.",
                        "items": { "type": "string" },
                        "maxItems": 6
                    }
                }),
                vec!["question"],
            ),
        ),
        (
            "request_permission",
            "Ask the user for access you do not have yet: a path outside the workspace, network \
             access, or host execution. Explain why in reason. Prefer this over guessing when a \
             call was refused.",
            object(
                json!({
                    "reason": { "type": "string", "description": "Why the access is needed, in one or two sentences." },
                    "paths": {
                        "type": "array",
                        "description": "Paths outside the workspace you need.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "write": { "type": "boolean" }
                            },
                            "required": ["path"],
                            "additionalProperties": false
                        }
                    },
                    "network": { "type": "boolean", "description": "Whether outbound network access is needed." },
                    "host_execution": { "type": "boolean", "description": "Whether a command must run outside the sandbox." }
                }),
                vec!["reason"],
            ),
        ),
        (
            "spawn_subagent",
            "Delegate work in this workspace using exactly one of prompt or prompts. Wait by default or return child IDs immediately with background=true. No nesting.",
            object_with_reason(
                json!({
                    "name": {
                        "type":"string", "minLength":1, "maxLength":32,
                        "description":"Short job title for a single prompt, e.g. Physics or Test Runner."
                    },
                    "names": {
                        "type":"array", "minItems":1, "maxItems":128, "uniqueItems":true,
                        "items":{"type":"string","minLength":1,"maxLength":32},
                        "description":"One distinct short job title per entry in prompts, in the same order."
                    },
                    "background": { "type":"boolean", "default":false },
                    "role": { "type":"string", "enum":["researcher","implementer","reviewer"] },
                    "prompt": {
                        "type": "string",
                        "description": "Task for a single child agent. Prefer `prompts` when you have several independent tasks."
                    },
                    "prompts": {
                        "type": "array",
                        "description": "Independent tasks. Excess work queues until a concurrency slot opens.",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 128
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model ID. Defaults to the parent profile's subagent model, then this model."
                    }
                }),
                vec![],
            ),
        ),
        (
            "send_message",
            "Guide a child or restart an eligible historical child in this session with a new task and its existing context.",
            object_with_reason(
                json!({
                    "agent_id":{"type":"string","minLength":1},
                    "message":{"type":"string","minLength":1}
                }),
                vec!["agent_id", "message"],
            ),
        ),
        (
            "wait_agent",
            "Wait for all selected children of this run (default all) or timeout. A timeout leaves work running.",
            object(
                json!({
                    "agent_ids":{"type":"array","items":{"type":"string","minLength":1},"minItems":1},
                    "timeout_ms":{"type":"integer","minimum":1,"maximum":300000,"default":30000}
                }),
                vec![],
            ),
        ),
        (
            "list_agents",
            "List child IDs and status for this session. Use send_message before waiting on a historical child.",
            object(json!({}), vec![]),
        ),
        (
            "stop_agent",
            "Cancel one child in this run. Completed edits remain in the shared workspace.",
            object_with_reason(
                json!({"agent_id":{"type":"string","minLength":1}}),
                vec!["agent_id"],
            ),
        ),
        (
            "knowledge_sources",
            "List installed offline sources, coverage, snapshot dates and tools. Use the returned id as source.",
            object(
                json!({
                    "category": { "type": "string", "description": "Only sources in this category, for example `general`, `technical`, `scientific`, `legal`, `literature` or `geography`." }
                }),
                vec![],
            ),
        ),
        (
            "knowledge_search",
            "Search offline document titles. Open document ids with knowledge_read. Cite source and snapshot date.",
            object(
                json!({
                    "query": { "type": "string", "description": "Words to look for in document titles, for example `pacman mirror`." },
                    "source": { "type": "string", "description": "Optional source id to search only that source." },
                    "category": { "type": "string", "enum": ["general", "technical", "scientific", "legal", "literature"], "description": "Optional category to search only those sources." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                }),
                vec!["query"],
            ),
        ),
        (
            "knowledge_read",
            "Read an offline document by id or relative link target. Continue with start. Cite source and snapshot date.",
            object(
                json!({
                    "document": { "type": "string", "description": "Document id or link target." },
                    "source": { "type": "string", "description": "Source id the document belongs to." },
                    "start": { "type": "integer", "minimum": 0, "description": "Character offset to continue from." },
                    "max_chars": { "type": "integer", "minimum": 500, "maximum": 50000 }
                }),
                vec!["document"],
            ),
        ),
        (
            "knowledge_query",
            "Query the tables of an installed offline knowledge pack with read-only SQL (SQLite dialect), for exact figures such as populations, statistics or nutrient values. Call it without `sql` first to see the tables, columns and units. Only a single SELECT is allowed. Cite the source and snapshot date shown with the result.",
            object(
                json!({
                    "source": { "type": "string", "description": "Pack id from knowledge_sources. Required when more than one pack has tables." },
                    "sql": { "type": "string", "description": "One SELECT statement. Omit to list the tables and columns." },
                    "max_rows": { "type": "integer", "minimum": 1, "maximum": 500 }
                }),
                vec![],
            ),
        ),
        (
            "knowledge_entity",
            "Look up an entity in an installed offline knowledge graph: its description and facts (property, value, unit, date). Pass `query` with a name, or `id` to open a specific entity; `property` narrows the facts, for example `population`. Cite the source and snapshot date shown with the result.",
            object(
                json!({
                    "query": { "type": "string", "description": "Name to look for, for example `Paris`." },
                    "id": { "type": "string", "description": "Entity id from an earlier result." },
                    "property": { "type": "string", "description": "Only return facts with this property id or label." },
                    "source": { "type": "string", "description": "Optional pack id." }
                }),
                vec![],
            ),
        ),
        (
            "wikipedia",
            "Look up offline Wikipedia by article title. Select language by name or code. Continue with start. Install archives in Manage → Knowledge bases.",
            object(
                json!({
                    "query": {
                        "type": "string",
                        "description": "Article title to look up, for example `Quantum mechanics`."
                    },
                    "language": {
                        "type": "string",
                        "description": "Optional language name or code, such as `en`, `eng`, or `German`."
                    },
                    "start": {
                        "type": "integer",
                        "description": "Character offset to start from. Default 0.",
                        "minimum": 0
                    },
                    "max_chars": {
                        "type": "integer",
                        "description": "Maximum characters to return. Default 8000.",
                        "minimum": 500,
                        "maximum": 50000
                    }
                }),
                vec!["query"],
            ),
        ),
        // Power tools (Heavy mode). They run as host actions under the
        // policy broker, so each call is approval-gated.
        (
            "web_search",
            "Find current information on the web. Returns ranked titles, URLs and snippets.",
            object(
                json!({
                    "query": {
                        "type": "string",
                        "description": "The search query, phrased like you would type into a search engine."
                    },
                    "max_results": {
                        "type": "integer",
                        "description": "Maximum results to return. Default 5.",
                        "minimum": 1,
                        "maximum": 10
                    },
                    "region": {
                        "type": "string",
                        "description": "Optional region/locale code such as `us-en`, `de-de`, or `wt-wt`. DuckDuckGo only."
                    },
                    "safesearch": {
                        "type": "string",
                        "enum": ["moderate", "strict", "off"],
                        "description": "Filtering level. Default moderate."
                    }
                }),
                vec!["query"],
            ),
        ),
        (
            "web_fetch",
            "Fetch web page text. For PDF URLs, pass the returned document id to doc_read.",
            object(
                json!({
                    "url": {
                        "type": "string",
                        "description": "Absolute http(s) URL to fetch."
                    },
                    "start": {
                        "type": "integer",
                        "description": "Character offset to start from; use the count in the previous result to page through long pages. Default 0.",
                        "minimum": 0
                    },
                    "max_chars": {
                        "type": "integer",
                        "description": "Maximum characters to return. Default 12000.",
                        "minimum": 500,
                        "maximum": 50000
                    }
                }),
                vec!["url"],
            ),
        ),
        (
            "lsp_diagnostics",
            "Run the language server for a file in the workspace and return its diagnostics \
             (errors and warnings) with severity, source line, and message.",
            object(
                json!({
                    "path": path_property("File to analyze, relative to the workspace root."),
                    "include_warnings": {
                        "type": "boolean",
                        "description": "Include warnings, not just errors. Default true."
                    }
                }),
                vec!["path"],
            ),
        ),
        (
            crate::agent_computer::TOOL_NAME,
            crate::agent_computer::description(),
            crate::agent_computer::schema(),
        ),
    ]
}

/// Tools that stay off by default in Light mode (Heavy enables `computer_use`
/// by default whenever the host sandbox is trusted).
pub const OPT_IN_TOOLS: &[&str] = &[crate::agent_computer::TOOL_NAME];

/// Names of the optional "Heavy" mode tools. Light mode never exposes them
/// (except `computer_use`, which Light keeps opt-in).
pub const POWER_TOOLS: &[&str] = &[
    "fs_read_many",
    "fs_tree",
    "git_log",
    "git_show",
    "git_blame",
    "git_grep",
    "git_branch",
    "git_tags",
    "git_worktree",
    "git_diff_check",
    "git_remote",
    "git_config",
    "project_test",
    "project_build",
    "project_lint",
    "project_typecheck",
    "project_format",
    "env_info",
    "process_list",
    "code_symbols",
    "web_search",
    "web_fetch",
    "lsp_diagnostics",
    "computer_use",
];

/// Heavy tools that stay in the sandbox and do what `bash` and `read` also do.
pub const EXTRA_TOOLS: &[&str] = &[
    "workspace_info",
    "fs_stat",
    "fs_mkdir",
    "fs_copy",
    "fs_move",
    "fs_delete",
];

/// The optional tools a new Heavy task starts with. The others repeat what
/// `bash` can do, and describing them all makes every prompt about 3,800
/// tokens longer, which costs small local models speed and context.
pub const DEFAULT_POWER_TOOLS: &[&str] = &[
    "git_log",
    "git_show",
    "web_search",
    "web_fetch",
    "lsp_diagnostics",
    "computer_use",
];

/// Names of every optional Heavy tool.
pub fn power_tool_names() -> Vec<String> {
    POWER_TOOLS
        .iter()
        .chain(EXTRA_TOOLS)
        .map(|name| (*name).to_owned())
        .collect()
}

/// The editable application default. Each shortcut is expanded from live
/// session state immediately before the prompt is handed to the runtime.
///
/// The default follows pi's system prompt: a short preamble, then tagged
/// `<tools>`, `<rules>`, `<project_context>` and `<cwd>` sections, with one
/// Brazier section, `<permissions>`, for the sandbox and approval rules.
/// `{project_context}` is empty when the workspace has no context file.
pub const DEFAULT_SYSTEM_PROMPT_TEMPLATE: &str = "{preamble}\n\n\
{tool_list}\n\n\
{rules}\n\n\
{sandbox}\n\n\
<model>{model}</model>\n\n\
{project_context}\
{cwd}\n\nLocal date: {date}";

/// Workspace files loaded into `<project_context>`, in pi's order of
/// preference. The first one present wins.
pub const CONTEXT_FILE_NAMES: &[&str] = &[
    "AGENTS.override.md",
    "AGENTS.md",
    "AGENTS.MD",
    "CLAUDE.md",
    "CLAUDE.MD",
];

/// Longest context file loaded into the prompt; the rest is cut off with a note.
const MAX_CONTEXT_FILE_BYTES: usize = 32 * 1024;

/// The workspace's context file, if it has one. Only the workspace root is
/// searched, and a file that resolves outside it (a symlink) is ignored: the
/// prompt never carries content the agent's own tools could not read unasked.
pub fn workspace_context_file(workspace: &std::path::Path) -> Option<(String, String)> {
    let root = std::fs::canonicalize(workspace).ok()?;
    context_file(&root, &root)
}

/// Context files of the folders between the workspace root and `file`, outer
/// folders first. The root's own file is already in the prompt.
pub fn nested_context_files(
    workspace: &std::path::Path,
    file: &std::path::Path,
) -> Vec<(String, String)> {
    let Ok(root) = std::fs::canonicalize(workspace) else {
        return Vec::new();
    };
    let Ok(file) = std::fs::canonicalize(root.join(file)) else {
        return Vec::new();
    };
    let start = if file.is_dir() {
        Some(file.as_path())
    } else {
        file.parent()
    };
    let mut found: Vec<_> = start
        .into_iter()
        .flat_map(std::path::Path::ancestors)
        .take_while(|dir| dir.starts_with(&root) && *dir != root)
        .filter_map(|dir| context_file(&root, dir))
        .collect();
    found.reverse();
    found
}

/// Instructions the host owner wrote for every workspace: Brazier's own file,
/// then the ones other coding agents keep in the home folder.
pub fn global_context_file(data_dir: &std::path::Path) -> Option<(String, String)> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    std::iter::once(data_dir.to_path_buf())
        .chain(
            home.iter()
                .flat_map(|home| [".agents", ".codex", ".claude"].map(|dir| home.join(dir))),
        )
        .find_map(|dir| {
            let dir = std::fs::canonicalize(dir).ok()?;
            context_file(&dir, &dir)
        })
}

/// Put the host owner's instructions ahead of the workspace's own.
pub fn add_global_context(components: &mut [(&'static str, String)], data_dir: &std::path::Path) {
    let Some((path, content)) = global_context_file(data_dir) else {
        return;
    };
    if let Some((_, context)) = components
        .iter_mut()
        .find(|(name, _)| *name == "project_context")
    {
        context.insert_str(
            0,
            &format!("<user_instructions path=\"{path}\">\n{content}\n</user_instructions>\n\n"),
        );
    }
}

fn context_file(root: &std::path::Path, dir: &std::path::Path) -> Option<(String, String)> {
    for name in CONTEXT_FILE_NAMES {
        let path = dir.join(name);
        let Ok(real) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !real.starts_with(root) || !real.is_file() {
            continue;
        }
        // A case-insensitive filesystem answers to both spellings; report the
        // name actually on disk.
        let display = real.file_name().map(|name| dir.join(name)).unwrap_or(path);
        let Ok(bytes) = std::fs::read(&real) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let content = if text.len() > MAX_CONTEXT_FILE_BYTES {
            let mut end = MAX_CONTEXT_FILE_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!(
                "{}\n\n[Truncated at {} bytes. Use read for the rest.]",
                &text[..end],
                MAX_CONTEXT_FILE_BYTES
            )
        } else {
            text.to_owned()
        };
        return Some((display.display().to_string(), content));
    }
    None
}

/// pi's `<rules>` list for a tool selection: the tools' own guidelines in
/// order, then pi's two closing rules.
fn prompt_rules(tool_names: &[String]) -> String {
    let mut rules: Vec<&str> = Vec::new();
    let has = |name: &str| tool_names.iter().any(|tool| tool == name);
    if has("bash") && !has("grep") && !has("find") && !has("ls") {
        rules.push("Use bash for file operations like ls, rg, find");
    }
    for name in tool_names {
        if name == "doc_read" && !has("web_fetch") {
            let rule = "Use doc_read for PDF, RTF, DOC and DOCX files in the workspace, by path \
                        and never by URL.";
            if !rules.contains(&rule) {
                rules.push(rule);
            }
            continue;
        }
        for rule in prompt_guidelines(name) {
            if !rules.contains(rule) {
                rules.push(rule);
            }
        }
    }
    rules.push(
        "When tasks are independent, issue multiple tool calls in the same turn; sandbox read-only calls \
         may run concurrently and other calls run in order",
    );
    rules.push("Be concise in your responses");
    rules.push("Show file paths clearly when working with files");
    rules
        .iter()
        .map(|rule| format!("- {rule}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Generated, read-only pieces available to workspace prompt templates.
pub fn system_prompt_components(
    session: &AgentSessionRecord,
    sandbox: &SandboxBackendCapabilities,
    tool_names: &[String],
) -> Vec<(&'static str, String)> {
    let workspace = session
        .workspace_path
        .as_deref()
        .unwrap_or("(no workspace selected)");
    let worktree = crate::agent_worktree::worktree_from_metadata(session.runtime_metadata.as_ref());
    let workspace_line = if let Some(info) = &worktree {
        format!(
            "Workspace: {workspace}\n\
             This session is confined to a git worktree branched from {} on `{}`. \
             Edit and run commands here; the user's original checkout is untouched.",
            info.source_path, info.branch
        )
    } else {
        format!("Workspace: {workspace}")
    };
    let sandbox_line = if sandbox.isolated {
        format!(
            "Commands run inside a {} sandbox: writes are limited to the workspace and \
             $TMPDIR (use it for logs and scratch files, not /tmp), and credential paths \
             are unreadable.",
            sandbox.backend
        )
    } else {
        format!(
            "There is no OS sandbox on this host ({}). Every command therefore runs with the \
             user's full privileges, so the user is asked before anything executes.",
            sandbox.detail
        )
    };
    let permission_line = match session.permission_mode {
        AgentPermissionMode::Ask => {
            "The user approves writes, command execution, network access, and anything outside \
             the workspace. Expect some calls to come back refused; adapt instead of retrying \
             the same call."
        }
        AgentPermissionMode::ApproveForMe => {
            "Offline sandboxed commands and workspace edits run automatically. Network and host \
             requests need approval. Destructive tools and computer use require the user. A \
             reviewer checks eligible actions against the user's instructions and may approve \
             non-destructive actions; the user can still approve or deny any action while the \
             reviewer is checking. If the reviewer declines an action, or it cannot be reviewed, \
             the call comes back refused instead of waiting for the user. A refusal is final for \
             that action: do not retry it, rephrase it, or appeal it; adapt or explain the blocker."
        }
        AgentPermissionMode::SandboxOnly => {
            "Sandboxed work runs without prompts. Anything that would leave the workspace or the \
             sandbox is refused outright, so do not plan around host access."
        }
        AgentPermissionMode::SkipPermissions => {
            "The user disabled prompting for this session. Be correspondingly careful: prefer \
             reversible steps, and say what you are about to do before destructive changes."
        }
    };

    let knowledge_list = if tool_names.iter().any(|name| name == "knowledge_sources") {
        " knowledge_sources says what is installed, what each source covers and which tool \
         answers from it."
    } else {
        ""
    };
    let knowledge_line = if tool_names.iter().any(|name| name == "knowledge_search") {
        format!(
            "- Use knowledge_search and knowledge_read for facts from the offline knowledge \
             sources installed on this machine.{knowledge_list} Search matches document titles. \
             When you rely on a document, say which source and snapshot date it came from. For \
             exact figures prefer knowledge_query (SQL over a pack's tables) or knowledge_entity \
             (facts about a named thing) over recalling a number.\n"
        )
    } else {
        String::new()
    };
    let wikipedia_line = if tool_names.iter().any(|name| name == "wikipedia") {
        "- Use wikipedia for encyclopedic facts from the offline archives installed on this \
           machine. Pass the article title as query; this is a title lookup, not a full-text or \
           web search. If no archive is installed, tell the user they can download a text-only \
           Wikipedia archive in Manage → Knowledge bases.\n"
    } else {
        ""
    };
    let spawn_line = if tool_names.iter().any(|name| name == "spawn_subagent") {
        "- Use spawn_subagent for independent work worth the extra inference. Give each child a short job title in `name`. Batch tasks in `prompts` with matching `names`. \
           Give each child a goal, context, scope and verification steps. Assign disjoint files to implementers. \
           Use researchers to investigate and reviewers to check completed changes. \
           Set background=true when you can work independently. Use wait_agent when blocked, avoid polling, \
           and reconcile conflicts and test results before finishing.\n"
    } else {
        ""
    };
    let tool_lines: Vec<String> = tool_names
        .iter()
        .filter_map(|name| prompt_snippet(name).map(|snippet| format!("- {name}: {snippet}")))
        .collect();
    let has_unlisted_tools = tool_names.iter().any(|name| prompt_snippet(name).is_none());
    let tool_list = if tool_lines.is_empty() {
        "(none)".to_owned()
    } else {
        tool_lines.join("\n")
    };
    let tool_list_section = if has_unlisted_tools {
        format!("<tools>\n{tool_list}\n\nAdditional tools may be available.\n</tools>")
    } else {
        format!("<tools>\n{tool_list}\n</tools>")
    };
    let external_access_rule = match session.permission_mode {
        AgentPermissionMode::SandboxOnly => {
            "Paths outside the workspace and network access are refused outright in this mode. \
             Credential files, ssh keys and Brazier's own data directory are always refused."
        }
        _ => {
            "Paths outside the workspace and network access need the user's approval. \
             Credential files, ssh keys and Brazier's own data directory are always refused."
        }
    };
    let doc_read_rule = if tool_names.iter().any(|name| name == "web_fetch") {
        "- Use doc_read for PDF/RTF/DOC/DOCX (by path, never a URL — fetch PDF links \
            with web_fetch and pass the document id it returns); use read for \
            ordinary text files.\n"
    } else {
        "- Use doc_read for PDF/RTF/DOC/DOCX in the workspace (by path, never a URL); \
            use read for ordinary text files.\n"
    };
    let cwd_section = if let Some(info) = &worktree {
        format!(
            "<cwd>\n{}\nThis session is confined to a git worktree branched from {} on `{}`. \
             Edit and run commands here; the user's original checkout is untouched.\n</cwd>",
            workspace.replace('\\', "/"),
            info.source_path.replace('\\', "/"),
            info.branch
        )
    } else {
        format!("<cwd>\n{}\n</cwd>", workspace.replace('\\', "/"))
    };
    let cwd_section = match session.workspace_path.as_deref().map(std::path::Path::new) {
        // Models assume a repository and burn turns on failing git commands.
        Some(path) if path.is_dir() && !crate::agent_worktree::has_git_metadata(path) => {
            format!(
                "{cwd_section}\nThis folder is not in a git repository, so git commands will fail here."
            )
        }
        _ => cwd_section,
    };
    let request_line = if tool_names.iter().any(|name| name == "request_permission") {
        " When you need access you do not have, call request_permission and say why."
    } else {
        ""
    };
    let project_context = session
        .workspace_path
        .as_deref()
        .and_then(|path| workspace_context_file(std::path::Path::new(path)))
        .map(|(path, content)| {
            format!(
                "<project_context>\nProject-specific instructions and guidelines:\n\n\
                 <project_instructions path=\"{path}\">\n{content}\n</project_instructions>\n\
                 </project_context>\n\n"
            )
        })
        .unwrap_or_default();
    let mut parts = vec![
        (
            "preamble",
            "You are a coding assistant running inside Brazier, a coding agent harness. Help \
             users inspect files, run commands, and modify code."
                .to_owned(),
        ),
        ("tool_list", tool_list_section),
        (
            "rules",
            format!("<rules>\n{}\n</rules>", prompt_rules(tool_names)),
        ),
        (
            "sandbox",
            format!(
                "<permissions>\n\
                 - Tools and paths belong to the Brazier daemon host ({} {}), which may be a \
                   different machine from the one the user is holding.\n\
                 - {sandbox_line}\n\
                 - {permission_line}{request_line}\n\
                 - {external_access_rule}\n\
                 </permissions>",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        ),
        ("project_context", project_context),
        ("cwd", cwd_section),
        // The shortcuts below predate the pi-shaped prompt. The default no
        // longer uses them, but a stored workspace prompt may.
        (
            "identity",
            "You are Brazier's coding and system agent. Tools and paths belong to the Brazier \
             daemon host, which may be a different machine from the desktop client the user is \
             holding. Never describe a daemon path or action as client-local unless the supplied \
             execution location says it is."
                .to_owned(),
        ),
        ("workspace", workspace_line),
        (
            "system_info",
            format!(
                "Platform: {} ({})\n{sandbox_line}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        ),
        ("permissions", permission_line.to_owned()),
        (
            "working_rules",
            format!(
                "How to work:\n\
                 - Investigate before changing anything. Read the files you are about to edit.\n\
                 {doc_read_rule}\
                 - Prefer edit over write for existing files, and keep edits minimal.\n\
                 - Run the project's own checks when you change code, and report failures \
                   honestly instead of claiming success.\n\
                 - Tool output is truncated when long; narrow your query rather than re-reading \
                   everything.\n\
                 - Never try to read credential files or ssh keys, or to edit files in Brazier's own data directory. \
                   Those calls are refused and the attempt is recorded.\n\
                 - When you need access you do not have, call request_permission and explain why.\n\
                 {wikipedia_line}\
                 {knowledge_line}\
                 {spawn_line}\
                 - Stop and summarize when the task is done: what changed, what you ran, and what \
                   is still open."
            ),
        ),
        (
            "tools",
            format!("Available tools: {}.", tool_names.join(", ")),
        ),
    ];
    parts.extend(brazier_protocol::prompts::components(&session.model));
    parts
}

pub use brazier_protocol::prompts::render_system_prompt;

/// Effective system prompt for an agent session. The application owns the
/// operating rules; the runtime only carries them to the model.
pub fn system_prompt(
    session: &AgentSessionRecord,
    sandbox: &SandboxBackendCapabilities,
    tool_names: &[String],
) -> String {
    let components = system_prompt_components(session, sandbox, tool_names);
    render_system_prompt(DEFAULT_SYSTEM_PROMPT_TEMPLATE, &components)
}

/// Adds the skills available in `workspace` to the prompt, or drops the `skill`
/// tool when there are none to load.
pub fn add_skills(
    components: &mut [(&'static str, String)],
    tool_names: &mut Vec<String>,
    data_dir: &std::path::Path,
    workspace: Option<&str>,
) {
    use crate::agent_skills::{TOOL_NAME, enabled, prompt_section};
    if !tool_names.iter().any(|name| name == TOOL_NAME) {
        return;
    }
    let skills = enabled(data_dir, workspace.map(std::path::Path::new));
    if skills.is_empty() {
        tool_names.retain(|name| name != TOOL_NAME);
    }
    if let Some((_, context)) = components
        .iter_mut()
        .find(|(name, _)| *name == "project_context")
    {
        context.push_str(&prompt_section(&skills));
    }
}

/// Names of every tool the daemon can execute.
pub fn tool_names() -> Vec<String> {
    let flag = PackFlag::current();
    TOOL_SPECS
        .iter()
        .filter(|spec| flag.allows_tool(spec.name) && !is_legacy_tool_name(spec.name))
        .map(|spec| spec.name.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use brazier_protocol::agent_types::{AgentPermissionMode, AgentPermissionSettings};

    fn session(mode: AgentPermissionMode) -> AgentSessionRecord {
        AgentSessionRecord {
            id: "s1".to_owned(),
            owner_client_id: "owner".to_owned(),
            user_id: "admin".to_owned(),
            title: "task".to_owned(),
            workspace_path: Some("/ws".to_owned()),
            model: "gguf:test".to_owned(),
            runtime_id: brazier_protocol::agent_types::AGENT_RUNTIME_LIGHT.to_owned(),
            permission_mode: mode,
            permission_settings: AgentPermissionSettings::default(),
            enabled_tools: None,
            last_run_status: "idle".to_owned(),
            compaction: None,
            runtime_metadata: None,
            created_at: "now".to_owned(),
            updated_at: "now".to_owned(),
        }
    }

    #[test]
    fn knowledge_pack_tools_are_only_offered_with_the_flag() {
        let names = |flag: &PackFlag| -> Vec<String> {
            definitions_with(flag)["data"]
                .as_array()
                .expect("array")
                .iter()
                .map(|entry| entry["name"].as_str().expect("name").to_owned())
                .collect()
        };
        let off = names(&PackFlag::Off);
        assert!(
            !off.iter()
                .any(|name| name == "knowledge_query" || name == "knowledge_entity")
        );
        assert!(off.iter().any(|name| name == "knowledge_search"));
        assert!(off.iter().any(|name| name == "wikipedia"));
        let on = names(&PackFlag::parse(Some("geonames")));
        assert!(on.iter().any(|name| name == "knowledge_query"));
        assert!(on.iter().any(|name| name == "knowledge_entity"));
    }

    #[test]
    fn every_definition_has_a_policy_spec_and_vice_versa() {
        let catalog = definitions_with(&PackFlag::All);
        let names: Vec<&str> = catalog["data"]
            .as_array()
            .expect("array")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        // Legacy names keep a policy spec, so a restored session can still
        // call them, but are never offered.
        for (legacy, current) in crate::agent_policy::LEGACY_TOOL_ALIASES {
            assert!(!names.contains(legacy), "{legacy} is still offered");
            assert!(names.contains(current), "{current} is not offered");
            assert_eq!(
                tool_spec(legacy).map(|spec| (spec.risk, spec.executes)),
                tool_spec(current).map(|spec| (spec.risk, spec.executes)),
                "{legacy} and {current} disagree on risk"
            );
        }
        // Computer use keeps its policy spec on Windows but is not offered there.
        let unoffered = usize::from(cfg!(windows));
        for spec in TOOL_SPECS.iter().filter(|spec| {
            !is_legacy_tool_name(spec.name)
                && !(cfg!(windows) && spec.name == crate::agent_computer::TOOL_NAME)
        }) {
            assert!(
                names.contains(&spec.name),
                "{} has a policy spec but no definition",
                spec.name
            );
        }
        assert_eq!(
            names.len(),
            TOOL_SPECS.len() - crate::agent_policy::LEGACY_TOOL_ALIASES.len() - unoffered,
            "definitions and policy specs must stay in step"
        );
    }

    #[test]
    fn schemas_are_objects_with_declared_properties() {
        for entry in definitions()["data"].as_array().expect("array") {
            let schema = &entry["input_schema"];
            assert_eq!(schema["type"], "object", "{}", entry["name"]);
            assert!(schema["properties"].is_object(), "{}", entry["name"]);
            assert!(schema["required"].is_array(), "{}", entry["name"]);
            // Weak models invent arguments; refusing extras keeps repair honest.
            assert_eq!(schema["additionalProperties"], false, "{}", entry["name"]);
        }
    }

    #[test]
    fn powerful_tools_are_cataloged_as_host_actions() {
        let catalog = definitions();
        let entries = catalog["data"].as_array().expect("array");
        for name in POWER_TOOLS {
            let entry = entries.iter().find(|entry| entry["name"] == *name);
            if cfg!(windows) && *name == crate::agent_computer::TOOL_NAME {
                assert!(entry.is_none(), "Computer Use is unavailable on Windows");
                continue;
            }
            let entry = entry.unwrap_or_else(|| panic!("missing power tool {name}"));
            assert_eq!(entry["power_tool"], true, "{name}");
            assert_eq!(entry["default_environment"], "host", "{name}");
        }
    }

    #[test]
    fn delegation_controls_are_worker_only_and_expose_their_arguments() {
        let catalog = definitions();
        let entry = |name: &str| {
            catalog["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"] == name)
                .unwrap()
        };
        for name in SUBAGENT_CONTROLS {
            assert_eq!(entry(name)["light_tool"], false);
            assert_eq!(entry(name)["executes"], false);
            assert!(prompt_snippet(name).is_some());
        }
        assert_eq!(entry("spawn_subagent")["light_tool"], true);
        let spawn = &entry("spawn_subagent")["input_schema"]["properties"];
        assert_eq!(spawn["background"]["default"], false);
        assert_eq!(
            spawn["role"]["enum"],
            json!(["researcher", "implementer", "reviewer"])
        );
        assert_eq!(
            entry("send_message")["input_schema"]["required"],
            json!(["agent_id", "message"])
        );
        assert_eq!(
            entry("stop_agent")["input_schema"]["required"],
            json!(["agent_id"])
        );
        assert_eq!(
            entry("wait_agent")["input_schema"]["properties"]["timeout_ms"]["maximum"],
            300000
        );
    }

    #[test]
    fn destructive_tools_are_marked_as_such() {
        let catalog = definitions();
        let risk_of = |name: &str| {
            catalog["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == name)
                .map(|entry| entry["risk"].as_str().unwrap().to_owned())
                .expect("tool present")
        };
        assert_eq!(risk_of("fs_delete"), "destructive");
        assert_eq!(risk_of("fs_move"), "destructive");
        assert_eq!(risk_of("read"), "read");
        assert_eq!(risk_of("edit"), "write");
        assert_eq!(risk_of("bash"), "execute");
        assert_eq!(risk_of("spawn_subagent"), "execute");
    }

    #[test]
    fn the_prompt_is_honest_when_no_sandbox_exists() {
        let capabilities = SandboxBackendCapabilities {
            backend: "none".to_owned(),
            isolated: false,
            sandboxed_execution: false,
            filesystem_scoping: false,
            network_isolation: false,
            process_isolation: false,
            profiles: Vec::new(),
            detail: "No sandbox: install bubblewrap.".to_owned(),
            program: None,
        };
        let prompt = system_prompt(
            &session(AgentPermissionMode::Ask),
            &capabilities,
            &tool_names(),
        );
        assert!(prompt.contains("no OS sandbox"));
        assert!(prompt.contains("install bubblewrap"));
        assert!(prompt.contains("/ws"));
        assert!(prompt.contains("daemon host"));
        assert!(!prompt.contains("running locally on the user's machine"));
    }

    #[test]
    fn the_prompt_reflects_the_permission_mode() {
        let capabilities = SandboxBackendCapabilities {
            backend: "seatbelt".to_owned(),
            isolated: true,
            sandboxed_execution: true,
            filesystem_scoping: true,
            network_isolation: true,
            process_isolation: false,
            profiles: Vec::new(),
            detail: "Seatbelt".to_owned(),
            program: None,
        };
        let names = tool_names();
        let sandbox_only = system_prompt(
            &session(AgentPermissionMode::SandboxOnly),
            &capabilities,
            &names,
        );
        assert!(sandbox_only.contains("refused outright"));
        assert!(!sandbox_only.contains("need the user's approval"));
        let skip = system_prompt(
            &session(AgentPermissionMode::SkipPermissions),
            &capabilities,
            &names,
        );
        assert!(skip.contains("disabled prompting"));
    }

    #[test]
    fn prompt_includes_worktree_notice_and_gates_extra_tool_and_web_fetch_hints() {
        let mut wt_session = session(AgentPermissionMode::Ask);
        wt_session.runtime_metadata = Some(json!({
            "worktree": {
                "source_path": "/repo",
                "path": "/repo-wt/s1",
                "branch": "brazier/task-123"
            }
        }));
        let prompt = system_prompt(
            &wt_session,
            &seatbelt(),
            &["read".to_owned(), "doc_read".to_owned()],
        );
        assert!(
            prompt.contains("confined to a git worktree branched from /repo on `brazier/task-123`")
        );
        assert!(!prompt.contains("Additional tools may be available."));
        assert!(!prompt.contains("web_fetch"));

        let with_mcp_and_web = system_prompt(
            &wt_session,
            &seatbelt(),
            &[
                "read".to_owned(),
                "doc_read".to_owned(),
                "web_fetch".to_owned(),
                "mcp/github/list_issues".to_owned(),
            ],
        );
        assert!(with_mcp_and_web.contains("Additional tools may be available."));
        assert!(with_mcp_and_web.contains("fetch a PDF link with web_fetch"));
    }

    #[test]
    fn prompt_templates_expand_known_components_and_preserve_unknown_ones() {
        let components = vec![
            ("workspace", "Workspace: /ws".to_owned()),
            ("tools", "Available tools: fs_read.".to_owned()),
        ];
        assert_eq!(
            render_system_prompt(
                "Work here:\n{workspace}\n{tools}\nKeep {project_rule}.\n\
                 JSON: {\"tools\": \"{tools}\"}",
                &components
            ),
            "Work here:\nWorkspace: /ws\nAvailable tools: fs_read.\nKeep {project_rule}.\n\
             JSON: {\"tools\": \"Available tools: fs_read.\"}"
        );
    }

    fn seatbelt() -> SandboxBackendCapabilities {
        SandboxBackendCapabilities {
            backend: "seatbelt".to_owned(),
            isolated: true,
            sandboxed_execution: true,
            filesystem_scoping: true,
            network_isolation: true,
            process_isolation: false,
            profiles: Vec::new(),
            detail: "Seatbelt".to_owned(),
            program: None,
        }
    }

    fn light_names() -> Vec<String> {
        LIGHT_TOOLS.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_default_prompt_has_pi_shape() {
        let prompt = system_prompt(
            &session(AgentPermissionMode::Ask),
            &seatbelt(),
            &light_names(),
        );
        assert!(prompt.starts_with(
            "You are a coding assistant running inside Brazier, a coding agent harness. Help \
             users inspect files, run commands, and modify code.\n\n<tools>\n- read: Read file \
             contents\n- bash: Execute bash commands (ls, grep, find, etc.)\n"
        ));
        assert!(!prompt.contains("Additional tools may be available."));
        assert!(prompt.contains("\n</tools>\n\n<rules>\n"));
        assert!(prompt.contains("- Use read to examine files instead of cat or sed.\n"));
        assert!(prompt.contains(
            "- When tasks are independent, issue multiple tool calls in the same turn; sandbox read-only \
             calls may run concurrently and other calls run in order\n- Be concise in your responses\n\
             - Show file paths clearly when working with files\n</rules>\n\n<permissions>\n"
        ));
        assert!(prompt.contains("call request_permission"));
        assert!(
            prompt.contains("</permissions>\n\n<model>")
                && prompt.contains("</model>\n\n<cwd>\n/ws\n</cwd>\n\nLocal date: ")
        );
        // No template shortcut is left unexpanded, and the workspace has no
        // context file, so there is no project context section.
        assert!(!prompt.contains('{'));
        assert!(!prompt.contains("<project_context>"));
        // pi's own rule for a bash-only selection.
        let bash_only = system_prompt(
            &session(AgentPermissionMode::Ask),
            &seatbelt(),
            &["bash".to_owned()],
        );
        assert!(bash_only.contains("- Use bash for file operations like ls, rg, find\n"));
        assert!(!bash_only.contains("call request_permission"));
    }

    #[test]
    fn the_prompt_loads_the_workspace_context_file() {
        let workspace =
            std::env::temp_dir().join(format!("brazier-context-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut record = session(AgentPermissionMode::Ask);
        record.workspace_path = Some(workspace.display().to_string());

        std::fs::write(workspace.join("CLAUDE.md"), "Claude rules.\n").unwrap();
        let prompt = system_prompt(&record, &seatbelt(), &light_names());
        let path = std::fs::canonicalize(&workspace).unwrap().join("CLAUDE.md");
        assert!(prompt.contains(&format!(
            "<project_context>\nProject-specific instructions and guidelines:\n\n\
             <project_instructions path=\"{}\">\nClaude rules.\n\n</project_instructions>\n\
             </project_context>\n\n<cwd>\n",
            path.display()
        )));

        // AGENTS.md wins over CLAUDE.md, as in pi.
        std::fs::write(workspace.join("AGENTS.md"), "\u{feff}Agent rules.").unwrap();
        let prompt = system_prompt(&record, &seatbelt(), &light_names());
        assert!(prompt.contains("\nAgent rules.\n</project_instructions>"));
        assert!(!prompt.contains("Claude rules."));

        // A context file that is a link out of the workspace is not loaded.
        #[cfg(unix)]
        {
            let outside =
                std::env::temp_dir().join(format!("brazier-outside-{}", uuid::Uuid::new_v4()));
            std::fs::write(&outside, "Outside secret.").unwrap();
            std::fs::remove_file(workspace.join("AGENTS.md")).unwrap();
            std::os::unix::fs::symlink(&outside, workspace.join("AGENTS.md")).unwrap();
            let prompt = system_prompt(&record, &seatbelt(), &light_names());
            assert!(!prompt.contains("Outside secret."));
            assert!(prompt.contains("Claude rules."));
            std::fs::remove_file(&outside).unwrap();
        }
        std::fs::remove_dir_all(&workspace).unwrap();
    }

    #[test]
    fn nested_context_files_are_found_between_the_root_and_a_file() {
        let root = std::env::temp_dir().join(format!("brazier-nested-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "Root.").unwrap();
        std::fs::write(root.join("a/AGENTS.md"), "Outer.").unwrap();
        std::fs::write(root.join("a/b/CLAUDE.md"), "Inner.").unwrap();
        std::fs::write(root.join("a/b/c/x.rs"), "").unwrap();
        let found = |file: &str| -> Vec<String> {
            nested_context_files(&root, std::path::Path::new(file))
                .into_iter()
                .map(|(_, text)| text)
                .collect()
        };
        assert_eq!(found("a/b/c/x.rs"), ["Outer.", "Inner."]);
        assert_eq!(found("a"), ["Outer."]);
        assert!(found("AGENTS.md").is_empty());
        assert!(found("missing/x.rs").is_empty());
        assert!(nested_context_files(&root.join("a/b/c"), &root.join("a/AGENTS.md")).is_empty());

        // Brazier's own file wins over anything in the home folder.
        let mut components = vec![("project_context", "<project_context>".to_owned())];
        add_global_context(&mut components, &root);
        assert!(components[0].1.starts_with("<user_instructions path="));
        assert!(
            components[0]
                .1
                .contains("Root.\n</user_instructions>\n\n<project_context>")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_prompt_shortcuts_still_expand_for_stored_overrides() {
        let names = tool_names();
        let components =
            system_prompt_components(&session(AgentPermissionMode::Ask), &seatbelt(), &names);
        let prompt = render_system_prompt(
            "{identity}\n\n{workspace}\n{system_info}\n{permissions}\n\n{working_rules}\n\n{tools}",
            &components,
        );
        assert!(!prompt.contains('{'));
        assert!(prompt.contains("You are Brazier's coding and system agent"));
        assert!(prompt.contains("Available tools:"));
        for (name, _) in &components {
            assert!(!name.is_empty());
        }
    }

    #[test]
    fn every_agent_shortcut_is_advertised_and_expands() {
        use brazier_protocol::prompts::{AGENT, COMMON};
        let components = system_prompt_components(
            &session(AgentPermissionMode::Ask),
            &seatbelt(),
            &light_names(),
        );
        assert_eq!(components.len(), COMMON.len() + AGENT.len());
        for (name, _) in COMMON.iter().chain(AGENT) {
            assert!(components.iter().any(|(key, _)| key == name), "{name}");
        }
    }

    #[test]
    fn the_pi_tools_have_pi_schemas() {
        let catalog = definitions();
        let schema = |name: &str| {
            catalog["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap_or_else(|| panic!("{name} missing"))["input_schema"]
                .clone()
        };
        let shape = |name: &str| {
            let schema = schema(name);
            let mut properties: Vec<String> = schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            properties.sort();
            (properties.join(","), schema["required"].clone())
        };
        assert_eq!(
            shape("read"),
            ("limit,offset,path".to_owned(), json!(["path"]))
        );
        assert_eq!(
            shape("bash"),
            ("command,network,timeout".to_owned(), json!(["command"]))
        );
        assert_eq!(
            shape("edit"),
            ("edits,path,reason".to_owned(), json!(["path", "edits"]))
        );
        assert_eq!(
            shape("write"),
            ("content,path,reason".to_owned(), json!(["path", "content"]))
        );
        assert_eq!(
            shape("grep"),
            (
                "context,glob,ignoreCase,limit,literal,path,pattern".to_owned(),
                json!(["pattern"])
            )
        );
        assert_eq!(
            shape("find"),
            ("limit,path,pattern".to_owned(), json!(["pattern"]))
        );
        assert_eq!(shape("ls"), ("limit,path".to_owned(), json!([])));
        assert_eq!(
            schema("edit")["properties"]["edits"]["items"]["required"],
            json!(["oldText", "newText"])
        );
        let names = tool_names();
        assert_eq!(&names[..PI_TOOLS.len()], PI_TOOLS);
        for name in PI_TOOLS {
            assert_eq!(
                schema(name)["properties"].get("reason").is_some(),
                matches!(*name, "edit" | "write")
            );
            assert!(prompt_snippet(name).is_some());
        }
        let read = catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "read")
            .unwrap();
        let description = read["description"].as_str().unwrap();
        for detail in [
            "JPG",
            "PNG",
            "GIF",
            "WebP",
            "BMP",
            "2000 lines",
            "50KB",
            "offset",
        ] {
            assert!(description.contains(detail), "missing {detail}");
        }
    }

    #[test]
    fn light_mode_is_the_pi_tools_plus_permission_requests_and_delegation() {
        let names = tool_names();
        for name in LIGHT_TOOLS {
            assert!(
                names.iter().any(|known| known == name),
                "{name} is not offered"
            );
            assert!(!POWER_TOOLS.contains(name), "{name} is a power tool");
        }
        let extra: Vec<&&str> = LIGHT_TOOLS
            .iter()
            .filter(|name| !PI_TOOLS.contains(name))
            .collect();
        assert_eq!(
            extra,
            vec![
                &"skill",
                &"ask_user",
                &"request_permission",
                &"spawn_subagent"
            ]
        );
        // Every tool has a `<tools>` line, so Heavy mode's prompt lists its
        // whole superset.
        for name in &names {
            assert!(
                prompt_snippet(name).is_some(),
                "{name} has no prompt snippet"
            );
        }
    }
}
