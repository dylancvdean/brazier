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
            Heading("Hardware acceleration"),
            Targets,
            Input("gpu_layers", "GPU layers", Integer(-1, 999)),
            Input("threads", "CPU threads", Optional(1, 65535)),
            Choice(
                "flash_attention",
                "Flash attention",
                &[("auto", "Automatic"), ("on", "On"), ("off", "Off")],
            ),
            Flag("jinja", "Jinja templates"),
            Heading("Context and KV cache"),
            Input("context_size", "Context size", Integer(512, LIMIT)),
            Input("batch_size", "Batch size", Integer(32, 8192)),
            Choice("kv_cache_type_k", "Key cache", CACHE),
            Choice("kv_cache_type_v", "Value cache", CACHE),
            Heading("Response generation"),
            Input("temperature", "Temperature", Decimal(0., 2.)),
            Input("top_p", "Top P", Decimal(0., 1.)),
            Input("max_tokens", "Response token limit", Optional(1, LIMIT)),
            Heading("Reasoning and tools"),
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
                    ("auto", "Automatic"),
                    ("coresident", "Keep both loaded"),
                    ("exclusive", "Unload chat model"),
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
            Heading("Chat feedback"),
            Flag(
                "show_generated_images_to_model",
                "Show generated images to the chat model",
            ),
            Flag(
                "show_generated_video_to_model",
                "Show generated video frames to the chat model",
            ),
            Heading("Prompt cache"),
            Flag(
                "persist_prompt_cache",
                "Reuse prompts on disk for SSD-offloaded models",
            ),
            Hint(
                "Supported llama.cpp builds can save prompt tokens from saved chats and agents, including conversation text. Up to 4 GiB per user per cache directory. Incognito chats are excluded. Turning this off stops future use on reload and leaves existing files in place.",
            ),
            Heading("Runtime builds"),
            Choice("llama_release_channel", "llama.cpp", CHANNELS),
            Choice("whisper_release_channel", "whisper.cpp", CHANNELS),
            Choice("sdcpp_release_channel", "stable-diffusion.cpp", CHANNELS),
            Input("build_jobs", "Parallel build jobs", Integer(1, 65535)),
            Hint(
                "Changing launch settings restarts running llama.cpp, MLX or vLLM servers. Sampling changes take effect on the next message.",
            ),
        ],
        Chat => &[
            Heading("Model and prompt"),
            Model("default_chat_model", "Default chat and agent model"),
            Multiline("default_chat_prompt", "Default system prompt"),
            Hint(
                "A model’s own prompt takes precedence. Clear this field to omit the chat default.",
            ),
        ],
        Agent => &[
            Heading("New sessions"),
            Multiline("default_agent_prompt", "Default system prompt"),
            Hint(
                "Workspace prompts take precedence. Clearing this field restores the agent default.",
            ),
            Choice(
                "default_runtime_id",
                "New agent sessions",
                &[("light", "Light"), ("heavy", "Heavy")],
            ),
            Heading("Heavy agents"),
            Multiline("command_rules", "Command rules"),
            Multiline("hooks", "Hooks"),
            Heading("Power tools"),
            PowerTools,
        ],
        Computer => &[
            Heading("Action timing and context"),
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
            Heading("Transcription"),
            Model("whisper_model", "Whisper model"),
            Model("streaming_asr_model", "Streaming model"),
            Hint(
                "Used for dictation and audio files. Live voice conversations understand speech without them.",
            ),
        ],
        Advanced => &[
            Heading("Experimental features"),
            Flag("voice_enabled", "Enable realtime voice mode"),
        ],
        Generate => &[
            Heading("Generation defaults"),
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
                "Timeout (seconds)",
                Integer(0, 86400),
            ),
        ],
        Web => &[
            Heading("Search provider"),
            Choice(
                "web_search_provider",
                "Provider",
                &[
                    ("duckduckgo", "DuckDuckGo (no key)"),
                    ("brave", "Brave Search API"),
                ],
            ),
            Input("brave_api_key", "Brave API key", Password),
            Heading("Search results"),
            Choice(
                "web_safesearch",
                "SafeSearch",
                &[
                    ("strict", "Strict"),
                    ("moderate", "Moderate"),
                    ("off", "Off"),
                ],
            ),
            Input(
                "web_search_region",
                "Region",
                Text("For example, us-en, de-de or wt-wt"),
            ),
        ],
        Remote => &[
            Input("id", "Connection ID", Text("Auto from label or URL")),
            Input("label", "Label", Text("Defaults to the ID")),
            Input("base_url", "Server URL", Required("https://example.com/v1")),
            Input("api_key", "API key", Password),
            Flag("llama_cpp_compatible", "Supports llama.cpp endpoints"),
            Flag("enabled", "Include models in the library"),
        ],
        Skills => &[
            Input("id", "Name", Required("e.g. release-notes")),
            Input(
                "description",
                "When to use it",
                Required("What the skill does and which tasks call for it"),
            ),
            Multiline("instructions", "Instructions"),
        ],
        Mcp => &[
            Input("id", "Server ID", Required("Unique ID")),
            Input("name", "Name", Required("Server name")),
            Input("command", "Command", Text("Executable on this host")),
            Input("args", "Arguments", Arguments),
            Input(
                "url",
                "Or a remote server's address",
                Text("https://example.com/mcp"),
            ),
            Input("api_key", "Access token", Password),
            Flag("enabled", "Connect and discover tools when saved"),
            Hint(
                "Enter a command or an address. Commands run on the selected host, so check the executable and arguments before saving. If a remote server asks you to sign in, leave the token empty and use Sign In after saving.",
            ),
        ],
        Automations => &[
            Flag("enabled", "Allow automatic background work"),
            Flag("persistent_agent_enabled", "Enable persistent Zots"),
            Model("dream_model", "Dreaming model"),
            Input("notify_webhook_url", "Notification webhook", Password),
            Hint(
                "Zot updates are sent to this URL even when this app is closed, so use one you trust. ntfy topics work as they are. For Pushover, enter https://api.pushover.net/1/messages.json#APP_TOKEN:USER_KEY.",
            ),
            Heading("When to run"),
            Input(
                "window_start_hour",
                "Time window start hour (0–23)",
                Optional(0, 23),
            ),
            Input(
                "window_end_hour",
                "Time window end hour (0–23)",
                Optional(0, 23),
            ),
            Flag("idle_only", "Only while idle"),
            Flag("require_ac_power", "Require AC power"),
            Heading("Resource limits"),
            Input(
                "min_free_memory_mb",
                "Custom minimum free memory (MiB)",
                Optional(0, LIMIT),
            ),
            Input(
                "max_background_memory_mb",
                "Custom maximum model size (MiB)",
                Optional(1, LIMIT),
            ),
            Input(
                "max_cpu_load_percent",
                "Custom maximum CPU load (%)",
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
        "command_rules" => Some(
            "One per line: “allow cargo test” runs matching commands without asking, and “deny git push” refuses them. Rules match the first words of a command. Deny rules prevent accidents, but do not replace the sandbox.",
        ),
        "hooks" => Some(
            "One per line: “before bash: command”, “after edit: command” or “finish: command”. Hooks run on this host outside the sandbox, in the workspace, with details as JSON on standard input. A failing “before” hook stops the tool.",
        ),
        "target" => Some("Hardware target used when loading local models on this host."),
        "gpu_layers" => Some("Use −1 for automatic selection or 0 for CPU only."),
        "context_size" => {
            Some("Maximum prompt context in tokens. Larger contexts need more memory.")
        }
        "temperature" => Some("Sampling randomness from 0 (deterministic) to 2 (creative)."),
        "top_p" => Some("Nucleus sampling cutoff from 0 to 1."),
        "threads" => Some("CPU worker threads. Blank uses the host default."),
        "flash_attention" => Some(
            "Automatic uses flash attention only when the GPU supports it for the model. Forcing it on can slow some models down.",
        ),
        "jinja" => Some("Required for tool calls in llama.cpp."),
        "batch_size" => Some("Prompt batch size processed per step (32–8192)."),
        "max_tokens" => {
            Some("Maximum tokens generated in one response. Blank uses the model default.")
        }
        "reasoning_budget_tokens" => {
            Some("Thinking token budget when reasoning mode is set to budget.")
        }
        "max_tool_rounds" => {
            Some("Most tool-call rounds one reply may take before it must answer.")
        }
        "generation_memory_headroom_mb" => {
            Some("Memory left free for other apps while images or video are generated.")
        }
        "build_jobs" => Some("Parallel compile jobs for source builds (1–65535)."),
        "llama_release_channel" => Some(
            "Stable uses the latest tagged release; Nightly tracks the latest nightly prebuilt.",
        ),
        "whisper_release_channel" => Some(
            "Stable uses the latest tagged release; Nightly tracks the latest nightly prebuilt.",
        ),
        "sdcpp_release_channel" => {
            Some("Stable uses the latest tagged release; Nightly tracks nightly prebuilts.")
        }
        "server_port" => Some("TCP port for the local OpenAI-compatible server (1–65535)."),
        "timezone" => Some("IANA timezone used for schedules and notifications."),
        "action_settle_delay_ms" => Some("Choose a delay from 0 to 10,000 ms."),
        "max_screenshots_kept" => Some("Keep 1 to 20 screenshots per session context."),
        "generation_timeout_secs" => Some("Set to 0 for an automatic timeout."),
        "kv_cache_type_k" => Some("Quantization for the key cache. Lower precision saves memory."),
        "kv_cache_type_v" => {
            Some("Quantization for the value cache. Lower precision saves memory.")
        }
        "enable_reasoning" => Some("Let models that can think do so before answering."),
        "drop_reasoning_between_turns" => {
            Some("Saves context. The model no longer sees how it reached earlier answers.")
        }
        "jit_loading" => Some(
            "Load a model on demand when a request arrives instead of requiring a manual load.",
        ),
        "generation_memory_policy" => {
            Some("Automatic unloads the chat model only when the media model needs more memory.")
        }
        "reload_llm_after_generation" => {
            Some("Reload an evicted chat model after media generation finishes.")
        }
        "show_generated_images_to_model" => {
            Some("Send generated images back to a vision-capable chat model for feedback.")
        }
        "show_generated_video_to_model" => Some(
            "Sample generated video frames and send them back to the chat model. Uses more context.",
        ),
        "default_chat_model" => {
            Some("Model used for new chats, agents and background work unless overridden.")
        }
        "default_runtime_id" => Some(
            "Light uses core tools and delegation. Heavy adds Git and the tools enabled below.",
        ),
        "voice_enabled" => {
            Some("Adds Voice to the toolbar and voice models to the recommendations.")
        }
        "default_voice_model" => {
            Some("Voice model used when no model is selected in the Voice workspace.")
        }
        "default_voice_persona" => {
            Some("Persona prompt for realtime voice sessions. Blank uses the default.")
        }
        "whisper_model" => Some("Tried first. Runs on whisper.cpp."),
        "streaming_asr_model" => Some("Used when Whisper is unavailable."),
        "default_image_gen_model" => {
            Some("Model used for image generation unless selected in Generate.")
        }
        "default_video_gen_model" => {
            Some("Model used for video generation unless selected in Generate.")
        }
        "web_search_provider" => {
            Some("DuckDuckGo needs no key but may rate-limit. Brave requires an API key.")
        }
        "brave_api_key" => Some("Leave blank to keep the saved key."),
        "web_safesearch" => Some("Filter level applied to web search results."),
        "web_search_region" => Some("Search locale such as us-en, de-de or wt-wt for worldwide."),
        "id" => {
            Some("Unique lowercase identifier used in model IDs. Letters, digits, - and _ only.")
        }
        "label" => Some("Friendly name shown in lists. Defaults to the connection ID."),
        "base_url" => Some(
            "OpenAI-compatible base URL, for example http://127.0.0.1:8080/v1. HTTPS is recommended; plain HTTP sends credentials unencrypted.",
        ),
        "api_key" => Some("Optional bearer token. Leave blank when editing to keep the saved key."),
        "llama_cpp_compatible" => {
            Some("Send llama.cpp KV cache slot hints (cache_prompt and id_slot) with requests.")
        }
        "name" => Some("Display name for this integration."),
        "command" => Some("Executable to launch on the selected host."),
        "args" => Some(
            "Shell-quoted arguments passed to the command, for example -y \"path with spaces\".",
        ),
        "client_name" => {
            Some("Name for the new inference API key, 1 to 80 characters. Shown once when created.")
        }
        "notify_webhook_url" => Some("Where Zots send updates while you are away."),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, fields};
    use crate::settings::Section::{Remote, Server};

    #[test]
    fn remote_and_server_schema_require_only_the_expected_fields() {
        let remote = fields(Remote);
        let label = remote
            .iter()
            .find(|field| matches!(field, super::Field::Input("label", ..)))
            .expect("label field");
        assert!(matches!(label, super::Field::Input(_, _, Kind::Text(_))));
        let server = fields(Server);
        assert!(matches!(
            server[0],
            super::Field::Input("server_port", _, Kind::Integer(1, 65535))
        ));
        assert!(Kind::Integer(1, 65535).parse("Port", "0").is_err());
        assert!(Kind::Integer(1, 65535).parse("Port", "65536").is_err());
        assert!(Kind::Integer(1, 65535).parse("Port", "7614").is_ok());
    }
}
