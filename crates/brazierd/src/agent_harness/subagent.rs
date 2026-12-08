use serde_json::{Value, json};

use crate::model_settings::TextProfile;

pub(crate) const TOOL: &str = "spawn_subagent";

pub(crate) fn route_model(run_model: &str, parent_model: &str, child_model: &str) -> String {
    if child_model == parent_model {
        return run_model.to_owned();
    }
    if !brazier_runtime::remote::is_remote_model(child_model)
        && let Some((connection, _)) = brazier_runtime::remote::parse_model_id(run_model)
    {
        return brazier_runtime::remote::model_id(&connection, child_model);
    }
    child_model.to_owned()
}

#[test]
fn child_models_keep_an_explicit_remote_connection() {
    assert_eq!(
        route_model("remote:a/base", "base", "base"),
        "remote:a/base"
    );
    assert_eq!(
        route_model("remote:a/base", "base", "other"),
        "remote:a/other"
    );
    assert_eq!(
        route_model("remote:a/base", "base", "remote:b/other"),
        "remote:b/other"
    );
    assert_eq!(
        route_model("remote:a/remote:b/base", "remote:b/base", "remote:b/base"),
        "remote:a/remote:b/base"
    );
}

pub(crate) struct Batch<'a> {
    pub prompts: Vec<&'a str>,
    pub model: &'a str,
    pub limit: usize,
}

pub(crate) fn batch<'a>(
    arguments: &'a Value,
    profile: Option<&'a TextProfile>,
    parent: &'a str,
) -> Batch<'a> {
    let limit = profile
        .and_then(|profile| profile.max_subagents)
        .unwrap_or(2)
        .clamp(1, 8) as usize;
    let mut prompts = arguments["prompts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .take(8)
        .collect::<Vec<_>>();
    if prompts.is_empty()
        && let Some(prompt) = arguments["prompt"]
            .as_str()
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
    {
        prompts.push(prompt);
    }
    let model = [
        arguments["model"].as_str(),
        profile.and_then(|profile| profile.subagent_model.as_deref()),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|model| !model.is_empty())
    .unwrap_or(parent);
    Batch {
        prompts,
        model,
        limit,
    }
}

pub(crate) fn child_tools<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    names
        .filter(|name| *name != TOOL && *name != crate::agent_computer::TOOL_NAME)
        .map(str::to_owned)
        .collect()
}

pub(crate) fn metadata(parent: &str, previous: Option<&Value>) -> Value {
    let mut metadata = json!({"kind":"subagent","parent_session_id":parent});
    if let Some(worktree) = previous.and_then(|value| value.get("worktree"))
        && crate::agent_worktree::worktree_from_metadata(previous).is_some()
    {
        metadata["worktree"] = worktree.clone();
    }
    metadata
}

pub(crate) fn summary(messages: impl DoubleEndedIterator<Item = Value>) -> String {
    for message in messages.rev() {
        if message["role"] == "assistant"
            && let Some(text) = message["text"].as_str().map(str::trim)
            && !matches!(text, "" | "null" | "undefined")
        {
            return text.to_owned();
        }
    }
    "Subagent finished without a text reply.".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_and_model_follow_precedence_and_children_cannot_spawn_or_control_the_computer() {
        let arguments = json!({"prompts":[1," "," a ","b"],"prompt":"fallback","model":" "});
        let profile = TextProfile {
            subagent_model: Some("gguf:child".into()),
            max_subagents: Some(20),
            ..Default::default()
        };
        let parsed = batch(&arguments, Some(&profile), "gguf:parent");
        assert_eq!(parsed.prompts, ["a", "b"]);
        assert_eq!(parsed.model, "gguf:child");
        assert_eq!(parsed.limit, 8);
        let explicit = json!({"prompt":" fallback ","model":"gguf:override"});
        let parsed = batch(&explicit, Some(&profile), "gguf:parent");
        assert_eq!(parsed.prompts, ["fallback"]);
        assert_eq!(parsed.model, "gguf:override");
        assert_eq!(
            child_tools(["read", "spawn_subagent", "computer_use"].into_iter()),
            ["read"]
        );
        assert_eq!(metadata("parent", None)["parent_session_id"], "parent");
    }

    #[test]
    fn returns_the_latest_meaningful_child_answer() {
        assert_eq!(
            summary(
                [
                    json!({"role":"assistant","text":"Answer"}),
                    json!({"role":"tool","text":"not an answer"}),
                    json!({"role":"assistant","text":"undefined"}),
                ]
                .into_iter()
            ),
            "Answer"
        );
    }
}
