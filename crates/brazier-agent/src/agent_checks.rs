//! Quick syntax checks on files an agent just wrote. Nothing here runs the
//! project's code: each checker only parses the text it is given.

use std::{path::Path, process::Stdio, time::Duration};

use tokio::io::AsyncWriteExt;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_REPORT_CHARS: usize = 1500;

const PYTHON: &str = "import ast,sys; ast.parse(sys.stdin.buffer.read(), sys.argv[1])";

/// The program that parses this kind of file from its input.
fn checker(extension: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match extension {
        "py" => ("python3", &["-I", "-c", PYTHON, "file.py"]),
        "rs" => ("rustfmt", &["--edition", "2024", "--emit", "stdout"]),
        "go" => ("gofmt", &["-e"]),
        "mjs" => ("node", &["--input-type=module", "--check", "-"]),
        "cjs" => ("node", &["--input-type=commonjs", "--check", "-"]),
        "sh" | "bash" => ("bash", &["-n"]),
        _ => return None,
    })
}

fn json_problem(path: &Path, text: &str) -> Option<String> {
    let error = serde_json::from_str::<serde::de::IgnoredAny>(text).err()?;
    // Several tools read JSON that allows comments and trailing commas.
    let name = path.file_name()?.to_string_lossy();
    let relaxed = name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || path
            .parent()
            .is_some_and(|parent| parent.ends_with(".vscode"))
        || text
            .lines()
            .any(|line| line.trim_start().starts_with("//") || line.contains("/*"));
    (!relaxed).then(|| error.to_string())
}

/// macOS answers for developer tools that are not installed with a dialog
/// offering to install them.
fn is_placeholder(program: &Path) -> bool {
    cfg!(target_os = "macos")
        && program.starts_with("/usr/bin")
        && !Path::new("/Library/Developer/CommandLineTools").is_dir()
        && !Path::new("/Applications/Xcode.app").is_dir()
}

/// Why `path` does not parse, or `None` when it does or nothing here can tell.
pub(crate) async fn syntax_problem(
    path: &Path,
    find: impl Fn(&str) -> Option<std::path::PathBuf>,
) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if extension != "json" && checker(&extension).is_none() {
        return None;
    }
    let size = tokio::fs::metadata(path).await.ok()?;
    if !size.is_file() || size.len() > MAX_FILE_BYTES as u64 {
        return None;
    }
    let text = tokio::fs::read_to_string(path).await.ok()?;
    if text.trim().is_empty() {
        return None;
    }
    if extension == "json" {
        return json_problem(path, &text);
    }
    let (program, args) = checker(&extension)?;
    let program = find(program).filter(|found| !is_placeholder(found))?;
    let mut child = brazier_runtime::runtime_process::command(program)
        .args(args)
        // Away from the workspace, whose files must not configure the checker.
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let output = tokio::time::timeout(TIMEOUT, async {
        // A checker may stop reading at the first error.
        let write = async {
            let _ = stdin.write_all(text.as_bytes()).await;
            drop(stdin);
        };
        tokio::join!(write, child.wait_with_output()).1
    })
    .await
    .ok()?
    .ok()?;
    let report = String::from_utf8_lossy(&output.stderr);
    let report = report.trim();
    if output.status.success() || report.is_empty() || !is_syntax_report(&extension, report) {
        return None;
    }
    let mut short: String = report.chars().take(MAX_REPORT_CHARS).collect();
    if short.len() < report.len() {
        short.push('…');
    }
    Some(short)
}

/// A checker can also fail for reasons of its own, such as a missing toolchain.
fn is_syntax_report(extension: &str, report: &str) -> bool {
    match extension {
        "py" => report.contains("SyntaxError") || report.contains("IndentationError"),
        "rs" => report.contains("<stdin>:"),
        "go" => report.contains("<standard input>:"),
        "mjs" | "cjs" => report.contains("SyntaxError"),
        _ => report.contains("line "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn broken_files_are_reported_and_sound_ones_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let find = |program: &str| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|folder| folder.join(program))
                .find(|path| path.is_file())
        };
        for (name, sound, broken) in [
            ("a.json", "{\"a\": 1}", "{\"a\": 1,}"),
            ("a.py", "x = 1\n", "def f(:\n"),
            ("a.rs", "mod other;\nfn  main() {}\n", "fn main() {\n"),
            ("a.go", "package a\n", "package a\nfunc {\n"),
            ("a.mjs", "export const a = 1;\n", "export const = 1;\n"),
            ("a.sh", "echo hi\n", "if true; then\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, sound).unwrap();
            assert_eq!(syntax_problem(&path, find).await, None, "{name}");
            let extension = path.extension().unwrap().to_str().unwrap();
            if checker(extension).is_some_and(|(program, _)| find(program).is_none()) {
                continue;
            }
            std::fs::write(&path, broken).unwrap();
            assert!(syntax_problem(&path, find).await.is_some(), "{name}");
        }
        let config = dir.path().join("tsconfig.json");
        std::fs::write(&config, "{\"a\": 1,}").unwrap();
        assert_eq!(syntax_problem(&config, find).await, None);
        assert_eq!(
            syntax_problem(&dir.path().join("missing.py"), find).await,
            None
        );
    }
}
