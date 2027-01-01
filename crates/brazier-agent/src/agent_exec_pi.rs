//! The pi-shaped tools: `read`, `bash`, `edit`, `write`, `grep`, `find`, `ls`.
//!
//! Arguments, output text and truncation notices follow pi's coding agent
//! (`packages/coding-agent/src/core/tools` in badlogic/pi-mono), so a model
//! tuned on pi reads the results it was tuned on. Every path still goes through
//! `checked_path` and the no-symlink open routines, and `bash` still runs
//! through the sandbox wrapper: the names are pi's, the safety is Brazier's.

use std::sync::{Arc, Mutex as StdMutex};

use base64::Engine as _;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::*;
use crate::agent_tools::{
    PI_FIND_DEFAULT_LIMIT, PI_GREP_DEFAULT_LIMIT, PI_GREP_MAX_LINE_LENGTH, PI_LS_DEFAULT_LIMIT,
    PI_MAX_BYTES, PI_MAX_LINES,
};

/// Largest file `read`, `edit` and `grep` load. pi has no such cap; this one
/// keeps a stray multi-gigabyte file from being pulled into the daemon.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Largest image `read` attaches. pi resizes instead, which Brazier does not.
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Deepest directory level `grep` and `find` descend to.
const MAX_WALK_DEPTH: usize = 64;

/// pi's `formatSize`.
pub(super) fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum TruncatedBy {
    Lines,
    Bytes,
}

#[derive(Debug)]
struct Truncation {
    content: String,
    truncated_by: Option<TruncatedBy>,
    total_lines: usize,
    output_lines: usize,
    /// Head: the first line alone is over the byte limit, so nothing is kept.
    first_line_exceeds: bool,
    /// Tail: the kept text starts in the middle of a line.
    last_line_partial: bool,
}

/// pi's `truncateHead`: keep whole lines from the start.
fn truncate_head(content: &str, max_lines: usize, max_bytes: usize) -> Truncation {
    let lines: Vec<&str> = content.split('\n').collect();
    let total_lines = lines.len();
    if total_lines <= max_lines && content.len() <= max_bytes {
        return Truncation {
            content: content.to_owned(),
            truncated_by: None,
            total_lines,
            output_lines: total_lines,
            first_line_exceeds: false,
            last_line_partial: false,
        };
    }
    if lines[0].len() > max_bytes {
        return Truncation {
            content: String::new(),
            truncated_by: Some(TruncatedBy::Bytes),
            total_lines,
            output_lines: 0,
            first_line_exceeds: true,
            last_line_partial: false,
        };
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0usize;
    let mut truncated_by = TruncatedBy::Lines;
    for line in lines.iter().take(max_lines) {
        let line_bytes = line.len() + usize::from(!kept.is_empty());
        if bytes + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            break;
        }
        kept.push(line);
        bytes += line_bytes;
    }
    Truncation {
        content: kept.join("\n"),
        truncated_by: Some(truncated_by),
        total_lines,
        output_lines: kept.len(),
        first_line_exceeds: false,
        last_line_partial: false,
    }
}

/// pi's `truncateTail`: keep whole lines from the end, or the end of the last
/// line when that line alone is over the byte limit.
fn truncate_tail(content: &str, max_lines: usize, max_bytes: usize) -> Truncation {
    let lines: Vec<&str> = content.split('\n').collect();
    let total_lines = lines.len();
    if total_lines <= max_lines && content.len() <= max_bytes {
        return Truncation {
            content: content.to_owned(),
            truncated_by: None,
            total_lines,
            output_lines: total_lines,
            first_line_exceeds: false,
            last_line_partial: false,
        };
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0usize;
    let mut truncated_by = TruncatedBy::Lines;
    let mut partial: Option<String> = None;
    for line in lines.iter().rev().take(max_lines) {
        let line_bytes = line.len() + usize::from(!kept.is_empty());
        if bytes + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            if kept.is_empty() {
                let mut start = line.len() - max_bytes;
                while !line.is_char_boundary(start) {
                    start += 1;
                }
                partial = Some(line[start..].to_owned());
            }
            break;
        }
        kept.push(line);
        bytes += line_bytes;
    }
    kept.reverse();
    let last_line_partial = partial.is_some();
    let (content, output_lines) = match partial {
        Some(text) => (text, 1),
        None => (kept.join("\n"), kept.len()),
    };
    Truncation {
        content,
        truncated_by: Some(truncated_by),
        total_lines,
        output_lines,
        first_line_exceeds: false,
        last_line_partial,
    }
}

/// A count argument. pi's schemas type these as `number`, so `3.0` is a count.
fn count_argument(arguments: &Value, field: &str) -> Option<usize> {
    let value = arguments.get(field)?;
    let number = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))?;
    (number.is_finite() && number >= 0.0).then_some(number as usize)
}

/// The path a tool searches or lists: `path` when given, else the workspace.
fn target_path(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<PathBuf> {
    if arguments.get("path").is_some_and(|path| !path.is_null()) {
        checked_path(context, plan, workspace, arguments, "path", false)
    } else {
        Ok(workspace
            .context("this session has no workspace")?
            .to_path_buf())
    }
}

/// The path as the model wrote it, which is how pi names it in results.
fn raw_path(arguments: &Value) -> &str {
    arguments
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn read_bounded(file: std::fs::File, path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "{} is larger than the {} read limit. Use bash to inspect it in pieces.",
        path.display(),
        format_size(MAX_FILE_BYTES as usize)
    );
    Ok(bytes)
}

fn image_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        Some("image/bmp")
    } else {
        None
    }
}

pub(super) async fn read(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", false)?;
    let shown = raw_path(arguments);
    let file =
        secure_open_read(&path).with_context(|| format!("cannot open {}", path.display()))?;
    anyhow::ensure!(
        !file.metadata()?.is_dir(),
        "{shown} is a directory. Use ls to list it."
    );
    let bytes = read_bounded(file, &path)?;
    if let Some(mime_type) = image_mime_type(&bytes) {
        anyhow::ensure!(
            bytes.len() <= MAX_IMAGE_BYTES,
            "{shown} is a {} image, larger than the {} attachment limit.",
            format_size(bytes.len()),
            format_size(MAX_IMAGE_BYTES)
        );
        return Ok(ToolOutcome::with_images(
            format!("Read image file [{mime_type}]"),
            vec![ToolImage {
                mime_type: mime_type.to_owned(),
                data: base64::engine::general_purpose::STANDARD.encode(&bytes),
            }],
        ));
    }

    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.split('\n').collect();
    let total = lines.len();
    let start = count_argument(arguments, "offset")
        .unwrap_or(1)
        .saturating_sub(1);
    anyhow::ensure!(
        start < total,
        "Offset {} is beyond end of file ({total} lines total)",
        start + 1
    );
    let limit = count_argument(arguments, "limit");
    let end = limit.map_or(total, |limit| start.saturating_add(limit).min(total));
    let selected = lines[start..end].join("\n");
    let truncation = truncate_head(&selected, PI_MAX_LINES, PI_MAX_BYTES);
    let first = start + 1;
    let limit_text = format_size(PI_MAX_BYTES);

    if truncation.first_line_exceeds {
        return Ok(ToolOutcome::text(format!(
            "[Line {first} is {}, exceeds {limit_text} limit. Use bash: sed -n '{first}p' {shown} \
             | head -c {PI_MAX_BYTES}]",
            format_size(lines[start].len())
        )));
    }
    let mut output = truncation.content;
    if let Some(by) = truncation.truncated_by {
        let last = first + truncation.output_lines - 1;
        let next = last + 1;
        let cap = match by {
            TruncatedBy::Lines => String::new(),
            TruncatedBy::Bytes => format!(" ({limit_text} limit)"),
        };
        output.push_str(&format!(
            "\n\n[Showing lines {first}-{last} of {total}{cap}. Use offset={next} to continue.]"
        ));
    } else if limit.is_some() && end < total {
        output.push_str(&format!(
            "\n\n[{} more lines in file. Use offset={} to continue.]",
            total - end,
            end + 1
        ));
    }
    Ok(ToolOutcome::text(output))
}

pub(super) async fn write(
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
    Ok(ToolOutcome::changed(
        format!("Successfully wrote to {}", raw_path(arguments)),
        vec![relative_display(workspace, &path)],
    ))
}

/// The `edits` list, read as leniently as pi reads it: the list as a JSON
/// string, a single edit object, or `oldText`/`newText` at the top level.
fn edit_list(arguments: &Value) -> anyhow::Result<Vec<(String, String)>> {
    let mut entries: Vec<Value> = match arguments.get("edits") {
        Some(Value::Array(entries)) => entries.clone(),
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(entries)) => entries,
            Ok(entry @ Value::Object(_)) => vec![entry],
            _ => anyhow::bail!("Edit tool input is invalid. edits must be a list of replacements."),
        },
        Some(entry @ Value::Object(_)) => vec![entry.clone()],
        _ => Vec::new(),
    };
    if arguments.get("oldText").is_some() && arguments.get("newText").is_some() {
        entries.push(json!({
            "oldText": arguments["oldText"],
            "newText": arguments["newText"],
        }));
    }
    anyhow::ensure!(
        !entries.is_empty(),
        "Edit tool input is invalid. edits must contain at least one replacement."
    );
    entries
        .iter()
        .map(|entry| {
            let old = entry.get("oldText").and_then(Value::as_str);
            let new = entry.get("newText").and_then(Value::as_str);
            match (old, new) {
                (Some(old), Some(new)) => Ok((old.to_owned(), new.to_owned())),
                _ => anyhow::bail!(
                    "Edit tool input is invalid. Each edit needs string oldText and newText."
                ),
            }
        })
        .collect()
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// pi's fuzzy form: trailing whitespace, typographic quotes and dashes, and
/// unusual spaces no longer distinguish two texts. (pi also applies Unicode
/// NFKC, which is not done here.)
fn fuzzy_text(text: &str) -> String {
    text.split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .map(|character| match character {
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

/// Apply pi's edit rules to LF-normalized text. `shown` names the file in
/// errors.
fn apply_edits(content: &str, edits: &[(String, String)], shown: &str) -> anyhow::Result<String> {
    let single = edits.len() == 1;
    let edits: Vec<(String, String)> = edits
        .iter()
        .map(|(old, new)| (normalize_newlines(old), normalize_newlines(new)))
        .collect();
    for (index, (old, _)) in edits.iter().enumerate() {
        if old.is_empty() {
            if single {
                anyhow::bail!("oldText must not be empty in {shown}.");
            }
            anyhow::bail!("edits[{index}].oldText must not be empty in {shown}.");
        }
    }
    // Exact matching keeps the file byte-for-byte outside the edits. Only when
    // some edit needs it does everything move to the fuzzy form, as in pi.
    let fuzzy = edits.iter().any(|(old, _)| !content.contains(old.as_str()));
    let base = if fuzzy {
        fuzzy_text(content)
    } else {
        content.to_owned()
    };
    let mut matched: Vec<(usize, usize, usize, &str)> = Vec::new();
    for (index, (old, new)) in edits.iter().enumerate() {
        let needle = if fuzzy { fuzzy_text(old) } else { old.clone() };
        let Some(position) = base.find(&needle) else {
            if single {
                anyhow::bail!(
                    "Could not find the exact text in {shown}. The old text must match exactly \
                     including all whitespace and newlines."
                );
            }
            anyhow::bail!(
                "Could not find edits[{index}] in {shown}. The oldText must match exactly \
                 including all whitespace and newlines."
            );
        };
        let occurrences = base.matches(&needle).count();
        if occurrences > 1 {
            if single {
                anyhow::bail!(
                    "Found {occurrences} occurrences of the text in {shown}. The text must be \
                     unique. Please provide more context to make it unique."
                );
            }
            anyhow::bail!(
                "Found {occurrences} occurrences of edits[{index}] in {shown}. Each oldText must \
                 be unique. Please provide more context to make it unique."
            );
        }
        matched.push((position, needle.len(), index, new.as_str()));
    }
    matched.sort_by_key(|(position, ..)| *position);
    for pair in matched.windows(2) {
        let (first_start, first_length, first_index, _) = pair[0];
        let (second_start, _, second_index, _) = pair[1];
        anyhow::ensure!(
            first_start + first_length <= second_start,
            "edits[{first_index}] and edits[{second_index}] overlap in {shown}. Merge them into \
             one edit or target disjoint regions."
        );
    }
    let mut result = base.clone();
    for (position, length, _, new) in matched.iter().rev() {
        result.replace_range(*position..*position + *length, new);
    }
    if result == base {
        if single {
            anyhow::bail!(
                "No changes made to {shown}. The replacement produced identical content. This \
                 might indicate an issue with special characters or the text not existing as \
                 expected."
            );
        }
        anyhow::bail!("No changes made to {shown}. The replacements produced identical content.");
    }
    Ok(result)
}

pub(super) async fn edit(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = checked_path(context, plan, workspace, arguments, "path", true)?;
    let shown = raw_path(arguments);
    let edits = edit_list(arguments)?;
    let mut file =
        secure_open_read_write(&path).with_context(|| format!("Could not edit file: {shown}"))?;
    let bytes = read_bounded(file.try_clone()?, &path)?;
    let raw = String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("Could not edit file: {shown}. It is not UTF-8 text."))?;
    let (bom, body) = match raw.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", raw.as_str()),
    };
    // pi's rule: the file is CRLF when its first line ending is.
    let crlf = match (body.find("\r\n"), body.find('\n')) {
        (Some(crlf), Some(lf)) => crlf < lf,
        _ => false,
    };
    let edited = apply_edits(&normalize_newlines(body), &edits, shown)?;
    let edited = if crlf {
        edited.replace('\n', "\r\n")
    } else {
        edited
    };
    file.seek(std::io::SeekFrom::Start(0))?;
    file.set_len(0)?;
    file.write_all(bom.as_bytes())?;
    file.write_all(edited.as_bytes())?;
    file.sync_all()?;
    Ok(ToolOutcome::changed(
        format!("Successfully replaced {} block(s) in {shown}.", edits.len()),
        vec![relative_display(workspace, &path)],
    ))
}

/// Translate a glob to an anchored regex. `*` and `?` stay inside one path
/// component, `**` crosses them, and `{a,b}` and `[...]` work as in a shell.
fn glob_regex(pattern: &str, ignore_case: bool) -> anyhow::Result<regex::Regex> {
    let characters: Vec<char> = pattern.chars().collect();
    let mut regex = String::from(if ignore_case { "(?i)^" } else { "^" });
    let mut braces = 0usize;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        match character {
            '*' if characters.get(index + 1) == Some(&'*') => {
                index += 1;
                if characters.get(index + 1) == Some(&'/') {
                    index += 1;
                    regex.push_str("(?:.*/)?");
                } else {
                    regex.push_str(".*");
                }
            }
            '*' => regex.push_str("[^/]*"),
            '?' => regex.push_str("[^/]"),
            '{' => {
                braces += 1;
                regex.push_str("(?:");
            }
            '}' if braces > 0 => {
                braces -= 1;
                regex.push(')');
            }
            ',' if braces > 0 => regex.push('|'),
            '[' => {
                let close = characters[index + 1..]
                    .iter()
                    .position(|candidate| *candidate == ']')
                    .map(|offset| index + 1 + offset);
                match close {
                    Some(close) if close > index + 1 => {
                        regex.push('[');
                        let mut inner = index + 1;
                        if characters[inner] == '!' {
                            regex.push('^');
                            inner += 1;
                        }
                        for candidate in &characters[inner..close] {
                            if matches!(candidate, '\\' | '[' | ']' | '^') {
                                regex.push('\\');
                            }
                            regex.push(*candidate);
                        }
                        regex.push(']');
                        index = close;
                    }
                    _ => regex.push_str("\\["),
                }
            }
            other => regex.push_str(&regex::escape(&other.to_string())),
        }
        index += 1;
    }
    for _ in 0..braces {
        regex.push(')');
    }
    regex.push('$');
    regex::Regex::new(&regex).with_context(|| format!("invalid glob pattern `{pattern}`"))
}

/// A glob as pi's `grep` and `find` read it: without a `/` it matches a file
/// name at any depth, with one it matches the path under the search directory.
struct PathGlob {
    regex: regex::Regex,
    full_path: bool,
}

impl PathGlob {
    fn new(pattern: &str, ignore_case: bool) -> anyhow::Result<Self> {
        let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
        Ok(Self {
            regex: glob_regex(pattern, ignore_case)?,
            full_path: pattern.contains('/'),
        })
    }

    fn matches(&self, relative: &str) -> bool {
        if self.full_path {
            self.regex.is_match(relative)
        } else {
            self.regex
                .is_match(relative.rsplit('/').next().unwrap_or(relative))
        }
    }
}

fn load_gitignore(directory: &Path) -> Option<Gitignore> {
    let mut file = secure_open_read(&directory.join(".gitignore")).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let mut builder = GitignoreBuilder::new(directory);
    for line in text.lines() {
        let _ = builder.add_line(None, line);
    }
    builder.build().ok()
}

/// Whether the nearest `.gitignore` with an opinion ignores `path`.
fn is_ignored(ignores: &[Gitignore], path: &Path, is_dir: bool) -> bool {
    for ignore in ignores.iter().rev() {
        let matched = ignore.matched(path, is_dir);
        if matched.is_ignore() {
            return true;
        }
        if matched.is_whitelist() {
            return false;
        }
    }
    false
}

/// Walk `root` in name order, calling `visit` with each entry's path, its
/// `/`-separated path under `root`, and whether it is a directory. `visit`
/// returns `false` to stop. Hidden entries are included, `.git` and whatever
/// `.gitignore` files exclude are not, and a symlink is never followed out of
/// the workspace: the walk uses the same pinned, no-symlink directory reads as
/// every other filesystem tool.
fn walk(
    root: &Path,
    workspace: Option<&Path>,
    mut visit: impl FnMut(&Path, &str, bool) -> bool,
) -> anyhow::Result<()> {
    let boundary = walk_boundary(root, workspace);
    // `.gitignore` files between the workspace root and the search root apply
    // too, as they do for a search started from a subdirectory of a checkout.
    let mut inherited: Vec<Gitignore> = Vec::new();
    if let Some(boundary) = boundary.as_deref() {
        let root_real = agent_policy::canonical_ancestor(root);
        let mut ancestors: Vec<&Path> = root_real
            .ancestors()
            .skip(1)
            .take_while(|ancestor| is_inside(ancestor, boundary))
            .collect();
        ancestors.reverse();
        inherited.extend(ancestors.into_iter().filter_map(load_gitignore));
    }

    fn descend(
        directory: &Path,
        relative: &str,
        depth: usize,
        boundary: Option<&Path>,
        ignores: &mut Vec<Gitignore>,
        visit: &mut dyn FnMut(&Path, &str, bool) -> bool,
    ) -> std::io::Result<bool> {
        let mut entries = secure_directory_entries(directory)?;
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        let pushed = load_gitignore(directory).map(|ignore| ignores.push(ignore));
        let mut keep_going = true;
        for (entry_name, metadata) in entries {
            let name = entry_name.to_string_lossy().to_string();
            let path = directory.join(&entry_name);
            let is_dir = metadata.is_dir();
            if name == ".git"
                || boundary.is_some_and(|root| !is_inside(&path, root))
                || is_ignored(ignores, &path, is_dir)
            {
                continue;
            }
            let child = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            if !visit(&path, &child, is_dir) {
                keep_going = false;
                break;
            }
            if is_dir && depth < MAX_WALK_DEPTH {
                // A directory that cannot be read mid-walk is skipped.
                match descend(&path, &child, depth + 1, boundary, ignores, visit) {
                    Ok(true) | Err(_) => {}
                    Ok(false) => {
                        keep_going = false;
                        break;
                    }
                }
            }
        }
        if pushed.is_some() {
            ignores.pop();
        }
        Ok(keep_going)
    }

    descend(root, "", 0, boundary.as_deref(), &mut inherited, &mut visit)
        .with_context(|| format!("cannot list {}", root.display()))?;
    Ok(())
}

fn notices(output: &mut String, notices: &[String]) {
    if !notices.is_empty() {
        output.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
}

fn is_directory(path: &Path, shown: &Path) -> anyhow::Result<bool> {
    let file = secure_open_read(path)
        .map_err(|_| anyhow::anyhow!("Path not found: {}", shown.display()))?;
    Ok(file.metadata()?.is_dir())
}

pub(super) async fn grep(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .context("`pattern` is required")?;
    let root = target_path(context, plan, workspace, arguments)?;
    let flag = |field: &str| arguments.get(field).and_then(Value::as_bool) == Some(true);
    let source = if flag("literal") {
        regex::escape(pattern)
    } else {
        pattern.to_owned()
    };
    let matcher = regex::RegexBuilder::new(&source)
        .case_insensitive(flag("ignoreCase"))
        .build()
        .map_err(|error| anyhow::anyhow!("invalid search pattern: {error}"))?;
    let glob = arguments
        .get("glob")
        .and_then(Value::as_str)
        .map(|glob| PathGlob::new(glob, false))
        .transpose()?;
    let context_lines = count_argument(arguments, "context").unwrap_or(0);
    let limit = count_argument(arguments, "limit")
        .unwrap_or(PI_GREP_DEFAULT_LIMIT)
        .max(1);

    let mut files: Vec<(PathBuf, String)> = Vec::new();
    if is_directory(&root, &root)? {
        walk(&root, workspace, |path, relative, is_dir| {
            if !is_dir && glob.as_ref().is_none_or(|glob| glob.matches(relative)) {
                files.push((path.to_path_buf(), relative.to_owned()));
            }
            true
        })?;
    } else {
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        files.push((root.clone(), name));
    }

    let mut lines: Vec<String> = Vec::new();
    let mut match_count = 0usize;
    let mut limit_reached = false;
    let mut lines_truncated = false;
    'files: for (path, relative) in files {
        let Ok(file) = secure_open_read(&path) else {
            continue;
        };
        if file.metadata().map_or(true, |metadata| !metadata.is_file()) {
            continue;
        }
        let Ok(bytes) = read_bounded(file, &path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue; // binary
        }
        let text = String::from_utf8_lossy(&bytes);
        let file_lines: Vec<&str> = text.split('\n').collect();
        let mut shown_through = 0usize; // 1-indexed last line already printed
        let mut trailing_until = 0usize;
        for (index, line) in file_lines.iter().enumerate() {
            let number = index + 1;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let is_match = matcher.is_match(line);
            if is_match && match_count >= limit {
                limit_reached = true;
                break 'files;
            }
            let mut push = |number: usize, text: &str, is_match: bool| {
                let text = text.strip_suffix('\r').unwrap_or(text);
                let shown: String = if text.chars().count() > PI_GREP_MAX_LINE_LENGTH {
                    lines_truncated = true;
                    let head: String = text.chars().take(PI_GREP_MAX_LINE_LENGTH).collect();
                    format!("{head}... [truncated]")
                } else {
                    text.to_owned()
                };
                lines.push(if is_match {
                    format!("{relative}:{number}: {shown}")
                } else {
                    format!("{relative}-{number}- {shown}")
                });
            };
            if is_match {
                let first = number.saturating_sub(context_lines).max(shown_through + 1);
                for before in first..number {
                    push(before, file_lines[before - 1], false);
                }
                push(number, line, true);
                match_count += 1;
                shown_through = number;
                trailing_until = number + context_lines;
            } else if number <= trailing_until && number > shown_through {
                // The last line of a file that ends in a newline is empty and
                // not a line of the file.
                if number == file_lines.len() && line.is_empty() {
                    continue;
                }
                push(number, line, false);
                shown_through = number;
            }
        }
    }
    if match_count == 0 {
        return Ok(ToolOutcome::text("No matches found"));
    }
    let truncation = truncate_head(&lines.join("\n"), usize::MAX, PI_MAX_BYTES);
    let mut output = truncation.content;
    let mut notes = Vec::new();
    if limit_reached {
        notes.push(format!(
            "{limit} matches limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
    }
    if truncation.truncated_by.is_some() {
        notes.push(format!("{} limit reached", format_size(PI_MAX_BYTES)));
    }
    if lines_truncated {
        notes.push(format!(
            "Some lines truncated to {PI_GREP_MAX_LINE_LENGTH} chars. Use read tool to see full \
             lines"
        ));
    }
    notices(&mut output, &notes);
    Ok(ToolOutcome::text(output))
}

pub(super) async fn find(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .context("`pattern` is required")?;
    let root = target_path(context, plan, workspace, arguments)?;
    anyhow::ensure!(
        is_directory(&root, &root)?,
        "Not a directory: {}",
        root.display()
    );
    let glob = PathGlob::new(
        pattern,
        arguments.get("ignoreCase").and_then(Value::as_bool) == Some(true),
    )?;
    let limit = count_argument(arguments, "limit")
        .unwrap_or(PI_FIND_DEFAULT_LIMIT)
        .max(1);
    let mut results: Vec<String> = Vec::new();
    let mut limit_reached = false;
    walk(&root, workspace, |_, relative, is_dir| {
        if glob.matches(relative) {
            if results.len() >= limit {
                limit_reached = true;
                return false;
            }
            results.push(if is_dir {
                format!("{relative}/")
            } else {
                relative.to_owned()
            });
        }
        true
    })?;
    if results.is_empty() {
        return Ok(ToolOutcome::text("No files found matching pattern"));
    }
    let truncation = truncate_head(&results.join("\n"), usize::MAX, PI_MAX_BYTES);
    let mut output = truncation.content;
    let mut notes = Vec::new();
    if limit_reached {
        notes.push(format!(
            "{limit} results limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
    }
    if truncation.truncated_by.is_some() {
        notes.push(format!("{} limit reached", format_size(PI_MAX_BYTES)));
    }
    notices(&mut output, &notes);
    Ok(ToolOutcome::text(output))
}

pub(super) async fn ls(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    workspace: Option<&Path>,
    arguments: &Value,
) -> anyhow::Result<ToolOutcome> {
    let path = target_path(context, plan, workspace, arguments)?;
    anyhow::ensure!(
        is_directory(&path, &path)?,
        "Not a directory: {}",
        path.display()
    );
    let limit = count_argument(arguments, "limit")
        .unwrap_or(PI_LS_DEFAULT_LIMIT)
        .max(1);
    let mut entries: Vec<String> = secure_directory_entries(&path)
        .with_context(|| format!("Cannot read directory: {}", path.display()))?
        .into_iter()
        .map(|(name, metadata)| {
            let name = name.to_string_lossy().to_string();
            if metadata.is_dir() {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    if entries.is_empty() {
        return Ok(ToolOutcome::text("(empty directory)"));
    }
    entries.sort_by_key(|name| name.to_lowercase());
    let limit_reached = entries.len() > limit;
    entries.truncate(limit);
    let truncation = truncate_head(&entries.join("\n"), usize::MAX, PI_MAX_BYTES);
    let mut output = truncation.content;
    let mut notes = Vec::new();
    if limit_reached {
        notes.push(format!(
            "{limit} entries limit reached. Use limit={} for more",
            limit * 2
        ));
    }
    if truncation.truncated_by.is_some() {
        notes.push(format!("{} limit reached", format_size(PI_MAX_BYTES)));
    }
    notices(&mut output, &notes);
    Ok(ToolOutcome::text(output))
}

/// `bash` when the host has it, else the platform shell `shell_run` uses.
fn bash_program() -> (&'static str, &'static str) {
    if cfg!(unix) {
        for candidate in ["/bin/bash", "/usr/bin/bash", "/usr/local/bin/bash"] {
            if Path::new(candidate).is_file() {
                return (candidate, "-c");
            }
        }
    }
    shell_program()
}

async fn read_merged<R>(
    mut pipe: R,
    collected: Arc<StdMutex<BoundedOutput>>,
    output: Option<mpsc::UnboundedSender<String>>,
    stream: Arc<StreamBudget>,
) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = vec![0_u8; 8 * 1024];
    loop {
        let count = pipe.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        collected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(&buffer[..count]);
        if let Some(sender) = &output
            && let Some(chunk) = stream.admit(String::from_utf8_lossy(&buffer[..count]).to_string())
        {
            let _ = sender.send(chunk);
        }
    }
}

/// The timeout a `bash` call asked for, kept within Brazier's own limit. A
/// value too large for a `Duration` (such as `1e20`) is the limit, not a panic.
fn bash_timeout(arguments: &Value) -> Duration {
    arguments
        .get("timeout")
        .and_then(Value::as_f64)
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .map(|seconds| Duration::try_from_secs_f64(seconds).unwrap_or(MAX_SHELL_TIMEOUT))
        .unwrap_or(DEFAULT_SHELL_TIMEOUT)
        .min(MAX_SHELL_TIMEOUT)
}

/// pi's result text for command output: the tail, with a notice naming where
/// the whole output was saved.
async fn bash_output(
    context: &BrokerContext<'_>,
    plan: &CallPlan,
    bytes: &[u8],
) -> anyhow::Result<String> {
    let text = String::from_utf8_lossy(bytes);
    let truncation = truncate_tail(&text, PI_MAX_LINES, PI_MAX_BYTES);
    let Some(by) = truncation.truncated_by else {
        return Ok(if text.is_empty() {
            "(no output)".to_owned()
        } else {
            text.to_string()
        });
    };
    // The session scratch directory is the one place both the sandbox and the
    // daemon can reach, so the saved output is readable by a later command.
    let scratch = scratch_directory(context).await?;
    let name = format!("bash-output-{}.log", Uuid::new_v4());
    tokio::fs::write(scratch.join(&name), bytes).await?;
    let saved = if plan.environment == AgentEnvironment::Sandbox
        && context.broker.backend().kind() == SandboxBackendKind::Bubblewrap
    {
        format!("/tmp/brazier-scratch/{name}")
    } else {
        scratch.join(&name).display().to_string()
    };
    let total = truncation.total_lines;
    let first = total + 1 - truncation.output_lines;
    let limit_text = format_size(PI_MAX_BYTES);
    let notice = if truncation.last_line_partial {
        let line_bytes = text.split('\n').next_back().map_or(0, str::len);
        format!(
            "[Showing last {} of line {total} (line is {}). Full output: {saved}]",
            format_size(truncation.content.len()),
            format_size(line_bytes)
        )
    } else if by == TruncatedBy::Lines {
        format!("[Showing lines {first}-{total} of {total}. Full output: {saved}]")
    } else {
        format!(
            "[Showing lines {first}-{total} of {total} ({limit_text} limit). Full output: {saved}]"
        )
    };
    Ok(format!("{}\n\n{notice}", truncation.content))
}

pub(super) async fn bash(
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
    // pi has no default timeout. Brazier keeps its own, so an unattended run
    // cannot hang on a command that never exits.
    let timeout = bash_timeout(arguments);
    // `bash` always runs in the workspace: its schema has no `cwd`, so none is
    // read from the arguments.
    let (mut command, _) = build_command_with_shell(
        context,
        plan,
        workspace,
        &json!({}),
        command_line,
        bash_program(),
    )
    .await?;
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
    let collected = Arc::new(StdMutex::new(BoundedOutput::new(OUTPUT_KEEP_BYTES)));
    let stream = StreamBudget::new();
    let stdout_task = tokio::spawn(read_merged(
        stdout,
        collected.clone(),
        output.cloned(),
        stream.clone(),
    ));
    let stderr_task = tokio::spawn(read_merged(
        stderr,
        collected.clone(),
        output.cloned(),
        stream,
    ));
    running.readers = vec![stdout_task.abort_handle(), stderr_task.abort_handle()];
    let child = &mut running.child;
    let snapshot = || {
        collected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .to_bytes()
    };
    let failed = |output: String, exit_code: Option<i32>| ToolOutcome {
        output,
        is_error: true,
        exit_code,
        changed_paths: Vec::new(),
        images: Vec::new(),
    };
    let timed_out = |body: String| {
        let seconds = timeout.as_secs_f64();
        let message = format!("Command timed out after {seconds} seconds");
        if body == "(no output)" {
            message
        } else {
            format!("{body}\n\n{message}")
        }
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let status = match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(result) => result?,
        Err(_) => {
            kill_process_tree(child);
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            let body = bash_output(context, plan, &snapshot()).await?;
            return Ok(failed(timed_out(body), None));
        }
    };
    // The shell can exit while something it left behind still holds the
    // output pipes, so reading them falls under the same deadline.
    let stdout_abort = stdout_task.abort_handle();
    let stderr_abort = stderr_task.abort_handle();
    let drained =
        tokio::time::timeout_at(deadline, async { tokio::join!(stdout_task, stderr_task) }).await;
    if drained.is_err() {
        stdout_abort.abort();
        stderr_abort.abort();
        let body = bash_output(context, plan, &snapshot()).await?;
        return Ok(failed(timed_out(body), status.code()));
    }
    let body = bash_output(context, plan, &snapshot()).await?;
    let code = status.code();
    if code == Some(0) {
        return Ok(ToolOutcome {
            exit_code: code,
            ..ToolOutcome::text(body)
        });
    }
    let ending = match code {
        Some(code) => format!("Command exited with code {code}"),
        None => "Command was killed by a signal".to_owned(),
    };
    Ok(failed(format!("{body}\n\n{ending}"), code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_bash_timeout_is_clamped_rather_than_a_panic() {
        assert_eq!(bash_timeout(&json!({"timeout": 1e20})), MAX_SHELL_TIMEOUT);
        assert_eq!(bash_timeout(&json!({"timeout": 5})), Duration::from_secs(5));
        assert_eq!(
            bash_timeout(&json!({})),
            DEFAULT_SHELL_TIMEOUT.min(MAX_SHELL_TIMEOUT)
        );
    }

    #[test]
    fn format_size_matches_pi() {
        assert_eq!(format_size(512), "512B");
        assert_eq!(format_size(50 * 1024), "50.0KB");
        assert_eq!(format_size(3 * 1024 * 1024 / 2), "1.5MB");
    }

    #[test]
    fn truncate_head_keeps_whole_lines_within_both_limits() {
        let text = (1..=10)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let by_lines = truncate_head(&text, 3, 1024);
        assert_eq!(by_lines.content, "line 1\nline 2\nline 3");
        assert_eq!(by_lines.truncated_by, Some(TruncatedBy::Lines));
        assert_eq!((by_lines.total_lines, by_lines.output_lines), (10, 3));

        let by_bytes = truncate_head(&text, 100, 15);
        assert_eq!(by_bytes.content, "line 1\nline 2");
        assert_eq!(by_bytes.truncated_by, Some(TruncatedBy::Bytes));

        let whole = truncate_head(&text, 100, 1024);
        assert_eq!(whole.truncated_by, None);
        assert_eq!(whole.content, text);

        assert!(truncate_head("abcdefgh\nx", 10, 4).first_line_exceeds);
    }

    #[test]
    fn truncate_tail_keeps_the_end() {
        let text = (1..=10)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tail = truncate_tail(&text, 2, 1024);
        assert_eq!(tail.content, "line 9\nline 10");
        assert_eq!(tail.output_lines, 2);

        let partial = truncate_tail("short\nabcdefghij", 10, 4);
        assert!(partial.last_line_partial);
        assert_eq!(partial.content, "ghij");
    }

    #[test]
    fn globs_follow_pi_semantics() {
        let name = PathGlob::new("*.ts", false).unwrap();
        assert!(name.matches("a.ts"));
        assert!(name.matches("src/deep/a.ts"));
        assert!(!name.matches("src/a.tsx"));

        let path = PathGlob::new("src/**/*.ts", false).unwrap();
        assert!(path.matches("src/a.ts"));
        assert!(path.matches("src/deep/er/a.ts"));
        assert!(!path.matches("lib/a.ts"));
        assert!(
            !PathGlob::new("src/*.ts", false)
                .unwrap()
                .matches("src/deep/a.ts")
        );

        let braces = PathGlob::new("*.{rs,toml}", false).unwrap();
        assert!(braces.matches("Cargo.toml"));
        assert!(braces.matches("src/lib.rs"));
        assert!(!braces.matches("a.md"));

        assert!(PathGlob::new("README*", true).unwrap().matches("readme.md"));
        assert!(PathGlob::new("a.b", false).unwrap().matches("a.b"));
        assert!(!PathGlob::new("a.b", false).unwrap().matches("axb"));
    }

    #[test]
    fn edits_apply_against_the_original_text() {
        let edits = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(old, new)| ((*old).to_owned(), (*new).to_owned()))
                .collect()
        };
        let content = "alpha\nbeta\ngamma\n";
        assert_eq!(
            apply_edits(
                content,
                &edits(&[("gamma", "GAMMA"), ("alpha", "beta2")]),
                "f"
            )
            .unwrap(),
            "beta2\nbeta\nGAMMA\n"
        );
        let duplicate = apply_edits("x\nx\n", &edits(&[("x", "y")]), "f").unwrap_err();
        assert!(
            duplicate
                .to_string()
                .starts_with("Found 2 occurrences of the text in f.")
        );
        let missing = apply_edits(content, &edits(&[("delta", "y")]), "f").unwrap_err();
        assert!(
            missing
                .to_string()
                .starts_with("Could not find the exact text in f.")
        );
        let overlap = apply_edits(
            content,
            &edits(&[("alpha\nbeta", "a"), ("beta\ngamma", "b")]),
            "f",
        )
        .unwrap_err();
        assert!(overlap.to_string().contains("overlap in f"));
        let unchanged = apply_edits(content, &edits(&[("beta", "beta")]), "f").unwrap_err();
        assert!(unchanged.to_string().starts_with("No changes made to f."));
        // Typographic quotes and trailing spaces in the file do not defeat a match.
        assert_eq!(
            apply_edits(
                "say \u{201c}hi\u{201d}  \nend\n",
                &edits(&[("say \"hi\"\n", "bye\n")]),
                "f"
            )
            .unwrap(),
            "bye\nend\n"
        );
    }

    #[test]
    fn edit_arguments_are_read_leniently() {
        let list = edit_list(&json!({ "edits": [{ "oldText": "a", "newText": "b" }] })).unwrap();
        assert_eq!(list, vec![("a".to_owned(), "b".to_owned())]);
        let stringified =
            edit_list(&json!({ "edits": "[{\"oldText\":\"a\",\"newText\":\"b\"}]" })).unwrap();
        assert_eq!(stringified, list);
        let top_level = edit_list(&json!({ "oldText": "a", "newText": "b" })).unwrap();
        assert_eq!(top_level, list);
        assert!(edit_list(&json!({ "edits": [] })).is_err());
    }
}
