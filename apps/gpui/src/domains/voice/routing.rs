//! Spoken-turn routing, echo rejection, approval parsing, and PersonaPlex prompt
//! construction, matching Electron's VoiceMode and macOS BrazierKit/VoiceRouting.swift.
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceTarget {
    Chat,
    Agent,
    #[default]
    Neither,
}

impl VoiceTarget {
    pub const ALL: [Self; 3] = [Self::Chat, Self::Agent, Self::Neither];

    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Agent => "Agent",
            Self::Neither => "Neither",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Chat => "Your words go to the chat model and are saved in this conversation.",
            Self::Agent => {
                "Your words go to this conversation's agent task. Review held actions before approving."
            }
            Self::Neither => "Talk to the voice model directly. Nothing is saved.",
        }
    }

    pub fn needs_transcripts(self) -> bool {
        self != Self::Neither
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceRouting {
    #[default]
    Auto,
    Always,
    Explicit,
}

impl VoiceRouting {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Always, Self::Explicit];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Always => "Always",
            Self::Explicit => "When asked",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "Send substantive questions and work requests; keep quick banter with PersonaPlex.",
            Self::Always => "Send every recognized utterance to the selected destination.",
            Self::Explicit => "Only route utterances that ask for tools, lookup, files, or background work.",
        }
    }

    pub fn should_route(self, text: &str, task_active: bool) -> bool {
        let cleaned = normalize(text);
        if cleaned.is_empty() {
            return false;
        }
        if self == Self::Always {
            return true;
        }
        if is_lightweight(&cleaned) {
            return false;
        }
        if has_work_cue(&cleaned) {
            return true;
        }
        self == Self::Auto && (task_active || words(&cleaned).len() > 8)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AsrPreference {
    #[default]
    Auto,
    Whisper,
    Streaming,
}

impl AsrPreference {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Whisper, Self::Streaming];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Whisper => "Whisper",
            Self::Streaming => "Nemotron streaming",
        }
    }

    pub fn usable(self, avail: AsrAvailability) -> bool {
        match self {
            Self::Auto => avail.any(),
            Self::Whisper => avail.batch,
            Self::Streaming => avail.streaming,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AsrAvailability {
    pub batch: bool,
    pub streaming: bool,
}

impl AsrAvailability {
    pub fn any(self) -> bool {
        self.batch || self.streaming
    }

    pub fn from_capabilities(panel: &Value) -> Self {
        let interfaces = &panel["features"]["audio_interfaces"];
        Self {
            batch: interfaces["batch_asr"]["available"] == true,
            streaming: interfaces["streaming_asr"]["available"] == true,
        }
    }
}

pub fn resolve_asr_engine(pref: AsrPreference, avail: AsrAvailability) -> Option<&'static str> {
    match pref {
        AsrPreference::Auto => {
            if avail.streaming {
                Some("streaming-asr")
            } else if avail.batch {
                Some("whisper.cpp")
            } else {
                None
            }
        }
        AsrPreference::Streaming => avail.streaming.then_some("streaming-asr"),
        AsrPreference::Whisper => avail.batch.then_some("whisper.cpp"),
    }
}

pub fn asr_engine_label(engine: &str) -> &str {
    match engine {
        "whisper.cpp" => "Whisper",
        "streaming-asr" => "Nemotron streaming",
        other => other,
    }
}

pub fn is_echo(input: &str, output: &str) -> bool {
    let heard = words(input);
    let spoken = words(output);
    if heard.len() < 3 || spoken.is_empty() || heard.len() * 2 > spoken.len() * 3 {
        return false;
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in &spoken {
        *counts.entry(word.as_str()).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for word in &heard {
        if let Some(count) = counts.get_mut(word.as_str())
            && *count > 0
        {
            *count -= 1;
            overlap += 1;
        }
    }
    overlap * 5 >= heard.len() * 4
}

pub fn approval_decision(transcript: &str) -> Option<bool> {
    let cleaned = transcript
        .trim()
        .trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace())
        .to_lowercase();
    match cleaned.as_str() {
        "yes" | "yes approve" | "i approve" | "approve once" | "allow" | "allow once" => Some(true),
        "no" | "deny" | "refuse" | "do not approve" | "don't approve" => Some(false),
        _ => None,
    }
}

pub fn build_prompt(
    persona: &str,
    summary: Option<&str>,
    messages: &[Value],
    routes_to_background: bool,
) -> String {
    let trimmed = persona.trim();
    let prefix = if trimmed.is_empty() {
        "You are a helpful assistant."
    } else {
        trimmed
    };
    let rules = if routes_to_background {
        "Keep spoken replies brief and natural. When a request needs tools, files, or lookup, say briefly that you are checking rather than inventing tool results, file contents, or task progress. Never claim you saw background work or results you were not given. Stop speaking when interrupted."
    } else {
        "Keep spoken replies brief and natural. Do not invent tool results, file contents, or task progress. Stop speaking when interrupted."
    };
    let mut sections = vec![prefix.to_owned(), rules.to_owned()];
    if let Some(summary) = summary.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(summary.chars().take(600).collect());
    }
    let recent: Vec<String> = messages
        .iter()
        .filter(|m| {
            let role = m["role"].as_str().unwrap_or_default();
            let status = m["status"].as_str();
            (status.is_none() || status == Some("final")) && matches!(role, "user" | "assistant")
        })
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|m| {
            let content = m["content"].as_str()?.trim();
            if content.is_empty() {
                return None;
            }
            let speaker = if m["role"] == "user" { "User" } else { "You" };
            let snippet: String = content.chars().take(200).collect();
            Some(format!("{speaker}: {snippet}"))
        })
        .collect();
    if !recent.is_empty() {
        sections.push(recent.join("\n"));
    }
    sections.join("\n\n")
}

fn normalize(text: &str) -> String {
    text.trim()
        .trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace())
        .to_lowercase()
}

fn words(value: &str) -> Vec<String> {
    value
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_lightweight(cleaned: &str) -> bool {
    matches!(
        cleaned,
        "hi" | "hello"
            | "hey"
            | "hiya"
            | "yo"
            | "hi there"
            | "hello there"
            | "hey there"
            | "hiya there"
            | "yo there"
            | "thanks"
            | "thank you"
            | "cheers"
            | "appreciate it"
            | "ok"
            | "okay"
            | "cool"
            | "great"
            | "nice"
            | "perfect"
            | "awesome"
            | "sick"
            | "got it"
            | "sounds good"
            | "right"
            | "exactly"
            | "yes"
            | "yeah"
            | "yep"
            | "no"
            | "nope"
            | "maybe"
            | "sure"
            | "how are you"
            | "how's it going"
            | "what's up"
            | "tell me a joke"
    )
}

fn has_work_cue(cleaned: &str) -> bool {
    const SINGLE_WORD_CUES: &[&str] = &[
        "check",
        "search",
        "browse",
        "find",
        "verify",
        "inspect",
        "investigate",
        "research",
        "run",
        "execute",
        "build",
        "test",
        "debug",
        "fix",
        "implement",
        "change",
        "edit",
        "add",
        "remove",
        "delete",
        "create",
        "write",
        "read",
        "open",
        "show",
        "list",
        "summarize",
        "file",
        "folder",
        "directory",
        "repo",
        "repository",
        "code",
        "branch",
        "commit",
        "issue",
        "terminal",
        "command",
        "workspace",
        "latest",
        "current",
        "today",
        "news",
        "weather",
        "time",
    ];
    let tokens = words(cleaned);
    if tokens
        .iter()
        .any(|w| SINGLE_WORD_CUES.contains(&w.as_str()))
    {
        return true;
    }
    const PHRASE_CUES: &[&str] = &[
        "look up",
        "pull request",
        "test suite",
        "use agent",
        "use the agent",
        "use tool",
        "use the tool",
        "use terminal",
        "use the terminal",
    ];
    let joined = tokens.join(" ");
    PHRASE_CUES.iter().any(|phrase| joined.contains(phrase))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn routing_handles_lightweight_cues_and_long_turns() {
        assert!(!VoiceRouting::Auto.should_route("Hello!", false));
        assert!(!VoiceRouting::Auto.should_route("sounds good.", false));
        assert!(VoiceRouting::Always.should_route("Hello!", false));
        assert!(VoiceRouting::Explicit.should_route("Check the latest news", false));
        assert!(VoiceRouting::Explicit.should_route("Look up the pull request", false));
        assert!(!VoiceRouting::Explicit.should_route(
            "I was thinking we might walk around the park later this afternoon",
            false
        ));
        assert!(VoiceRouting::Auto.should_route(
            "I was thinking we might walk around the park later this afternoon",
            false
        ));
        assert!(VoiceRouting::Auto.should_route("What happened?", true));
    }

    #[test]
    fn echo_and_approval_detection_match_swift_behavior() {
        assert!(is_echo(
            "I am checking that for you now",
            "Sure, I am checking that for you now."
        ));
        assert!(!is_echo("Run the test suite", "Sure, I am checking that now."));
        assert_eq!(approval_decision("Yes!"), Some(true));
        assert_eq!(approval_decision("approve once."), Some(true));
        assert_eq!(approval_decision("No."), Some(false));
        assert_eq!(approval_decision("don't approve"), Some(false));
        assert_eq!(approval_decision("Wait a second"), None);
    }

    #[test]
    fn asr_resolution_respects_preference_and_availability() {
        let both = AsrAvailability {
            batch: true,
            streaming: true,
        };
        let batch_only = AsrAvailability {
            batch: true,
            streaming: false,
        };
        let none = AsrAvailability::default();
        assert_eq!(
            resolve_asr_engine(AsrPreference::Auto, both),
            Some("streaming-asr")
        );
        assert_eq!(
            resolve_asr_engine(AsrPreference::Whisper, both),
            Some("whisper.cpp")
        );
        assert_eq!(
            resolve_asr_engine(AsrPreference::Auto, batch_only),
            Some("whisper.cpp")
        );
        assert_eq!(resolve_asr_engine(AsrPreference::Streaming, batch_only), None);
        assert_eq!(resolve_asr_engine(AsrPreference::Auto, none), None);
    }

    #[test]
    fn prompt_builder_includes_persona_rules_summary_and_recent_messages() {
        let msgs = vec![
            json!({"role":"user","content":"First question"}),
            json!({"role":"assistant","content":"First answer"}),
            json!({"role":"system","content":"Ignored"}),
        ];
        let prompt = build_prompt("Pirate helper", Some("Project summary"), &msgs, true);
        assert!(prompt.contains("Pirate helper"));
        assert!(prompt.contains("When a request needs tools"));
        assert!(prompt.contains("Project summary"));
        assert!(prompt.contains("User: First question"));
        assert!(prompt.contains("You: First answer"));
        assert!(!prompt.contains("Ignored"));
    }
}
