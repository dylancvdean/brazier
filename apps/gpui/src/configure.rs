use super::*;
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
        "personaplex" => (
            "voice",
            "quantization",
            "",
            "persona_text voice_id voice_prompt_path",
        ),
        "vllm-omni" | "fish-mlx" => ("voice", "", "", "persona_text"),
        "whisper" | "streaming-asr" => (
            "transcription",
            "beam_size best_of temperature max_context max_len threads lookahead word_threshold entropy_threshold logprob_threshold no_speech_threshold",
            "translate split_on_word no_fallback suppress_nst flash_attention",
            "language initial_prompt",
        ),
        "sdcpp-image" | "sdcpp-video" => (
            if model.starts_with("sdcpp-video:") {
                "video"
            } else {
                "image"
            },
            "width height steps cfg_scale guidance img_cfg_scale seed batch_count strength clip_skip eta slg_scale skip_layer_start skip_layer_end flow_shift threads max_vram video_frames fps",
            "vae_tiling vae_on_cpu clip_on_cpu diffusion_fa auto_fit stream_layers offload_to_cpu",
            "sampling_method schedule skip_layers params_backend rng negative_prompt",
        ),
        _ => (
            "text",
            "gpu_memory_gib ram_memory_gib context_size max_tokens temperature top_k top_p min_p typical_p repeat_penalty repeat_last_n presence_penalty frequency_penalty seed reasoning_budget_tokens threads gpu_layers batch_size ubatch_size max_subagents main_gpu n_cpu_moe cache_reuse defrag_threshold rope_freq_base rope_freq_scale yarn_orig_ctx mtp_draft_tokens dry_multiplier dry_base dry_allowed_length mirostat mirostat_tau mirostat_eta",
            "ssd_streaming enable_reasoning flash_attention parallel_subagents mtp mlock no_mmap jinja",
            "system_prompt subagent_model kv_cache_type_k kv_cache_type_v rope_scaling tensor_split split_mode speculative_draft_model speculative_draft_type",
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

#[derive(Default)]
pub struct Editor {
    fields: Vec<Field>,
    pub(crate) original: Value,
    explicit_empty: std::collections::HashSet<&'static str>,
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
        for (keys, ty) in [(numbers, Number), (flags, Flag), (strings, Text)] {
            for key in keys.split_whitespace() {
                let value = &original[key];
                let input = cx.new(|cx| {
                    InputState::new(window, cx).placeholder(match ty {
                        Flag => "true / false",
                        _ => "Inherit",
                    })
                });
                if !value.is_null() {
                    let display = value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string());
                    input.update(cx, |v, cx| v.set_value(display, window, cx));
                }
                fields.push((key, ty, input));
            }
        }
        Self {
            fields,
            original,
            explicit_empty: Default::default(),
        }
    }
    pub(crate) fn field_value(&self, key: &str, cx: &App) -> Option<String> {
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
        if let Some((_, _, input)) = self.fields.iter().find(|(field, _, _)| *field == key) {
            let value = value.to_owned();
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }
    pub(crate) fn collect(&self, cx: &App) -> Result<Value> {
        let mut value = self.original.clone();
        for (key, ty, input) in &self.fields {
            let raw = input.read(cx).value().to_string();
            if raw.is_empty() && self.explicit_empty.contains(key) {
                value[*key] = json!("");
                continue;
            }
            if matches!(ty, Text) && self.original[*key].as_str() == Some(raw.as_str()) {
                continue;
            }
            value[*key] = convert(&raw, *ty).with_context(|| key.to_string())?;
        }
        Ok(value)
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
    pub fn profile_panel(
        &self,
        mut body: Stateful<Div>,
        id: &str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let editor = &self.editor;
        let model = id.to_owned();
        body = body
            .child(id.to_owned())
            .child("Settings apply whenever this model is used on the selected host. Clear a field to inherit its default. Launch changes can restart the runtime.")
            .child(
                row()
                    .gap_2()
                    .child(task("back", "Models", Command::Visit(Page::Models), cx))
                    .child(control("save-profile", "Save changes", true, cx).on_click(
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
        body.children(editor.rows(208., self.busy, cx))
    }
}

fn placement_gb(bytes: &Value) -> String {
    bytes
        .as_u64()
        .map(|bytes| format!("{:.1}", bytes as f64 / 1_000_000_000.))
        .unwrap_or_else(|| "—".to_owned())
}

fn profile_field_label(key: &str) -> String {
    match key {
        "gpu_memory_gib" => "GPU budget (GiB)".to_owned(),
        "ram_memory_gib" => "RAM budget (GiB)".to_owned(),
        "ssd_streaming" => "SSD streaming".to_owned(),
        _ => key.replace('_', " "),
    }
}

impl Editor {
    pub(crate) fn rows(&self, label_width: f32, disabled: bool, cx: &Context<Desktop>) -> Vec<Div> {
        let mut rows = Vec::new();
        for (fi, (key, ty, input)) in self.fields.iter().enumerate() {
            let label = profile_field_label(key);
            let field_widget: Div = if matches!(ty, Flag) {
                let current = input.read(cx).value().trim().to_owned();
                let mut btns = row().gap_2();
                for (oi, (opt_label, opt_val)) in
                    [("Inherit", ""), ("On", "true"), ("Off", "false")]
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
                    .child(crate::ember::field(input, cx).disabled(disabled))
            };
            rows.push(
                row()
                    .gap_2()
                    .flex_shrink_0()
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
        let (_, numbers, flags, _) = schema("gguf:test");
        assert!(numbers.starts_with("gpu_memory_gib ram_memory_gib "));
        assert!(flags.starts_with("ssd_streaming "));
        assert_eq!(profile_field_label("gpu_memory_gib"), "GPU budget (GiB)");
        assert_eq!(profile_field_label("ram_memory_gib"), "RAM budget (GiB)");
        assert_eq!(profile_field_label("ssd_streaming"), "SSD streaming");
    }
}
