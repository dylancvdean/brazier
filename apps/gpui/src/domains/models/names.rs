use serde_json::Value;
use std::collections::HashMap;

pub(super) fn normalize_token(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn base(repo: &str) -> String {
    let mut name = crate::ember::model_name(repo);
    let lower = name.to_ascii_lowercase();
    if lower.ends_with("-gguf") || lower.ends_with("_gguf") {
        name.truncate(name.len() - 5);
    }
    name
}
fn catalog_name(name: &str) -> Option<&'static str> {
    static NAMES: std::sync::LazyLock<HashMap<String, String>> = std::sync::LazyLock::new(|| {
        let catalog: Value = serde_json::from_str(include_str!(
            "../../../../../model-recipes/recommendations.json"
        ))
        .expect("invalid recommendation catalog");
        let mut names = HashMap::new();
        for tier in catalog["tiers"].as_array().unwrap() {
            for model in [&tier["text"], &tier["agent"], &tier["computer_use"]]
                .into_iter()
                .chain(tier["agent_options"].as_array().into_iter().flatten())
            {
                let mut entry = model;
                while let (Some(repo), Some(label)) =
                    (entry["repo_id"].as_str(), entry["label"].as_str())
                {
                    names.insert(normalize_token(&base(repo)), label.to_owned());
                    entry = &entry["fallback"];
                }
            }
        }
        names
    });
    NAMES.get(&normalize_token(name)).map(String::as_str)
}

/// Prefer the Recommended label even when another publisher distributes the same model.
pub(super) fn model_title(repo: &str) -> String {
    let name = base(repo);
    catalog_name(&name)
        .map(str::to_owned)
        .unwrap_or_else(|| name.replace(['-', '_'], " "))
}

/// Match a complete precision token, never a model family or parameter count.
fn is_quant(value: &str) -> bool {
    let value = value.strip_prefix("UD-").unwrap_or(value);
    let token = value.split('_').next().unwrap_or_default();
    matches!(
        token,
        "BF16" | "F16" | "FP16" | "F32" | "FP32" | "FP8" | "MXFP4" | "NVFP4"
    ) || ["Q", "IQ", "TQ", "PQ", "PTQ"].iter().any(|prefix| {
        token
            .strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    }) || token
        .strip_suffix("BIT")
        .is_some_and(|n| matches!(n, "2" | "3" | "4" | "5" | "6" | "8"))
}

fn split_quant(name: &str) -> (&str, Option<String>) {
    for (i, _) in name.match_indices(['-', '.', '_', ' ']) {
        let suffix = name[i + 1..].to_ascii_uppercase();
        if is_quant(&suffix) {
            return (&name[..i], Some(suffix));
        }
    }
    (name, None)
}

pub(crate) fn picker_name(id: &str) -> String {
    let file = crate::ember::model_name(id);
    let local = id.starts_with("gguf:")
        || id.starts_with("gguf-ext:")
        || id.to_ascii_lowercase().ends_with(".gguf")
        || id.starts_with("mlx:")
        || id.starts_with("mlx-vlm:")
        || id.starts_with("mlx-ext:");
    if !local || file.is_empty() {
        return file;
    }
    let (stem, mut quant) = split_quant(&file);
    let parent = id
        .rsplit_once('/')
        .and_then(|(path, _)| path.rsplit('/').next());
    if quant.is_none() {
        quant = parent
            .map(str::to_ascii_uppercase)
            .filter(|name| is_quant(name));
    }
    // Managed GGUF ids are owner/repository/[folders/]file. Some publishers
    // abbreviate the filename or omit a family suffix (for example MTP).
    let repo = id.strip_prefix("gguf:").and_then(|path| {
        let (_, rest) = path.split_once('/')?;
        rest.split_once('/').map(|(repo, _)| repo)
    });
    if let Some(repo) = repo
        && is_quant(&file.to_ascii_uppercase())
    {
        return format!("{} · {}", model_title(repo), file.to_ascii_uppercase());
    }
    let title = repo
        .and_then(|repo| catalog_name(&base(repo)))
        .map(str::to_owned)
        .unwrap_or_else(|| model_title(stem));
    match quant {
        Some(q) if q.ends_with("BIT") => format!("{title} · {}-bit", q.trim_end_matches("BIT")),
        Some(q) => format!("{title} · {q}"),
        None => title,
    }
}

#[cfg(test)]
mod tests {
    use super::picker_name;

    #[test]
    fn picker_names_keep_versions_distinct() {
        for (id, expected) in [
            (
                "gguf:bartowski/Inkling-2-Mini-GGUF/Inkling-2-Mini-Q4_K_M.gguf",
                "Inkling 2 Mini · Q4_K_M",
            ),
            (
                "gguf:unsloth/Laguna-S-2.1-GGUF/MXFP4_MOE/Laguna-S-2.1-MXFP4_MOE-00001-of-00003.gguf",
                "Laguna S 2.1 · MXFP4_MOE",
            ),
            ("gguf:org/Example-GGUF/Q4.gguf", "Example · Q4"),
            ("gguf-ext:0:My-Model.mxfp4.gguf", "My Model · MXFP4"),
            ("gguf-ext:0:My-Model-UD-IQ2_XS.gguf", "My Model · UD-IQ2_XS"),
            ("gguf:local/Example-GGUF/Q4/example.gguf", "example · Q4"),
            ("mlx:org/Example-4bit", "Example · 4-bit"),
            ("gguf:org/Qwen3.8-27B-GGUF/Qwen3.8-27B.gguf", "Qwen 3.8 27B"),
            ("remote:provider/custom-model", "custom-model"),
            ("", ""),
        ] {
            assert_eq!(picker_name(id), expected, "{id}");
        }
    }
}
