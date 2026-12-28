use super::{
    draft::{self, Attachment, Input, References},
    ui::history_seed,
};
use crate::{
    Desktop,
    ember::{NumericCommit, NumericField},
    panels::{HistoryList, entries, supports_media},
    workspace::video::VideoTools,
};
use anyhow::{Result, ensure};
use gpui_kit::{
    App, AppContext, Context, Entity, FocusHandle, Window,
    component::input::{InputEvent, InputState},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

#[derive(Clone)]
pub(crate) struct GenerationRequest {
    pub(crate) kind: String,
    pub(crate) model: String,
    pub(crate) body: Value,
    pub(crate) references: References,
}

/// Prompt and negative prompt are one draft. Keep the preview text even if a
/// refresh drops the selected history row, so we can distinguish later edits.
pub(super) struct PromptPreview {
    pub(super) draft: (String, String),
    pub(super) shown: (String, String),
}

pub(crate) struct State {
    pub(crate) model: String,
    pub(super) video: bool,
    pub(super) params: Vec<(&'static str, Entity<InputState>)>,
    pub(crate) locked_seed: Option<i64>,
    pub(crate) references: References,
    pub(super) revision: u64,
    pub(crate) scroll: gpui_kit::ScrollHandle,
    pub(crate) history_id: Option<String>,
    pub(super) prompt_preview: Option<PromptPreview>,
    pub(crate) history_search: Entity<InputState>,
    pub(crate) history_list: HistoryList,
    pub(super) history_request: u64,
    pub(crate) awaiting_result: bool,
    pub(crate) fullscreen_image: bool,
    pub(crate) active: Value,
    pub(crate) waiting_for_other_user: bool,
    pub(crate) stopping: bool,
    pub(crate) running: bool,
    pub(crate) error: Option<String>,
    pub(crate) last_request: Option<GenerationRequest>,
    pub(super) session_results: Vec<String>,
    pub(crate) delete_target: Option<Value>,
    pub(super) confirm_focus: crate::ember::ConfirmFocus,
    pub(crate) saved: HashMap<String, PathBuf>,
    pub(crate) saving: HashSet<String>,
    pub(crate) pending_save: Option<String>,
    pub(super) next_attachment_id: u64,
    pub(super) history_loading_more: bool,
    pub(crate) previews: super::previews::Previews,
    pub(crate) tools: VideoTools,
    pub(crate) inspector_focus: FocusHandle,
    pub(crate) inspector_zoom: f32,
    pub(super) inspector_pan: (f32, f32),
    pub(super) inspector_dragging: bool,
    pub(super) inspector_drag: Option<((f32, f32), (f32, f32))>,
    pub(super) field_errors: HashMap<&'static str, String>,
    pub(crate) preview_error: Option<String>,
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
            cx.subscribe_in(&field, window, move |view, input, event: &InputEvent, window, cx| {
                if name == "seed" {
                    if matches!(event, InputEvent::Change) {
                        let raw = input.read(cx).value();
                        if raw.trim().is_empty() {
                            view.generation.locked_seed = None;
                        }
                        view.generation.validate_field("seed", &raw);
                    } else if matches!(event, InputEvent::Blur)
                        || matches!(event, InputEvent::PressEnter { shift: false, .. })
                    {
                        view.generation.validate_field("seed", &input.read(cx).value());
                    }
                    cx.notify();
                    return;
                }
                if numeric_spec(name).is_none() {
                    cx.notify();
                    return;
                }
                match event {
                    InputEvent::Change => {
                        let raw = input.read(cx).value();
                        view.generation.validate_field(name, &raw);
                    }
                    event if numeric_spec(name).is_some_and(|spec| spec.should_commit(event)) => {
                        let raw = input.read(cx).value().to_string();
                        match normalize_numeric(name, &raw) {
                            Ok(Some(normalized)) => {
                                view.generation.field_errors.remove(name);
                                if normalized != raw {
                                    input.update(cx, |state, cx| {
                                        state.set_value(normalized, window, cx)
                                    });
                                }
                            }
                            Ok(None) => {}
                            Err(error) => {
                                view.generation
                                    .field_errors
                                    .insert(name, error);
                            }
                        }
                    }
                    _ => {}
                }
                cx.notify();
            })
            .detach();
            (name, field)
        })
        .collect();
        let history_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search generations…"));
        cx.subscribe(&history_search, |view, _, event: &InputEvent, cx| {
            view.generation.history_list.input(event);
            cx.notify();
        })
        .detach();
        Self {
            model: String::new(),
            video: false,
            params,
            locked_seed: None,
            references: References::default(),
            revision: 0,
            scroll: Default::default(),
            history_id: None,
            prompt_preview: None,
            history_search,
            history_list: HistoryList::default(),
            history_request: 0,
            awaiting_result: false,
            fullscreen_image: false,
            active: Value::Null,
            waiting_for_other_user: false,
            stopping: false,
            running: false,
            error: None,
            last_request: None,
            session_results: Vec::new(),
            delete_target: None,
            confirm_focus: crate::ember::ConfirmFocus::new(cx),
            saved: HashMap::new(),
            saving: HashSet::new(),
            pending_save: None,
            next_attachment_id: 1,
            history_loading_more: false,
            previews: Default::default(),
            tools: crate::workspace::video::detect_tools(),
            inspector_focus: cx.focus_handle(),
            inspector_zoom: 1.,
            inspector_pan: (0., 0.),
            inspector_dragging: false,
            inspector_drag: None,
            field_errors: HashMap::new(),
            preview_error: None,
        }
    }

    pub(crate) fn refresh_video_tools(&mut self) {
        self.tools = crate::workspace::video::detect_tools();
    }

    pub(crate) fn kind(&self) -> &'static str {
        if self.video { "video" } else { "image" }
    }

    pub(crate) fn effective_model<'a>(&'a self, panel: &'a Value) -> &'a str {
        if !self.model.is_empty() {
            &self.model
        } else {
            self.host_default(panel)
        }
    }

    pub(super) fn host_default<'a>(&self, panel: &'a Value) -> &'a str {
        if panel["runtime"].is_object() {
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

    #[must_use]
    pub(crate) fn select_model(&mut self, model: String) -> Vec<Attachment> {
        if self.model == model {
            return Vec::new();
        }
        self.model = model;
        self.last_request = None;
        self.error = None;
        self.revision += 1;
        self.references.clear()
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
            || panel["runtime"]["target"] == "integrated"
            || matches!(
                panel["hardware"]["gpu_kind"].as_str(),
                Some("amd_apu" | "intel_igpu" | "integrated")
            )
            || panel["hardware"]["integrated_gpu"] == true;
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
            if numeric_spec(name).is_some() {
                self.validate_field(name, &value);
            }
        }
        if self.video && profile["fps"].is_null() && defaults["fps"].is_null() {
            self.set("fps", "24", window, cx);
        }
    }

    pub(crate) fn resolve_model(
        video: bool,
        preferred: &str,
        panel: &Value,
        library: &[Value],
    ) -> String {
        let kind = if video { "video" } else { "image" };
        let available: Vec<&Value> = super::ui::generation_models_public(panel, library)
            .iter()
            .filter(|model| supports_media(model, kind))
            .collect();
        if !preferred.is_empty()
            && available
                .iter()
                .any(|model| model["id"] == preferred)
        {
            return preferred.to_owned();
        }
        let default = panel["runtime"][if video {
            "default_video_gen_model"
        } else {
            "default_image_gen_model"
        }]
        .as_str()
        .unwrap_or_default();
        if !default.is_empty()
            && available.iter().any(|model| model["id"] == default)
        {
            return default.to_owned();
        }
        available
            .first()
            .and_then(|model| model["id"].as_str())
            .unwrap_or_default()
            .to_owned()
    }

    #[must_use]
    pub(crate) fn ensure_model(
        &mut self,
        panel: &Value,
        library: &[Value],
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Vec<Attachment> {
        let model = Self::resolve_model(self.video, self.effective_model(panel), panel, library);
        let removed = self.select_model(model);
        self.apply_bundle_defaults(panel, window, cx);
        removed
    }

    pub(crate) fn switch_modality(&mut self, video: bool) -> Vec<Attachment> {
        self.video = video;
        self.model.clear();
        self.last_request = None;
        self.revision += 1;
        self.error = None;
        self.field_errors.clear();
        self.fullscreen_image = false;
        self.reset_inspector();
        self.references.clear()
    }

    pub(super) fn slots(&self, panel: &Value) -> &'static [Input] {
        model_slots(self.video, self.effective_model(panel), panel)
    }

    pub(crate) fn field(&self, name: &str) -> &Entity<InputState> {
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
        self.validate_field("seed", &seed.to_string());
    }

    pub(crate) fn field_error(&self, name: &str) -> Option<&str> {
        self.field_errors.get(name).map(String::as_str)
    }

    pub(crate) fn is_video_mode(&self) -> bool {
        self.video
    }

    #[cfg(test)]
    pub(crate) fn locked_seed_value(&self) -> Option<i64> {
        self.locked_seed
    }

    pub(crate) fn validate_field(&mut self, name: &'static str, raw: &str) {
        let error = field_error_for(name, raw);
        match error {
            Some(error) => {
                self.field_errors.insert(name, error);
            }
            None => {
                self.field_errors.remove(name);
            }
        }
    }

    pub(super) fn has_field_errors(&self) -> bool {
        !self.field_errors.is_empty()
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
        if let Some(reason) = self.references.upload_blocker() {
            anyhow::bail!(reason);
        }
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
                if *name != "negative_prompt" {
                    self.field_errors.remove(*name);
                }
                continue;
            }
            match *name {
                "negative_prompt" => {
                    body[*name] = json!(raw);
                }
                "cfg_scale" | "guidance" => {
                    let spec = numeric_spec(name).expect("numeric generation field");
                    match spec.parse(raw) {
                        Ok(Some(parsed)) => {
                            self.field_errors.remove(*name);
                            body[*name] = json!(parsed);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            self.field_errors.insert(name, error.clone());
                            return Err(anyhow::anyhow!(error));
                        }
                    }
                }
                _ => {
                    let spec = numeric_spec(name).expect("numeric generation field");
                    match spec.parse(raw) {
                        Ok(Some(parsed)) => {
                            self.field_errors.remove(*name);
                            body[*name] = json!(parsed.round() as i64);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            self.field_errors.insert(name, error.clone());
                            return Err(anyhow::anyhow!(error));
                        }
                    }
                }
            }
        }
        if let Some(error) = field_error_for("seed", self.field("seed").read(cx).value().as_str())
        {
            self.field_errors.insert("seed", error.clone());
            return Err(anyhow::anyhow!(error));
        }
        self.field_errors.remove("seed");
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

    pub(crate) fn reset_inspector(&mut self) {
        self.inspector_zoom = 1.;
        self.inspector_pan = (0., 0.);
        self.inspector_dragging = false;
        self.inspector_drag = None;
    }

    pub(crate) fn zoom_by(&mut self, factor: f32) {
        self.inspector_zoom = (self.inspector_zoom * factor).clamp(0.25, 8.);
        if self.inspector_zoom <= 1. {
            self.inspector_pan = (0., 0.);
        }
    }
}

pub(super) fn numeric_spec(name: &str) -> Option<NumericField> {
    Some(match name {
        "width" => NumericField::optional_integer("Width", 64, 2048),
        "height" => NumericField::optional_integer("Height", 64, 2048),
        "steps" => NumericField::optional_integer("Steps", 1, 200),
        "video_frames" => NumericField::optional_integer("Frames", 1, 1000),
        "fps" => NumericField::optional_integer("FPS", 1, 60),
        "cfg_scale" => {
            let mut field = NumericField::decimal("CFG scale", 0., 30.);
            field.optional = true;
            field
        }
        "guidance" => {
            let mut field = NumericField::decimal("Guidance", 0., 30.);
            field.optional = true;
            field
        }
        _ => return None,
    })
}

pub(super) fn field_help(name: &str) -> &'static str {
    match name {
        "width" | "height" => "64–2048 px. Blank uses the model default; multiples of 8 work best.",
        "steps" => "1–200 sampling steps. Blank uses the model default (usually 20).",
        "video_frames" => "1–1000 frames. Blank uses the model default.",
        "fps" => "1–60 frames per second. Blank uses the model default.",
        "cfg_scale" => "0–30 classifier-free guidance scale. Blank uses the model default (usually 7).",
        "guidance" => "0–30 distilled guidance value. Blank uses the model default.",
        "seed" => "Nonnegative whole number. Leave blank for a fresh random seed per run.",
        _ => "",
    }
}

pub(super) fn normalize_numeric(name: &str, raw: &str) -> std::result::Result<Option<String>, String> {
    let Some(spec) = numeric_spec(name) else {
        return Ok(None);
    };
    match spec.commit(raw) {
        NumericCommit::Value(value) => Ok(Some(spec.normalize(value))),
        NumericCommit::Empty => Ok(Some(String::new())),
        NumericCommit::Invalid(message) => Err(message),
    }
}

pub(super) fn field_error_for(name: &str, raw: &str) -> Option<String> {
    if name == "seed" {
        return draft::seed(raw, false, || 0).err().map(|error| error.to_string());
    }
    let spec = numeric_spec(name)?;
    spec.parse(raw).err()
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

    #[test]
    fn numeric_fields_validate_ranges_and_precision() {
        assert!(field_error_for("width", "512").is_none());
        assert!(field_error_for("width", "32").is_some());
        assert!(field_error_for("steps", "201").is_some());
        assert!(field_error_for("fps", "61").is_some());
        assert!(field_error_for("cfg_scale", "7.25").is_none());
        assert!(field_error_for("cfg_scale", "31").is_some());
        assert!(field_error_for("guidance", "not-a-number").is_some());
        assert_eq!(
            normalize_numeric("cfg_scale", "7.250").unwrap().as_deref(),
            Some("7.25")
        );
        assert!(normalize_numeric("width", "512.0").is_err());
    }

    #[test]
    fn modality_resolution_prefers_compatible_models() {
        let panel = json!({
            "models": [
                {"id":"sdcpp-image:a","operations":["image"]},
                {"id":"sdcpp-video:b","operations":["video"]}
            ],
            "runtime": {"default_image_gen_model":"sdcpp-image:a", "default_video_gen_model":"sdcpp-video:b"}
        });
        assert_eq!(
            State::resolve_model(false, "sdcpp-video:b", &panel, &[]),
            "sdcpp-image:a"
        );
        assert_eq!(
            State::resolve_model(true, "sdcpp-video:b", &panel, &[]),
            "sdcpp-video:b"
        );
    }
}
