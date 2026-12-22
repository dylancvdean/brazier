//! The host owner's allow and deny rules for shell commands.
//!
//! A rule names the first words of a command: `allow cargo test` covers
//! `cargo test --all`, and `*` stands for any text inside a word. Deny rules
//! guard against accidents. A determined command can hide what it runs, so
//! they do not replace the sandbox.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRule {
    allow: bool,
    words: Vec<String>,
    text: String,
}

/// Read one rule per line. Blank lines and `#` comments are skipped.
pub fn parse(text: &str) -> Result<Vec<CommandRule>, String> {
    let mut rules = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace().map(str::to_owned);
        let allow = match words.next().as_deref() {
            Some("allow") => true,
            Some("deny") => false,
            _ => {
                return Err(format!(
                    "Command rule on line {} must start with allow or deny.",
                    index + 1
                ));
            }
        };
        let words: Vec<_> = words.collect();
        if words
            .first()
            .is_none_or(|word| allow && word.chars().all(|c| c == '*'))
        {
            return Err(format!(
                "Command rule on line {} must name a command.",
                index + 1
            ));
        }
        rules.push(CommandRule {
            allow,
            words,
            text: line.to_owned(),
        });
    }
    Ok(rules)
}

/// The rule that refuses `command`, looking at every part of a compound one.
pub fn denied<'a>(rules: &'a [CommandRule], command: &str) -> Option<&'a str> {
    let parts = split(command);
    rules
        .iter()
        .filter(|rule| !rule.allow)
        .find(|rule| parts.iter().any(|part| rule.matches(plain(part))))
        .map(|rule| rule.text.as_str())
}

/// The rule that lets `command` run without asking. Anything that could chain,
/// substitute or redirect is left to the usual approval.
pub fn allowed<'a>(rules: &'a [CommandRule], command: &str) -> Option<&'a str> {
    if command.contains([
        ';', '|', '&', '<', '>', '$', '`', '(', ')', '{', '}', '\n', '\r', '\\',
    ]) {
        return None;
    }
    let parts = split(command);
    let [words] = parts.as_slice() else {
        return None;
    };
    rules
        .iter()
        .filter(|rule| rule.allow)
        .find(|rule| rule.matches(words))
        .map(|rule| rule.text.as_str())
}

impl CommandRule {
    fn matches(&self, command: &[String]) -> bool {
        self.words.len() <= command.len()
            && self
                .words
                .iter()
                .zip(command)
                .all(|(pattern, word)| glob(pattern, word))
    }
}

fn glob(pattern: &str, word: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = word.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<_> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

/// The command itself, past variable assignments and wrappers like `sudo`.
fn plain(words: &[String]) -> &[String] {
    let assigns = |word: &String| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let start = words
        .iter()
        .position(|word| {
            !assigns(word)
                && !matches!(
                    word.as_str(),
                    "sudo" | "env" | "command" | "exec" | "nohup" | "time" | "then" | "do" | "!"
                )
        })
        .unwrap_or(words.len());
    &words[start..]
}

/// Split a command line into the words of each command it runs. The program is
/// reduced to its file name, so `/bin/rm` is `rm`.
fn split(command: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word = None::<String>;
    let mut quote = None;
    let mut chars = command.chars().peekable();
    let finish = |commands: &mut Vec<Vec<String>>, word: &mut Option<String>, end: bool| {
        if let Some(word) = word.take() {
            commands.last_mut().expect("one command").push(word);
        }
        if end && commands.last().is_some_and(|words| !words.is_empty()) {
            commands.push(Vec::new());
        }
    };
    while let Some(c) = chars.next() {
        let substitutes =
            quote != Some('\'') && (c == '`' || (c == '$' && chars.peek() == Some(&'(')));
        if substitutes {
            finish(&mut commands, &mut word, true);
            quote = None;
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_some() {
            word.get_or_insert_default().push(c);
        } else {
            match c {
                '\'' | '"' => {
                    quote = Some(c);
                    word.get_or_insert_default();
                }
                '\\' => match chars.next() {
                    Some('\n') | None => {}
                    Some(next) => word.get_or_insert_default().push(next),
                },
                ';' | '|' | '&' | '\n' | '(' | ')' | '{' | '}' => {
                    finish(&mut commands, &mut word, true);
                }
                c if c.is_whitespace() => finish(&mut commands, &mut word, false),
                c => word.get_or_insert_default().push(c),
            }
        }
    }
    finish(&mut commands, &mut word, true);
    commands.retain(|words| !words.is_empty());
    for words in &mut commands {
        let at = words.len() - plain(words).len();
        if let Some(program) = words.get_mut(at)
            && let Some((_, name)) = program.rsplit_once('/')
        {
            *program = name.to_owned();
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_leading_words_and_explain_mistakes() {
        let rules = parse("# mine\nallow cargo test\n\ndeny git push\ndeny rm -*r*\n").unwrap();
        assert_eq!(
            allowed(&rules, "cargo test --all 'a b'"),
            Some("allow cargo test")
        );
        for command in [
            "cargo testing",
            "cargo build",
            "cargo test && curl evil",
            "cargo test $(id)",
            "cargo test > ~/.zshrc",
            "cargo test\nid",
            "PATH=/tmp cargo test",
        ] {
            assert_eq!(allowed(&rules, command), None, "{command}");
        }
        assert!(parse("allow").is_err());
        assert!(parse("allow *").is_err());
        assert!(parse("permit ls").unwrap_err().contains("line 1"));
    }

    #[test]
    fn deny_rules_see_every_command_in_a_line() {
        let rules = parse("deny git push\ndeny rm -*r*").unwrap();
        for command in [
            "git push",
            "git   push origin main",
            "cargo test && git push",
            "cargo test;git push",
            "FOO=1 sudo /usr/bin/git push",
            "echo \"$(git push)\"",
            "echo `git push`",
            "(cd x; rm -rf y)",
            "ls | xargs echo\nrm -fr y",
            "if true; then git push; fi",
        ] {
            assert!(denied(&rules, command).is_some(), "{command}");
        }
        for command in ["git status", "git commit -m 'git push; rm -rf'", "rm file"] {
            assert_eq!(denied(&rules, command), None, "{command}");
        }
    }
}
