//! Offline discovery ranking. The magnet index has no popularity or size data;
//! never present name-derived estimates as measured torrent sizes.
use super::Entry;
use crate::{hardware::HardwareInfo, recommendations};
use serde::Serialize;
use std::{path::Path, sync::LazyLock};

#[derive(Serialize)]
pub struct RankedEntry<'a> {
    #[serde(flatten)]
    pub entry: &'a Entry,
    pub fit: &'static str,
    pub estimated_weight_bytes: Option<u64>,
    pub recommended: bool,
    pub recommended_quant: Option<String>,
    pub fit_note: &'static str,
    #[serde(skip)]
    fit_rank: u8,
    #[serde(skip)]
    preferred_quantizer: bool,
}

fn identity(repo: &str) -> String {
    repo.to_ascii_lowercase()
        .trim_end_matches("-gguf")
        .trim_end_matches("-mlx")
        .to_owned()
}

fn weight_estimate(repo: &str) -> Option<(u64, &'static str)> {
    static SIZE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)(?:^|[-_ ])(?:(\d+)x)?(\d+(?:\.\d+)?)([bm])(?:$|[-_ ])").unwrap()
    });
    let name = repo.rsplit('/').next()?;
    // The first size is total parameters for MoE names such as 120B-A12B.
    let size = SIZE.captures(name)?;
    let experts: f64 = size.get(1).map_or(Some(1.0), |v| v.as_str().parse().ok())?;
    let parameters: f64 = size[2].parse().ok()?;
    let parameters = parameters
        * experts
        * if size[3].eq_ignore_ascii_case("b") {
            1e9
        } else {
            1e6
        };
    let lower = name.to_ascii_lowercase();
    static QUANT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?:^|[-_.])(?:iq|q)([1-8])(?:$|[-_\.k])|(?:^|[-_])([248])-?bit(?:$|[-_])",
        )
        .unwrap()
    });
    let bits = QUANT
        .captures(&lower)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .and_then(|v| v.as_str().parse::<u8>().ok());
    let (bytes_per_parameter, note) =
        if lower.contains("bf16") || lower.contains("fp16") || lower.contains("f16") {
            (2.0, "Estimated from parameter count and 16-bit weights")
        } else if let Some(bits) = bits {
            (
                f64::from(bits) / 8.0 * 1.25,
                "Estimated from parameter count and quantization",
            )
        } else if lower.contains("gguf") {
            (0.625, "Estimated at Q4; choose files to confirm fit")
        } else {
            (2.0, "Estimated at 16-bit; choose files to confirm fit")
        };
    let bytes = parameters * bytes_per_parameter;
    (bytes.is_finite() && bytes > 0.0 && bytes < u64::MAX as f64).then_some((bytes as u64, note))
}

fn fit(bytes: Option<u64>, repo: &str, hardware: &HardwareInfo) -> (&'static str, u8) {
    if repo.to_ascii_lowercase().contains("mlx")
        && !(hardware.os == "macos" && matches!(hardware.architecture, "aarch64" | "arm64"))
    {
        return ("unsupported", 4);
    }
    let Some(bytes) = bytes else {
        return ("unknown", 2);
    };
    let gpu = hardware.gpu_offload_memory_bytes.or(hardware.vram_bytes);
    if let Some(gpu) = gpu {
        if bytes as f64 <= gpu as f64 * 0.7 {
            return ("gpu", 0);
        }
        if hardware
            .memory_bytes
            .is_some_and(|ram| bytes as f64 <= ram as f64 * recommendations::WEIGHT_MEMORY_FRACTION)
        {
            return ("offload", 1);
        }
        return ("none", 3);
    }
    if hardware.os != "macos" && hardware.gpu.is_some() && !hardware.integrated_gpu() {
        return ("unknown", 2);
    }
    match hardware.memory_bytes {
        Some(ram) if bytes as f64 <= ram as f64 * recommendations::WEIGHT_MEMORY_FRACTION => {
            ("system", 0)
        }
        Some(_) => ("none", 3),
        None => ("unknown", 2),
    }
}

pub fn rank<'a>(
    entries: impl Iterator<Item = &'a Entry>,
    hardware: &HardwareInfo,
    data_dir: &Path,
) -> Vec<RankedEntry<'a>> {
    let catalog = recommendations::catalog(data_dir);
    let tier = crate::hardware::recommendation_memory_bytes(hardware)
        .and_then(|memory| catalog.tier_for(memory));
    let recommended: std::collections::BTreeMap<_, _> =
        tier.into_iter()
            .flat_map(|tier| {
                tier.text
                    .iter()
                    .chain(tier.agent.iter())
                    .chain(tier.agent_options.iter())
                    .chain(tier.computer_use.iter())
            })
            .filter(|item| {
                !item.unavailable_on.iter().any(|platform| {
                    platform == &format!("{}-{}", hardware.os, hardware.architecture)
                })
            })
            .map(|item| (identity(&item.repo_id), item))
            .collect();
    let mut ranked: Vec<_> = entries
        .map(|entry| {
            let recommendation = recommended.get(&identity(&entry.repo));
            let pinned = recommendation
                .and_then(|item| item.quant.as_deref())
                .filter(|quant| *quant != "by_memory");
            let mut estimate = if let Some(quant) = pinned {
                weight_estimate(&format!("{}-{quant}", entry.repo)).map(|(bytes, _)| {
                    (
                        bytes,
                        "Estimated for Brazier’s pinned quant; choose files to confirm",
                    )
                })
            } else {
                weight_estimate(&entry.repo)
            };
            let (mut fit, mut fit_rank) = fit(estimate.map(|v| v.0), &entry.repo, hardware);
            // The HF tier selector may choose a lower quant than Q4. Without
            // real file sizes, don't call that curated family oversized just
            // because the generic Q4 estimate is too large.
            if recommendation.is_some() && pinned.is_none() && fit == "none" {
                estimate = None;
                fit = "unknown";
            }
            // Curated tier picks without a parameter count (e.g. Inkling Mini)
            // should still surface. Keep their size/fit explicitly unknown.
            if recommendation.is_some() && fit == "unknown" {
                fit_rank = 0;
            }
            RankedEntry {
                entry,
                fit,
                fit_rank,
                preferred_quantizer: entry.repo.to_ascii_lowercase().starts_with("unsloth/"),
                estimated_weight_bytes: estimate.map(|v| v.0),
                recommended: recommendation.is_some(),
                recommended_quant: pinned.map(str::to_owned),
                fit_note: estimate.map_or(
                    if recommendation.is_some() {
                        "Brazier hardware-tier pick; choose files to confirm fit"
                    } else {
                        "Memory estimate unavailable"
                    },
                    |v| v.1,
                ),
            }
        })
        .collect();
    ranked.sort_by(|a, b| {
        a.fit_rank
            .cmp(&b.fit_rank)
            .then_with(|| b.recommended.cmp(&a.recommended))
            // Match HF's preference for maintained Unsloth quantizations. No
            // download/like counts are invented for an offline magnet catalogue.
            .then_with(|| b.preferred_quantizer.cmp(&a.preferred_quantizer))
            .then_with(|| {
                if a.fit_rank < 2 {
                    b.estimated_weight_bytes.cmp(&a.estimated_weight_bytes)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| b.entry.build.cmp(&a.entry.build))
            .then_with(|| a.entry.repo.cmp(&b.entry.repo))
    });
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_total_moe_parameters_and_explicit_quants() {
        assert_eq!(
            weight_estimate("owner/Model-8B-GGUF").unwrap().0,
            5_000_000_000
        );
        assert_eq!(
            weight_estimate("owner/Model-120B-A12B-GGUF").unwrap().0,
            75_000_000_000
        );
        assert_eq!(
            weight_estimate("owner/Mixtral-8x7B-Q4_K_M-GGUF").unwrap().0,
            35_000_000_000
        );
        assert_eq!(
            weight_estimate("owner/Model-0.6B-8bit").unwrap().0,
            750_000_000
        );
        assert!(weight_estimate("owner/model-v2").is_none());
    }

    #[test]
    fn ranks_all_candidates_before_limiting_and_keeps_unknown_memory_honest() {
        let mut hardware = crate::hardware::detect();
        hardware.os = "linux";
        hardware.architecture = "x86_64";
        hardware.gpu = Some("test GPU".into());
        // The machine running the test may have an integrated GPU of its own.
        hardware.amd_apu = false;
        hardware.intel_igpu = false;
        hardware.gpu_offload_memory_bytes = Some(8 * 1024 * 1024 * 1024);
        hardware.memory_bytes = Some(32 * 1024 * 1024 * 1024);
        let entries: Vec<_> = [
            "a/Model-120B-GGUF",
            "a/Model-30B-GGUF",
            "z/Model-8B-GGUF",
            "a/mystery",
            "a/Model-4B-MLX",
        ]
        .into_iter()
        .map(|repo| Entry {
            repo: repo.into(),
            revision: String::new(),
            infohash: String::new(),
            magnet: String::new(),
            build: String::new(),
        })
        .collect();
        let dir = tempfile::tempdir().unwrap();
        let ranked = rank(entries.iter(), &hardware, dir.path());
        assert_eq!(
            ranked.iter().map(|entry| entry.fit).collect::<Vec<_>>(),
            ["gpu", "offload", "unknown", "none", "unsupported"]
        );
        assert_eq!(ranked[0].entry.repo, "z/Model-8B-GGUF");
        hardware.gpu_offload_memory_bytes = None;
        hardware.vram_bytes = None;
        assert_eq!(fit(Some(1), "owner/model", &hardware).0, "unknown");
    }

    #[test]
    fn hardware_tier_picks_precede_quantizer_and_size_preferences() {
        let mut hardware = crate::hardware::detect();
        hardware.os = "macos";
        hardware.architecture = "aarch64";
        hardware.gpu_offload_memory_bytes = None;
        hardware.vram_bytes = None;
        hardware.memory_bytes = Some(24 * 1024 * 1024 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let path = recommendations::override_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, r#"{"tiers":[{"min_gb":16,"text":{"id":"pick","label":"Pick","repo_id":"trusted/Pick-8B-GGUF"}}]}"#).unwrap();
        let entries: Vec<_> = [
            "unsloth/Other-20B-GGUF",
            "trusted/Pick-8B-GGUF",
            "a/Other-12B-GGUF",
        ]
        .into_iter()
        .map(|repo| Entry {
            repo: repo.into(),
            revision: String::new(),
            infohash: String::new(),
            magnet: String::new(),
            build: String::new(),
        })
        .collect();
        let ranked = rank(entries.iter(), &hardware, dir.path());
        assert_eq!(ranked[0].entry.repo, "trusted/Pick-8B-GGUF");
        assert!(ranked[0].recommended);
        assert!(ranked.iter().all(|entry| entry.fit == "system"));
        assert_eq!(ranked[1].entry.repo, "unsloth/Other-20B-GGUF");
    }

    #[test]
    fn pinned_low_bit_and_unsized_tier_picks_are_not_demoted_by_q4_assumptions() {
        let mut hardware = crate::hardware::detect();
        hardware.os = "macos";
        hardware.architecture = "aarch64";
        hardware.gpu_offload_memory_bytes = None;
        hardware.vram_bytes = None;
        hardware.memory_bytes = Some(8 * 1024 * 1024 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let entries: Vec<_> = ["unsloth/Other-7B-GGUF", "prism-ml/Bonsai-27B-gguf"]
            .into_iter()
            .map(|repo| Entry {
                repo: repo.into(),
                revision: String::new(),
                infohash: String::new(),
                magnet: String::new(),
                build: String::new(),
            })
            .collect();
        let ranked = rank(entries.iter(), &hardware, dir.path());
        assert_eq!(ranked[0].entry.repo, "prism-ml/Bonsai-27B-gguf");
        assert_eq!(ranked[0].recommended_quant.as_deref(), Some("Q1_0"));
        assert_eq!(ranked[0].fit, "system");
        assert!(ranked[0].estimated_weight_bytes.unwrap() < 5_000_000_000);

        let entries: Vec<_> = ["unsloth/Other-7B-GGUF", "bartowski/Inkling-2-Mini-GGUF"]
            .into_iter()
            .map(|repo| Entry {
                repo: repo.into(),
                revision: String::new(),
                infohash: String::new(),
                magnet: String::new(),
                build: String::new(),
            })
            .collect();
        hardware.memory_bytes = Some(32 * 1024 * 1024 * 1024);
        let ranked = rank(entries.iter(), &hardware, dir.path());
        assert_eq!(ranked[0].entry.repo, "bartowski/Inkling-2-Mini-GGUF");
        assert_eq!(ranked[0].fit, "unknown");
        assert_eq!(ranked[0].estimated_weight_bytes, None);

        let entries: Vec<_> = ["unsloth/Other-7B-GGUF", "unsloth/gemma-4-26B-A4B-it-GGUF"]
            .into_iter()
            .map(|repo| Entry {
                repo: repo.into(),
                revision: String::new(),
                infohash: String::new(),
                magnet: String::new(),
                build: String::new(),
            })
            .collect();
        hardware.memory_bytes = Some(24 * 1024 * 1024 * 1024);
        let ranked = rank(entries.iter(), &hardware, dir.path());
        assert_eq!(ranked[0].entry.repo, "unsloth/gemma-4-26B-A4B-it-GGUF");
        assert_eq!(ranked[0].fit, "unknown");
        assert!(ranked[0].recommended);
    }
}
