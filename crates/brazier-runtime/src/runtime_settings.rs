use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeTarget {
    Auto,
    Cpu,
    Cuda,
    Rocm,
    Metal,
    Vulkan,
    Sycl,
}

impl RuntimeTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
            Self::Rocm => "rocm",
            Self::Metal => "metal",
            Self::Vulkan => "vulkan",
            Self::Sycl => "sycl",
        }
    }
}

/// Upstream release stream for managed runtimes with stable and numbered builds.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Nightly,
}

impl ReleaseChannel {
    pub fn release_url(self, stable_url: &str) -> String {
        match self {
            Self::Stable => stable_url.to_owned(),
            Self::Nightly => format!("{}?per_page=100", stable_url.trim_end_matches("/latest")),
        }
    }
}

/// How to manage memory when image/video generation runs while a chat model is
/// resident. Generation engines load their own weights; on shared-memory
/// machines both models can exceed RAM at once.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GenerationMemoryPolicy {
    /// Evict the chat model only when it will not fit alongside the gen model.
    #[default]
    Auto,
    /// Always keep both models resident (never evict for generation).
    Coresident,
    /// Always evict chat models before generation, reload after.
    Exclusive,
}

fn serialize_clean_f32<S: serde::Serializer>(
    value: &f32,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let rounded = ((*value as f64) * 1_000_000.0).round() / 1_000_000.0;
    serializer.serialize_f64(rounded)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RuntimeSettings {
    pub target: RuntimeTarget,
    pub llama_release_channel: ReleaseChannel,
    pub whisper_release_channel: ReleaseChannel,
    pub sdcpp_release_channel: ReleaseChannel,
    pub context_size: u32,
    pub batch_size: u32,
    pub threads: Option<u16>,
    /// `-1` asks Auto target selection to choose safe placement from the
    /// model size and accelerator-memory budget. Explicit targets preserve
    /// llama.cpp's `-1` meaning: offload every layer it can.
    pub gpu_layers: i32,
    pub flash_attention: FlashAttention,
    pub kv_cache_type_k: String,
    pub kv_cache_type_v: String,
    pub jinja: bool,
    #[serde(serialize_with = "serialize_clean_f32")]
    pub temperature: f32,
    #[serde(serialize_with = "serialize_clean_f32")]
    pub top_p: f32,
    pub max_tokens: Option<u32>,
    pub enable_reasoning: bool,
    /// Whether requests may start or replace a local model that is not resident.
    #[serde(default = "default_true")]
    pub jit_loading: bool,
    /// Token cap for thinking models when reasoning mode is `budget`.
    #[serde(default)]
    pub reasoning_budget_tokens: Option<u32>,
    /// When true, prior-turn reasoning/thinking is omitted from the next model
    /// request (it still appears in the UI). Default keeps reasoning in context.
    #[serde(default)]
    pub drop_reasoning_between_turns: bool,
    /// Most rounds of tool calls one reply may take before it must answer, in
    /// chat and in the agent. Unset, a reply takes as many as the model asks for.
    #[serde(default)]
    pub max_tool_rounds: Option<u32>,
    /// Absolute path of an explicitly activated llama-server binary. When set,
    /// it takes precedence over discovery and managed installs.
    pub binary_override: Option<String>,
    /// Absolute path of an activated mlx-lm Python interpreter.
    #[serde(default)]
    pub mlx_lm_python: Option<String>,
    /// Absolute path of an activated mlx-vlm Python interpreter.
    #[serde(default)]
    pub mlx_vlm_python: Option<String>,
    /// Absolute path of an activated Linux vLLM Python interpreter.
    #[serde(default)]
    pub vllm_python: Option<String>,
    /// Hugging Face repository served by the active vLLM runtime.
    #[serde(default)]
    pub vllm_model: Option<String>,
    /// Registered vLLM repositories and their launch configuration. vLLM owns
    /// their snapshot cache; Brazier owns only the explicit served-model list.
    #[serde(default)]
    pub vllm_models: Vec<VllmModelSettings>,
    /// Absolute path of an activated whisper-cli binary.
    #[serde(default)]
    pub whisper_binary: Option<String>,
    /// Preferred whisper model id (`whisper:…`) or absolute path.
    #[serde(default)]
    pub whisper_model: Option<String>,
    /// Absolute path of an activated streaming ASR Python interpreter.
    #[serde(default)]
    pub streaming_asr_python: Option<String>,
    /// Preferred streaming ASR model id (`streaming-asr:…`) or absolute path.
    #[serde(default)]
    pub streaming_asr_model: Option<String>,
    /// Absolute path of an activated sd-cli binary.
    #[serde(default)]
    pub sdcpp_binary: Option<String>,
    /// Default image generation model id (`sdcpp-image:…`) for tools and Generate mode.
    /// Show generated images back to the chat model when it can see images,
    /// so it can critique or iterate on its own output. Off by default: the
    /// image travels in an extra user-role message, which confuses some models.
    #[serde(default)]
    pub show_generated_images_to_model: bool,
    /// Set once this file has been through the one-time reset that turned
    /// `show_generated_images_to_model` off when it became opt-in. Files saved
    /// before then stored the old default of `true`, not a choice.
    #[serde(default)]
    pub generated_images_opt_in_applied: bool,
    /// Same for video, by sampling frames. Off by default: a clip becomes
    /// several images, which costs far more context than a single picture.
    #[serde(default)]
    pub show_generated_video_to_model: bool,
    #[serde(default)]
    pub default_image_gen_model: Option<String>,
    /// Default video generation model id (`sdcpp-video:…`) for tools and Generate mode.
    #[serde(default)]
    pub default_video_gen_model: Option<String>,
    /// Flat ceiling in seconds for one generation job. Zero keeps the budget
    /// Brazier derives from the frames and steps asked for, which suits most
    /// machines; a slow CPU-only host may want hours instead.
    #[serde(default)]
    pub generation_timeout_secs: u32,
    /// Opt-in runtime toggle enabling realtime voice mode and voice routes.
    /// `None` falls back to the daemon build's `voice` feature default; an
    /// explicit `Some(false)` turns voice off even on voice-featured builds.
    #[serde(default)]
    pub voice_enabled: Option<bool>,
    /// Absolute path of an activated voice Python interpreter (`vllm-omni`
    /// or `fish-mlx`).
    #[serde(default)]
    pub voice_python: Option<String>,
    /// Preferred voice model id (`vllm-omni:…` or `fish-mlx:…`).
    #[serde(default)]
    pub default_voice_model: Option<String>,
    /// Default persona text prompt for realtime voice sessions.
    #[serde(default)]
    pub default_voice_persona: Option<String>,
    /// Default chat model id for chat and agent (they share one model). Seeded
    /// on install from the welcome recommendations.
    #[serde(default)]
    pub default_chat_model: Option<String>,
    #[serde(default = "default_chat_prompt")]
    pub default_chat_prompt: String,
    #[serde(default = "default_true")]
    pub persist_prompt_cache: bool,
    /// Parallel compile jobs for source builds (`cmake --build … --parallel`).
    #[serde(default = "default_build_jobs")]
    pub build_jobs: u16,
    /// Additional directories to scan for GGUF models (read-only; not used for downloads).
    #[serde(default)]
    pub extra_model_library_paths: Vec<String>,
    /// Memory arbitration between chat and image/video generation models.
    #[serde(default)]
    pub generation_memory_policy: GenerationMemoryPolicy,
    /// RAM headroom (MiB) to preserve when deciding co-residency in `auto`.
    #[serde(default = "default_generation_headroom_mb")]
    pub generation_memory_headroom_mb: u32,
    /// Reload the evicted chat model after generation completes.
    #[serde(default = "default_true")]
    pub reload_llm_after_generation: bool,
    /// Chat `run_javascript` sandbox profile and optional limit overrides.
    #[serde(default)]
    pub javascript_sandbox: crate::js_sandbox::JavascriptSandboxSettings,
    /// Which backend answers `web_search`: `duckduckgo` (keyless, rate-limited)
    /// or `brave` (paid API, needs `brave_api_key`). Keyless search is
    /// intentionally limited to DuckDuckGo — it is the only keyless engine we
    /// are comfortable querying — so machines it blocks should switch to Brave.
    #[serde(default = "default_web_search_provider")]
    pub web_search_provider: String,
    /// Brave Search API key. Setting one and choosing `brave` as the provider
    /// raises the search rate limit well above the keyless budget.
    #[serde(default)]
    pub brave_api_key: Option<String>,
    /// SafeSearch level for web search: `moderate` (default), `strict`, `off`.
    #[serde(default = "default_web_safesearch")]
    pub web_safesearch: String,
    /// Default region/locale for web search (e.g. `us-en`, `de-de`, `wt-wt`).
    #[serde(default)]
    pub web_search_region: Option<String>,
}

fn default_web_search_provider() -> String {
    "duckduckgo".to_owned()
}

fn default_web_safesearch() -> String {
    "moderate".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VllmModelSettings {
    pub repository: String,
    pub revision: Option<String>,
    pub context_size: Option<u32>,
    pub dtype: Option<String>,
    pub gpu_memory_utilization: Option<f32>,
    pub tensor_parallel_size: Option<u32>,
    pub trust_remote_code: bool,
    /// When true (default), pass `--enable-prefix-caching` at launch.
    #[serde(default = "default_true")]
    pub prefix_caching: bool,
    pub extra_args: Vec<String>,
}

impl Default for VllmModelSettings {
    fn default() -> Self {
        Self {
            repository: String::new(),
            revision: None,
            context_size: None,
            dtype: None,
            gpu_memory_utilization: None,
            tensor_parallel_size: None,
            trust_remote_code: false,
            prefix_caching: true,
            extra_args: Vec::new(),
        }
    }
}

pub fn default_build_jobs() -> u16 {
    std::thread::available_parallelism()
        .map(|count| (count.get() / 2).max(1) as u16)
        .unwrap_or(4)
}

pub fn default_generation_headroom_mb() -> u32 {
    1024
}

fn default_chat_prompt() -> String {
    brazier_protocol::prompts::DEFAULT_CHAT.to_owned()
}

/// Whether llama.cpp uses flash attention.
///
/// `Auto` lets llama.cpp decide while it loads the model. Forcing it on moves
/// attention to the CPU for models the accelerator has no kernel for, which
/// can halve generation speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FlashAttention {
    #[default]
    Auto,
    On,
    Off,
}

impl FlashAttention {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

impl From<bool> for FlashAttention {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

impl<'de> Deserialize<'de> for FlashAttention {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Flag(bool),
            Name(String),
        }
        Ok(match Stored::deserialize(deserializer)? {
            // This was a switch that defaulted to on, so a saved `true` does
            // not mean anyone asked for flash attention.
            Stored::Flag(true) => Self::Auto,
            Stored::Flag(false) => Self::Off,
            Stored::Name(name) => match name.as_str() {
                "auto" => Self::Auto,
                "on" => Self::On,
                "off" => Self::Off,
                _ => {
                    return Err(serde::de::Error::custom(
                        "flash_attention must be auto, on or off",
                    ));
                }
            },
        })
    }
}

fn default_true() -> bool {
    true
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self {
            target: RuntimeTarget::Auto,
            llama_release_channel: ReleaseChannel::Stable,
            whisper_release_channel: ReleaseChannel::Stable,
            sdcpp_release_channel: ReleaseChannel::Stable,
            context_size: 4096,
            batch_size: 512,
            threads: None,
            gpu_layers: -1,
            flash_attention: FlashAttention::Auto,
            kv_cache_type_k: "f16".to_owned(),
            kv_cache_type_v: "f16".to_owned(),
            jinja: true,
            temperature: 0.7,
            top_p: 0.95,
            max_tokens: None,
            enable_reasoning: true,
            jit_loading: true,
            reasoning_budget_tokens: None,
            drop_reasoning_between_turns: false,
            max_tool_rounds: None,
            binary_override: None,
            mlx_lm_python: None,
            mlx_vlm_python: None,
            vllm_python: None,
            vllm_model: None,
            vllm_models: Vec::new(),
            whisper_binary: None,
            whisper_model: None,
            streaming_asr_python: None,
            streaming_asr_model: None,
            sdcpp_binary: None,
            show_generated_images_to_model: false,
            generated_images_opt_in_applied: true,
            show_generated_video_to_model: false,
            default_image_gen_model: None,
            default_video_gen_model: None,
            generation_timeout_secs: 0,
            voice_enabled: None,
            voice_python: None,
            default_voice_model: None,
            default_voice_persona: None,
            default_chat_model: None,
            default_chat_prompt: default_chat_prompt(),
            persist_prompt_cache: true,
            build_jobs: default_build_jobs(),
            extra_model_library_paths: Vec::new(),
            generation_memory_policy: GenerationMemoryPolicy::Auto,
            generation_memory_headroom_mb: default_generation_headroom_mb(),
            reload_llm_after_generation: true,
            javascript_sandbox: crate::js_sandbox::JavascriptSandboxSettings::default(),
            web_search_provider: default_web_search_provider(),
            brave_api_key: None,
            web_safesearch: default_web_safesearch(),
            web_search_region: None,
        }
    }
}

impl RuntimeSettings {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.context_size >= 512,
            "context_size must be at least 512"
        );
        anyhow::ensure!(
            (32..=8192).contains(&self.batch_size),
            "batch_size must be between 32 and 8192"
        );
        anyhow::ensure!(
            self.threads.is_none_or(|value| value > 0),
            "threads must be greater than zero"
        );
        anyhow::ensure!(
            (-1..=999).contains(&self.gpu_layers),
            "gpu_layers must be between -1 and 999"
        );
        anyhow::ensure!(
            self.temperature.is_finite() && (0.0..=2.0).contains(&self.temperature),
            "temperature must be between 0 and 2"
        );
        anyhow::ensure!(
            self.top_p.is_finite() && (0.0..=1.0).contains(&self.top_p),
            "top_p must be between 0 and 1"
        );
        anyhow::ensure!(
            self.max_tokens.is_none_or(|value| value > 0),
            "max_tokens must be greater than zero"
        );
        anyhow::ensure!(
            self.reasoning_budget_tokens.is_none_or(|value| value > 0),
            "reasoning_budget_tokens must be greater than zero"
        );
        anyhow::ensure!(
            self.max_tool_rounds.is_none_or(|value| value > 0),
            "max_tool_rounds must be greater than zero"
        );
        for value in [&self.kv_cache_type_k, &self.kv_cache_type_v] {
            anyhow::ensure!(
                matches!(
                    value.as_str(),
                    "f32" | "f16" | "bf16" | "q8_0" | "q4_0" | "q4_1" | "iq4_nl" | "q5_0" | "q5_1"
                ),
                "unsupported KV cache type `{value}`"
            );
        }
        let max_jobs = std::thread::available_parallelism()
            .map(|count| count.get() as u16)
            .unwrap_or(128);
        anyhow::ensure!(
            (1..=max_jobs.max(1)).contains(&self.build_jobs),
            "build_jobs must be between 1 and {max_jobs}"
        );
        anyhow::ensure!(
            self.generation_memory_headroom_mb <= 1_048_576,
            "generation_memory_headroom_mb must be at most 1048576"
        );
        for path in &self.extra_model_library_paths {
            let path = PathBuf::from(path);
            anyhow::ensure!(
                path.is_absolute(),
                "library path must be absolute: {}",
                path.display()
            );
            // Whether it exists is checked when a folder is added. Settings
            // that name a folder on an unplugged drive are still valid, and
            // refusing them here would discard every other setting at startup.
        }
        anyhow::ensure!(
            matches!(self.web_search_provider.as_str(), "duckduckgo" | "brave"),
            "web_search_provider must be `duckduckgo` or `brave`"
        );
        anyhow::ensure!(
            matches!(self.web_safesearch.as_str(), "moderate" | "strict" | "off"),
            "web_safesearch must be `moderate`, `strict`, or `off`"
        );
        self.javascript_sandbox.validate()?;
        Ok(())
    }

    /// Point a mode default at a recommendation install, so the welcome flow
    /// leaves the app using the models it downloaded.
    ///
    /// `category` is a recommendation category (`text`, `agent`, `image`,
    /// `video`, `voice`). Returns whether anything changed.
    pub fn set_recommended_default(&mut self, category: &str, model_id: &str) -> bool {
        fn set(slot: &mut Option<String>, model_id: &str) -> bool {
            if slot.as_deref() == Some(model_id) {
                return false;
            }
            *slot = Some(model_id.to_owned());
            true
        }
        match category {
            "image" => set(&mut self.default_image_gen_model, model_id),
            "video" => set(&mut self.default_video_gen_model, model_id),
            // Only a native-tool duplex voice model can be the default; a
            // whisper recognizer is not the speaking model.
            "voice" => {
                if model_id.starts_with("vllm-omni:") || model_id.starts_with("fish-mlx:") {
                    set(&mut self.default_voice_model, model_id)
                } else {
                    false
                }
            }
            "text" => set(&mut self.default_chat_model, model_id),
            // Chat and agent share one model in the app. When the agent model
            // is the same as the chat model this is a no-op; a different agent
            // model must not hijack the chat default.
            "agent"
                if self.default_chat_model.is_none()
                    || self.default_chat_model.as_deref() == Some(model_id) =>
            {
                set(&mut self.default_chat_model, model_id)
            }
            _ => false,
        }
    }
}

pub fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime-settings.json")
}

const LEGACY_CHAT_PROMPT: &str = "You are a helpful assistant in Brazier. Answer directly, explain uncertainty, and use available tools when they help.\n\nModel: {model}\nLocal date: {date}";

pub fn load(data_dir: &Path) -> RuntimeSettings {
    let path = settings_path(data_dir);
    let Ok(bytes) = std::fs::read(&path) else {
        return RuntimeSettings::default();
    };
    match serde_json::from_slice::<RuntimeSettings>(&bytes).and_then(|settings| {
        settings
            .validate()
            .map_err(serde::de::Error::custom)
            .map(|_| settings)
    }) {
        Ok(mut settings) => {
            if settings.default_chat_prompt == LEGACY_CHAT_PROMPT {
                settings.default_chat_prompt = default_chat_prompt();
            }
            // An override that does not name llama-server cannot be a
            // llama-server: earlier builds could store a voice interpreter here,
            // which broke every chat request and, while it stayed set, also
            // suppressed re-resolution when the acceleration target changed.
            if let Some(binary) = settings.binary_override.as_deref()
                && !crate::llama::is_llama_server_path(Path::new(binary))
            {
                tracing::warn!(
                    binary,
                    "discarding a binary_override that is not llama-server"
                );
                settings.binary_override = None;
            }
            if !settings.generated_images_opt_in_applied {
                settings.show_generated_images_to_model = false;
                settings.generated_images_opt_in_applied = true;
            }
            // Removed engines may linger in persisted settings. Ignore the
            // stale pointer rather than failing or trying to launch them.
            if settings.default_voice_model.as_deref().is_some_and(|id| {
                id.starts_with("personaplex:") || id.starts_with("personaplex-mlx:")
            }) {
                tracing::warn!("discarding a default_voice_model for removed PersonaPlex support");
                settings.default_voice_model = None;
            }
            settings
        }
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "ignoring invalid runtime settings");
            RuntimeSettings::default()
        }
    }
}

pub async fn save(data_dir: &Path, settings: &RuntimeSettings) -> anyhow::Result<()> {
    settings.validate()?;
    let path = settings_path(data_dir);
    // Whatever is written now is a choice, including from a client that does
    // not send the marker, so the one-time reset must not run on it again.
    let settings = RuntimeSettings {
        generated_images_opt_in_applied: true,
        ..settings.clone()
    };
    // Versions before the Auto choice expect a switch here, and one that cannot
    // read the file starts over with defaults. Their `true` reads as Auto.
    let mut stored = serde_json::to_value(&settings)?;
    match settings.flash_attention {
        FlashAttention::Auto => stored["flash_attention"] = true.into(),
        FlashAttention::Off => stored["flash_attention"] = false.into(),
        FlashAttention::On => {}
    }
    crate::persistence::write_json(&path, &stored, "runtime settings").await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_model_folder_does_not_discard_the_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("models");
        std::fs::create_dir(&folder).unwrap();
        let settings = RuntimeSettings {
            context_size: 9000,
            extra_model_library_paths: vec![folder.display().to_string()],
            ..RuntimeSettings::default()
        };
        save(dir.path(), &settings).await.unwrap();
        std::fs::remove_dir(&folder).unwrap();
        let loaded = load(dir.path());
        assert_eq!(loaded.context_size, 9000);
        assert_eq!(loaded.extra_model_library_paths.len(), 1);
        save(dir.path(), &loaded).await.unwrap();
    }

    #[tokio::test]
    async fn saved_flash_attention_stays_readable_by_older_versions() {
        let dir = tempfile::tempdir().unwrap();
        for (mode, stored) in [
            (FlashAttention::Auto, serde_json::json!(true)),
            (FlashAttention::Off, serde_json::json!(false)),
            (FlashAttention::On, serde_json::json!("on")),
        ] {
            let settings = RuntimeSettings {
                flash_attention: mode,
                ..RuntimeSettings::default()
            };
            save(dir.path(), &settings).await.unwrap();
            let file: serde_json::Value =
                serde_json::from_slice(&std::fs::read(settings_path(dir.path())).unwrap()).unwrap();
            assert_eq!(file["flash_attention"], stored);
            assert_eq!(load(dir.path()).flash_attention, mode);
        }
    }

    #[test]
    fn only_the_old_factory_chat_prompt_is_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let custom = format!("{LEGACY_CHAT_PROMPT}\nBe concise.");
        for prompt in [LEGACY_CHAT_PROMPT, custom.as_str(), ""] {
            let settings = RuntimeSettings {
                default_chat_prompt: prompt.into(),
                ..Default::default()
            };
            std::fs::write(
                settings_path(dir.path()),
                serde_json::to_vec(&settings).unwrap(),
            )
            .unwrap();
            let actual = load(dir.path()).default_chat_prompt;
            if prompt == LEGACY_CHAT_PROMPT {
                assert_eq!(actual, default_chat_prompt());
                assert!(!actual.contains("Brazier"));
            } else {
                assert_eq!(actual, prompt);
            }
        }
    }

    #[tokio::test]
    async fn showing_generated_images_is_reset_once_then_kept_as_chosen() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            settings_path(dir.path()),
            r#"{"show_generated_images_to_model":true}"#,
        )
        .unwrap();
        let mut settings = load(dir.path());
        assert!(!settings.show_generated_images_to_model);

        // Turned back on, saved by a client that does not send the marker.
        settings.show_generated_images_to_model = true;
        settings.generated_images_opt_in_applied = false;
        save(dir.path(), &settings).await.unwrap();
        assert!(load(dir.path()).show_generated_images_to_model);
    }

    #[test]
    fn release_channels_default_to_stable_and_round_trip() {
        let old: RuntimeSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.llama_release_channel, ReleaseChannel::Stable);
        assert_eq!(old.whisper_release_channel, ReleaseChannel::Stable);
        let settings = RuntimeSettings {
            llama_release_channel: ReleaseChannel::Nightly,
            ..old
        };
        let restored: RuntimeSettings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert_eq!(restored.llama_release_channel, ReleaseChannel::Nightly);
        assert_eq!(restored.whisper_release_channel, ReleaseChannel::Stable);
    }

    #[test]
    fn accepts_model_reported_context_windows_above_one_million_tokens() {
        let settings = RuntimeSettings {
            context_size: 2_000_000,
            ..RuntimeSettings::default()
        };
        settings.validate().unwrap();
    }

    #[test]
    fn web_search_settings_default_to_keyless_duckduckgo_and_validate() {
        let settings = RuntimeSettings::default();
        assert_eq!(settings.web_search_provider, "duckduckgo");
        assert_eq!(settings.web_safesearch, "moderate");
        assert!(settings.brave_api_key.is_none());
        settings.validate().unwrap();

        let brave = RuntimeSettings {
            web_search_provider: "brave".into(),
            brave_api_key: Some("key".into()),
            ..RuntimeSettings::default()
        };
        brave.validate().unwrap();

        RuntimeSettings {
            web_search_provider: "brave".into(),
            ..RuntimeSettings::default()
        }
        .validate()
        .unwrap(); // a missing key is a runtime error, not a config failure

        let bogus = RuntimeSettings {
            web_search_provider: "startpage".into(),
            ..RuntimeSettings::default()
        };
        assert!(bogus.validate().is_err());
    }

    /// Reproduces a real poisoned settings file: an earlier build stored a
    /// voice virtualenv interpreter as the llama-server override, and every
    /// chat request then ran `python -m <model>.gguf`.
    #[tokio::test]
    async fn load_discards_an_override_that_is_not_llama_server() {
        let dir = tempfile::tempdir().unwrap();
        let settings = RuntimeSettings {
            binary_override: Some("/data/engines/vllm-omni/builds/main-1/venv/bin/python".into()),
            ..RuntimeSettings::default()
        };
        save(dir.path(), &settings).await.unwrap();

        assert!(load(dir.path()).binary_override.is_none());
    }

    #[tokio::test]
    async fn load_keeps_a_real_llama_server_override() {
        let dir = tempfile::tempdir().unwrap();
        let settings = RuntimeSettings {
            binary_override: Some("/opt/homebrew/bin/llama-server".into()),
            ..RuntimeSettings::default()
        };
        save(dir.path(), &settings).await.unwrap();

        assert_eq!(
            load(dir.path()).binary_override.as_deref(),
            Some("/opt/homebrew/bin/llama-server")
        );
    }

    #[tokio::test]
    async fn load_ignores_a_saved_personaplex_default() {
        let dir = tempfile::tempdir().unwrap();
        let settings = RuntimeSettings {
            default_voice_model: Some("personaplex:nvidia/personaplex-7b-v1".into()),
            voice_python: Some("/data/engines/personaplex-mlx/venv/bin/python".into()),
            ..RuntimeSettings::default()
        };
        save(dir.path(), &settings).await.unwrap();
        let loaded = load(dir.path());
        assert!(loaded.default_voice_model.is_none());
    }

    #[test]
    fn javascript_sandbox_settings_round_trip_in_runtime_settings() {
        let settings = RuntimeSettings {
            javascript_sandbox: crate::js_sandbox::JavascriptSandboxSettings {
                profile: crate::js_sandbox::JsSandboxProfile::Roomy,
                capture_console: Some(true),
                timeout_ms: Some(8_000),
                memory_mb: None,
                max_code_bytes: None,
                max_output_chars: None,
                max_stack_kb: None,
            },
            ..RuntimeSettings::default()
        };
        let encoded = serde_json::to_value(&settings).unwrap();
        let decoded: RuntimeSettings = serde_json::from_value(encoded).unwrap();
        assert_eq!(
            decoded.javascript_sandbox.profile,
            crate::js_sandbox::JsSandboxProfile::Roomy
        );
        assert_eq!(decoded.javascript_sandbox.timeout_ms, Some(8_000));
        let config = crate::js_sandbox::JsSandboxConfig::from_runtime_settings(&decoded);
        assert_eq!(config.timeout, std::time::Duration::from_millis(8_000));
        assert!(config.capture_console);
    }

    #[test]
    fn recommended_defaults_map_categories_to_mode_defaults() {
        let mut settings = RuntimeSettings::default();

        assert!(settings.set_recommended_default("image", "sdcpp-image:acme/flux"));
        assert_eq!(
            settings.default_image_gen_model.as_deref(),
            Some("sdcpp-image:acme/flux")
        );
        assert!(!settings.set_recommended_default("image", "sdcpp-image:acme/flux"));

        assert!(settings.set_recommended_default("video", "sdcpp-video:acme/wan"));
        assert_eq!(
            settings.default_video_gen_model.as_deref(),
            Some("sdcpp-video:acme/wan")
        );

        assert!(
            settings.set_recommended_default("voice", "vllm-omni:fishaudio/realtime1-mini-thinker")
        );
        assert_eq!(
            settings.default_voice_model.as_deref(),
            Some("vllm-omni:fishaudio/realtime1-mini-thinker")
        );
        // Removed PersonaPlex ids and whisper recognizers never become the default.
        assert!(!settings.set_recommended_default("voice", "personaplex:nvidia/personaplex-7b-v1"));
        assert!(!settings.set_recommended_default("voice", "whisper:base"));
        assert_eq!(
            settings.default_voice_model.as_deref(),
            Some("vllm-omni:fishaudio/realtime1-mini-thinker")
        );
        assert!(
            settings.set_recommended_default(
                "voice",
                "fish-mlx:pratikgx/realtime1-mini-thinker-mlx-4bit"
            )
        );
        assert_eq!(
            settings.default_voice_model.as_deref(),
            Some("fish-mlx:pratikgx/realtime1-mini-thinker-mlx-4bit")
        );

        // Chat and agent share one model: the same install is a no-op, and a
        // different agent model does not hijack the chat default.
        assert!(settings.set_recommended_default("text", "gguf:acme/fara1.5/model.gguf"));
        assert!(!settings.set_recommended_default("agent", "gguf:acme/fara1.5/model.gguf"));
        assert_eq!(
            settings.default_chat_model.as_deref(),
            Some("gguf:acme/fara1.5/model.gguf")
        );
        assert!(!settings.set_recommended_default("agent", "gguf:acme/other/model.gguf"));
        assert_eq!(
            settings.default_chat_model.as_deref(),
            Some("gguf:acme/fara1.5/model.gguf")
        );

        // With no chat default yet, an agent install seeds it.
        let mut fresh = RuntimeSettings::default();
        assert!(fresh.set_recommended_default("agent", "gguf:acme/agent/model.gguf"));
        assert_eq!(
            fresh.default_chat_model.as_deref(),
            Some("gguf:acme/agent/model.gguf")
        );
    }
}
