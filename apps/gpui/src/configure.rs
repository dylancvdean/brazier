use super::*;
use crate::panels::entries;
use anyhow::{Context as _, Result, ensure};
use serde_json::json;

#[derive(Clone, Copy)]
enum Kind {
    Number,
    Flag,
    Text,
}
use Kind::*;
type Field = (&'static str, Kind, Entity<InputState>);

fn schema(model: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    match model.split(':').next().unwrap_or_default() {
        "vllm-omni" | "fish-mlx" => ("voice", "", "", "persona_text extra_args"),
        "streaming-asr" => ("transcription", "lookahead", "", "extra_args"),
        "whisper" => (
            "transcription",
            "beam_size best_of temperature max_context max_len threads word_threshold entropy_threshold logprob_threshold no_speech_threshold",
            "translate split_on_word no_fallback suppress_nst flash_attention",
            "language initial_prompt extra_args",
        ),
        "remote" => (
            "text",
            "temperature top_k top_p min_p max_tokens seed presence_penalty frequency_penalty max_subagents",
            "enable_reasoning capability_vision capability_reasoning capability_tools capability_computer_use",
            "system_prompt subagent_model research_model stop",
        ),
        "mlx" | "mlx-vlm" => (
            "text",
            "gpu_memory_gib ram_memory_gib context_size max_tokens temperature top_k top_p min_p typical_p repeat_penalty repeat_last_n presence_penalty frequency_penalty seed reasoning_budget_tokens threads max_subagents",
            "ssd_streaming enable_reasoning capability_vision capability_reasoning capability_tools capability_computer_use",
            "system_prompt subagent_model research_model stop extra_args",
        ),
        "sdcpp-image" => (
            "image",
            "width height steps cfg_scale guidance img_cfg_scale seed batch_count strength clip_skip eta slg_scale skip_layer_start skip_layer_end flow_shift threads max_vram",
            "vae_tiling vae_on_cpu clip_on_cpu diffusion_fa auto_fit stream_layers offload_to_cpu",
            "sampling_method schedule skip_layers params_backend rng negative_prompt extra_args",
        ),
        "sdcpp-video" => (
            "video",
            "width height steps cfg_scale guidance img_cfg_scale seed batch_count strength clip_skip eta slg_scale skip_layer_start skip_layer_end flow_shift threads max_vram video_frames fps",
            "vae_tiling vae_on_cpu clip_on_cpu diffusion_fa auto_fit stream_layers offload_to_cpu",
            "sampling_method schedule skip_layers params_backend rng negative_prompt extra_args",
        ),
        _ => (
            "text",
            "gpu_memory_gib ram_memory_gib context_size max_tokens temperature top_k top_p min_p typical_p repeat_penalty repeat_last_n presence_penalty frequency_penalty seed reasoning_budget_tokens threads gpu_layers batch_size ubatch_size max_subagents main_gpu n_cpu_moe cache_reuse defrag_threshold rope_freq_base rope_freq_scale yarn_orig_ctx mtp_draft_tokens dry_multiplier dry_base dry_allowed_length mirostat mirostat_tau mirostat_eta",
            "ssd_streaming enable_reasoning flash_attention parallel_subagents mtp mlock no_mmap jinja capability_vision capability_reasoning capability_tools capability_computer_use",
            "system_prompt subagent_model research_model kv_cache_type_k kv_cache_type_v rope_scaling tensor_split split_mode vision_projector speculative_draft_model speculative_draft_type stop chat_template extra_args",
        ),
    }
}

fn convert(input: &str, ty: Kind) -> Result<Value> {
    if input.is_empty() {
        return Ok(Value::Null);
    }
    match ty {
        Text => Ok(json!(input)),
        Number => {
            let n: serde_json::Number =
                serde_json::from_str(input.trim()).context("Enter a number")?;
            Ok(Value::Number(n))
        }
        Flag => Ok(json!(
            input
                .trim()
                .parse::<bool>()
                .context("Enter true or false")?
        )),
    }
}

fn field_display(key: &str, value: &Value) -> String {
    if let Some(items) = value.as_array() {
        let strings: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
        if key == "stop" {
            return strings.join(", ");
        }
        return shlex::try_join(strings.iter().copied()).unwrap_or_else(|_| strings.join(" "));
    }
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_f64().map(crate::ember::format_decimal))
        .unwrap_or_else(|| value.to_string())
}

fn numeric_field(key: &str) -> Option<crate::ember::NumericField> {
    use crate::ember::NumericField;
    Some(match key {
        "temperature" | "temperature_whisper" => NumericField::decimal("Temperature", 0., 2.),
        "top_p" => NumericField::decimal("Top P", 0., 1.),
        "top_k" => NumericField::integer("Top K", 0, 1000),
        "min_p" => NumericField::decimal("Min P", 0., 1.),
        "typical_p" => NumericField::decimal("Typical P", 0., 1.),
        "repeat_penalty" => NumericField::decimal("Repetition penalty", 0., 10.),
        "presence_penalty" | "frequency_penalty" => NumericField::decimal("Penalty", -2., 2.),
        "context_size" => NumericField::integer("Context length", 1, u32::MAX as i64),
        "max_tokens" => NumericField::integer("Max tokens", 1, u32::MAX as i64),
        "reasoning_budget_tokens" => NumericField::integer("Thinking budget", 1, u32::MAX as i64),
        "threads" => NumericField::integer("Threads", 1, 4096),
        "gpu_layers" => NumericField::integer("GPU layers", -1, 999),
        "batch_size" | "ubatch_size" => NumericField::integer("Batch size", 1, 8192),
        "max_subagents" => NumericField::integer("Max subagents", 1, 128),
        "main_gpu" => NumericField::integer("Main GPU", 0, 16),
        "n_cpu_moe" => NumericField::integer("MoE layers on CPU", 0, 999),
        "repeat_last_n" => NumericField::integer("Repetition window", -1, 1_000_000),
        "seed" => NumericField::integer("Seed", -1, i64::MAX),
        "gpu_memory_gib" | "ram_memory_gib" => {
            NumericField::decimal("Memory budget", 0., 1_048_576.)
        }
        "width" | "height" => NumericField::integer("Size", 64, 8192),
        "steps" => NumericField::integer("Steps", 1, 500),
        "cfg_scale" => NumericField::decimal("CFG scale", 0., 50.),
        "guidance" => NumericField::decimal("Guidance", 0., 50.),
        "img_cfg_scale" => NumericField::decimal("Image CFG scale", 0., 50.),
        "batch_count" => NumericField::integer("Batch count", 1, 64),
        "strength" => NumericField::decimal("Strength", 0., 1.),
        "clip_skip" => NumericField::integer("CLIP skip", 0, 32),
        "eta" => NumericField::decimal("Eta", 0., 2.),
        "slg_scale" => NumericField::decimal("Skip-layer guidance", 0., 10.),
        "skip_layer_start" | "skip_layer_end" => NumericField::integer("Skip layer", 0, 999),
        "flow_shift" => NumericField::decimal("Flow shift", 0., 100.),
        "max_vram" => NumericField::decimal("GPU graph budget", 0., 1_048_576.),
        "video_frames" => NumericField::integer("Frames", 1, 1024),
        "fps" => NumericField::integer("FPS", 1, 120),
        "mirostat" => NumericField::integer("Mirostat", 0, 2),
        "mirostat_tau" => NumericField::decimal("Mirostat tau", 0., 100.),
        "mirostat_eta" => NumericField::decimal("Mirostat eta", 0., 10.),
        "dry_multiplier" => NumericField::decimal("DRY multiplier", 0., 100.),
        "dry_base" => NumericField::decimal("DRY base", 1., 100.),
        "dry_allowed_length" => NumericField::integer("DRY allowed length", 1, 100_000),
        "mtp_draft_tokens" => NumericField::integer("MTP draft tokens", 1, 6),
        "rope_freq_base" | "rope_freq_scale" | "yarn_orig_ctx" => {
            NumericField::decimal("RoPE value", 0., 1_000_000.)
        }
        "defrag_threshold" => NumericField::decimal("Defrag threshold", 0., 1.),
        "beam_size" | "best_of" => NumericField::integer("Decoding beams", 1, 64),
        "max_context" | "max_len" | "lookahead" => {
            NumericField::integer("Transcription window", 0, 1_000_000)
        }
        "word_threshold" | "entropy_threshold" | "logprob_threshold" | "no_speech_threshold" => {
            NumericField::decimal("Threshold", -100., 100.)
        }
        _ => return None,
    })
}

fn profile_field_help(key: &str) -> Option<String> {
    let field = numeric_field(key);
    let text = match key {
        "gpu_memory_gib" => {
            "Maximum GPU memory this model may use, in GiB. Leave blank to inherit."
        }
        "ram_memory_gib" => "Maximum system RAM this model may use, in GiB.",
        "ssd_streaming" => "Stream layers from disk when the model does not fit in memory.",
        "context_size" => {
            "Prompt context window in tokens. Must not exceed the model's trained maximum."
        }
        "max_tokens" => "Maximum generated tokens per reply. Blank uses the model default.",
        "temperature" => "Sampling randomness: 0 is deterministic, 2 is most creative. Step 0.05.",
        "top_p" => "Nucleus sampling cutoff from 0 to 1. Lower values are more focused.",
        "top_k" => "Only sample from the K most likely tokens. 0 disables the cutoff.",
        "min_p" => "Minimum relative probability for sampled tokens (0–1).",
        "typical_p" => "Typical sampling mass cutoff (0–1).",
        "repeat_penalty" => "Penalty applied to recently repeated tokens (1.0 = off).",
        "repeat_last_n" => {
            "How many recent tokens the repetition penalty considers (-1 = context size)."
        }
        "presence_penalty" | "frequency_penalty" => "OpenAI-style token penalty from -2 to 2.",
        "reasoning_budget_tokens" => "Maximum thinking tokens.",
        "gpu_layers" => {
            "Layers offloaded to the GPU. -1 lets llama.cpp choose automatically; 0 keeps weights on CPU."
        }
        "threads" => "CPU worker threads (1–4096). Blank inherits the host setting.",
        "batch_size" => "Prompt batch size processed per step (32–8192).",
        "ubatch_size" => "Physical micro-batch size (1–8192).",
        "flash_attention" => "Enable flash attention for lower memory use on supported GPUs.",
        "enable_reasoning" => "Think before answering.",
        "drop_reasoning_between_turns" => {
            "Omit earlier thinking from multi-turn context to save tokens."
        }
        "parallel_subagents" => {
            "On by default. Agent mode reserves a generation slot per subagent plus one, which uses more KV memory; chat loads with one slot. The first switch from chat to Agent reloads the model. Turn off to always share one slot."
        }
        "mtp" => {
            "Auto-detected for MTP GGUFs. Works alongside parallel subagents and image projectors."
        }
        "mtp_draft_tokens" => {
            "Tokens the model predicts ahead per step. Blank adapts automatically to the active agent slot count."
        }
        "max_subagents" => "Most concurrent subagents this model may coordinate (1–128).",
        "width" | "height" => "Generation size in pixels (64–8192).",
        "steps" => "Diffusion sampling steps (1–500). More steps cost more time.",
        "cfg_scale" => "Classifier-free guidance scale. Distilled models often use 1.",
        "guidance" => "Distilled guidance scale used by Flow/Flux families.",
        "video_frames" => "Number of frames in a generated clip (1–1024).",
        "fps" => "Frames per second of the generated clip (1–120).",
        "max_vram" => "GPU graph memory budget in GiB (0–1048576).",
        "seed" => "Random seed. -1 chooses a new seed each run.",
        "temperature_whisper" => "Decoding randomness for transcription (0–1).",
        "beam_size" | "best_of" => {
            "Beam search width (1–64). Higher is slower but can be more accurate."
        }
        "language" => "Spoken language code such as en, de, or auto.",
        "translate" => "Translate the transcript to English.",
        "vae_tiling" | "vae_on_cpu" | "clip_on_cpu" | "diffusion_fa" => {
            "Memory-saving option; leave on Default unless you hit out-of-memory errors."
        }
        "offload_to_cpu" => "Move idle model components to system RAM.",
        "auto_fit" => "Let stable-diffusion.cpp choose placement automatically.",
        "stream_layers" => "Stream weights through VRAM per layer to reduce peak memory.",
        _ => "",
    };
    if let Some(field) = field {
        if text.is_empty() {
            Some(field.range_message())
        } else {
            Some(format!("{text} {}", field.range_message()))
        }
    } else if !text.is_empty() {
        Some(text.to_owned())
    } else {
        None
    }
}

fn select_options(key: &str) -> Option<&'static [&'static str]> {
    Some(match key {
        "kv_cache_type_k" | "kv_cache_type_v" => &[
            "f32", "f16", "bf16", "q8_0", "q5_1", "q5_0", "q4_1", "q4_0", "iq4_nl",
        ],
        "rope_scaling" => &["none", "linear", "yarn"],
        "split_mode" => &["none", "layer", "row"],
        "speculative_draft_type" => &["draft-simple", "draft-dflash", "draft-dspark"],
        "mirostat" => &["0", "1", "2"],
        "sampling_method" => &[
            "euler",
            "euler_a",
            "heun",
            "dpm2",
            "dpm++2s_a",
            "dpm++2m",
            "dpm++2mv2",
            "ipndm",
            "ipndm_v",
            "lcm",
            "ddim_trailing",
            "tcd",
        ],
        "schedule" => &[
            "default",
            "discrete",
            "karras",
            "exponential",
            "ays",
            "gits",
            "smoothstep",
            "sgm_uniform",
            "simple",
        ],
        "rng" => &["std_default", "cuda"],
        "params_backend" => &["cpu", "disk"],
        _ => return None,
    })
}

fn parse_list(key: &str, raw: &str) -> Result<Vec<String>> {
    if key == "stop" {
        return Ok(raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect());
    }
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    shlex::split(raw.trim()).ok_or_else(|| anyhow::anyhow!("Close the quote in the argument list."))
}

fn multiline_field(key: &str) -> bool {
    matches!(
        key,
        "system_prompt" | "negative_prompt" | "initial_prompt" | "persona_text" | "chat_template"
    )
}

fn monospace_field(key: &str) -> bool {
    key == "chat_template"
}

fn multiline_rows(key: &str) -> usize {
    if key == "chat_template" { 12 } else { 3 }
}

fn profile_is_empty(profile: &Value) -> bool {
    profile.as_object().is_none_or(|object| {
        object.iter().all(|(key, value)| {
            key == "kind"
                || value.is_null()
                || value.as_array().is_some_and(|items| items.is_empty())
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IntegratedGpuVideoDefaults {
    pub width: u64,
    pub height: u64,
    pub frames: u64,
    pub max_vram: u64,
}

pub(crate) const INTEGRATED_GPU_VIDEO_DEFAULTS: IntegratedGpuVideoDefaults =
    IntegratedGpuVideoDefaults {
        width: 512,
        height: 320,
        frames: 17,
        max_vram: 2,
    };

/// Whether sd.cpp should use its unified-memory Vulkan safety defaults.
pub(crate) fn uses_integrated_gpu_vulkan_defaults(settings: &Value, hardware: &Value) -> bool {
    if !settings.is_object() || !hardware.is_object() {
        return false;
    }
    let integrated = hardware["amd_apu"] == true || hardware["intel_igpu"] == true;
    if !integrated {
        return false;
    }
    let target = match settings["target"].as_str() {
        Some("auto") => hardware["recommended_target"].as_str(),
        target => target,
    };
    matches!(target, Some("vulkan" | "sycl"))
}

/// What the global settings would supply for a field left unset.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InheritedDefaults {
    pub context_size: Option<Value>,
    pub batch_size: Option<Value>,
    pub temperature: Option<Value>,
    pub top_p: Option<Value>,
    pub max_tokens: Option<Value>,
    pub flash_attention: Option<String>,
    pub kv_cache_type_k: Option<String>,
    pub kv_cache_type_v: Option<String>,
    pub diffusion_width: u64,
    pub diffusion_height: u64,
    pub video_frames: u64,
    pub steps: u64,
    pub fps: u64,
    pub vae_tiling: bool,
    pub clip_on_cpu: bool,
    pub diffusion_fa: bool,
    pub auto_fit: bool,
    pub max_vram: Option<Value>,
    pub params_backend: Option<String>,
    pub stream_layers: bool,
    pub offload_to_cpu: bool,
    pub capability_vision: Option<bool>,
    pub capability_reasoning: Option<bool>,
    pub capability_tools: Option<bool>,
    pub capability_computer_use: Option<bool>,
    pub max_subagents: u64,
    pub parallel_subagents: bool,
}

impl Default for InheritedDefaults {
    fn default() -> Self {
        Self {
            context_size: None,
            batch_size: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            flash_attention: None,
            kv_cache_type_k: None,
            kv_cache_type_v: None,
            diffusion_width: 512,
            diffusion_height: 512,
            video_frames: 16,
            steps: 20,
            fps: 24,
            vae_tiling: false,
            clip_on_cpu: false,
            diffusion_fa: true,
            auto_fit: true,
            max_vram: None,
            params_backend: None,
            stream_layers: false,
            offload_to_cpu: false,
            capability_vision: None,
            capability_reasoning: None,
            capability_tools: None,
            capability_computer_use: None,
            max_subagents: 2,
            parallel_subagents: true,
        }
    }
}

fn number_setting(settings: &Value, key: &str) -> Option<Value> {
    settings.get(key).filter(|value| value.is_number()).cloned()
}

fn string_setting(settings: &Value, key: &str) -> Option<String> {
    settings.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Extract a model's advertised capabilities from a daemon capabilities or
/// models response so profile defaults do not depend on the library cache.
pub(crate) fn capabilities_for_model(response: &Value, id: &str) -> Value {
    response["models"]
        .as_array()
        .or_else(|| response["data"].as_array())
        .and_then(|models| models.iter().find(|model| model["id"] == id))
        .map(|model| model["capabilities"].clone())
        .filter(Value::is_object)
        .unwrap_or(Value::Null)
}

pub(crate) fn inherited_defaults(
    kind: &str,
    settings: &Value,
    hardware: &Value,
    capabilities: &Value,
) -> InheritedDefaults {
    let integrated = uses_integrated_gpu_vulkan_defaults(settings, hardware);
    let video = kind == "video";
    let image = kind == "image";
    let (capability_vision, capability_reasoning, capability_tools, capability_computer_use) =
        if capabilities.is_object() {
            (
                Some(
                    capabilities["input_modalities"]
                        .as_array()
                        .is_some_and(|modes| modes.iter().any(|mode| mode == "image")),
                ),
                Some(capabilities["reasoning"].as_bool().unwrap_or(false)),
                Some(capabilities["tools"].as_bool().unwrap_or(false)),
                Some(capabilities["computer_use"].as_bool().unwrap_or(false)),
            )
        } else {
            (None, None, None, None)
        };
    InheritedDefaults {
        context_size: number_setting(settings, "context_size"),
        batch_size: number_setting(settings, "batch_size"),
        temperature: number_setting(settings, "temperature"),
        top_p: number_setting(settings, "top_p"),
        max_tokens: number_setting(settings, "max_tokens"),
        flash_attention: string_setting(settings, "flash_attention"),
        kv_cache_type_k: string_setting(settings, "kv_cache_type_k"),
        kv_cache_type_v: string_setting(settings, "kv_cache_type_v"),
        diffusion_width: INTEGRATED_GPU_VIDEO_DEFAULTS.width,
        diffusion_height: if integrated && video {
            INTEGRATED_GPU_VIDEO_DEFAULTS.height
        } else {
            512
        },
        video_frames: if integrated {
            INTEGRATED_GPU_VIDEO_DEFAULTS.frames
        } else {
            16
        },
        steps: 20,
        fps: 24,
        vae_tiling: integrated,
        clip_on_cpu: integrated && image,
        diffusion_fa: true,
        auto_fit: !integrated,
        max_vram: (integrated && video).then(|| json!(INTEGRATED_GPU_VIDEO_DEFAULTS.max_vram)),
        params_backend: (integrated && video).then(|| "cpu".to_owned()),
        stream_layers: integrated && video,
        offload_to_cpu: false,
        capability_vision,
        capability_reasoning,
        capability_tools,
        capability_computer_use,
        max_subagents: 2,
        parallel_subagents: true,
    }
}

impl InheritedDefaults {
    fn number_placeholder(&self, key: &str) -> Option<String> {
        match key {
            "temperature" => self
                .temperature
                .as_ref()
                .and_then(|value| value.as_f64().map(crate::foundation::format_decimal)),
            "top_p" => self
                .top_p
                .as_ref()
                .and_then(|value| value.as_f64().map(crate::foundation::format_decimal)),
            "context_size" => self.context_size.as_ref().map(|value| value.to_string()),
            "batch_size" => self.batch_size.as_ref().map(|value| value.to_string()),
            "max_tokens" => Some(
                self.max_tokens
                    .as_ref()
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "Model default".to_owned()),
            ),
            "width" => Some(self.diffusion_width.to_string()),
            "height" => Some(self.diffusion_height.to_string()),
            "steps" => Some(self.steps.to_string()),
            "video_frames" => Some(self.video_frames.to_string()),
            "fps" => Some(self.fps.to_string()),
            "max_vram" => self.max_vram.as_ref().map(|value| value.to_string()),
            "max_subagents" => Some(self.max_subagents.to_string()),
            _ => None,
        }
    }

    fn text_placeholder(&self, key: &str) -> String {
        match key {
            "params_backend" => self
                .params_backend
                .clone()
                .unwrap_or_else(|| "Inherit".to_owned()),
            "stop" => "Comma separated".to_owned(),
            "tensor_split" => "e.g. 0.6,0.4".to_owned(),
            "skip_layers" => "e.g. 7,8,9".to_owned(),
            "extra_args" => "--some-flag value".to_owned(),
            "language" => "auto".to_owned(),
            _ => "Inherit".to_owned(),
        }
    }

    fn field_placeholder(&self, key: &str, ty: Kind) -> String {
        match ty {
            Flag => "Default".to_owned(),
            Number => self
                .number_placeholder(key)
                .unwrap_or_else(|| "Inherit".to_owned()),
            Text => self.text_placeholder(key),
        }
    }

    fn flag_default(&self, key: &str) -> Option<bool> {
        match key {
            "capability_vision" => self.capability_vision,
            "capability_reasoning" => self.capability_reasoning,
            "capability_tools" => self.capability_tools,
            "capability_computer_use" => self.capability_computer_use,
            "vae_tiling" => Some(self.vae_tiling),
            "clip_on_cpu" => Some(self.clip_on_cpu),
            "diffusion_fa" => Some(self.diffusion_fa),
            "auto_fit" => Some(self.auto_fit),
            "stream_layers" => Some(self.stream_layers),
            "offload_to_cpu" => Some(self.offload_to_cpu),
            "parallel_subagents" => Some(self.parallel_subagents),
            _ => None,
        }
    }

    fn flag_default_label(&self, key: &str) -> String {
        if key == "flash_attention"
            && let Some(mode) = &self.flash_attention
        {
            return format!("Default · {mode}");
        }
        match self.flag_default(key) {
            Some(true) => "Default · on".to_owned(),
            Some(false) => "Default · off".to_owned(),
            None => "Default".to_owned(),
        }
    }

    fn select_default_label(&self, key: &str) -> String {
        match key {
            "kv_cache_type_k" => format!(
                "Default · {}",
                self.kv_cache_type_k.as_deref().unwrap_or("f16")
            ),
            "kv_cache_type_v" => format!(
                "Default · {}",
                self.kv_cache_type_v.as_deref().unwrap_or("f16")
            ),
            "mirostat" => "Default · off".to_owned(),
            "params_backend" => match &self.params_backend {
                Some(value) => format!("Default · {value}"),
                None => "Default".to_owned(),
            },
            _ => "Default".to_owned(),
        }
    }
}

#[derive(Default)]
pub struct Editor {
    fields: Vec<Field>,
    areas: std::collections::HashMap<&'static str, Entity<TextareaState>>,
    order: Vec<(&'static str, bool)>,
    kind: &'static str,
    inherited: InheritedDefaults,
    collapsed_groups: std::rc::Rc<std::cell::RefCell<std::collections::HashSet<&'static str>>>,
    pub(crate) original: Value,
    explicit_empty: std::collections::HashSet<&'static str>,
    pub(crate) loras: Vec<Value>,
    pub(crate) control_nets: Vec<Value>,
    pub(crate) model_options: Vec<(String, String)>,
    bundled_chat_template: Option<String>,
    pub(crate) error: Option<String>,
}
impl Editor {
    #[cfg(test)]
    pub fn open(id: &str, profile: &Value, window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        Self::open_with(
            id,
            profile,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            window,
            cx,
        )
    }

    pub fn open_with(
        id: &str,
        profile: &Value,
        settings: &Value,
        hardware: &Value,
        capabilities: &Value,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let (kind, numbers, flags, strings) = schema(id);
        let inherited = inherited_defaults(kind, settings, hardware, capabilities);
        let original = if profile.is_object() {
            profile.clone()
        } else {
            json!({"kind":kind})
        };
        let mut fields = vec![];
        let mut areas = std::collections::HashMap::new();
        let mut order = vec![];
        for (keys, ty) in [(numbers, Number), (flags, Flag), (strings, Text)] {
            for key in keys.split_whitespace() {
                let value = &original[key];
                if multiline_field(key) {
                    let rows = multiline_rows(key);
                    let area = cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .rows(rows)
                            .placeholder("Inherit")
                    });
                    if !value.is_null() {
                        let display = field_display(key, value);
                        area.update(cx, |v, cx| v.set_value(display, window, cx));
                    }
                    cx.subscribe(&area, |_, _, _: &InputEvent, cx| cx.notify())
                        .detach();
                    areas.insert(key, area);
                    order.push((key, true));
                    continue;
                }
                let placeholder = inherited.field_placeholder(key, ty);
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                if !value.is_null() {
                    let display = field_display(key, value);
                    input.update(cx, |v, cx| v.set_value(display, window, cx));
                }
                cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify())
                    .detach();
                fields.push((key, ty, input));
                order.push((key, false));
            }
        }
        let loras = original["loras"].as_array().cloned().unwrap_or_default();
        let control_nets = original["control_nets"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        order.sort_by_key(|(key, _)| profile_group_rank(key));
        Self {
            fields,
            areas,
            order,
            kind,
            inherited,
            collapsed_groups: Default::default(),
            original,
            explicit_empty: Default::default(),
            loras,
            control_nets,
            model_options: Vec::new(),
            bundled_chat_template: None,
            error: None,
        }
    }

    pub(crate) fn set_context(
        &mut self,
        settings: &Value,
        hardware: &Value,
        capabilities: &Value,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let inherited = inherited_defaults(self.kind, settings, hardware, capabilities);
        if inherited == self.inherited {
            return;
        }
        self.inherited = inherited;
        for (key, ty, input) in &self.fields {
            let placeholder = self.inherited.field_placeholder(key, *ty);
            input.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx)
            });
        }
        for (key, area) in &self.areas {
            let placeholder = if *key == "chat_template" && self.bundled_chat_template.is_some() {
                "GGUF-bundled template"
            } else {
                "Inherit"
            };
            area.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx)
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn inherited(&self) -> &InheritedDefaults {
        &self.inherited
    }

    pub(crate) fn group_open(&self, group: &'static str) -> bool {
        !self.collapsed_groups.borrow().contains(&group)
    }

    pub(crate) fn reset_fields(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        for (key, _, input) in &self.fields {
            let value = &self.original[*key];
            let display = if value.is_null() {
                String::new()
            } else {
                field_display(key, value)
            };
            input.update(cx, |state, cx| state.set_value(display, window, cx));
        }
        for (key, area) in &self.areas {
            let value = &self.original[*key];
            let display = if value.is_null() {
                String::new()
            } else {
                field_display(key, value)
            };
            area.update(cx, |state, cx| state.set_value(display, window, cx));
        }
        self.loras = self.original["loras"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.control_nets = self.original["control_nets"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.explicit_empty.clear();
        self.error = None;
    }

    pub(crate) fn is_empty(&self, cx: &App) -> bool {
        self.collect(cx)
            .map(|profile| profile_is_empty(&profile))
            .unwrap_or_else(|_| profile_is_empty(&self.original))
    }

    pub(crate) fn dirty(&self, cx: &App) -> bool {
        self.collect(cx)
            .map(|profile| profile != self.original)
            .unwrap_or(true)
    }

    pub(crate) fn set_bundled_chat_template(
        &mut self,
        template: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.bundled_chat_template = template.map(str::to_owned);
        if let Some(area) = self.areas.get("chat_template") {
            let placeholder = if template.is_some() {
                "GGUF-bundled template"
            } else {
                "Inherit"
            };
            area.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx)
            });
            if self.original["chat_template"].is_null()
                && let Some(template) = template
            {
                area.update(cx, |state, cx| state.set_value(template, window, cx));
            }
        }
    }

    pub(crate) fn set_model_options(&mut self, id: &str, models: &[Value]) {
        self.model_options = models
            .iter()
            .filter(|model| crate::panels::chat_model(model))
            .filter(|model| model["id"] != id)
            .filter_map(|model| {
                let id = model["id"].as_str()?.to_owned();
                Some((crate::ember::model_name(&id), id))
            })
            .collect();
        self.model_options.sort_by_key(|item| item.0.to_lowercase());
    }
    pub(crate) fn field_value(&self, key: &str, cx: &App) -> Option<String> {
        if let Some(area) = self.areas.get(key) {
            return Some(area.read(cx).value().to_string());
        }
        self.fields
            .iter()
            .find(|(field, _, _)| *field == key)
            .map(|(_, _, input)| input.read(cx).value().to_string())
    }
    pub(crate) fn set_field_value(
        &mut self,
        key: &'static str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        // An empty draft model is stored as "" (explicit Auto) so an installed drafter
        // does not later become the default; other fields clear to their default.
        if value.is_empty() && key == "speculative_draft_model" {
            self.explicit_empty.insert(key);
        } else {
            self.explicit_empty.remove(key);
        }
        if let Some(area) = self.areas.get(key) {
            let value = value.to_owned();
            area.update(cx, |state, cx| state.set_value(value, window, cx));
        } else if let Some((_, _, input)) = self.fields.iter().find(|(field, _, _)| *field == key) {
            let value = value.to_owned();
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }
    pub(crate) fn collect(&self, cx: &App) -> Result<Value> {
        let mut value = self.original.clone();
        if let Some(object) = value.as_object_mut() {
            object.remove("loras");
            object.remove("control_nets");
        }
        if !self.loras.is_empty() {
            value["loras"] = json!(self.loras);
        }
        if !self.control_nets.is_empty() {
            value["control_nets"] = json!(self.control_nets);
        }
        let entry = |key: &'static str| -> Option<(&'static str, Kind, String)> {
            if let Some(area) = self.areas.get(key) {
                Some((key, Text, area.read(cx).value().to_string()))
            } else {
                self.fields
                    .iter()
                    .find(|(field, _, _)| *field == key)
                    .map(|(field, ty, input)| (*field, *ty, input.read(cx).value().to_string()))
            }
        };
        for (key, _) in &self.order {
            let Some((key, ty, raw)) = entry(key) else {
                continue;
            };
            if raw.is_empty() && self.explicit_empty.contains(key) {
                value[key] = json!("");
                continue;
            }
            if matches!(key, "stop" | "extra_args") {
                let parsed = parse_list(key, &raw).with_context(|| key)?;
                if parsed.is_empty() {
                    if let Some(object) = value.as_object_mut() {
                        object.remove(key);
                    }
                } else {
                    value[key] = json!(parsed);
                }
                continue;
            }
            if key == "chat_template"
                && self.original[key].is_null()
                && (raw.trim().is_empty()
                    || self.bundled_chat_template.as_deref() == Some(raw.as_str()))
            {
                continue;
            }
            let parsed = if raw.trim().is_empty() {
                Value::Null
            } else if matches!(ty, Number)
                && let Some(field) = numeric_field(key)
            {
                match field.parse(&raw) {
                    Ok(Some(value)) => {
                        if field.integer {
                            json!(value as i64)
                        } else {
                            json!(value)
                        }
                    }
                    Ok(None) => Value::Null,
                    Err(message) => {
                        return Err(anyhow::anyhow!("{}: {}", profile_field_label(key), message));
                    }
                }
            } else {
                convert(&raw, ty).with_context(|| profile_field_label(key))?
            };
            if parsed != self.original[key] {
                value[key] = parsed;
            } else if let Some(object) = value.as_object_mut()
                && self.original.get(key).is_none()
            {
                object.remove(key);
            }
        }
        Ok(value)
    }
}

const CAPABILITY_KEYS: [&str; 4] = [
    "capability_vision",
    "capability_reasoning",
    "capability_tools",
    "capability_computer_use",
];

fn capability_overrides_path() -> std::path::PathBuf {
    brazier_protocol::desktop::default_data_dir().join("gpui-model-capabilities.json")
}

fn load_capability_overrides() -> Value {
    if cfg!(test) {
        return json!({});
    }
    std::fs::File::open(capability_overrides_path())
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Value>(file).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn save_capability_overrides(value: &Value) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    let path = capability_overrides_path();
    let dir = path.parent().context("Missing data directory")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file_mut(), value)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn capability_patch(profile: &Value) -> Value {
    let mut patch = serde_json::Map::new();
    for key in CAPABILITY_KEYS {
        if let Some(value) = profile.get(key).filter(|value| !value.is_null()) {
            patch.insert(key.to_owned(), value.clone());
        }
    }
    Value::Object(patch)
}

/// Whether saving `profile` over `original` changes what the model can do, so
/// the model list has to be fetched again.
pub(crate) fn changes_capabilities(profile: &Value, original: &Value) -> bool {
    capability_patch(profile) != capability_patch(original)
        || text(&profile["vision_projector"]) != text(&original["vision_projector"])
}

/// The part of `patch` that a saved profile did not keep. Daemons from before
/// capability overrides were stored there drop the fields without an error.
pub(crate) fn unsaved_capabilities(patch: &Value, saved: &Value) -> Value {
    let mut unsaved = capability_patch(patch);
    if let Some(unsaved) = unsaved.as_object_mut() {
        unsaved.retain(|key, _| saved[key.as_str()].is_null());
    }
    unsaved
}

/// Give the daemon the overrides this app used to keep to itself, so that what
/// the user already set also decides what the daemon sends to the model.
///
/// They stay here until the daemon has them: an older daemon cannot store them
/// and a restricted one may refuse to.
pub(crate) async fn hand_over_capability_overrides(api: &crate::daemon::Daemon) {
    let scope = api.preference_scope();
    let overrides = load_capability_overrides()[&scope].take();
    if overrides.as_object().is_none_or(|models| models.is_empty()) {
        return;
    }
    for id in hand_over(api, &overrides).await {
        let _ = save_capability_overrides_for(&scope, &id, &json!({}));
    }
}

/// Returns the models whose overrides the daemon now holds.
async fn hand_over(api: &crate::daemon::Daemon, overrides: &Value) -> Vec<String> {
    use crate::workspace::{PROFILES, get};
    let Ok(settings) = get(api, PROFILES).await else {
        return Vec::new();
    };
    if !settings["detected_capabilities"].is_object() {
        return Vec::new();
    }
    let mut stored = Vec::new();
    for (id, patch) in overrides.as_object().into_iter().flatten() {
        let current = &settings["models"][id];
        let merged = with_capabilities(current, patch);
        if merged != *current
            && crate::domains::models::requests::put_profile(api, id, &merged)
                .await
                .is_err()
        {
            continue;
        }
        stored.push(id.clone());
    }
    stored
}

pub(crate) fn save_capability_overrides_for(
    scope: &str,
    model_id: &str,
    patch: &Value,
) -> Result<()> {
    let mut all = load_capability_overrides();
    let scope_entry = all
        .as_object_mut()
        .context("Invalid capability override store")?
        .entry(scope.to_owned())
        .or_insert_with(|| json!({}));
    let models = scope_entry
        .as_object_mut()
        .context("Invalid capability override scope")?;
    if patch.as_object().is_none_or(|patch| patch.is_empty()) {
        models.remove(model_id);
    } else {
        models.insert(model_id.to_owned(), patch.clone());
    }
    save_capability_overrides(&all)
}

pub(crate) fn merged_profile(scope: &str, model_id: &str, profile: &Value) -> Value {
    with_capabilities(profile, &load_capability_overrides()[scope][model_id])
}

/// Fill in the capabilities a daemon profile leaves unset.
fn with_capabilities(profile: &Value, patch: &Value) -> Value {
    let patch = unsaved_capabilities(patch, profile);
    if patch.as_object().is_none_or(|patch| patch.is_empty()) {
        return profile.clone();
    }
    let mut merged = if profile.is_object() {
        profile.clone()
    } else {
        json!({"kind":"text"})
    };
    for (key, value) in patch.as_object().into_iter().flatten() {
        merged[key] = value.clone();
    }
    merged
}

pub(crate) fn apply_capability_overrides(model: &mut Value, patch: &Value) {
    if patch.as_object().is_none_or(|patch| patch.is_empty()) || !crate::panels::chat_model(model) {
        return;
    }
    let base = if model["capabilities"].is_object() {
        model["capabilities"].clone()
    } else {
        json!({
            "input_modalities":["text"],
            "output_modalities":["text"],
            "streaming":true,
            "tools":false,
            "reasoning":false
        })
    };
    let mut caps = base;
    if let Some(vision) = patch["capability_vision"].as_bool() {
        let mut modalities: Vec<Value> = entries(&caps["input_modalities"]).to_vec();
        if vision {
            if !modalities.iter().any(|mode| mode == "image") {
                modalities.push(json!("image"));
            }
        } else {
            modalities.retain(|mode| mode != "image");
        }
        caps["input_modalities"] = json!(modalities);
    }
    if let Some(reasoning) = patch["capability_reasoning"].as_bool() {
        caps["reasoning"] = json!(reasoning);
        if reasoning {
            if !caps["reasoning_modes"]
                .as_array()
                .is_some_and(|modes| !modes.is_empty())
            {
                caps["reasoning_modes"] = json!(["off", "on"]);
            }
        } else {
            caps["reasoning_modes"] = json!([]);
        }
    }
    if let Some(tools) = patch["capability_tools"].as_bool() {
        caps["tools"] = json!(tools);
    }
    if let Some(computer_use) = patch["capability_computer_use"].as_bool() {
        caps["computer_use"] = json!(computer_use);
    }
    model["capabilities"] = caps;
}

pub(crate) fn apply_scope_capability_overrides(scope: &str, models: &mut [Value]) {
    let all = load_capability_overrides();
    let Some(overrides) = all[scope].as_object() else {
        return;
    };
    for model in models {
        let Some(id) = model["id"].as_str() else {
            continue;
        };
        if let Some(patch) = overrides.get(id) {
            apply_capability_overrides(model, patch);
        }
    }
}

pub const ENGINES: &[(&str, &str, &str)] = &[
    ("llama.cpp", "ggml-org/llama.cpp", "master"),
    ("whisper.cpp", "ggml-org/whisper.cpp", "master"),
    (
        "stable-diffusion.cpp",
        "leejet/stable-diffusion.cpp",
        "master",
    ),
    ("mlx-lm", "ml-explore/mlx-lm", "main"),
    ("mlx-vlm", "Blaizzy/mlx-vlm", "main"),
    ("vllm", "vllm-project/vllm", "main"),
    ("vllm-omni", "vllm-project/vllm-omni", "main"),
    ("fish-mlx", "ml-explore/mlx-lm", "bundled"),
    ("streaming-asr", "huggingface/transformers", "bundled"),
    ("whisperkit", "argmaxinc/argmax-oss-swift", "main"),
];

pub(crate) fn host_platform_for(hardware: &Value) -> &'static str {
    let os = hardware["os"].as_str().unwrap_or(std::env::consts::OS);
    let arch = hardware["architecture"]
        .as_str()
        .or_else(|| hardware["arch"].as_str())
        .unwrap_or(std::env::consts::ARCH);
    match (
        os.to_ascii_lowercase().as_str(),
        arch.to_ascii_lowercase().as_str(),
    ) {
        ("macos" | "darwin", "aarch64" | "arm64") => "macos-arm64",
        ("macos" | "darwin", _) => "macos-x64",
        ("linux", "aarch64" | "arm64") => "linux-arm64",
        ("linux", _) => "linux-x64",
        ("windows", "aarch64" | "arm64") => "windows-arm64",
        ("windows", _) => "windows-x64",
        _ => "unsupported",
    }
}

pub(crate) fn build_engine_supported_for(engine: &str, hardware: &Value) -> bool {
    let platform = host_platform_for(hardware);
    match engine {
        "llama.cpp" | "whisper.cpp" | "stable-diffusion.cpp" => platform != "unsupported",
        "mlx-lm" | "mlx-vlm" | "fish-mlx" | "whisperkit" => platform == "macos-arm64",
        "vllm" => matches!(platform, "linux-x64" | "linux-arm64" | "macos-arm64"),
        "vllm-omni" => matches!(platform, "linux-x64" | "linux-arm64"),
        "streaming-asr" => !matches!(platform, "windows-x64" | "windows-arm64"),
        _ => false,
    }
}

pub(crate) fn build_targets_for_hardware(engine: &str, hardware: &Value) -> Vec<&'static str> {
    let platform = host_platform_for(hardware);
    if engine == "vllm" {
        return if platform == "macos-arm64" {
            vec!["metal"]
        } else {
            vec!["cpu", "cuda", "rocm"]
        };
    }
    match platform {
        "macos-arm64" | "macos-x64" => vec!["auto", "cpu", "metal"],
        "linux-x64" | "linux-arm64" => vec!["auto", "cpu", "cuda", "rocm", "vulkan", "sycl"],
        "windows-x64" | "windows-arm64" => vec!["auto", "cpu", "cuda", "vulkan"],
        _ => vec!["auto", "cpu"],
    }
}

#[cfg(test)]
pub(crate) fn build_targets_for(engine: &str) -> Vec<&'static str> {
    build_targets_for_hardware(engine, &Value::Null)
}

pub(crate) fn build_repo_trusted(engine: &str, repository: &str) -> bool {
    let normalized = repository
        .trim()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase();
    let allowed: &[&str] = match engine {
        "llama.cpp" => &[
            "https://github.com/ggml-org/llama.cpp",
            "https://github.com/ggerganov/llama.cpp",
        ],
        "whisper.cpp" => &[
            "https://github.com/ggml-org/whisper.cpp",
            "https://github.com/ggerganov/whisper.cpp",
        ],
        "stable-diffusion.cpp" => &["https://github.com/leejet/stable-diffusion.cpp"],
        "mlx-lm" | "fish-mlx" => &["https://github.com/ml-explore/mlx-lm"],
        "mlx-vlm" => &["https://github.com/blaizzy/mlx-vlm"],
        "vllm" => &[
            "https://github.com/vllm-project/vllm",
            "https://github.com/vllm-project/vllm-metal",
        ],
        "vllm-omni" => &["https://github.com/vllm-project/vllm-omni"],
        "streaming-asr" => &[
            "https://github.com/huggingface/transformers",
            "https://github.com/huggingface/transformers.git",
        ],
        "whisperkit" => &[
            "https://github.com/argmaxinc/argmax-oss-swift",
            "https://github.com/argmaxinc/whisperkit",
        ],
        _ => &[],
    };
    allowed.iter().any(|candidate| normalized == *candidate)
}

pub struct Build {
    engine: usize,
    target: &'static str,
    repo: Entity<InputState>,
    revision: Entity<InputState>,
    jobs: Entity<InputState>,
    name: Entity<InputState>,
}

fn build_preview_is_current(request: &Value, source: &Value) -> bool {
    ["engine", "target", "repository", "revision"]
        .into_iter()
        .all(|key| request[key] == source[key])
}

impl Build {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let mut input =
            |label: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(label));
        let mut build = Self {
            engine: 0,
            target: "auto",
            repo: input("HTTPS repository"),
            revision: input("Branch, tag or commit"),
            jobs: input("Parallel jobs · automatic"),
            name: input("Optional build name"),
        };
        build.choose(0, &Value::Null, window, cx);
        for input in [&build.repo, &build.revision] {
            cx.subscribe(input, |v, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    v.manage.build_trusted = false;
                }
                cx.notify();
            })
            .detach();
        }
        build
    }

    fn prefill(
        &mut self,
        repository: &str,
        revision: &str,
        name: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.repo.update(cx, |state, cx| {
            state.set_value(repository.to_owned(), window, cx)
        });
        self.revision.update(cx, |state, cx| {
            state.set_value(
                if revision.is_empty() {
                    "main"
                } else {
                    revision
                }
                .to_owned(),
                window,
                cx,
            )
        });
        let name_value = name.unwrap_or_default();
        self.name.update(cx, |state, cx| {
            state.set_value(name_value.to_owned(), window, cx)
        });
    }
    fn choose(
        &mut self,
        i: usize,
        hardware: &Value,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.engine = i;
        let targets = build_targets_for_hardware(ENGINES[i].0, hardware);
        if !targets.contains(&self.target) {
            self.target = targets.first().copied().unwrap_or("auto");
        }
        self.repo.update(cx, |s, cx| {
            s.set_value(format!("https://github.com/{}", ENGINES[i].1), window, cx)
        });
        self.revision
            .update(cx, |s, cx| s.set_value(ENGINES[i].2, window, cx));
    }
    fn source(&self, cx: &App) -> Value {
        json!({
            "engine": ENGINES[self.engine].0,
            "target": self.target,
            "repository": self.repo.read(cx).value().trim(),
            "revision": self.revision.read(cx).value().trim(),
        })
    }

    pub(crate) fn plan(&self, hardware: &Value, cx: &App) -> Result<Value> {
        let mut plan = self.source(cx);
        let engine = plan["engine"].as_str().unwrap_or_default();
        ensure!(
            build_engine_supported_for(engine, hardware),
            "{engine} is not supported on this host."
        );
        let target = plan["target"].as_str().unwrap_or_default();
        let allowed = build_targets_for_hardware(engine, hardware);
        ensure!(
            allowed.contains(&target),
            "{} is not a valid target for {engine} on this host.",
            target
        );
        let url = reqwest::Url::parse(plan["repository"].as_str().unwrap_or_default())
            .context("Enter a valid HTTPS repository URL")?;
        ensure!(
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Use an HTTPS repository without credentials"
        );
        let revision = plan["revision"].as_str().unwrap_or_default();
        ensure!(
            !revision.is_empty() && !revision.starts_with('-'),
            "Enter a branch, tag or commit"
        );
        let jobs_raw = self.jobs.read(cx).value();
        let jobs = if jobs_raw.trim().is_empty() {
            None
        } else {
            let field =
                crate::ember::NumericField::optional_integer("Parallel build jobs", 1, 65535);
            match field.parse(&jobs_raw) {
                Ok(Some(value)) => Some(value as u16),
                Ok(None) => None,
                Err(message) => return Err(anyhow::anyhow!(message)),
            }
        };
        let name = self.name.read(cx).value();
        let name = name.trim();
        plan["name"] = json!((!name.is_empty()).then_some(name));
        plan["jobs"] = json!(jobs);
        Ok(plan)
    }
}

impl Desktop {
    fn choose_control_net_image(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = pick.await
                && let Some(path) = paths.first()
            {
                let _ = this.update_in(cx, |view, _, cx| {
                    if let Some(binding) = view.editor.control_nets.get_mut(index) {
                        binding["image_path"] = json!(path.display().to_string());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn profile_panel(
        &self,
        mut body: Stateful<Div>,
        id: &str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let editor = &self.editor;
        let model = id.to_owned();
        let kind = editor.original["kind"].as_str().unwrap_or_default();
        let kind_blurb = match kind {
            "image" => "Image generation defaults for this model.",
            "video" => "Video generation defaults for this model.",
            "voice" => "Realtime voice defaults for this model.",
            "transcription" => "Speech transcription defaults for this model.",
            _ => "Chat and reasoning defaults for this model.",
        };
        let dirty = editor.dirty(cx);
        let empty = editor.is_empty(cx);
        let mut actions = row()
            .gap_2()
            .flex_wrap()
            .child(task("back", "Models", Command::Visit(Page::Models), cx))
            .child(
                control(
                    "save-profile",
                    if dirty { "Save changes" } else { "Saved" },
                    true,
                    cx,
                )
                .disabled(self.busy || !dirty)
                .on_click(cx.listener(move |v, _, _, cx| {
                    match v.editor.collect(cx) {
                        Ok(profile) => {
                            v.editor.error = None;
                            v.start(Job::Work(Command::Profile(
                                model.clone(),
                                profile,
                                v.editor.original.clone(),
                            )));
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            v.editor.error = Some(message.clone());
                            v.status = message;
                        }
                    }
                    cx.notify()
                })),
            )
            .child(
                control(
                    "reset",
                    if self.confirm_delete {
                        "Confirm reset"
                    } else {
                        "Reset profile"
                    },
                    false,
                    cx,
                )
                .disabled(self.busy || empty)
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Page::Profile(id) = &v.page {
                        let id = id.clone();
                        if v.confirm_delete {
                            v.confirm_delete = false;
                            v.editor.error = None;
                            v.start(Job::Work(Command::Profile(
                                id,
                                Value::Null,
                                v.editor.original.clone(),
                            )));
                        } else {
                            v.confirm_delete = true;
                        }
                        cx.notify()
                    }
                })),
            );
        if dirty {
            actions = actions.child(caption("Unsaved changes", cx));
        }
        body = body
            .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(type_scale::TITLE)).child(model_name(id)))
            .child(caption(format!("{id} · {kind_blurb}"), cx))
            .child(hint(
                "Settings apply whenever this model is used on the selected host. Clear a field to inherit its default. Launch changes can restart the runtime.",
                cx,
            ))
            .child(actions);
        if self.confirm_delete {
            body = body.child(crate::ember::notice_kind(
                "Reset removes every override for this model and returns it to the global defaults.",
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        if let Some(error) = editor.error.as_deref() {
            body = body.child(crate::ember::notice_kind(
                error.to_owned(),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        let placement = &self.placement;
        let placement_card = if placement["engine"] == "mlx" {
            Some(
                section_card(cx)
                    .child(heading("Memory placement"))
                    .child(caption(
                        placement["warning"]
                            .as_str()
                            .unwrap_or("Fits in unified memory"),
                        cx,
                    )),
            )
        } else if placement["engine"] == "llama.cpp" && placement["supported"] != false {
            let speed = match placement["speed"].as_str() {
                Some("gpu") => "Fits on the GPU",
                Some("partial_offload") => "Partly in system RAM",
                Some("ssd_streaming") => "Streams from the SSD",
                _ => "Placement estimate unavailable",
            };
            let mut card = section_card(cx)
                .child(heading("Memory placement"))
                .child(caption(
                    format!(
                        "GPU {} GB · RAM {} GB · SSD {} GB",
                        placement_gb(&placement["gpu_bytes"]),
                        placement_gb(&placement["ram_bytes"]),
                        placement_gb(&placement["ssd_bytes"]),
                    ),
                    cx,
                ))
                .child(caption(speed, cx));
            if let Some(warning) = placement["warning"].as_str() {
                card = card.child(notice(warning, cx));
            }
            Some(card.child(caption(
                "RAM budget plans placement only; the OS decides what stays in RAM.",
                cx,
            )))
        } else {
            None
        };
        if let Some(card) = placement_card {
            body = body.child(card);
        }
        let is_llama_text_model = (id.starts_with("gguf:") || id.starts_with("gguf-ext:"))
            && self.editor.original["kind"].as_str().unwrap_or("text") == "text";
        if is_llama_text_model {
            let draft_type = self
                .editor
                .field_value("speculative_draft_type", cx)
                .unwrap_or_default();
            let mut type_choices = row().gap_2().flex_wrap();
            for (index, (value, label)) in [
                ("", "Default"),
                ("draft-simple", "draft-simple"),
                ("draft-dflash", "draft-dflash"),
                ("draft-dspark", "draft-dspark"),
            ]
            .into_iter()
            .enumerate()
            {
                type_choices = type_choices.child(
                    crate::ember::choice_button(
                        ("draft-type-option", index),
                        label,
                        draft_type == value,
                        cx,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.editor
                            .set_field_value("speculative_draft_type", value, window, cx);
                        cx.notify();
                    })),
                );
            }
            // Changed most often, so it comes before the companion files.
            body = body
                .children(editor.rows_in(208., self.busy, |group| group == CONTEXT_GROUP, cx))
                .child(
                    section_card(cx)
                        .child(heading("Vision projector"))
                        .child(self.companion_choices(
                            "vision_projector",
                            ["projector-auto", "projector-none", "projector-custom"],
                            "projector-option",
                            &self.panel["projector_options"],
                            "Auto · no projector installed",
                            cx,
                        ))
                        .child(caption(
                            "Lets the model see images. None saves its memory.",
                            cx,
                        )),
                );
            body = body.child(
                section_card(cx)
                    .child(heading("Draft model"))
                    .child(self.companion_choices(
                        "speculative_draft_model",
                        ["draft-model-auto", "draft-model-none", "draft-model-custom"],
                        "draft-model-option",
                        &self.panel["draft_options"],
                        "Auto · no draft installed",
                        cx,
                    ))
                    .child(caption("Draft type", cx))
                    .child(type_choices),
            );
        }
        body = body.children(editor.rows_in(
            208.,
            self.busy,
            |group| !is_llama_text_model || group != CONTEXT_GROUP,
            cx,
        ));
        let engines: &[&str] = if id.starts_with("gguf") {
            &["llama.cpp"]
        } else if id.starts_with("mlx") {
            &["mlx-lm", "mlx-vlm"]
        } else if id.starts_with("sdcpp-") {
            &["stable-diffusion.cpp"]
        } else {
            &[]
        };
        if !engines.is_empty() {
            let adapters: Vec<Value> = if !self.manage.adapters.is_empty() {
                self.manage.adapters.clone()
            } else {
                self.panel["adapters"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            };
            body = body.children(editor.adapter_rows(
                &adapters,
                engines,
                id.starts_with("sdcpp-"),
                self.busy,
                cx,
            ));
        }
        body
    }
}

impl Desktop {
    /// Auto, None and each installed file for a setting that names a companion GGUF.
    fn companion_choices(
        &self,
        key: &'static str,
        [auto_id, none_id, custom_id]: [&'static str; 3],
        option_id: &'static str,
        available: &Value,
        nothing_installed: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let current = self.editor.field_value(key, cx).unwrap_or_default();
        let choice = |id: gpui::ElementId, label: String, value: String| {
            crate::ember::choice_button(id, label, current == value, cx).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.editor.set_field_value(key, &value, window, cx);
                    cx.notify();
                },
            ))
        };
        let auto_label = available["auto"]["label"]
            .as_str()
            .filter(|label| !label.is_empty())
            .map(|label| format!("Auto · {label}"))
            .unwrap_or_else(|| nothing_installed.to_owned());
        let mut choices = row()
            .gap_2()
            .flex_wrap()
            .child(choice(auto_id.into(), auto_label, String::new()))
            .child(choice(none_id.into(), "None".into(), "none".into()));
        let mut listed = current.is_empty() || current == "none";
        for (index, option) in available["options"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(value) = option["value"].as_str() else {
                continue;
            };
            let mut label = option["label"].as_str().unwrap_or(value).to_owned();
            if option["kind"] == "family" {
                label.push_str(" · same family");
            }
            if option["loadable"] == false {
                label.push_str(" · needs a fork");
            }
            listed |= current == value;
            choices = choices.child(choice((option_id, index).into(), label, value.to_owned()));
        }
        if !listed {
            let label = format!("Custom · {current}");
            choices = choices.child(choice(custom_id.into(), label, current.clone()));
        }
        choices
    }
}

/// Settings group shown first because it is changed most often.
const CONTEXT_GROUP: &str = "Context";

fn placement_gb(bytes: &Value) -> String {
    bytes
        .as_u64()
        .map(|bytes| format!("{:.1}", bytes as f64 / 1_000_000_000.))
        .unwrap_or_else(|| "—".to_owned())
}

fn profile_group(key: &str) -> &'static str {
    match key {
        "temperature" | "top_k" | "top_p" | "min_p" | "typical_p" | "seed" | "sampling_method"
        | "schedule" | "rng" | "cfg_scale" | "guidance" | "img_cfg_scale" | "steps" | "width"
        | "height" | "batch_count" | "strength" | "clip_skip" | "eta" | "slg_scale"
        | "skip_layer_start" | "skip_layer_end" | "flow_shift" | "video_frames" | "fps" => {
            "Sampling and generation"
        }
        "repeat_penalty" | "repeat_last_n" | "presence_penalty" | "frequency_penalty" => {
            "Repetition"
        }
        "enable_reasoning"
        | "reasoning_budget_tokens"
        | "dry_multiplier"
        | "dry_base"
        | "dry_allowed_length"
        | "mirostat"
        | "mirostat_tau"
        | "mirostat_eta"
        | "lookahead" => "Reasoning",
        "capability_vision"
        | "capability_reasoning"
        | "capability_tools"
        | "capability_computer_use" => "Capabilities",
        "max_subagents" | "subagent_model" | "research_model" | "parallel_subagents" => "Agent",
        "system_prompt" | "chat_template" | "negative_prompt" | "initial_prompt"
        | "persona_text" => "Prompts and conditioning",
        "context_size" | "max_tokens" => CONTEXT_GROUP,
        "batch_size" | "ubatch_size" | "gpu_layers" | "gpu_memory_gib" | "ram_memory_gib"
        | "max_vram" | "threads" | "main_gpu" | "tensor_split" | "split_mode"
        | "kv_cache_type_k" | "kv_cache_type_v" | "rope_freq_base" | "rope_freq_scale"
        | "yarn_orig_ctx" | "rope_scaling" | "ssd_streaming" | "stream_layers"
        | "offload_to_cpu" | "vae_on_cpu" | "clip_on_cpu" | "auto_fit" | "n_cpu_moe" | "mlock"
        | "no_mmap" | "skip_layers" | "params_backend" | "vae_tiling" | "diffusion_fa" => {
            "Memory and placement"
        }
        "flash_attention"
        | "jinja"
        | "cache_reuse"
        | "defrag_threshold"
        | "mtp"
        | "mtp_draft_tokens"
        | "vision_projector"
        | "speculative_draft_model"
        | "speculative_draft_type" => "Loading and speculative decoding",
        "beam_size"
        | "best_of"
        | "max_context"
        | "max_len"
        | "word_threshold"
        | "entropy_threshold"
        | "logprob_threshold"
        | "no_speech_threshold"
        | "translate"
        | "split_on_word"
        | "no_fallback"
        | "suppress_nst"
        | "language" => "Transcription",
        "extra_args" | "stop" => "Engine options",
        _ => "Other",
    }
}

fn profile_group_rank(key: &str) -> usize {
    match profile_group(key) {
        CONTEXT_GROUP => 0,
        "Sampling and generation" => 1,
        "Repetition" => 2,
        "Reasoning" => 3,
        "Capabilities" => 4,
        "Agent" => 5,
        "Memory and placement" => 6,
        "Loading and speculative decoding" => 7,
        "Transcription" => 8,
        "Prompts and conditioning" => 9,
        "Engine options" => 10,
        _ => 11,
    }
}

fn profile_group_id(group: &str) -> String {
    let slug: String = group
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("profile-group-{slug}")
}

fn profile_field_label(key: &str) -> String {
    match key {
        "gpu_memory_gib" => "GPU budget (GiB)".to_owned(),
        "ram_memory_gib" => "RAM budget (GiB)".to_owned(),
        "ssd_streaming" => "SSD streaming".to_owned(),
        "context_size" => "Context length".to_owned(),
        "max_tokens" => "Max tokens".to_owned(),
        "top_k" => "Top K".to_owned(),
        "top_p" => "Top P".to_owned(),
        "min_p" => "Min P".to_owned(),
        "typical_p" => "Typical P".to_owned(),
        "repeat_penalty" => "Repetition penalty".to_owned(),
        "repeat_last_n" => "Repetition window".to_owned(),
        "presence_penalty" => "Presence penalty".to_owned(),
        "frequency_penalty" => "Frequency penalty".to_owned(),
        "reasoning_budget_tokens" => "Thinking budget".to_owned(),
        "enable_reasoning" => "Thinking".to_owned(),
        "flash_attention" => "Flash attention".to_owned(),
        "gpu_layers" => "GPU layers".to_owned(),
        "batch_size" => "Batch size".to_owned(),
        "ubatch_size" => "Physical batch".to_owned(),
        "max_subagents" => "Max subagents".to_owned(),
        "parallel_subagents" => "Parallel subagents".to_owned(),
        "main_gpu" => "Main GPU".to_owned(),
        "n_cpu_moe" => "MoE layers on CPU".to_owned(),
        "cache_reuse" => "Cache reuse".to_owned(),
        "defrag_threshold" => "Defrag threshold".to_owned(),
        "rope_freq_base" => "RoPE frequency base".to_owned(),
        "rope_freq_scale" => "RoPE frequency scale".to_owned(),
        "yarn_orig_ctx" => "YaRN original context".to_owned(),
        "mtp" => "MTP speculative decoding".to_owned(),
        "mtp_draft_tokens" => "MTP draft tokens".to_owned(),
        "dry_multiplier" => "DRY multiplier".to_owned(),
        "dry_base" => "DRY base".to_owned(),
        "dry_allowed_length" => "DRY allowed length".to_owned(),
        "mirostat_tau" => "Mirostat tau".to_owned(),
        "mirostat_eta" => "Mirostat eta".to_owned(),
        "mlock" => "Lock in memory".to_owned(),
        "no_mmap" => "Disable mmap".to_owned(),
        "jinja" => "Jinja templates".to_owned(),
        "system_prompt" => "System prompt".to_owned(),
        "subagent_model" => "Subagent model".to_owned(),
        "research_model" => "Research model".to_owned(),
        "kv_cache_type_k" => "KV cache · keys".to_owned(),
        "kv_cache_type_v" => "KV cache · values".to_owned(),
        "rope_scaling" => "RoPE scaling".to_owned(),
        "tensor_split" => "Tensor split".to_owned(),
        "split_mode" => "Split mode".to_owned(),
        "vision_projector" => "Vision projector".to_owned(),
        "speculative_draft_model" => "Draft model".to_owned(),
        "speculative_draft_type" => "Speculative draft type".to_owned(),
        "chat_template" => "Chat template (Jinja)".to_owned(),
        "extra_args" => "Extra engine arguments".to_owned(),
        "stop" => "Stop sequences".to_owned(),
        "capability_vision" => "Vision".to_owned(),
        "capability_reasoning" => "Reasoning".to_owned(),
        "capability_tools" => "Tools".to_owned(),
        "capability_computer_use" => "Computer use".to_owned(),
        "img_cfg_scale" => "Image CFG scale".to_owned(),
        "batch_count" => "Batch count".to_owned(),
        "clip_skip" => "CLIP skip".to_owned(),
        "slg_scale" => "Skip-layer guidance".to_owned(),
        "skip_layers" => "Skip layers".to_owned(),
        "skip_layer_start" => "Skip-layer start".to_owned(),
        "skip_layer_end" => "Skip-layer end".to_owned(),
        "flow_shift" => "Flow shift".to_owned(),
        "max_vram" => "GPU graph budget (GiB)".to_owned(),
        "params_backend" => "Parameter residency".to_owned(),
        "vae_tiling" => "VAE tiling".to_owned(),
        "vae_on_cpu" => "VAE on CPU".to_owned(),
        "clip_on_cpu" => "CLIP on CPU".to_owned(),
        "diffusion_fa" => "Diffusion flash attention".to_owned(),
        "auto_fit" => "Automatic placement".to_owned(),
        "stream_layers" => "Stream layers".to_owned(),
        "offload_to_cpu" => "Offload to CPU".to_owned(),
        "negative_prompt" => "Standing negative prompt".to_owned(),
        "video_frames" => "Frames".to_owned(),
        "fps" => "FPS".to_owned(),
        "sampling_method" => "Sampling method".to_owned(),
        "schedule" => "Schedule".to_owned(),
        "rng" => "RNG".to_owned(),
        "initial_prompt" => "Initial prompt".to_owned(),
        "beam_size" => "Beam size".to_owned(),
        "best_of" => "Best of".to_owned(),
        "max_context" => "Context carried over".to_owned(),
        "max_len" => "Maximum segment length".to_owned(),
        "word_threshold" => "Word threshold".to_owned(),
        "entropy_threshold" => "Entropy threshold".to_owned(),
        "logprob_threshold" => "Log-probability threshold".to_owned(),
        "no_speech_threshold" => "No-speech threshold".to_owned(),
        "lookahead" => "Lookahead".to_owned(),
        "translate" => "Translate to English".to_owned(),
        "split_on_word" => "Split on word".to_owned(),
        "no_fallback" => "No fallback".to_owned(),
        "suppress_nst" => "Suppress non-speech".to_owned(),
        "persona_text" => "Persona".to_owned(),
        _ => key.replace('_', " "),
    }
}

impl Editor {
    fn adapter_name(adapters: &[Value], id: &str) -> String {
        adapters
            .iter()
            .find(|adapter| adapter["id"] == id)
            .map(|adapter| text(&adapter["name"]))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| id.to_owned())
    }

    pub(crate) fn adapter_rows(
        &self,
        adapters: &[Value],
        engines: &[&str],
        allow_control_nets: bool,
        disabled: bool,
        cx: &Context<Desktop>,
    ) -> Vec<Div> {
        let mut rows = Vec::new();
        let compatible = |kind: &str| -> Vec<(usize, Value)> {
            adapters
                .iter()
                .enumerate()
                .filter(|(_, adapter)| adapter["kind"] == kind)
                .filter(|(_, adapter)| {
                    entries(&adapter["engines"])
                        .iter()
                        .any(|engine| engines.contains(&engine.as_str().unwrap_or_default()))
                })
                .map(|(index, adapter)| (index, adapter.clone()))
                .collect()
        };
        let loras = compatible("lora");
        let compatible_lora_count = loras.len();
        let mut card = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(heading("LoRA adapters"))
                    .child(
                        control("profile-add-lora", "Add from disk…", false, cx)
                            .disabled(disabled)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.register_adapter_kind("lora", cx);
                            })),
                    ),
            )
            .child(caption(
                "A LoRA adjusts this model without replacing it. Only adapters this engine can load are offered.",
                cx,
            ));
        if self.loras.is_empty() {
            card = card.child(caption("None applied.", cx));
        }
        for (index, binding) in self.loras.iter().enumerate() {
            let id = text(&binding["adapter_id"]);
            let name = Self::adapter_name(adapters, &id);
            let enabled = binding["enabled"] != false;
            let scale = binding["scale"].as_f64().unwrap_or(1.0);
            card = card.child(
                row()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(div().flex_1().min_w_0().child(name))
                    .child(
                        control(
                            ("lora-enabled", index),
                            if enabled { "Enabled" } else { "Disabled" },
                            enabled,
                            cx,
                        )
                        .disabled(disabled)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(binding) = view.editor.loras.get_mut(index) {
                                binding["enabled"] = json!(binding["enabled"] == false);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        control(("lora-scale-down", index), "−", false, cx)
                            .disabled(disabled || scale <= -2.0)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(binding) = view.editor.loras.get_mut(index) {
                                    let next =
                                        (binding["scale"].as_f64().unwrap_or(1.0) - 0.05).max(-2.0);
                                    binding["scale"] = json!((next * 100.0).round() / 100.0);
                                }
                                cx.notify();
                            })),
                    )
                    .child(format!("{scale:.2}"))
                    .child(
                        control(("lora-scale-up", index), "+", false, cx)
                            .disabled(disabled || scale >= 2.0)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(binding) = view.editor.loras.get_mut(index) {
                                    let next =
                                        (binding["scale"].as_f64().unwrap_or(1.0) + 0.05).min(2.0);
                                    binding["scale"] = json!((next * 100.0).round() / 100.0);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        control(("lora-remove", index), "Remove", false, cx)
                            .danger()
                            .disabled(disabled)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if index < view.editor.loras.len() {
                                    view.editor.loras.remove(index);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        for (adapter_index, adapter) in loras {
            let adapter_id = text(&adapter["id"]);
            if self
                .loras
                .iter()
                .any(|binding| binding["adapter_id"] == adapter_id.as_str())
            {
                continue;
            }
            let mut name = text(&adapter["name"]);
            if adapter["external"] == true {
                name.push_str(" · external");
            }
            card = card.child(
                control(
                    ("lora-add", adapter_index),
                    format!("Add {name}"),
                    false,
                    cx,
                )
                .disabled(disabled)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.editor.loras.push(json!({
                        "adapter_id": adapter_id,
                        "scale": 1.0,
                        "enabled": true
                    }));
                    cx.notify();
                })),
            );
        }
        if compatible_lora_count == 0 {
            let hint = if engines.contains(&"llama.cpp") {
                "No LoRAs installed that llama.cpp can load — llama.cpp needs a GGUF LoRA, not safetensors."
            } else {
                "No LoRAs installed that this engine can load."
            };
            card = card.child(caption(hint, cx));
        }
        let single_only = engines.iter().any(|engine| engine.starts_with("mlx"));
        let enabled_loras = self
            .loras
            .iter()
            .filter(|binding| binding["enabled"] != false)
            .count();
        if single_only && enabled_loras > 1 {
            card = card.child(crate::ember::notice_kind(
                "MLX loads one adapter at a time — the first enabled LoRA is the one applied.",
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        rows.push(card);
        if allow_control_nets {
            let control_nets = compatible("controlnet");
            let compatible_control_net_count = control_nets.len();
            let mut card = section_card(cx)
                .child(
                    row()
                        .justify_between()
                        .gap_2()
                        .flex_wrap()
                        .child(heading("ControlNet"))
                        .child(
                            control("profile-add-controlnet", "Add from disk…", false, cx)
                                .disabled(disabled)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.register_adapter_kind("controlnet", cx);
                                })),
                        ),
                )
                .child(caption(
                    "A ControlNet steers composition from a reference image. stable-diffusion.cpp applies one enabled ControlNet per job.",
                    cx,
                ));
            if self.control_nets.is_empty() {
                card = card.child(caption("None applied.", cx));
            }
            for (index, binding) in self.control_nets.iter().enumerate() {
                let id = text(&binding["adapter_id"]);
                let name = Self::adapter_name(adapters, &id);
                let enabled = binding["enabled"] != false;
                let strength = binding["strength"].as_f64().unwrap_or(1.0);
                let cpu = binding["cpu"] == true;
                let image = binding["image_path"].as_str().map(str::to_owned);
                card = card.child(
                    row()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(div().flex_1().min_w_0().child(name))
                        .child(
                            control(
                                ("controlnet-enabled", index),
                                if enabled { "Enabled" } else { "Disabled" },
                                enabled,
                                cx,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    if let Some(binding) = view.editor.control_nets.get_mut(index) {
                                        binding["enabled"] = json!(binding["enabled"] == false);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            control(("controlnet-strength-down", index), "−", false, cx)
                                .disabled(disabled || strength <= 0.0)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(binding) = view.editor.control_nets.get_mut(index) {
                                        let next = (binding["strength"].as_f64().unwrap_or(1.0)
                                            - 0.05)
                                            .max(0.0);
                                        binding["strength"] = json!((next * 100.0).round() / 100.0);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(format!("{strength:.2}"))
                        .child(
                            control(("controlnet-strength-up", index), "+", false, cx)
                                .disabled(disabled || strength >= 2.0)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(binding) = view.editor.control_nets.get_mut(index) {
                                        let next = (binding["strength"].as_f64().unwrap_or(1.0)
                                            + 0.05)
                                            .min(2.0);
                                        binding["strength"] = json!((next * 100.0).round() / 100.0);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            control(
                                ("controlnet-image", index),
                                image
                                    .as_deref()
                                    .map(|path| {
                                        format!(
                                            "Change image · {}",
                                            path.rsplit('/').next().unwrap_or(path)
                                        )
                                    })
                                    .unwrap_or_else(|| "Control image…".to_owned()),
                                false,
                                cx,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.choose_control_net_image(index, window, cx);
                                },
                            )),
                        )
                        .child(
                            control(("controlnet-cpu", index), "On CPU", cpu, cx)
                                .disabled(disabled)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(binding) = view.editor.control_nets.get_mut(index) {
                                        binding["cpu"] = json!(binding["cpu"] != true);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            control(("controlnet-remove", index), "Remove", false, cx)
                                .danger()
                                .disabled(disabled)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if index < view.editor.control_nets.len() {
                                        view.editor.control_nets.remove(index);
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
            for (adapter_index, adapter) in control_nets {
                let adapter_id = text(&adapter["id"]);
                if self
                    .control_nets
                    .iter()
                    .any(|binding| binding["adapter_id"] == adapter_id.as_str())
                {
                    continue;
                }
                let mut name = text(&adapter["name"]);
                if adapter["external"] == true {
                    name.push_str(" · external");
                }
                card = card.child(
                    control(
                        ("controlnet-add", adapter_index),
                        format!("Add {name}"),
                        false,
                        cx,
                    )
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let enabled = view
                            .editor
                            .control_nets
                            .iter()
                            .all(|binding| binding["enabled"] == false);
                        view.editor.control_nets.push(json!({
                            "adapter_id": adapter_id,
                            "strength": 1.0,
                            "cpu": false,
                            "enabled": enabled
                        }));
                        cx.notify();
                    })),
                );
            }
            if compatible_control_net_count == 0 {
                card = card.child(caption(
                    "No ControlNets installed that stable-diffusion.cpp can load.",
                    cx,
                ));
            }
            let enabled_control_nets = self
                .control_nets
                .iter()
                .filter(|binding| binding["enabled"] != false)
                .count();
            if enabled_control_nets > 1 {
                card = card.child(crate::ember::notice_kind(
                    "stable-diffusion.cpp applies one ControlNet per job — the first enabled one is used.",
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
            }
            rows.push(card);
        }
        rows
    }

    pub(crate) fn rows(&self, label_width: f32, disabled: bool, cx: &Context<Desktop>) -> Vec<Div> {
        self.rows_in(label_width, disabled, |_| true, cx)
    }

    /// The fields of the groups `shown` accepts.
    fn rows_in(
        &self,
        label_width: f32,
        disabled: bool,
        shown: impl Fn(&str) -> bool,
        cx: &Context<Desktop>,
    ) -> Vec<Div> {
        let mut rows = Vec::new();
        let mut current_group = "";
        let mut group_open = true;
        for (fi, (key, is_area)) in self.order.iter().enumerate() {
            if matches!(
                *key,
                "vision_projector" | "speculative_draft_model" | "speculative_draft_type"
            ) {
                continue;
            }
            let group = profile_group(key);
            if !shown(group) {
                continue;
            }
            if group != current_group {
                current_group = group;
                group_open = self.group_open(group);
                let collapsed_groups = self.collapsed_groups.clone();
                let group_key = group;
                rows.push(
                    div()
                        .mt_2()
                        .pt_3()
                        .w_full()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            control(
                                profile_group_id(group),
                                format!("{} {group}", if group_open { "▾" } else { "▸" }),
                                false,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    let mut collapsed = collapsed_groups.borrow_mut();
                                    if !collapsed.remove(group_key) {
                                        collapsed.insert(group_key);
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                );
            }
            if !group_open {
                continue;
            }
            let label = profile_field_label(key);
            let field_widget: Div = if *is_area {
                if let Some(area) = self.areas.get(key) {
                    let mut area_widget = crate::ember::text_area(area, cx).disabled(disabled);
                    if monospace_field(key) {
                        area_widget = area_widget.font_family("monospace").text_size(px(12.));
                    }
                    let mut editor_column = column().flex_1().min_w_0().child(area_widget);
                    if *key == "system_prompt" {
                        editor_column =
                            editor_column.child(Desktop::prompt_options(disabled, area, false, cx));
                    }
                    if *key == "chat_template" {
                        let raw = area.read(cx).value().to_string();
                        let note = if self
                            .bundled_chat_template
                            .as_deref()
                            .is_some_and(|bundled| raw == bundled)
                            && self.original["chat_template"].is_null()
                        {
                            "Using the template bundled in the GGUF."
                        } else if raw.trim().is_empty() {
                            "Leave empty to use the template bundled in the GGUF."
                        } else if self.bundled_chat_template.is_some() {
                            "Custom override — restarts the model when saved."
                        } else {
                            "Custom Jinja template — restarts the model when saved."
                        };
                        editor_column = editor_column.child(caption(note, cx));
                    }
                    editor_column
                } else {
                    continue;
                }
            } else {
                let Some((_, ty, input)) = self.fields.iter().find(|(field, _, _)| field == key)
                else {
                    continue;
                };
                if matches!(*key, "subagent_model" | "research_model") {
                    let fallback = if *key == "research_model" {
                        "Use subagent model"
                    } else {
                        "This model"
                    };
                    let current = input.read(cx).value().trim().to_owned();
                    let mut btns = row().gap_2().flex_wrap();
                    for (oi, (opt_label, opt_val)) in
                        std::iter::once((fallback.to_owned(), String::new()))
                            .chain(self.model_options.iter().cloned())
                            .enumerate()
                    {
                        let target = input.clone();
                        let value = opt_val.clone();
                        btns = btns.child(
                            control(
                                ("model-option", fi * 1024 + oi),
                                opt_label,
                                current == opt_val,
                                cx,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |_, _, window, cx| {
                                    target
                                        .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    btns
                } else if let Some(options) = select_options(key) {
                    let current = input.read(cx).value().trim().to_owned();
                    let mut btns = row().gap_2().flex_wrap();
                    btns = btns.child(
                        control(
                            ("select-default", fi),
                            self.inherited.select_default_label(key),
                            current.is_empty(),
                            cx,
                        )
                        .disabled(disabled)
                        .on_click(cx.listener({
                            let target = input.clone();
                            move |_, _, window, cx| {
                                target.update(cx, |s, cx| s.set_value("", window, cx));
                                cx.notify();
                            }
                        })),
                    );
                    for (oi, option) in options.iter().copied().enumerate() {
                        let target = input.clone();
                        btns = btns.child(
                            control(("select", fi * 32 + oi), option, current == option, cx)
                                .disabled(disabled)
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    target.update(cx, |s, cx| s.set_value(option, window, cx));
                                    cx.notify();
                                })),
                        );
                    }
                    btns
                } else if matches!(ty, Flag) {
                    let current = input.read(cx).value().trim().to_owned();
                    let mut btns = row().gap_2().flex_wrap();
                    for (oi, (opt_label, opt_val)) in [
                        (self.inherited.flag_default_label(key), ""),
                        ("On".to_owned(), "true"),
                        ("Off".to_owned(), "false"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let target = input.clone();
                        btns = btns.child(
                            control(("flag", fi * 3 + oi), opt_label, current == opt_val, cx)
                                .disabled(disabled)
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    target.update(cx, |s, cx| s.set_value(opt_val, window, cx));
                                    cx.notify();
                                })),
                        );
                    }
                    btns
                } else {
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::ember::field(input, cx).disabled(disabled))
                }
            };
            let field_widget = if let Some(help) = profile_field_help(key) {
                column()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(field_widget)
                    .child(caption(help, cx))
            } else {
                field_widget
            };
            rows.push(
                row()
                    .gap_2()
                    .flex_shrink_0()
                    .items_start()
                    .child(div().w(px(label_width)).pt_1().child(label))
                    .child(field_widget),
            );
        }
        rows
    }
}

impl Desktop {
    pub fn prefill_build(
        &mut self,
        engine: &str,
        repository: &str,
        revision: &str,
        name: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if let Some(index) = ENGINES
            .iter()
            .position(|(candidate, ..)| *candidate == engine)
        {
            self.build.choose(index, &self.manage.hardware, window, cx);
        }
        self.build.prefill(repository, revision, name, window, cx);
        self.manage.build_trusted = false;
        self.manage.build_model = None;
        self.manage.build_error = None;
        self.manage.build_error_plan = None;
        self.manage.toolchain = Value::Null;
        self.start(Job::Work(Command::Visit(Page::Build)));
        cx.notify();
    }

    /// Open the build form filled in for a fork a model's README links, to be
    /// assigned to that model alone. The user still confirms they trust it.
    pub(crate) fn build_fork_for_model(
        &mut self,
        model: &str,
        fork: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.manage.build_running {
            self.notice = "Wait for the current work to finish, then build the fork.".into();
            cx.notify();
            return;
        }
        let engine = fork["engine"].as_str().unwrap_or_default();
        let revision = fork["revision"]
            .as_str()
            .or_else(|| {
                let known = ENGINES.iter().find(|(name, ..)| *name == engine);
                known.map(|(_, _, revision)| *revision)
            })
            .unwrap_or_default();
        self.prefill_build(
            engine,
            fork["repository"].as_str().unwrap_or_default(),
            revision,
            None,
            window,
            cx,
        );
        self.manage.build_model = Some(model.to_owned());
    }

    pub fn build_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        body = body
            .child(task("back", "Runtimes", Command::Visit(Page::Runtimes), cx))
            .child(heading("Build from source"));
        let current_engine = ENGINES[self.build.engine].0;
        let mut engine_rows = row().gap_1().flex_wrap();
        for (i, (engine, repository, _)) in ENGINES.iter().enumerate() {
            if !build_engine_supported_for(engine, &self.manage.hardware) {
                continue;
            }
            let mut reason = String::new();
            if let Some(entry) = self
                .manage
                .hardware
                .get("targets")
                .and_then(Value::as_array)
                .and_then(|targets| targets.iter().find(|target| target["id"] == current_engine))
            {
                reason = text(&entry["detail"]);
            }
            engine_rows = engine_rows.child(
                control(("engine", i), *engine, self.build.engine == i, cx)
                    .tooltip(format!("{engine} · {repository}"))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let hw = v.manage.hardware.clone();
                        if v.build.engine != i {
                            v.manage.build_model = None;
                        }
                        v.build.choose(i, &hw, w, cx);
                        v.manage.build_trusted = false;
                        cx.notify()
                    })),
            );
            let _ = reason;
        }
        let hardware_targets = self
            .manage
            .hardware
            .get("targets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let valid_targets = build_targets_for_hardware(current_engine, &self.manage.hardware);
        let mut target_choices = column().gap_2();
        let mut target_row = row().gap_1().flex_wrap();
        let mut target_details = column().gap_1();
        for target in valid_targets {
            let hardware_target = hardware_targets
                .iter()
                .find(|entry| entry["id"].as_str() == Some(target));
            let available = if target == "auto" || target == "cpu" {
                true
            } else {
                hardware_target.is_none_or(|entry| entry["available"] == true)
            };
            let detail = hardware_target
                .map(|entry| text(&entry["detail"]))
                .filter(|detail| !detail.is_empty())
                .unwrap_or_else(|| match target {
                    "auto" => "Choose the best available target for this hardware.".to_owned(),
                    "cpu" => "Build without GPU acceleration.".to_owned(),
                    "metal" => "Apple Metal GPU acceleration.".to_owned(),
                    "cuda" => "NVIDIA CUDA GPU acceleration.".to_owned(),
                    "rocm" => "AMD ROCm GPU acceleration (Linux).".to_owned(),
                    "vulkan" => "Vulkan GPU acceleration.".to_owned(),
                    "sycl" => "Intel oneAPI SYCL acceleration.".to_owned(),
                    _ => String::new(),
                });
            let label = if available {
                target.to_owned()
            } else {
                format!("{target} · Unavailable")
            };
            target_row = target_row.child(
                control(
                    format!("build-target-{target}"),
                    label,
                    self.build.target == target,
                    cx,
                )
                .tooltip(if available {
                    detail.clone()
                } else {
                    format!("{target} is unavailable on this host: {detail}")
                })
                .disabled(self.busy || !available)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.build.target = target;
                    cx.notify()
                })),
            );
            if self.build.target == target || !available {
                target_details = target_details.child(caption(
                    format!(
                        "{target}{} · {}",
                        if self.build.target == target {
                            " (selected)"
                        } else {
                            ""
                        },
                        detail
                    ),
                    cx,
                ));
            }
        }
        target_choices = target_choices.child(target_row).child(target_details);
        let group = |label, width| {
            column()
                .w(px(width))
                .min_w(px(0.))
                .flex_grow(1.)
                .gap_1()
                .child(crate::ember::field_label(label, cx))
        };
        body = body
            .child(
                section_card(cx).child(
                    row()
                        .w_full()
                        .items_start()
                        .flex_wrap()
                        .gap_3()
                        .child(group("Engine", 320.).child(engine_rows).child(caption(
                            "Only engines supported on this host are shown.",
                            cx,
                        )))
                        .child(group("Acceleration target", 280.).child(target_choices)),
                ),
            )
            .child(
                section_card(cx)
                    .child(
                        row()
                            .w_full()
                            .items_start()
                            .flex_wrap()
                            .gap_3()
                            .child(
                                group("Repository", 400.).child(
                                    crate::ember::field(&self.build.repo, cx)
                                        .aria_label("Source repository URL")
                                        .disabled(self.busy),
                                ),
                            )
                            .child(
                                group("Revision", 180.).child(
                                    crate::ember::field(&self.build.revision, cx)
                                        .aria_label("Branch, tag or commit")
                                        .disabled(self.busy),
                                ),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .items_start()
                            .flex_wrap()
                            .gap_3()
                            .child(
                                group("Parallel build jobs", 300.)
                                    .child(
                                        crate::ember::field(&self.build.jobs, cx)
                                            .aria_label("Parallel build jobs · automatic (1–65535)")
                                            .disabled(self.busy),
                                    )
                                    .child(caption(
                                        "Leave blank to use half the available CPU threads.",
                                        cx,
                                    )),
                            )
                            .child(
                                group("Build name (optional)", 280.).child(
                                    crate::ember::field(&self.build.name, cx)
                                        .aria_label("Optional build name")
                                        .disabled(self.busy),
                                ),
                            ),
                    ),
            );
        // Toolchain checklist
        let mut toolchain = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(heading("Build toolchain"))
                    .child(
                        control("refresh-toolchain", "Refresh", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.load_toolchain(cx))),
                    ),
            )
            .child(caption(
                "Source builds run these tools on the selected host. Missing tools show install hints.",
                cx,
            ));
        if let Some(error) = &self.manage.toolchain_error {
            toolchain = toolchain.child(notice(error, cx));
        }
        let tools = panels::entries(&self.manage.toolchain["tools"]);
        if tools.is_empty() {
            toolchain = toolchain.child(
                row()
                    .gap_2()
                    .items_center()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Checking installed build tools…", cx)),
            );
        } else {
            for (i, tool) in tools.iter().enumerate() {
                let available = tool["available"] == true;
                let row_div = row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .pt_1()
                    .child(caption(text(&tool["label"]), cx))
                    .child(crate::ember::badge(
                        if available { "Available" } else { "Missing" },
                        if available {
                            crate::ember::Tone::Success
                        } else {
                            crate::ember::Tone::Danger
                        },
                        cx,
                    ))
                    .when(!text(&tool["path"]).is_empty(), |r| {
                        r.child(
                            crate::ember::middle_ellipsis(
                                ("tool-path", i),
                                text(&tool["path"]),
                                cx,
                            )
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground),
                        )
                    });
                toolchain =
                    toolchain.child(row_div.child(caption(text(&tool["required_for"]), cx)));
                if !available
                    && let Some(hint) = tool["install_hint"]
                        .as_str()
                        .filter(|hint| !hint.is_empty())
                {
                    toolchain = toolchain.child(caption(format!("Install · {hint}"), cx));
                }
            }
            if let Some(platforms) = self.manage.toolchain.get("platforms") {
                let mut supported = Vec::new();
                for (key, label) in [
                    ("llama_cpp", "llama.cpp"),
                    ("whisper_cpp", "whisper.cpp"),
                    ("mlx", "MLX"),
                    ("streaming_asr", "Streaming ASR"),
                ] {
                    if platforms[key] == true {
                        supported.push(label);
                    }
                }
                if !supported.is_empty() {
                    toolchain = toolchain.child(caption(
                        format!("Supported on this platform · {}", supported.join(", ")),
                        cx,
                    ));
                }
            }
        }
        body = body.child(toolchain);
        let source = self.build.source(cx);
        let preview_current = build_preview_is_current(&self.panel["request"], &source);
        let trusted = preview_current
            .then(|| self.panel["trusted_origin"].as_bool())
            .flatten()
            .unwrap_or_else(|| {
                build_repo_trusted(
                    current_engine,
                    source["repository"].as_str().unwrap_or_default(),
                )
            });
        let mut plan_card = section_card(cx)
            .child(heading("Build plan"))
            .child(caption(
                "Review the checkout and build steps before running source on this host.",
                cx,
            ))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        control("preview-build", "Preview Plan", false, cx)
                            .disabled(self.busy || self.manage.build_running)
                            .on_click(cx.listener(|v, _, _, cx| {
                                match v.build.plan(&v.manage.hardware, cx) {
                                    Ok(plan) => v.start(Job::Work(Command::ModelManage(
                                        crate::domains::models::requests::Edit::BuildPlan(plan),
                                    ))),
                                    Err(error) => v.status = format!("{error:#}"),
                                }
                                cx.notify();
                            })),
                    )
                    .child(caption(
                        format!(
                            "{} · {} · {}",
                            current_engine,
                            self.build.target,
                            host_platform_for(&self.manage.hardware)
                        ),
                        cx,
                    )),
            );
        if preview_current {
            let plan = &self.panel;
            if let Some(warning) = plan["warning"].as_str() {
                plan_card = plan_card.child(crate::ember::notice_kind(
                    warning.to_owned(),
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
            }
            for command in panels::entries(&plan["checkout"])
                .iter()
                .chain(panels::entries(&plan["build"]))
            {
                let args = shlex::try_join(
                    panels::entries(&command["args"])
                        .iter()
                        .filter_map(Value::as_str),
                )
                .unwrap_or_default();
                plan_card = plan_card.child(caption(text(&command["label"]), cx)).child(
                    div()
                        .font_family("monospace")
                        .text_size(px(11.5))
                        .child(format!("{} {args}", text(&command["program"]))),
                );
            }
        }
        if !trusted {
            plan_card = plan_card
                .child(crate::ember::notice_kind(
                    format!(
                        "{} is not a Brazier-whitelisted upstream. Building and running this fork executes untrusted native code on {}.",
                        source["repository"].as_str().unwrap_or("This repository"),
                        self.host
                    ),
                    crate::ember::NoticeKind::Warning,
                    cx,
                ))
                .child(
                    crate::ember::toggle("build-trust")
                        .label("I trust this repository and understand building it runs native code on this host.")
                        .checked(self.manage.build_trusted)
                        .disabled(self.busy || self.manage.build_running)
                        .on_change(cx.listener(|v, on, _, cx| {
                            v.manage.build_trusted = *on;
                            cx.notify();
                        })),
                );
        }
        let can_build = trusted || self.manage.build_trusted;
        if let Some(model) = &self.manage.build_model {
            plan_card = plan_card.child(
                row()
                    .id("build-assignment")
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(caption(
                        format!(
                            "This build will be used for {} only. Other models keep their runtime.",
                            crate::ember::model_name(model)
                        ),
                        cx,
                    ))
                    .child(
                        control("build-for-all", "Use for All Models", false, cx)
                            .disabled(self.manage.build_running)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.manage.build_model = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        plan_card = plan_card.child(
            row()
                .gap_2()
                .flex_wrap()
                .items_center()
                .child(
                    control(
                        "compile",
                        if self.manage.build_model.is_some() {
                            "Build and assign"
                        } else {
                            "Build and activate"
                        },
                        true,
                        cx,
                    )
                    .disabled(
                        self.busy
                            || self.manage.build_running
                            || !trusted && !self.manage.build_trusted,
                    )
                    .tooltip(if can_build {
                        format!("Build {} on {}", current_engine, self.host)
                    } else {
                        "Confirm you trust the source repository first".into()
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        match v.build.plan(&v.manage.hardware, cx) {
                            Ok(plan) => {
                                v.manage.build_error = None;
                                v.manage.build_error_plan = None;
                                v.start_build_stream(plan, cx);
                            }
                            Err(error) => v.status = format!("{error:#}"),
                        }
                        cx.notify();
                    })),
                )
                .when(!can_build, |r| {
                    r.child(caption("Confirm the trust checkbox to enable builds.", cx))
                }),
        );
        body = body.child(plan_card);
        if self.manage.build_running
            || !self.manage.build_logs.is_empty()
            || self.manage.build_error.is_some()
            || self.manage.build_progress.is_object()
        {
            let phase = crate::manage_extras::progress_event_label(&self.manage.build_progress);
            let percent = self.manage.build_progress["percent"]
                .as_f64()
                .unwrap_or(0.0)
                .clamp(0.0, 100.0);
            let mut progress = section_card(cx).child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .when(self.manage.build_running, |r| {
                                r.child(crate::ember::spinner(cx))
                            })
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(
                                if self.manage.build_running {
                                    format!("Building · {phase}")
                                } else if self.manage.build_error.is_some() {
                                    "Build failed".to_owned()
                                } else {
                                    "Build finished".to_owned()
                                },
                            )),
                    )
                    .when(
                        self.manage.build_running && self.manage.build_id.is_some(),
                        |r| {
                            r.child(
                                control("cancel-build-stream", "Cancel build", false, cx)
                                    .danger()
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.cancel_build_stream(cx);
                                    })),
                            )
                        },
                    ),
            );
            if self.manage.build_running || percent > 0.0 {
                progress = progress.child(
                    div()
                        .w_full()
                        .h(px(5.))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .h_full()
                                .w(relative((percent / 100.0).clamp(0.0, 1.0) as f32))
                                .rounded_full()
                                .bg(cx.theme().primary),
                        ),
                );
            }
            if let Some(error) = &self.manage.build_error {
                progress = progress.child(crate::ember::notice_kind(
                    error.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ));
            }
            if let Some(step) = &self.manage.build_error_plan {
                progress = progress.child(caption(step.clone(), cx));
            }
            for hint in &self.manage.build_hints {
                progress = progress.child(caption(format!("Hint · {hint}"), cx));
            }
            if !self.manage.build_logs.is_empty() {
                let mut log = column()
                    .id("build-log")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .gap(px(1.))
                    .p_2()
                    .rounded(px(radius::CONTROL))
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border);
                for (i, line) in self.manage.build_logs.iter().enumerate() {
                    log = log.child(
                        div()
                            .id(("build-log-line", i))
                            .font_family("monospace")
                            .text_size(px(11.))
                            .text_color(cx.theme().secondary_foreground)
                            .child(line.clone()),
                    );
                }
                progress = progress.child(log);
            }
            body = body.child(progress);
        }
        body.child(caption(
            format!(
                "Builds run on {}. Only build trusted source code.",
                self.host
            ),
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Editor, Flag, Number, Value, build_preview_is_current, build_repo_trusted,
        build_targets_for, capabilities_for_model, convert, inherited_defaults, json,
        numeric_field, profile_field_help, profile_field_label, profile_is_empty, schema,
        uses_integrated_gpu_vulkan_defaults,
    };

    #[gpui_kit::test]
    async fn build_prefill_selects_target_for_the_managed_host(cx: &mut gpui_kit::TestAppContext) {
        crate::interactions::in_workspace(cx, |view, _, window, cx| {
            view.update(cx, |view, cx| {
                view.manage.hardware = json!({"os": "macos", "architecture": "aarch64"});
                view.prefill_build(
                    "vllm",
                    "https://github.com/vllm-project/vllm-metal",
                    "main",
                    None,
                    window,
                    cx,
                );
                assert_eq!(view.build.target, "metal");
            });
        })
        .await;
    }

    #[test]
    fn build_preview_matches_only_the_current_source_and_target() {
        let source = json!({"engine":"llama.cpp","target":"cpu","repository":"https://github.com/example/repo","revision":"main"});
        let mut request = source.clone();
        request["jobs"] = json!(4);
        assert!(build_preview_is_current(&request, &source));
        for (key, edited) in [
            ("engine", "vllm"),
            ("target", "metal"),
            ("repository", "https://github.com/example/fork"),
            ("revision", "another-branch"),
        ] {
            let mut edited_source = source.clone();
            edited_source[key] = json!(edited);
            assert!(!build_preview_is_current(&request, &edited_source));
        }
    }
    #[test]
    fn typed_fields() {
        assert_eq!(convert("", Number).unwrap(), Value::Null);
        assert_eq!(convert("0.2", Number).unwrap(), json!(0.2));
        assert!(convert("yes", Flag).is_err());
        assert!(convert("NaN", Number).is_err());
        assert_eq!(schema("sdcpp-video:test").0, "video");
        assert_eq!(schema("sdcpp-image:test").0, "image");
        let (_, numbers, flags, strings) = schema("gguf:test");
        assert!(numbers.starts_with("gpu_memory_gib ram_memory_gib "));
        assert!(flags.starts_with("ssd_streaming "));
        for key in [
            "jinja",
            "capability_vision",
            "capability_reasoning",
            "capability_tools",
            "capability_computer_use",
        ] {
            assert!(flags.split_whitespace().any(|item| item == key), "{key}");
        }
        for key in [
            "stop",
            "chat_template",
            "extra_args",
            "subagent_model",
            "research_model",
        ] {
            assert!(strings.split_whitespace().any(|item| item == key), "{key}");
        }
        assert_eq!(profile_field_label("gpu_memory_gib"), "GPU budget (GiB)");
        assert_eq!(profile_field_label("ram_memory_gib"), "RAM budget (GiB)");
        assert_eq!(profile_field_label("ssd_streaming"), "SSD streaming");
    }

    #[test]
    fn list_fields_parse_and_capability_overrides_merge() {
        assert_eq!(
            super::parse_list("stop", " END, User ,").unwrap(),
            ["END", "User"]
        );
        assert_eq!(
            super::parse_list("extra_args", r#"--a "two words""#).unwrap(),
            ["--a", "two words"]
        );
        assert!(super::parse_list("extra_args", "\"unterminated").is_err());
        let mut model = json!({
            "id": "gguf:org/model.gguf",
            "capabilities": {
                "input_modalities": ["text"],
                "reasoning": false,
                "tools": false
            }
        });
        super::apply_capability_overrides(
            &mut model,
            &json!({
                "capability_vision": true,
                "capability_reasoning": true,
                "capability_tools": false,
                "capability_computer_use": true
            }),
        );
        assert_eq!(
            model["capabilities"]["input_modalities"],
            json!(["text", "image"])
        );
        assert_eq!(model["capabilities"]["reasoning"], true);
        assert_eq!(
            model["capabilities"]["reasoning_modes"],
            json!(["off", "on"])
        );
        assert_eq!(model["capabilities"]["tools"], false);
        assert_eq!(model["capabilities"]["computer_use"], true);
        super::apply_capability_overrides(
            &mut model,
            &json!({"capability_vision": false, "capability_reasoning": false}),
        );
        assert_eq!(model["capabilities"]["input_modalities"], json!(["text"]));
        assert_eq!(model["capabilities"]["reasoning"], false);
        assert_eq!(model["capabilities"]["reasoning_modes"], json!([]));
        let profile = json!({"kind": "text", "capability_vision": true, "temperature": 0.5});
        assert_eq!(
            super::capability_patch(&profile),
            json!({"capability_vision": true})
        );
        // The daemon's own answer wins over one this app still holds.
        assert_eq!(
            super::with_capabilities(
                &profile,
                &json!({"capability_vision": false, "capability_tools": true})
            ),
            json!({
                "kind": "text",
                "capability_vision": true,
                "capability_tools": true,
                "temperature": 0.5
            })
        );
        assert_eq!(
            super::with_capabilities(&Value::Null, &json!({})),
            Value::Null
        );
        // Only what an older daemon dropped is still kept here.
        assert_eq!(
            super::unsaved_capabilities(&profile, &json!({"kind": "text"})),
            json!({"capability_vision": true})
        );
        assert_eq!(super::unsaved_capabilities(&profile, &profile), json!({}));
    }

    #[tokio::test]
    async fn saved_capability_overrides_move_to_a_daemon_that_stores_them() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for supported in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            // Answers like the daemon, and reports each body it was sent.
            let (sent, mut puts) = tokio::sync::mpsc::unbounded_channel::<Value>();
            let server = tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    let (header, body) = loop {
                        assert!(stream.read_buf(&mut request).await.unwrap() > 0);
                        let text = String::from_utf8_lossy(&request).into_owned();
                        let Some((header, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        let length = header
                            .to_ascii_lowercase()
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")?.trim().parse().ok()
                            })
                            .unwrap_or(0usize);
                        if body.len() >= length {
                            break (header.to_owned(), body.to_owned());
                        }
                    };
                    let response = if header.starts_with("PUT /api/v1/models/settings ") {
                        let body: Value = serde_json::from_str(&body).unwrap();
                        sent.send(body.clone()).unwrap();
                        let id = body["model_id"].as_str().unwrap();
                        json!({"models": {id: body["profile"]}})
                    } else if header.starts_with("GET /api/v1/models/settings ") {
                        let mut settings = json!({"models": {
                            "remote:lab/set": {"kind": "text", "capability_vision": false},
                            "remote:lab/tuned": {"kind": "text", "temperature": 0.5}
                        }});
                        if supported {
                            settings["detected_capabilities"] = json!({});
                        }
                        settings
                    } else {
                        json!({"product":"brazier","management_api":{"major":1},"daemon":{}})
                    }
                    .to_string();
                    stream
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                                response.len()
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
            });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let (api, _) = crate::daemon::Daemon::verified(client, origin, "test-key".into(), None)
                .await
                .unwrap();
            let moved = super::hand_over(
                &api,
                &json!({
                    "remote:lab/set": {"capability_vision": true},
                    "remote:lab/tuned": {"capability_vision": true}
                }),
            )
            .await;
            server.abort();
            if supported {
                assert_eq!(moved, ["remote:lab/set", "remote:lab/tuned"]);
                assert_eq!(
                    puts.try_recv().unwrap(),
                    json!({
                        "model_id": "remote:lab/tuned",
                        "profile": {
                            "kind": "text",
                            "temperature": 0.5,
                            "capability_vision": true
                        }
                    })
                );
            } else {
                assert!(moved.is_empty());
            }
            assert!(puts.try_recv().is_err());
        }
    }

    #[test]
    fn profile_capability_defaults_derive_from_daemon_capabilities() {
        let response = json!({
            "schema_version": 1,
            "models": [
                {
                    "id": "gguf:org/model.gguf",
                    "capabilities": {
                        "input_modalities": ["text", "image"],
                        "reasoning": true,
                        "tools": false,
                        "computer_use": true
                    }
                }
            ]
        });
        let capabilities = capabilities_for_model(&response, "gguf:org/model.gguf");
        assert_eq!(capabilities["input_modalities"], json!(["text", "image"]));
        let inherited = inherited_defaults("text", &json!({}), &json!({}), &capabilities);
        assert_eq!(inherited.capability_vision, Some(true));
        assert_eq!(inherited.capability_reasoning, Some(true));
        assert_eq!(inherited.capability_tools, Some(false));
        assert_eq!(inherited.capability_computer_use, Some(true));
        assert_eq!(capabilities_for_model(&response, "missing"), Value::Null);
    }

    #[test]
    fn inherited_defaults_follow_global_settings_and_integrated_gpu_rules() {
        let settings = json!({
            "target": "vulkan",
            "context_size": 8192,
            "batch_size": 512,
            "temperature": 0.7,
            "top_p": 0.95,
            "max_tokens": null,
            "flash_attention": "auto",
            "kv_cache_type_k": "q8_0",
            "kv_cache_type_v": "q4_0"
        });
        let integrated = json!({
            "amd_apu": true,
            "intel_igpu": false,
            "recommended_target": "vulkan"
        });
        let capabilities = json!({
            "input_modalities": ["text", "image"],
            "reasoning": true,
            "tools": false,
            "computer_use": true
        });
        assert!(uses_integrated_gpu_vulkan_defaults(&settings, &integrated));
        assert!(!uses_integrated_gpu_vulkan_defaults(
            &json!({"target": "cpu"}),
            &integrated
        ));
        assert!(!uses_integrated_gpu_vulkan_defaults(
            &settings,
            &json!({"amd_apu": false, "intel_igpu": false})
        ));
        assert!(!uses_integrated_gpu_vulkan_defaults(
            &Value::Null,
            &integrated
        ));
        assert!(uses_integrated_gpu_vulkan_defaults(
            &json!({"target": "auto"}),
            &json!({"amd_apu": false, "intel_igpu": true, "recommended_target": "sycl"})
        ));

        let video = inherited_defaults("video", &settings, &integrated, &capabilities);
        assert_eq!(video.context_size, Some(json!(8192)));
        assert_eq!(video.batch_size, Some(json!(512)));
        assert_eq!(video.temperature, Some(json!(0.7)));
        assert_eq!(video.top_p, Some(json!(0.95)));
        assert_eq!(video.max_tokens, None);
        assert_eq!(
            video.flag_default_label("flash_attention"),
            "Default · auto"
        );
        assert_eq!(video.kv_cache_type_k.as_deref(), Some("q8_0"));
        assert_eq!(video.kv_cache_type_v.as_deref(), Some("q4_0"));
        assert_eq!(video.diffusion_width, 512);
        assert_eq!(video.diffusion_height, 320);
        assert_eq!(video.video_frames, 17);
        assert!(video.vae_tiling);
        assert!(!video.clip_on_cpu);
        assert!(video.diffusion_fa);
        assert!(!video.auto_fit);
        assert_eq!(video.max_vram, Some(json!(2)));
        assert_eq!(video.params_backend.as_deref(), Some("cpu"));
        assert!(video.stream_layers);
        assert!(!video.offload_to_cpu);
        assert_eq!(video.capability_vision, Some(true));
        assert_eq!(video.capability_reasoning, Some(true));
        assert_eq!(video.capability_tools, Some(false));
        assert_eq!(video.capability_computer_use, Some(true));
        let image = inherited_defaults("image", &settings, &integrated, &capabilities);
        assert_eq!(image.diffusion_height, 512);
        assert!(image.clip_on_cpu);
        assert_eq!(image.max_vram, None);
        assert_eq!(image.params_backend, None);
        assert!(!image.stream_layers);

        let discrete = inherited_defaults(
            "video",
            &json!({"target": "vulkan", "temperature": 0.3}),
            &json!({"amd_apu": false, "intel_igpu": false}),
            &Value::Null,
        );
        assert_eq!(discrete.diffusion_height, 512);
        assert_eq!(discrete.video_frames, 16);
        assert!(!discrete.vae_tiling);
        assert!(!discrete.clip_on_cpu);
        assert!(discrete.diffusion_fa);
        assert!(discrete.auto_fit);
        assert_eq!(discrete.max_vram, None);
        assert_eq!(discrete.params_backend, None);
        assert!(!discrete.stream_layers);
        assert_eq!(discrete.capability_vision, None);
    }

    #[test]
    fn empty_profiles_ignore_null_and_empty_overrides() {
        assert!(profile_is_empty(&json!({"kind": "text"})));
        assert!(profile_is_empty(
            &json!({"kind": "text", "loras": [], "temperature": null})
        ));
        assert!(!profile_is_empty(
            &json!({"kind": "text", "temperature": 0.2})
        ));
    }

    #[gpui_kit::test]
    async fn multiline_editing_collects_and_detects_dirty_state(cx: &mut gpui_kit::TestAppContext) {
        crate::interactions::in_workspace(cx, |view, _requests, w, cx| {
            view.update(cx, |v, cx| {
                let profile = json!({
                    "kind": "text",
                    "temperature": 0.7,
                    "system_prompt": "line one\nline two",
                    "chat_template": "{{ custom }}"
                });
                v.editor = Editor::open_with(
                    "gguf:test",
                    &profile,
                    &json!({"temperature": 0.2, "context_size": 4096}),
                    &json!({}),
                    &json!({}),
                    w,
                    cx,
                );
                assert!(!v.editor.dirty(cx));
                assert_eq!(
                    v.editor.field_value("system_prompt", cx).as_deref(),
                    Some("line one\nline two")
                );
                assert_eq!(
                    v.editor.field_value("chat_template", cx).as_deref(),
                    Some("{{ custom }}")
                );
                assert!(v.editor.areas.contains_key("system_prompt"));
                assert!(v.editor.areas.contains_key("chat_template"));
                assert_eq!(
                    v.editor
                        .inherited()
                        .number_placeholder("context_size")
                        .as_deref(),
                    Some("4096")
                );

                v.editor
                    .set_field_value("system_prompt", "blurry\nlow quality", w, cx);
                assert!(v.editor.dirty(cx));
                let collected = v.editor.collect(cx).unwrap();
                assert_eq!(collected["system_prompt"], json!("blurry\nlow quality"));
                assert_eq!(collected["chat_template"], json!("{{ custom }}"));

                v.editor
                    .set_field_value("system_prompt", "line one\nline two", w, cx);
                assert!(!v.editor.dirty(cx));

                v.editor
                    .set_field_value("temperature", "not a number", w, cx);
                assert!(v.editor.dirty(cx));
                assert!(v.editor.collect(cx).is_err());
                v.editor.set_field_value("temperature", "0.7", w, cx);
                assert!(!v.editor.dirty(cx));

                let empty = json!({"kind": "text"});
                v.editor = Editor::open("gguf:test", &empty, w, cx);
                v.editor
                    .set_bundled_chat_template(Some("{{ bundled }}"), w, cx);
                assert_eq!(
                    v.editor.field_value("chat_template", cx).as_deref(),
                    Some("{{ bundled }}")
                );
                assert!(!v.editor.dirty(cx));
                let collected = v.editor.collect(cx).unwrap();
                assert!(collected.get("chat_template").is_none());
                v.editor
                    .set_field_value("chat_template", "{{ override }}", w, cx);
                assert!(v.editor.dirty(cx));
                let collected = v.editor.collect(cx).unwrap();
                assert_eq!(collected["chat_template"], json!("{{ override }}"));
                v.editor
                    .set_field_value("chat_template", "{{ bundled }}", w, cx);
                assert!(!v.editor.dirty(cx));
                assert!(v.editor.is_empty(cx));
            });
        })
        .await;
    }
    #[test]
    fn profile_numeric_fields_reject_out_of_range_values_with_helpful_ranges() {
        let workers = numeric_field("max_subagents").unwrap();
        assert!(workers.parse("128").is_ok());
        assert!(workers.parse("129").is_err());
        let temperature = numeric_field("temperature").unwrap();
        assert_eq!(
            temperature.parse("2.5").unwrap_err(),
            "Temperature must be between 0 and 2."
        );
        assert_eq!(temperature.parse("0.7"), Ok(Some(0.7)));
        let context = numeric_field("context_size").unwrap();
        assert!(context.parse("0").is_err());
        assert!(
            profile_field_help("context_size")
                .unwrap()
                .contains("tokens")
        );
        assert!(profile_field_help("temperature").unwrap().contains("0"));
    }

    #[test]
    fn build_trust_and_platform_helpers_are_conservative() {
        assert!(build_repo_trusted(
            "llama.cpp",
            "https://github.com/ggml-org/llama.cpp"
        ));
        assert!(build_repo_trusted(
            "llama.cpp",
            "https://github.com/ggml-org/llama.cpp.git"
        ));
        assert!(!build_repo_trusted(
            "llama.cpp",
            "https://github.com/someone/llama.cpp"
        ));
        assert!(build_targets_for("llama.cpp").contains(&"auto"));
        assert!(!build_targets_for("vllm").contains(&"auto"));
    }
}
