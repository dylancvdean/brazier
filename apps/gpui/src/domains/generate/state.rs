use super::{
    draft::{self, Input, References},
    ui::history_seed,
};
use crate::{
    Desktop,
    panels::{entries, supports_media},
};
use anyhow::{Result, ensure};
use gpui_kit::{
    App, AppContext, Context, Entity, Window,
    component::input::{InputEvent, InputState},
};
use serde_json::{Value, json};

pub(crate) struct State {
    pub(crate) model: String,
    pub(super) video: bool,
    pub(super) params: Vec<(&'static str, Entity<InputState>)>,
    pub(super) locked_seed: Option<i64>,
    pub(super) references: References,
    pub(super) revision: u64,
    pub(super) history_id: Option<String>,
    pub(super) history_search: Entity<InputState>,
    pub(super) show_output: bool,
    pub(super) fullscreen_image: bool,
    pub(crate) active: Value,
    pub(crate) waiting_for_other_user: bool,
    pub(crate) stopping: bool,
}

impl State {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let params = [
            ("negative_prompt", "Optional"),
            ("width", "Model default"),
            ("height", "Model default"),
            ("steps", "Model default"),
            ("seed", "Random"),
            ("cfg_scale", "Model default"),
            ("guidance", "Model default"),
            ("video_frames", "Model default"),
            ("fps", "Model default"),
        ]
        .into_iter()
        .map(|(name, label)| {
            let field = cx.new(|cx| InputState::new(window, cx).placeholder(label));
            if matches!(name, "width" | "height") {
                cx.subscribe(&field, |_, _, _: &InputEvent, cx| cx.notify())
                    .detach();
            }
            if name == "seed" {
                cx.subscribe(&field, |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && view
                            .generation
                            .field("seed")
                            .read(cx)
                            .value()
                            .trim()
                            .is_empty()
                    {
                        view.generation.locked_seed = None;
                    }
                    cx.notify();
                })
                .detach();
            }
            (name, field)
        })
        .collect();
        let history_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search generations…"));
        cx.subscribe(&history_search, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            model: String::new(),
            video: false,
            params,
            locked_seed: None,
            references: References::default(),
            revision: 0,
            history_id: None,
            history_search,
            show_output: true,
            fullscreen_image: false,
            active: Value::Null,
            waiting_for_other_user: false,
            stopping: false,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        if self.video { "video" } else { "image" }
    }

    pub(crate) fn effective_model<'a>(&'a self, panel: &'a Value) -> &'a str {
        if !self.model.is_empty() {
            &self.model
        } else if panel["runtime"].is_object() {
            panel["runtime"][if self.video {
                "default_video_gen_model"
            } else {
                "default_image_gen_model"
            }]
            .as_str()
            .unwrap_or_default()
        } else {
            panel["generation_interfaces"][if self.video { "video_gen" } else { "image_gen" }]
                ["default_model_id"]
                .as_str()
                .unwrap_or_default()
        }
    }

    pub(super) fn needs_model(&self, panel: &Value) -> bool {
        panel["runtime"].is_object() && self.effective_model(panel).is_empty()
    }

    pub(crate) fn selected_model(&self) -> &str {
        &self.model
    }

    pub(crate) fn select_model(&mut self, model: String) {
        if self.model != model {
            self.model = model;
            self.references = References::default();
            self.revision += 1;
        }
    }

    pub(crate) fn apply_bundle_defaults(
        &mut self,
        panel: &Value,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let model = self.effective_model(panel).to_owned();
        if model.is_empty() {
            return;
        }
        let profile = &panel["profiles"][model.as_str()];
        let bundle = crate::panels::entries(&panel["bundles"])
            .iter()
            .find(|bundle| bundle["model_id"] == model.as_str())
            .unwrap_or(&Value::Null);
        let defaults = &bundle["defaults"];
        let integrated = panel["hardware"]["target"] == "integrated"
            || panel["runtime"]["target"] == "integrated";
        for name in [
            "width",
            "height",
            "steps",
            "cfg_scale",
            "guidance",
            "video_frames",
            "fps",
        ] {
            let value = profile[name]
                .as_str()
                .map(str::to_owned)
                .or_else(|| profile[name].as_number().map(ToString::to_string))
                .or_else(|| {
                    defaults[name]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| defaults[name].as_number().map(ToString::to_string))
                });
            let value = match (name, value) {
                (_, Some(value)) => value,
                ("width" | "height", None) => "512".into(),
                ("steps", None) => "20".into(),
                ("cfg_scale", None) if !self.video => "7".into(),
                ("guidance", None) if self.video => "3.5".into(),
                ("video_frames", None) if self.video => "16".into(),
                ("fps", None) if self.video => "24".into(),
                _ => String::new(),
            };
            let value = if integrated && matches!(name, "width" | "height") {
                value
                    .parse::<u32>()
                    .ok()
                    .map(|n| (n.min(1024)).to_string())
                    .unwrap_or(value)
            } else {
                value
            };
            self.set(name, &value, window, cx);
        }
        if self.video && profile["fps"].is_null() && defaults["fps"].is_null() {
            self.set("fps", "24", window, cx);
        }
    }

    pub(crate) fn ensure_model(
        &mut self,
        panel: &Value,
        library: &[Value],
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let kind = self.kind();
        let available: Vec<&Value> = super::ui::generation_models_public(panel, library)
            .iter()
            .filter(|model| supports_media(model, kind))
            .collect();
        if self.model.is_empty() {
            let preferred = panel["runtime"][if self.video {
                "default_video_gen_model"
            } else {
                "default_image_gen_model"
            }]
            .as_str()
            .unwrap_or_default();
            if available.iter().any(|model| model["id"] == preferred) {
                self.model = preferred.to_owned();
            } else if let Some(first) = available.first().and_then(|model| model["id"].as_str()) {
                self.model = first.to_owned();
            }
        } else if !available.iter().any(|model| model["id"] == self.model.as_str()) {
            self.model = available
                .first()
                .and_then(|model| model["id"].as_str())
                .unwrap_or_default()
                .to_owned();
        }
        self.apply_bundle_defaults(panel, window, cx);
    }

    pub(crate) fn switch_modality(&mut self, video: bool) {
        self.video = video;
        self.model.clear();
        self.references = References::default();
        self.revision += 1;
    }

    pub(super) fn slots(&self, panel: &Value) -> &'static [Input] {
        model_slots(self.video, self.effective_model(panel), panel)
    }

    pub(super) fn field(&self, name: &str) -> &Entity<InputState> {
        &self
            .params
            .iter()
            .find(|(key, _)| *key == name)
            .expect("generation field")
            .1
    }

    pub(super) fn set(
        &self,
        name: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.field(name)
            .update(cx, |s, cx| s.set_value(value.to_owned(), window, cx));
    }

    pub(super) fn lock(&mut self, seed: i64, window: &mut Window, cx: &mut Context<Desktop>) {
        self.locked_seed = Some(seed);
        self.set("seed", &seed.to_string(), window, cx);
    }

    pub(super) fn payload(
        &mut self,
        panel: &Value,
        models: &[Value],
        model: &str,
        prompt: String,
        cx: &App,
    ) -> Result<Value> {
        ensure!(
            !self.needs_model(panel),
            "Select a model or configure a host default"
        );
        ensure!(
            (self.model.is_empty() && model.is_empty())
                || models
                    .iter()
                    .any(|m| m["id"] == model && supports_media(m, self.kind())),
            "Select a compatible model that is installed for this media type"
        );
        ensure!(
            self.references.allowed(self.slots(panel)),
            "Remove references not supported by this model"
        );
        let mut body = json!({"prompt": prompt});
        for (name, input) in &self.params {
            if *name == "seed" || (!self.video && matches!(*name, "fps" | "video_frames")) {
                continue;
            }
            let value = input.read(cx).value();
            let raw = value.trim();
            if raw.is_empty() {
                continue;
            }
            body[*name] = match *name {
                "negative_prompt" => json!(raw),
                "cfg_scale" | "guidance" => {
                    let parsed: f32 = raw.parse()?;
                    ensure!(parsed.is_finite(), "Enter a finite value for {name}");
                    json!(parsed)
                }
                _ => {
                    let number: u32 = raw
                        .parse()
                        .map_err(|_| anyhow::anyhow!("Enter a whole number for {name}"))?;
                    ensure!(number > 0, "Enter a positive value for {name}");
                    json!(number)
                }
            };
        }
        if let Some(seed) = draft::seed(
            self.field("seed").read(cx).value().as_str(),
            self.locked_seed.is_some(),
            || {
                self.locked_seed
                    .or_else(|| entries(&panel["data"]).first().and_then(history_seed))
                    .unwrap_or_else(draft::random_seed)
            },
        )? {
            body["seed"] = json!(seed);
            if self.locked_seed.is_some() {
                self.locked_seed = Some(seed);
            }
        }
        Ok(body)
    }
}

fn model_slots(video: bool, id: &str, panel: &Value) -> &'static [Input] {
    if id.is_empty() {
        return &[];
    }
    let bundle = entries(&panel["bundles"])
        .iter()
        .find(|bundle| bundle["model_id"] == id)
        .unwrap_or(&Value::Null);
    let model = entries(&panel["models"])
        .iter()
        .find(|model| model["id"] == id)
        .unwrap_or(&Value::Null);
    draft::inputs(video, bundle, model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_switch_changes_slots_for_the_same_model_id() {
        let id = "sdcpp-video:test/model";
        let mut panel = json!({"models": [{"id": id, "conditioning": "first_last_frame"}]});
        assert_eq!(model_slots(true, id, &panel), &[Input::First, Input::Last]);
        panel["models"][0]["conditioning"] = json!("references");
        assert_eq!(
            model_slots(true, id, &panel),
            &[Input::Image, Input::Video, Input::Audio],
        );
    }
}
