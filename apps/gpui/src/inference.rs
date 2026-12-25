use super::*;
use crate::settings::{
    Form, Section,
    schema::{Field, Kind},
};
use crate::workspace::{PROFILES, get, preferences};
use gpui_kit::component::slider::{SliderEvent, SliderState, SliderValue};
use serde_json::json;

pub(crate) const FIELDS: &[Field] = &[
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
    pub(crate) return_picker: Option<Picker>,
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

pub(crate) struct ChatSettingsState {
    pub(crate) request: uuid::Uuid,
    pub(crate) source: Value,
    pub(crate) form: Option<Form>,
    pub(crate) residency: Value,
    context_presets: Vec<u64>,
    context_slider: Option<Entity<SliderState>>,
    temperature_slider: Option<Entity<SliderState>>,
    top_p_slider: Option<Entity<SliderState>>,
    pub(crate) saving: bool,
    pub(crate) feedback: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) pending_patch: Option<Value>,
    pub(crate) loaded: bool,
}

impl Default for ChatSettingsState {
    fn default() -> Self {
        Self {
            request: uuid::Uuid::nil(),
            source: Value::Null,
            form: None,
            residency: Value::Null,
            context_presets: Vec::new(),
            context_slider: None,
            temperature_slider: None,
            top_p_slider: None,
            saving: false,
            feedback: None,
            error: None,
            pending_patch: None,
            loaded: false,
        }
    }
}

pub(crate) fn inference_source(settings: &Value) -> Value {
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

impl State {
    pub(crate) fn dirty(&self, cx: &App) -> bool {
        let Some(form) = &self.form else {
            return false;
        };
        let host_dirty = match host_changes(form, &self.source, cx) {
            Ok(patch) => patch.as_object().is_some_and(|fields| !fields.is_empty()),
            Err(_) => true,
        };
        if host_dirty {
            return true;
        }
        self.profile
            .as_ref()
            .map(|editor| {
                changed_profile(editor, cx)
                    .map(|changed| changed.is_some())
                    .unwrap_or(true)
            })
            .unwrap_or(false)
    }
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

pub(crate) fn host_changes(form: &Form, source: &Value, cx: &App) -> anyhow::Result<Value> {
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
        let model = if self.page == Page::Chat && !self.model.is_empty() {
            self.model.clone()
        } else {
            self.picker_model().to_owned()
        };
        self.open_model_inference(model, None, window, cx);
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
        return_picker: Option<Picker>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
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
            return_picker,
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
            let (profile, detected) = if model.is_empty() {
                (Value::Null, Value::Null)
            } else {
                let mut settings = get(&api, PROFILES).await?;
                (
                    settings["models"][&model].take(),
                    settings["detected_capabilities"][&model].take(),
                )
            };
            let residency = get(&api, "/api/v1/models/loaded").await.unwrap_or_default();
            let hardware = get(&api, "/api/v1/hardware").await.unwrap_or_default();
            let source = inference_source(&settings);
            anyhow::Ok((source, profile, detected, residency, settings, hardware))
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
                    Ok((source, profile, detected, residency, runtime_settings, hardware)) => {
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
                            if let Some(number) = source[key].as_f64() {
                                let value = crate::foundation::format_decimal(number);
                                form.inputs[key].update(cx, |input, cx| {
                                    input.set_value(value.clone(), w, cx);
                                });
                            }
                        }
                        let context_input = form.inputs["context_size"].clone();
                        let max_context = state
                            .capabilities["max_context_length"]
                            .as_u64()
                            .filter(|max| *max > 0);
                        // The profile form shows what clearing an override
                        // would restore, not the override.
                        let capabilities = if detected.is_object() {
                            detected
                        } else {
                            state.capabilities.clone()
                        };
                        state.form = Some(form);
                        cx.subscribe_in(&context_input, w, move |v, _, event: &InputEvent, w, cx| {
                            if !matches!(
                                event,
                                InputEvent::PressEnter { shift: false, .. } | InputEvent::Blur
                            ) {
                                return;
                            }
                            let Some(max) = max_context else {
                                return;
                            };
                            let Some(raw) = v
                                .inference
                                .as_ref()
                                .and_then(|state| state.form.as_ref())
                                .map(|form| {
                                    form.inputs["context_size"].read(cx).value().trim().to_owned()
                                })
                            else {
                                return;
                            };
                            if raw.is_empty() {
                                return;
                            }
                            match raw.parse::<u64>() {
                                Ok(value) if value > max => {
                                    if let Some(input) = v
                                        .inference
                                        .as_ref()
                                        .and_then(|state| state.form.as_ref())
                                        .map(|form| form.inputs["context_size"].clone())
                                    {
                                        input.update(cx, |input, cx| {
                                            input.set_value(max.to_string(), w, cx);
                                        });
                                    }
                                }
                                Ok(_) => {}
                                Err(_) => {
                                    if let Some(state) = v.inference.as_mut() {
                                        state.error = Some(format!(
                                            "Context length must be a whole number between 1 and {max}."
                                        ));
                                    }
                                }
                            }
                            cx.notify();
                        })
                        .detach();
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

    pub(crate) fn save_inference(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            self.after_save_nav = None;
            return;
        };
        let Some(state) = self.inference.as_mut().filter(|state| !state.saving) else {
            self.after_save_nav = None;
            return;
        };
        let Some(form) = &state.form else {
            self.after_save_nav = None;
            return;
        };
        if let Some(max) = state.capabilities["max_context_length"]
            .as_u64()
            .filter(|max| *max > 0)
        {
            let raw = form.inputs["context_size"]
                .read(cx)
                .value()
                .trim()
                .to_owned();
            if let Ok(value) = raw.parse::<u64>()
                && value > max
            {
                form.inputs["context_size"].update(cx, |input, cx| {
                    input.set_value(max.to_string(), window, cx);
                });
                state.error = None;
            }
        }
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
                self.after_save_nav = None;
                cx.notify();
                return;
            }
        };
        let global_changed = !global.as_object().unwrap().is_empty();
        if !global_changed && profile.is_none() {
            if let Some(nav) = self.after_save_nav.take() {
                self.execute_pending_nav(nav, window, cx);
            }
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
        let events = self.events_tx.clone();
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
                let result =
                    domains::models::requests::save_profile(&api, &model, &profile, &original)
                        .await;
                if result.is_ok() && configure::changes_capabilities(&profile, &original) {
                    let _ = crate::session::refresh(&api, &events).await;
                }
                result.map(|_| ()).map_err(|error| {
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
                    Ok(()) => {
                        if let Some(profile) = saved_profile {
                            if let Some(editor) = state.profile.as_mut() {
                                editor.original = profile.clone();
                            }
                            v.model_picker_profiles_request =
                                v.model_picker_profiles_request.wrapping_add(1);
                            v.model_picker_profiles[&state.model] = profile;
                        }
                        if let Some(form) = &state.form {
                            let source = state.source.clone();
                            let _ = source;
                            let _ = form;
                        }
                        v.notice = "Inference settings saved".into();
                        let pending_nav = v.after_save_nav.take();
                        if v.picker == Some(Picker::Inference) {
                            v.pending_confirm = None;
                            v.picker = None;
                            if pending_nav.is_none()
                                && let Some(focus) = v.picker_return.take()
                            {
                                focus.focus(window, cx);
                            }
                        }
                        if let Some(nav) = pending_nav {
                            v.execute_pending_nav(nav, window, cx);
                        }
                    }
                    Err(error) => {
                        v.after_save_nav = None;
                        state.error = Some(format!("{error:#}"));
                    }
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
        if state.return_picker.is_some() {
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
                        .child(row().justify_between().child(label).child(current))
                        .child(
                            crate::ember::field(&form.inputs["context_size"], cx)
                                .disabled(disabled),
                        );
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
                    if let Some(max) = state.capabilities["max_context_length"].as_u64() {
                        context =
                            context.child(caption(format!("Model maximum · {max} tokens"), cx));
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
                Field::Input(key, label, kind) => {
                    let hint = match key {
                        "temperature" => "Sampling randomness from 0 (deterministic) to 2 (creative).".to_owned(),
                        "top_p" => "Nucleus sampling cutoff from 0 to 1.".to_owned(),
                        "max_tokens" => "Maximum tokens per response. Leave blank for the model default.".to_owned(),
                        "reasoning_budget_tokens" => "Maximum thinking tokens.".to_owned(),
                        "max_tool_rounds" => "Most tool-call rounds one reply may take. Blank allows as many as the model asks for.".to_owned(),
                        _ => kind.hint(),
                    };
                    let field_column = column()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(crate::ember::field(&form.inputs[key], cx).disabled(disabled))
                        .child(caption(hint, cx));
                    body.child(
                        row()
                            .gap_2()
                            .flex_shrink_0()
                            .items_start()
                            .child(div().w(px(150.)).pt_1().child(label))
                            .child(field_column),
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
                let model_id = state.model.clone();
                body = body
                    .child(caption("Inherit uses the host defaults. Overrides apply whenever this model is used.", cx))
                    .children(profile.rows(150., disabled, cx))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                control("inference-open-model", "Open full model settings", false, cx)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.execute(
                                            &shell::Entry::Visit(Page::Profile(model_id.clone())),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                control("inference-open-configure", "Configure all models", false, cx)
                                    .disabled(disabled)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.execute(&shell::Entry::Visit(Page::Models), w, cx);
                                    })),
                            ),
                    );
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
        let dirty = self.inference.as_ref().is_some_and(|state| state.dirty(cx));
        control(
            "save-inference",
            if saving {
                "Saving…"
            } else if dirty {
                "Save changes"
            } else {
                "Up to date"
            },
            true,
            cx,
        )
        .disabled(saving || !loaded || !dirty || self.busy)
        .on_click(cx.listener(|v, _, w, cx| v.save_inference(w, cx)))
    }

    pub(crate) fn load_conversation_settings(
        &mut self,
        data: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let capabilities = self
            .models
            .iter()
            .find(|m| m["id"] == self.model)
            .map(|m| &m["capabilities"])
            .unwrap_or(&Value::Null);
        self.chat_settings = ChatSettingsState {
            context_presets: model_context_presets(&self.model, capabilities),
            residency: self.residency.clone(),
            ..Default::default()
        };
        if !self.chat.is_empty() {
            let title = self.chat_title(&self.chat);
            self.fields
                .title
                .update(cx, |input, cx| input.set_value(title, window, cx));
        }
        self.install_chat_settings_form(uuid::Uuid::new_v4(), inference_source(data), window, cx);
    }

    pub(crate) fn open_chat_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if !self.chat.is_empty() {
            let title = self.chat_title(&self.chat);
            self.fields.title.update(cx, |input, cx| {
                input.set_value(title, window, cx);
            });
        }
        let request = uuid::Uuid::new_v4();
        let api = self.queue_client.as_ref().map(|client| client.api());
        let model = if self.model.is_empty() {
            self.picker_model().to_owned()
        } else {
            self.model.clone()
        };
        let capabilities = self
            .models
            .iter()
            .find(|entry| entry["id"] == model)
            .map(|entry| entry["capabilities"].clone())
            .unwrap_or_default();
        let keep_form = self.chat_settings.loaded && self.chat_settings.form.is_some();
        if !keep_form {
            self.chat_settings = ChatSettingsState {
                request,
                source: Value::Null,
                form: None,
                residency: Value::Null,
                context_presets: model_context_presets(&model, &capabilities),
                context_slider: None,
                temperature_slider: None,
                top_p_slider: None,
                saving: false,
                feedback: None,
                error: api
                    .is_none()
                    .then(|| "Connect to a host to edit host defaults.".into()),
                pending_patch: None,
                loaded: false,
            };
        } else {
            self.chat_settings.request = request;
            self.chat_settings.context_presets = model_context_presets(&model, &capabilities);
            self.chat_settings.error = api
                .is_none()
                .then(|| "Connect to a host to edit host defaults.".into());
            self.chat_settings.feedback = None;
        }
        if self.picker.is_none() {
            self.picker_return = window.focused(cx);
        }
        self.picker = Some(Picker::Settings);
        self.overlay_focus.focus(window, cx);
        cx.notify();
        let Some(api) = api else { return };
        let host = api.generation;
        let handle = self.runtime.spawn(async move {
            let settings = get(&api, preferences::RUNTIME).await?;
            let residency = get(&api, "/api/v1/models/loaded").await.unwrap_or_default();
            anyhow::Ok((settings, residency))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, move |v, window, cx| {
                if v.picker != Some(Picker::Settings) || v.connection_generation != host {
                    return;
                }
                if v.chat_settings.request != request {
                    return;
                }
                match result {
                    Ok((settings, residency)) => {
                        let source = inference_source(&settings);
                        v.chat_settings.residency = residency;
                        v.chat_settings.loaded = true;
                        let form_dirty = v.chat_settings.form.as_ref().is_some_and(|form| {
                            host_changes(form, &v.chat_settings.source, cx)
                                .map(|patch| {
                                    patch.as_object().is_some_and(|fields| !fields.is_empty())
                                })
                                .unwrap_or(true)
                        });
                        if !form_dirty {
                            v.install_chat_settings_form(request, source, window, cx);
                        }
                    }
                    Err(error) => {
                        if v.chat_settings.request == request {
                            v.chat_settings.error = Some(format!("{error:#}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn install_chat_settings_form(
        &mut self,
        request: uuid::Uuid,
        source: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(FIELDS, &source, window, cx);
        let mut state = std::mem::take(&mut self.chat_settings);
        state.request = request;
        state.source = source.clone();
        let temperature = form.inputs["temperature"]
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
            .unwrap_or(0.7)
            .clamp(0., 2.);
        let top_p = form.inputs["top_p"]
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
            .unwrap_or(0.95)
            .clamp(0., 1.);
        let temp_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(2.)
                .step(0.01)
                .default_value(temperature)
        });
        cx.subscribe_in(&temp_slider, window, move |v, _, event, window, cx| {
            if let SliderEvent::Change(SliderValue::Single(value)) = event
                && let Some(state) = v
                    .chat_settings
                    .form
                    .as_ref()
                    .filter(|_| v.chat_settings.request == request && !v.chat_settings.saving)
            {
                state.inputs["temperature"].update(cx, |input, cx| {
                    input.set_value(
                        crate::foundation::format_decimal(f64::from(*value)),
                        window,
                        cx,
                    )
                });
                cx.notify();
            }
        })
        .detach();
        let top_p_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(1.)
                .step(0.01)
                .default_value(top_p)
        });
        cx.subscribe_in(&top_p_slider, window, move |v, _, event, window, cx| {
            if let SliderEvent::Change(SliderValue::Single(value)) = event
                && let Some(state) = v
                    .chat_settings
                    .form
                    .as_ref()
                    .filter(|_| v.chat_settings.request == request && !v.chat_settings.saving)
            {
                state.inputs["top_p"].update(cx, |input, cx| {
                    input.set_value(
                        crate::foundation::format_decimal(f64::from(*value)),
                        window,
                        cx,
                    )
                });
                cx.notify();
            }
        })
        .detach();
        let presets = state.context_presets.clone();
        let selected = source["context_size"].as_u64().unwrap_or_default();
        let index = presets
            .iter()
            .enumerate()
            .min_by_key(|(_, preset)| preset.abs_diff(selected))
            .map_or(0, |(i, _)| i);
        let context_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(presets.len().saturating_sub(1).max(1) as f32)
                .step(1.)
                .default_value(index as f32)
        });
        let presets_for_slider = state.context_presets.clone();
        cx.subscribe_in(&context_slider, window, move |v, _, event, window, cx| {
            if let SliderEvent::Change(SliderValue::Single(index)) = event
                && let Some(state) = v
                    .chat_settings
                    .form
                    .as_ref()
                    .filter(|_| v.chat_settings.request == request && !v.chat_settings.saving)
                && let Some(value) = presets_for_slider.get(*index as usize)
            {
                state.inputs["context_size"].update(cx, |input, cx| {
                    input.set_value(value.to_string(), window, cx)
                });
                cx.notify();
            }
        })
        .detach();
        state.form = Some(form);
        // Sync sliders when numeric inputs are edited directly.
        if let Some(form) = state.form.as_ref() {
            let temp_slider_sync = temp_slider.clone();
            let temp_input = form.inputs["temperature"].clone();
            cx.subscribe_in(
                &temp_input,
                window,
                move |v, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change)
                        && v.chat_settings.request == request
                        && let Ok(val) = input.read(cx).value().trim().parse::<f32>()
                    {
                        let clamped = val.clamp(0., 2.);
                        if (temp_slider_sync.read(cx).value().start() - clamped).abs() > 0.005 {
                            temp_slider_sync.update(cx, |slider, cx| {
                                slider.set_value(clamped, window, cx);
                            });
                        }
                    }
                },
            )
            .detach();
            let top_p_slider_sync = top_p_slider.clone();
            let top_p_input = form.inputs["top_p"].clone();
            cx.subscribe_in(
                &top_p_input,
                window,
                move |v, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change)
                        && v.chat_settings.request == request
                        && let Ok(val) = input.read(cx).value().trim().parse::<f32>()
                    {
                        let clamped = val.clamp(0., 1.);
                        if (top_p_slider_sync.read(cx).value().start() - clamped).abs() > 0.005 {
                            top_p_slider_sync.update(cx, |slider, cx| {
                                slider.set_value(clamped, window, cx);
                            });
                        }
                    }
                },
            )
            .detach();
            let ctx_slider_sync = context_slider.clone();
            let ctx_input = form.inputs["context_size"].clone();
            let ctx_presets = state.context_presets.clone();
            cx.subscribe_in(
                &ctx_input,
                window,
                move |v, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change)
                        && v.chat_settings.request == request
                        && let Ok(val) = input.read(cx).value().trim().parse::<u64>()
                        && let Some((idx, _)) = ctx_presets
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, preset)| preset.abs_diff(val))
                    {
                        let target = idx as f32;
                        if (ctx_slider_sync.read(cx).value().start() - target).abs() > 0.5 {
                            ctx_slider_sync.update(cx, |slider, cx| {
                                slider.set_value(target, window, cx);
                            });
                        }
                    }
                },
            )
            .detach();
        }
        state.temperature_slider = Some(temp_slider);
        state.top_p_slider = Some(top_p_slider);
        state.context_slider = Some(context_slider);
        state.error = None;
        state.feedback = None;
        state.loaded = true;
        self.chat_settings = state;
    }

    pub(crate) fn revert_chat_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_settings.saving || self.chat_settings.source.is_null() {
            return;
        }
        let request = self.chat_settings.request;
        let source = self.chat_settings.source.clone();
        self.install_chat_settings_form(request, source, window, cx);
        cx.notify();
    }

    pub(crate) fn save_chat_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.chat_settings.saving {
            return;
        }
        let Some(state) = self.chat_settings.form.as_ref() else {
            return;
        };
        let result = host_changes(state, &self.chat_settings.source, cx);
        let patch = match result {
            Ok(patch) => patch,
            Err(error) => {
                self.chat_settings.error = Some(error.to_string());
                self.chat_settings.feedback = None;
                cx.notify();
                return;
            }
        };
        if patch.as_object().is_none_or(|fields| fields.is_empty()) {
            self.chat_settings.feedback = Some("Up to date".into());
            self.chat_settings.error = None;
            cx.notify();
            return;
        }
        let source = self.chat_settings.source.clone();
        self.chat_settings.saving = true;
        self.chat_settings.error = None;
        self.chat_settings.feedback = None;
        self.chat_settings.pending_patch = Some(patch.clone());
        self.start(Job::Work(Command::Configure(
            preferences::Change::Settings(Section::Engine, source, patch),
        )));
        cx.notify();
    }

    pub(crate) fn chat_settings_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let state = &self.chat_settings;
        let model = if self.model.is_empty() {
            self.picker_model().to_owned()
        } else {
            self.model.clone()
        };
        if !state.residency.is_null() {
            body = body.child(self.model_residency_card(
                &state.residency,
                (!model.is_empty()).then_some(model.as_str()),
                state.saving,
                cx,
            ));
        } else {
            body = body.child(self.residency_card(cx));
        }
        body = body.child(
            row().gap_2().flex_wrap().child(
                control(
                    "configure-model-overrides",
                    if model.is_empty() {
                        "Model settings…"
                    } else {
                        "Settings for this model…"
                    },
                    false,
                    cx,
                )
                .tooltip("Open model-specific overrides. Unset fields inherit these host defaults.")
                .on_click(cx.listener(|v, _, window, cx| {
                    let model = if v.model.is_empty() {
                        v.picker_model().to_owned()
                    } else {
                        v.model.clone()
                    };
                    if model.is_empty() {
                        v.open_inference(window, cx);
                    } else {
                        v.open_model_inference(model, Some(Picker::Settings), window, cx);
                    }
                })),
            ),
        );
        if let Some(error) = &state.error {
            body = body.child(
                notice(error, cx)
                    .child(control("retry-chat-settings", "Retry", false, cx).on_click(
                        cx.listener(|v, _, window, cx| v.open_chat_settings(window, cx)),
                    )),
            );
        }
        let Some(form) = &state.form else {
            return body.when(state.error.is_none(), |d| {
                d.child(
                    row()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(crate::ember::loading("Loading host defaults…", cx))
                        .child(
                            control("reload-chat-settings", "Reload", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, window, cx| {
                                    v.open_chat_settings(window, cx);
                                })),
                        ),
                )
            });
        };
        let disabled = state.saving || self.busy;
        let changes = host_changes(form, &state.source, cx);
        let dirty = changes
            .as_ref()
            .is_ok_and(|patch| patch.as_object().is_some_and(|fields| !fields.is_empty()));
        if let Some(error) = changes.as_ref().err() {
            body = body.child(crate::observed(
                div()
                    .id("chat-settings-error")
                    .role(Role::Alert)
                    .text_size(px(12.))
                    .text_color(cx.theme().danger)
                    .child(error.to_string()),
            ));
        } else if dirty {
            body = body.child(crate::observed(
                div()
                    .id("chat-settings-feedback")
                    .role(Role::Status)
                    .child(caption("Unsaved changes", cx).text_color(cx.theme().primary)),
            ));
        } else if let Some(feedback) = &state.feedback {
            body = body.child(crate::observed(
                div()
                    .id("chat-settings-feedback")
                    .role(Role::Status)
                    .child(caption(feedback.clone(), cx).text_color(cx.theme().success)),
            ));
        }
        body = body.child(
            row()
                .gap_2()
                .justify_end()
                .child(
                    control("revert-chat-settings", "Revert", false, cx)
                        .disabled(disabled || (!dirty && changes.is_ok()))
                        .on_click(
                            cx.listener(|v, _, window, cx| v.revert_chat_settings(window, cx)),
                        ),
                )
                .child(
                    control(
                        "save-chat-settings",
                        if state.saving {
                            "Saving…"
                        } else {
                            "Save host defaults"
                        },
                        true,
                        cx,
                    )
                    .disabled(disabled || !dirty || changes.is_err())
                    .on_click(cx.listener(|v, _, window, cx| v.save_chat_settings(window, cx))),
                ),
        );
        let field_row = |label: &'static str,
                         key: &'static str,
                         input: &Entity<InputState>,
                         cx: &Context<Self>| {
            let field = crate::ember::field(input, cx)
                .aria_label(label)
                .disabled(disabled);
            column()
                .gap_1()
                .child(crate::ember::field_label(label, cx))
                .child(
                    row()
                        .gap_2()
                        .child(div().w(px(150.)).min_w_0().child(field))
                        .when_some(crate::settings::schema::help(key), |r, help| {
                            r.child(caption(help, cx))
                        }),
                )
        };
        body = body.child(heading("Sampling").mt_2());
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
                    ("chat-settings-preset", index),
                    label,
                    matches("temperature", temp) && matches("top_p", top_p),
                    cx,
                )
                .disabled(disabled)
                .on_click(cx.listener(move |v, _, w, cx| {
                    if let Some(form) = v.chat_settings.form.as_ref() {
                        for (key, value) in [("temperature", temp), ("top_p", top_p)] {
                            form.inputs[key].update(cx, |input, cx| input.set_value(value, w, cx));
                        }
                        if let Some(slider) = &v.chat_settings.temperature_slider
                            && let Ok(val) = temp.parse::<f32>()
                        {
                            slider.update(cx, |s, cx| s.set_value(val, w, cx));
                        }
                        if let Some(slider) = &v.chat_settings.top_p_slider
                            && let Ok(val) = top_p.parse::<f32>()
                        {
                            slider.update(cx, |s, cx| s.set_value(val, w, cx));
                        }
                        cx.notify();
                    }
                })),
            );
        }
        body = body.child(presets);
        for (key, label, slider) in [
            ("temperature", "Temperature", &state.temperature_slider),
            ("top_p", "Top P", &state.top_p_slider),
        ] {
            let input = &form.inputs[key];
            let value = input.read(cx).value().to_string();
            let mut block = column().gap_1().child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(crate::ember::field_label(label, cx))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(value.clone()),
                    ),
            );
            if let Some(slider) = slider {
                block = block.child(
                    crate::ember::slider(slider)
                        .accessibility_label(label)
                        .disabled(disabled),
                );
            }
            block = block.child(
                row()
                    .gap_2()
                    .child(
                        div().w(px(150.)).child(
                            crate::ember::field(input, cx)
                                .aria_label(label)
                                .disabled(disabled),
                        ),
                    )
                    .when_some(crate::settings::schema::help(key), |r, help| {
                        r.child(caption(help, cx))
                    }),
            );
            body = body.child(block);
        }
        body = body.child(heading("Context and limits").mt_2());
        {
            let input = &form.inputs["context_size"];
            let value = input.read(cx).value().to_string();
            let mut block = column().gap_1().child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(crate::ember::field_label("Context length", cx))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(value),
                    ),
            );
            if let Some(slider) = &state.context_slider {
                block = block.child(
                    crate::ember::slider(slider)
                        .accessibility_label("Context length")
                        .disabled(disabled || state.context_presets.len() <= 1),
                );
            }
            if let (Some(first), Some(last)) =
                (state.context_presets.first(), state.context_presets.last())
            {
                block = block.child(
                    row()
                        .justify_between()
                        .child(caption(first.to_string(), cx))
                        .child(caption(last.to_string(), cx)),
                );
            }
            block = block.child(
                row()
                    .gap_2()
                    .child(
                        div().w(px(150.)).child(
                            crate::ember::field(input, cx)
                                .aria_label("Context length")
                                .disabled(disabled),
                        ),
                    )
                    .when_some(crate::settings::schema::help("context_size"), |r, help| {
                        r.child(caption(help, cx))
                    }),
            );
            body = body.child(block);
        }
        body = body.child(field_row(
            "Response token limit",
            "max_tokens",
            &form.inputs["max_tokens"],
            cx,
        ));
        body = body.child(field_row(
            "Tool rounds per response",
            "max_tool_rounds",
            &form.inputs["max_tool_rounds"],
            cx,
        ));
        body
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

pub(crate) fn reasoning_support(capabilities: &Value) -> (bool, bool) {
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
        let capabilities = json!({"max_context_length":4096});
        assert_eq!(
            model_context_presets("gguf:model", &capabilities),
            [2048, 4096]
        );
        assert!(model_context_presets("vllm:owner/model", &capabilities).contains(&8192));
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
