//! Host-side prompt templates shared by the chat and agent editors.
pub const DEFAULT_CHAT: &str = "You are a helpful assistant in Brazier. Answer directly, explain uncertainty, and use available tools when they help.\n\nModel: {model}\nLocal date: {date}";

pub const COMMON: &[(&str, &str)] = &[
    ("model", "Selected model identifier"),
    ("date", "Host date (YYYY-MM-DD)"),
    ("time", "Host time (HH:MM:SS)"),
    ("datetime", "Host date and time with UTC offset"),
    ("timezone", "Host UTC offset"),
    ("weekday", "Day of the week"),
    ("os", "Host operating system"),
    ("arch", "Host CPU architecture"),
];
pub const AGENT: &[(&str, &str)] = &[
    ("preamble", "Agent role and purpose"),
    ("tool_list", "Enabled tools with descriptions"),
    ("rules", "Guidance for the selected tools"),
    ("sandbox", "Host, sandbox and approval policy"),
    (
        "project_context",
        "Workspace instruction file, when present",
    ),
    ("cwd", "Working directory and worktree details"),
    ("identity", "Agent identity and host guidance"),
    ("workspace", "Workspace path and branch"),
    ("system_info", "Platform and sandbox details"),
    ("permissions", "Approval policy"),
    (
        "working_rules",
        "Detailed guidance for working with files and tools",
    ),
    ("tools", "Enabled tool names"),
];

pub fn components(model: &str) -> Vec<(&'static str, String)> {
    let now = chrono::Local::now();
    vec![
        ("model", model.to_owned()),
        ("date", now.format("%F").to_string()),
        ("time", now.format("%T").to_string()),
        ("datetime", now.format("%F %T %:z").to_string()),
        ("timezone", now.format("%:z").to_string()),
        ("weekday", now.format("%A").to_string()),
        ("os", std::env::consts::OS.to_owned()),
        ("arch", std::env::consts::ARCH.to_owned()),
    ]
}

/// Expand known `{shortcut}` values once. Unknown shortcuts remain visible so
/// a typo in an editable prompt is not silently discarded.
pub fn render_system_prompt(template: &str, components: &[(&str, String)]) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut cursor = 0;
    while cursor < template.len() {
        let remaining = &template[cursor..];
        let replacement = components.iter().find(|(name, _)| {
            remaining.starts_with('{')
                && remaining.strip_prefix('{').is_some_and(|tail| {
                    tail.starts_with(name) && tail[name.len()..].starts_with('}')
                })
        });
        if let Some((name, value)) = replacement {
            rendered.push_str(value);
            cursor += name.len() + 2;
        } else {
            let character = remaining
                .chars()
                .next()
                .expect("cursor is within the template");
            rendered.push(character);
            cursor += character.len_utf8();
        }
    }
    rendered
}
