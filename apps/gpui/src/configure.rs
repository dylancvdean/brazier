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
        "personaplex" | "vllm-omni" | "fish-mlx" => (
            "voice",
            "quantization",
            "",
            "persona_text voice_id voice_prompt_path extra_args",
        ),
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
            "system_prompt subagent_model stop",
        ),
        "mlx" | "mlx-vlm" => (
            "text",
            "gpu_memory_gib ram_memory_gib context_size max_tokens temperature top_k top_p min_p typical_p repeat_penalty repeat_last_n presence_penalty frequency_penalty seed reasoning_budget_tokens threads max_subagents",
            "ssd_streaming enable_reasoning capability_vision capability_reasoning capability_tools capability_computer_use",
            "system_prompt subagent_model stop extra_args",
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
            "system_prompt subagent_model kv_cache_type_k kv_cache_type_v rope_scaling tensor_split split_mode speculative_draft_model speculative_draft_type stop chat_template extra_args",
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
        .unwrap_or_else(|| value.to_string())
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
        "quantization" => &["4", "8", "16"],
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

#[derive(Default)]
pub struct Editor {
    fields: Vec<Field>,
    areas: std::collections::HashMap<&'static str, Entity<TextareaState>>,
    order: Vec<(&'static str, bool)>,
    pub(crate) original: Value,
    explicit_empty: std::collections::HashSet<&'static str>,
    pub(crate) loras: Vec<Value>,
    pub(crate) control_nets: Vec<Value>,
    pub(crate) model_options: Vec<(String, String)>,
    bundled_chat_template: Option<String>,
}
impl Editor {
    pub fn open(id: &str, profile: &Value, window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let (kind, numbers, flags, strings) = schema(id);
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
                let multiline = matches!(
                    key,
                    "system_prompt"
                        | "negative_prompt"
                        | "initial_prompt"
                        | "persona_text"
                        | "chat_template"
                );
                if multiline {
                    let area = cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .rows(if key == "chat_template" { 10 } else { 3 })
                            .placeholder("Inherit")
                    });
                    if !value.is_null() {
                        let display = field_display(key, value);
                        area.update(cx, |v, cx| v.set_value(display, window, cx));
                    }
                    areas.insert(key, area);
                    order.push((key, true));
                    continue;
                }
                let input = cx.new(|cx| {
                    InputState::new(window, cx).placeholder(match ty {
                        Flag => "Default",
                        _ => "Inherit",
                    })
                });
                if !value.is_null() {
                    let display = field_display(key, value);
                    input.update(cx, |v, cx| v.set_value(display, window, cx));
                }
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
            original,
            explicit_empty: Default::default(),
            loras,
            control_nets,
            model_options: Vec::new(),
            bundled_chat_template: None,
        }
    }

    pub(crate) fn set_bundled_chat_template(
        &mut self,
        template: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.bundled_chat_template = template.map(str::to_owned);
        if self.original["chat_template"].is_null()
            && let Some(template) = template
            && let Some(area) = self.areas.get("chat_template")
        {
            area.update(cx, |state, cx| state.set_value(template, window, cx));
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
        self.model_options
            .sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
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
            let parsed = convert(&raw, ty).with_context(|| key.to_string())?;
            if parsed != self.original[key] {
                value[key] = parsed;
            } else if let Some(object) = value.as_object_mut() {
                if self.original.get(key).is_none() {
                    object.remove(key);
                }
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

pub(crate) fn strip_capability_overrides(profile: &mut Value) {
    if let Some(object) = profile.as_object_mut() {
        for key in CAPABILITY_KEYS {
            object.remove(key);
        }
    }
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
    let all = load_capability_overrides();
    let patch = &all[scope][model_id];
    if !patch.is_object() {
        return profile.clone();
    }
    let mut merged = if profile.is_object() {
        profile.clone()
    } else {
        json!({"kind":"text"})
    };
    for key in CAPABILITY_KEYS {
        if !patch[key].is_null() && merged[key].is_null() {
            merged[key] = patch[key].clone();
        }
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
    ("personaplex", "NVIDIA/personaplex", "main"),
    ("personaplex-mlx", "mu-hashmi/personaplex-mlx", "main"),
    ("streaming-asr", "huggingface/transformers", "bundled"),
    ("whisperkit", "argmaxinc/argmax-oss-swift", "main"),
];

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
        build.choose(0, window, cx);
        for input in [&build.repo, &build.revision] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        build
    }
    fn choose(&mut self, i: usize, window: &mut Window, cx: &mut Context<Desktop>) {
        self.engine = i;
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

    fn plan(&self, cx: &App) -> Result<Value> {
        let mut plan = self.source(cx);
        let url = reqwest::Url::parse(plan["repository"].as_str().unwrap_or_default())?;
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
        let jobs = self.jobs.read(cx).value();
        let jobs = jobs.trim();
        let jobs = if jobs.is_empty() {
            None
        } else {
            Some(
                jobs.parse::<std::num::NonZeroU16>()
                    .context("Use a positive job count")?,
            )
        };
        let name = self.name.read(cx).value();
        let name = name.trim();
        plan["name"] = json!((!name.is_empty()).then_some(name));
        plan["jobs"] = json!(jobs);
        Ok(plan)
    }
}

impl Desktop {
    fn choose_voice_clip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let _ = this.update_in(cx, |view, window, cx| {
                    view.editor.set_field_value(
                        "voice_prompt_path",
                        &path.display().to_string(),
                        window,
                        cx,
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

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
        let dirty = editor
            .collect(cx)
            .ok()
            .is_some_and(|profile| profile != editor.original);
        body = body
            .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(type_scale::TITLE)).child(model_name(id)))
            .child(caption(format!("{id} · {kind_blurb}"), cx))
            .child(hint(
                "Settings apply whenever this model is used on the selected host. Clear a field to inherit its default. Launch changes can restart the runtime.",
                cx,
            ))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(task("back", "Models", Command::Visit(Page::Models), cx))
                    .child(control("save-profile", "Save changes", true, cx)
                        .disabled(self.busy || !dirty)
                        .on_click(
                        cx.listener(move |v, _, _, cx| {
                            match v.editor.collect(cx) {
                                Ok(profile) => v.start(Job::Work(Command::Profile(
                                    model.clone(),
                                    profile,
                                    v.editor.original.clone(),
                                ))),
                                Err(error) => v.status = format!("{error:#}"),
                            }
                            cx.notify()
                        }),
                    ))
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
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Page::Profile(id) = &v.page {
                                if v.confirm_delete {
                                    v.start(Job::Work(Command::Profile(
                                        id.clone(),
                                        Value::Null,
                                        v.editor.original.clone(),
                                    )))
                                } else {
                                    v.confirm_delete = true;
                                }
                                cx.notify()
                            }
                        })),
                    ),
            );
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
            let draft_options = &self.panel["draft_options"];
            let draft_model = self
                .editor
                .field_value("speculative_draft_model", cx)
                .unwrap_or_default();
            let auto_label = draft_options["auto"]["label"]
                .as_str()
                .filter(|label| !label.is_empty())
                .map(|label| format!("Auto · {label}"))
                .unwrap_or_else(|| "Auto · no draft installed".to_owned());
            let mut model_choices = row()
                .gap_2()
                .flex_wrap()
                .child(
                    crate::ember::choice_button(
                        "draft-model-auto",
                        auto_label,
                        draft_model.is_empty(),
                        cx,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.editor
                            .set_field_value("speculative_draft_model", "", window, cx);
                        cx.notify();
                    })),
                )
                .child(
                    crate::ember::choice_button(
                        "draft-model-none",
                        "None",
                        draft_model == "none",
                        cx,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.editor
                            .set_field_value("speculative_draft_model", "none", window, cx);
                        cx.notify();
                    })),
                );
            let options = draft_options["options"].as_array();
            let current_is_listed = options.is_some_and(|options| {
                options
                    .iter()
                    .any(|option| option["value"].as_str() == Some(draft_model.as_str()))
            });
            if let Some(options) = options {
                for (index, option) in options.iter().enumerate() {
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
                    let selected = draft_model == value;
                    let value = value.to_owned();
                    model_choices = model_choices.child(
                        crate::ember::choice_button(
                            ("draft-model-option", index),
                            label,
                            selected,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.editor.set_field_value(
                                    "speculative_draft_model",
                                    &value,
                                    window,
                                    cx,
                                );
                                cx.notify();
                            },
                        )),
                    );
                }
            }
            if !draft_model.is_empty() && draft_model != "none" && !current_is_listed {
                let custom_label = format!("Custom · {draft_model}");
                let custom_value = draft_model.clone();
                model_choices = model_choices.child(
                    crate::ember::choice_button("draft-model-custom", custom_label, true, cx)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.editor.set_field_value(
                                "speculative_draft_model",
                                &custom_value,
                                window,
                                cx,
                            );
                            cx.notify();
                        })),
                );
            }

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
            body = body.child(
                section_card(cx)
                    .child(heading("Draft model"))
                    .child(model_choices)
                    .child(caption("Draft type", cx))
                    .child(type_choices),
            );
        }
        if id.starts_with("personaplex:")
            || id.starts_with("vllm-omni:")
            || id.starts_with("fish-mlx:")
        {
            let local = self
                .queue_client
                .as_ref()
                .is_none_or(|client| client.api().is_local());
            let clip = editor
                .field_value("voice_prompt_path", cx)
                .unwrap_or_default();
            body = body.child(
                section_card(cx)
                    .child(heading("Reference voice clip"))
                    .child(caption(
                        if clip.is_empty() {
                            "No reference clip selected. A clip clones its voice and takes precedence over the built-in voice id.".to_owned()
                        } else {
                            format!("Reference clip: {clip}")
                        },
                        cx,
                    ))
                    .when(local, |card| {
                        card.child(
                            row()
                                .gap_2()
                                .child(control("choose-voice-clip", "Choose clip…", false, cx).on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.choose_voice_clip(window, cx);
                                    }),
                                ))
                                .when(!clip.is_empty(), |row| {
                                    row.child(
                                        control("clear-voice-clip", "Clear", false, cx).on_click(
                                            cx.listener(|view, _, window, cx| {
                                                view.editor.set_field_value(
                                                    "voice_prompt_path",
                                                    "",
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }),
                        )
                    })
                    .when(!local, |card| {
                        card.child(caption(
                            "Local file picking is unavailable on a remote host; enter a path on that host below.",
                            cx,
                        ))
                    }),
            );
        }
        body = body.children(editor.rows(208., self.busy, cx));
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
            let adapters: Vec<Value> = self.panel["adapters"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| self.manage.adapters.clone());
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
        "max_subagents" | "subagent_model" | "parallel_subagents" => "Agent",
        "system_prompt" | "chat_template" | "negative_prompt" | "initial_prompt"
        | "persona_text" | "voice_id" | "voice_prompt_path" => "Prompts and conditioning",
        "context_size" | "max_tokens" | "batch_size" | "ubatch_size" | "gpu_layers"
        | "gpu_memory_gib" | "ram_memory_gib" | "max_vram" | "threads" | "main_gpu"
        | "tensor_split" | "split_mode" | "kv_cache_type_k" | "kv_cache_type_v"
        | "rope_freq_base" | "rope_freq_scale" | "yarn_orig_ctx" | "rope_scaling"
        | "ssd_streaming" | "stream_layers" | "offload_to_cpu" | "vae_on_cpu" | "clip_on_cpu"
        | "auto_fit" | "n_cpu_moe" | "mlock" | "no_mmap" | "skip_layers" | "params_backend"
        | "vae_tiling" | "diffusion_fa" => "Memory and placement",
        "flash_attention"
        | "jinja"
        | "cache_reuse"
        | "defrag_threshold"
        | "mtp"
        | "mtp_draft_tokens"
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
        "Sampling and generation" => 0,
        "Repetition" => 1,
        "Reasoning" => 2,
        "Capabilities" => 3,
        "Agent" => 4,
        "Memory and placement" => 5,
        "Loading and speculative decoding" => 6,
        "Transcription" => 7,
        "Prompts and conditioning" => 8,
        "Engine options" => 9,
        _ => 10,
    }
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
        "kv_cache_type_k" => "KV cache · keys".to_owned(),
        "kv_cache_type_v" => "KV cache · values".to_owned(),
        "rope_scaling" => "RoPE scaling".to_owned(),
        "tensor_split" => "Tensor split".to_owned(),
        "split_mode" => "Split mode".to_owned(),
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
        "voice_id" => "Built-in voice".to_owned(),
        "voice_prompt_path" => "Reference clip".to_owned(),
        "quantization" => "Quantisation".to_owned(),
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
            let name = text(&adapter["name"]);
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
        rows.push(card);
        if allow_control_nets {
            let control_nets = compatible("controlnet");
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
                                            "Image: {}",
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
                let name = text(&adapter["name"]);
                card = card.child(
                    control(
                        ("controlnet-add", adapter_index),
                        format!("Add {name}"),
                        false,
                        cx,
                    )
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let enabled = view.editor.control_nets.is_empty();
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
            rows.push(card);
        }
        rows
    }

    pub(crate) fn rows(&self, label_width: f32, disabled: bool, cx: &Context<Desktop>) -> Vec<Div> {
        let mut rows = Vec::new();
        let mut current_group = "";
        for (fi, (key, is_area)) in self.order.iter().enumerate() {
            if matches!(*key, "speculative_draft_model" | "speculative_draft_type") {
                continue;
            }
            let group = profile_group(key);
            if group != current_group {
                current_group = group;
                rows.push(
                    div()
                        .mt_2()
                        .pt_3()
                        .w_full()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(crate::ember::section_label(group, cx)),
                );
            }
            let label = profile_field_label(key);
            let field_widget: Div = if *is_area {
                if let Some(area) = self.areas.get(key) {
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::ember::text_area(area, cx).disabled(disabled))
                } else {
                    continue;
                }
            } else {
                let Some((_, ty, input)) = self.fields.iter().find(|(field, _, _)| field == key)
                else {
                    continue;
                };
                if *key == "subagent_model" {
                    let current = input.read(cx).value().trim().to_owned();
                    let mut btns = row().gap_2().flex_wrap();
                    for (oi, (opt_label, opt_val)) in
                        std::iter::once(("This model".to_owned(), String::new()))
                            .chain(self.model_options.iter().cloned())
                            .enumerate()
                    {
                        let target = input.clone();
                        let value = opt_val.clone();
                        btns = btns.child(
                            control(
                                ("model-option", fi * 128 + oi),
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
                        control(("select-default", fi), "Default", current.is_empty(), cx)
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
                    for (oi, (opt_label, opt_val)) in
                        [("Default", ""), ("On", "true"), ("Off", "false")]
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
            rows.push(
                row()
                    .gap_2()
                    .flex_shrink_0()
                    .items_start()
                    .child(div().w(px(label_width)).child(label))
                    .child(field_widget),
            );
        }
        rows
    }
}

impl Desktop {
    pub fn build_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        body = body
            .child(task("back", "Runtimes", Command::Visit(Page::Runtimes), cx))
            .child(heading("Engine"));
        for (row_index, group) in ENGINES.chunks(3).enumerate() {
            let mut line = row().gap_1();
            for (j, (engine, _, _)) in group.iter().enumerate() {
                let i = row_index * 3 + j;
                line = line.child(
                    control(("engine", i), *engine, self.build.engine == i, cx).on_click(
                        cx.listener(move |v, _, w, cx| {
                            v.build.choose(i, w, cx);
                            cx.notify()
                        }),
                    ),
                );
            }
            body = body.child(line);
        }
        let mut targets = row().gap_1();
        for target in ["auto", "cpu", "cuda", "rocm", "metal", "vulkan", "sycl"] {
            targets = targets.child(
                control(target, target, self.build.target == target, cx).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.build.target = target;
                        cx.notify()
                    },
                )),
            );
        }
        let mut plan_card = section_card(cx)
            .child(heading("Build plan"))
            .child(caption(
                "Review the checkout and build steps before running source on this host.",
                cx,
            ))
            .child(
                control("preview-build", "Preview Plan", false, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        match v.build.plan(cx) {
                            Ok(plan) => v.start(Job::Work(Command::ModelManage(
                                crate::domains::models::requests::Edit::BuildPlan(plan),
                            ))),
                            Err(error) => v.status = error.to_string(),
                        }
                        cx.notify();
                    })),
            );
        if build_preview_is_current(&self.panel["request"], &self.build.source(cx)) {
            let plan = &self.panel;
            if let Some(warning) = plan["warning"].as_str() {
                plan_card = plan_card.child(notice(warning, cx));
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
                        .child(format!("{} {args}", text(&command["program"]))),
                );
            }
        }
        body.child(heading("Acceleration")).child(targets)
 .child(crate::ember::field(&self.build.repo, cx)).child(crate::ember::field(&self.build.revision, cx))
 .child(crate::ember::field(&self.build.jobs, cx)).child(crate::ember::field(&self.build.name, cx))
 .child(plan_card)
 .child(caption(format!("Build and activate on {}. Only build trusted source code. Track progress in Downloads.",self.host), cx))
 .child(control("compile","Build and activate",true,cx).on_click(cx.listener(|v,_,_,cx|{
 match v.build.plan(cx){Ok(plan)=>v.start(Job::Work(Command::Build(plan))),Err(e)=>v.status=format!("{e:#}")}
 cx.notify()
 })))
    }
}
#[cfg(test)]
mod tests {
    use super::{
        Flag, Number, Value, build_preview_is_current, convert, json, profile_field_label, schema,
    };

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
        for key in ["stop", "chat_template", "extra_args", "subagent_model"] {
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
        let mut profile = json!({"kind": "text", "capability_vision": true, "temperature": 0.5});
        assert_eq!(
            super::capability_patch(&profile),
            json!({"capability_vision": true})
        );
        super::strip_capability_overrides(&mut profile);
        assert_eq!(profile, json!({"kind": "text", "temperature": 0.5}));
    }
}
