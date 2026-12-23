//! Estimate where GGUF weights will live across GPU memory, RAM, and SSD.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::{
    gguf_meta::{self, TensorLayout},
    hardware::HardwareInfo,
    model_settings::TextProfile,
    runtime_settings::{FlashAttention, RuntimeSettings, RuntimeTarget},
};

/// Models llama.cpp turned flash attention off for, which it only reports
/// while loading. Kept until the daemon stops, as a new engine may differ.
static NO_FLASH_ATTENTION: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// Remember whether llama.cpp could use flash attention for this model.
pub(crate) fn note_flash_attention(model: &Path, available: bool) {
    let mut models = NO_FLASH_ATTENTION
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if available {
        models.remove(model);
    } else {
        models.insert(model.to_owned());
    }
}

pub(crate) fn lacks_flash_attention(model: &Path) -> bool {
    NO_FLASH_ATTENTION
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(model)
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerBytes {
    pub non_expert_bytes: u64,
    pub expert_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacementSummary {
    pub model_name: String,
    pub readable: bool,
    pub file_bytes: Option<u64>,
    pub total_bytes: u64,
    pub other_bytes: u64,
    pub engram_bytes: u64,
    pub block_count: Option<u32>,
    pub head_count: Option<u32>,
    /// llama.cpp was seen turning flash attention off for this model.
    pub no_flash_attention: bool,
    pub layers: Vec<LayerBytes>,
    pub moe: bool,
    pub engram: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PlacementPlan {
    pub engine: &'static str,
    pub moe: bool,
    pub total_bytes: Option<u64>,
    pub gpu_bytes: Option<u64>,
    pub ram_bytes: Option<u64>,
    pub ssd_bytes: Option<u64>,
    pub gpu_budget_bytes: Option<u64>,
    pub ram_budget_bytes: Option<u64>,
    pub gpu_layers: i32,
    pub n_cpu_moe: Option<u32>,
    pub moe_cache_bytes: Option<u64>,
    pub engram_offload: bool,
    pub speed: Option<String>,
    pub warning: Option<String>,
}

/// Assign tensor byte spans to model blocks and expert/non-expert weights.
pub fn summarize_layout(layout: &TensorLayout, model_name: impl Into<String>) -> PlacementSummary {
    let mut summary = PlacementSummary {
        model_name: model_name.into(),
        readable: true,
        block_count: layout
            .block_count
            .filter(|count| *count > 0 && *count <= 100_000),
        head_count: layout.head_count,
        ..PlacementSummary::default()
    };
    let mut blocks = BTreeMap::<u32, LayerBytes>::new();
    for tensor in &layout.tensors {
        summary.total_bytes = summary.total_bytes.saturating_add(tensor.bytes);
        let name = &tensor.name;
        if name.contains("per_layer_token_embd") {
            summary.engram = true;
            summary.engram_bytes = summary.engram_bytes.saturating_add(tensor.bytes);
            continue;
        }
        let Some((index, suffix)) = parse_block_tensor(name) else {
            summary.other_bytes = summary.other_bytes.saturating_add(tensor.bytes);
            continue;
        };
        let layer = blocks.entry(index).or_default();
        if suffix.contains("_exps") && !suffix.contains("_shexp") {
            layer.expert_bytes = layer.expert_bytes.saturating_add(tensor.bytes);
            summary.moe = true;
        } else {
            layer.non_expert_bytes = layer.non_expert_bytes.saturating_add(tensor.bytes);
        }
    }
    if summary.block_count.is_none() {
        summary.block_count = blocks.last_key_value().map(|(index, _)| index + 1);
    }
    if let Some(count) = summary.block_count {
        summary.layers.resize(count as usize, LayerBytes::default());
    }
    for (index, layer) in blocks {
        if let Some(destination) = summary.layers.get_mut(index as usize) {
            destination.non_expert_bytes = layer.non_expert_bytes;
            destination.expert_bytes = layer.expert_bytes;
        }
    }
    summary
}

fn parse_block_tensor(name: &str) -> Option<(u32, &str)> {
    let suffix = name.strip_prefix("blk.")?;
    let (index, suffix) = suffix.split_once('.')?;
    let index = index.parse().ok()?;
    (index <= 100_000).then_some((index, suffix))
}

/// Load and cache a GGUF layout by path, length, and modification time.
pub fn cached_layout(path: &Path) -> Option<TensorLayout> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
    let key = (path.to_path_buf(), metadata.len(), modified);
    type CacheKey = (PathBuf, u64, SystemTime);
    type Cache = Mutex<HashMap<CacheKey, TensorLayout>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(layout) = cache.get(&key) {
        return Some(layout.clone());
    }
    let layout = gguf_meta::read_tensor_layout(path).ok()?;
    cache.retain(|(cached_path, _, _), _| cached_path != path);
    cache.insert(key, layout.clone());
    Some(layout)
}

/// Make a summary which preserves the legacy file-size placement when layout
/// parsing fails.
pub fn summarize_path(path: &Path) -> PlacementSummary {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("This model")
        .to_owned();
    let file_bytes = std::fs::metadata(path).ok().map(|metadata| metadata.len());
    match cached_layout(path) {
        Some(layout) => {
            let mut summary = summarize_layout(&layout, name);
            summary.file_bytes = file_bytes;
            summary.no_flash_attention = lacks_flash_attention(path);
            summary
        }
        None => {
            let file_bytes = file_bytes.map(|_| {
                crate::models_store::sibling_gguf_shards(path)
                    .iter()
                    .filter_map(|shard| std::fs::metadata(shard).ok())
                    .fold(0u64, |total, metadata| total.saturating_add(metadata.len()))
            });
            PlacementSummary {
                model_name: name,
                readable: false,
                file_bytes,
                block_count: crate::llama::gguf_block_count(path),
                ..PlacementSummary::default()
            }
        }
    }
}

/// GPU memory attention scores need when flash attention is off.
///
/// Without it, llama.cpp keeps a score for every head, context position and
/// batch token, three times over. Measured on Inkling 2 Mini, this is within
/// 10% of the real growth at 4k and 16k contexts and batches of 256 and 512.
fn attention_scores_bytes(
    summary: &PlacementSummary,
    settings: &RuntimeSettings,
    profile: Option<&TextProfile>,
) -> u64 {
    let flash_attention = profile
        .and_then(|profile| profile.flash_attention)
        .map_or(settings.flash_attention, FlashAttention::from);
    let off = match flash_attention {
        FlashAttention::Off => true,
        FlashAttention::Auto => summary.no_flash_attention,
        FlashAttention::On => false,
    };
    let Some(heads) = summary.head_count.filter(|_| off) else {
        return 0;
    };
    let context = profile
        .and_then(|profile| profile.context_size)
        .unwrap_or(settings.context_size);
    let batch = profile
        .and_then(|profile| profile.batch_size)
        .unwrap_or(settings.batch_size);
    let micro_batch = profile
        .and_then(|profile| profile.ubatch_size)
        .unwrap_or(512)
        .min(batch);
    u64::from(context)
        .saturating_mul(u64::from(micro_batch))
        .saturating_mul(u64::from(heads).saturating_mul(12).saturating_add(8))
}

/// Resolve the automatic and pinned placement policy without side effects.
pub fn plan_placement(
    summary: &PlacementSummary,
    hardware: &HardwareInfo,
    settings: &RuntimeSettings,
    profile: Option<&TextProfile>,
    target: RuntimeTarget,
) -> anyhow::Result<PlacementPlan> {
    // A limit the user set is kept as it is; the automatic one makes room.
    let attention_scores = attention_scores_bytes(summary, settings, profile);
    let gpu_budget = if target == RuntimeTarget::Cpu {
        Some(0)
    } else {
        profile
            .and_then(|profile| profile.gpu_memory_gib)
            .map(gib_to_bytes)
            .or_else(|| {
                hardware
                    .gpu_offload_memory_bytes
                    .map(|bytes| (bytes.saturating_mul(3) / 4).saturating_sub(attention_scores))
            })
            .or(Some(0))
    };
    let ram_budget = profile
        .and_then(|profile| profile.ram_memory_gib)
        .map(gib_to_bytes)
        .or_else(|| {
            hardware
                .memory_bytes
                .map(|bytes| bytes.saturating_mul(85) / 100)
        });
    let unified_gpu_budget = (hardware.os == "macos" && target == RuntimeTarget::Metal)
        .then(|| {
            profile
                .and_then(|profile| profile.gpu_memory_gib)
                .map(gib_to_bytes)
                .or_else(|| {
                    hardware
                        .memory_bytes
                        .map(|bytes| (bytes.saturating_mul(3) / 4).saturating_sub(attention_scores))
                })
        })
        .flatten();

    let selected_layers = profile
        .and_then(|profile| profile.gpu_layers)
        .unwrap_or(settings.gpu_layers);
    let mut metal_layers = selected_layers;
    let mut metal_cpu_moe = profile.and_then(|profile| profile.n_cpu_moe);
    if unified_gpu_budget.is_some() {
        let mut args = profile.into_iter().flat_map(|profile| &profile.extra_args);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--cpu-moe" | "-cmoe" => {
                    let count = summary.block_count.unwrap_or(summary.layers.len() as u32);
                    metal_cpu_moe = Some(count.max(metal_cpu_moe.unwrap_or_default()));
                }
                "--n-cpu-moe" | "-ncmoe" => {
                    if let Some(count) = args.next().and_then(|count| count.parse::<u32>().ok()) {
                        metal_cpu_moe = Some(count.max(metal_cpu_moe.unwrap_or_default()));
                    }
                }
                "--n-gpu-layers" | "--gpu-layers" | "-ngl" => {
                    if let Some(layers) = args.next().and_then(|layers| match layers.as_str() {
                        "auto" => Some(-1),
                        "all" => Some(-2),
                        count => count.parse().ok(),
                    }) {
                        metal_layers = layers;
                    }
                }
                _ => {}
            }
        }
    }
    let metal_layers_pinned = metal_layers != -1;
    let metal_placement_pinned = metal_layers_pinned || metal_cpu_moe.is_some();
    let pinned_metal_overflow = |gpu| -> anyhow::Result<()> {
        if unified_gpu_budget.is_some()
            && metal_layers_pinned
            && let Some(memory) = hardware.memory_bytes
            && gpu > memory
        {
            anyhow::bail!(
                "{} has {} GiB pinned to Metal, above the {} GiB of unified memory. Lower the GPU layers or remove the pinned placement to allow automatic SSD streaming.",
                summary.model_name,
                format_gib(gpu),
                format_gib(memory),
            );
        }
        Ok(())
    };
    if !summary.readable
        && let Some(total) = summary.file_bytes
        && (target == RuntimeTarget::Cpu && ram_budget.is_some_and(|budget| total > budget)
            || !metal_placement_pinned && unified_gpu_budget.is_some_and(|budget| total > budget))
    {
        let estimated = PlacementSummary {
            model_name: summary.model_name.clone(),
            readable: true,
            total_bytes: total,
            other_bytes: total,
            ..PlacementSummary::default()
        };
        return plan_placement(&estimated, hardware, settings, profile, target);
    }

    if !summary.readable {
        let gpu_layers = if target == RuntimeTarget::Cpu {
            0
        } else if let Some(value) = profile.and_then(|profile| profile.gpu_layers) {
            value
        } else if settings.target != RuntimeTarget::Auto || settings.gpu_layers != -1 {
            settings.gpu_layers
        } else {
            crate::llama::automatic_gpu_layers(
                target,
                summary.file_bytes,
                summary.block_count,
                hardware,
            )
        };
        if (metal_layers == -2
            || summary
                .block_count
                .is_some_and(|count| metal_layers > count as i32))
            && metal_cpu_moe.unwrap_or_default() == 0
            && let Some(total) = summary.file_bytes
        {
            pinned_metal_overflow(total)?;
        }
        return Ok(PlacementPlan {
            engine: "llama.cpp",
            moe: false,
            total_bytes: None,
            gpu_bytes: None,
            ram_bytes: None,
            ssd_bytes: None,
            gpu_budget_bytes: gpu_budget,
            ram_budget_bytes: ram_budget,
            gpu_layers,
            n_cpu_moe: profile.and_then(|profile| profile.n_cpu_moe),
            moe_cache_bytes: None,
            engram_offload: false,
            speed: None,
            warning: None,
        });
    }

    let total = summary.total_bytes;
    let gpu_capacity = gpu_budget.unwrap_or_default();
    let ram_capacity = ram_budget.unwrap_or_default();
    let layer_count = summary.block_count.unwrap_or(0);
    let user_pinned = settings.target != RuntimeTarget::Auto
        || settings.gpu_layers != -1
        || profile
            .is_some_and(|profile| profile.gpu_layers.is_some() || profile.n_cpu_moe.is_some());
    // PLE/Engram is used like backbone state, not like a routed expert. Keep
    // it beside the backbone when both fit; otherwise let llama.cpp read its
    // rows lazily from the host mapping instead of evicting the whole backbone.
    let engram_offload = summary.engram_bytes > 0
        && summary
            .other_bytes
            .saturating_add(summary.engram_bytes)
            .saturating_add(
                summary
                    .layers
                    .iter()
                    .map(|layer| layer.non_expert_bytes)
                    .sum::<u64>(),
            )
            > unified_gpu_budget.unwrap_or(gpu_capacity);

    let (
        gpu_layers,
        initial_n_cpu_moe,
        gpu_weight_bytes,
        initial_ram_bytes,
        initial_ssd_bytes,
        effective_gpu_budget,
    ) = if let Some(pool) = unified_gpu_budget {
        let (layers, cpu_moe) = if metal_placement_pinned {
            (metal_layers, metal_cpu_moe)
        } else if total > pool {
            unified_offload(summary, pool, engram_offload)
        } else {
            (-1, None)
        };
        let gpu = calculate_gpu_bytes(summary, layers, cpu_moe, engram_offload);
        pinned_metal_overflow(gpu)?;
        let cpu = total.saturating_sub(gpu);
        // CPU mappings and Metal allocations share the same physical RAM.
        let ram = cpu.min(ram_budget.unwrap_or(pool).saturating_sub(gpu));
        (layers, cpu_moe, gpu, ram, cpu - ram, pool)
    } else {
        let (layers, cpu_moe) = if user_pinned {
            (
                if target == RuntimeTarget::Cpu {
                    0
                } else {
                    selected_layers
                },
                profile.and_then(|profile| profile.n_cpu_moe),
            )
        } else if total <= gpu_capacity {
            (-1, None)
        } else if summary.moe {
            let non_expert = summary
                .other_bytes
                .saturating_add(if engram_offload {
                    0
                } else {
                    summary.engram_bytes
                })
                .saturating_add(
                    summary
                        .layers
                        .iter()
                        .map(|layer| layer.non_expert_bytes)
                        .sum::<u64>(),
                );
            if non_expert <= gpu_capacity {
                let device_weights = if engram_offload {
                    total.saturating_sub(summary.engram_bytes)
                } else {
                    total
                };
                let mut experts_on_cpu = 0u64;
                let mut count = 0u32;
                while count < layer_count
                    && device_weights.saturating_sub(experts_on_cpu) > gpu_capacity
                {
                    experts_on_cpu = experts_on_cpu.saturating_add(
                        summary
                            .layers
                            .get(count as usize)
                            .map_or(0, |layer| layer.expert_bytes),
                    );
                    count += 1;
                }
                (-1, Some(count))
            } else {
                let layers = if non_expert == 0 || layer_count == 0 {
                    0
                } else {
                    (u64::from(layer_count)
                        .saturating_mul(gpu_capacity)
                        .checked_div(non_expert)
                        .unwrap_or_default())
                    .min(u64::from(layer_count)) as i32
                };
                (layers, Some(layer_count))
            }
        } else if gpu_capacity == 0 || total == 0 || layer_count == 0 {
            (0, None)
        } else {
            let layers = (u64::from(layer_count)
                .saturating_mul(gpu_capacity)
                .checked_div(total)
                .unwrap_or_default())
            .clamp(1, u64::from(layer_count));
            (layers as i32, None)
        };
        let gpu = calculate_gpu_bytes(summary, layers, cpu_moe, engram_offload);
        let cpu = total.saturating_sub(gpu);
        let ram = cpu.min(ram_capacity);
        let ssd = cpu.saturating_sub(ram);
        (layers, cpu_moe, gpu, ram, ssd, gpu_capacity)
    };

    // An integrated GPU shares RAM with the CPU, so a cache only duplicates experts.
    let moe_cache_allowed = !hardware.integrated_gpu()
        && profile.and_then(|profile| profile.split_mode.as_deref()) != Some("tensor")
        && !profile.is_some_and(|profile| {
            profile
                .extra_args
                .iter()
                .any(|arg| arg == "--moe-cache-mib" || arg.starts_with("--moe-cache-mib="))
        });
    let initial = InitialPlacement {
        gpu_layers,
        n_cpu_moe: initial_n_cpu_moe,
        engram_offload,
        moe_cache_allowed,
        gpu_weight_bytes,
        ram_bytes: initial_ram_bytes,
        ssd_bytes: initial_ssd_bytes,
        gpu_budget: effective_gpu_budget,
    };
    let (n_cpu_moe, moe_cache_bytes, gpu_bytes, ram_bytes, ssd_bytes) =
        budget_moe_cache(summary, ram_budget, unified_gpu_budget, initial);

    let mut warning = None;
    if ssd_bytes > 0 {
        if profile.and_then(|profile| profile.ssd_streaming) == Some(false) {
            anyhow::bail!(
                "{} needs {} GiB more than the GPU and RAM budgets allow. Turn on SSD streaming or choose a smaller quant.",
                summary.model_name,
                format_gib(ssd_bytes)
            );
        }
        let text = if summary.moe {
            let weights = if engram_offload {
                "expert and Engram weights"
            } else {
                "expert weights"
            };
            format!(
                "About {} GiB of {weights} will be read from the SSD as needed. Speed depends on the disk.",
                format_gib(ssd_bytes)
            )
        } else {
            format!(
                "About {} GiB will be read from the SSD for every token. Expect well under 1 token/s.",
                format_gib(ssd_bytes)
            )
        };
        let suffix = profile
            .is_some_and(|profile| profile.mlock == Some(true) || profile.no_mmap == Some(true));
        warning = Some(if suffix {
            format!("{text} mlock/no-mmap are off because the model doesn't fit in RAM.")
        } else {
            text
        });
    }
    let cpu_bytes = total.saturating_sub(gpu_bytes);
    let speed = if cpu_bytes == 0 {
        "gpu"
    } else if ssd_bytes == 0 {
        "partial_offload"
    } else {
        "ssd_streaming"
    };
    Ok(PlacementPlan {
        engine: "llama.cpp",
        moe: summary.moe,
        total_bytes: Some(total),
        gpu_bytes: Some(gpu_bytes),
        ram_bytes: Some(ram_bytes),
        ssd_bytes: Some(ssd_bytes),
        gpu_budget_bytes: Some(effective_gpu_budget),
        ram_budget_bytes: ram_budget,
        gpu_layers,
        n_cpu_moe,
        moe_cache_bytes: Some(moe_cache_bytes),
        engram_offload,
        speed: Some(speed.to_owned()),
        warning,
    })
}

#[derive(Clone, Copy)]
struct InitialPlacement {
    gpu_layers: i32,
    n_cpu_moe: Option<u32>,
    engram_offload: bool,
    moe_cache_allowed: bool,
    gpu_weight_bytes: u64,
    ram_bytes: u64,
    ssd_bytes: u64,
    gpu_budget: u64,
}

fn budget_moe_cache(
    summary: &PlacementSummary,
    ram_budget: Option<u64>,
    unified_gpu_budget: Option<u64>,
    initial: InitialPlacement,
) -> (Option<u32>, u64, u64, u64, u64) {
    const MIB: u64 = 1024 * 1024;

    let unchanged = || {
        (
            initial.n_cpu_moe,
            0,
            initial.gpu_weight_bytes,
            initial.ram_bytes,
            initial.ssd_bytes,
        )
    };
    // A separate device cache would duplicate weights in unified memory and
    // reduce the resident model set. On discrete GPUs it instead turns spare
    // VRAM into a hot-expert tier and avoids repeated RAM/SSD transfers.
    if unified_gpu_budget.is_some() || initial.gpu_layers == 0 || !initial.moe_cache_allowed {
        return unchanged();
    }
    let Some(mut cpu_moe) = initial.n_cpu_moe.filter(|count| *count > 0) else {
        return unchanged();
    };
    let layer_count = summary.block_count.unwrap_or(summary.layers.len() as u32);
    let expert_bytes = summary.layers.iter().fold(0u64, |total, layer| {
        total.saturating_add(layer.expert_bytes)
    });
    // Upstream recommends roughly 10% of the experts as a starting cache. Cap
    // it at 10% of the device budget as well, then reserve actual room by
    // moving another expert layer to the host if necessary.
    let mut cache = (expert_bytes / 10).min(initial.gpu_budget / 10) / MIB * MIB;
    if cache == 0 {
        return unchanged();
    }
    let mut gpu_weights = initial.gpu_weight_bytes;
    while gpu_weights.saturating_add(cache) > initial.gpu_budget && cpu_moe < layer_count {
        cpu_moe += 1;
        gpu_weights = calculate_gpu_bytes(
            summary,
            initial.gpu_layers,
            Some(cpu_moe),
            initial.engram_offload,
        );
    }
    // Offloading is quantized to whole expert layers. Reuse the space freed by
    // the last layer for additional hot experts instead of leaving VRAM idle.
    cache = initial.gpu_budget.saturating_sub(gpu_weights) / MIB * MIB;
    if cache == 0 {
        return unchanged();
    }

    let gpu_bytes = gpu_weights.saturating_add(cache);
    let cpu_bytes = summary.total_bytes.saturating_sub(gpu_weights);
    let ram_bytes = if let Some(pool) = unified_gpu_budget {
        cpu_bytes.min(ram_budget.unwrap_or(pool).saturating_sub(gpu_bytes))
    } else {
        cpu_bytes.min(ram_budget.unwrap_or_default())
    };
    let ssd_bytes = cpu_bytes.saturating_sub(ram_bytes);
    (Some(cpu_moe), cache, gpu_bytes, ram_bytes, ssd_bytes)
}

fn unified_offload(
    summary: &PlacementSummary,
    budget: u64,
    engram_offload: bool,
) -> (i32, Option<u32>) {
    // Only CPU-mapped weights can be paged out. Prefer placing routed experts
    // there first to keep the attention and shared weights on Metal.
    let count = summary.block_count.unwrap_or(summary.layers.len() as u32);
    let experts = summary.moe.then_some(count);
    if calculate_gpu_bytes(summary, -1, experts, engram_offload) <= budget {
        let host_engram = if engram_offload {
            summary.engram_bytes
        } else {
            0
        };
        let first_fit = (0..=count)
            .scan(
                summary.total_bytes.saturating_sub(host_engram),
                |bytes, prefix| {
                    if let Some(layer) = prefix
                        .checked_sub(1)
                        .and_then(|i| summary.layers.get(i as usize))
                    {
                        *bytes = bytes.saturating_sub(layer.expert_bytes);
                    }
                    Some((*bytes, prefix))
                },
            )
            .find(|(bytes, _)| *bytes <= budget)
            .map(|(_, prefix)| prefix);
        if let Some(first_fit) = first_fit {
            return (-1, Some(first_fit));
        }
    }
    let mut bytes = 0u64;
    let layers = summary
        .layers
        .iter()
        .rev()
        .take_while(|layer| {
            bytes = bytes.saturating_add(layer.non_expert_bytes);
            bytes <= budget
        })
        .count();
    (layers as i32, experts)
}

fn calculate_gpu_bytes(
    summary: &PlacementSummary,
    gpu_layers: i32,
    n_cpu_moe: Option<u32>,
    engram_offload: bool,
) -> u64 {
    let count = summary.block_count.unwrap_or(summary.layers.len() as u32);
    let all_layers = matches!(gpu_layers, -2 | -1) || gpu_layers > count as i32;
    let selected = if matches!(gpu_layers, -2 | -1) {
        count
    } else {
        gpu_layers.clamp(0, count as i32) as u32
    };
    let first_gpu_layer = count.saturating_sub(selected);
    let cpu_experts = n_cpu_moe.unwrap_or_default();
    let mut gpu = if all_layers {
        summary.other_bytes.saturating_add(if engram_offload {
            0
        } else {
            summary.engram_bytes
        })
    } else {
        0
    };
    for index in first_gpu_layer..count {
        if let Some(layer) = summary.layers.get(index as usize) {
            gpu = gpu.saturating_add(layer.non_expert_bytes);
            if index >= cpu_experts {
                gpu = gpu.saturating_add(layer.expert_bytes);
            }
        }
    }
    gpu.min(summary.total_bytes)
}

fn gib_to_bytes(gib: f32) -> u64 {
    (f64::from(gib) * GIB).round() as u64
}

fn format_gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB)
}

pub fn mlx_memory_warning(model_bytes: u64, memory_budget_bytes: u64) -> Option<String> {
    (model_bytes > memory_budget_bytes).then(|| {
        format!(
            "This MLX model needs {:.1} GB but about {:.1} GB of unified memory is available to the GPU. MLX can't offload; the GGUF build of this model on llama.cpp can stream from the SSD.",
            model_bytes as f64 / GIB,
            memory_budget_bytes as f64 / GIB
        )
    })
}

pub(crate) fn ensure_mlx_model_fits(path: &Path, memory_bytes: Option<u64>) -> anyhow::Result<()> {
    let Some(memory_bytes) = memory_bytes.filter(|bytes| *bytes > 0) else {
        return Ok(());
    };
    let model_bytes = std::fs::read_dir(path)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|weight| {
            weight.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("safetensors") || ext.eq_ignore_ascii_case("npz")
            })
        })
        .filter_map(|weight| {
            std::fs::metadata(weight)
                .ok()
                .filter(|metadata| metadata.is_file())
        })
        .fold(0u64, |bytes, metadata| bytes.saturating_add(metadata.len()));
    if let Some(warning) = mlx_memory_warning(model_bytes, memory_bytes) {
        anyhow::bail!("{warning}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB_BYTES: u64 = 1024 * 1024 * 1024;

    fn hardware(os: &'static str, gpu: Option<u64>, ram: Option<u64>) -> HardwareInfo {
        let gpu_offload_memory_bytes =
            gpu.map(|bytes| bytes.saturating_mul(4).saturating_add(2) / 3);
        HardwareInfo {
            os,
            architecture: "x86_64",
            logical_cpus: 8,
            memory_bytes: ram,
            vram_bytes: gpu,
            total_vram_bytes: gpu,
            gpu_offload_memory_bytes,
            usable_model_memory_bytes: gpu,
            gpu: None,
            gpu_arch: None,
            amd_apu: false,
            intel_igpu: false,
            targets: Vec::new(),
            recommended_target: RuntimeTarget::Cuda,
        }
    }

    fn summary(model_name: &str, layers: &[(u64, u64)], other_bytes: u64) -> PlacementSummary {
        let layers: Vec<_> = layers
            .iter()
            .map(|(non_expert_bytes, expert_bytes)| LayerBytes {
                non_expert_bytes: *non_expert_bytes,
                expert_bytes: *expert_bytes,
            })
            .collect();
        let total_bytes = other_bytes
            + layers
                .iter()
                .map(|layer| layer.non_expert_bytes + layer.expert_bytes)
                .sum::<u64>();
        PlacementSummary {
            model_name: model_name.into(),
            readable: true,
            file_bytes: Some(total_bytes),
            total_bytes,
            other_bytes,
            engram_bytes: 0,
            block_count: Some(layers.len() as u32),
            head_count: None,
            no_flash_attention: false,
            moe: layers.iter().any(|layer| layer.expert_bytes > 0),
            engram: false,
            layers,
        }
    }

    fn plan(
        summary: &PlacementSummary,
        hardware: &HardwareInfo,
        profile: Option<&TextProfile>,
        target: RuntimeTarget,
    ) -> anyhow::Result<PlacementPlan> {
        plan_placement(
            summary,
            hardware,
            &RuntimeSettings::default(),
            profile,
            target,
        )
    }

    #[test]
    fn attention_scores_are_reserved_only_without_flash_attention() {
        let mut model = summary("inkling", &[(GIB as u64, 0); 4], 0);
        model.head_count = Some(24);
        let mut settings = RuntimeSettings {
            context_size: 16_384,
            batch_size: 2_048,
            ..RuntimeSettings::default()
        };
        let reserved = |model: &PlacementSummary, settings: &RuntimeSettings, profile| {
            attention_scores_bytes(model, settings, profile) / (1024 * 1024)
        };
        assert_eq!(reserved(&model, &settings, None), 0);
        settings.flash_attention = FlashAttention::Off;
        // Measured growth: 2,430 MiB.
        assert_eq!(reserved(&model, &settings, None), 2_368);
        settings.flash_attention = FlashAttention::Auto;
        model.no_flash_attention = true;
        assert_eq!(reserved(&model, &settings, None), 2_368);
        let smaller = TextProfile {
            context_size: Some(4_096),
            ubatch_size: Some(256),
            ..TextProfile::default()
        };
        assert_eq!(reserved(&model, &settings, Some(&smaller)), 296);
        settings.flash_attention = FlashAttention::On;
        assert_eq!(reserved(&model, &settings, None), 0);
    }

    #[test]
    fn a_model_without_flash_attention_leaves_room_on_the_gpu() {
        let gib = GIB as u64;
        let hardware = hardware("linux", Some(6 * gib), Some(64 * gib));
        let mut model = summary("inkling", &[(GIB as u64, 0); 6], 0);
        model.head_count = Some(24);
        let layers = |model: &PlacementSummary, profile: Option<&TextProfile>| {
            plan(model, &hardware, profile, RuntimeTarget::Cuda)
                .unwrap()
                .gpu_layers
        };
        assert_eq!(layers(&model, None), -1);
        model.no_flash_attention = true;
        assert!((1..6).contains(&layers(&model, None)));
        // A limit the user chose is used as it is.
        let pinned = TextProfile {
            gpu_memory_gib: Some(6.0),
            ..TextProfile::default()
        };
        assert_eq!(layers(&model, Some(&pinned)), -1);
    }

    #[test]
    fn remembers_which_models_run_without_flash_attention() {
        let model = Path::new("/models/remembers-flash-attention.gguf");
        assert!(!lacks_flash_attention(model));
        note_flash_attention(model, false);
        assert!(lacks_flash_attention(model));
        note_flash_attention(model, true);
        assert!(!lacks_flash_attention(model));
    }

    #[test]
    fn layout_separates_engram_from_backbone_weights() {
        let summary = summarize_layout(
            &TensorLayout {
                block_count: Some(1),
                head_count: None,
                tensors: vec![
                    gguf_meta::TensorInfo {
                        name: "per_layer_token_embd.weight".into(),
                        bytes: 30,
                    },
                    gguf_meta::TensorInfo {
                        name: "token_embd.weight".into(),
                        bytes: 10,
                    },
                    gguf_meta::TensorInfo {
                        name: "blk.0.ffn_down_exps.weight".into(),
                        bytes: 20,
                    },
                ],
            },
            "engram.gguf",
        );
        assert!(summary.engram);
        assert_eq!(summary.engram_bytes, 30);
        assert_eq!(summary.other_bytes, 10);
        assert_eq!(summary.layers[0].expert_bytes, 20);
        assert_eq!(summary.total_bytes, 60);
    }

    #[test]
    fn dense_model_that_fits_uses_all_gpu_layers() {
        let summary = summary("dense.gguf", &[(10, 0), (10, 0)], 10);
        let plan = plan(
            &summary,
            &hardware("linux", Some(40), Some(100)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert_eq!(plan.gpu_layers, -1);
        assert_eq!(plan.n_cpu_moe, None);
        assert_eq!(plan.gpu_bytes, Some(30));
        assert_eq!(plan.speed.as_deref(), Some("gpu"));
    }

    #[test]
    fn dense_split_uses_the_automatic_gpu_layers_formula() {
        let summary = summary("dense.gguf", &[(10, 0); 10], 0);
        let plan = plan(
            &summary,
            &hardware("linux", Some(35), Some(100)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        let expected = (10u64 * 35 / 100).clamp(1, 10) as i32;
        assert_eq!(plan.gpu_layers, expected);
        assert_eq!(plan.gpu_bytes, Some(30));
    }

    #[test]
    fn moe_uses_the_smallest_cpu_expert_prefix_that_fits() {
        let summary = summary("moe.gguf", &[(10, 20), (10, 20)], 0);
        let plan = plan(
            &summary,
            &hardware("linux", Some(40), Some(100)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert_eq!(plan.gpu_layers, -1);
        assert_eq!(plan.n_cpu_moe, Some(1));
        assert_eq!(plan.moe_cache_bytes, Some(0));
        assert_eq!(plan.gpu_bytes, Some(40));
    }

    #[test]
    fn moe_keeps_all_experts_cpu_side_when_non_experts_exceed_gpu_budget() {
        let summary = summary("moe.gguf", &[(20, 5), (20, 5), (20, 5)], 5);
        let plan = plan(
            &summary,
            &hardware("linux", Some(40), Some(100)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert_eq!(plan.n_cpu_moe, Some(3));
        assert_eq!(plan.gpu_layers, 1);
        assert_eq!(plan.gpu_bytes, Some(20));
    }

    #[test]
    fn split_accounts_for_gpu_ram_and_ssd_bytes() {
        let summary = summary("dense.gguf", &[(50, 0), (50, 0)], 0);
        let profile = TextProfile {
            ram_memory_gib: Some(20.0 / GIB_BYTES as f32),
            ..TextProfile::default()
        };
        let plan = plan(
            &summary,
            &hardware("linux", Some(25), Some(100)),
            Some(&profile),
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert_eq!(plan.gpu_bytes, Some(50));
        assert_eq!(plan.ram_bytes, Some(20));
        assert_eq!(plan.ssd_bytes, Some(30));
        assert_eq!(plan.speed.as_deref(), Some("ssd_streaming"));
    }

    #[test]
    fn ssd_moe_reserves_an_expert_cache_within_the_gpu_budget() {
        let summary = summary(
            "moe.gguf",
            &[
                (10 * GIB_BYTES, 20 * GIB_BYTES),
                (10 * GIB_BYTES, 20 * GIB_BYTES),
            ],
            0,
        );
        let profile = TextProfile {
            ram_memory_gib: Some(10.0),
            ..TextProfile::default()
        };
        let cached = plan(
            &summary,
            &hardware("linux", Some(40 * GIB_BYTES), Some(100 * GIB_BYTES)),
            Some(&profile),
            RuntimeTarget::Cuda,
        )
        .unwrap();

        assert_eq!(cached.n_cpu_moe, Some(2));
        assert_eq!(cached.moe_cache_bytes, Some(20 * GIB_BYTES));
        assert_eq!(cached.gpu_bytes, Some(40 * GIB_BYTES));
        assert_eq!(cached.ram_bytes, Some(10 * GIB_BYTES));
        assert_eq!(cached.ssd_bytes, Some(30 * GIB_BYTES));

        let tensor_parallel = TextProfile {
            ram_memory_gib: Some(10.0),
            split_mode: Some("tensor".into()),
            ..TextProfile::default()
        };
        let plan = plan(
            &summary,
            &hardware("linux", Some(40 * GIB_BYTES), Some(100 * GIB_BYTES)),
            Some(&tensor_parallel),
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert_eq!(plan.n_cpu_moe, Some(1));
        assert_eq!(plan.moe_cache_bytes, Some(0));
    }

    #[test]
    fn an_integrated_gpu_gets_no_expert_cache() {
        let summary = summary("moe.gguf", &[(10 * GIB_BYTES, 20 * GIB_BYTES); 2], 0);
        let mut hardware = hardware("linux", Some(45 * GIB_BYTES), Some(100 * GIB_BYTES));
        let place = |hardware: &HardwareInfo| {
            plan(&summary, hardware, None, RuntimeTarget::Vulkan).unwrap()
        };
        assert_ne!(place(&hardware).moe_cache_bytes, Some(0));
        hardware.amd_apu = true;
        let shared = place(&hardware);
        assert_eq!(shared.moe_cache_bytes, Some(0));
        assert_eq!(shared.n_cpu_moe, Some(1));
        assert_eq!(shared.gpu_bytes, Some(40 * GIB_BYTES));
    }

    #[test]
    fn engram_stays_on_discrete_gpu_when_it_fits_with_the_backbone() {
        let mut summary = summary("moe-engram.gguf", &[(10 * GIB_BYTES, 20 * GIB_BYTES); 2], 0);
        summary.engram = true;
        summary.engram_bytes = 10 * GIB_BYTES;
        summary.total_bytes += summary.engram_bytes;

        let plan = plan(
            &summary,
            &hardware("linux", Some(50 * GIB_BYTES), Some(100 * GIB_BYTES)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert!(!plan.engram_offload);
        assert_eq!(plan.n_cpu_moe, Some(2));
        assert_eq!(plan.moe_cache_bytes, Some(20 * GIB_BYTES));
        assert_eq!(plan.gpu_bytes, Some(50 * GIB_BYTES));
    }

    #[test]
    fn engram_is_offloaded_before_the_backbone_when_gpu_space_is_tight() {
        let mut summary = summary("moe-engram.gguf", &[(10 * GIB_BYTES, 20 * GIB_BYTES); 2], 0);
        summary.engram = true;
        summary.engram_bytes = 10 * GIB_BYTES;
        summary.total_bytes += summary.engram_bytes;

        let plan = plan(
            &summary,
            &hardware("linux", Some(25 * GIB_BYTES), Some(20 * GIB_BYTES)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert!(plan.engram_offload);
        assert_eq!(plan.gpu_layers, -1);
        assert_eq!(plan.n_cpu_moe, Some(2));
        assert_eq!(plan.moe_cache_bytes, Some(5 * GIB_BYTES));
        assert_eq!(plan.gpu_bytes, Some(25 * GIB_BYTES));
    }

    #[test]
    fn host_engram_does_not_displace_experts_that_fit_on_a_discrete_gpu() {
        let mut summary = summary("moe-engram.gguf", &[(10 * GIB_BYTES, 10 * GIB_BYTES); 2], 0);
        summary.engram = true;
        summary.engram_bytes = 30 * GIB_BYTES;
        summary.total_bytes += summary.engram_bytes;
        let plan = plan(
            &summary,
            &hardware("linux", Some(45 * GIB_BYTES), Some(100 * GIB_BYTES)),
            None,
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert!(plan.engram_offload);
        assert_eq!(plan.n_cpu_moe, Some(0));
        assert_eq!(plan.gpu_bytes, Some(40 * GIB_BYTES));
        assert_eq!(plan.ram_bytes, Some(30 * GIB_BYTES));
    }

    #[test]
    fn metal_uses_the_unified_pool_for_engram_without_a_vram_report() {
        let mut summary = summary("moe-engram.gguf", &[(10 * GIB_BYTES, 20 * GIB_BYTES); 2], 0);
        summary.engram = true;
        summary.engram_bytes = 10 * GIB_BYTES;
        summary.total_bytes += summary.engram_bytes;
        let plan = plan(
            &summary,
            &hardware("macos", None, Some(100 * GIB_BYTES)),
            None,
            RuntimeTarget::Metal,
        )
        .unwrap();
        assert!(!plan.engram_offload);
        assert_eq!(plan.gpu_bytes, Some(70 * GIB_BYTES));
    }

    #[test]
    fn unified_memory_offloads_engram_without_duplicating_expert_cache() {
        let mut summary = summary("moe-engram.gguf", &[(10 * GIB_BYTES, 20 * GIB_BYTES); 2], 0);
        summary.engram = true;
        summary.engram_bytes = 10 * GIB_BYTES;
        summary.total_bytes += summary.engram_bytes;

        let plan = plan(
            &summary,
            &hardware("macos", None, Some(35 * GIB_BYTES)),
            None,
            RuntimeTarget::Metal,
        )
        .unwrap();
        assert!(plan.engram_offload);
        assert_eq!(plan.n_cpu_moe, Some(2), "{plan:?}");
        assert_eq!(plan.moe_cache_bytes, Some(0));
        assert_eq!(plan.gpu_bytes, Some(20 * GIB_BYTES));
        assert!(plan.ssd_bytes.is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn macos_uses_one_unified_memory_pool_and_streams_the_remainder() {
        let summary = summary("dense.gguf", &[(50, 0), (50, 0)], 0);
        let plan = plan(
            &summary,
            &hardware("macos", None, Some(100)),
            None,
            RuntimeTarget::Metal,
        )
        .unwrap();
        assert_eq!(plan.gpu_layers, 1);
        assert_eq!(plan.n_cpu_moe, None);
        assert_eq!(plan.gpu_bytes, Some(50));
        assert_eq!(plan.ram_bytes, Some(35));
        assert_eq!(plan.ssd_bytes, Some(15));
    }

    #[test]
    fn oversized_metal_moe_maps_experts_on_cpu_even_with_metal_selected() {
        let summary = summary(
            "large-moe.gguf",
            &[(2 * GIB_BYTES, 28 * GIB_BYTES); 5],
            2 * GIB_BYTES,
        );
        let hardware = hardware("macos", None, Some(128 * GIB_BYTES));
        let settings = RuntimeSettings {
            target: RuntimeTarget::Metal,
            ..Default::default()
        };
        let plan =
            plan_placement(&summary, &hardware, &settings, None, RuntimeTarget::Metal).unwrap();
        assert_eq!(plan.gpu_layers, -1);
        assert_eq!(plan.n_cpu_moe, Some(2));
        assert_eq!(plan.moe_cache_bytes, Some(0));
        assert_eq!(plan.gpu_bytes, Some(96 * GIB_BYTES));
        assert_eq!(
            plan.ram_bytes.unwrap() + plan.gpu_bytes.unwrap(),
            128 * GIB_BYTES * 85 / 100
        );
        assert_eq!(plan.speed.as_deref(), Some("ssd_streaming"));
    }

    #[test]
    fn metal_model_within_budget_keeps_all_experts_on_gpu() {
        let summary = summary("moe.gguf", &[(10, 20), (10, 20)], 10);
        let plan = plan(
            &summary,
            &hardware("macos", None, Some(100)),
            None,
            RuntimeTarget::Metal,
        )
        .unwrap();
        assert_eq!((plan.gpu_layers, plan.n_cpu_moe), (-1, None));
        assert_eq!(plan.ssd_bytes, Some(0));
    }

    #[test]
    fn metal_rejects_weights_pinned_to_gpu_above_physical_memory() {
        let summary = summary("oversized.gguf", &[(40, 0), (40, 0)], 30);
        let hardware = hardware("macos", None, Some(100));
        let profile = TextProfile {
            gpu_layers: Some(999),
            ssd_streaming: Some(false),
            ..TextProfile::default()
        };
        let error = plan(&summary, &hardware, Some(&profile), RuntimeTarget::Metal).unwrap_err();
        assert!(error.to_string().contains("pinned to Metal"), "{error}");
    }

    #[test]
    fn metal_treats_an_explicit_minus_one_as_automatic() {
        let summary = summary("oversized.gguf", &[(40, 0), (40, 0)], 30);
        let hardware = hardware("macos", None, Some(100));
        let profile = TextProfile {
            gpu_layers: Some(-1),
            ..TextProfile::default()
        };
        let plan = plan(&summary, &hardware, Some(&profile), RuntimeTarget::Metal).unwrap();
        assert_eq!(plan.gpu_layers, 1);
        assert_eq!(plan.ssd_bytes, Some(25));
    }

    #[test]
    fn metal_counts_cpu_expert_overrides_in_extra_args() {
        let summary = summary("oversized-moe.gguf", &[(5, 40); 3], 5);
        let hardware = hardware("macos", None, Some(100));
        for (args, count, gpu) in [
            (vec!["--cpu-moe"], 3, 20),
            (vec!["--n-cpu-moe", "1"], 1, 100),
            (vec!["-ncmoe", "2", "--n-cpu-moe", "1"], 2, 60),
        ] {
            let profile = TextProfile {
                gpu_layers: Some(999),
                extra_args: args.into_iter().map(str::to_owned).collect(),
                ..TextProfile::default()
            };
            let plan = plan(&summary, &hardware, Some(&profile), RuntimeTarget::Metal).unwrap();
            assert_eq!(plan.n_cpu_moe, Some(count));
            assert_eq!(plan.gpu_bytes, Some(gpu));
            assert_eq!(plan.ssd_bytes, Some(140 - 85u64.max(gpu)));
        }
    }

    #[test]
    fn metal_streams_oversized_gguf_with_unreadable_tensor_table() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("model-00001-of-00002.gguf");
        std::fs::write(&first, [0; 50]).unwrap();
        std::fs::write(dir.path().join("model-00002-of-00002.gguf"), [0; 50]).unwrap();
        let summary = summarize_path(&first);
        assert!(!summary.readable);
        assert_eq!(summary.file_bytes, Some(100));
        let plan = plan(
            &summary,
            &hardware("macos", None, Some(100)),
            None,
            RuntimeTarget::Metal,
        )
        .unwrap();
        assert_eq!(plan.gpu_layers, 0);
        assert_eq!(plan.ssd_bytes, Some(15));
    }

    #[test]
    fn mlx_rejects_weights_larger_than_ram_and_suggests_gguf() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("model-0001.safetensors"), [0; 50]).unwrap();
        std::fs::write(dir.path().join("model-0002.safetensors"), [0; 50]).unwrap();
        std::fs::write(dir.path().join("tokenizer.json"), [0; 50]).unwrap();
        assert!(ensure_mlx_model_fits(dir.path(), Some(100)).is_ok());
        assert!(ensure_mlx_model_fits(dir.path(), None).is_ok());
        let error = ensure_mlx_model_fits(dir.path(), Some(99)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("llama.cpp can stream from the SSD"),
            "{error}"
        );
    }

    #[test]
    fn macos_keeps_a_pinned_gpu_layer_count() {
        let summary = summary("dense.gguf", &[(50, 0), (50, 0)], 0);
        let profile = TextProfile {
            gpu_layers: Some(1),
            n_cpu_moe: Some(2),
            ..TextProfile::default()
        };
        let plan = plan(
            &summary,
            &hardware("macos", None, Some(100)),
            Some(&profile),
            RuntimeTarget::Metal,
        )
        .unwrap();
        assert_eq!(plan.gpu_layers, 1);
        assert_eq!(plan.n_cpu_moe, Some(2));
    }

    #[test]
    fn disabling_ssd_streaming_rejects_a_split_that_needs_the_disk() {
        let summary = summary("dense.gguf", &[(50, 0), (50, 0)], 0);
        let profile = TextProfile {
            ssd_streaming: Some(false),
            ..TextProfile::default()
        };
        let error = plan(
            &summary,
            &hardware("linux", Some(25), Some(20)),
            Some(&profile),
            RuntimeTarget::Cuda,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "dense.gguf needs 0.0 GiB more than the GPU and RAM budgets allow. Turn on SSD streaming or choose a smaller quant."
        );
    }

    #[test]
    fn ssd_warning_explains_mlock_and_no_mmap_are_disabled() {
        let summary = summary("dense.gguf", &[(50, 0), (50, 0)], 0);
        let profile = TextProfile {
            mlock: Some(true),
            no_mmap: Some(true),
            ..TextProfile::default()
        };
        let plan = plan(
            &summary,
            &hardware("linux", Some(25), Some(20)),
            Some(&profile),
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert!(
            plan.warning
                .unwrap()
                .ends_with("mlock/no-mmap are off because the model doesn't fit in RAM.")
        );
    }

    #[test]
    fn pinned_gpu_layer_count_selects_the_last_blocks() {
        let summary = summary("dense.gguf", &[(40, 0), (40, 0), (40, 0)], 0);
        let profile = TextProfile {
            gpu_layers: Some(1),
            ..TextProfile::default()
        };
        let plan = plan(
            &summary,
            &hardware("linux", Some(120), Some(200)),
            Some(&profile),
            RuntimeTarget::Cuda,
        )
        .unwrap();
        assert_eq!(plan.gpu_layers, 1);
        assert_eq!(plan.gpu_bytes, Some(40));
    }
}
