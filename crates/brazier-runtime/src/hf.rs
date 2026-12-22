use std::{cmp::Ordering, collections::HashSet, time::Duration};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hf_auth;
use crate::models_store::prefer_gguf_filename;

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub engine: Option<String>,
    pub limit: Option<usize>,
}

/// Capabilities inferred from a Hub repository's tags for Discover filters and
/// badges. These are hints, not a substitute for reading model metadata.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HubCapabilities {
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
    pub tools: bool,
    pub reasoning: bool,
    pub vision: bool,
    pub audio: bool,
    pub image_generation: bool,
    pub video_generation: bool,
    pub tasks: Vec<String>,
    pub compatible_engines: Vec<String>,
}

fn infer_hub_capabilities(tags: &[String]) -> HubCapabilities {
    let lower: Vec<String> = tags.iter().map(|tag| tag.to_ascii_lowercase()).collect();
    let has = |needles: &[&str]| {
        lower.iter().any(|tag| {
            needles
                .iter()
                .any(|needle| tag == needle || tag.contains(needle))
        })
    };
    let vision = has(&[
        "image-text-to-text",
        "image-to-text",
        "multimodal",
        "vision",
        "vlm",
        "llava",
        "pixtral",
        "computer-use",
    ]);
    let audio = has(&["audio", "speech", "whisper", "asr", "text-to-speech", "tts"]);
    let video = has(&[
        "text-to-video",
        "image-to-video",
        "video-generation",
        "wan",
        "ltx",
    ]);
    let image_generation = has(&[
        "text-to-image",
        "image-to-image",
        "diffusers",
        "stable-diffusion",
        "flux",
        "sdxl",
    ]);
    let tools = has(&[
        "tool-use",
        "tool_use",
        "function-calling",
        "function_calling",
        "tool-calling",
        "tool_calling",
        "agent",
    ]);
    let reasoning = has(&["reasoning", "thinking", "chain-of-thought", "cot", "grpo"]);
    let mut input_modalities = vec!["text".to_owned()];
    if vision {
        input_modalities.push("image".to_owned());
    }
    if audio {
        input_modalities.push("audio".to_owned());
    }
    if video {
        input_modalities.push("video".to_owned());
    }
    let mut output_modalities = vec!["text".to_owned()];
    if image_generation {
        output_modalities.push("image".to_owned());
    }
    if video {
        output_modalities.push("video".to_owned());
    }
    if audio && has(&["text-to-speech", "tts", "audio-to-audio"]) {
        output_modalities.push("audio".to_owned());
    }
    let tasks: Vec<String> = lower
        .iter()
        .filter(|tag| {
            tag.as_str().contains("-to-")
                || matches!(
                    tag.as_str(),
                    "text-generation"
                        | "text-classification"
                        | "automatic-speech-recognition"
                        | "text-to-speech"
                        | "image-classification"
                )
        })
        .cloned()
        .collect();
    let engines = [
        "llama.cpp",
        "mlx-lm",
        "mlx-vlm",
        "stable-diffusion.cpp",
        "whisper.cpp",
        "streaming-asr",
        "vllm",
        "vllm-omni",
        "fish-mlx",
    ];
    let compatible_engines = engines
        .iter()
        .filter(|engine| compatible(tags, engine))
        .map(|engine| (*engine).to_owned())
        .collect();
    HubCapabilities {
        input_modalities,
        output_modalities,
        tools,
        reasoning,
        vision,
        audio,
        image_generation,
        video_generation: video,
        tasks,
        compatible_engines,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HubModel {
    pub id: String,
    pub author: String,
    pub downloads: u64,
    pub likes: u64,
    pub last_modified: Option<String>,
    pub tags: Vec<String>,
    pub gated: bool,
    pub score: f64,
    pub preferred_quantizer: bool,
    #[serde(default)]
    pub pipeline_tag: Option<String>,
    #[serde(default)]
    pub parameter_count: Option<u64>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub estimated_memory_bytes: Option<u64>,
    #[serde(default)]
    pub capabilities: HubCapabilities,
}

fn tag_matches(tag: &str, needle: &str) -> bool {
    tag.to_ascii_lowercase().contains(needle)
}

fn tags_contain_any<'a>(tags: impl IntoIterator<Item = &'a String>, needles: &[&str]) -> bool {
    tags.into_iter()
        .any(|tag| needles.iter().any(|needle| tag_matches(tag, needle)))
}

fn mlx_vlm_tags(tags: &[String]) -> bool {
    tags_contain_any(
        tags,
        &[
            "image-text-to-text",
            "image-to-text",
            "multimodal",
            "vision-language",
            "vision_language",
            "vlm",
            "llava",
            "paligemma",
        ],
    ) || tags.iter().any(|tag| {
        let tag = tag.to_ascii_lowercase();
        tag == "vision" || tag.ends_with("-vision")
    })
}

fn mlx_lm_tags(tags: &[String]) -> bool {
    tags.iter().any(|tag| {
        let tag = tag.to_ascii_lowercase();
        tag.contains("mlx") || tag.contains("mlx-community")
    })
}

fn compatible(tags: &[String], engine: &str) -> bool {
    match engine {
        "llama.cpp" => tags.iter().any(|tag| {
            let tag = tag.to_ascii_lowercase();
            tag.contains("gguf") || tag.contains("llama.cpp")
        }),
        "mlx-lm" => mlx_lm_tags(tags) && !mlx_vlm_tags(tags),
        "mlx-vlm" => mlx_lm_tags(tags) && mlx_vlm_tags(tags),
        "whisper.cpp" => {
            tags_contain_any(
                tags,
                &[
                    "whisper",
                    "automatic-speech-recognition",
                    "speech-to-text",
                    "asr",
                ],
            ) || tags.iter().any(|tag| {
                let tag = tag.to_ascii_lowercase();
                tag.contains("whisper") || tag.contains("whisper.cpp")
            })
        }
        "streaming-asr" => {
            tags_contain_any(
                tags,
                &[
                    "automatic-speech-recognition",
                    "speech-to-text",
                    "asr",
                    "nemotron",
                ],
            ) || tags.iter().any(|tag| {
                let tag = tag.to_ascii_lowercase();
                tag.contains("nemotron") || tag.contains("streaming") || tag.contains("asr")
            })
        }
        "vllm" => tags.iter().any(|tag| {
            matches!(
                tag.as_str(),
                "safetensors" | "transformers" | "text-generation"
            )
        }),
        "stable-diffusion.cpp" => {
            tags_contain_any(
                tags,
                &[
                    "text-to-image",
                    "image-to-image",
                    "text-to-video",
                    "image-to-video",
                    "diffusers",
                ],
            ) || tags.iter().any(|tag| {
                let tag = tag.to_ascii_lowercase();
                tag.contains("stable-diffusion")
                    || tag.contains("flux")
                    || tag.contains("wan")
                    || tag.contains("ltx")
                    || tag.contains("sdxl")
                    || tag.contains("qwen-image")
            })
        }
        "fish-mlx" => {
            mlx_lm_tags(tags)
                && (tags_contain_any(
                    tags,
                    &[
                        "fish_omni",
                        "fish-audio",
                        "audio-to-audio",
                        "text-to-speech",
                        "speech",
                    ],
                ) || tags.iter().any(|tag| {
                    let tag = tag.to_ascii_lowercase();
                    tag.contains("fish")
                        || tag.contains("realtime1")
                        || tag.contains("s2-pro")
                        || tag.contains("speech-to-speech")
                }))
        }
        "vllm-omni" => {
            tags_contain_any(
                tags,
                &[
                    "fish_omni",
                    "fish-audio",
                    "audio-to-audio",
                    "text-to-speech",
                    "speech",
                ],
            ) || tags.iter().any(|tag| {
                let tag = tag.to_ascii_lowercase();
                tag.contains("fish")
                    || tag.contains("realtime1")
                    || tag.contains("s2-pro")
                    || tag.contains("vllm-omni")
                    || tag.contains("speech-to-speech")
            })
        }
        _ => true,
    }
}

// Hub search often omits weight metadata for GGUF repositories. Only use
// standalone parameter labels (including MoE `8x7B` and `M`-scale models),
// never the quantization or context length.
fn parameter_label(id: &str) -> Option<u64> {
    let name = id.rsplit('/').next()?;
    let stem = name
        .strip_suffix(".gguf")
        .or_else(|| name.strip_suffix(".GGUF"))
        .unwrap_or(name);
    stem.split(['-', '_', ' ']).find_map(|part| {
        let lower = part.to_ascii_lowercase();
        let (experts, rest) = if let Some((count, tail)) = lower.split_once('x') {
            if let Ok(experts) = count.parse::<u64>()
                && (1..=64).contains(&experts)
            {
                (experts as f64, tail)
            } else {
                (1.0, lower.as_str())
            }
        } else {
            (1.0, lower.as_str())
        };
        if let Some(num) = rest.strip_suffix('b') {
            let n = num.parse::<f64>().ok()?;
            return (n > 0.0 && n < 100_000.0).then(|| (experts * n * 1e9).round() as u64);
        }
        if let Some(num) = rest.strip_suffix('m') {
            let n = num.parse::<f64>().ok()?;
            return (10.0..100_000.0)
                .contains(&n)
                .then(|| (experts * n * 1e6).round() as u64);
        }
        None
    })
}

/// The Hub's GGUF count for a repository. It is read from a single file, which can
/// be the first shard of a split model or a small adapter stored next to it, so a
/// count that cannot be the whole model is replaced by the size in the name, or
/// left unknown when the name has none.
fn gguf_parameter_count(value: &Value, id: &str) -> Option<u64> {
    let counted = value.pointer("/gguf/total").and_then(Value::as_u64)?;
    let is_adapter = |name: &str| name.to_ascii_lowercase().contains("lora");
    let files: Vec<&str> = value
        .get("siblings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|sibling| sibling.get("rfilename").and_then(Value::as_str))
        .filter(|name| name.to_ascii_lowercase().ends_with(".gguf"))
        .collect();
    let adapters = files.iter().filter(|name| is_adapter(name)).count();
    let only_adapters = is_adapter(id) || (!files.is_empty() && adapters == files.len());
    if only_adapters
        || value.pointer("/gguf/architecture").and_then(Value::as_str) == Some("controlvector")
    {
        return Some(counted);
    }
    match parameter_label(id) {
        Some(named) if counted < named / 4 => Some(named),
        Some(_) => Some(counted),
        None => {
            let partial = adapters > 0 || files.iter().any(|name| name.contains("-of-0"));
            (!partial || counted >= 1_000_000_000).then_some(counted)
        }
    }
}

fn representative_gguf_sibling_bytes(value: &Value) -> Option<u64> {
    let siblings = value.get("siblings")?.as_array()?;
    let mut ggufs: Vec<(&str, u64)> = siblings
        .iter()
        .filter_map(|sibling| {
            let name = sibling.get("rfilename").and_then(Value::as_str)?;
            if !name.to_ascii_lowercase().ends_with(".gguf") {
                return None;
            }
            let lower = name.to_ascii_lowercase();
            if lower.contains("mmproj") {
                return None;
            }
            let size = sibling
                .get("size")
                .and_then(Value::as_u64)
                .or_else(|| sibling.pointer("/lfs/size").and_then(Value::as_u64))?;
            (size > 0).then_some((name, size))
        })
        .collect();
    if ggufs.is_empty() {
        return None;
    }
    if let Some((_, size)) = ggufs
        .iter()
        .find(|(name, _)| name.to_ascii_lowercase().contains("q4_k_m"))
    {
        return Some(*size);
    }
    if let Some((_, size)) = ggufs
        .iter()
        .find(|(name, _)| name.to_ascii_lowercase().contains("q4"))
    {
        return Some(*size);
    }
    ggufs.sort_by_key(|(_, size)| *size);
    Some(ggufs[ggufs.len() / 2].1)
}

/// Estimate the safetensors weights from the Hub's parameter counts per dtype;
/// search results carry no file sizes.
///
/// MLX packs quantized weights into `U32` tensors, which the Hub counts as
/// unpacked parameters, so those cost the configured bits each, not four bytes.
fn safetensors_weight_bytes(value: &Value) -> Option<u64> {
    let quantization = value
        .pointer("/config/quantization_config")
        .or_else(|| value.pointer("/config/quantization"));
    let packed_bits = quantization
        .and_then(|config| config.get("bits"))
        .and_then(Value::as_u64)
        .filter(|bits| (1..=32).contains(bits));
    let bits: u128 = value
        .pointer("/safetensors/parameters")?
        .as_object()?
        .iter()
        .filter_map(|(dtype, count)| {
            let bits = match dtype.as_str() {
                "U32" => packed_bits.unwrap_or(32),
                "F64" | "I64" | "U64" => 64,
                "F32" | "I32" => 32,
                "F16" | "BF16" | "I16" | "U16" => 16,
                "F4" | "I4" | "U4" => 4,
                _ => 8,
            };
            Some(u128::from(count.as_u64()?) * u128::from(bits))
        })
        .sum();
    u64::try_from(bits / 8).ok().filter(|bytes| *bytes > 0)
}

pub async fn search(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    query: SearchQuery,
) -> anyhow::Result<Vec<HubModel>> {
    let limit = query.limit.unwrap_or(30).clamp(1, 100);
    let trimmed_q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut request = hf_auth::apply_auth(
        client.get("https://huggingface.co/api/models").query(&[
            ("limit", limit.to_string()),
            ("expand[]", "author".to_owned()),
            ("expand[]", "tags".to_owned()),
            ("expand[]", "downloads".to_owned()),
            ("expand[]", "likes".to_owned()),
            ("expand[]", "lastModified".to_owned()),
            ("expand[]", "gated".to_owned()),
            ("expand[]", "pipeline_tag".to_owned()),
            ("expand[]", "safetensors".to_owned()),
            ("expand[]", "gguf".to_owned()),
            ("expand[]", "config".to_owned()),
            ("expand[]", "siblings".to_owned()),
        ]),
        data_dir,
    );
    if let Some(q) = trimmed_q {
        request = request.query(&[("search", q)]);
        // GGUF and MLX engines need their format's tag, so let the Hub narrow
        // to it: few of the top matches for a plain name are in either format.
        // Other engines accept more than one tag and are only filtered below.
        if let Some(tag @ ("gguf" | "mlx")) = query.engine.as_deref().and_then(engine_filter_tag) {
            request = request.query(&[("filter", tag)]);
        }
    } else {
        // No query: surface trending models — HF's trendingScore blends
        // popularity and recency — pre-narrowed by a representative tag so the
        // engine filter below has compatible candidates to keep.
        request = request.query(&[("sort", "trendingScore"), ("direction", "-1")]);
        if let Some(engine) = &query.engine
            && let Some(tag) = engine_filter_tag(engine)
        {
            request = request.query(&[("filter", tag)]);
        }
    }
    let response = request.send().await.context("contact Hugging Face")?;
    let status = response.status();
    if !status.is_success() {
        // The Hub explains a rejected query in the body, e.g. a field it no
        // longer accepts. Callers log only the outermost message, so say it here.
        let body = response.text().await.unwrap_or_default();
        let reason: String = body.trim().chars().take(1_000).collect();
        anyhow::bail!("Hugging Face search failed with {status}: {reason}");
    }
    let values: Vec<Value> = response
        .json()
        .await
        .context("decode Hugging Face response")?;

    let mut models = values
        .into_iter()
        .filter_map(|value| {
            let id = value.get("id")?.as_str()?.to_owned();
            let author = value
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or_else(|| id.split('/').next().unwrap_or(""))
                .to_owned();
            let tags = value
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>();
            if let Some(engine) = &query.engine
                && !compatible(&tags, engine)
            {
                return None;
            }
            let downloads = value.get("downloads").and_then(Value::as_u64).unwrap_or(0);
            let likes = value.get("likes").and_then(Value::as_u64).unwrap_or(0);
            let parameter_count = value
                .pointer("/safetensors/total")
                .and_then(Value::as_u64)
                .or_else(|| gguf_parameter_count(&value, &id))
                .or_else(|| value.get("totalParameters").and_then(Value::as_u64))
                .filter(|count| *count > 0)
                .or_else(|| parameter_label(&id));
            let sibling_bytes: u64 = value
                .get("siblings")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|sibling| {
                    sibling
                        .get("size")
                        .and_then(Value::as_u64)
                        .or_else(|| sibling.pointer("/lfs/size").and_then(Value::as_u64))
                })
                .sum();
            let size_bytes = (sibling_bytes > 0).then_some(sibling_bytes);
            // A GGUF repo often contains many alternatives. Prefer an explicit
            // Q4/representative GGUF sibling size or estimate one Q4 variant at
            // ~0.625 bytes/parameter including block overhead.
            let estimated_memory_bytes = if tags.iter().any(|tag| tag.eq_ignore_ascii_case("gguf"))
            {
                parameter_count
                    .and_then(|count| count.checked_mul(5))
                    .map(|n| n / 8)
                    .or_else(|| representative_gguf_sibling_bytes(&value))
            } else {
                size_bytes
                    .or_else(|| safetensors_weight_bytes(&value))
                    .or_else(|| parameter_count.and_then(|count| count.checked_mul(2)))
            };
            let capabilities = infer_hub_capabilities(&tags);
            let preferred_quantizer = author.eq_ignore_ascii_case("unsloth")
                || id.to_ascii_lowercase().contains("unsloth");
            let score = (downloads as f64 + 1.0).ln()
                + (likes as f64 + 1.0).ln()
                + if preferred_quantizer { 8.0 } else { 0.0 };
            Some(HubModel {
                id,
                author,
                downloads,
                likes,
                last_modified: value
                    .get("lastModified")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                tags,
                gated: value
                    .get("gated")
                    .is_some_and(|gated| gated == true || gated.as_str().is_some()),
                score,
                preferred_quantizer,
                pipeline_tag: value
                    .get("pipeline_tag")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                parameter_count,
                size_bytes,
                estimated_memory_bytes,
                capabilities,
            })
        })
        .collect::<Vec<_>>();
    if trimmed_q.is_some() {
        // Explicit query: rank by our relevance/popularity score and return
        // everything the user might be looking for, quant repos included.
        models.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    } else {
        // Suggestions: keep Hugging Face's trendingScore order, but drop
        // near-zero-download noise and, for GGUF, single-quant repos so we
        // recommend model families the user can pick a quant from.
        let gguf = query.engine.as_deref() == Some("llama.cpp");
        models.retain(|model| {
            model.downloads >= MIN_SUGGESTED_DOWNLOADS
                && !(gguf && looks_like_single_quant(&model.id))
        });
    }
    Ok(models)
}

/// Minimum downloads before a model is trusted enough to suggest unprompted.
const MIN_SUGGESTED_DOWNLOADS: u64 = 100;

/// A single representative Hub tag used to pre-narrow trending results per engine.
fn engine_filter_tag(engine: &str) -> Option<&'static str> {
    match engine {
        "llama.cpp" => Some("gguf"),
        "mlx-lm" | "mlx-vlm" | "fish-mlx" => Some("mlx"),
        "whisper.cpp" | "streaming-asr" => Some("automatic-speech-recognition"),
        "stable-diffusion.cpp" => Some("text-to-image"),
        "vllm-omni" => Some("text-to-speech"),
        _ => None,
    }
}

/// Whether a repo id names one specific quantization (e.g. `…-Q4_K_M-GGUF`)
/// rather than a family repo that holds many quant files to choose from.
fn looks_like_single_quant(repo_id: &str) -> bool {
    let name = repo_id
        .rsplit('/')
        .next()
        .unwrap_or(repo_id)
        .to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "q2_k", "q3_k", "q4_0", "q4_1", "q4_k", "q5_0", "q5_1", "q5_k", "q6_k", "q8_0", "iq1_",
        "iq2_", "iq3_", "iq4_", "-f16", "_f16", "-bf16", "_bf16", "-f32", "_f32",
    ];
    MARKERS.iter().any(|marker| name.contains(marker))
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoFile {
    pub path: String,
    pub size: Option<u64>,
    /// SHA-256 of the resolved file contents when Hugging Face exposes an
    /// LFS object id. Unlike byte length, this detects a complete-but-corrupt
    /// local copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

fn lfs_sha256(value: &Value) -> Option<String> {
    let oid = value
        .get("lfs")
        .and_then(|lfs| lfs.get("oid"))
        .and_then(Value::as_str)?;
    (oid.len() == 64 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| oid.to_ascii_lowercase())
}

/// List files in a Hugging Face model repository (tree API).
pub async fn list_repo_files(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: &str,
) -> anyhow::Result<Vec<RepoFile>> {
    crate::models_store::validate_repo_id(repo_id)?;
    anyhow::ensure!(!revision.is_empty(), "revision is required");
    let mut url = reqwest::Url::parse(&format!(
        "https://huggingface.co/api/models/{repo_id}/tree/{revision}"
    ))
    .context("build Hugging Face tree URL")?;
    url.query_pairs_mut()
        .append_pair("recursive", "true")
        .append_pair("expand", "false");

    let mut files = Vec::new();
    let mut visited = HashSet::new();
    loop {
        anyhow::ensure!(
            visited.insert(url.as_str().to_owned()),
            "Hugging Face tree pagination looped"
        );
        anyhow::ensure!(
            visited.len() <= 100,
            "Hugging Face tree returned too many pages"
        );
        let response = hf_auth::apply_auth(client.get(url.clone()), data_dir)
            .send()
            .await
            .context("contact Hugging Face tree API")?
            .error_for_status()
            .context("Hugging Face tree request failed")?;
        let next = response
            .headers()
            .get(reqwest::header::LINK)
            .and_then(|value| value.to_str().ok())
            .and_then(next_link)
            .map(ToOwned::to_owned);
        let values: Vec<Value> = response
            .json()
            .await
            .context("decode Hugging Face tree response")?;
        files.extend(repo_files_from_tree(values));

        let Some(next) = next else {
            break;
        };
        let next = reqwest::Url::parse(&next).context("invalid Hugging Face next-page URL")?;
        anyhow::ensure!(
            next.scheme() == "https" && next.host_str() == Some("huggingface.co"),
            "refusing untrusted Hugging Face next-page URL"
        );
        url = next;
    }
    Ok(files)
}

fn repo_files_from_tree(values: Vec<Value>) -> impl Iterator<Item = RepoFile> {
    values.into_iter().filter_map(|value| {
        let path = value.get("path")?.as_str()?.to_owned();
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("file");
        if kind != "file" {
            return None;
        }
        let size = value
            .get("size")
            .and_then(Value::as_u64)
            .or_else(|| value.pointer("/lfs/size").and_then(Value::as_u64));
        let sha256 = lfs_sha256(&value);
        Some(RepoFile { path, size, sha256 })
    })
}

fn next_link(header: &str) -> Option<&str> {
    header.split(',').find_map(|part| {
        let (target, parameters) = part.trim().split_once(';')?;
        parameters
            .split(';')
            .any(|parameter| parameter.trim() == r#"rel="next""#)
            .then(|| target.trim().strip_prefix('<')?.strip_suffix('>'))
            .flatten()
    })
}

/// Exact sizes for specific files in a repository.
///
/// The tree API only lists one directory level, so nested component paths
/// (`split_files/vae/…`) need the paths-info endpoint. Resolving real sizes
/// up front also confirms every path exists before any bytes are fetched.
pub async fn paths_info(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: &str,
    paths: &[String],
) -> anyhow::Result<Vec<RepoFile>> {
    crate::models_store::validate_repo_id(repo_id)?;
    anyhow::ensure!(!revision.is_empty(), "revision is required");
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("https://huggingface.co/api/models/{repo_id}/paths-info/{revision}");
    // This request happens before the first byte progress event. Without a
    // bound, a stalled Hub connection leaves a queued bundle permanently at
    // “Starting…” and gives the person no way to distinguish it from an
    // active transfer. File downloads retain their own resumable policy.
    const PATHS_INFO_TIMEOUT: Duration = Duration::from_secs(30);
    let request = hf_auth::apply_auth(client.post(url), data_dir)
        .json(&serde_json::json!({ "paths": paths }))
        .send();
    let response = tokio::time::timeout(PATHS_INFO_TIMEOUT, request)
        .await
        .context("Hugging Face paths-info request timed out after 30s")?
        .context("contact Hugging Face paths-info API")?
        .error_for_status()
        .context("Hugging Face paths-info request failed")?;
    let values: Vec<Value> = response
        .json()
        .await
        .context("decode Hugging Face paths-info response")?;
    Ok(values
        .into_iter()
        .filter_map(|value| {
            let path = value.get("path")?.as_str()?.to_owned();
            if value.get("type").and_then(Value::as_str).unwrap_or("file") != "file" {
                return None;
            }
            // LFS-backed files report the real size under `lfs`.
            let size = value
                .get("lfs")
                .and_then(|lfs| lfs.get("size"))
                .and_then(Value::as_u64)
                .or_else(|| value.get("size").and_then(Value::as_u64));
            let sha256 = lfs_sha256(&value);
            Some(RepoFile { path, size, sha256 })
        })
        .collect())
}

/// Fetch a short plain-text description for a model from its README.
pub async fn model_description(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
) -> anyhow::Result<String> {
    crate::models_store::validate_repo_id(repo_id)?;
    let url = format!("https://huggingface.co/{repo_id}/raw/main/README.md");
    let response = hf_auth::apply_auth(client.get(url), data_dir)
        .send()
        .await
        .context("contact Hugging Face")?;
    if !response.status().is_success() {
        return Ok("This model has no README description on Hugging Face.".to_owned());
    }
    let body = response.text().await.context("read README")?;
    Ok(readme_summary(&body))
}

/// Reduce a model README to a short plain-text summary: drop YAML frontmatter,
/// headings, badges, tables, and code fences, then take the first paragraph.
fn readme_summary(readme: &str) -> String {
    let body = readme
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---").map(|(_, after)| after))
        .unwrap_or(readme);
    let mut out = String::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !out.is_empty() {
                break;
            }
            continue;
        }
        if trimmed.starts_with('#')
            || trimmed.starts_with('!')
            || trimmed.starts_with('<')
            || trimmed.starts_with("[![")
            || trimmed.starts_with('|')
            || trimmed.starts_with("---")
            || trimmed.starts_with("```")
        {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(trimmed);
        if out.chars().count() >= 600 {
            break;
        }
    }
    let summary = out.trim();
    if summary.is_empty() {
        return "This model's README has no short description.".to_owned();
    }
    let mut result: String = summary.chars().take(600).collect();
    if summary.chars().count() > 600 {
        result.push('…');
    }
    result
}

/// List GGUF filenames for a repository and suggest a default quant.
pub async fn list_gguf_files(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: Option<&str>,
) -> anyhow::Result<(Vec<RepoFile>, Option<String>)> {
    let revision = revision.unwrap_or("main");
    let files = list_repo_files(client, data_dir, repo_id, revision).await?;
    let ggufs: Vec<RepoFile> = files
        .into_iter()
        .filter(|file| file.path.to_ascii_lowercase().ends_with(".gguf"))
        .collect();
    let names: Vec<String> = ggufs
        .iter()
        .filter_map(|file| file.path.rsplit('/').next().map(ToOwned::to_owned))
        .collect();
    let preferred = prefer_gguf_filename(&names);
    Ok((ggufs, preferred))
}

/// Whether a repository file is a weight whisper.cpp can load and Brazier
/// will list once installed, leaving out the OpenVINO encoders published
/// beside them as `.bin` too.
fn is_whisper_weight(path: &str) -> bool {
    crate::whisper::is_whisper_weight(path) && !path.to_ascii_lowercase().contains("encoder")
}

/// List whisper.cpp weights for a repository. No file is preferred: the sizes
/// trade speed for accuracy, which is the user's call.
pub async fn list_whisper_files(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: Option<&str>,
) -> anyhow::Result<(Vec<RepoFile>, Option<String>)> {
    let revision = revision.unwrap_or("main");
    let files = list_repo_files(client, data_dir, repo_id, revision).await?;
    Ok((
        files
            .into_iter()
            .filter(|file| is_whisper_weight(&file.path))
            .collect(),
        None,
    ))
}

fn is_mlx_snapshot_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".md")
        || lower.ends_with(".onnx")
        || lower.ends_with(".gguf")
        || lower.ends_with(".bin")
        || lower.ends_with(".pt")
        || lower.ends_with(".pth")
    {
        return false;
    }
    lower.ends_with(".safetensors")
        || lower.ends_with(".json")
        || lower.ends_with(".txt")
        || lower.ends_with(".model")
        || lower.ends_with(".tiktoken")
        || lower.ends_with("tokenizer.model")
}

/// Weights, configs, tokenizers, and voice bundles for voice model snapshots.
///
/// Unlike MLX snapshots, these repos ship large `.safetensors` weights, tokenizer
/// models, and occasional bundles (`.tgz`) — not a pure JSON+safetensors layout.
fn is_voice_snapshot_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if name.starts_with('.') || name == "license" {
        return false;
    }
    if lower.contains("/figures/")
        || lower.starts_with("figures/")
        || lower.ends_with(".md")
        || lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".svg")
        || lower.ends_with(".ds_store")
    {
        return false;
    }
    lower.ends_with(".safetensors")
        || lower.ends_with(".pt")
        || lower.ends_with(".pth")
        || lower.ends_with(".bin")
        || lower.ends_with(".json")
        || lower.ends_with(".model")
        || lower.ends_with(".tiktoken")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".wav")
        || lower.ends_with(".npz")
}

/// List files needed for a local MLX snapshot download.
pub async fn list_mlx_snapshot_files(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: &str,
) -> anyhow::Result<Vec<RepoFile>> {
    let files = list_repo_files(client, data_dir, repo_id, revision).await?;
    Ok(files
        .into_iter()
        .filter(|file| is_mlx_snapshot_file(&file.path))
        .collect())
}

/// List files needed for a vLLM-Omni voice snapshot download.
pub async fn list_voice_snapshot_files(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: &str,
) -> anyhow::Result<Vec<RepoFile>> {
    let files = list_repo_files(client, data_dir, repo_id, revision).await?;
    Ok(files
        .into_iter()
        .filter(|file| is_voice_snapshot_file(&file.path))
        .collect())
}

/// Fish MLX community snapshots bundle custom Python shims/encoders (`audio_encoder.py`,
/// `fish_mel.py`, `fish_omni_shim.py`) and Jinja chat templates alongside MLX safetensors.
fn is_fish_mlx_snapshot_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.contains("__pycache__/") || lower.ends_with(".pyc") {
        return false;
    }
    if is_voice_snapshot_file(path) {
        return true;
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if name.starts_with('.') {
        return false;
    }
    lower.ends_with(".py") || lower.ends_with(".jinja")
}

/// List files needed for a Fish Realtime1-Mini MLX snapshot download.
pub async fn list_fish_mlx_snapshot_files(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
    revision: &str,
) -> anyhow::Result<Vec<RepoFile>> {
    let files = list_repo_files(client, data_dir, repo_id, revision).await?;
    Ok(files
        .into_iter()
        .filter(|file| is_fish_mlx_snapshot_file(&file.path))
        .collect())
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelTrust {
    pub repo_id: String,
    pub gated: bool,
    pub license: Option<String>,
    pub remote_code: bool,
    pub requires_acknowledgement: bool,
}

/// Hub metadata used for license and remote-code acknowledgement before download.
pub async fn model_trust(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
    repo_id: &str,
) -> anyhow::Result<ModelTrust> {
    crate::models_store::validate_repo_id(repo_id)?;
    let url = format!("https://huggingface.co/api/models/{repo_id}");
    let value: Value = hf_auth::apply_auth(client.get(url), data_dir)
        .send()
        .await
        .context("contact Hugging Face model API")?
        .error_for_status()
        .context("Hugging Face model request failed")?
        .json()
        .await
        .context("decode Hugging Face model response")?;

    let gated = value
        .get("gated")
        .is_some_and(|gated| gated == &Value::Bool(true) || gated.as_str().is_some());
    let license = value
        .get("license")
        .or_else(|| value.pointer("/cardData/license"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            value
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find(|tag| tag.starts_with("license:"))
                .map(|tag| tag.trim_start_matches("license:").to_owned())
        });
    let tags = value
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    let remote_code = tags.iter().any(|tag| {
        matches!(
            tag.as_str(),
            "transformers" | "pytorch" | "safetensors" | "custom_code"
        )
    });
    let requires_acknowledgement = gated || license.is_some() || remote_code;

    Ok(ModelTrust {
        repo_id: repo_id.to_owned(),
        gated,
        license,
        remote_code,
        requires_acknowledgement,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn whisper_weights_are_ggml_bins_and_ggufs_only() {
        assert!(is_whisper_weight("ggml-large-v3-turbo.bin"));
        assert!(is_whisper_weight("models/ggml-tiny.en-q5_1.bin"));
        assert!(is_whisper_weight("whisper-small.gguf"));
        assert!(!is_whisper_weight("ggml-base-encoder.mlmodelc.zip"));
        assert!(!is_whisper_weight("ggml-base-encoder-openvino.bin"));
        assert!(!is_whisper_weight("ggml-base-encoder-openvino.xml"));
        assert!(!is_whisper_weight("pytorch_model.bin"));
    }

    #[test]
    fn readme_summary_strips_frontmatter_and_headings() {
        let readme = "---\nlicense: apache-2.0\ntags:\n- text-generation\n---\n\n# My Model\n\n![badge](x.png)\n\nThis model is a fine-tune for helpful chat. It handles tools well.\n\nMore details below.";
        let summary = readme_summary(readme);
        assert!(summary.starts_with("This model is a fine-tune"));
        assert!(!summary.contains('#'));
        assert!(!summary.contains("license"));
    }

    #[test]
    fn weight_estimates_follow_dtypes_and_packed_quantization() {
        let half = json!({ "safetensors": { "parameters": { "BF16": 1_000, "F32": 10 } } });
        assert_eq!(safetensors_weight_bytes(&half), Some(2_040));
        for key in ["quantization_config", "quantization"] {
            let packed = json!({
                "config": { key: { "bits": 4 } },
                "safetensors": { "parameters": { "U32": 1_000, "BF16": 10 } }
            });
            assert_eq!(safetensors_weight_bytes(&packed), Some(520));
        }
        assert_eq!(safetensors_weight_bytes(&json!({})), None);
        assert_eq!(
            safetensors_weight_bytes(&json!({ "safetensors": { "parameters": {} } })),
            None
        );
    }

    /// Talks to the real Hub, which has rejected fields it once accepted.
    #[tokio::test]
    #[ignore = "needs network access"]
    async fn live_search_returns_models_for_each_engine() {
        let client = reqwest::Client::new();
        let dir = tempfile::tempdir().unwrap();
        for engine in ["mlx-lm", "mlx-vlm", "llama.cpp", "whisper.cpp"] {
            let term = if engine == "whisper.cpp" {
                "whisper"
            } else {
                "qwen"
            };
            for q in [None, Some(term.to_owned())] {
                let query = SearchQuery {
                    q: q.clone(),
                    engine: Some(engine.to_owned()),
                    limit: None,
                };
                let models = search(&client, dir.path(), query).await.unwrap();
                println!("{engine} {q:?}: {} models", models.len());
                for model in models.iter().take(2) {
                    println!("  {} {:?}", model.id, model.estimated_memory_bytes);
                }
                assert!(!models.is_empty(), "{engine} {q:?}");
            }
        }
    }

    #[test]
    fn single_quant_repos_are_detected() {
        assert!(looks_like_single_quant("bartowski/Qwen2.5-7B-Q4_K_M-GGUF"));
        assert!(looks_like_single_quant("someone/Model-IQ4_XS-GGUF"));
        assert!(looks_like_single_quant("author/Model-f16-GGUF"));
        // Family repos that hold many quants are kept.
        assert!(!looks_like_single_quant(
            "bartowski/Qwen2.5-7B-Instruct-GGUF"
        ));
        assert!(!looks_like_single_quant(
            "unsloth/Llama-3.3-70B-Instruct-GGUF"
        ));
    }

    #[test]
    fn recursive_tree_results_keep_nested_gguf_files() {
        let files = repo_files_from_tree(vec![
            json!({ "type": "directory", "path": "gguf", "size": 0 }),
            json!({
                "type": "file",
                "path": "gguf/neutrino-8b-fv5.gguf",
                "size": 4_093_015_136_u64,
                "lfs": {
                    "oid": "1c13a34360b2531d28821fb6aee41708f99a040215a2522af37213c6c8c87211"
                }
            }),
        ])
        .collect::<Vec<_>>();

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "gguf/neutrino-8b-fv5.gguf");
        assert_eq!(files[0].size, Some(4_093_015_136));
        assert_eq!(
            files[0].sha256.as_deref(),
            Some("1c13a34360b2531d28821fb6aee41708f99a040215a2522af37213c6c8c87211")
        );
    }

    #[test]
    fn tree_pagination_selects_only_the_next_link() {
        let header = concat!(
            "<https://huggingface.co/previous>; rel=\"prev\", ",
            "<https://huggingface.co/next?cursor=abc>; rel=\"next\""
        );
        assert_eq!(
            next_link(header),
            Some("https://huggingface.co/next?cursor=abc")
        );
        assert_eq!(
            next_link("<https://huggingface.co/last>; rel=\"prev\""),
            None
        );
    }

    #[test]
    fn voice_snapshot_keeps_weights_voices_and_tokenizers() {
        assert!(is_voice_snapshot_file("model.safetensors"));
        assert!(is_voice_snapshot_file("config.json"));
        assert!(is_voice_snapshot_file("tokenizer.model"));
        assert!(is_voice_snapshot_file("voices.tgz"));
        assert!(!is_voice_snapshot_file("README.md"));
        assert!(!is_voice_snapshot_file("figures/results.png"));
        assert!(!is_mlx_snapshot_file("voices.tgz"));
    }

    #[test]
    fn engine_compatibility_is_a_hard_filter() {
        assert!(compatible(&["gguf".into()], "llama.cpp"));
        assert!(!compatible(&["mlx".into()], "llama.cpp"));
        assert!(compatible(
            &["mlx".into(), "text-generation".into()],
            "mlx-lm"
        ));
        assert!(compatible(&["mlx".into(), "fish_omni".into()], "fish-mlx"));
        assert!(!compatible(
            &["mlx".into(), "text-generation".into()],
            "fish-mlx"
        ));
        assert!(!compatible(
            &["safetensors".into(), "text-generation".into()],
            "fish-mlx"
        ));
        assert!(!compatible(
            &["mlx".into(), "image-text-to-text".into()],
            "mlx-lm"
        ));
        assert!(compatible(
            &["mlx".into(), "image-text-to-text".into()],
            "mlx-vlm"
        ));
        assert!(!compatible(
            &["mlx".into(), "text-generation".into()],
            "mlx-vlm"
        ));
    }

    #[test]
    fn extracts_only_sha256_lfs_object_ids() {
        let sha = "645473886d7dbb0103f84c563c798f7b0867293d919752d4d6be6a432b0bc988";
        assert_eq!(
            lfs_sha256(&serde_json::json!({ "lfs": { "oid": sha } })).as_deref(),
            Some(sha)
        );
        assert_eq!(
            lfs_sha256(&serde_json::json!({ "lfs": { "oid": "git-sha-is-not-enough" } })),
            None
        );
    }

    #[test]
    fn gguf_counts_from_one_file_do_not_stand_in_for_the_model() {
        let repo = |total: u64, files: &[&str]| {
            let siblings: Vec<_> = files.iter().map(|f| json!({ "rfilename": f })).collect();
            json!({ "gguf": { "total": total, "architecture": "qwen4exp" }, "siblings": siblings })
        };
        // The first shard of a split model, and an adapter beside the full files.
        let split = repo(
            26_817_024,
            &["M-IQ2-00001-of-00002.gguf", "M-IQ2-00002-of-00002.gguf"],
        );
        assert_eq!(
            gguf_parameter_count(&split, "org/M-35B-GGUF"),
            Some(35_000_000_000)
        );
        assert_eq!(gguf_parameter_count(&split, "org/M-Flash-GGUF"), None);
        let beside = repo(4_521_984, &["M-LoRA.gguf", "M-Q4_K_M.gguf"]);
        assert_eq!(
            gguf_parameter_count(&beside, "org/M-35B-GGUF"),
            Some(35_000_000_000)
        );
        // Repositories that really are small keep their own count.
        let adapter = repo(18_513_920, &["m-lora.gguf"]);
        assert_eq!(
            gguf_parameter_count(&adapter, "org/M-35B-Browser"),
            Some(18_513_920)
        );
        let small = repo(239_090_433, &["asr-Q8_0.gguf"]);
        assert_eq!(
            gguf_parameter_count(&small, "org/ASR-GGUF"),
            Some(239_090_433)
        );
        // A plausible count wins over the rounded name.
        let whole = repo(35_100_000_000, &["M-Q4_K_M.gguf"]);
        assert_eq!(
            gguf_parameter_count(&whole, "org/M-35B-GGUF"),
            Some(35_100_000_000)
        );
    }

    #[test]
    fn estimates_only_standalone_parameter_labels() {
        assert_eq!(parameter_label("org/Model-1.5B-GGUF"), Some(1_500_000_000));
        assert_eq!(parameter_label("org/Model-32b-128K"), Some(32_000_000_000));
        assert_eq!(parameter_label("org/Model-500M-GGUF"), Some(500_000_000));
        assert_eq!(
            parameter_label("org/Mixtral-8x7B-GGUF"),
            Some(56_000_000_000)
        );
        assert_eq!(parameter_label("org/Model-7B.gguf"), Some(7_000_000_000));
        assert_eq!(parameter_label("org/Model-Q4_K_M-128K"), None);
    }

    #[test]
    fn infers_capabilities_from_hub_tags() {
        let caps = infer_hub_capabilities(&[
            "gguf".into(),
            "image-text-to-text".into(),
            "tool-use".into(),
            "reasoning".into(),
        ]);
        assert!(caps.vision);
        assert!(caps.tools);
        assert!(caps.reasoning);
        assert!(caps.input_modalities.contains(&"image".to_owned()));
        assert!(caps.compatible_engines.contains(&"llama.cpp".to_owned()));
        assert!(!caps.compatible_engines.contains(&"personaplex".to_owned()));

        let video = infer_hub_capabilities(&["diffusers".into(), "text-to-video".into()]);
        assert!(video.video_generation);
        assert!(video.output_modalities.contains(&"video".to_owned()));
        assert!(!video.compatible_engines.contains(&"personaplex".to_owned()));
    }
}
