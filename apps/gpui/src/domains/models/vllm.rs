use super::*;
use crate::ember::space;
use crate::settings::Section;
use crate::workspace::preferences::Change;
use anyhow::{Context as _, Result, ensure};
use gpui_kit::component::switch::Switch;
use serde_json::json;

const KEYS: [(&str, &str); 6] = [
    ("repository", "Hugging Face repository"),
    ("revision", "Revision"),
    ("context_size", "Context length"),
    ("gpu_memory_utilization", "GPU memory fraction (0.1–1.0)"),
    ("tensor_parallel_size", "Tensor parallel GPUs"),
    ("extra_args", "Additional arguments (shell quoting)"),
];
const PRECISIONS: &[&str] = &["auto", "bfloat16", "float16", "float32"];
const FLAGS: [(&str, &str); 2] = [
    ("prefix_caching", "Prefix caching"),
    (
        "trust_remote_code",
        "Trust remote code from this repository",
    ),
];

pub(crate) struct Editor {
    repository: Option<String>,
    original: Value,
    preset: Value,
    inputs: [Entity<InputState>; KEYS.len()],
}

impl Editor {
    fn new(
        original: Value,
        preset: Option<Value>,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let repository = preset.as_ref().map(|v| text(&v["repository"]));
        let preset = preset.unwrap_or_else(
            || json!({"dtype":null,"prefix_caching":true,"trust_remote_code":false}),
        );
        let inputs = std::array::from_fn(|i| {
            let (key, label) = KEYS[i];
            let initial = match &preset[key] {
                Value::Array(tokens) => {
                    shlex::try_join(tokens.iter().filter_map(Value::as_str)).unwrap_or_default()
                }
                Value::Number(n) => n.to_string(),
                v => text(v),
            };
            let input = cx.new(|cx| InputState::new(w, cx).placeholder(label));
            input.update(cx, |input, cx| input.set_value(initial, w, cx));
            input
        });
        Self {
            repository,
            original,
            preset,
            inputs,
        }
    }

    fn patch(&self, cx: &App) -> Result<Value> {
        let values = self
            .inputs
            .each_ref()
            .map(|input| input.read(cx).value().to_string());
        let draft = parse_model(values.each_ref().map(|v| v.trim()), self.preset.clone())?;
        let mut models = entries(&self.original["vllm_models"]).to_vec();
        if let Some(id) = self.repository.as_ref() {
            let model = models
                .iter_mut()
                .find(|m| m["repository"] == id.as_str())
                .context("Model no longer exists; refresh before saving.")?;
            *model = draft;
        } else {
            ensure!(
                !models
                    .iter()
                    .any(|m| m["repository"] == draft["repository"]),
                "This repository is already configured."
            );
            models.push(draft);
        }
        Ok(json!({"vllm_models":models}))
    }
}

fn parse_model(
    [repository, revision, context, memory, parallel, extra]: [&str; KEYS.len()],
    mut draft: Value,
) -> Result<Value> {
    let (owner, repo) = repository
        .split_once('/')
        .context("Enter a Hugging Face repository as org/model.")?;
    crate::workspace::segment(owner)?;
    crate::workspace::segment(repo)?;
    let integer = |s: &str, min: u32, field: &str| -> Result<Option<u32>> {
        if s.is_empty() {
            return Ok(None);
        }
        let n: u32 = s
            .parse()
            .with_context(|| format!("{field} must be a whole number."))?;
        ensure!(n >= min, "{field} must be at least {min}.");
        Ok(Some(n))
    };
    let memory = if memory.is_empty() {
        None
    } else {
        let n: f32 = memory
            .parse()
            .context("Enter a GPU memory fraction between 0.1 and 1.0.")?;
        ensure!(
            (0.1..=1.0).contains(&n),
            "Enter a GPU memory fraction between 0.1 and 1.0."
        );
        Some(n)
    };
    draft["repository"] = json!(repository);
    draft["revision"] = json!((!revision.is_empty()).then_some(revision));
    draft["context_size"] = json!(integer(context, 512, "Context length")?);
    draft["gpu_memory_utilization"] = json!(memory);
    draft["tensor_parallel_size"] = json!(integer(parallel, 1, "Tensor parallel GPUs")?);
    draft["extra_args"] =
        json!(shlex::split(extra).context("Close the quote in additional arguments.")?);
    Ok(draft)
}

fn save(original: Value, patch: Value) -> A {
    A::ModelManage(requests::Edit::Settings(
        Page::Runtimes,
        Change::Settings(Section::Engine, original, patch),
    ))
}

impl Desktop {
    pub(super) fn vllm_card(&self, cx: &Context<Self>) -> Div {
        let settings = &self.panel["runtime_settings"];
        let mut card = section_card(cx)
            .child(heading("vLLM served models"))
            .child(caption("Each repository keeps its own launch options. Changing the active model can restart vLLM.", cx));
        if !settings.is_object() {
            return card.child(caption("Runtime settings are unavailable.", cx));
        }
        if let Some(editor) = &self.manage.vllm_editor {
            if editor.original["vllm_models"] != settings["vllm_models"]
                || editor.original["vllm_model"] != settings["vllm_model"]
            {
                return card.child(
                    control("close-vllm", "Back to served models", false, cx).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.manage.vllm_editor = None;
                            cx.notify();
                        }),
                    ),
                );
            }
            for (i, (_, label)) in KEYS.iter().enumerate() {
                card = card.child(caption(*label, cx)).child(
                    Input::new(&editor.inputs[i])
                        .aria_label(*label)
                        .disabled(self.busy || (i == 0 && editor.repository.is_some())),
                );
            }
            let mut choices = row().gap(px(space::SM)).flex_wrap();
            for (i, precision) in PRECISIONS.iter().copied().enumerate() {
                let selected = if i == 0 {
                    editor.preset["dtype"].is_null() || editor.preset["dtype"] == precision
                } else {
                    editor.preset["dtype"] == precision
                };
                choices = choices.child(
                    ember::choice_button(("vllm-dtype", i), precision, selected, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(editor) = &mut v.manage.vllm_editor {
                                editor.preset["dtype"] = json!(precision);
                            }
                            cx.notify();
                        })),
                );
            }
            card = card.child(caption("Precision", cx)).child(choices);
            for (key, label) in FLAGS {
                card = card.child(
                    Switch::new(key)
                        .label(label)
                        .checked(editor.preset[key] == true)
                        .disabled(self.busy)
                        .on_change(cx.listener(move |v, on, _, cx| {
                            if let Some(editor) = &mut v.manage.vllm_editor {
                                editor.preset[key] = json!(*on);
                            }
                            cx.notify();
                        })),
                );
            }
            return card
                .child(caption(
                    "Only trust code from a repository you have reviewed. It runs on this host.",
                    cx,
                ))
                .child(
                    row()
                        .gap(px(space::SM))
                        .child(
                            control("cancel-vllm", "Cancel", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.manage.vllm_editor = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            control("save-vllm", "Save Launch Options", true, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(editor) = &v.manage.vllm_editor {
                                        match editor.patch(cx) {
                                            Ok(patch) => v.start(Job::Work(save(
                                                editor.original.clone(),
                                                patch,
                                            ))),
                                            Err(error) => v.notice = error.to_string(),
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                );
        }
        let models = entries(&settings["vllm_models"]);
        for (i, model) in models.iter().enumerate() {
            let id = text(&model["repository"]);
            let active = settings["vllm_model"] == id;
            let mut remaining = models.to_vec();
            remaining.remove(i);
            let mut remove = json!({"vllm_models":remaining});
            if active {
                remove["vllm_model"] = Value::Null;
            }
            let original = settings.clone();
            let preset = model.clone();
            card = card.child(
                row()
                    .gap(px(space::SM))
                    .flex_wrap()
                    .child(div().flex_1().child(if active {
                        format!("{id} · Active")
                    } else {
                        id.clone()
                    }))
                    .child(
                        control(("edit-vllm", i), "Edit…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.manage.vllm_editor = Some(Editor::new(
                                    original.clone(),
                                    Some(preset.clone()),
                                    w,
                                    cx,
                                ));
                                cx.notify();
                            })),
                    )
                    .child(
                        task(
                            ("activate-vllm", i),
                            "Make Active",
                            save(settings.clone(), json!({"vllm_model":id})),
                            cx,
                        )
                        .disabled(self.busy || active),
                    )
                    .child(
                        task(
                            ("remove-vllm", i),
                            "Remove",
                            save(settings.clone(), remove),
                            cx,
                        )
                        .disabled(self.busy),
                    ),
            );
        }
        let original = settings.clone();
        card.child(
            control("add-vllm", "Add Repository…", true, cx)
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.manage.vllm_editor = Some(Editor::new(original.clone(), None, w, cx));
                    cx.notify();
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Value, json, parse_model};

    #[test]
    fn launch_arguments_and_optional_numbers_round_trip() {
        let model = parse_model(
            [
                "org/model",
                "refs/pr/5",
                "4096",
                "0.85",
                "",
                "--flag 'two words'",
            ],
            json!({"prefix_caching":true,"trust_remote_code":false}),
        )
        .unwrap();
        assert_eq!(model["context_size"], 4096);
        assert_eq!(model["tensor_parallel_size"], Value::Null);
        assert_eq!(model["extra_args"], json!(["--flag", "two words"]));
        assert!(parse_model(["bad", "", "", "", "", ""], json!({})).is_err());
        assert!(parse_model(["org/model", "", "", "NaN", "", ""], json!({})).is_err());
    }
}
