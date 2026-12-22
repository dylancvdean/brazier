//! Skills: folders with a `SKILL.md` whose instructions the agent loads when a
//! task calls for them. Only names and descriptions sit in the prompt.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use serde::Serialize;

pub const TOOL_NAME: &str = "skill";
const FILE: &str = "SKILL.md";
/// Skill folders shared with other coding agents, under the home directory and
/// under a workspace.
const SHARED: &[&str] = &[".agents/skills", ".claude/skills", ".codex/skills"];
const MAX_BYTES: u64 = 64 * 1024;
const MAX_DESCRIPTION_CHARS: usize = 1024;
/// Room for skills in the prompt; small local models have little to spare.
const MAX_LISTED_CHARS: usize = 300;
const MAX_LIST_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skill {
    /// The name, which identifies the skill everywhere.
    pub id: String,
    pub description: String,
    pub path: PathBuf,
    /// Made in Brazier, so Brazier may edit or remove it.
    pub managed: bool,
    pub enabled: bool,
}

pub fn managed_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("skills")
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Splits `SKILL.md` into its front matter lines and its instructions.
fn split(text: &str) -> (Vec<&str>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut offset = 0;
    let mut lines = Vec::new();
    for (index, line) in text.split_inclusive('\n').enumerate() {
        offset += line.len();
        match (index, line.trim_end()) {
            (0, "---") => {}
            (0, _) => break,
            (_, "---") => return (lines, text[offset..].trim_start_matches(['\r', '\n'])),
            (_, line) => lines.push(line),
        }
    }
    (Vec::new(), text)
}

/// Whether a front matter line starts a new top-level key.
fn is_key(line: &str) -> bool {
    !line.starts_with([' ', '\t', '#', '-']) && line.contains(':')
}

/// A top-level text value: plain, quoted, or folded over indented lines.
fn field(lines: &[&str], key: &str) -> Option<String> {
    let at = lines
        .iter()
        .position(|line| is_key(line) && line.split(':').next() == Some(key))?;
    let first = lines[at].split_once(':')?.1.trim();
    let mut parts = Vec::new();
    if !matches!(first, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
        parts.push(first);
    }
    parts.extend(
        lines[at + 1..]
            .iter()
            .take_while(|line| line.is_empty() || line.starts_with([' ', '\t']))
            .map(|line| line.trim())
            .filter(|line| !line.is_empty()),
    );
    let value = parts.join(" ");
    let quoted = |quote: char| {
        value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
    };
    let value = if let Some(inner) = quoted('"') {
        serde_json::from_str(&value).unwrap_or_else(|_| inner.to_owned())
    } else if let Some(inner) = quoted('\'') {
        inner.replace("''", "'")
    } else {
        value
    };
    (!value.trim().is_empty()).then(|| value.trim().to_owned())
}

fn read(path: &Path) -> anyhow::Result<String> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("read {}", path.display()))?
        .len();
    ensure!(
        size <= MAX_BYTES,
        "{} is larger than {} KiB",
        path.display(),
        MAX_BYTES / 1024
    );
    Ok(String::from_utf8_lossy(&std::fs::read(path)?).into_owned())
}

fn scan(root: &Path, inside: Option<&Path>, managed: bool, found: &mut Vec<Skill>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    folders.sort();
    for path in folders {
        let folder = path.file_name().unwrap_or_default().to_string_lossy();
        let file = path.join(FILE);
        if folder.starts_with('.') || !file.is_file() {
            continue;
        }
        // A repository must not point the agent at files outside itself.
        if let Some(inside) = inside
            && !std::fs::canonicalize(&file).is_ok_and(|real| real.starts_with(inside))
        {
            continue;
        }
        let Ok(text) = read(&file) else { continue };
        let (lines, _) = split(&text);
        let id = field(&lines, "name")
            .filter(|name| !managed && valid_name(name))
            .unwrap_or_else(|| folder.into_owned());
        if !valid_name(&id) || found.iter().any(|skill| skill.id == id) {
            continue;
        }
        found.push(Skill {
            id,
            description: field(&lines, "description").unwrap_or_default(),
            path,
            managed,
            enabled: true,
        });
    }
}

fn disabled_path(data_dir: &Path) -> PathBuf {
    managed_dir(data_dir).join("disabled.json")
}

fn disabled(data_dir: &Path) -> BTreeSet<String> {
    std::fs::read(disabled_path(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Every skill on this host, the workspace's own first. The first of two with
/// the same name wins.
pub fn all(data_dir: &Path, workspace: Option<&Path>) -> Vec<Skill> {
    all_in(
        data_dir,
        crate::agent_sandbox::home_directory().as_deref(),
        workspace,
    )
}

fn all_in(data_dir: &Path, home: Option<&Path>, workspace: Option<&Path>) -> Vec<Skill> {
    let mut found = Vec::new();
    if let Some(root) = workspace.and_then(|path| std::fs::canonicalize(path).ok()) {
        for folder in SHARED {
            scan(&root.join(folder), Some(&root), false, &mut found);
        }
    }
    scan(&managed_dir(data_dir), None, true, &mut found);
    for folder in home
        .into_iter()
        .flat_map(|home| SHARED.iter().map(move |folder| home.join(folder)))
    {
        scan(&folder, None, false, &mut found);
    }
    let disabled = disabled(data_dir);
    for skill in &mut found {
        skill.enabled = !disabled.contains(&skill.id);
    }
    found
}

/// Skills an agent in this workspace may load.
pub fn enabled(data_dir: &Path, workspace: Option<&Path>) -> Vec<Skill> {
    let mut skills = all(data_dir, workspace);
    skills.retain(|skill| skill.enabled);
    skills
}

/// The prompt's list of skills, cut to what a small context can afford.
pub fn prompt_section(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut list = String::new();
    for (index, skill) in skills.iter().enumerate() {
        let mut description: String = skill.description.chars().take(MAX_LISTED_CHARS).collect();
        if description.len() < skill.description.len() {
            description.push('…');
        }
        let line = format!("- {}: {description}\n", skill.id);
        if list.len() + line.len() > MAX_LIST_BYTES {
            list.push_str(&format!("({} more not shown)\n", skills.len() - index));
            break;
        }
        list.push_str(&line);
    }
    format!(
        "<skills>\nSkills hold instructions for particular tasks. When one matches the task, or \
         the user names it, load it with the skill tool before you start.\n{list}</skills>\n\n"
    )
}

/// What the `skill` tool returns: the instructions, or one of the skill's files.
pub fn load(skills: &[Skill], name: &str, file: Option<&str>) -> anyhow::Result<String> {
    let skill = skills
        .iter()
        .find(|skill| skill.id == name)
        .with_context(|| {
            let names: Vec<_> = skills.iter().map(|skill| skill.id.as_str()).collect();
            format!("no skill named `{name}`. Available: {}", names.join(", "))
        })?;
    let root = std::fs::canonicalize(&skill.path)?;
    if let Some(file) = file.filter(|file| !file.trim().is_empty()) {
        let path = std::fs::canonicalize(root.join(file))
            .with_context(|| format!("skill `{name}` has no file `{file}`"))?;
        ensure!(
            path.starts_with(&root) && path.is_file(),
            "`{file}` is not a file in skill `{name}`"
        );
        return read(&path);
    }
    let text = read(&root.join(FILE))?;
    let mut files = Vec::new();
    list_files(&root, &root, &mut files);
    let files = if files.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nOther files, readable with the skill tool's `file`:\n{}",
            files.join("\n")
        )
    };
    Ok(format!(
        "Skill folder: {}\n\n{}{files}",
        skill.path.display(),
        split(&text).1.trim()
    ))
}

fn list_files(root: &Path, folder: &Path, files: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if files.len() >= 50 {
            return;
        }
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') || path == root.join(FILE) {
            continue;
        }
        // Not through links, which could loop.
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => list_files(root, &path, files),
            Ok(kind) if kind.is_file() => {
                let path = path.strip_prefix(root).unwrap_or(&path);
                files.push(path.to_string_lossy().replace('\\', "/"));
            }
            _ => {}
        }
    }
}

pub fn instructions(skill: &Skill) -> anyhow::Result<String> {
    Ok(split(&read(&skill.path.join(FILE))?).1.to_owned())
}

/// Creates or rewrites a skill in Brazier's own folder. Front matter Brazier
/// does not know is kept.
pub fn save(
    data_dir: &Path,
    name: &str,
    description: &str,
    instructions: &str,
) -> anyhow::Result<()> {
    ensure!(
        valid_name(name),
        "A skill name may use up to 64 letters, digits, dots, - and _, and starts with a letter or digit."
    );
    let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(
        !description.is_empty() && description.chars().count() <= MAX_DESCRIPTION_CHARS,
        "Describe when to use the skill in up to {MAX_DESCRIPTION_CHARS} characters."
    );
    ensure!(
        !instructions.trim().is_empty(),
        "Write the skill's instructions."
    );
    let folder = managed_dir(data_dir).join(name);
    let file = folder.join(FILE);
    let previous = read(&file).unwrap_or_default();
    let mut kept = String::new();
    let mut skipping = false;
    for line in split(&previous).0 {
        if is_key(line) {
            skipping = matches!(line.split(':').next(), Some("name" | "description"));
        }
        if !skipping {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    let text = format!(
        "---\nname: {name}\ndescription: {}\n{kept}---\n\n{}\n",
        serde_json::to_string(&description)?,
        instructions.trim()
    );
    ensure!(
        text.len() as u64 <= MAX_BYTES,
        "A skill can be up to {} KiB. Move details into separate files.",
        MAX_BYTES / 1024
    );
    std::fs::create_dir_all(&folder)?;
    let draft = folder.join(".SKILL.md.tmp");
    std::fs::write(&draft, text)?;
    std::fs::rename(&draft, &file)?;
    Ok(())
}

pub fn set_enabled(data_dir: &Path, name: &str, enabled: bool) -> anyhow::Result<()> {
    let mut names = disabled(data_dir);
    let changed = if enabled {
        names.remove(name)
    } else {
        names.insert(name.to_owned())
    };
    if changed {
        std::fs::create_dir_all(managed_dir(data_dir))?;
        let path = disabled_path(data_dir);
        let draft = path.with_extension("json.tmp");
        std::fs::write(&draft, serde_json::to_vec(&names)?)?;
        std::fs::rename(&draft, &path)?;
    }
    Ok(())
}

/// Removes a skill made in Brazier, with its files.
pub fn remove(data_dir: &Path, name: &str) -> anyhow::Result<()> {
    ensure!(valid_name(name), "invalid skill name");
    let folder = managed_dir(data_dir).join(name);
    // A link is someone else's folder: drop the link, not what it points to.
    if std::fs::symlink_metadata(&folder)?.is_symlink() {
        std::fs::remove_file(&folder)?;
    } else {
        std::fs::remove_dir_all(&folder)?;
    }
    set_enabled(data_dir, name, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, folder: &str, text: &str) {
        let folder = root.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(FILE), text).unwrap();
    }

    #[test]
    fn front_matter_text_is_read_in_every_common_form() {
        for (text, expected) in [
            ("description: Plain: text", "Plain: text"),
            ("description: \"Quoted \\\"text\\\"\"", "Quoted \"text\""),
            ("description: 'It''s'", "It's"),
            (
                "description: >-\n  Folded\n  text\nlicense: MIT",
                "Folded text",
            ),
        ] {
            let text = format!("---\nname: x\n{text}\n---\n\nBody");
            let (lines, body) = split(&text);
            assert_eq!(field(&lines, "description").as_deref(), Some(expected));
            assert_eq!(body, "Body");
        }
        assert_eq!(split("# No front matter"), (vec![], "# No front matter"));
    }

    #[test]
    fn skills_are_found_ranked_loaded_and_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let (data, home, workspace) = (
            dir.path().join("data"),
            dir.path().join("home"),
            dir.path().join("work"),
        );
        let skill = |name, description| {
            format!("---\nname: {name}\ndescription: {description}\n---\nDo {description}.")
        };
        write(&home.join(".codex/skills"), "pdf", &skill("pdf", "home"));
        write(&home.join(".claude/skills"), "a", &skill("notes", "notes"));
        write(&home.join(".codex/skills/.system"), "x", &skill("x", "x"));
        write(
            &workspace.join(".agents/skills"),
            "pdf",
            &skill("pdf", "work"),
        );
        save(&data, "mine", "my own", "Do it.").unwrap();
        let names = |workspace| {
            all_in(&data, Some(&home), workspace)
                .into_iter()
                .map(|skill| (skill.id, skill.description))
                .collect::<Vec<_>>()
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            names(None),
            [
                pair("mine", "my own"),
                pair("notes", "notes"),
                pair("pdf", "home")
            ]
        );
        assert_eq!(names(Some(&workspace))[0], pair("pdf", "work"));

        std::fs::write(home.join(".codex/skills/pdf/extra.md"), "More").unwrap();
        std::fs::write(home.join("secret"), "no").unwrap();
        let skills = all_in(&data, Some(&home), None);
        let text = load(&skills, "pdf", None).unwrap();
        assert!(text.contains("Do home.") && text.ends_with("extra.md"));
        assert_eq!(load(&skills, "pdf", Some("extra.md")).unwrap(), "More");
        assert!(load(&skills, "pdf", Some("../../../secret")).is_err());
        assert!(
            load(&skills, "nope", None)
                .unwrap_err()
                .to_string()
                .contains("mine")
        );

        set_enabled(&data, "pdf", false).unwrap();
        let skills = all_in(&data, Some(&home), None);
        assert!(
            !skills
                .iter()
                .find(|skill| skill.id == "pdf")
                .unwrap()
                .enabled
        );
    }

    #[test]
    fn editing_keeps_unknown_front_matter_and_removal_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let folder = managed_dir(dir.path());
        write(
            &folder,
            "mine",
            "---\nname: mine\ndescription: >\n  old\n  text\nlicense: MIT\n---\nOld",
        );
        save(dir.path(), "mine", "new \"text\"", "New").unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join("mine/SKILL.md")).unwrap(),
            "---\nname: mine\ndescription: \"new \\\"text\\\"\"\nlicense: MIT\n---\n\nNew\n"
        );
        assert!(save(dir.path(), "../out", "x", "x").is_err());
        assert!(save(dir.path(), "empty", " ", "x").is_err());
        set_enabled(dir.path(), "mine", false).unwrap();
        remove(dir.path(), "mine").unwrap();
        assert!(!folder.join("mine").exists() && disabled(dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_workspace_skill_cannot_link_outside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "elsewhere", "---\ndescription: x\n---\nx");
        let skills = dir.path().join("work/.agents/skills");
        std::fs::create_dir_all(&skills).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), skills.join("leak")).unwrap();
        assert!(all_in(dir.path(), None, Some(&dir.path().join("work"))).is_empty());
    }

    #[test]
    fn the_prompt_list_stays_small() {
        let skills: Vec<_> = (0..100)
            .map(|n| Skill {
                id: format!("s{n}"),
                description: "é".repeat(500),
                path: PathBuf::new(),
                managed: false,
                enabled: true,
            })
            .collect();
        let section = prompt_section(&skills);
        assert!(section.len() < MAX_LIST_BYTES + 500 && section.contains("more not shown"));
        assert_eq!(prompt_section(&[]), "");
    }
}
