use super::Section;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

type Key = &'static str;
#[derive(Clone, Copy)]
pub enum Field {
    Heading(Key),
    Hint(Key),
    Flag(Key, Key),
    Choice(Key, Key, &'static [(Key, Key)]),
    Model(Key, Key),
    Input(Key, Key, Kind),
    Targets,
    RunAs,
    Multiline(Key, Key),
    PowerTools,
}

#[derive(Clone, Copy)]
pub enum Kind {
    Text(Key),
    Required(Key),
    Password,
    Integer(i64, i64),
    Optional(i64, i64),
    Decimal(f64, f64),
    Arguments,
}

use Field::*;
use Kind::*;
const LIMIT: i64 = u32::MAX as i64;
const CACHE: &[(Key, Key)] = &[
    ("f32", "F32"),
    ("f16", "F16"),
    ("bf16", "BF16"),
    ("q8_0", "Q8_0"),
    ("q5_1", "Q5_1"),
    ("q5_0", "Q5_0"),
    ("q4_1", "Q4_1"),
    ("q4_0", "Q4_0"),
    ("iq4_nl", "IQ4_NL"),
];
const CHANNELS: &[(Key, Key)] = &[("stable", "Stable"), ("nightly", "Nightly")];

impl Kind {
    pub fn hint(self) -> String {
        match self {
            Text(t) | Required(t) => t.into(),
            Password => "Leave blank to keep the saved key".into(),
            Integer(min, max) => format!("{min} – {max}"),
            Optional(..) => "Optional".into(),
            Decimal(min, max) => format!("{min} – {max}"),
            Arguments => "Quote arguments containing spaces".into(),
        }
    }
    pub fn parse(self, label: &str, s: &str) -> Result<Value> {
        let s = s.trim();
        Ok(match self {
            Text(_) | Optional(..) if s.is_empty() => Value::Null,
            Required(_) if s.is_empty() => anyhow::bail!("{label} is required"),
            Text(_) | Required(_) | Password => json!(s),
            Integer(a, b) | Optional(a, b) => {
                let Some(n) = s.parse::<i64>().ok().filter(|n| (a..=b).contains(n)) else {
                    anyhow::bail!("{label} must be a whole number between {a} and {b}.")
                };
                json!(n)
            }
            Decimal(a, b) => {
                let n = s.parse::<f64>().unwrap_or(f64::NAN);
                ensure!((a..=b).contains(&n), "{label} must be between {a} and {b}.");
                json!(n)
            }
            Arguments => json!(
                shlex::split(s)
                    .ok_or_else(|| anyhow::anyhow!("Close the quote in the argument list."))?
            ),
        })
    }
}

pub fn fields(section: Section) -> &'static [Field] {
    use Section::*;
    match section {
        Server => &[
            Input("server_port", "Port", Integer(1, 65535)),
            Input(
                "client_name",
                "New key name",
                Text("e.g. VS Code extension (optional)"),
            ),
        ],
        Engine => &[
            Heading("Hardware"),
            Targets,
            Input(
                "gpu_layers",
                "GPU layers  ·  −1 for auto, 0 for CPU",
                Integer(-1, 999),
            ),
            Input("threads", "CPU threads", Optional(1, 65535)),
            Flag("flash_attention", "Flash attention"),
            Flag(
                "jinja",
                "Jinja templates · required for tool calling in llama.cpp",
            ),
            Heading("Context"),
            Input("context_size", "Context size", Integer(512, LIMIT)),
            Input("batch_size", "Batch size", Integer(32, 8192)),
            Choice("kv_cache_type_k", "Key cache", CACHE),
            Choice("kv_cache_type_v", "Value cache", CACHE),
            Heading("Sampling and reasoning"),
            Input("temperature", "Temperature", Decimal(0., 2.)),
            Input("top_p", "Top P", Decimal(0., 1.)),
            Input("max_tokens", "Response token limit", Optional(1, LIMIT)),
            Flag("enable_reasoning", "Enable reasoning"),
            Flag(
                "drop_reasoning_between_turns",
                "Omit previous reasoning from model context",
            ),
            Input(
                "reasoning_budget_tokens",
                "Reasoning token budget",
                Optional(1, LIMIT),
            ),
            Input(
                "max_tool_rounds",
                "Tool rounds per response",
                Optional(1, LIMIT),
            ),
            Heading("Loading and memory"),
            Flag("jit_loading", "Load models on demand"),
            Choice(
                "generation_memory_policy",
                "While generating",
                &[
                    ("auto", "Auto — evict chat model only if needed"),
                    ("coresident", "Keep both models loaded"),
                    ("exclusive", "Always evict chat model"),
                ],
            ),
            Input(
                "generation_memory_headroom_mb",
                "Free memory reserve (MiB)",
                Integer(0, 1_048_576),
            ),
            Flag(
                "reload_llm_after_generation",
                "Reload chat model after generation",
            ),
            Flag(
                "show_generated_images_to_model",
                "Show generated images to the chat model",
            ),
            Flag(
                "show_generated_video_to_model",
                "Show generated video frames to the chat model",
            ),
            Heading("Runtime builds"),
            Choice("llama_release_channel", "llama.cpp", CHANNELS),
            Choice("whisper_release_channel", "whisper.cpp", CHANNELS),
            Choice("sdcpp_release_channel", "stable-diffusion.cpp", CHANNELS),
            Input("build_jobs", "Parallel build jobs", Integer(1, 65535)),
            Hint("Loading and hardware changes take effect the next time you load a model."),
        ],
        Chat => &[Model("default_chat_model", "Default chat and agent model")],
        Agent => &[
            Choice(
                "default_runtime_id",
                "New agent sessions",
                &[("simple", "Simple"), ("powerful", "Powerful")],
            ),
            Hint(
                "Powerful sessions can run commands and change files. Only enable tools you trust.",
            ),
            Heading("Power tools"),
            PowerTools,
        ],
        Computer => &[
            Input(
                "action_settle_delay_ms",
                "Wait after each action (ms)",
                Integer(0, 10000),
            ),
            Input(
                "max_screenshots_kept",
                "Recent screenshots in context",
                Integer(1, 20),
            ),
        ],
        Voice => &[
            Heading("Default model and persona"),
            Flag("voice_enabled", "Enable realtime voice mode"),
            Model("default_voice_model", "Default voice model"),
            Multiline("default_voice_persona", "Default voice persona"),
            Hint(
                "Leave the persona blank to use the app default. Voice mode uses the selected default model unless you choose another in Voice setup.",
            ),
            Heading("Transcription"),
            Model("whisper_model", "Default whisper.cpp transcription model"),
            Model("streaming_asr_model", "Default streaming ASR model"),
            Hint(
                "Dictation and voice prompts try whisper.cpp first and fall back to Streaming ASR when a streaming model or worker is configured.",
            ),
        ],
        Advanced => &[
            Heading("Experimental features"),
            Flag("voice_enabled", "Enable realtime voice mode"),
            Hint(
                "Enables Voice mode in the workspace bar, Fish Realtime1-Mini via vLLM-Omni with native tool calling, and voice model recommendations.",
            ),
        ],
        Generate => &[
            Model("default_image_gen_model", "Default image model"),
            Model("default_video_gen_model", "Default video model"),
            Flag(
                "show_generated_images_to_model",
                "Show generated images to the chat model",
            ),
            Flag(
                "show_generated_video_to_model",
                "Show generated video frames to the chat model",
            ),
            Input(
                "generation_timeout_secs",
                "Timeout in seconds  ·  0 for auto",
                Integer(0, 86400),
            ),
        ],
        Web => &[
            Choice(
                "web_search_provider",
                "Search provider",
                &[
                    ("duckduckgo", "DuckDuckGo (no key)"),
                    ("brave", "Brave Search API"),
                ],
            ),
            Input("brave_api_key", "Brave API key", Password),
            Choice(
                "web_safesearch",
                "SafeSearch",
                &[
                    ("strict", "Strict"),
                    ("moderate", "Moderate"),
                    ("off", "Off"),
                ],
            ),
            Input("web_search_region", "Region", Text("For example, us-en")),
        ],
        Remote => &[
            Input("id", "Connection ID", Required("Unique ID for model names")),
            Input("label", "Name", Required("Server name")),
            Input("base_url", "Server URL", Required("https://example.com/v1")),
            Input("api_key", "API key", Password),
            Flag("llama_cpp_compatible", "Supports llama.cpp endpoints"),
            Flag("enabled", "Include models in the library"),
        ],
        Mcp => &[
            Input("id", "Server ID", Required("Unique ID")),
            Input("name", "Name", Required("Server name")),
            Input("command", "Command", Required("Executable on this host")),
            Input("args", "Arguments", Arguments),
            Flag("enabled", "Start the server and discover tools when saved"),
            Hint(
                "Enabled servers run commands on the selected host. Check the executable and arguments before saving.",
            ),
        ],
        Automations => &[
            Flag("enabled", "Allow automatic background work"),
            Flag("persistent_agent_enabled", "Enable persistent Zots"),
            Model("dream_model", "Dreaming model"),
            Input("notify_webhook_url", "Notification webhook", Password),
            Hint("Unattended Zot updates will be sent to this URL. Use a trusted endpoint."),
            Hint(
                "For Pushover, enter https://api.pushover.net/1/messages.json#APP_TOKEN:USER_KEY. The daemon sends updates even when this app is closed.",
            ),
            Heading("When to run"),
            Input("timezone", "Time zone name", Required("America/Denver")),
            Input(
                "utc_offset_minutes",
                "UTC offset (minutes)",
                Integer(-840, 840),
            ),
            Input("window_start_hour", "Start hour (0–23)", Optional(0, 23)),
            Input("window_end_hour", "End hour (0–23)", Optional(0, 23)),
            Flag("idle_only", "Only while idle"),
            Flag("require_ac_power", "Require AC power"),
            Heading("Resource limits"),
            Input(
                "min_free_memory_mb",
                "Minimum free memory (MiB)",
                Optional(0, LIMIT),
            ),
            Input(
                "max_background_memory_mb",
                "Maximum model size (MiB)",
                Optional(1, LIMIT),
            ),
            Input(
                "max_cpu_load_percent",
                "Maximum CPU load (%)",
                Optional(1, 100),
            ),
            Choice(
                "model_selection_policy",
                "Model selection",
                &[
                    ("configured_only", "Configured"),
                    ("prefer_loaded", "Prefer loaded"),
                    ("auto_fit_fallback", "Auto fit"),
                ],
            ),
            Model("fallback_model", "Fallback model"),
            Input("max_concurrent_runs", "Concurrent runs", Integer(1, 4)),
            Input("max_run_seconds", "Seconds per run", Integer(15, 3600)),
            Input("max_daily_runs", "Runs per day", Integer(1, 500)),
            Input("max_daily_tokens", "Tokens per day", Optional(1, i64::MAX)),
        ],
    }
}


/// Optional schema help metadata for settings fields. Pages can render this
/// under an input without changing the persisted host schema.
pub fn help(key: &str) -> Option<&'static str> {
    match key {
        "gpu_layers" => Some("Number of model layers offloaded to the GPU. Use −1 for automatic selection."),
        "context_size" => Some("Maximum prompt context in tokens. Larger contexts need more memory."),
        "temperature" => Some("Sampling randomness from 0 (deterministic) to 2 (creative)."),
        "top_p" => Some("Nucleus sampling cutoff from 0 to 1."),
        "threads" => Some("CPU worker threads. Blank uses the host default."),
        "flash_attention" => Some("Use flash attention when the engine supports it."),
        "jinja" => Some("Use the model's Jinja chat template; required for tool calling in llama.cpp."),
        "batch_size" => Some("Prompt batch size processed per step (32–8192)."),
        "max_tokens" => Some("Maximum tokens generated in one response. Blank uses the model default."),
        "reasoning_budget_tokens" => Some("Thinking token budget when reasoning mode is set to budget."),
        "max_tool_rounds" => Some("Most tool-call rounds one reply may take before it must answer."),
        "generation_memory_headroom_mb" => Some("Free memory reserve kept while generating (MiB)."),
        "build_jobs" => Some("Parallel compile jobs for source builds (1–65535)."),
        "llama_release_channel" => Some("Stable uses the latest tagged release; Nightly tracks the latest nightly prebuilt."),
        "whisper_release_channel" => Some("Stable uses the latest tagged release; Nightly tracks the latest nightly prebuilt."),
        "sdcpp_release_channel" => Some("Stable uses the latest tagged release; Nightly tracks nightly prebuilts."),
        "server_port" => Some("TCP port for the local OpenAI-compatible server (1–65535)."),
        "timezone" => Some("IANA timezone used for schedules and notifications."),
        "action_settle_delay_ms" => Some("Milliseconds to wait after each computer action (0–10000)."),
        "max_screenshots_kept" => Some("Recent screenshots retained in the computer-use context (1–20)."),
        "generation_timeout_secs" => Some("Image and video generation timeout in seconds. 0 selects an automatic timeout."),
        _ => None,
    }
}
