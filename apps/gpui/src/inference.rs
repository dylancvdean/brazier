use super::*;
use crate::settings::{
    Form, Section,
    schema::{Field, Kind},
};
use crate::workspace::{PROFILES, get, preferences};
use gpui_kit::component::slider::{SliderEvent, SliderState, SliderValue};
use serde_json::json;

const FIELDS: &[Field] = &[
    Field::Input(
        "context_size",
        "Context length",
        Kind::Integer(1, u32::MAX as i64),
    ),
    Field::Input("temperature", "Temperature", Kind::Decimal(0., 2.)),
    Field::Input("top_p", "Top P", Kind::Decimal(0., 1.)),
    Field::Input(
        "max_tokens",
        "Max tokens",
        Kind::Optional(1, u32::MAX as i64),
    ),
    Field::Flag("enable_reasoning", "Enable reasoning"),
    Field::Input(
        "reasoning_budget_tokens",
        "Thinking budget",
        Kind::Optional(1, u32::MAX as i64),
    ),
    Field::Input(
        "max_tool_rounds",
        "Tool round limit",
        Kind::Optional(1, u32::MAX as i64),
    ),
    Field::Flag(
        "drop_reasoning_between_turns",
        "Omit previous reasoning from the context",
    ),
];

pub(crate) struct State {
    request: uuid::Uuid,
    pub(crate) model: String,
    pub(crate) from_model_picker: bool,
    source: Value,
    capabilities: Value,
    context_presets: Vec<u64>,
    context_slider: Option<Entity<SliderState>>,
    residency: Value,
    form: Option<Form>,
    profile: Option<configure::Editor>,
    advanced: bool,
    pub(crate) saving: bool,
    error: Option<String>,
}

fn inference_source(settings: &Value) -> Value {
    let settings = settings.as_object();
    Value::Object(
        FIELDS
            .iter()
            .filter_map(|field| {
                let (Field::Input(key, ..) | Field::Flag(key, _)) = *field else {
                    return None;
                };
                Some((key.to_owned(), settings?.get(key)?.clone()))
            })
            .collect(),
    )
}

fn changed_profile(editor: &configure::Editor, cx: &App) -> anyhow::Result<Option<Value>> {
    let mut profile = editor.collect(cx)?;
    let mut original = editor.original.clone();
    for value in [&mut profile, &mut original] {
        if let Some(fields) = value.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
    }
    Ok((profile != original).then_some(profile))
}

fn host_changes(form: &Form, source: &Value, cx: &App) -> anyhow::Result<Value> {
    let mut patch = form.patch(FIELDS, cx)?;
    let fields = patch.as_object_mut().unwrap();
    for key in ["temperature", "top_p"] {
        if let Some(value) = fields.get(key).and_then(Value::as_f64)
            && source[key]
                .as_f64()
                .is_some_and(|original| original as f32 == value as f32)
        {
            fields.remove(key);
        }
    }
    Ok(patch)
}

impl Desktop {
    pub(crate) fn open_inference(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_model_inference(self.picker_model().to_owned(), false, window, cx);
    }

    pub(crate) fn refresh_model_picker_profiles(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        self.model_picker_profiles_request = self.model_picker_profiles_request.wrapping_add(1);
        let request = self.model_picker_profiles_request;
        let host = api.generation;
        let task = self.runtime.spawn(async move { get(&api, PROFILES).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(mut settings)) = task.await {
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation == host && v.model_picker_profiles_request == request
                    {
                        v.model_picker_profiles = settings["models"].take();
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn open_model_inference(
        &mut self,
        model: String,
        from_model_picker: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.options.private || self.busy {
            return;
        }
        let request = uuid::Uuid::new_v4();
        let capabilities = self
            .models
            .iter()
            .find(|entry| entry["id"] == model)
            .map(|entry| entry["capabilities"].clone())
            .unwrap_or_default();
        let api = self.queue_client.as_ref().map(|client| client.api());
        let presets = model_context_presets(&model, &capabilities);
        self.inference = Some(State {
            request,
            model: model.clone(),
            from_model_picker,
            source: Value::Null,
            capabilities,
            context_presets: presets,
            context_slider: None,
            residency: Value::Null,
            form: None,
            profile: None,
            advanced: false,
            saving: false,
            error: api
                .is_none()
                .then(|| "Connect to a host to edit inference settings.".into()),
        });
        if self.picker.is_none() {
            self.picker_return = window.focused(cx);
        }
        self.picker = Some(Picker::Inference);
        self.overlay_focus.focus(window, cx);
        cx.notify();
        let Some(api) = api else { return };
        let host = api.generation;
        let handle = self.runtime.spawn(async move {
            let settings = get(&api, preferences::RUNTIME).await?;
            let profile = if model.is_empty() {
                Value::Null
            } else {
                get(&api, PROFILES).await?["models"][&model].take()
            };
            let residency = get(&api, "/api/v1/models/loaded").await.unwrap_or_default();
            let hardware = get(&api, "/api/v1/hardware").await.unwrap_or_default();
            let source = inference_source(&settings);
            anyhow::Ok((source, profile, residency, settings, hardware))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, move |v, w, cx| {
                if v.picker != Some(Picker::Inference) || v.connection_generation != host {
                    return;
                }
                let Some(state) = v
                    .inference
                    .as_mut()
                    .filter(|state| state.request == request)
                else {
                    return;
                };
                match result {
                    Ok((source, profile, residency, runtime_settings, hardware)) => {
                        let form = Form::new(FIELDS, &source, w, cx);
                        let selected = source["context_size"].as_u64().unwrap_or_default();
                        let index = state
                            .context_presets
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, preset)| preset.abs_diff(selected))
                            .map_or(0, |(i, _)| i);
                        let slider =
                            cx.new(|_| {
                                SliderState::new().min(0.)
                            .max(state.context_presets.len().saturating_sub(1).max(1) as f32)
                            .step(1.).default_value(index as f32)
                            });
                        cx.subscribe_in(&slider, w, move |v, _, event, w, cx| {
                            if let SliderEvent::Change(SliderValue::Single(index)) = event
                                && let Some(state) = v
                                    .inference
                                    .as_ref()
                                    .filter(|s| s.request == request && !s.saving)
                                && let Some(form) = &state.form
                                && let Some(value) = state.context_presets.get(*index as usize)
                            {
                                form.inputs["context_size"].update(cx, |input, cx| {
                                    input.set_value(value.to_string(), w, cx)
                                });
                                cx.notify();
                            }
                        })
                        .detach();
                        state.context_slider = Some(slider);
                        state.residency = residency;
                        for key in ["temperature", "top_p"] {
                            if let Some(value) = source[key].as_f64() {
                                form.inputs[key].update(cx, |input, cx| {
                                    input.set_value((value as f32).to_string(), w, cx);
                                });
                            }
                        }
                        let capabilities = state.capabilities.clone();
                        state.form = Some(form);
                        state.source = source;
                        if !state.model.is_empty() {
                            state.profile = Some(configure::Editor::open_with(
                                &state.model,
                                &profile,
                                &runtime_settings,
                                &hardware,
                                &capabilities,
                                w,
                                cx,
                            ));
                        }
                    }
                    Err(error) => state.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_inference(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        let Some(state) = self.inference.as_mut().filter(|state| !state.saving) else {
            return;
        };
        let Some(form) = &state.form else { return };
        let changes = (|| {
            Ok::<_, anyhow::Error>((
                host_changes(form, &state.source, cx)?,
                state
                    .profile
                    .as_ref()
                    .map(|profile| changed_profile(profile, cx))
                    .transpose()?
                    .flatten(),
            ))
        })();
        let (global, profile) = match changes {
            Ok(changes) => changes,
            Err(error) => {
                state.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let global_changed = !global.as_object().unwrap().is_empty();
        if !global_changed && profile.is_none() {
            return;
        }
        let request = state.request;
        let model = state.model.clone();
        let original = state
            .profile
            .as_ref()
            .map(|editor| editor.original.clone())
            .unwrap_or_default();
        let source = state.source.clone();
        let saved_profile = profile.clone();
        let host = api.generation;
        state.error = None;
        state.saving = true;
        let handle = self.runtime.spawn(async move {
            if global_changed
                && let Err(error) = preferences::save(
                    &api,
                    preferences::Change::Settings(Section::Engine, source, global.clone()),
                )
                .await
            {
                return (None, Err(error.context("Host defaults were not saved")));
            }
            let result = if let Some(profile) = profile {
                domains::models::requests::save_profile(&api, &model, &profile, &original)
                    .await
                    .map_err(|error| {
                        error.context(if global_changed {
                            "Host defaults saved; model profile was not saved"
                        } else {
                            "Model profile was not saved"
                        })
                    })
            } else {
                Ok(())
            };
            (global_changed.then_some(global), result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (saved, result) = handle
                .await
                .unwrap_or_else(|error| (None, Err(error.into())));
            let _ = this.update_in(cx, |v, window, cx| {
                if v.connection_generation != host {
                    return;
                }
                let Some(state) = v
                    .inference
                    .as_mut()
                    .filter(|state| state.request == request)
                else {
                    return;
                };
                state.saving = false;
                if let Some(Value::Object(saved)) = saved
                    && let Some(form) = &mut state.form
                {
                    form.acknowledge(&saved);
                    for (key, value) in saved {
                        state.source[key] = value;
                    }
                }
                match result {
                    Ok(()) if v.picker == Some(Picker::Inference) => {
                        if let Some(profile) = saved_profile {
                            v.model_picker_profiles_request =
                                v.model_picker_profiles_request.wrapping_add(1);
                            v.model_picker_profiles[&state.model] = profile;
                        }
                        v.notice = "Inference settings saved".into();
                        v.dismiss_picker(window, cx);
                    }
                    Ok(()) => {}
                    Err(error) => state.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn inference_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Some(state) = &self.inference else {
            return body;
        };
        if let Some(error) = &state.error {
            body = body.child(notice(error, cx));
        }
        let Some(form) = &state.form else {
            return body.when(state.error.is_none(), |d| {
                d.child(caption("Loading inference settings…", cx))
            });
        };
        let disabled = state.saving || self.busy;
        if state.from_model_picker {
            return body
                .child(heading(model_name(&state.model)))
                .child(caption(
                    "Inherit uses the host defaults. Overrides apply on the next model load.",
                    cx,
                ))
                .children(
                    state
                        .profile
                        .iter()
                        .flat_map(|profile| profile.rows(150., disabled, cx)),
                );
        }
        body = body
            .child(self.model_residency_card(
                &state.residency,
                Some(&state.model),
                state.saving,
                cx,
            ))
            .child(heading("Host defaults"))
            .child(caption(
                "Applies to Chat and Agent on this host, unless the model profile overrides it.",
                cx,
            ));
        let mut presets = row().gap_1().flex_wrap();
        for (index, (label, temp, top_p)) in [
            ("Coding", "0.15", "0.9"),
            ("Balanced", "0.7", "0.95"),
            ("Creative", "1", "0.98"),
            ("Greedy", "0", "1"),
        ]
        .into_iter()
        .enumerate()
        {
            let matches = |key, value: &str| {
                form.inputs[key].read(cx).value().parse::<f32>().ok() == value.parse::<f32>().ok()
            };
            presets = presets.child(
                choice_button(
                    ("inference-preset", index),
                    label,
                    matches("temperature", temp) && matches("top_p", top_p),
                    cx,
                )
                .disabled(disabled)
                .on_click(cx.listener(move |v, _, w, cx| {
                    if let Some(form) = v.inference.as_ref().and_then(|s| s.form.as_ref()) {
                        for (key, value) in [("temperature", temp), ("top_p", top_p)] {
                            form.inputs[key].update(cx, |input, cx| input.set_value(value, w, cx));
                        }
                        cx.notify();
                    }
                })),
            );
        }
        body = body.child(presets);
        let (reasoning, budget) = reasoning_support(&state.capabilities);
        for field in FIELDS {
            body = match *field {
                Field::Input("context_size", label, _) => {
                    let current = form.inputs["context_size"].read(cx).value();
                    let mut context = column()
                        .gap_1()
                        .flex_shrink_0()
                        .child(row().justify_between().child(label).child(current));
                    if let Some(slider) = &state.context_slider {
                        context = context.child(
                            crate::ember::slider(slider)
                                .accessibility_label(label)
                                .disabled(disabled || state.context_presets.len() == 1),
                        );
                    }
                    if let (Some(first), Some(last)) =
                        (state.context_presets.first(), state.context_presets.last())
                    {
                        context = context.child(
                            row()
                                .justify_between()
                                .child(caption(first.to_string(), cx))
                                .child(caption(last.to_string(), cx)),
                        );
                    }
                    body.child(context)
                }
                Field::Flag("enable_reasoning" | "drop_reasoning_between_turns", _)
                    if !reasoning =>
                {
                    body
                }
                Field::Input("reasoning_budget_tokens", _, _)
                    if !budget || form.draft["enable_reasoning"] != true =>
                {
                    body
                }
                Field::Input(key, label, _) => {
                    body.child(
                        row()
                            .gap_2()
                            .flex_shrink_0()
                            .child(div().w(px(150.)).child(label))
                            .child(div().flex_1().child(
                                crate::ember::field(&form.inputs[key], cx).disabled(disabled),
                            )),
                    )
                }
                Field::Flag(key, label) => body.child(
                    crate::ember::toggle(key)
                        .label(label)
                        .checked(form.draft[key] == true)
                        .disabled(disabled)
                        .on_change(cx.listener(move |v, checked, _, cx| {
                            if let Some(form) = v.inference.as_mut().and_then(|s| s.form.as_mut()) {
                                form.draft[key] = json!(*checked);
                                cx.notify();
                            }
                        })),
                ),
                _ => body,
            };
        }
        if let Some(profile) = &state.profile {
            body = body.child(
                control(
                    "inference-advanced",
                    format!("Model overrides · {}", model_name(&state.model)),
                    state.advanced,
                    cx,
                )
                .disabled(disabled)
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(state) = &mut v.inference {
                        state.advanced = !state.advanced;
                        cx.notify();
                    }
                })),
            );
            if state.advanced {
                body = body.child(caption("Inherit uses the host defaults. Overrides apply whenever this model is used.", cx))
                    .children(profile.rows(150., disabled, cx));
            }
        }
        body
    }

    pub(crate) fn inference_save_button(&self, cx: &Context<Self>) -> Button {
        let saving = self.inference.as_ref().is_some_and(|state| state.saving);
        let loaded = self
            .inference
            .as_ref()
            .is_some_and(|state| state.form.is_some());
        control(
            "save-inference",
            if saving { "Saving…" } else { "Save changes" },
            true,
            cx,
        )
        .disabled(saving || !loaded || self.busy)
        .on_click(cx.listener(|v, _, w, cx| v.save_inference(w, cx)))
    }
}

fn context_presets(max: Option<u64>) -> Vec<u64> {
    let mut presets = vec![2048, 4096, 8192, 16384, 32768, 65536, 131072];
    if let Some(max) = max.filter(|max| *max > 0) {
        presets.retain(|preset| *preset < max);
        presets.push(max);
    }
    presets
}

fn model_context_presets(model: &str, capabilities: &Value) -> Vec<u64> {
    let max = if model.starts_with("vllm:") {
        None
    } else {
        capabilities["max_context_length"].as_u64()
    };
    context_presets(max)
}

fn reasoning_support(capabilities: &Value) -> (bool, bool) {
    let modes = capabilities["reasoning_modes"].as_array();
    (
        modes.map_or(capabilities["reasoning"] == true, |modes| !modes.is_empty()),
        modes.is_some_and(|modes| modes.iter().any(|mode| mode == "budget")),
    )
}

#[cfg(test)]
mod tests {
    #[cfg(not(sparkle))]
    use super::{FIELDS, Form, host_changes};
    use super::{context_presets, inference_source, model_context_presets, reasoning_support};
    #[cfg(not(sparkle))]
    use gpui_kit::TestAppContext;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn shows_context_presets_and_reasoning_supported_by_the_model() {
        assert_eq!(context_presets(Some(6000)), [2048, 4096, 6000]);
        assert_eq!(context_presets(Some(1024)), [1024]);
        assert_eq!(
            reasoning_support(&json!({"reasoning_modes":["off","on","budget"]})),
            (true, true)
        );
        assert_eq!(reasoning_support(&json!({"reasoning":true})), (true, false));
        assert_eq!(
            reasoning_support(&json!({"reasoning":true,"reasoning_modes":[]})),
            (false, false)
        );
    }

    #[::core::prelude::v1::test]
    fn vllm_context_presets_can_raise_the_configured_context() {
        let capabilities = json!({"max_context_length":4096});
        assert_eq!(
            model_context_presets("gguf:model", &capabilities),
            [2048, 4096]
        );
        assert!(model_context_presets("vllm:owner/model", &capabilities).contains(&8192));
    }

    #[::core::prelude::v1::test]
    fn inference_draft_excludes_unrelated_and_private_host_settings() {
        assert_eq!(
            inference_source(
                &json!({"context_size":8192,"top_p":0.9,"brave_api_key":"not stored","threads":4})
            ),
            json!({"context_size":8192,"top_p":0.9}),
        );
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn sampling_edit_leaves_context_and_reasoning_unchanged(cx: &mut TestAppContext) {
        crate::interactions::in_workspace(cx, |view, _, w, cx| {
            view.update(cx, |_, cx| {
                let source = json!({
                    "context_size":8192,"enable_reasoning":true,"reasoning_budget_tokens":512,
                    "temperature":0.699999988079071,"top_p":0.95
                });
                let form = Form::new(FIELDS, &source, w, cx);
                form.inputs["top_p"].update(cx, |input, cx| input.set_value("0.9", w, cx));
                form.inputs["temperature"].update(cx, |input, cx| input.set_value("0.7", w, cx));
                assert_eq!(
                    host_changes(&form, &source, cx).unwrap(),
                    json!({"top_p":0.9})
                );
            });
        })
        .await;
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn acknowledged_host_defaults_are_not_retried_with_a_failed_profile(
        cx: &mut TestAppContext,
    ) {
        crate::interactions::in_workspace(cx, |view, _, w, cx| {
            view.update(cx, |_, cx| {
                let mut source = json!({"context_size":4096});
                let mut form = Form::new(FIELDS, &source, w, cx);
                form.inputs["context_size"].update(cx, |input, cx| input.set_value("8192", w, cx));
                let applied = host_changes(&form, &source, cx).unwrap();
                assert_eq!(applied, json!({"context_size":8192}));
                form.acknowledge(applied.as_object().unwrap());
                source["context_size"] = applied["context_size"].clone();
                assert_eq!(host_changes(&form, &source, cx).unwrap(), json!({}));
                form.inputs["context_size"].update(cx, |input, cx| input.set_value("4096", w, cx));
                assert_eq!(
                    host_changes(&form, &source, cx).unwrap(),
                    json!({"context_size":4096})
                );
            });
        })
        .await;
    }
}
