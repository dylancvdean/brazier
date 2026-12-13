use super::*;
use crate::settings::{
    Form, Section,
    schema::{Field, Kind},
};
use crate::workspace::{PROFILES, get, preferences};
use serde_json::json;
use std::sync::Arc;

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
    source: Value,
    capabilities: Value,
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

impl Desktop {
    pub(crate) fn open_inference(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.options.private || self.busy {
            return;
        }
        let request = uuid::Uuid::new_v4();
        let model = self.picker_model().to_owned();
        let capabilities = self
            .models
            .iter()
            .find(|entry| entry["id"] == model)
            .map(|entry| entry["capabilities"].clone())
            .unwrap_or_default();
        let api = self.queue_client.as_ref().map(|client| client.api());
        self.inference = Some(State {
            request,
            model: model.clone(),
            source: Value::Null,
            capabilities,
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
        let handle = self.runtime.spawn(async move {
            let settings = get(&api, preferences::RUNTIME).await?;
            let profile = if model.is_empty() {
                Value::Null
            } else {
                get(&api, PROFILES).await?["models"][&model].take()
            };
            anyhow::Ok((inference_source(&settings), profile))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, move |v, w, cx| {
                if v.picker != Some(Picker::Inference) {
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
                    Ok((source, profile)) => {
                        let form = Form::new(FIELDS, &source, w, cx);
                        for key in ["temperature", "top_p"] {
                            if let Some(value) = source[key].as_f64() {
                                form.inputs[key].update(cx, |input, cx| {
                                    input.set_value((value as f32).to_string(), w, cx);
                                });
                            }
                        }
                        state.form = Some(form);
                        state.source = source;
                        if !state.model.is_empty() {
                            state.profile =
                                Some(configure::Editor::open(&state.model, &profile, w, cx));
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
                form.patch(FIELDS, cx)?,
                state
                    .profile
                    .as_ref()
                    .map(|profile| changed_profile(profile, cx))
                    .transpose()?
                    .flatten(),
            ))
        })();
        let (mut global, profile) = match changes {
            Ok(changes) => changes,
            Err(error) => {
                state.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let fields = global.as_object_mut().unwrap();
        for key in ["temperature", "top_p"] {
            if let Some(value) = fields.get(key).and_then(Value::as_f64)
                && state.source[key]
                    .as_f64()
                    .is_some_and(|original| original as f32 == value as f32)
            {
                fields.remove(key);
            }
        }
        let global_changed = !fields.is_empty();
        if global_changed {
            normalize_defaults(&mut global, &state.source, &state.capabilities);
        }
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
        let current_api = api.clone();
        state.error = None;
        state.saving = true;
        let handle = self.runtime.spawn(async move {
            if global_changed {
                preferences::save(
                    &api,
                    preferences::Change::Settings(Section::Engine, source, global),
                )
                .await?;
            }
            if let Some(profile) = profile {
                domains::models::requests::save_profile(&api, &model, &profile, &original).await?;
            }
            anyhow::Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |v, window, cx| {
                if !v
                    .queue_client
                    .as_ref()
                    .is_some_and(|client| Arc::ptr_eq(&client.api(), &current_api))
                {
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
                match result {
                    Ok(()) if v.picker == Some(Picker::Inference) => {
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
        body = body.child(heading("Host defaults")).child(caption(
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
        for field in FIELDS {
            body = match *field {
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

fn normalize_defaults(patch: &mut Value, source: &Value, capabilities: &Value) {
    let context = patch["context_size"]
        .as_u64()
        .or(source["context_size"].as_u64());
    if let (Some(context), Some(max)) = (context, capabilities["max_context_length"].as_u64())
        && max > 0
        && context > max
    {
        patch["context_size"] = json!(max);
    }
    if capabilities.is_null() {
        return;
    }
    let modes = capabilities["reasoning_modes"].as_array();
    let supported = modes.map_or(capabilities["reasoning"] == true, |modes| !modes.is_empty());
    if !supported {
        patch["enable_reasoning"] = json!(false);
    }
    if !modes.is_some_and(|modes| modes.iter().any(|mode| mode == "budget")) {
        patch["reasoning_budget_tokens"] = Value::Null;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn inference_draft_excludes_unrelated_and_private_host_settings() {
        assert_eq!(
            inference_source(
                &json!({"context_size":8192,"top_p":0.9,"brave_api_key":"not stored","threads":4})
            ),
            json!({"context_size":8192,"top_p":0.9}),
        );
    }

    #[::core::prelude::v1::test]
    fn inference_defaults_respect_selected_model_capabilities() {
        let mut changes = json!({"top_p":0.9});
        normalize_defaults(
            &mut changes,
            &json!({"context_size":8192,"enable_reasoning":true,"reasoning_budget_tokens":512}),
            &json!({"max_context_length":4096,"reasoning_modes":[]}),
        );
        assert_eq!(
            changes,
            json!({"top_p":0.9,"context_size":4096,"enable_reasoning":false,"reasoning_budget_tokens":null})
        );
    }
}
