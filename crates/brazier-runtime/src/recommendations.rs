//! Model recommendations from `model-recipes/recommendations.json`.
//! A copy in the data directory overrides the shipped catalogue.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const CATALOG: &str = include_str!("../../../model-recipes/recommendations.json");

/// Share of usable memory a model's weights may occupy.
///
/// The rest is not slack: the KV cache grows with context, the engine has its
/// own overhead, and on a unified-memory machine the OS and everything else on
/// screen are drawing from the same pool. Filling memory with weights produces a
/// model that loads and then stalls the machine on the first long conversation.
pub const WEIGHT_MEMORY_FRACTION: f64 = 0.60;

/// Share of usable memory a computer-use agent's weights may occupy.
///
/// These models hold long screenshot trajectories, and their KV cache is the
/// dominant cost once the context reaches the tens of thousands of tokens Fara
/// trains for. The 40% headroom chat leaves for KV, OS, and projector is not
/// enough there, so the weight budget is deliberately tighter.
pub const COMPUTER_USE_WEIGHT_FRACTION: f64 = 0.45;

/// Quantisations in preference order. Unsloth dynamic builds (`UD-Q4_K_XL`)
/// match the rung they average, not a separate step. Stop at Q2_K.
const QUANT_LADDER: [(&str, &[&str]); 6] = [
    ("Q8_0", &["q8_0", "q8_k_xl"]),
    ("Q6_K", &["q6_k"]),
    ("Q5_K_M", &["q5_k_m", "q5_k_xl"]),
    ("Q4_K_M", &["q4_k_m", "q4_k_xl"]),
    ("Q3_K_M", &["q3_k_m", "q3_k_xl"]),
    ("Q2_K", &["q2_k"]),
];

// ---------------------------------------------------------------------------
// Catalogue
// ---------------------------------------------------------------------------

/// A chat, agent, or transcription model named by repository.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RepoRecommendation {
    pub id: String,
    pub label: String,
    pub repo_id: String,
    /// `by_memory`, or a literal quant name to pin one.
    #[serde(default)]
    pub quant: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    /// `os-arch` pairs this model cannot run on, e.g. `macos-aarch64`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_on: Vec<String>,
    #[serde(default)]
    pub unavailable_note: Option<String>,
    /// Optional companion files to fetch into the same model directory after
    /// the main weights, e.g. a vision projector (`mmproj-…gguf`) that
    /// `llama.cpp` auto-attaches when it sits next to the model. Filters the
    /// repository's real file list at resolve time so an absent companion is
    /// reported instead of failing the install.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub companion_files: Vec<String>,
    /// Optional speculative-decoding draft files to fetch beside the main
    /// weights, e.g. a nonstandard dspark/dflash filename.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_files: Vec<String>,
    /// Do not offer a speculative-decoding drafter for this recommendation,
    /// not even one auto-discovered from the repository's file list. A
    /// publisher occasionally ships a drafter packed in a format mainline
    /// llama.cpp cannot load (PrismML's dspark layer embeds the legacy
    /// group-128 embedding, which only their fork reads), so a broken optional
    /// draft must not be recommended to every installer.
    #[serde(default)]
    pub skip_drafts: bool,
    /// A mainline-compatible recommendation to use when this model requires a
    /// source-built runtime fork whose local toolchain is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Box<RepoRecommendation>>,
    /// This repository is gated on Hugging Face. When no token is configured,
    /// [`Self::fallback`] (if any) is offered instead.
    #[serde(default)]
    pub gated: bool,
    /// Context window, in tokens, this model should default to on a machine in
    /// the tier that names it. Used for computer-use models whose trained
    /// context (262k for Fara1.5) would overflow the KV cache of a small host;
    /// a per-model setting overrides it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
}

impl RepoRecommendation {
    fn runs_here(&self) -> bool {
        let here = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        !self.unavailable_on.iter().any(|entry| entry == &here)
    }
}

/// One installable half of a split video recommendation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BundlePart {
    pub bundle_id: String,
    /// What this half is for, e.g. `text-to-video`.
    pub role: String,
    pub label: String,
    #[serde(default)]
    pub variant: Option<String>,
}

/// An image or video model, named by stable-diffusion.cpp bundle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BundleRecommendation {
    pub id: String,
    pub label: String,
    /// The single bundle to install. Absent when `parts` names several.
    #[serde(default)]
    pub bundle_id: Option<String>,
    /// Component size to substitute, matched against the bundle's variants.
    #[serde(default)]
    pub variant: Option<String>,
    /// Separate text-to-video and image-to-video models, when the
    /// recommendation is split across two.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<BundlePart>,
    #[serde(default)]
    pub summary: Option<String>,
    /// A non-gated recommendation to offer instead when this bundle needs a
    /// Hugging Face token the user has not configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Box<BundleRecommendation>>,
}

/// Whether a bundle recommendation resolves to at least one gated bundle.
pub fn bundle_is_gated(data_dir: &Path, entry: &BundleRecommendation) -> bool {
    entry
        .parts
        .iter()
        .map(|part| part.bundle_id.as_str())
        .chain(entry.bundle_id.as_deref())
        .any(|id| crate::sdcpp_catalog::find(data_dir, id).is_some_and(|bundle| bundle.gated()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tier {
    pub min_gb: u32,
    #[serde(default)]
    pub text: Option<RepoRecommendation>,
    /// Absent means agent work uses the same model as chat.
    #[serde(default)]
    pub agent: Option<RepoRecommendation>,
    /// Additional agent models that fit this tier. The first `agent` remains
    /// the default so existing installs and recommendation state stay stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_options: Vec<RepoRecommendation>,
    #[serde(default)]
    pub image: Option<BundleRecommendation>,
    #[serde(default)]
    pub video: Option<BundleRecommendation>,
    /// A screenshot-driven computer-use agent (e.g. Fara1.5), by repository.
    /// Its vision projector is discovered at resolve time, not listed here.
    #[serde(default)]
    pub computer_use: Option<RepoRecommendation>,
}

/// A model a voice session needs, by the engine that loads it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoiceModel {
    pub id: String,
    pub label: String,
    /// `vllm-omni`, `fish-mlx`, `personaplex`, or `whisper`.
    pub kind: String,
    pub repo_id: String,
    /// This snapshot requires a Hugging Face token and accepted access terms.
    #[serde(default)]
    pub gated: bool,
    /// Marks unofficial or early community ports (such as Fish MLX).
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

/// License terms and attribution requirements for a recommended voice stack.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoiceLicense {
    pub id: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    #[serde(default)]
    pub attribution: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    #[serde(default)]
    pub requires_acceptance: bool,
}

/// Hardware-conditional voice recommendation (for example Fish Realtime1-Mini
/// via vLLM-Omni on high-VRAM Linux GPU hosts, or experimental MLX on Apple Silicon).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoiceTierRecommendation {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    /// Minimum usable GPU memory (in GiB) needed for this voice stack.
    pub min_gb: u32,
    /// Operating systems where the backend is supported (empty means any).
    #[serde(default)]
    pub platforms: Vec<String>,
    /// CPU architectures where the backend is supported (empty means any).
    #[serde(default)]
    pub architectures: Vec<String>,
    /// Require a discrete CUDA/ROCm GPU rather than unified/CPU memory.
    #[serde(default)]
    pub requires_discrete_gpu: bool,
    /// Marks unofficial or early community voice stacks (such as Fish MLX).
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<VoiceLicense>,
    #[serde(default)]
    pub models: Vec<VoiceModel>,
}

/// Recommended realtime voice stack for the host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoiceRecommendation {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<VoiceLicense>,
    #[serde(default)]
    pub models: Vec<VoiceModel>,
    /// Additional eligible voice stacks for this host (for example an
    /// experimental MLX option shown alongside PersonaPlex on Apple Silicon).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<VoiceRecommendation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    #[serde(default)]
    pub schema_version: u32,
    pub tiers: Vec<Tier>,
    #[serde(default)]
    pub voice: Option<VoiceRecommendation>,
    #[serde(default)]
    pub voice_tiers: Vec<VoiceTierRecommendation>,
}

impl Catalog {
    /// The tier a machine with this much usable memory falls into.
    ///
    /// The largest tier at or below the machine's memory, so a size between two
    /// tiers is treated as the smaller one rather than being promoted into
    /// recommendations it cannot hold.
    pub fn tier_for(&self, memory_bytes: u64) -> Option<&Tier> {
        // Hardware often reports a marketed 16 GB card a few MiB below 16
        // GiB. Treat that small accounting gap as the advertised tier, but do
        // not use this tolerance for choosing the actual quant — that remains
        // deliberately conservative below.
        const TIER_BOUNDARY_TOLERANCE: u64 = 256 * 1024 * 1024;
        self.tiers
            .iter()
            .filter(|tier| {
                let threshold = u64::from(tier.min_gb) * 1024 * 1024 * 1024;
                memory_bytes.saturating_add(TIER_BOUNDARY_TOLERANCE) >= threshold
            })
            .max_by_key(|tier| tier.min_gb)
    }

    /// Best voice recommendation that fits `hardware` and the user's HF auth.
    ///
    /// Checks `voice_tiers` (for example Fish Realtime1-Mini via vLLM-Omni on
    /// high-VRAM Linux GPU hosts) before falling back to the default `voice`
    /// entry. A tier or fallback containing any gated model is skipped when
    /// `has_hf_token` is false.
    pub fn voice_for(
        &self,
        hardware: &crate::hardware::HardwareInfo,
        has_hf_token: bool,
    ) -> Option<VoiceRecommendation> {
        const TIER_BOUNDARY_TOLERANCE: u64 = 256 * 1024 * 1024;
        let has_cuda_or_rocm = hardware.gpu.is_some()
            && hardware.targets.iter().any(|target| {
                target.available
                    && matches!(
                        target.id,
                        crate::runtime_settings::RuntimeTarget::Cuda
                            | crate::runtime_settings::RuntimeTarget::Rocm
                    )
            });
        // Multi-GPU runtimes like vLLM-Omni can span cards, and unified-memory
        // Linux CUDA/ROCm hosts (e.g. DGX Spark / Strix Halo) draw from shared
        // system memory when discrete VRAM is absent.
        let memory_bytes = hardware
            .total_vram_bytes
            .or_else(|| crate::hardware::recommendation_memory_bytes(hardware))
            .or_else(|| has_cuda_or_rocm.then_some(hardware.memory_bytes).flatten())
            .unwrap_or(0);

        let mut matching_tiers: Vec<&VoiceTierRecommendation> = self
            .voice_tiers
            .iter()
            .filter(|tier| {
                if !tier.platforms.is_empty() && !tier.platforms.iter().any(|os| os == hardware.os)
                {
                    return false;
                }
                if !tier.architectures.is_empty()
                    && !tier
                        .architectures
                        .iter()
                        .any(|arch| arch == hardware.architecture)
                {
                    return false;
                }
                if tier.requires_discrete_gpu && !has_cuda_or_rocm {
                    return false;
                }
                let threshold = u64::from(tier.min_gb) * 1024 * 1024 * 1024;
                if memory_bytes.saturating_add(TIER_BOUNDARY_TOLERANCE) < threshold {
                    return false;
                }
                if tier.models.iter().any(|model| model.gated) && !has_hf_token {
                    return false;
                }
                true
            })
            .collect();
        matching_tiers.sort_by(|left, right| {
            left.experimental
                .cmp(&right.experimental)
                .then_with(|| right.min_gb.cmp(&left.min_gb))
        });

        let fallback = self
            .voice
            .as_ref()
            .filter(|rec| !rec.models.iter().any(|model| model.gated) || has_hf_token)
            .cloned();

        let mut eligible: Vec<VoiceRecommendation> = Vec::new();
        for tier in matching_tiers.iter().filter(|tier| !tier.experimental) {
            eligible.push(VoiceRecommendation {
                label: tier.label.clone(),
                experimental: false,
                summary: tier.summary.clone(),
                license: tier.license.clone(),
                models: tier.models.clone(),
                alternatives: Vec::new(),
            });
        }
        if let Some(fallback) = fallback {
            eligible.push(fallback);
        }
        for tier in matching_tiers.iter().filter(|tier| tier.experimental) {
            eligible.push(VoiceRecommendation {
                label: tier.label.clone(),
                experimental: true,
                summary: tier.summary.clone(),
                license: tier.license.clone(),
                models: tier.models.clone(),
                alternatives: Vec::new(),
            });
        }

        let mut iter = eligible.into_iter();
        let mut primary = iter.next()?;
        primary.alternatives = iter.collect();
        Some(primary)
    }
}

/// A data-directory copy replaces the shipped catalogue entirely.
pub fn override_path(data_dir: &Path) -> PathBuf {
    data_dir.join("model-recipes").join("recommendations.json")
}

/// The catalogue in force: the data-directory copy when there is a readable
/// one, and the shipped file otherwise.
pub fn catalog(data_dir: &Path) -> Catalog {
    if let Ok(bytes) = std::fs::read(override_path(data_dir)) {
        match serde_json::from_slice::<Catalog>(&bytes) {
            Ok(catalog) => return catalog,
            Err(error) => {
                tracing::warn!(%error, "ignoring an invalid recommendations override");
            }
        }
    }
    serde_json::from_str(CATALOG).expect("the shipped recommendations catalog must parse")
}

/// The context window a computer-use model should default to on this machine.
///
/// Fara1.5 trains for 262k tokens, but the KV cache at that length exceeds
/// what a small host can hold, so the tier's `computer_use` recommendation
/// names a context that leaves room. This stays data-driven so a catalogue
/// override can tune it without a rebuild.
pub fn computer_use_context_for_memory(data_dir: &Path, memory_bytes: u64) -> u32 {
    const FALLBACK: u32 = 16_384;
    let catalog = catalog(data_dir);
    let Some(tier) = catalog.tier_for(memory_bytes) else {
        return FALLBACK;
    };
    tier.computer_use
        .as_ref()
        .and_then(|entry| entry.context_tokens)
        .filter(|value| *value >= 512)
        .unwrap_or(FALLBACK)
}

// ---------------------------------------------------------------------------
// Quantisation choice
// ---------------------------------------------------------------------------

/// One quantisation of a model, as a thing that can be downloaded.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct QuantChoice {
    /// Quant name when it was recognised, e.g. `Q4_K_M`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quant: Option<String>,
    /// Files to fetch, in order. More than one when the quant is sharded.
    pub files: Vec<String>,
    pub bytes: u64,
    /// True when nothing fitted the budget and this is simply the smallest
    /// build there is.
    pub tight: bool,
}

/// Strip a shard suffix, so the parts of one quantisation group together.
fn shard_group(path: &str) -> String {
    crate::models_store::shard_group(path)
}

/// Whether a GGUF filename is a companion (projector, drafter, …) rather than
/// the model weights. Repositories ship companions next to the weights — a
/// vision projector, a draft model for speculative decoding — and they are much
/// smaller than any real quant, so without this "the smallest file that fits"
/// reliably picks a 500MB projector and calls it a 26B model. The marker list
/// lives in `models_store` so the Discover file picker and the recommendation
/// resolver agree on what is a companion.
fn is_companion(path: &str) -> bool {
    crate::models_store::is_companion_filename(path)
}

/// One candidate build of a model: every shard of one quantisation.
#[derive(Debug, Clone)]
struct Candidate {
    group: String,
    files: Vec<String>,
    bytes: u64,
}

/// Group a repository's GGUF listing into candidate builds.
///
/// Companion files are dropped, and shards of one quantisation are summed, so
/// what comes back is the set of things that could actually be run.
fn candidates(files: &[(String, Option<u64>)]) -> Vec<Candidate> {
    let mut grouped: std::collections::BTreeMap<String, Candidate> =
        std::collections::BTreeMap::new();
    for (path, size) in files {
        if !path.to_ascii_lowercase().ends_with(".gguf") || is_companion(path) {
            continue;
        }
        let group = shard_group(path);
        let entry = grouped.entry(group.clone()).or_insert_with(|| Candidate {
            group,
            files: Vec::new(),
            bytes: 0,
        });
        entry.files.push(path.clone());
        entry.bytes = entry.bytes.saturating_add(size.unwrap_or(0));
    }
    for candidate in grouped.values_mut() {
        candidate.files.sort();
    }
    grouped.into_values().collect()
}

/// Whether a candidate is a build of a rung, by any of its names.
fn matches_rung(candidate: &Candidate, aliases: &[&str]) -> bool {
    let lower = candidate.group.to_ascii_lowercase();
    aliases.iter().any(|alias| lower.contains(alias))
}

/// Whether a file group names this quant as a whole token, so a pinned `Q2_0`
/// does not select a `PQ2_0` build.
fn names_quant(group: &str, quant: &str) -> bool {
    let lower = group.to_ascii_lowercase();
    let part_of_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    lower.match_indices(quant).any(|(start, _)| {
        !lower[..start].ends_with(part_of_name)
            && !lower[start + quant.len()..].starts_with(part_of_name)
    })
}

/// Prefer Unsloth's dynamic build of a rung over the plain one.
///
/// `UD-…_XL` quants spend their bits where the model is most sensitive, so at
/// the same nominal rung they are meaningfully better than a uniform quant and
/// only slightly larger.
fn dynamic_first(left: &Candidate, right: &Candidate) -> std::cmp::Ordering {
    let score = |candidate: &Candidate| {
        let lower = candidate.group.to_ascii_lowercase();
        u8::from(lower.contains("ud-")) + u8::from(lower.ends_with("_xl"))
    };
    score(right)
        .cmp(&score(left))
        .then(left.bytes.cmp(&right.bytes))
}

/// Choose the build of a model to install on a machine with this much memory.
///
/// Walks the quality ladder from the top and takes the first rung that fits the
/// weight budget. A repository whose quants are named in some other scheme —
/// and there are several — still resolves: the ladder simply matches nothing
/// and the largest build that fits is taken instead.
pub fn choose_quant(files: &[(String, Option<u64>)], memory_bytes: u64) -> Option<QuantChoice> {
    choose_quant_with_fraction(files, memory_bytes, WEIGHT_MEMORY_FRACTION)
}

/// Choose a build with a caller-chosen share of memory reserved for weights.
///
/// Computer-use models use a smaller fraction than chat so the KV cache for a
/// long screenshot trajectory has room beside the weights.
pub fn choose_quant_with_fraction(
    files: &[(String, Option<u64>)],
    memory_bytes: u64,
    weight_fraction: f64,
) -> Option<QuantChoice> {
    let budget = (memory_bytes as f64 * weight_fraction) as u64;
    let candidates = candidates(files);
    if candidates.is_empty() {
        return None;
    }

    for (rung, aliases) in QUANT_LADDER {
        let mut matching: Vec<&Candidate> = candidates
            .iter()
            .filter(|candidate| matches_rung(candidate, aliases))
            .collect();
        matching.sort_by(|left, right| dynamic_first(left, right));
        if let Some(choice) = matching
            .into_iter()
            .find(|candidate| candidate.bytes <= budget && candidate.bytes > 0)
        {
            return Some(QuantChoice {
                quant: Some(rung.to_owned()),
                files: choice.files.clone(),
                bytes: choice.bytes,
                tight: false,
            });
        }
    }

    // Nothing on the ladder fits, or this repository names its quants
    // differently. Take the largest build inside the budget.
    if let Some(choice) = candidates
        .iter()
        .filter(|candidate| candidate.bytes <= budget && candidate.bytes > 0)
        .max_by_key(|candidate| candidate.bytes)
    {
        return Some(QuantChoice {
            quant: None,
            files: choice.files.clone(),
            bytes: choice.bytes,
            tight: false,
        });
    }

    // Nothing fits at all. Offer the smallest build there is and say so, rather
    // than showing a recommendation with no way to act on it.
    candidates
        .iter()
        .filter(|candidate| candidate.bytes > 0)
        .min_by_key(|candidate| candidate.bytes)
        .map(|choice| QuantChoice {
            quant: None,
            files: choice.files.clone(),
            bytes: choice.bytes,
            tight: true,
        })
}

/// Pin a named quantisation rather than choosing by memory.
pub fn find_quant(files: &[(String, Option<u64>)], quant: &str) -> Option<QuantChoice> {
    let wanted = quant.to_ascii_lowercase();
    let mut matching: Vec<Candidate> = candidates(files)
        .into_iter()
        .filter(|candidate| names_quant(&candidate.group, &wanted))
        .collect();
    matching.sort_by(dynamic_first);
    matching.into_iter().next().map(|choice| QuantChoice {
        quant: Some(quant.to_owned()),
        files: choice.files,
        bytes: choice.bytes,
        tight: false,
    })
}

// ---------------------------------------------------------------------------
// What has been installed through the flow
// ---------------------------------------------------------------------------

/// A category that was installed from a recommendation, and which one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstalledRecommendation {
    /// The recommendation `id` in force when it was installed.
    pub recommendation_id: String,
    /// What it resolved to, for the record.
    #[serde(default)]
    pub model_id: Option<String>,
    /// Seconds since the Unix epoch, as a string.
    pub installed_at: String,
}

/// Which categories were set up through the recommendation flow.
///
/// Only these are worth telling anyone about when a recommendation changes: a
/// model chosen deliberately from Discover is nobody's business to second-guess.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecommendationState {
    /// Whether the person asked not to be told about any of this again.
    pub suppressed: bool,
    /// Category (`text`, `agent`, `image`, `video`, `voice`) → what was installed.
    pub installed: std::collections::BTreeMap<String, InstalledRecommendation>,
    /// Recommendation ids that were offered as a swap and declined, so a
    /// declined offer is not made again for the same model.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<String>,
    /// Durable setup runs created by the welcome/recommendations flow. Keeping
    /// this beside the installed-state record means leaving the screen or
    /// restarting the daemon cannot turn a multi-step install into an orphaned
    /// collection of downloads.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub setups: Vec<RecommendationSetup>,
}

/// A server-owned recommendation install workflow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecommendationSetup {
    pub id: String,
    pub recommendation_id: String,
    pub categories: Vec<String>,
    /// `pending`, `running`, `paused`, `completed`, `failed`, or `cancelled`.
    pub status: String,
    pub steps: Vec<RecommendationSetupStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One durable child operation of a recommendation setup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecommendationSetupStep {
    pub label: String,
    /// A serialized queued-work request, or `runtime-build` for the optional
    /// source-build/activation step.
    pub kind: String,
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub status: String,
}

pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("recommendation-state.json")
}

pub fn load_state(data_dir: &Path) -> RecommendationState {
    std::fs::read(state_path(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub async fn save_state(data_dir: &Path, state: &RecommendationState) -> anyhow::Result<()> {
    let path = state_path(data_dir);
    crate::persistence::write_json(&path, state, "recommendation state").await
}

/// Record one category without disturbing any other category that happens to
/// point at the same installed model.
///
/// Chat and agent commonly begin by sharing one model. If only the agent
/// recommendation changes later, accepting it must leave chat bound to the
/// original recommendation. This state operation deliberately has no model
/// deletion side effect; removing weights is a separate, explicit library
/// action.
pub fn record_install(
    state: &mut RecommendationState,
    category: String,
    recommendation_id: String,
    model_id: Option<String>,
    installed_at: String,
) {
    state.installed.insert(
        category,
        InstalledRecommendation {
            recommendation_id: recommendation_id.clone(),
            model_id,
            installed_at,
        },
    );
    state.dismissed.retain(|entry| entry != &recommendation_id);
}

/// A category whose recommendation has moved on since it was installed.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PendingSwap {
    pub category: String,
    pub installed_id: String,
    pub recommended_id: String,
    pub recommended_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// The categories worth offering a swap for.
///
/// Nothing is offered when the person opted out, for a category they did not
/// install through the flow, or for a swap they have already declined.
pub fn pending_swaps(
    catalog: &Catalog,
    state: &RecommendationState,
    tier: &Tier,
) -> Vec<PendingSwap> {
    if state.suppressed {
        return Vec::new();
    }
    let _ = catalog;
    let mut swaps = Vec::new();
    let mut consider =
        |category: &str, id: Option<&str>, label: Option<&str>, summary: Option<&str>| {
            let (Some(id), Some(label)) = (id, label) else {
                return;
            };
            let Some(installed) = state.installed.get(category) else {
                return;
            };
            if installed.recommendation_id == id || state.dismissed.iter().any(|entry| entry == id)
            {
                return;
            }
            swaps.push(PendingSwap {
                category: category.to_owned(),
                installed_id: installed.recommendation_id.clone(),
                recommended_id: id.to_owned(),
                recommended_label: label.to_owned(),
                summary: summary.map(ToOwned::to_owned),
            });
        };

    let agent = resolved_agent(tier);
    consider(
        "text",
        tier.text.as_ref().map(|entry| entry.id.as_str()),
        tier.text.as_ref().map(|entry| entry.label.as_str()),
        tier.text
            .as_ref()
            .and_then(|entry| entry.summary.as_deref()),
    );
    consider(
        "agent",
        agent.map(|entry| entry.id.as_str()),
        agent.map(|entry| entry.label.as_str()),
        agent.and_then(|entry| entry.summary.as_deref()),
    );
    consider(
        "image",
        tier.image.as_ref().map(|entry| entry.id.as_str()),
        tier.image.as_ref().map(|entry| entry.label.as_str()),
        tier.image
            .as_ref()
            .and_then(|entry| entry.summary.as_deref()),
    );
    consider(
        "video",
        tier.video.as_ref().map(|entry| entry.id.as_str()),
        tier.video.as_ref().map(|entry| entry.label.as_str()),
        tier.video
            .as_ref()
            .and_then(|entry| entry.summary.as_deref()),
    );
    consider(
        "computer_use",
        tier.computer_use.as_ref().map(|entry| entry.id.as_str()),
        tier.computer_use.as_ref().map(|entry| entry.label.as_str()),
        tier.computer_use
            .as_ref()
            .and_then(|entry| entry.summary.as_deref()),
    );
    swaps
}

/// The model agent work should use at a tier.
///
/// A tier that names no agent model, or one that cannot run on this machine,
/// uses the chat model — the agent still needs something to think with, and the
/// chat recommendation is already known to fit.
pub fn resolved_agent(tier: &Tier) -> Option<&RepoRecommendation> {
    match tier.agent.as_ref() {
        Some(agent) if agent.runs_here() => Some(agent),
        _ => tier.text.as_ref(),
    }
}

/// Every agent choice that is available on this machine, default first.
pub fn resolved_agent_options(tier: &Tier) -> Vec<&RepoRecommendation> {
    let mut options = Vec::new();
    if let Some(agent) = resolved_agent(tier) {
        options.push(agent);
    }
    for agent in &tier.agent_options {
        if agent.runs_here() && !options.iter().any(|existing| existing.id == agent.id) {
            options.push(agent);
        }
    }
    options
}

/// Why the tier's own agent model was not used, when it was not.
pub fn agent_substitution_note(tier: &Tier) -> Option<&str> {
    let agent = tier.agent.as_ref()?;
    if agent.runs_here() {
        return None;
    }
    agent.unavailable_note.as_deref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gb(value: u64) -> u64 {
        value * 1024 * 1024 * 1024
    }

    #[test]
    fn the_shipped_catalog_parses_and_covers_the_documented_tiers() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let sizes: Vec<u32> = catalog.tiers.iter().map(|tier| tier.min_gb).collect();
        assert_eq!(sizes, vec![8, 16, 24, 32, 48, 64, 96, 192]);
        let personaplex = catalog
            .voice
            .as_ref()
            .and_then(|voice| voice.models.iter().find(|model| model.id == "personaplex"))
            .expect("the shipped voice recommendation includes PersonaPlex");
        assert_eq!(personaplex.repo_id, "nvidia/personaplex-7b-v1");
        assert!(personaplex.gated);
    }

    #[test]
    fn recommends_fish_realtime_when_linux_gpu_memory_fits() {
        use crate::{
            hardware::{HardwareInfo, RuntimeTargetInfo},
            runtime_settings::RuntimeTarget,
        };

        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let make_hw = |os: &'static str, vram_gb: Option<u64>, ram_gb: u64, cuda: bool| {
            let vram = vram_gb.map(gb);
            HardwareInfo {
                os,
                architecture: "x86_64",
                logical_cpus: 32,
                memory_bytes: Some(gb(ram_gb)),
                vram_bytes: vram,
                total_vram_bytes: vram,
                gpu_offload_memory_bytes: vram,
                usable_model_memory_bytes: vram.or(Some(gb(ram_gb))),
                gpu: cuda.then(|| "NVIDIA B200".into()),
                gpu_arch: None,
                amd_apu: false,
                intel_igpu: false,
                targets: vec![RuntimeTargetInfo {
                    id: RuntimeTarget::Cuda,
                    name: "CUDA",
                    available: cuda,
                    recommended: cuda,
                    managed_install: false,
                    detail: String::new(),
                }],
                recommended_target: if cuda {
                    RuntimeTarget::Cuda
                } else {
                    RuntimeTarget::Cpu
                },
            }
        };

        // 96 GB single-GPU Linux CUDA host recommends Fish Realtime1-Mini.
        let rtx_96 = make_hw("linux", Some(96), 128, true);
        let voice_96 = catalog
            .voice_for(&rtx_96, false)
            .expect("96 GB Linux CUDA host should recommend Fish Realtime1-Mini");
        assert_eq!(voice_96.models[0].id, "fish-realtime1-mini-thinker");

        // 2x48 GB multi-GPU Linux CUDA host (aggregate 96 GB) recommends Fish.
        let mut dual_48 = make_hw("linux", Some(48), 128, true);
        dual_48.total_vram_bytes = Some(gb(96));
        let voice_dual = catalog
            .voice_for(&dual_48, false)
            .expect("2x48 GB Linux CUDA host should recommend Fish Realtime1-Mini");
        assert_eq!(voice_dual.models[0].id, "fish-realtime1-mini-thinker");

        // 128 GB unified-memory Linux CUDA host (e.g. DGX Spark) recommends Fish.
        let spark = make_hw("linux", None, 128, true);
        let voice_spark = catalog
            .voice_for(&spark, false)
            .expect("128 GB unified Linux CUDA host should recommend Fish");
        assert_eq!(voice_spark.models[0].id, "fish-realtime1-mini-thinker");

        // 192 GB Linux CUDA host recommends Fish Realtime1-Mini even without HF token.
        let big_linux = make_hw("linux", Some(192), 256, true);
        let voice = catalog
            .voice_for(&big_linux, false)
            .expect("Fish Realtime1-Mini should be recommended without an HF token");
        assert_eq!(voice.models[0].id, "fish-realtime1-mini-thinker");
        assert_eq!(voice.models[0].kind, "vllm-omni");
        assert_eq!(voice.models[0].repo_id, "fishaudio/realtime1-mini-thinker");

        // 24 GB Linux CUDA host falls back to PersonaPlex (requires HF token).
        let small_linux = make_hw("linux", Some(24), 128, true);
        assert!(catalog.voice_for(&small_linux, false).is_none());
        let fallback = catalog
            .voice_for(&small_linux, true)
            .expect("PersonaPlex fallback with HF token");
        assert_eq!(fallback.models[0].id, "personaplex");

        // 192 GB macOS Apple Silicon unified memory keeps PersonaPlex primary
        // when HF token is set and also surfaces experimental Fish MLX.
        let mut big_mac = make_hw("macos", None, 192, false);
        big_mac.architecture = "aarch64";
        let mac_voice = catalog
            .voice_for(&big_mac, true)
            .expect("macOS offers PersonaPlex + experimental Fish MLX");
        assert_eq!(mac_voice.models[0].id, "personaplex");
        assert!(!mac_voice.experimental);
        assert_eq!(mac_voice.alternatives.len(), 1);
        assert!(mac_voice.alternatives[0].experimental);
        assert_eq!(
            mac_voice.alternatives[0].models[0].id,
            "fish-realtime1-mini-thinker-mlx-4bit"
        );
        assert_eq!(mac_voice.alternatives[0].models[0].kind, "fish-mlx");

        // Without an HF token, 32 GB+ Apple Silicon still recommends experimental Fish MLX.
        let mut mac_32 = make_hw("macos", None, 32, false);
        mac_32.architecture = "aarch64";
        let mac_32_voice = catalog
            .voice_for(&mac_32, false)
            .expect("32 GB Apple Silicon should offer experimental Fish MLX without HF token");
        assert!(mac_32_voice.experimental);
        assert_eq!(
            mac_32_voice.models[0].repo_id,
            "pratikgx/realtime1-mini-thinker-mlx-4bit"
        );

        // 16 GB Apple Silicon is too small for Fish MLX; Intel Mac cannot run MLX.
        let mut mac_16 = make_hw("macos", None, 16, false);
        mac_16.architecture = "aarch64";
        assert!(catalog.voice_for(&mac_16, false).is_none());
        let mut intel_mac = make_hw("macos", None, 64, false);
        intel_mac.architecture = "x86_64";
        assert!(catalog.voice_for(&intel_mac, false).is_none());
    }

    /// Every tier names a computer-use model, the 16 GB tier picks a quant
    /// that leaves room for the vision projector and a long trajectory, and
    /// small tiers get a context that keeps their KV cache affordable.
    #[test]
    fn every_tier_names_a_computer_use_model() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        for tier in &catalog.tiers {
            let computer_use = tier
                .computer_use
                .as_ref()
                .unwrap_or_else(|| panic!("tier {} has no computer_use", tier.min_gb));
            assert!(!computer_use.repo_id.starts_with("TODO"));
            assert!(!computer_use.repo_id.contains("TODO"));
            assert!(computer_use.summary.is_some());
            let context = computer_use
                .context_tokens
                .expect("computer_use carries a recommended context");
            assert!((8_192..=262_144).contains(&context));
            assert!(context <= 262_144);
        }
        // The smallest tier is capped well below the trained 262k ceiling so
        // its KV cache fits beside the weights and the projector.
        assert_eq!(
            catalog
                .tier_for(gb(8))
                .unwrap()
                .computer_use
                .as_ref()
                .unwrap()
                .context_tokens,
            Some(16_384)
        );
        assert_eq!(
            catalog
                .tier_for(gb(16))
                .unwrap()
                .computer_use
                .as_ref()
                .unwrap()
                .quant
                .as_deref(),
            Some("Q5_K_M")
        );
        assert_eq!(
            catalog
                .tier_for(gb(8))
                .unwrap()
                .computer_use
                .as_ref()
                .unwrap()
                .repo_id,
            "bartowski/Fara1.5-4B-GGUF"
        );
        assert_eq!(
            catalog
                .tier_for(gb(48))
                .unwrap()
                .computer_use
                .as_ref()
                .unwrap()
                .repo_id,
            "bartowski/Fara1.5-27B-GGUF"
        );
    }

    /// A machine between two tiers gets the smaller one; it cannot hold what
    /// the larger tier assumes.
    #[test]
    fn a_tier_is_the_largest_that_fits() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        assert_eq!(catalog.tier_for(gb(8)).unwrap().min_gb, 8);
        assert_eq!(catalog.tier_for(gb(20)).unwrap().min_gb, 16);
        assert_eq!(catalog.tier_for(gb(128)).unwrap().min_gb, 96);
        assert_eq!(catalog.tier_for(gb(512)).unwrap().min_gb, 192);
        // Below the smallest tier there is nothing honest to suggest.
        assert!(catalog.tier_for(gb(4)).is_none());
    }

    #[test]
    fn a_near_16_gib_card_uses_the_16_gb_tier() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        // RX 7800 XT's DRM value is 16 MiB below 16 GiB.
        let reported = gb(16) - 16 * 1024 * 1024;
        assert_eq!(catalog.tier_for(reported).unwrap().min_gb, 16);
    }

    #[test]
    fn a_tier_without_an_agent_model_uses_its_chat_model() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let tier = catalog.tier_for(gb(16)).unwrap();
        assert!(tier.agent.is_none());
        assert_eq!(
            resolved_agent(tier).unwrap().id,
            tier.text.as_ref().unwrap().id
        );
    }

    /// A projector or draft model is much smaller than any real quant, so
    /// without excluding them "the smallest build" is reliably wrong.
    #[test]
    fn companion_files_are_not_mistaken_for_the_model() {
        let files = vec![
            ("mmproj-F16.gguf".to_owned(), Some(1_200_000_000)),
            (
                "mtp-gemma-4-26B-A4B-it-Q8_0.gguf".to_owned(),
                Some(500_000_000),
            ),
            (
                "gemma-4-26B-A4B-it-UD-Q4_K_M.gguf".to_owned(),
                Some(16_900_000_000),
            ),
        ];
        let choice = choose_quant(&files, gb(32)).unwrap();
        assert_eq!(choice.quant.as_deref(), Some("Q4_K_M"));
        assert_eq!(choice.files, vec!["gemma-4-26B-A4B-it-UD-Q4_K_M.gguf"]);
    }

    /// The real ladder from `unsloth/gemma-4-26B-A4B-it-GGUF`, so the rule is
    /// tested against the sizes it will actually meet.
    #[test]
    fn picks_the_best_rung_that_fits_the_budget() {
        let files = vec![
            (
                "gemma-4-26B-A4B-it-UD-Q2_K_XL.gguf".to_owned(),
                Some(10_500_000_000),
            ),
            (
                "gemma-4-26B-A4B-it-UD-Q3_K_M.gguf".to_owned(),
                Some(12_700_000_000),
            ),
            (
                "gemma-4-26B-A4B-it-UD-Q4_K_M.gguf".to_owned(),
                Some(16_900_000_000),
            ),
            (
                "gemma-4-26B-A4B-it-UD-Q5_K_M.gguf".to_owned(),
                Some(21_200_000_000),
            ),
            (
                "gemma-4-26B-A4B-it-UD-Q6_K.gguf".to_owned(),
                Some(23_200_000_000),
            ),
            (
                "gemma-4-26B-A4B-it-Q8_0.gguf".to_owned(),
                Some(26_900_000_000),
            ),
        ];
        // 24GB machine: 14.4GB budget.
        assert_eq!(
            choose_quant(&files, gb(24)).unwrap().quant.as_deref(),
            Some("Q3_K_M")
        );
        // 32GB machine: 19.2GB budget.
        assert_eq!(
            choose_quant(&files, gb(32)).unwrap().quant.as_deref(),
            Some("Q4_K_M")
        );
        // 48GB machine: 28.8GB budget, so the whole ladder is available.
        assert_eq!(
            choose_quant(&files, gb(48)).unwrap().quant.as_deref(),
            Some("Q8_0")
        );
    }

    /// Unsloth publishes both a uniform and a dynamic build of a rung; the
    /// dynamic one is better at nearly the same size.
    #[test]
    fn a_dynamic_build_of_a_rung_wins_over_the_uniform_one() {
        let files = vec![
            ("model-Q4_K_M.gguf".to_owned(), Some(16_000_000_000)),
            ("model-UD-Q4_K_XL.gguf".to_owned(), Some(17_000_000_000)),
        ];
        let choice = choose_quant(&files, gb(48)).unwrap();
        assert_eq!(choice.files, vec!["model-UD-Q4_K_XL.gguf"]);
    }

    /// A quant too large for one file is published as shards, which are one
    /// choice and have to be downloaded together.
    #[test]
    fn shards_of_one_quant_are_one_choice() {
        let files = vec![
            (
                "Laguna-S-2.1-UD-Q4_K_M-00001-of-00002.gguf".to_owned(),
                Some(40_000_000_000),
            ),
            (
                "Laguna-S-2.1-UD-Q4_K_M-00002-of-00002.gguf".to_owned(),
                Some(33_100_000_000),
            ),
        ];
        let choice = choose_quant(&files, gb(128)).unwrap();
        assert_eq!(choice.quant.as_deref(), Some("Q4_K_M"));
        assert_eq!(choice.files.len(), 2);
        assert_eq!(choice.bytes, 73_100_000_000);
    }

    /// `prism-ml/Bonsai-27B-gguf` names its builds in a scheme the ladder does
    /// not recognise, and ships a speculative-decoding drafter (`dspark`)
    /// alongside the weights that is large enough to fool a size-based fallback
    /// otherwise. The recommendation still has to resolve to the real model.
    #[test]
    fn an_unfamiliar_quant_scheme_falls_back_to_the_largest_that_fits() {
        let files = vec![
            ("Bonsai-27B-mmproj-Q8_0.gguf".to_owned(), Some(600_000_000)),
            (
                "Bonsai-27B-dspark-Q4_1.gguf".to_owned(),
                Some(1_800_000_000),
            ),
            ("Bonsai-27B-Q1_0.gguf".to_owned(), Some(3_800_000_000)),
            (
                "Bonsai-27B-dspark-bf16.gguf".to_owned(),
                Some(7_300_000_000),
            ),
            ("Bonsai-27B-F16.gguf".to_owned(), Some(53_800_000_000)),
        ];
        // 8GB machine: 4.8GB budget. The projector and drafter must not be
        // chosen; the only real build that fits is the 1-bit pack.
        let small = choose_quant(&files, gb(8)).unwrap();
        assert_eq!(small.files, vec!["Bonsai-27B-Q1_0.gguf"]);
        assert!(!small.tight);
        // 16GB machine: 9.6GB budget. The 7.3GB dspark-bf16 drafter would have
        // been picked by the size fallback before `dspark` was a companion
        // marker; it must now still resolve to the 1-bit model, since the
        // 53.8GB full-precision build does not fit.
        let larger = choose_quant(&files, gb(16)).unwrap();
        assert_eq!(larger.files, vec!["Bonsai-27B-Q1_0.gguf"]);
    }

    #[test]
    fn a_pinned_ternary_recommendation_does_not_select_the_unsupported_pq_variant() {
        let files = vec![
            (
                "Ternary-Bonsai-27B-PQ2_0.gguf".to_owned(),
                Some(5_900_000_000),
            ),
            (
                "Ternary-Bonsai-27B-Q2_0.gguf".to_owned(),
                Some(5_900_000_000),
            ),
            (
                "Ternary-Bonsai-27B-Q2_g64.gguf".to_owned(),
                Some(7_600_000_000),
            ),
        ];

        let choice = find_quant(&files, "Q2_g64").unwrap();
        assert_eq!(choice.files, vec!["Ternary-Bonsai-27B-Q2_g64.gguf"]);
    }

    /// Bonsai 2.5 publishes fork-only `PQ2_0` and `PTQ1_0` packs beside the
    /// `Q2_0` one upstream llama.cpp loads; a substring match would take the
    /// smaller `PQ2_0`.
    #[test]
    fn a_pinned_quant_matches_a_whole_name_token() {
        let files: Vec<(String, Option<u64>)> = [
            ("Ternary-Bonsai-2.5-27B-PTQ1_0.gguf", 6_000_000_000),
            ("Ternary-Bonsai-2.5-27B-PQ2_0.gguf", 7_300_000_000),
            ("Ternary-Bonsai-2.5-27B-PQ2_0-mtp.gguf", 7_500_000_000),
            ("Ternary-Bonsai-2.5-27B-Q2_0.gguf", 7_700_000_000),
            ("Ternary-Bonsai-2.5-27B-Q2_0-mtp.gguf", 7_900_000_000),
            ("Ternary-Bonsai-2.5-27B-mmproj-Q8_0.gguf", 600_000_000),
        ]
        .into_iter()
        .map(|(name, size)| (name.to_owned(), Some(size)))
        .collect();

        let choice = find_quant(&files, "Q2_0").unwrap();
        assert_eq!(choice.files, vec!["Ternary-Bonsai-2.5-27B-Q2_0.gguf"]);
        assert!(find_quant(&files, "Q2").is_none());
    }

    /// The Bonsai recommendations pin the packs upstream llama.cpp loads. The
    /// first-generation repository also ships a PrismML drafter whose legacy
    /// group-128 embedding mainline cannot read, so it skips drafts.
    #[test]
    fn bonsai_recommendations_are_mainline_only() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let one_bit = catalog.tier_for(gb(8)).unwrap().text.as_ref().unwrap();
        let ternary = catalog.tier_for(gb(16)).unwrap().text.as_ref().unwrap();
        assert_eq!(one_bit.repo_id, "prism-ml/Bonsai-27B-gguf");
        assert_eq!(one_bit.quant.as_deref(), Some("Q1_0"));
        assert!(
            one_bit.skip_drafts,
            "1-bit Bonsai must not offer the dspark drafter"
        );
        assert_eq!(ternary.repo_id, "prism-ml/Ternary-Bonsai-2.5-27B-GGUF");
        assert_eq!(ternary.quant.as_deref(), Some("Q2_0"));
    }

    /// Inkling 2 Mini needs 32 GB to hold a 4-bit build, which is also what
    /// its publisher recommends; below that Gemma stays the chat model.
    #[test]
    fn inkling_is_the_chat_model_where_a_four_bit_build_fits() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let chat = |memory| {
            let tier = catalog.tier_for(gb(memory)).unwrap();
            tier.text.as_ref().unwrap().repo_id.clone()
        };
        assert_eq!(chat(24), "unsloth/gemma-4-26B-A4B-it-GGUF");
        for memory in [32, 48, 64, 96] {
            assert_eq!(chat(memory), "bartowski/Inkling-2-Mini-GGUF");
        }

        let files: Vec<(String, Option<u64>)> = [
            ("mmproj-Inkling-2-Mini-f16.gguf", 600_000_000),
            ("Inkling-2-Mini-Q2_K.gguf", 11_900_000_000),
            ("Inkling-2-Mini-Q3_K_M.gguf", 14_600_000_000),
            ("Inkling-2-Mini-Q4_K_M.gguf", 18_700_000_000),
            ("Inkling-2-Mini-Q5_K_M.gguf", 21_200_000_000),
            ("Inkling-2-Mini-Q6_K.gguf", 24_700_000_000),
            ("Inkling-2-Mini-Q8_0.gguf", 27_800_000_000),
        ]
        .into_iter()
        .map(|(name, size)| (name.to_owned(), Some(size)))
        .collect();
        let quant = |memory| choose_quant(&files, gb(memory)).unwrap().quant.unwrap();
        assert_eq!(quant(24), "Q3_K_M");
        assert_eq!(quant(32), "Q4_K_M");
        assert_eq!(quant(48), "Q8_0");
    }

    fn sized(files: &[(&str, u64)]) -> Vec<(String, Option<u64>)> {
        files
            .iter()
            .map(|(name, size)| ((*name).to_owned(), Some(*size)))
            .collect()
    }

    #[test]
    fn qwen_3_8_is_the_agent_and_its_separate_mtp_head_is_never_the_model() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        for memory in [24, 32, 48, 64] {
            let tier = catalog.tier_for(gb(memory)).unwrap();
            let agent = tier.agent.as_ref().unwrap();
            assert_eq!(agent.repo_id, "unsloth/Qwen3.8-27B-GGUF");
            assert!(!agent.skip_drafts, "the MTP head is offered as the drafter");
        }

        let files = sized(&[
            ("BF16/Qwen3.8-27B-BF16-00001-of-00002.gguf", 49_986_159_616),
            ("BF16/Qwen3.8-27B-BF16-00002-of-00002.gguf", 4_671_576_000),
            ("MTP/mtp-Qwen3.8-27B-Q4_0.gguf", 1_369_590_656),
            ("Qwen3.8-27B-Q4_0.gguf", 16_056_478_688),
            ("Qwen3.8-27B-Q8_0.gguf", 29_047_086_048),
            ("Qwen3.8-27B-UD-Q2_K_XL.gguf", 9_948_666_784),
            ("Qwen3.8-27B-UD-Q3_K_XL.gguf", 13_146_393_504),
            ("Qwen3.8-27B-UD-Q4_K_M.gguf", 16_564_259_744),
            ("Qwen3.8-27B-UD-Q4_K_XL.gguf", 17_659_407_264),
            ("Qwen3.8-27B-UD-Q5_K_XL.gguf", 20_976_962_464),
            ("Qwen3.8-27B-UD-Q6_K_XL.gguf", 25_299_061_664),
            ("imatrix_unsloth.gguf", 13_642_656),
            ("mmproj-F16.gguf", 927_607_488),
        ]);
        let file = |memory| choose_quant(&files, gb(memory)).unwrap().files;
        assert_eq!(file(24), ["Qwen3.8-27B-UD-Q3_K_XL.gguf"]);
        assert_eq!(file(32), ["Qwen3.8-27B-UD-Q4_K_XL.gguf"]);
        assert_eq!(file(48), ["Qwen3.8-27B-Q8_0.gguf"]);
        assert_eq!(file(64), ["Qwen3.8-27B-Q8_0.gguf"]);
    }

    #[test]
    fn flint_is_the_agent_option_where_more_than_a_two_bit_build_fits() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let option = |memory| {
            let tier = catalog.tier_for(gb(memory)).unwrap();
            tier.agent_options[0].repo_id.clone()
        };
        assert_eq!(option(24), "unsloth/Qwen3.6-35B-A3B-MTP-GGUF");
        for memory in [32, 48, 64] {
            assert_eq!(option(memory), "unsloth/flint-GGUF");
        }

        let files = sized(&[
            ("BF16/flint-BF16-00001-of-00003.gguf", 5_421_216),
            ("BF16/flint-BF16-00002-of-00003.gguf", 49_945_779_296),
            ("BF16/flint-BF16-00003-of-00003.gguf", 29_625_278_688),
            ("flint-Q8_0.gguf", 42_301_076_928),
            ("flint-UD-Q2_K_XL.gguf", 13_562_207_680),
            ("flint-UD-Q3_K_XL.gguf", 18_494_977_472),
            ("flint-UD-Q4_K_XL.gguf", 25_054_688_704),
            ("flint-UD-Q5_K_XL.gguf", 29_919_491_520),
            ("flint-UD-Q6_K_XL.gguf", 36_319_999_424),
        ]);
        let file = |memory| choose_quant(&files, gb(memory)).unwrap().files;
        assert_eq!(file(24), ["flint-UD-Q2_K_XL.gguf"]);
        assert_eq!(file(32), ["flint-UD-Q3_K_XL.gguf"]);
        assert_eq!(file(48), ["flint-UD-Q5_K_XL.gguf"]);
        assert_eq!(file(64), ["flint-UD-Q6_K_XL.gguf"]);
    }

    #[test]
    fn ornith_is_the_largest_tier_model_and_resolves_its_sharded_builds() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let chat = |memory| {
            let tier = catalog.tier_for(gb(memory)).unwrap();
            tier.text.as_ref().unwrap().repo_id.clone()
        };
        assert_eq!(chat(192), "unsloth/Ornith-1.5-122B-GGUF");
        assert_eq!(chat(96), "bartowski/Inkling-2-Mini-GGUF");

        let files = sized(&[
            ("Ornith-1.5-122B-UD-Q2_K_XL.gguf", 44_533_952_768),
            ("Q8_0/Ornith-1.5-122B-Q8_0-00001-of-00004.gguf", 10_942_929),
            (
                "Q8_0/Ornith-1.5-122B-Q8_0-00002-of-00004.gguf",
                49_855_668_288,
            ),
            (
                "Q8_0/Ornith-1.5-122B-Q8_0-00003-of-00004.gguf",
                49_903_347_168,
            ),
            (
                "Q8_0/Ornith-1.5-122B-Q8_0-00004-of-00004.gguf",
                32_785_752_352,
            ),
            (
                "UD-Q4_K_XL/Ornith-1.5-122B-UD-Q4_K_XL-00001-of-00003.gguf",
                10_942_929,
            ),
            (
                "UD-Q4_K_XL/Ornith-1.5-122B-UD-Q4_K_XL-00002-of-00003.gguf",
                49_971_099_680,
            ),
            (
                "UD-Q4_K_XL/Ornith-1.5-122B-UD-Q4_K_XL-00003-of-00003.gguf",
                29_731_729_056,
            ),
            (
                "UD-Q5_K_XL/Ornith-1.5-122B-UD-Q5_K_XL-00001-of-00003.gguf",
                10_942_929,
            ),
            (
                "UD-Q5_K_XL/Ornith-1.5-122B-UD-Q5_K_XL-00002-of-00003.gguf",
                49_598_966_816,
            ),
            (
                "UD-Q5_K_XL/Ornith-1.5-122B-UD-Q5_K_XL-00003-of-00003.gguf",
                45_002_029_760,
            ),
            (
                "UD-Q6_K_XL/Ornith-1.5-122B-UD-Q6_K_XL-00001-of-00004.gguf",
                10_942_929,
            ),
            (
                "UD-Q6_K_XL/Ornith-1.5-122B-UD-Q6_K_XL-00002-of-00004.gguf",
                49_676_529_056,
            ),
            (
                "UD-Q6_K_XL/Ornith-1.5-122B-UD-Q6_K_XL-00003-of-00004.gguf",
                49_911_179_808,
            ),
            (
                "UD-Q6_K_XL/Ornith-1.5-122B-UD-Q6_K_XL-00004-of-00004.gguf",
                14_623_756_160,
            ),
            ("mmproj-F16.gguf", 908_724_544),
        ]);
        let choice = choose_quant(&files, gb(192)).unwrap();
        assert!(!choice.tight);
        assert_eq!(choice.files.len(), 4);
        assert!(choice.files[0].starts_with("UD-Q6_K_XL/"));
    }

    /// Nothing fitting is a fact worth stating, not a reason to show no model.
    #[test]
    fn a_model_that_cannot_fit_is_offered_with_a_warning() {
        let files = vec![("huge-Q8_0.gguf".to_owned(), Some(300_000_000_000))];
        let choice = choose_quant(&files, gb(16)).unwrap();
        assert!(choice.tight);
        assert_eq!(choice.bytes, 300_000_000_000);
    }

    #[test]
    fn a_repository_with_no_weights_resolves_to_nothing() {
        let files = vec![("mmproj-F16.gguf".to_owned(), Some(1_000_000))];
        assert!(choose_quant(&files, gb(64)).is_none());
    }

    #[tokio::test]
    async fn swaps_are_offered_only_for_what_the_flow_installed() {
        let dir = tempfile::tempdir().unwrap();
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let tier = catalog.tier_for(gb(32)).unwrap();

        let mut state = RecommendationState::default();
        // Installed a model that is no longer the recommendation.
        state.installed.insert(
            "text".into(),
            InstalledRecommendation {
                recommendation_id: "something-older".into(),
                model_id: None,
                installed_at: "1767225600".into(),
            },
        );
        save_state(dir.path(), &state).await.unwrap();
        let loaded = load_state(dir.path());

        let swaps = pending_swaps(&catalog, &loaded, tier);
        assert_eq!(swaps.len(), 1);
        assert_eq!(swaps[0].category, "text");
        assert_eq!(swaps[0].recommended_id, tier.text.as_ref().unwrap().id);
    }

    #[test]
    fn opting_out_silences_every_category() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let tier = catalog.tier_for(gb(32)).unwrap();
        let mut state = RecommendationState {
            suppressed: true,
            ..RecommendationState::default()
        };
        state.installed.insert(
            "text".into(),
            InstalledRecommendation {
                recommendation_id: "something-older".into(),
                model_id: None,
                installed_at: "1767225600".into(),
            },
        );
        assert!(pending_swaps(&catalog, &state, tier).is_empty());
    }

    #[test]
    fn a_declined_swap_is_not_offered_again() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let tier = catalog.tier_for(gb(32)).unwrap();
        let recommended = tier.text.as_ref().unwrap().id.clone();
        let mut state = RecommendationState {
            dismissed: vec![recommended],
            ..RecommendationState::default()
        };
        state.installed.insert(
            "text".into(),
            InstalledRecommendation {
                recommendation_id: "something-older".into(),
                model_id: None,
                installed_at: "1767225600".into(),
            },
        );
        assert!(pending_swaps(&catalog, &state, tier).is_empty());
    }

    #[test]
    fn upgrading_agent_preserves_a_chat_model_the_categories_used_to_share() {
        let catalog: Catalog = serde_json::from_str(CATALOG).unwrap();
        let tier = catalog.tier_for(gb(128)).unwrap();
        let text = tier.text.as_ref().unwrap();
        let agent = resolved_agent(tier).unwrap();
        assert_ne!(text.id, agent.id);

        // Both categories originally shared the current chat recommendation.
        let shared = InstalledRecommendation {
            recommendation_id: text.id.clone(),
            model_id: Some("gguf:shared-chat-model".into()),
            installed_at: "1767225600".into(),
        };
        let mut state = RecommendationState::default();
        state.installed.insert("text".into(), shared.clone());
        state.installed.insert("agent".into(), shared);

        // Only agent moved, so only agent should be offered a swap.
        let swaps = pending_swaps(&catalog, &state, tier);
        assert_eq!(swaps.len(), 1);
        assert_eq!(swaps[0].category, "agent");
        assert_eq!(swaps[0].recommended_id, agent.id);

        record_install(
            &mut state,
            "agent".into(),
            agent.id.clone(),
            Some("gguf:new-agent-model".into()),
            "1767225700".into(),
        );

        let chat = state.installed.get("text").unwrap();
        assert_eq!(chat.recommendation_id, text.id);
        assert_eq!(chat.model_id.as_deref(), Some("gguf:shared-chat-model"));
        assert_eq!(
            state.installed.get("agent").unwrap().recommendation_id,
            agent.id
        );
    }
}
