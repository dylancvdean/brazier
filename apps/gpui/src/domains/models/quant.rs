use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuantFit {
    Gpu,
    Offload,
    System,
    None,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QuantGroup {
    pub(super) key: String,
    pub(super) files: Vec<String>,
    pub(super) size: Option<u64>,
}

pub(super) fn generation_fit(bytes: Option<u64>, hardware: &Value) -> QuantFit {
    generation_fit_staged(bytes, hardware, bytes)
}

/// Stable-diffusion.cpp bundles stage their encoders, denoiser and VAE as
/// separate phases, so only the diffusion checkpoint (used on every step) has
/// to stay resident in GPU memory while the whole bundle must fit in system
/// RAM for a staged offload. This mirrors Electron's `generationFit`.
pub(super) fn generation_fit_staged(
    bytes: Option<u64>,
    hardware: &Value,
    diffusion_bytes: Option<u64>,
) -> QuantFit {
    let Some(bytes) = bytes else {
        return QuantFit::Unknown;
    };
    if hardware.is_null() {
        return QuantFit::Unknown;
    }
    let gpu = hardware["gpu_offload_memory_bytes"]
        .as_u64()
        .or_else(|| hardware["vram_bytes"].as_u64());
    let system = hardware["memory_bytes"].as_u64();

    if let Some(gpu) = gpu {
        if (bytes as f64) <= (gpu as f64) * 0.7 {
            return QuantFit::Gpu;
        }
        if diffusion_bytes
            .is_some_and(|diffusion| (diffusion as f64) <= (gpu as f64) * 0.7)
            && system.is_some()
        {
            return QuantFit::Offload;
        }
        return if system.is_some_and(|system| (bytes as f64) <= (system as f64) * 0.6) {
            QuantFit::Offload
        } else {
            QuantFit::None
        };
    }

    if hardware["os"].as_str() != Some("macos")
        && !hardware["gpu"].is_null()
        && hardware["amd_apu"] != true
        && hardware["intel_igpu"] != true
    {
        return QuantFit::Unknown;
    }

    match system {
        Some(system) if (bytes as f64) <= (system as f64) * 0.6 => QuantFit::System,
        Some(_) => QuantFit::None,
        None => QuantFit::Unknown,
    }
}

pub(super) fn fit_label(fit: QuantFit) -> &'static str {
    match fit {
        QuantFit::Gpu => "Fits in GPU memory",
        QuantFit::Offload => "Fits with staged offload",
        QuantFit::System => "Fits in system memory",
        QuantFit::None => "Likely too large for this machine",
        QuantFit::Unknown => "Memory estimate unavailable",
    }
}

pub(super) fn group_quants(files: &[Value]) -> Vec<QuantGroup> {
    let mut groups = BTreeMap::<String, Vec<(String, Option<u64>)>>::new();
    for file in files {
        let Some(path) = file["path"].as_str() else {
            continue;
        };
        groups
            .entry(quant_group_key(path))
            .or_default()
            .push((path.to_owned(), file["size"].as_u64()));
    }

    groups
        .into_iter()
        .map(|(key, mut parts)| {
            parts.sort_by(|left, right| left.0.cmp(&right.0));
            let size = parts.iter().try_fold(0u64, |total, (_, part_size)| {
                total.checked_add((*part_size)?)
            });
            QuantGroup {
                key,
                files: parts.into_iter().map(|(path, _)| path).collect(),
                size,
            }
        })
        .collect()
}

fn quant_group_key(path: &str) -> String {
    let Some((stem, extension)) = path.rsplit_once('.') else {
        return path.to_owned();
    };
    if !extension.eq_ignore_ascii_case("gguf") {
        return path.to_owned();
    }
    let Some((numbered_stem, total)) = stem.rsplit_once("-of-") else {
        return path.to_owned();
    };
    let Some((prefix, shard)) = numbered_stem.rsplit_once('-') else {
        return path.to_owned();
    };
    if !is_shard_number(shard) || !is_shard_number(total) {
        return path.to_owned();
    }
    format!("{prefix}.{extension}")
}

fn is_shard_number(value: &str) -> bool {
    (1..=5).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

pub(super) fn quant_group_name(group: &QuantGroup) -> &str {
    group.key.rsplit('/').next().unwrap_or(&group.key)
}

pub(super) fn sort_quant_groups(
    mut groups: Vec<QuantGroup>,
    hardware: &Value,
) -> Vec<QuantGroup> {
    groups.sort_by(|left, right| {
        fit_rank(generation_fit(left.size, hardware))
            .cmp(&fit_rank(generation_fit(right.size, hardware)))
            .then_with(|| right.size.unwrap_or_default().cmp(&left.size.unwrap_or_default()))
            .then_with(|| left.key.cmp(&right.key))
    });
    groups
}

fn fit_rank(fit: QuantFit) -> u8 {
    match fit {
        QuantFit::Gpu | QuantFit::System => 0,
        QuantFit::Offload => 1,
        QuantFit::Unknown => 2,
        QuantFit::None => 3,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn file(path: &str, size: Option<u64>) -> Value {
        json!({"path":path,"size":size})
    }

    #[test]
    fn group_quants_groups_the_shards_of_one_quant_into_a_single_downloadable() {
        let groups = group_quants(&[
            file(
                "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00002-of-00003.gguf",
                Some(3000),
            ),
            file(
                "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00001-of-00003.gguf",
                Some(2000),
            ),
            file(
                "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00003-of-00003.gguf",
                Some(1000),
            ),
            file(
                "UD-IQ1_S/Inkling-Small-UD-IQ1_S-00001-of-00002.gguf",
                Some(500),
            ),
            file(
                "UD-IQ1_S/Inkling-Small-UD-IQ1_S-00002-of-00002.gguf",
                Some(400),
            ),
        ]);

        assert_eq!(groups.len(), 2);
        let q4 = groups
            .iter()
            .find(|group| group.key == "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M.gguf")
            .unwrap();
        assert_eq!(q4.size, Some(6000));
        assert_eq!(
            q4.files,
            [
                "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00001-of-00003.gguf",
                "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00002-of-00003.gguf",
                "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00003-of-00003.gguf"
            ]
        );
        assert_eq!(
            groups
                .iter()
                .find(|group| group.key == "UD-IQ1_S/Inkling-Small-UD-IQ1_S.gguf")
                .unwrap()
                .size,
            Some(900)
        );
    }

    #[test]
    fn group_quants_keeps_single_file_quants_and_companions_as_their_own_groups() {
        let groups = group_quants(&[
            file("model-Q4_K_M.gguf", Some(4000)),
            file("mmproj-model-f16.gguf", Some(800)),
        ]);

        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups
                .iter()
                .find(|group| group.key == "model-Q4_K_M.gguf")
                .unwrap()
                .files
                .len(),
            1
        );
        assert_eq!(
            groups
                .iter()
                .find(|group| group.key == "mmproj-model-f16.gguf")
                .unwrap()
                .size,
            Some(800)
        );
    }

    #[test]
    fn group_quants_reports_an_unknown_size_when_any_shard_size_is_unknown() {
        let groups = group_quants(&[
            file("model-Q8_0-00001-of-00002.gguf", Some(1000)),
            file("model-Q8_0-00002-of-00002.gguf", None),
        ]);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].size, None);
    }

    #[test]
    fn quant_group_name_names_a_sharded_group_like_the_single_file_it_stands_in_for() {
        let [group] = group_quants(&[file(
            "UD-Q4_K_M/Inkling-Small-UD-Q4_K_M-00001-of-00003.gguf",
            Some(1),
        )])
        .try_into()
        .unwrap();
        assert_eq!(
            quant_group_name(&group),
            "Inkling-Small-UD-Q4_K_M.gguf"
        );
    }

    #[test]
    fn quant_group_name_keeps_an_unsharded_file_name_as_is() {
        let [group] = group_quants(&[file("model-Q4_K_M.gguf", Some(1))])
            .try_into()
            .unwrap();
        assert_eq!(quant_group_name(&group), "model-Q4_K_M.gguf");
    }

    #[test]
    fn quant_group_name_does_not_invent_a_gguf_name_for_whisper_bin_files() {
        let [group] = group_quants(&[file("ggml-large-v3.bin", Some(1))])
            .try_into()
            .unwrap();
        assert_eq!(quant_group_name(&group), "ggml-large-v3.bin");
    }

    #[test]
    fn sort_quant_groups_ranks_groups_by_fit_using_the_summed_size_largest_first_within_a_fit() {
        let hardware = json!({
            "os":"linux",
            "architecture":"x86_64",
            "logical_cpus":8,
            "memory_bytes":10_000,
            "vram_bytes":null,
            "gpu_offload_memory_bytes":null,
            "usable_model_memory_bytes":null,
            "gpu":null,
            "gpu_arch":null,
            "amd_apu":false,
            "intel_igpu":false,
            "recommended_target":"cpu",
            "targets":[]
        });
        let sorted = sort_quant_groups(
            group_quants(&[
                file("big-Q8_0-00001-of-00002.gguf", Some(4000)),
                file("big-Q8_0-00002-of-00002.gguf", Some(2000)),
                file("small-Q4_K_M.gguf", Some(1000)),
                file("huge-F16.gguf", Some(9000)),
            ]),
            &hardware,
        );

        assert_eq!(
            sorted
                .iter()
                .map(|group| group.key.as_str())
                .collect::<Vec<_>>(),
            ["big-Q8_0.gguf", "small-Q4_K_M.gguf", "huge-F16.gguf"]
        );
    }

    #[test]
    fn generation_fit_ranks_discrete_gpu_fits_offloads_and_oversized_quants() {
        let hardware = json!({
            "os":"linux",
            "gpu_offload_memory_bytes":1000,
            "vram_bytes":2000,
            "memory_bytes":10_000,
            "gpu":{"name":"Discrete GPU"},
            "amd_apu":false,
            "intel_igpu":false
        });

        assert_eq!(generation_fit(Some(700), &hardware), QuantFit::Gpu);
        assert_eq!(generation_fit(Some(800), &hardware), QuantFit::Offload);
        assert_eq!(generation_fit(Some(7000), &hardware), QuantFit::None);
    }

    #[test]
    fn generation_fit_reports_unknown_for_a_discrete_gpu_without_a_vram_figure() {
        let hardware = json!({
            "os":"linux",
            "gpu_offload_memory_bytes":null,
            "vram_bytes":null,
            "memory_bytes":10_000,
            "gpu":{"name":"Discrete GPU"},
            "amd_apu":false,
            "intel_igpu":false
        });

        assert_eq!(generation_fit(Some(1000), &hardware), QuantFit::Unknown);
    }

    #[test]
    fn generation_fit_uses_system_memory_for_macos_unified_memory() {
        let hardware = json!({
            "os":"macos",
            "gpu_offload_memory_bytes":null,
            "vram_bytes":null,
            "memory_bytes":10_000,
            "gpu":null,
            "amd_apu":false,
            "intel_igpu":false
        });

        assert_eq!(generation_fit(Some(6000), &hardware), QuantFit::System);
    }

    #[test]
    fn generation_fit_stages_multi_component_bundles_by_diffusion_weights() {
        let hardware = json!({
            "os":"linux",
            "gpu_offload_memory_bytes":1000,
            "vram_bytes":1000,
            "memory_bytes":10_000,
            "gpu":{"name":"Discrete GPU"},
            "amd_apu":false,
            "intel_igpu":false
        });
        // The whole bundle is too large for VRAM, but the diffusion checkpoint
        // fits and the whole bundle fits in system RAM for staged offload.
        assert_eq!(
            generation_fit_staged(Some(2000), &hardware, Some(500)),
            QuantFit::Offload
        );
        assert_eq!(
            generation_fit_staged(Some(2000), &hardware, Some(900)),
            QuantFit::Offload
        );
        // A multi-component bundle whose diffusion weights fit in VRAM and
        // whose host can stage the remaining components reports offload.
        assert_eq!(
            generation_fit_staged(Some(7000), &hardware, Some(500)),
            QuantFit::Offload
        );
        let mut no_ram = hardware.clone();
        no_ram["memory_bytes"] = serde_json::Value::Null;
        assert_eq!(
            generation_fit_staged(Some(7000), &no_ram, Some(500)),
            QuantFit::None
        );
    }

    #[test]
    fn generation_fit_reports_unknown_for_null_hardware() {
        assert_eq!(generation_fit(Some(1000), &Value::Null), QuantFit::Unknown);
    }
}
