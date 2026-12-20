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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Researcher,
    Implementer,
    Reviewer,
}

impl Role {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Researcher => "researcher",
            Self::Implementer => "implementer",
            Self::Reviewer => "reviewer",
        }
    }

    pub(crate) fn instructions(self) -> &'static str {
        match self {
            Self::Researcher => {
                "Research the assigned question without changing files. Report evidence, source locations and uncertainties."
            }
            Self::Implementer => {
                "Implement only the assigned change, preserve concurrent edits, and report changed files, verification and remaining risks."
            }
            Self::Reviewer => {
                "Review without changing files. Prioritize concrete regressions, give file and line evidence and suggest verification steps."
            }
        }
    }

    pub(crate) fn read_only(self) -> bool {
        self != Self::Implementer
    }
}

pub(crate) struct Batch<'a> {
    pub names: Vec<&'a str>,
    pub prompts: Vec<&'a str>,
    pub model: &'a str,
    pub role: Role,
    pub background: bool,
}

pub(crate) fn limit(profile: Option<&TextProfile>) -> usize {
    profile
        .and_then(|profile| profile.max_subagents)
        .unwrap_or(crate::model_settings::DEFAULT_MAX_SUBAGENTS)
        .clamp(1, crate::model_settings::MAX_SUBAGENTS_LIMIT) as usize
}

pub(crate) fn concurrency(
    parent_limit: usize,
    profile: Option<&TextProfile>,
    model: &str,
    residency: &brazier_runtime::engine::ModelResidency,
) -> usize {
    let max_limit = crate::model_settings::MAX_SUBAGENTS_LIMIT as usize;
    let cap = parent_limit
        .min(
            profile
                .and_then(|p| p.max_subagents)
                .unwrap_or(crate::model_settings::MAX_SUBAGENTS_LIMIT) as usize,
        )
        .clamp(1, max_limit);
    if brazier_runtime::remote::is_remote_model(model) {
        return cap;
    }
    // LlamaStreams serializes slot zero per generation. Allow other jobs
    // to run tools or wait for approvals between generations.
    if residency.backend == "llama.cpp" && residency.parallel_slots == Some(1) {
        return cap;
    }
    // Single-cache MLX (and MLX-VLM, which does not use multi-cache args)
    // serializes inference without multiplying KV memory across children, so
    // let siblings overlap tool work and approvals.
    if residency.backend == "MLX"
        && (profile.and_then(|p| p.parallel_subagents) == Some(false)
            || brazier_runtime::mlx::MlxKind::from_model_id(model)
                == Some(brazier_runtime::mlx::MlxKind::Vlm))
    {
        return cap;
    }
    if residency.warning.is_some()
        || matches!((residency.gpu_bytes, residency.gpu_capacity_bytes), (Some(used), Some(capacity)) if used >= capacity)
    {
        return 1;
    }
    if residency.backend == "llama.cpp" {
        // One slot is reserved for the parent when parallel generation is enabled.
        let planned = crate::model_settings::llama_parallel_slots(profile);
        let slots = residency.parallel_slots.unwrap_or(planned).min(planned);
        return cap.min(slots.saturating_sub(1).max(1) as usize);
    }
    cap
}

/// Watch whole rounds so a parallel batch of failed probes counts only once.
#[derive(Default)]
pub(crate) struct ProgressGuard {
    failed_rounds: u8,
    repeated_rounds: u8,
    last: Option<u64>,
}

impl ProgressGuard {
    pub(crate) fn observe(&mut self, text: &str, results: &[(bool, u64)]) -> Option<&'static str> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        self.failed_rounds = if results.iter().all(|(failed, _)| *failed) {
            self.failed_rounds.saturating_add(1)
        } else {
            0
        };
        if self.failed_rounds >= 6 {
            return Some("six consecutive tool rounds failed");
        }
        // Repeated narration alone is normal while working through different files.
        let mut hash = DefaultHasher::new();
        (text.trim(), results).hash(&mut hash);
        let digest = hash.finish();
        let repeated = self.last.replace(digest) == Some(digest);
        self.repeated_rounds = if !text.trim().is_empty() && repeated {
            self.repeated_rounds.saturating_add(1)
        } else {
            1
        };
        (self.repeated_rounds >= 5).then_some("repeated responses and unchanged tool results")
    }
}

pub(crate) fn batch<'a>(
    arguments: &'a Value,
    profile: Option<&'a TextProfile>,
    parent: &'a str,
) -> Result<Batch<'a>, &'static str> {
    let args = arguments
        .as_object()
        .ok_or("Expected a subagent task object.")?;
    if args.keys().any(|k| {
        !matches!(
            k.as_str(),
            "prompt" | "prompts" | "name" | "names" | "model" | "role" | "reason" | "background"
        )
    }) {
        return Err(
            "Unknown subagent argument. Use prompt/name or prompts/names, role, model, background and reason.",
        );
    }
    if args.get("reason").is_some_and(|reason| !reason.is_string()) {
        return Err("Expected a string reason.");
    }
    let background = match args.get("background") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err("Expected a boolean background flag."),
    };
    let max_batch = crate::model_settings::MAX_SUBAGENTS_LIMIT as usize;
    let tasks = match (args.get("prompt"), args.get("prompts")) {
        (Some(task), None) => std::slice::from_ref(task),
        (None, Some(Value::Array(tasks))) if (1..=max_batch).contains(&tasks.len()) => {
            tasks.as_slice()
        }
        _ => return Err("Provide either one prompt or an array of 1 to 128 prompts."),
    };
    let mut prompts = Vec::with_capacity(tasks.len());
    for task in tasks {
        let text = task
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Every subagent prompt must be a non-empty string.")?;
        if prompts.contains(&text) {
            return Err("Provide distinct subagent tasks.");
        }
        prompts.push(text);
    }
    let labels = match (args.get("name"), args.get("names")) {
        (None, None) => &[][..],
        (Some(name), None) if args.contains_key("prompt") => std::slice::from_ref(name),
        (None, Some(Value::Array(names)))
            if args.contains_key("prompts") && names.len() == prompts.len() =>
        {
            names.as_slice()
        }
        _ => return Err("Use name with prompt or one entry in names per task in prompts."),
    };
    let mut names = Vec::new();
    for label in labels {
        let name = label
            .as_str()
            .map(str::trim)
            .filter(|name| {
                (1..=32).contains(&name.chars().count()) && !name.chars().any(char::is_control)
            })
            .ok_or("Use a single-line subagent name of 1–32 characters.")?;
        if names.contains(&name) {
            return Err("Give each task in the batch a distinct name.");
        }
        names.push(name);
    }
    let role = match args.get("role").map(Value::as_str) {
        None | Some(Some("implementer")) => Role::Implementer,
        Some(Some("researcher")) => Role::Researcher,
        Some(Some("reviewer")) => Role::Reviewer,
        _ => return Err("Use researcher, implementer or reviewer as the subagent role."),
    };
    let model = match args.get("model") {
        Some(value) => value.as_str().ok_or("Expected a string model ID.")?.trim(),
        None => profile
            .and_then(|p| {
                p.research_model
                    .as_deref()
                    .filter(|id| role == Role::Researcher && !id.trim().is_empty())
                    .or(p.subagent_model.as_deref())
            })
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(parent),
    };
    if model.is_empty() || model.len() > 512 || model.chars().any(char::is_control) {
        return Err("Provide a valid model ID up to 512 bytes.");
    }
    Ok(Batch {
        names,
        background,
        prompts,
        model,
        role,
    })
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
        if message["role"] == "user" {
            break;
        }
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
    fn research_override_only_applies_to_implicit_researcher_models() {
        let profile = TextProfile {
            research_model: Some("small".into()),
            subagent_model: Some("regular".into()),
            ..Default::default()
        };
        for (role, expected) in [
            ("researcher", "small"),
            ("reviewer", "regular"),
            ("implementer", "regular"),
        ] {
            let mut args = json!({"role":role,"prompt":"task"});
            assert_eq!(
                batch(&args, Some(&profile), "parent").unwrap().model,
                expected
            );
            args["model"] = json!("explicit");
            assert_eq!(
                batch(&args, Some(&profile), "parent").unwrap().model,
                "explicit"
            );
        }
    }

    #[test]
    fn malformed_batches_never_partially_launch() {
        for args in [
            json!({}),
            json!({"prompt":"a","prompts":["b"]}),
            json!({"prompts":["a",1]}),
            json!({"prompts":["a"," "]}),
            json!({"prompts":["a"," a"]}),
            json!({"prompts":(0..129).map(|i| format!("t{i}")).collect::<Vec<_>>()}),
            json!({"prompt":"a","name":" "}),
            json!({"prompt":"a","name":"x".repeat(33)}),
            json!({"prompt":"a","names":["x"]}),
            json!({"prompts":["a","b"],"names":["x"]}),
            json!({"prompts":["a","b"],"names":["x"," x"]}),
            json!({"prompt":"a","role":"unknown"}),
            json!({"prompt":"a","model":" "}),
            json!({"prompt":"a","background":"true"}),
            json!({"prompt":"a","backgrond":true}),
        ] {
            assert!(batch(&args, None, "m").is_err(), "{args}");
        }
        let args = json!({"prompt":"a","background":true,"role":"reviewer"});
        let parsed = batch(&args, None, "m").unwrap();
        assert!(parsed.background && parsed.role.read_only());
        assert_eq!(parsed.model, "m");
        assert!(parsed.names.is_empty());
        let single = json!({"prompt":"a","name":" Physics "});
        assert_eq!(batch(&single, None, "m").unwrap().names, ["Physics"]);
        let pair = json!({"prompts":["a","b"],"names":["Physics","Tests"]});
        assert_eq!(batch(&pair, None, "m").unwrap().names, ["Physics", "Tests"]);
    }

    #[test]
    fn progress_guard_counts_stalled_rounds_not_total_turns() {
        let mut guard = ProgressGuard::default();
        for i in 0..1000 {
            assert_eq!(guard.observe("Checking", &[(true, 1), (false, i)]), None);
        }
        for i in 0..5 {
            assert_eq!(guard.observe("", &[(true, i)]), None);
        }
        assert!(guard.observe("", &[(true, 6)]).is_some());
        for _ in 0..4 {
            assert_eq!(guard.observe("Checking", &[(false, 1)]), None);
        }
        assert!(guard.observe("Checking", &[(false, 1)]).is_some());
    }

    #[test]
    fn concurrency_respects_slots_and_memory_pressure() {
        use brazier_runtime::engine::{ModelResidency, ModelResidencyPlacement};
        let mut residency = ModelResidency {
            placement: ModelResidencyPlacement::Gpu,
            backend: "llama.cpp",
            description: String::new(),
            gpu_bytes: Some(80),
            cpu_bytes: None,
            ssd_bytes: None,
            warning: None,
            gpu_kv_bytes: None,
            cpu_kv_bytes: None,
            gpu_capacity_bytes: Some(100),
            aggregate_context_tokens: None,
            parallel_slots: Some(3),
        };
        let profile = TextProfile {
            parallel_subagents: Some(true),
            max_subagents: Some(4),
            ..Default::default()
        };
        let serial = TextProfile {
            parallel_subagents: Some(false),
            ..Default::default()
        };
        assert_eq!(concurrency(4, Some(&serial), "m", &residency), 1);
        assert_eq!(concurrency(4, None, "m", &residency), 2);
        assert_eq!(concurrency(4, Some(&profile), "m", &residency), 2);
        residency.parallel_slots = Some(1);
        assert_eq!(concurrency(2, None, "m", &residency), 2);
        assert_eq!(concurrency(8, Some(&profile), "m", &residency), 4);
        residency.parallel_slots = Some(3);
        residency.gpu_bytes = Some(100);
        assert_eq!(concurrency(4, Some(&profile), "m", &residency), 1);
        assert_eq!(
            concurrency(4, Some(&profile), "remote:a/base", &residency),
            4
        );
        // Single-cache MLX serializes generation without multiplying KV cache,
        // so siblings can overlap tools even under a memory warning; parallel
        // MLX still falls back to 1 when warned.
        let mlx_warned = ModelResidency {
            backend: "MLX",
            warning: Some("tight memory".into()),
            parallel_slots: None,
            gpu_bytes: None,
            gpu_capacity_bytes: None,
            ..residency
        };
        assert_eq!(
            concurrency(4, Some(&serial), "mlx:acme/model", &mlx_warned),
            4
        );
        assert_eq!(concurrency(4, None, "mlx:acme/model", &mlx_warned), 1);
        assert_eq!(
            concurrency(4, Some(&profile), "mlx:acme/model", &mlx_warned),
            1
        );
    }

    #[test]
    fn tasks_and_model_follow_precedence_and_children_cannot_spawn_or_control_the_computer() {
        let arguments = json!({"prompts":[" a ","b"],"role":"researcher"});
        let profile = TextProfile {
            subagent_model: Some("gguf:child".into()),
            max_subagents: Some(200),
            ..Default::default()
        };
        let parsed = batch(&arguments, Some(&profile), "gguf:parent").unwrap();
        assert_eq!(parsed.prompts, ["a", "b"]);
        assert_eq!(parsed.model, "gguf:child");
        assert_eq!(limit(Some(&profile)), 128);
        let explicit = json!({"prompt":" fallback ","model":"gguf:override"});
        let parsed = batch(&explicit, Some(&profile), "gguf:parent").unwrap();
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
                    json!({"role":"assistant","text":"stale"}),
                    json!({"role":"user","text":"follow up"})
                ]
                .into_iter()
            ),
            "Subagent finished without a text reply."
        );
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
