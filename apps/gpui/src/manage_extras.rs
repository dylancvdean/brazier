use super::*;
use crate::daemon::Daemon;
use crate::daemon::checked;
use crate::panels::entries;
use gpui_kit::component::checkbox::Checkbox;
use reqwest::Method;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

pub struct ExtensionInstallForm {
    pub executable: Entity<InputState>,
    pub native_executable: Entity<InputState>,
    pub engine_dir: Entity<InputState>,
    pub model: Entity<InputState>,
    pub model_path: Entity<InputState>,
    pub plan: Option<Value>,
    pub busy: bool,
    pub status: Option<String>,
    pub error: Option<String>,
}

impl ExtensionInstallForm {
    fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        Self {
            executable: input("Absolute executable path on host"),
            native_executable: input("Absolute native engine binary path"),
            engine_dir: input("Absolute pinned checkout path"),
            model: input("Local model name"),
            model_path: input("Absolute weights path or prepared config"),
            plan: None,
            busy: false,
            status: None,
            error: None,
        }
    }

    fn reset_review(&mut self) {
        self.plan = None;
        self.error = None;
    }

    fn clear_inputs(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.plan = None;
        self.busy = false;
        self.status = None;
        self.error = None;
        for input in [
            &self.executable,
            &self.native_executable,
            &self.engine_dir,
            &self.model,
            &self.model_path,
        ] {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }
}

pub struct SettingEditor {
    pub key: String,
    pub title: String,
    pub description: Option<String>,
    pub property: Value,
    pub kind: SettingKind,
}

pub enum SettingKind {
    Text(Entity<InputState>),
    Area(Entity<TextareaState>),
    Bool(bool),
    Enum { options: Vec<Value>, value: Value },
}

pub struct ExtensionSettings {
    pub engine_id: String,
    pub editors: Vec<SettingEditor>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub busy: bool,
    pub loading: bool,
    pub loaded: bool,
    pub removing: bool,
    pub request: u64,
}

pub struct CatalogSelection {
    pub engine_id: String,
    pub entry_id: String,
    pub entry: Value,
    pub choices: BTreeMap<String, Vec<String>>,
    pub plan: Option<Value>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub busy: bool,
}

#[derive(Default)]
pub struct ExtensionDownloads {
    pub engines: Vec<Value>,
    pub loaded: bool,
    pub error: Option<String>,
    pub selected_engine: Option<String>,
    pub selected_model: Option<String>,
    pub selection: Option<CatalogSelection>,
    pub revision: u64,
}

impl ExtensionDownloads {
    fn catalog_nonempty(manifest: &Value) -> bool {
        manifest["models"]["catalog"]
            .as_array()
            .is_some_and(|catalog| !catalog.is_empty())
    }

    fn rebuild(&mut self) {
        let Some(engine_id) = self.selected_engine.clone() else {
            if self.selection.take().is_some() {
                self.revision = self.revision.wrapping_add(1);
            }
            return;
        };
        let catalog = self
            .engines
            .iter()
            .find(|manifest| text(&manifest["id"]) == engine_id)
            .and_then(|manifest| manifest["models"]["catalog"].as_array().cloned());
        let Some(catalog) = catalog else {
            self.selected_model = None;
            if self.selection.take().is_some() {
                self.revision = self.revision.wrapping_add(1);
            }
            return;
        };
        let model = self
            .selected_model
            .clone()
            .filter(|id| catalog.iter().any(|entry| text(&entry["id"]) == *id))
            .or_else(|| catalog.first().map(|entry| text(&entry["id"])));
        self.selected_model = model.clone();
        let entry = model.and_then(|id| catalog.into_iter().find(|entry| text(&entry["id"]) == id));
        let Some(entry) = entry else {
            if self.selection.take().is_some() {
                self.revision = self.revision.wrapping_add(1);
            }
            return;
        };
        let entry_id = text(&entry["id"]);
        if let Some(selection) = self
            .selection
            .as_mut()
            .filter(|selection| selection.engine_id == engine_id && selection.entry_id == entry_id)
        {
            if selection.entry == entry {
                // A plain catalog refresh keeps the user's choices, plan, and feedback.
                return;
            }
            selection.choices = merge_catalog_choices(&entry, &selection.choices);
            selection.entry = entry;
            selection.plan = None;
            selection.message = None;
            selection.error = None;
            selection.busy = false;
            self.revision = self.revision.wrapping_add(1);
            return;
        }
        self.selection = Some(default_catalog_selection(&engine_id, &entry));
        self.revision = self.revision.wrapping_add(1);
    }

    fn reconcile(&mut self) {
        let keep = self.selected_engine.clone().filter(|id| {
            self.engines
                .iter()
                .any(|manifest| text(&manifest["id"]) == *id && Self::catalog_nonempty(manifest))
        });
        self.selected_engine = keep.or_else(|| {
            self.engines
                .iter()
                .find(|manifest| Self::catalog_nonempty(manifest))
                .map(|manifest| text(&manifest["id"]))
        });
        self.rebuild();
    }

    fn select_engine(&mut self, id: String) {
        if self.selected_engine.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected_engine = Some(id);
        self.selected_model = None;
        self.rebuild();
    }

    fn select_model(&mut self, id: String) {
        if self.selected_model.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected_model = Some(id);
        self.rebuild();
    }
}

enum DownloadOutcome {
    Planned(Value),
    Queued(String),
}

fn extension_option_manifests<'a>(recipes: &'a [Value], installed: &'a [Value]) -> Vec<&'a Value> {
    let mut options: Vec<&Value> = recipes.iter().collect();
    for manifest in installed {
        if !recipes
            .iter()
            .any(|recipe| text(&recipe["id"]) == text(&manifest["id"]))
        {
            options.push(manifest);
        }
    }
    options
}

fn manifest_needs_native(manifest: &Value) -> bool {
    manifest["launch"]["argv"].as_array().is_some_and(|argv| {
        argv.iter()
            .filter_map(Value::as_str)
            .any(|arg| arg.contains("{native_executable}"))
    })
}

fn manifest_requires_checkout(manifest: &Value) -> bool {
    manifest["install"]["requires_checkout"] == true
}

fn manifest_install_method(manifest: &Value) -> &str {
    manifest["install"]["method"].as_str().unwrap_or_default()
}

fn local_install_ready(
    manifest: &Value,
    executable: &str,
    native_executable: &str,
    engine_dir: &str,
    model: &str,
    model_path: &str,
) -> bool {
    !executable.trim().is_empty()
        && (!manifest_needs_native(manifest) || !native_executable.trim().is_empty())
        && (model.trim().is_empty() == model_path.trim().is_empty())
        && (!manifest_requires_checkout(manifest) || !engine_dir.trim().is_empty())
}

pub(crate) fn valid_engine_id(id: &str) -> bool {
    let Some((publisher, name)) = id.split_once('.') else {
        return false;
    };
    let segment = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let reserved = matches!(publisher, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|prefix| {
            publisher
                .strip_prefix(prefix)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        });
    id.len() <= 128 && segment(publisher) && segment(name) && !reserved
}

pub(crate) fn validate_engine_manifest(mut candidate: Value) -> Result<Value, String> {
    if !candidate.is_object() {
        return Err("Expected an engine manifest JSON object.".into());
    }
    let id = candidate["id"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if id.is_empty() {
        return Err("Engine manifest is missing an id.".into());
    }
    if !valid_engine_id(&id) {
        return Err(
            "Engine id must be publisher.name using lowercase letters, digits or hyphens.".into(),
        );
    }
    if candidate["display_name"]
        .as_str()
        .is_none_or(|name| name.trim().is_empty())
    {
        return Err("Engine manifest is missing display_name.".into());
    }
    match candidate.get("manifest_version") {
        Some(Value::Number(number)) if number.as_u64() == Some(1) => {}
        Some(_) => {
            return Err("Unsupported manifest version; update Brazier to use this engine.".into());
        }
        None => return Err("Engine manifest is missing manifest_version 1.".into()),
    }
    let argv = candidate["launch"]["argv"]
        .as_array()
        .ok_or_else(|| "Engine manifest is missing launch.argv.".to_owned())?;
    if argv.iter().any(|arg| arg.as_str().is_none()) {
        return Err("launch.argv must contain only string arguments.".into());
    }
    let method = candidate["install"]["method"].as_str().unwrap_or_default();
    if !matches!(method, "external" | "local-binary" | "recipe") {
        return Err(
            "Engine manifest install method must be external, local-binary or recipe.".into(),
        );
    }
    match candidate.get("models") {
        Some(Value::Object(models)) => {
            if !models.get("catalog").is_some_and(Value::is_array) {
                candidate["models"]["catalog"] = json!([]);
            }
        }
        Some(Value::Null) | None => candidate["models"] = json!({"catalog": []}),
        Some(_) => return Err("Engine manifest models must be an object.".into()),
    }
    Ok(candidate)
}

pub(crate) fn parse_engine_manifest(source: &str) -> Result<Value, String> {
    let value: Value =
        serde_json::from_str(source).map_err(|error| format!("Invalid engine.json: {error}"))?;
    validate_engine_manifest(value)
}

fn parse_recipes_response(data: &Value) -> Vec<Value> {
    data["recipes"]
        .as_array()
        .or_else(|| data["data"].as_array())
        .cloned()
        .unwrap_or_default()
}

fn parse_installed_response(data: &Value) -> Vec<Value> {
    entries(&data["extensions"])
        .iter()
        .filter_map(|package| {
            package["request"]["manifest"]
                .as_object()
                .map(|_| &package["request"]["manifest"])
        })
        .cloned()
        .collect()
}

pub(crate) fn managed_install_plan_body(manifest: &Value) -> Value {
    json!({"manifest": manifest, "models": []})
}

pub(crate) fn install_confirmation_body(plan: &Value) -> Result<Value, String> {
    let request = plan
        .get("package")
        .and_then(|package| package.get("request"))
        .cloned()
        .ok_or_else(|| "Install plan response is missing package.request.".to_owned())?;
    let plan_hash = plan["plan_hash"]
        .as_str()
        .filter(|hash| !hash.is_empty())
        .ok_or_else(|| "Install plan response is missing plan_hash.".to_owned())?;
    Ok(json!({"request": request, "plan_hash": plan_hash}))
}

pub(crate) fn local_install_plan_body(
    manifest: &Value,
    executable: &str,
    native_executable: &str,
    engine_dir: &str,
    model_ref: &str,
    model_path: &str,
) -> Value {
    let optional = |value: &str| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            Value::Null
        } else {
            json!(trimmed)
        }
    };
    let model_ref = model_ref.trim();
    let model_path = model_path.trim();
    let models = if !model_ref.is_empty() && !model_path.is_empty() {
        json!([{"model_ref": model_ref, "path": model_path}])
    } else {
        json!([])
    };
    json!({
        "manifest": manifest,
        "executable": executable.trim(),
        "engine_dir": optional(engine_dir),
        "native_executable": optional(native_executable),
        "models": models,
    })
}

pub(crate) fn install_plan_lines(plan: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let request = &plan["package"]["request"];
    let manifest = &request["manifest"];
    let name = text(&manifest["display_name"]);
    let id = text(&manifest["id"]);
    let version = text(&manifest["version"]);
    let label = if name.is_empty() { id } else { name };
    lines.push(if version.is_empty() {
        format!("Engine: {label}")
    } else {
        format!("Engine: {label} · {version}")
    });
    if let Some(executable) = request["executable"]
        .as_str()
        .filter(|path| !path.is_empty())
    {
        lines.push(format!("Executable: {executable}"));
    }
    if let Some(hash) = plan["package"]["executable_sha256"]
        .as_str()
        .filter(|hash| !hash.is_empty())
    {
        lines.push(format!("Executable SHA-256: {hash}"));
    }
    if let Some(native) = request["native_executable"]
        .as_str()
        .filter(|path| !path.is_empty())
    {
        lines.push(format!("Native executable: {native}"));
    }
    if let Some(hash) = plan["package"]["native_sha256"]
        .as_str()
        .filter(|hash| !hash.is_empty())
    {
        lines.push(format!("Native SHA-256: {hash}"));
    }
    if let Some(directory) = request["engine_dir"]
        .as_str()
        .filter(|path| !path.is_empty())
    {
        lines.push(format!("Engine checkout: {directory}"));
    }
    for model in entries(&request["models"]) {
        let reference = text(&model["model_ref"]);
        let path = text(&model["path"]);
        lines.push(format!("Model binding: {reference} → {path}"));
    }
    for command in entries(&plan["setup"]) {
        let label = text(&command["label"]);
        let program = text(&command["program"]);
        let arguments = entries(&command["args"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(if arguments.is_empty() {
            format!("Setup: {label} ({program})")
        } else {
            format!("Setup: {label} ({program} {arguments})")
        });
    }
    lines
}

fn setting_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

enum SettingInput {
    Text(String),
    Toggle(bool),
    Enum(Value),
    Lines(String),
}

fn check_setting_constraints(property: &Value, value: &Value) -> Result<(), String> {
    if let Some(number) = value.as_f64() {
        if let Some(min) = property["minimum"].as_f64()
            && number < min
        {
            return Err(format!("must be at least {}", format_number(min)));
        }
        if let Some(max) = property["maximum"].as_f64()
            && number > max
        {
            return Err(format!("must be at most {}", format_number(max)));
        }
    }
    if let Some(options) = property["enum"].as_array()
        && !options.is_empty()
        && !options.contains(value)
    {
        return Err("value is outside the declared choices".into());
    }
    Ok(())
}

fn setting_value(property: &Value, input: SettingInput) -> Result<Option<Value>, String> {
    let kind = property["type"].as_str().unwrap_or_default();
    match input {
        SettingInput::Toggle(value) => {
            if kind != "boolean" {
                return Err("expected a boolean setting".into());
            }
            Ok(Some(json!(value)))
        }
        SettingInput::Enum(value) => {
            check_setting_constraints(property, &value)?;
            Ok(Some(value))
        }
        SettingInput::Lines(raw) => {
            if kind != "array" {
                return Err("expected an array setting".into());
            }
            Ok(Some(json!(setting_lines(&raw))))
        }
        SettingInput::Text(raw) => match kind {
            "string" => {
                let value = Value::String(raw);
                check_setting_constraints(property, &value)?;
                Ok(Some(value))
            }
            "integer" => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Ok(None);
                }
                let value: Value = serde_json::from_str(trimmed)
                    .map_err(|_| "expected a whole number".to_owned())?;
                if !(value.is_i64() || value.is_u64()) {
                    return Err("expected a whole number".into());
                }
                check_setting_constraints(property, &value)?;
                Ok(Some(value))
            }
            "number" => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Ok(None);
                }
                let value: Value =
                    serde_json::from_str(trimmed).map_err(|_| "expected a number".to_owned())?;
                if !value.is_number() {
                    return Err("expected a number".into());
                }
                check_setting_constraints(property, &value)?;
                Ok(Some(value))
            }
            _ => Err("unsupported setting type".into()),
        },
    }
}

fn format_number(number: f64) -> String {
    if number.fract() == 0.0 {
        format!("{number:.0}")
    } else {
        format!("{number}")
    }
}

fn setting_display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .map(setting_display)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn next_dropdown_open(current: Option<usize>, index: usize) -> Option<usize> {
    if current == Some(index) {
        None
    } else {
        Some(index)
    }
}

fn setting_hint(property: &Value) -> Option<String> {
    let mut parts = Vec::new();
    let kind = property["type"].as_str().unwrap_or_default();
    if matches!(kind, "number" | "integer") {
        match (property["minimum"].as_f64(), property["maximum"].as_f64()) {
            (Some(min), Some(max)) => {
                parts.push(format!(
                    "Range: {}–{}",
                    format_number(min),
                    format_number(max)
                ));
            }
            (Some(min), None) => parts.push(format!("Minimum: {}", format_number(min))),
            (None, Some(max)) => parts.push(format!("Maximum: {}", format_number(max))),
            (None, None) => {}
        }
    }
    if kind == "array" {
        parts.push("One value per line".into());
    }
    if let Some(default) = property.get("default").filter(|value| !value.is_null()) {
        parts.push(format!("Default: {}", setting_display(default)));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn build_setting_editors(
    properties: &serde_json::Map<String, Value>,
    values: &BTreeMap<String, Value>,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> Vec<SettingEditor> {
    let mut editors = Vec::new();
    for (key, property) in properties {
        let title = property["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(key.as_str())
            .to_owned();
        let description = property["description"]
            .as_str()
            .filter(|description| !description.trim().is_empty())
            .map(str::to_owned);
        let initial = values.get(key).or(property.get("default")).cloned();
        let choices = property["enum"]
            .as_array()
            .filter(|options| !options.is_empty())
            .cloned();
        let kind = if let Some(options) = choices {
            let value = initial
                .filter(|value| options.contains(value))
                .or_else(|| options.first().cloned())
                .unwrap_or(Value::Null);
            SettingKind::Enum { options, value }
        } else {
            match property["type"].as_str().unwrap_or_default() {
                "boolean" => {
                    SettingKind::Bool(initial.as_ref().and_then(Value::as_bool).unwrap_or(false))
                }
                "array" => {
                    let text = initial
                        .as_ref()
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .map(setting_display)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    let area = cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .rows(3)
                            .placeholder("One value per line")
                    });
                    if !text.is_empty() {
                        area.update(cx, |state, cx| state.set_value(text, window, cx));
                    }
                    cx.subscribe(&area, |v, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            v.clear_extension_settings_feedback();
                            cx.notify();
                        }
                    })
                    .detach();
                    SettingKind::Area(area)
                }
                _ => {
                    let text = match initial {
                        Some(Value::String(value)) => value,
                        Some(value) if !value.is_null() => setting_display(&value),
                        _ => String::new(),
                    };
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Default"));
                    if !text.is_empty() {
                        input.update(cx, |state, cx| state.set_value(text, window, cx));
                    }
                    cx.subscribe(&input, |v, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            v.clear_extension_settings_feedback();
                            cx.notify();
                        }
                    })
                    .detach();
                    SettingKind::Text(input)
                }
            }
        };
        editors.push(SettingEditor {
            key: key.clone(),
            title,
            description,
            property: property.clone(),
            kind,
        });
    }
    editors
}

fn collect_setting_values(settings: &ExtensionSettings, cx: &App) -> Result<Value, String> {
    let mut values = serde_json::Map::new();
    for editor in &settings.editors {
        let input = match &editor.kind {
            SettingKind::Text(input) => SettingInput::Text(input.read(cx).value().to_string()),
            SettingKind::Area(input) => SettingInput::Lines(input.read(cx).value().to_string()),
            SettingKind::Bool(value) => SettingInput::Toggle(*value),
            SettingKind::Enum { value, .. } => SettingInput::Enum(value.clone()),
        };
        if let Some(value) = setting_value(&editor.property, input)
            .map_err(|error| format!("{}: {error}", editor.title))?
        {
            values.insert(editor.key.clone(), value);
        }
    }
    Ok(Value::Object(values))
}

fn default_catalog_choices(entry: &Value) -> BTreeMap<String, Vec<String>> {
    let mut choices = BTreeMap::new();
    let recommended = entry["recommended"]["choices"].as_object();
    for group in entry["groups"].as_array().into_iter().flatten() {
        let group_id = text(&group["id"]);
        let options = group["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let min = group["min"].as_u64().unwrap_or(0) as usize;
        let mut selected = if min == options.len() {
            options.iter().map(|option| text(&option["id"])).collect()
        } else {
            Vec::new()
        };
        if let Some(ids) = recommended
            .and_then(|map| map.get(&group_id))
            .and_then(Value::as_array)
        {
            selected = ids.iter().map(text).collect();
        }
        choices.insert(group_id, selected);
    }
    choices
}

/// Keep choices that still exist after a catalog update, falling back to the
/// new defaults (or the first valid options) for groups that became invalid.
fn merge_catalog_choices(
    entry: &Value,
    previous: &BTreeMap<String, Vec<String>>,
) -> BTreeMap<String, Vec<String>> {
    let defaults = default_catalog_choices(entry);
    let mut merged = BTreeMap::new();
    for group in entry["groups"].as_array().into_iter().flatten() {
        let group_id = text(&group["id"]);
        let options: Vec<String> = group["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|option| text(&option["id"]))
            .collect();
        let min = group["min"].as_u64().unwrap_or(0) as usize;
        let max = group["max"]
            .as_u64()
            .map(|value| value as usize)
            .unwrap_or(usize::MAX);
        let default = || defaults.get(&group_id).cloned().unwrap_or_default();
        let selected = if let Some(previous) = previous.get(&group_id) {
            let mut kept = Vec::new();
            for id in previous {
                if kept.len() >= max {
                    break;
                }
                if options.contains(id) && !kept.contains(id) {
                    kept.push(id.clone());
                }
            }
            if kept.len() < min {
                let fallback = default();
                if fallback.len() >= min && fallback.len() <= max {
                    fallback
                } else {
                    options.iter().take(min.min(max)).cloned().collect()
                }
            } else {
                kept
            }
        } else {
            default()
        };
        merged.insert(group_id, selected);
    }
    merged
}

fn default_catalog_selection(engine_id: &str, entry: &Value) -> CatalogSelection {
    CatalogSelection {
        engine_id: engine_id.to_owned(),
        entry_id: text(&entry["id"]),
        entry: entry.clone(),
        choices: default_catalog_choices(entry),
        plan: None,
        message: None,
        error: None,
        busy: false,
    }
}

fn catalog_choice_body(selection: &CatalogSelection) -> Value {
    json!({
        "model": selection.entry_id,
        "choices": selection.choices,
    })
}

fn set_catalog_choice(
    choices: &mut BTreeMap<String, Vec<String>>,
    group: &Value,
    option_id: &str,
    checked: bool,
) {
    let group_id = text(&group["id"]);
    let max = group["max"].as_u64().unwrap_or(1) as usize;
    let selected = choices.entry(group_id).or_default();
    if checked {
        if max == 1 {
            *selected = vec![option_id.to_owned()];
        } else if !selected.iter().any(|id| id == option_id) {
            selected.push(option_id.to_owned());
        }
    } else {
        selected.retain(|id| id != option_id);
    }
}

fn catalog_selection_error(
    entry: &Value,
    choices: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let mut known_groups = BTreeSet::new();
    let mut selected = BTreeSet::new();
    let mut selected_options: Vec<&Value> = Vec::new();
    for group in entry["groups"].as_array().into_iter().flatten() {
        let group_id = text(&group["id"]);
        known_groups.insert(group_id.clone());
        let label = {
            let label = text(&group["label"]);
            if label.is_empty() {
                group_id.clone()
            } else {
                label
            }
        };
        let min = group["min"].as_u64().unwrap_or(0) as usize;
        let max = group["max"].as_u64().unwrap_or(usize::MAX as u64) as usize;
        let ids = choices.get(&group_id).map(Vec::as_slice).unwrap_or(&[]);
        let mut seen = BTreeSet::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                return Some(format!("Duplicate option {id} in {label}."));
            }
            let Some(option) = group["options"]
                .as_array()
                .and_then(|options| options.iter().find(|option| text(&option["id"]) == *id))
            else {
                return Some(format!("Unknown option {id} in {label}."));
            };
            selected.insert(format!("{group_id}.{id}"));
            selected_options.push(option);
        }
        if ids.len() < min || ids.len() > max {
            return Some(if min == max {
                format!("Select exactly {min} option(s) for {label}.")
            } else {
                format!("Select {min}–{max} options for {label}.")
            });
        }
    }
    for group in choices.keys() {
        if !known_groups.contains(group) {
            return Some(format!("Unknown selection group {group}."));
        }
    }
    for option in selected_options {
        let label = text(&option["label"]);
        for required in option["requires"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !selected.contains(required) {
                return Some(format!("{label} requires {required}."));
            }
        }
        for conflict in option["conflicts_with"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if selected.contains(conflict) {
                return Some(format!("{label} conflicts with {conflict}."));
            }
        }
    }
    None
}

fn format_mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

fn extension_inline_error(message: &str, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .line_height(relative(1.45))
        .text_color(cx.theme().danger)
        .child(message.to_owned())
}

fn extension_inline_status(message: &str, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .line_height(relative(1.45))
        .text_color(cx.theme().success)
        .child(message.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModelSort {
    Name,
    Largest,
    Smallest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DiscoverSource {
    HuggingFace,
    PirateFace,
}

pub const DISCOVER_ENGINES: &[(&str, &str)] = &[
    ("llama.cpp", "GGUF (llama.cpp)"),
    ("mlx-lm", "MLX Text"),
    ("mlx-vlm", "MLX Vision"),
    ("whisper.cpp", "Whisper ASR"),
    ("streaming-asr", "Streaming ASR"),
    ("stable-diffusion.cpp", "Image / Video"),
    #[cfg(voice_enabled)]
    ("vllm-omni", "vLLM-Omni Voice"),
    #[cfg(voice_enabled)]
    ("fish-mlx", "Fish MLX Voice (Experimental)"),
];

#[derive(Clone, Default)]
pub struct RuntimeInstallState {
    pub running: bool,
    pub phase: String,
    pub percent: Option<f64>,
    pub error: Option<String>,
    pub done: bool,
    pub binary: Option<String>,
}

pub struct ManageState {
    pub library_path: Entity<InputState>,
    pub remove_projector: Option<(String, String)>,
    pub projector_search: Option<crate::domains::models::library::ProjectorSearch>,
    pub vllm_editor: Option<crate::domains::models::vllm::Editor>,
    pub archive_filter: Entity<InputState>,
    pub archive_languages: bool,
    pub archive_category: Option<String>,
    pub archive_language: Option<String>,
    pub archive_remove: Option<(&'static str, String)>,
    pub knowledge_import_open: bool,
    pub knowledge_importing: bool,
    pub knowledge_name: Entity<InputState>,
    pub knowledge_path: Entity<InputState>,
    pub knowledge_license: Entity<InputState>,
    pub registry_url: Entity<InputState>,
    pub registry_hosts: Entity<InputState>,
    pub hub_public: bool,
    pub hub_popular: bool,
    pub hub_skip_projector: std::collections::HashSet<String>,
    pub hub_skip_draft: std::collections::HashSet<String>,
    pub hub_acknowledged: std::collections::HashSet<String>,
    pub recommended_skip_companions: std::collections::HashSet<String>,
    pub recommended_skip_drafts: std::collections::HashSet<String>,
    pub model_filter: Entity<InputState>,
    pub model_sort: ModelSort,
    pub deleting_model: Option<String>,
    pub adapters: Vec<Value>,
    pub deleting_adapter: Option<String>,
    pub discover_source: DiscoverSource,
    pub discover_engine: &'static str,
    pub hf_token_input: Entity<InputState>,
    pub hf_token_source: String,
    pub hf_access_requests: Vec<Value>,
    pub hf_checking: bool,
    pub pirate: crate::domains::models::pirate::Form,
    pub voice_setup: crate::domains::voice::setup::State,
    pub integration_status: std::collections::HashMap<(String, bool, String), (Value, Value)>,
    pub extension_recipes: Vec<Value>,
    pub extension_installed: Vec<Value>,
    pub extension_selected: Option<String>,
    pub extension_active: Option<String>,
    pub extension_request: u64,
    pub extension_loading: bool,
    pub extension_error: Option<String>,
    pub extension_install: ExtensionInstallForm,
    pub extension_settings_request: u64,
    pub extension_settings: Option<ExtensionSettings>,
    pub extension_settings_open: Option<usize>,
    pub extension_settings_focus: FocusHandle,
    pub extension_downloads: ExtensionDownloads,
    pub runtime_updates: Option<String>,
    pub runtime_update_data: Value,
    pub runtime_checking: bool,
    pub runtime_installs: std::collections::HashMap<String, RuntimeInstallState>,
    pub system_runtimes: bool,
    pub toolchain: Value,
    pub toolchain_error: Option<String>,
    pub hardware: Value,
    pub loading: bool,
    pub error: Option<String>,
    pub models_loading: bool,
    pub discover_results: Value,
    pub discover_for_engine: String,
    pub discover_query: String,
    pub discover_has_searched: bool,
    pub discover_loading: bool,
    pub discover_error: Option<String>,
    pub discover_request: u64,
    pub discover_suggested_loading: bool,
    pub hub_files: std::collections::HashMap<String, Value>,
    pub hub_expanded: Option<String>,
    pub hub_files_loading: Option<String>,
    pub hub_files_error: Option<String>,
    pub descriptions: std::collections::HashMap<String, String>,
    pub description_open: Option<String>,
    pub description_loading: Option<String>,
    pub access_requests: Vec<Value>,
    pub access_loaded: bool,
    pub access_loading: bool,
    pub access_error: Option<String>,
    pub access_request: u64,
    pub setups: Vec<Value>,
    pub setups_loaded: bool,
    pub setups_error: Option<String>,
    pub setups_stale: bool,
    pub downloads_stale: bool,
    pub setup_error: Option<String>,
    pub setups_in_flight: bool,
    pub last_setup_poll: Option<std::time::Instant>,
    pub build_logs: Vec<String>,
    pub build_progress: Value,
    pub build_running: bool,
    pub build_error: Option<String>,
    pub build_hints: Vec<String>,
    pub build_id: Option<String>,
    pub build_trusted: bool,
    /// Assign the finished build to this model alone.
    pub build_model: Option<String>,
    pub build_error_plan: Option<String>,
}

impl ManageState {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let library_path =
            cx.new(|cx| InputState::new(window, cx).placeholder("Folder path on this host"));
        cx.subscribe(&library_path, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let archive_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter by title, category or language…")
        });
        cx.subscribe(&archive_filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let registry_url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.org/index.json"));
        let registry_hosts =
            cx.new(|cx| InputState::new(window, cx).placeholder("downloads.example.org"));
        let knowledge_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Collection name"));
        let knowledge_path = cx
            .new(|cx| InputState::new(window, cx).placeholder("Folder or file path on this host"));
        let knowledge_license =
            cx.new(|cx| InputState::new(window, cx).placeholder("Licence or terms (optional)"));
        for input in [&knowledge_name, &knowledge_path, &knowledge_license] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        let model_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter models…"));
        cx.subscribe(&model_filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let hf_token_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("hf_…").masked(true));
        cx.subscribe(&hf_token_input, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let pirate = crate::domains::models::pirate::Form::new(window, cx);
        let extension_install = ExtensionInstallForm::new(window, cx);
        let state = Self {
            library_path,
            remove_projector: None,
            projector_search: None,
            vllm_editor: None,
            archive_filter,
            archive_languages: false,
            archive_category: None,
            archive_language: None,
            archive_remove: None,
            knowledge_import_open: false,
            knowledge_importing: false,
            knowledge_name,
            knowledge_path,
            knowledge_license,
            registry_url,
            registry_hosts,
            hub_public: false,
            hub_popular: false,
            hub_skip_projector: Default::default(),
            hub_skip_draft: Default::default(),
            hub_acknowledged: Default::default(),
            recommended_skip_companions: Default::default(),
            recommended_skip_drafts: Default::default(),
            model_filter,
            model_sort: ModelSort::Largest,
            deleting_model: None,
            adapters: Vec::new(),
            deleting_adapter: None,
            discover_source: DiscoverSource::HuggingFace,
            discover_engine: "llama.cpp",
            hf_token_input,
            hf_token_source: "none".into(),
            hf_access_requests: Vec::new(),
            hf_checking: false,
            pirate,
            integration_status: Default::default(),
            extension_recipes: Vec::new(),
            extension_installed: Vec::new(),
            extension_selected: None,
            extension_active: None,
            extension_request: 0,
            extension_loading: false,
            extension_error: None,
            extension_install,
            extension_settings_request: 0,
            extension_settings: None,
            extension_settings_open: None,
            extension_settings_focus: cx.focus_handle(),
            extension_downloads: Default::default(),
            runtime_updates: None,
            runtime_update_data: Value::Null,
            runtime_checking: false,
            runtime_installs: Default::default(),
            system_runtimes: false,
            toolchain: Value::Null,
            toolchain_error: None,
            hardware: Value::Null,
            loading: false,
            error: None,
            models_loading: false,
            discover_results: Value::Null,
            discover_for_engine: String::new(),
            discover_query: String::new(),
            discover_has_searched: false,
            discover_loading: false,
            discover_error: None,
            discover_request: 0,
            discover_suggested_loading: false,
            hub_files: Default::default(),
            hub_expanded: None,
            hub_files_loading: None,
            hub_files_error: None,
            descriptions: Default::default(),
            description_open: None,
            description_loading: None,
            access_requests: Vec::new(),
            access_loaded: false,
            access_loading: false,
            access_error: None,
            access_request: 0,
            setups: Vec::new(),
            setups_loaded: false,
            setups_error: None,
            setups_stale: false,
            downloads_stale: false,
            setup_error: None,
            setups_in_flight: false,
            last_setup_poll: None,
            voice_setup: Default::default(),
            build_logs: Vec::new(),
            build_progress: Value::Null,
            build_running: false,
            build_error: None,
            build_hints: Vec::new(),
            build_id: None,
            build_trusted: false,
            build_model: None,
            build_error_plan: None,
        };
        for input in [
            &state.extension_install.executable,
            &state.extension_install.native_executable,
            &state.extension_install.engine_dir,
            &state.extension_install.model,
            &state.extension_install.model_path,
        ] {
            cx.subscribe(input, |v, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    v.manage.extension_install.reset_review();
                    cx.notify();
                }
            })
            .detach();
        }
        state
    }

    pub fn reset_extensions(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.extension_recipes.clear();
        self.extension_installed.clear();
        self.extension_selected = None;
        self.extension_active = None;
        self.extension_request = self.extension_request.wrapping_add(1);
        self.extension_loading = false;
        self.extension_error = None;
        self.extension_install.clear_inputs(window, cx);
        self.extension_settings_request = self.extension_settings_request.wrapping_add(1);
        self.extension_settings = None;
        self.extension_settings_open = None;
        self.extension_downloads = Default::default();
    }

    pub fn open_archive(
        &mut self,
        changed_page: bool,
        data: &Value,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.archive_remove = None;
        if changed_page {
            self.archive_filter
                .update(cx, |input, cx| input.set_value("", w, cx));
            self.archive_languages = false;
            self.archive_category = None;
            self.archive_language = None;
        }
        if let Some(registry) = data.get("registry_settings") {
            self.registry_url.update(cx, |input, cx| {
                input.set_value(text(&registry["url"]), w, cx)
            });
            let hosts = panels::entries(&registry["download_hosts"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            self.registry_hosts
                .update(cx, |input, cx| input.set_value(hosts, w, cx));
        }
    }
}

/// Read a `text/event-stream` progress response, forwarding each JSON payload
/// to `events`. Returns an error for transport failures or terminal error
/// events so callers can surface it inline.
async fn read_progress_events(
    api: &Daemon,
    path: &str,
    body: Value,
    events: futures::channel::mpsc::UnboundedSender<Value>,
) -> anyhow::Result<()> {
    use futures::StreamExt;
    let response = checked(
        api.request(Method::POST, path)
            .header("accept", "text/event-stream")
            .json(&body),
    )
    .await?;
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let terminal = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buffer.find('\n') {
            let line = buffer[..pos].trim_end_matches('\r').to_owned();
            buffer.drain(..=pos);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if let Ok(payload) = serde_json::from_str::<Value>(data) {
                let done = payload["done"] == true;
                let error = payload["error"].as_str().map(str::to_owned);
                let _ = events.unbounded_send(payload);
                if done {
                    if let Some(error) = error {
                        return Err(anyhow::anyhow!(error));
                    }
                    return Ok(());
                }
            }
        }
    }
    if !terminal {
        anyhow::bail!("The host closed the progress stream before it finished.");
    }
    Ok(())
}

pub(crate) fn progress_event_label(event: &Value) -> String {
    if let Some(message) = event["message"]
        .as_str()
        .filter(|message| !message.trim().is_empty())
    {
        return message.to_owned();
    }
    let phase = event["phase"].as_str().unwrap_or_default();
    match phase {
        "download" => {
            let bytes = event["bytes"].as_u64().unwrap_or_default();
            let total = event["total"].as_u64();
            let pct = event["percent"].as_f64().or_else(|| {
                total
                    .filter(|total| *total > 0)
                    .map(|total| bytes as f64 / total as f64 * 100.0)
            });
            match (total, pct) {
                (Some(total), Some(pct)) => format!(
                    "Downloading {} / {} · {:.0}%",
                    crate::domains::models::downloads::format_bytes(bytes),
                    crate::domains::models::downloads::format_bytes(total),
                    pct
                ),
                _ => format!(
                    "Downloading {}",
                    crate::domains::models::downloads::format_bytes(bytes)
                ),
            }
        }
        "discover" => "Checking for an installed runtime…".to_owned(),
        "resolve" => "Resolving release…".to_owned(),
        "extract" => "Extracting the release archive…".to_owned(),
        "hash" => "Verifying download integrity…".to_owned(),
        "build" => "Building from source…".to_owned(),
        "install" => "Installing artifacts…".to_owned(),
        "log" => "Compiling…".to_owned(),
        "skip" => "Already present on disk".to_owned(),
        "start" => "Starting download…".to_owned(),
        "warning" => "Notice".to_owned(),
        "paused" => "Paused".to_owned(),
        "done" => "Complete".to_owned(),
        "error" => "Failed".to_owned(),
        other if !other.is_empty() => other.replace('_', " "),
        _ => "Working…".to_owned(),
    }
}

impl Desktop {
    #[allow(dead_code)]
    fn spawn_progress_stream<F>(
        &mut self,
        path: String,
        body: Value,
        on_event: F,
        cx: &mut Context<Self>,
    ) where
        F: Fn(&mut Desktop, &Value) + 'static,
    {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Value>();
        let task = self.runtime.spawn(async move {
            if let Err(error) = read_progress_events(&client, &path, body, tx.clone()).await {
                let message = format!("{error:#}");
                let _ = tx.unbounded_send(json!({
                    "phase": "error",
                    "message": message,
                    "error": message,
                    "done": true,
                }));
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let _ = this.update(cx, |view, cx| {
                    if view.connection_generation == generation {
                        on_event(view, &event);
                        cx.notify();
                    }
                });
            }
            let _ = task.await;
        })
        .detach();
    }

    pub(crate) fn discover_load(
        &mut self,
        query: String,
        has_searched: bool,
        cx: &mut Context<Self>,
    ) {
        let engine = self.manage.discover_engine;
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        self.manage.discover_request = self.manage.discover_request.wrapping_add(1);
        let request = self.manage.discover_request;
        self.manage.discover_loading = true;
        self.manage.discover_error = None;
        if has_searched {
            self.manage.discover_has_searched = true;
            self.manage.discover_query = query.clone();
            self.manage.discover_suggested_loading = false;
        } else {
            self.manage.discover_suggested_loading = true;
            self.manage.discover_has_searched = false;
            self.manage.discover_query.clear();
        }
        let task = self.runtime.spawn(async move {
            let response = checked(
                client
                    .request(Method::GET, "/api/v1/huggingface/models")
                    .query(&[("q", query.as_str()), ("engine", engine), ("limit", "100")]),
            )
            .await?;
            let mut hits: Value = response.json().await?;
            hits["engine"] = json!(engine);
            anyhow::Ok(hits)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation || v.manage.discover_request != request {
                    return;
                }
                v.manage.discover_loading = false;
                v.manage.discover_suggested_loading = false;
                match result {
                    Ok(hits) => {
                        v.manage.discover_for_engine = engine.to_owned();
                        v.manage.discover_results = hits;
                        v.manage.discover_error = None;
                    }
                    Err(error) => {
                        v.manage.discover_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn discover_set_engine(&mut self, engine: &'static str, cx: &mut Context<Self>) {
        if self.manage.discover_engine == engine && !self.manage.discover_results.is_null() {
            return;
        }
        self.manage.discover_engine = engine;
        self.manage.hub_expanded = None;
        self.manage.hub_files_error = None;
        self.manage.description_open = None;
        self.manage.discover_results = Value::Null;
        self.manage.discover_for_engine.clear();
        self.manage.discover_has_searched = false;
        if engine == "stable-diffusion.cpp" {
            self.sdcpp_refresh_catalog(cx);
        } else {
            self.discover_load(String::new(), false, cx);
        }
    }

    pub(crate) fn toggle_hub_repo(&mut self, repo: String, engine: &str, cx: &mut Context<Self>) {
        if self.manage.hub_expanded.as_deref() == Some(repo.as_str()) {
            self.manage.hub_expanded = None;
            self.manage.hub_files_error = None;
            cx.notify();
            return;
        }
        self.manage.hub_expanded = Some(repo.clone());
        self.manage.hub_files_error = None;
        self.manage.description_open = None;
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            self.manage.hub_files_error = Some("Connect to a host to list model files.".into());
            cx.notify();
            return;
        };
        if engine == "llama.cpp" || engine == "whisper.cpp" {
            if self.manage.hub_files.contains_key(&repo) {
                cx.notify();
                return;
            }
            let generation = self.connection_generation;
            self.manage.hub_files_loading = Some(repo.clone());
            let fetch_repo = repo.clone();
            let engine = engine.to_owned();
            let task = self.runtime.spawn(async move {
                let (files, hardware, trust) = tokio::join!(
                    crate::domains::models::requests::hub_files(&client, &fetch_repo, &engine),
                    crate::workspace::get(&client, "/api/v1/hardware"),
                    crate::domains::models::requests::hub_trust(&client, &fetch_repo),
                );
                let mut data = files?;
                if let Ok(hw) = hardware {
                    data["hardware"] = hw;
                }
                data["trust"] = trust.unwrap_or(Value::Null);
                data["engine"] = json!(engine);
                anyhow::Ok(data)
            });
            cx.spawn(async move |this, cx| {
                let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation != generation {
                        return;
                    }
                    if v.manage.hub_files_loading.as_deref() == Some(repo.as_str()) {
                        v.manage.hub_files_loading = None;
                    }
                    match result {
                        Ok(data) => {
                            v.manage.hub_files.insert(repo.clone(), data);
                        }
                        Err(error) => {
                            v.manage.hub_files_error = Some(format!("{error:#}"));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            if self
                .manage
                .hub_files
                .get(&repo)
                .is_some_and(|data| data["trust"].is_object())
            {
                cx.notify();
                return;
            }
            let generation = self.connection_generation;
            self.manage.hub_files_loading = Some(repo.clone());
            let fetch_repo = repo.clone();
            let task = self.runtime.spawn(async move {
                let hardware = crate::workspace::get(&client, "/api/v1/hardware")
                    .await
                    .unwrap_or(Value::Null);
                let trust = crate::domains::models::requests::hub_trust(&client, &fetch_repo)
                    .await
                    .unwrap_or(Value::Null);
                anyhow::Ok(json!({ "repo_id": fetch_repo, "hardware": hardware, "trust": trust }))
            });
            cx.spawn(async move |this, cx| {
                let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation != generation {
                        return;
                    }
                    if v.manage.hub_files_loading.as_deref() == Some(repo.as_str()) {
                        v.manage.hub_files_loading = None;
                    }
                    match result {
                        Ok(data) => {
                            v.manage.hub_files.insert(repo.clone(), data);
                        }
                        Err(error) => {
                            v.manage.hub_files_error = Some(format!("{error:#}"));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn toggle_hub_description(&mut self, repo: String, cx: &mut Context<Self>) {
        if self.manage.description_open.as_deref() == Some(repo.as_str()) {
            self.manage.description_open = None;
            cx.notify();
            return;
        }
        self.manage.description_open = Some(repo.clone());
        if self.manage.descriptions.contains_key(&repo) {
            cx.notify();
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            cx.notify();
            return;
        };
        let generation = self.connection_generation;
        self.manage.description_loading = Some(repo.clone());
        let fetch_repo = repo.clone();
        let task = self.runtime.spawn(async move {
            let (owner, name) = fetch_repo
                .split_once('/')
                .ok_or_else(|| anyhow::anyhow!("Expected owner/repo"))?;
            let path = format!(
                "/api/v1/huggingface/models/{}/{}/description",
                crate::workspace::segment(owner)?,
                crate::workspace::segment(name)?
            );
            let data = crate::workspace::get(&client, &path).await?;
            anyhow::Ok(data["description"].as_str().unwrap_or_default().to_owned())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                if v.manage.description_loading.as_deref() == Some(repo.as_str()) {
                    v.manage.description_loading = None;
                }
                let text = match result {
                    Ok(description) => description,
                    Err(error) => format!("Could not load the description: {error:#}"),
                };
                v.manage.descriptions.insert(repo.clone(), text);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn load_access_requests(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        self.manage.access_request = self.manage.access_request.wrapping_add(1);
        let request = self.manage.access_request;
        self.manage.access_loading = true;
        let task = self.runtime.spawn(async move {
            let data = crate::workspace::get(&client, "/api/v1/huggingface/access").await?;
            anyhow::Ok(entries(&data["data"]).to_vec())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation || v.manage.access_request != request {
                    return;
                }
                v.manage.access_loading = false;
                v.manage.access_loaded = true;
                match result {
                    Ok(list) => {
                        v.manage.access_requests = list;
                        v.manage.access_error = None;
                    }
                    Err(error) => v.manage.access_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn check_access_request(&mut self, repo: Option<String>, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        self.manage.access_request = self.manage.access_request.wrapping_add(1);
        let request = self.manage.access_request;
        self.manage.access_loading = true;
        self.manage.access_error = None;
        let body = match &repo {
            Some(repo) => json!({ "repo_id": repo }),
            None => json!({}),
        };
        let task = self.runtime.spawn(async move {
            let response = checked(
                client
                    .request(Method::POST, "/api/v1/huggingface/access/check")
                    .json(&body),
            )
            .await?
            .json::<Value>()
            .await?;
            Ok::<_, anyhow::Error>(entries(&response["data"]).to_vec())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation || v.manage.access_request != request {
                    return;
                }
                v.manage.access_loading = false;
                match result {
                    Ok(list) => {
                        v.manage.access_requests = list;
                        v.manage.access_error = None;
                    }
                    Err(error) => v.manage.access_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn add_access_request(&mut self, repo: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        self.manage.access_error = None;
        let task = self.runtime.spawn(async move {
            let response = checked(
                client
                    .request(Method::POST, "/api/v1/huggingface/access")
                    .json(&json!({ "repo_id": repo })),
            )
            .await?
            .json::<Value>()
            .await?;
            Ok::<_, anyhow::Error>(entries(&response["data"]).to_vec())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(list) => {
                        v.manage.access_requests = list;
                        v.manage.access_loaded = true;
                        v.manage.access_error = None;
                    }
                    Err(error) => v.manage.access_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn remove_access_request(&mut self, repo: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let trimmed = repo.trim().trim_start_matches('/').to_owned();
        let parts: Vec<&str> = trimmed.split('/').collect();
        if parts.len() != 2
            || parts.iter().any(|part| {
                part.is_empty()
                    || *part == "."
                    || *part == ".."
                    || !part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
            })
        {
            self.manage.access_error = Some("Invalid repository name.".into());
            cx.notify();
            return;
        }
        let generation = self.connection_generation;
        self.manage.access_error = None;
        let task = self.runtime.spawn(async move {
            let response = checked(client.request(
                Method::DELETE,
                &format!("/api/v1/huggingface/access/{trimmed}"),
            ))
            .await?
            .json::<Value>()
            .await?;
            Ok::<_, anyhow::Error>(entries(&response["data"]).to_vec())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(list) => {
                        v.manage.access_requests = list;
                        v.manage.access_error = None;
                    }
                    Err(error) => v.manage.access_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn load_setups(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        if self.manage.setups_in_flight {
            return;
        }
        let generation = self.connection_generation;
        self.manage.setups_in_flight = true;
        self.manage.last_setup_poll = Some(std::time::Instant::now());
        let task = self.runtime.spawn(async move {
            let data = crate::workspace::get(&client, "/api/v1/recommendations/setups").await?;
            anyhow::Ok(entries(&data["data"]).to_vec())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                v.manage.setups_in_flight = false;
                v.manage.setups_loaded = true;
                match result {
                    Ok(list) => {
                        let newly_completed = list.iter().any(|setup| {
                            setup["status"] == "completed"
                                && v.manage.setups.iter().any(|old| {
                                    old["id"] == setup["id"] && old["status"] != "completed"
                                })
                        });
                        v.manage.setups = list;
                        v.manage.setups_error = None;
                        v.manage.setups_stale = false;
                        if newly_completed {
                            v.pending_model_refresh = true;
                            if !v.busy && !v.polling {
                                v.polling = v.jobs.send(Job::Poll(session::Poll::Models)).is_ok();
                            }
                        }
                    }
                    Err(error) => {
                        v.manage.setups_stale = true;
                        v.manage.setups_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn cancel_setup(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let Ok(segment) = crate::workspace::segment(&id).map(str::to_owned) else {
            self.manage.setup_error = Some("Invalid setup identifier.".into());
            cx.notify();
            return;
        };
        let generation = self.connection_generation;
        self.manage.setup_error = None;
        let task = self.runtime.spawn(async move {
            checked(
                client
                    .request(
                        Method::POST,
                        &format!("/api/v1/recommendations/setups/{segment}/cancel"),
                    )
                    .json(&json!({})),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        v.notice =
                            "Recommendation setup cancelled; completed downloads were kept.".into();
                        v.load_setups(cx);
                    }
                    Err(error) => v.manage.setup_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn install_runtime_target(
        &mut self,
        engine: &'static str,
        target: Option<String>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let key = format!("{engine}:{}", target.as_deref().unwrap_or("selected"));
        if self
            .manage
            .runtime_installs
            .get(&key)
            .is_some_and(|state| state.running)
        {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        let initial = RuntimeInstallState {
            running: true,
            phase: "Checking for an installed runtime…".into(),
            ..Default::default()
        };
        self.manage.runtime_installs.insert(key.clone(), initial);
        self.manage.error = None;
        let path = format!("/api/v1/engines/{engine}/ensure?stream=true");
        let body = json!({ "target": target, "force": force });
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Value>();
        let task = self.runtime.spawn(async move {
            if let Err(error) = read_progress_events(&client, &path, body, tx.clone()).await {
                let message = format!("{error:#}");
                let _ = tx.unbounded_send(json!({
                    "phase": "error",
                    "message": message,
                    "error": message,
                    "done": true,
                }));
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation != generation {
                        return;
                    }
                    let done = event["done"] == true;
                    let failed = event["error"]
                        .as_str()
                        .or_else(|| {
                            (event["phase"] == "error")
                                .then(|| event["message"].as_str())
                                .flatten()
                        })
                        .map(str::to_owned);
                    if let Some(state) = v.manage.runtime_installs.get_mut(&key) {
                        state.phase = progress_event_label(&event);
                        if let Some(percent) = event["percent"].as_f64() {
                            state.percent = Some(percent);
                        }
                        if let Some(error) = failed {
                            state.running = false;
                            state.error = Some(error);
                            state.done = true;
                        } else if done {
                            state.running = false;
                            state.done = true;
                            state.percent = Some(100.0);
                            state.binary = event["result"]["binary"].as_str().map(str::to_owned);
                            state.phase = "Ready".into();
                        }
                    }
                    if done {
                        let failed = v
                            .manage
                            .runtime_installs
                            .get(&key)
                            .is_some_and(|state| state.error.is_some());
                        if !failed {
                            v.notice = format!("{engine} runtime ready.");
                        }
                    }
                    cx.notify();
                });
            }
            let _ = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                if let Some(state) = v.manage.runtime_installs.get_mut(&key)
                    && state.running
                {
                    state.running = false;
                    if !state.done && state.error.is_none() {
                        state.error = Some("Install stream ended unexpectedly.".into());
                    }
                }
                if v.page == Page::Runtimes && !v.busy {
                    v.start(Job::Work(Command::Visit(Page::Runtimes)));
                } else if v.page == Page::Downloads || v.download_tracker.expanded {
                    v.start(Job::Refresh);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn load_toolchain(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let generation = self.connection_generation;
        self.manage.toolchain_error = None;
        let task = self.runtime.spawn(async move {
            let toolchain = async {
                let response = checked(
                    client
                        .request(Method::GET, "/api/v1/toolchain")
                        .query(&[("custom_runtimes", "true")]),
                )
                .await?;
                response.json::<Value>().await.map_err(anyhow::Error::from)
            };
            let hardware = crate::workspace::get(&client, "/api/v1/hardware");
            let (toolchain, hardware) = tokio::join!(toolchain, hardware);
            anyhow::Ok((toolchain?, hardware.unwrap_or(Value::Null)))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                match result {
                    Ok((data, hardware)) => {
                        v.manage.toolchain = data;
                        if !hardware.is_null() {
                            v.manage.hardware = hardware;
                        }
                    }
                    Err(error) => v.manage.toolchain_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn start_build_stream(&mut self, mut plan: Value, cx: &mut Context<Self>) {
        if self.manage.build_running || self.busy {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let hardware = if self.manage.hardware.is_object() {
            &self.manage.hardware
        } else {
            &self.panel["hardware"]
        };
        let platform =
            crate::domains::models::requests::build_platform(hardware).unwrap_or_default();
        if let Value::Object(map) = &mut plan {
            map.insert("platform".into(), json!(platform));
            map.remove("trusted");
        }
        let model = self.manage.build_model.clone();
        let mut path = "/api/v1/runtimes/build?stream=true".to_owned();
        if let Some(model) = &model {
            let mut url = reqwest::Url::parse("http://host/").expect("a fixed URL parses");
            url.query_pairs_mut().append_pair("model_id", model);
            path.push_str(&format!("&{}", url.query().unwrap_or_default()));
        }
        let mut assigned = false;
        let platform = plan;
        let generation = self.connection_generation;
        self.manage.build_running = true;
        self.manage.build_error = None;
        self.manage.build_hints.clear();
        self.manage.build_id = None;
        self.manage.build_progress = json!({"phase":"build","message":"Starting source build…"});
        self.manage.build_logs.clear();
        self.manage.build_error_plan = None;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Value>();
        let task = self.runtime.spawn(async move {
            if let Err(error) = read_progress_events(&client, &path, platform, tx.clone()).await {
                let message = format!("{error:#}");
                let _ = tx.unbounded_send(json!({
                    "phase": "error",
                    "message": message,
                    "error": message,
                    "done": true,
                }));
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                assigned |= event["done"] == true && event["result"]["model_id"].is_string();
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation != generation {
                        return;
                    }
                    let phase = event["phase"].as_str().unwrap_or_default();
                    if phase == "log" {
                        if let Some(line) = event["message"].as_str() {
                            v.manage.build_logs.push(line.to_owned());
                            if v.manage.build_logs.len() > 600 {
                                let excess = v.manage.build_logs.len() - 600;
                                v.manage.build_logs.drain(..excess);
                            }
                        }
                        v.manage.build_progress = json!({
                            "phase": "build",
                            "message": "Compiling…",
                            "percent": event["percent"].clone(),
                        });
                    } else if phase == "build"
                        && let Some(build_id) = event["result"]["build_id"].as_str()
                    {
                        v.manage.build_id = Some(build_id.to_owned());
                        v.manage.build_progress = event.clone();
                    } else if phase == "error" {
                        let report = &event["result"];
                        let message = report["message"]
                            .as_str()
                            .or_else(|| event["error"].as_str())
                            .or_else(|| event["message"].as_str())
                            .unwrap_or("Source build failed")
                            .to_owned();
                        v.manage.build_error = Some(message);
                        v.manage.build_hints = entries(&report["hints"])
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect();
                        if let Some(excerpt) = report["log_excerpt"].as_str()
                            && !excerpt.trim().is_empty()
                        {
                            for line in excerpt.lines() {
                                v.manage.build_logs.push(line.to_owned());
                            }
                        }
                        if let Some(step) = report["step"].as_str() {
                            v.manage.build_error_plan = Some(format!("Failed during: {step}"));
                        }
                        v.manage.build_running = false;
                        v.manage.build_progress = event.clone();
                    } else {
                        if let Some(message) = event["message"].as_str()
                            && phase != "warning"
                        {
                            v.manage.build_logs.push(message.to_owned());
                        }
                        v.manage.build_progress = event.clone();
                        if event["done"] == true {
                            v.manage.build_running = false;
                            v.manage.build_progress = event.clone();
                        }
                    }
                    cx.notify();
                });
            }
            let _ = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                if v.manage.build_running {
                    v.manage.build_running = false;
                    if v.manage.build_error.is_none() {
                        v.manage.build_error =
                            Some("The host closed the build stream before it finished.".into());
                    }
                }
                if v.manage.build_error.is_none() {
                    v.manage.build_error_plan = None;
                    v.finish_build(model.filter(|_| assigned));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Report a finished build, and load the model that was waiting for it.
    pub(crate) fn finish_build(&mut self, assigned: Option<String>) {
        let Some(model) = assigned else {
            self.notice = "Source build finished and the runtime is active.".into();
            return;
        };
        self.manage.build_model = None;
        // Still showing as failed means nothing else was loaded meanwhile.
        let waiting = self
            .model_error
            .as_ref()
            .is_some_and(|failure| failure.model == model);
        if waiting && self.model_operation.is_none() && !self.streaming {
            self.start(Job::Work(Command::Load(model.clone())));
        }
        // Starting a load clears the notice.
        self.notice = format!(
            "Source build finished and assigned to {}.",
            crate::ember::model_name(&model)
        );
    }

    pub(crate) fn cancel_build_stream(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            return;
        };
        let Some(build_id) = self.manage.build_id.clone() else {
            return;
        };
        let generation = self.connection_generation;
        let task = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::POST, "/api/v1/runtimes/build/cancel")
                    .json(&json!({"build_id": build_id})),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        v.manage.build_running = false;
                        v.manage.build_progress =
                            json!({"phase":"cancelled","message":"Build cancelled"});
                        v.notice = "Source build cancelled.".into();
                    }
                    Err(error) => v.manage.build_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn load_library_extras(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.adapters_request = self.adapters_request.wrapping_add(1);
        let request = self.adapters_request;
        let handle = self.runtime.spawn(async move {
            let adapters = checked(client.request(Method::GET, "/api/v1/adapters"))
                .await
                .ok();
            let adapters = match adapters {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().cloned())
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let token = checked(client.request(Method::GET, "/api/v1/huggingface/token"))
                .await
                .ok();
            let token_source = match token {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["source"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "none".into()),
                None => "none".into(),
            };
            let hardware = crate::workspace::get(&client, "/api/v1/hardware")
                .await
                .unwrap_or(Value::Null);
            let access = checked(client.request(Method::GET, "/api/v1/huggingface/access"))
                .await
                .ok();
            let access_requests = match access {
                Some(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().cloned())
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            (adapters, token_source, hardware, access_requests)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((list, token_source, hardware, access_requests)) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation == host {
                        v.manage.hf_token_source = token_source;
                        if hardware.is_object() {
                            v.manage.hardware = hardware;
                        }
                        v.manage.hf_access_requests = access_requests.clone();
                        v.manage.access_requests = access_requests;
                        v.manage.access_loaded = true;
                    }
                    if v.apply_adapters(host, request, list) {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn apply_adapters(&mut self, host: u64, request: u64, adapters: Vec<Value>) -> bool {
        if host != self.connection_generation || request != self.adapters_request {
            return false;
        }
        self.manage.adapters = adapters;
        true
    }

    pub fn delete_model_from_disk(&mut self, model_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.manage.deleting_model = None;
        self.manage.loading = true;
        self.manage.error = None;
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::DELETE, "/api/v1/models")
                    .json(&json!({ "model_id": model_id })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.loading = false;
                match result {
                    Ok(()) => {
                        v.notice = "Model deleted from disk.".into();
                        v.start(Job::Refresh);
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn register_adapter_kind(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = pick.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |v, cx| {
                    let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
                        return;
                    };
                    let path_str = path.display().to_string();
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("adapter")
                        .to_owned();
                    let handle = v.runtime.spawn(async move {
                        checked(
                            client
                                .request(Method::POST, "/api/v1/adapters/register")
                                .json(&json!({ "kind": kind, "name": name, "path": path_str })),
                        )
                        .await?;
                        anyhow::Ok(())
                    });
                    cx.spawn(async move |this, cx| {
                        let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
                        let _ = this.update(cx, |v, cx| {
                            match res {
                                Ok(()) => {
                                    v.notice = "Adapter registered.".into();
                                    v.load_library_extras(cx);
                                }
                                Err(e) => v.manage.error = Some(format!("{e:#}")),
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                });
            }
        })
        .detach();
    }

    pub fn delete_adapter(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::POST, "/api/v1/adapters/forget")
                    .json(&json!({ "id": id })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(())) = handle.await {
                let _ = this.update(cx, |v, cx| {
                    v.load_library_extras(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn load_extension_recipes(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.manage.extension_request = self.manage.extension_request.wrapping_add(1);
        let request = self.manage.extension_request;
        self.manage.extension_loading = true;
        self.manage.extension_error = None;
        self.manage.extension_downloads.error = None;
        let handle = self.runtime.spawn(async move {
            let recipes = async {
                let response = checked(client.request(Method::GET, "/api/v1/engines/recipes"))
                    .await
                    .map_err(|error| format!("Could not load extension recipes: {error:#}"))?;
                let data = response
                    .json::<Value>()
                    .await
                    .map_err(|error| format!("Could not read extension recipes: {error}"))?;
                Ok::<_, String>(parse_recipes_response(&data))
            }
            .await;
            let installed = async {
                let response = checked(client.request(Method::GET, "/api/v1/engines"))
                    .await
                    .map_err(|error| format!("Could not load installed engines: {error:#}"))?;
                let data = response
                    .json::<Value>()
                    .await
                    .map_err(|error| format!("Could not read installed engines: {error}"))?;
                Ok::<_, String>(parse_installed_response(&data))
            }
            .await;
            let installed_ok = installed.is_ok();
            let download_engines = match &installed {
                Ok(manifests) => {
                    let mut downloads = Vec::new();
                    let mut failure = None;
                    for manifest in manifests {
                        let id = text(&manifest["id"]);
                        let path = format!("/api/v1/engines/{id}/models/catalog");
                        let response = match checked(client.request(Method::GET, &path)).await {
                            Ok(response) => response,
                            Err(error) => {
                                failure = Some(format!(
                                    "Could not load model catalog for {id}: {error:#}"
                                ));
                                break;
                            }
                        };
                        let data = match response.json::<Value>().await {
                            Ok(data) => data,
                            Err(error) => {
                                failure =
                                    Some(format!("Could not read model catalog for {id}: {error}"));
                                break;
                            }
                        };
                        let mut manifest = manifest.clone();
                        manifest["models"] = json!({
                            "catalog": data["catalog"].as_array().cloned().unwrap_or_default()
                        });
                        downloads.push(manifest);
                    }
                    match failure {
                        Some(error) => Err(error),
                        None => Ok(downloads),
                    }
                }
                Err(error) => Err(error.clone()),
            };
            (recipes, installed, download_engines, installed_ok)
        });
        cx.spawn(async move |this, cx| {
            let Ok((recipes, installed, download_engines, installed_ok)) = handle.await else {
                let _ = this.update(cx, |v, cx| {
                    if v.connection_generation == host && v.manage.extension_request == request {
                        v.manage.extension_loading = false;
                        v.manage.extension_error =
                            Some("Extension engine request failed.".to_owned());
                        cx.notify();
                    }
                });
                return;
            };
            let _ = this.update_in(cx, |v, window, cx| {
                if v.connection_generation != host || v.manage.extension_request != request {
                    return;
                }
                v.manage.extension_loading = false;
                let mut errors = Vec::new();
                match recipes {
                    Ok(recipes) => v.manage.extension_recipes = recipes,
                    Err(error) => errors.push(error),
                }
                match installed {
                    Ok(installed) => v.manage.extension_installed = installed,
                    Err(error) => errors.push(error),
                }
                match download_engines {
                    Ok(engines) => {
                        v.manage.extension_downloads.engines = engines;
                        v.manage.extension_downloads.loaded = true;
                        v.manage.extension_downloads.error = None;
                    }
                    Err(error) => {
                        if installed_ok {
                            v.manage.extension_downloads.error = Some(error);
                        }
                    }
                }
                v.manage.extension_error = (!errors.is_empty()).then(|| errors.join("\n"));
                v.manage.extension_downloads.reconcile();
                v.reconcile_extension_selection(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn extension_effective_id(&self) -> Option<String> {
        let options = extension_option_manifests(
            &self.manage.extension_recipes,
            &self.manage.extension_installed,
        );
        if let Some(selected) = &self.manage.extension_selected
            && options
                .iter()
                .any(|manifest| text(&manifest["id"]) == *selected)
        {
            return Some(selected.clone());
        }
        options.first().map(|manifest| text(&manifest["id"]))
    }

    pub fn select_extension_engine(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.manage.extension_selected = Some(id);
        self.reconcile_extension_selection(window, cx);
        cx.notify();
    }

    fn reconcile_extension_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.extension_effective_id();
        let changed = self.manage.extension_active != selected;
        self.manage.extension_selected = selected.clone();
        if changed {
            self.manage.extension_active = selected.clone();
            self.manage.extension_settings = None;
            self.manage.extension_settings_open = None;
            self.manage.extension_install.clear_inputs(window, cx);
        }
        let Some(id) = selected else {
            return;
        };
        let installed = self
            .manage
            .extension_installed
            .iter()
            .any(|manifest| text(&manifest["id"]) == id);
        if installed {
            self.ensure_extension_settings(&id, cx);
        } else if self
            .manage
            .extension_settings
            .as_ref()
            .is_some_and(|settings| settings.engine_id == id)
        {
            self.manage.extension_settings = None;
            self.manage.extension_settings_open = None;
        }
    }

    pub fn open_extension_manifest(&mut self, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = pick.await
                && let Some(path) = paths.into_iter().next()
            {
                let parsed = std::fs::read_to_string(&path)
                    .map_err(|error| format!("Could not read {}: {error}", path.display()))
                    .and_then(|source| parse_engine_manifest(&source));
                let _ = this.update_in(cx, |v, window, cx| {
                    match parsed {
                        Ok(manifest) => {
                            let id = text(&manifest["id"]);
                            v.manage.extension_error = None;
                            v.manage
                                .extension_recipes
                                .retain(|recipe| text(&recipe["id"]) != id);
                            v.manage.extension_recipes.push(manifest);
                            v.manage.extension_install.reset_review();
                            v.manage.extension_selected = Some(id);
                            v.reconcile_extension_selection(window, cx);
                        }
                        Err(error) => v.manage.extension_error = Some(error),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn ensure_extension_settings(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .manage
            .extension_settings
            .as_ref()
            .is_some_and(|settings| {
                settings.engine_id == id && (settings.loaded || settings.loading)
            })
        {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let Some(manifest) = self
            .manage
            .extension_installed
            .iter()
            .find(|manifest| text(&manifest["id"]) == id)
            .cloned()
        else {
            return;
        };
        self.manage.extension_settings_request =
            self.manage.extension_settings_request.wrapping_add(1);
        let request = self.manage.extension_settings_request;
        self.manage.extension_settings_open = None;
        let preserved_message = self
            .manage
            .extension_settings
            .as_ref()
            .filter(|settings| settings.engine_id == id)
            .and_then(|settings| settings.message.clone());
        self.manage.extension_settings = Some(ExtensionSettings {
            engine_id: id.to_owned(),
            editors: Vec::new(),
            message: preserved_message,
            error: None,
            busy: false,
            loading: true,
            loaded: false,
            removing: false,
            request,
        });
        let path = format!("/api/v1/engines/{id}/settings");
        let engine_id = id.to_owned();
        let handle = self.runtime.spawn(async move {
            let data = checked(client.request(Method::GET, &path))
                .await?
                .json::<Value>()
                .await?;
            anyhow::Ok(data)
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |v, window, cx| {
                if v.connection_generation != host {
                    return;
                }
                let Some(settings) = v.manage.extension_settings.as_mut() else {
                    return;
                };
                if settings.engine_id != engine_id
                    || settings.request != request
                    || !settings.loading
                {
                    return;
                }
                match res {
                    Ok(data) => {
                        let values: BTreeMap<String, Value> = data["values"]
                            .as_object()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                        let properties = data["schema"]["engine"]["properties"]
                            .as_object()
                            .or_else(|| manifest["settings"]["engine"]["properties"].as_object())
                            .cloned()
                            .unwrap_or_default();
                        let editors = build_setting_editors(&properties, &values, window, cx);
                        let message = v
                            .manage
                            .extension_settings
                            .as_ref()
                            .and_then(|settings| settings.message.clone());
                        v.manage.extension_settings = Some(ExtensionSettings {
                            engine_id,
                            editors,
                            message,
                            error: None,
                            busy: false,
                            loading: false,
                            loaded: true,
                            removing: false,
                            request,
                        });
                    }
                    Err(error) => {
                        settings.loading = false;
                        settings.loaded = false;
                        settings.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn submit_extension_install(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(manifest) = self
            .manage
            .extension_recipes
            .iter()
            .find(|manifest| text(&manifest["id"]) == id)
            .or_else(|| {
                self.manage
                    .extension_installed
                    .iter()
                    .find(|manifest| text(&manifest["id"]) == id)
            })
            .cloned()
        else {
            return;
        };
        if self.manage.extension_install.busy {
            return;
        }
        let managed = manifest_install_method(&manifest) == "recipe";
        if let Some(plan) = self.manage.extension_install.plan.clone() {
            let body = match install_confirmation_body(&plan) {
                Ok(body) => body,
                Err(error) => {
                    self.manage.extension_install.error = Some(error);
                    self.manage.extension_install.plan = None;
                    cx.notify();
                    return;
                }
            };
            self.confirm_extension_install(body, cx);
            return;
        }
        let body = if managed {
            managed_install_plan_body(&manifest)
        } else {
            let executable = self
                .manage
                .extension_install
                .executable
                .read(cx)
                .value()
                .to_string();
            let native = self
                .manage
                .extension_install
                .native_executable
                .read(cx)
                .value()
                .to_string();
            let directory = self
                .manage
                .extension_install
                .engine_dir
                .read(cx)
                .value()
                .to_string();
            let model = self
                .manage
                .extension_install
                .model
                .read(cx)
                .value()
                .to_string();
            let model_path = self
                .manage
                .extension_install
                .model_path
                .read(cx)
                .value()
                .to_string();
            if !local_install_ready(
                &manifest,
                &executable,
                &native,
                &directory,
                &model,
                &model_path,
            ) {
                self.manage.extension_install.error =
                    Some("Complete the required installation paths.".into());
                cx.notify();
                return;
            }
            local_install_plan_body(
                &manifest,
                &executable,
                &native,
                &directory,
                &model,
                &model_path,
            )
        };
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.manage.extension_install.busy = true;
        self.manage.extension_install.status = Some(if managed {
            "Reviewing the setup plan…".into()
        } else {
            "Reviewing the installation plan…".into()
        });
        self.manage.extension_install.error = None;
        self.manage.extension_install.plan = None;
        let handle = self.runtime.spawn(async move {
            let plan = checked(
                client
                    .request(Method::POST, "/api/v1/engines/install-plan")
                    .json(&body),
            )
            .await?
            .json::<Value>()
            .await?;
            anyhow::Ok(plan)
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host {
                    return;
                }
                v.manage.extension_install.busy = false;
                v.manage.extension_install.status = None;
                match res {
                    Ok(plan) => {
                        v.manage.extension_install.plan = Some(plan);
                        v.manage.extension_install.error = None;
                    }
                    Err(error) => {
                        v.manage.extension_install.plan = None;
                        v.manage.extension_install.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_extension_install(&mut self, body: Value, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let managed = manifest_install_method(&body["request"]["manifest"]) == "recipe";
        self.manage.extension_install.busy = true;
        self.manage.extension_install.error = None;
        self.manage.extension_install.status = Some(if managed {
            "Downloading and setting up the engine. This can take several minutes.".into()
        } else {
            "Installing the engine…".into()
        });
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::POST, "/api/v1/engines/install")
                    .json(&body),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host {
                    return;
                }
                v.manage.extension_install.busy = false;
                v.manage.extension_install.status = None;
                match res {
                    Ok(()) => {
                        v.manage.extension_install.plan = None;
                        v.manage.extension_install.error = None;
                        v.notice = "Engine installed.".into();
                        v.load_extension_recipes(cx);
                    }
                    Err(error) => {
                        v.manage.extension_install.plan = None;
                        v.manage.extension_install.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn save_extension_settings(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(settings) = self.manage.extension_settings.as_ref() else {
            return;
        };
        if settings.engine_id != id || settings.busy {
            return;
        }
        let values = match collect_setting_values(settings, cx) {
            Ok(values) => values,
            Err(error) => {
                self.manage.extension_settings_open = None;
                if let Some(settings) = self.manage.extension_settings.as_mut() {
                    settings.error = Some(error);
                    settings.message = None;
                }
                cx.notify();
                return;
            }
        };
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let request = settings.request;
        self.manage.extension_settings_open = None;
        if let Some(settings) = self.manage.extension_settings.as_mut() {
            settings.busy = true;
            settings.error = None;
            settings.message = None;
        }
        let path = format!("/api/v1/engines/{id}/settings");
        let engine_id = id.clone();
        let handle = self.runtime.spawn(async move {
            checked(client.request(Method::PUT, &path).json(&values)).await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host {
                    return;
                }
                if let Some(settings) = v.manage.extension_settings.as_mut()
                    && settings.engine_id == engine_id
                    && settings.request == request
                {
                    settings.busy = false;
                    match res {
                        Ok(()) => {
                            settings.message = Some("Settings saved".into());
                            settings.error = None;
                        }
                        Err(error) => {
                            settings.message = None;
                            settings.error = Some(format!("{error:#}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn rollback_extension_engine(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let Some(settings) = self.manage.extension_settings.as_mut() else {
            return;
        };
        if settings.engine_id != id || settings.busy {
            return;
        }
        settings.busy = true;
        settings.error = None;
        settings.message = None;
        self.manage.extension_settings_open = None;
        let host = client.generation;
        let path = format!("/api/v1/engines/{id}/rollback");
        let engine_id = id.clone();
        let handle = self.runtime.spawn(async move {
            checked(client.request(Method::POST, &path)).await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host {
                    return;
                }
                if let Some(settings) = v.manage.extension_settings.as_mut()
                    && settings.engine_id == engine_id
                {
                    settings.busy = false;
                    match &res {
                        Ok(()) => {
                            settings.message = Some("Previous version restored".into());
                            settings.error = None;
                            settings.loaded = false;
                            settings.loading = false;
                        }
                        Err(error) => {
                            settings.message = None;
                            settings.error = Some(format!("{error:#}"));
                        }
                    }
                }
                if res.is_ok() {
                    v.load_extension_recipes(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn remove_extension_engine(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let Some(settings) = self.manage.extension_settings.as_mut() else {
            return;
        };
        if settings.engine_id != id || settings.busy {
            return;
        }
        settings.busy = true;
        settings.error = None;
        settings.message = None;
        self.manage.extension_settings_open = None;
        let host = client.generation;
        let path = format!("/api/v1/engines/{id}");
        let engine_id = id.clone();
        let handle = self.runtime.spawn(async move {
            checked(client.request(Method::DELETE, &path)).await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host {
                    return;
                }
                match res {
                    Ok(()) => {
                        v.notice = "Engine removed.".into();
                        v.manage.extension_settings = None;
                        v.manage.extension_settings_open = None;
                        v.manage.extension_selected = None;
                        v.manage.extension_active = None;
                        v.load_extension_recipes(cx);
                    }
                    Err(error) => {
                        if let Some(settings) = v.manage.extension_settings.as_mut()
                            && settings.engine_id == engine_id
                        {
                            settings.busy = false;
                            settings.error = Some(format!("{error:#}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_extension_settings_feedback(&mut self) {
        if let Some(settings) = self.manage.extension_settings.as_mut() {
            settings.message = None;
            settings.error = None;
        }
        self.manage.extension_settings_open = None;
    }

    fn toggle_setting_dropdown(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(settings) = self.manage.extension_settings.as_ref() else {
            return;
        };
        if settings.busy || settings.loading || !settings.loaded {
            return;
        }
        self.manage.extension_settings_open =
            next_dropdown_open(self.manage.extension_settings_open, index);
        if self.manage.extension_settings_open.is_some() {
            self.manage.extension_settings_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn close_setting_dropdown(&mut self) -> bool {
        self.manage.extension_settings_open.take().is_some()
    }

    fn set_setting_bool(&mut self, index: usize, value: bool) {
        if let Some(settings) = self.manage.extension_settings.as_mut() {
            if let Some(editor) = settings.editors.get_mut(index)
                && let SettingKind::Bool(current) = &mut editor.kind
            {
                *current = value;
            }
            settings.message = None;
            settings.error = None;
        }
        self.manage.extension_settings_open = None;
    }

    fn set_setting_enum(&mut self, index: usize, value: Value) {
        if let Some(settings) = self.manage.extension_settings.as_mut() {
            if let Some(editor) = settings.editors.get_mut(index)
                && let SettingKind::Enum { value: current, .. } = &mut editor.kind
            {
                *current = value;
            }
            settings.message = None;
            settings.error = None;
        }
        self.manage.extension_settings_open = None;
    }

    pub fn select_download_engine(&mut self, id: String, cx: &mut Context<Self>) {
        self.manage.extension_downloads.select_engine(id);
        cx.notify();
    }

    pub fn select_download_model(&mut self, id: String, cx: &mut Context<Self>) {
        self.manage.extension_downloads.select_model(id);
        cx.notify();
    }

    pub fn toggle_download_option(
        &mut self,
        group_index: usize,
        option_index: usize,
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(selection) = self.manage.extension_downloads.selection.as_mut() {
            let group = selection.entry["groups"]
                .as_array()
                .and_then(|groups| groups.get(group_index))
                .cloned();
            let option_id = group
                .as_ref()
                .and_then(|group| group["options"].as_array())
                .and_then(|options| options.get(option_index))
                .map(|option| text(&option["id"]));
            if let (Some(group), Some(option_id)) = (group, option_id) {
                set_catalog_choice(&mut selection.choices, &group, &option_id, checked);
                selection.plan = None;
                selection.message = None;
                selection.error = None;
            }
        }
        cx.notify();
    }

    pub fn submit_extension_download(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let engine_id = self.manage.extension_downloads.selected_engine.clone();
        let revision = self.manage.extension_downloads.revision;
        let Some(engine_id) = engine_id else {
            return;
        };
        let Some(selection) = self.manage.extension_downloads.selection.as_mut() else {
            return;
        };
        if selection.busy || selection.engine_id != engine_id {
            return;
        }
        let selection_body = catalog_choice_body(selection);
        let existing_plan = selection.plan.clone();
        let plan_hash = existing_plan.as_ref().map(|plan| text(&plan["plan_hash"]));
        if existing_plan.is_some() && plan_hash.as_deref().is_none_or(str::is_empty) {
            selection.busy = false;
            selection.error = Some("Download plan response is missing plan_hash.".into());
            cx.notify();
            return;
        }
        selection.busy = true;
        selection.error = None;
        selection.message = None;
        let plan_path = format!("/api/v1/engines/{engine_id}/models/download-plan");
        let download_path = format!("/api/v1/engines/{engine_id}/models/download");
        let handle = self.runtime.spawn(async move {
            let outcome = if let Some(plan_hash) = plan_hash {
                let body = json!({"selection": selection_body, "plan_hash": plan_hash});
                let data = checked(client.request(Method::POST, &download_path).json(&body))
                    .await?
                    .json::<Value>()
                    .await?;
                DownloadOutcome::Queued(text(&data["job_id"]))
            } else {
                let data = checked(
                    client
                        .request(Method::POST, &plan_path)
                        .json(&selection_body),
                )
                .await?
                .json::<Value>()
                .await?;
                DownloadOutcome::Planned(data)
            };
            anyhow::Ok(outcome)
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != host
                    || v.manage.extension_downloads.revision != revision
                {
                    return;
                }
                let Some(selection) = v.manage.extension_downloads.selection.as_mut() else {
                    return;
                };
                selection.busy = false;
                match res {
                    Ok(DownloadOutcome::Planned(plan)) => {
                        selection.plan = Some(plan);
                        selection.error = None;
                        selection.message = None;
                    }
                    Ok(DownloadOutcome::Queued(job_id)) => {
                        selection.plan = None;
                        selection.error = None;
                        selection.message = Some(if job_id.is_empty() {
                            "Queued download".into()
                        } else {
                            format!("Queued download {job_id}")
                        });
                    }
                    Err(error) => {
                        selection.plan = None;
                        selection.message = None;
                        selection.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn check_runtime_updates(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        if self.manage.runtime_checking {
            return;
        }
        self.manage.runtime_checking = true;
        self.manage.loading = true;
        self.manage.error = None;
        let handle = self.runtime.spawn(async move {
            let data = checked(
                client
                    .request(Method::POST, "/api/v1/runtimes/check-updates")
                    .json(&json!({})),
            )
            .await?
            .json::<Value>()
            .await?;
            anyhow::Ok(data)
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.loading = false;
                v.manage.runtime_checking = false;
                match res {
                    Ok(data) => {
                        v.manage.runtime_update_data = data.clone();
                        let summary = &data["summary"];
                        let available = summary["update_available"].as_u64().unwrap_or_default();
                        let up_to_date = summary["up_to_date"].as_u64().unwrap_or_default();
                        let pinned = summary["pinned"].as_u64().unwrap_or_default();
                        let errors = summary["errors"].as_u64().unwrap_or_default();
                        let checked = data["checked_at_ms"]
                            .as_i64()
                            .map(crate::ember::format_datetime_millis)
                            .unwrap_or_else(|| "just now".to_owned());
                        let mut parts = Vec::new();
                        if available > 0 {
                            parts.push(format!("{available} update(s) available"));
                        }
                        if up_to_date > 0 {
                            parts.push(format!("{up_to_date} up to date"));
                        }
                        if pinned > 0 {
                            parts.push(format!("{pinned} pinned"));
                        }
                        if errors > 0 {
                            parts.push(format!("{errors} check error(s)"));
                        }
                        if parts.is_empty() {
                            parts.push("no source builds to check".to_owned());
                        }
                        v.manage.runtime_updates =
                            Some(format!("Checked {checked} · {}", parts.join(" · ")));
                        if v.page == Page::Runtimes && !v.busy {
                            v.start(Job::Work(Command::Visit(Page::Runtimes)));
                        }
                    }
                    Err(error) => {
                        v.manage.runtime_updates = Some(format!("Update check failed · {error:#}"));
                        v.manage.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn confirm_delete_runtime(
        &mut self,
        runtime_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.open_confirm(ConfirmAction::DeleteRuntime(runtime_id), window, cx);
    }

    pub fn delete_runtime_id(&mut self, runtime_id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        self.manage.loading = true;
        self.manage.error = None;
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::DELETE, "/api/v1/runtimes")
                    .json(&json!({ "id": runtime_id })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.manage.loading = false;
                match res {
                    Ok(()) => {
                        v.notice = "Runtime removed.".into();
                        v.start(Job::Work(Command::Visit(Page::Runtimes)));
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn remove_knowledge_source(&mut self, kind: String, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let route_kind = match kind.as_str() {
            "wikipedia" | "kiwix" => kind.as_str(),
            _ => "packs",
        };
        let Ok(id_segment) = crate::workspace::segment(&id) else {
            self.status = "Invalid knowledge source identifier.".into();
            cx.notify();
            return;
        };
        let id_segment = id_segment.to_owned();
        let route_kind = route_kind.to_owned();
        let handle = self.runtime.spawn(async move {
            checked(client.request(
                Method::DELETE,
                &format!("/api/v1/knowledge/{route_kind}/{id_segment}"),
            ))
            .await?;
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match res {
                    Ok(()) => {
                        v.notice = "Knowledge source removed.".into();
                        v.start(Job::Work(Command::Visit(Page::Knowledge)));
                    }
                    Err(e) => v.status = format!("{e:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_knowledge_import(&mut self, cx: &mut Context<Self>) {
        self.manage.knowledge_import_open = true;
        self.manage.error = None;
        cx.notify();
    }

    pub fn close_knowledge_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.manage.knowledge_import_open = false;
        for input in [
            self.manage.knowledge_name.clone(),
            self.manage.knowledge_path.clone(),
            self.manage.knowledge_license.clone(),
        ] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    pub fn choose_knowledge_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = pick.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |v, window, cx| {
                    let path_str = dir.display().to_string();
                    let default_name = dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Local Documents")
                        .to_owned();
                    v.manage
                        .knowledge_path
                        .update(cx, |input, cx| input.set_value(path_str, window, cx));
                    if v.manage.knowledge_name.read(cx).value().trim().is_empty() {
                        v.manage
                            .knowledge_name
                            .update(cx, |input, cx| input.set_value(default_name, window, cx));
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn submit_knowledge_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .manage
            .knowledge_name
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let path = self
            .manage
            .knowledge_path
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let license = self
            .manage
            .knowledge_license
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if name.is_empty() || path.is_empty() || self.manage.knowledge_importing || self.busy {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.manage.knowledge_importing = true;
        self.manage.error = None;
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::POST, "/api/v1/knowledge/imports")
                    .json(&json!({ "name": name, "path": path, "license": license })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |v, window, cx| {
                if v.connection_generation != host {
                    return;
                }
                v.manage.knowledge_importing = false;
                match res {
                    Ok(()) => {
                        v.notice = "Document folder imported into Knowledge.".into();
                        v.close_knowledge_import(window, cx);
                        v.start(Job::Work(Command::Visit(Page::Knowledge)));
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn check_hf_access_now(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        self.manage.hf_checking = true;
        let handle = self.runtime.spawn(async move {
            let response = checked(
                client
                    .request(Method::POST, "/api/v1/huggingface/access/check")
                    .json(&json!({})),
            )
            .await?
            .json::<Value>()
            .await?;
            anyhow::Ok(response["data"].as_array().cloned().unwrap_or_default())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation == host {
                    v.manage.hf_checking = false;
                    match res {
                        Ok(requests) => {
                            v.manage.hf_access_requests = requests.clone();
                            v.manage.access_requests = requests;
                            v.manage.access_loaded = true;
                        }
                        Err(error) => v.manage.error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn save_hf_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = self
            .manage
            .hf_token_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if token.is_empty() {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let handle = self.runtime.spawn(async move {
            checked(
                client
                    .request(Method::PUT, "/api/v1/huggingface/token")
                    .json(&json!({ "token": token })),
            )
            .await?;
            anyhow::Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update_in(cx, |v, window, cx| {
                match res {
                    Ok(()) => {
                        v.manage.hf_token_source = "stored".into();
                        v.manage
                            .hf_token_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        v.notice = "Hugging Face token saved.".into();
                    }
                    Err(e) => v.manage.error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn hf_token_card(&self, cx: &Context<Self>) -> Div {
        let has_input = !self
            .manage
            .hf_token_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        let src = self.manage.hf_token_source.as_str();
        let token_state = self.manage.hf_token_input.clone();
        let mut card = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(heading("Hugging Face Token"))
                    .child(
                        control("hf-create-token", "Create a token on Hugging Face", false, cx)
                            .on_click(|_, _, cx| {
                                cx.open_url("https://huggingface.co/settings/tokens");
                            }),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                                let key = &event.keystroke;
                                if key.key == "enter"
                                    && !key.modifiers.shift
                                    && !key.modifiers.alt
                                    && !token_state.read(cx).is_composing()
                                    && !v.manage.loading
                                    && !v.busy
                                {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    v.save_hf_token(w, cx);
                                }
                            }))
                            .child(
                                crate::ember::field(&self.manage.hf_token_input, cx)
                                    .small()
                                    .aria_label("Hugging Face token"),
                            ),
                    )
                    .child(
                        control("save-hf-token", "Save token", true, cx)
                            .disabled(!has_input || self.manage.loading || self.busy)
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.save_hf_token(window, cx);
                            })),
                    )
                    .when(src == "stored", |r| {
                        r.child(
                            control("clear-hf-token", "Clear", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    let Some(client) = v.queue_client.as_ref().map(|q| q.api()) else {
                                        return;
                                    };
                                    let handle = v.runtime.spawn(async move {
                                        checked(
                                            client.request(Method::DELETE, "/api/v1/huggingface/token"),
                                        )
                                        .await?;
                                        anyhow::Ok(())
                                    });
                                    cx.spawn(async move |this, cx| {
                                        if let Ok(Ok(())) = handle.await {
                                            let _ = this.update(cx, |v, cx| {
                                                v.manage.hf_token_source = "none".into();
                                                v.notice = "Hugging Face token cleared.".into();
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                })),
                        )
                    }),
            )
            .child(caption(
                match src {
                    "stored" => "Token saved on host for gated models. Stored locally with owner-only permissions.",
                    "environment" => "Using HF_TOKEN from environment.",
                    _ => "Optional read token for license-gated Hugging Face models. Stored on the selected host only.",
                },
                cx,
            ));
        if !self.manage.access_requests.is_empty() {
            card = card
                .child(
                    row()
                        .justify_between()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(heading("Waiting for access"))
                        .child(
                            control(
                                "check-hf-access",
                                if self.manage.hf_checking { "Checking…" } else { "Check now" },
                                false,
                                cx,
                            )
                            .disabled(self.manage.hf_checking || self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.check_hf_access_now(cx))),
                        ),
                )
                .child(caption(
                    "Accept each model’s terms on Hugging Face. Access is re-checked while this page is open; install once granted.",
                    cx,
                ));
            for request in &self.manage.access_requests {
                let status = text(&request["status"]);
                let repo = text(&request["repo_id"]);
                let last = request["last_checked_at"]
                    .as_u64()
                    .filter(|v| *v > 0)
                    .map(|secs| crate::ember::format_datetime_secs(secs as i64))
                    .unwrap_or_else(|| "Not checked yet".into());
                let tone = crate::ember::Tone::from_status(&status);
                card = card.child(
                    column()
                        .gap(px(2.))
                        .pt_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(div().font_weight(FontWeight::MEDIUM).child(repo))
                                .child(crate::ember::badge(
                                    if status.is_empty() {
                                        "waiting".to_owned()
                                    } else {
                                        status.clone()
                                    },
                                    tone,
                                    cx,
                                )),
                        )
                        .child(caption(
                            format!(
                                "Last checked · {last}{}",
                                request["checks_left"]
                                    .as_u64()
                                    .map(|left| format!(" · {left} checks left"))
                                    .unwrap_or_default()
                            ),
                            cx,
                        )),
                );
            }
        }
        card
    }

    pub fn adapters_card(&self, cx: &Context<Self>) -> Div {
        let mut card_div = section_card(cx).child(
            row()
                .justify_between()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Adapters (LoRA / ControlNet)"),
                )
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            control("add-adapter", "Add LoRA…", false, cx)
                                .disabled(self.busy)
                                .on_click(
                                    cx.listener(|v, _, _, cx| v.register_adapter_kind("lora", cx)),
                                ),
                        )
                        .child(
                            control("add-controlnet", "Add ControlNet…", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.register_adapter_kind("controlnet", cx)
                                })),
                        ),
                ),
        );
        if self.manage.adapters.is_empty() {
            card_div = card_div.child(caption("No adapters registered.", cx));
        }
        for (i, a) in self.manage.adapters.iter().enumerate() {
            let id = text(&a["id"]);
            let name = text(&a["name"]);
            let kind = text(&a["kind"]);
            let engines = entries(&a["engines"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let size = a["size_bytes"]
                .as_u64()
                .map(|b| format!("{:.1} MB", b as f64 / 1e6));
            let external = a["external"] == true || a["read_only"] == true;
            let detail = [
                Some(kind.clone()),
                (!engines.is_empty()).then_some(engines),
                size,
                external.then(|| "External".into()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let pending = self.manage.deleting_adapter.as_deref() == Some(id.as_str());
            let del_id = id.clone();
            card_div = card_div.child(
                row()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_between()
                    .gap_2()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(if name.is_empty() { id.clone() } else { name })
                            .child(caption(detail, cx)),
                    )
                    .when(pending, |r| {
                        r.child(
                            row()
                                .gap_2()
                                .child(
                                    control(("confirm-del-adapter", i), "Confirm", true, cx)
                                        .danger()
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.manage.deleting_adapter = None;
                                            v.delete_adapter(del_id.clone(), cx);
                                        })),
                                )
                                .child(
                                    control(("cancel-del-adapter", i), "Cancel", false, cx)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.manage.deleting_adapter = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    .when(!pending, |r| {
                        let del_id = id.clone();
                        r.child(
                            control(("del-adapter", i), "Forget", false, cx)
                                .danger()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.manage.deleting_adapter = Some(del_id.clone());
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        card_div
    }

    pub fn extension_engines_card(&self, cx: &Context<Self>) -> Div {
        let loading = self.manage.extension_loading;
        let mut card = section_card(cx).child(
            row()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(heading("Extension Engines"))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            control("open-ext-manifest", "Open engine.json…", false, cx)
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, _, cx| v.open_extension_manifest(cx))),
                        )
                        .child(
                            control(
                                "load-ext-recipes",
                                if loading {
                                    "Refreshing…"
                                } else {
                                    "Refresh recipes"
                                },
                                false,
                                cx,
                            )
                            .disabled(loading || self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.load_extension_recipes(cx))),
                        ),
                ),
        );
        if loading {
            card = card.child(
                row()
                    .gap_2()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Loading extension engines…", cx)),
            );
        }
        if let Some(error) = &self.manage.extension_error {
            card = card.child(notice(error, cx));
        }
        let options = extension_option_manifests(
            &self.manage.extension_recipes,
            &self.manage.extension_installed,
        );
        if options.is_empty() {
            if !loading && self.manage.extension_error.is_none() {
                card = card.child(caption(
                    "Click Refresh recipes to browse installable extension engine recipes, or open a local engine.json manifest.",
                    cx,
                ));
            }
            return card;
        }
        let effective = self.extension_effective_id();
        let mut choices = crate::ember::group(cx).flex_wrap();
        for (i, manifest) in options.iter().enumerate() {
            let id = text(&manifest["id"]);
            let display_name = text(&manifest["display_name"]);
            let label = if display_name.is_empty() {
                id.clone()
            } else {
                display_name
            };
            let clicked = id.clone();
            let selected = effective.as_deref() == Some(id.as_str());
            choices = choices.child(
                crate::ember::choice_button(format!("ext-engine-{i}"), label, selected, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.select_extension_engine(clicked.clone(), window, cx);
                    })),
            );
        }
        card = card
            .child(crate::ember::field_label("Engine", cx))
            .child(choices);
        let Some(selected_id) = effective else {
            return card;
        };
        if let Some(installed) = self
            .manage
            .extension_installed
            .iter()
            .find(|manifest| text(&manifest["id"]) == selected_id)
        {
            card = card.child(self.extension_settings_view(installed, cx));
        } else if let Some(recipe) = options
            .iter()
            .find(|manifest| text(&manifest["id"]) == selected_id)
        {
            card = card.child(self.extension_install_view(recipe, cx));
        }
        card
    }

    fn extension_install_view(&self, recipe: &Value, cx: &Context<Self>) -> Div {
        let form = &self.manage.extension_install;
        let managed = manifest_install_method(recipe) == "recipe";
        let needs_native = manifest_needs_native(recipe);
        let requires_checkout = manifest_requires_checkout(recipe);
        let busy = form.busy;
        let id = text(&recipe["id"]);
        let display_name = text(&recipe["display_name"]);
        let title = if display_name.is_empty() {
            id.clone()
        } else {
            display_name
        };
        let version = text(&recipe["version"]);
        let mut view = column()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(heading(title))
                    .when(!version.is_empty(), |row| {
                        row.child(caption(format!("v{version}"), cx))
                    }),
            );
        if let Some(summary) = recipe["summary"]
            .as_str()
            .filter(|summary| !summary.is_empty())
        {
            view = view.child(caption(summary.to_owned(), cx));
        }
        let executable = form.executable.read(cx).value().trim().to_owned();
        let native_executable = form.native_executable.read(cx).value().trim().to_owned();
        let engine_dir = form.engine_dir.read(cx).value().trim().to_owned();
        let model = form.model.read(cx).value().trim().to_owned();
        let model_path = form.model_path.read(cx).value().trim().to_owned();
        if managed {
            let repository = text(&recipe["install"]["repository"]);
            let revision = text(&recipe["install"]["source_revision"]);
            view = view
                .child(caption(
                    "Downloads the pinned engine source and sets up an isolated environment on the inference host. Requires uv and Git; Strata also needs a C++ toolchain and the platform GPU SDK. Model weights are available in Downloads after setup.",
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(crate::ember::field_label("Source and setup", cx))
                        .when(!repository.is_empty(), |col| {
                            col.child(caption(format!("Repository: {repository}"), cx))
                        })
                        .when(!revision.is_empty(), |col| {
                            col.child(caption(format!("Pinned revision: {revision}"), cx))
                        }),
                )
                .child(crate::ember::notice_kind(
                    "This engine runs with access to your account and network.",
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
        } else {
            let method = manifest_install_method(recipe);
            let executable_label = if method == "local-binary" {
                "Executable to copy from host"
            } else {
                "Executable on host"
            };
            view = view
                .child(extension_field(
                    executable_label,
                    &form.executable,
                    busy,
                    cx,
                ))
                .when(needs_native, |view| {
                    view.child(extension_field(
                        "Native engine binary on host",
                        &form.native_executable,
                        busy,
                        cx,
                    ))
                })
                .when(requires_checkout, |view| {
                    view.child(extension_field(
                        "Pinned checkout on host",
                        &form.engine_dir,
                        busy,
                        cx,
                    ))
                })
                .child(caption(
                    "Optional local model binding · provide both a name and a path, or leave both empty.",
                    cx,
                ))
                .child(extension_field(
                    "Local model name",
                    &form.model,
                    busy,
                    cx,
                ))
                .child(extension_field(
                    "Model path or prepared config on host",
                    &form.model_path,
                    busy,
                    cx,
                ));
        }
        if let Some(plan) = &form.plan {
            view = view.child(install_plan_view(plan, cx));
        }
        if let Some(status) = &form.status {
            view = view.child(crate::ember::notice_kind(
                status.clone(),
                crate::ember::NoticeKind::Info,
                cx,
            ));
        }
        if let Some(error) = &form.error {
            view = view.child(extension_inline_error(error, cx));
        }
        let can_review = managed
            || local_install_ready(
                recipe,
                &executable,
                &native_executable,
                &engine_dir,
                &model,
                &model_path,
            );
        let label = if busy {
            if form.plan.is_none() {
                "Reviewing…"
            } else if managed {
                "Downloading and setting up…"
            } else {
                "Installing…"
            }
        } else if form.plan.is_some() {
            if managed {
                "Confirm download and setup"
            } else {
                "Confirm installation"
            }
        } else if managed {
            "Review download and setup"
        } else {
            "Review installation"
        };
        let submit_id = id;
        view = view.child(
            control("ext-install-submit", label, true, cx)
                .disabled(busy || self.busy || (!managed && !can_review))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.submit_extension_install(submit_id.clone(), cx)
                })),
        );
        view
    }

    fn extension_settings_view(&self, manifest: &Value, cx: &Context<Self>) -> Div {
        let id = text(&manifest["id"]);
        let display_name = text(&manifest["display_name"]);
        let title = if display_name.is_empty() {
            id.clone()
        } else {
            display_name
        };
        let version = text(&manifest["version"]);
        let mut view = column()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(heading(title))
                    .when(!version.is_empty(), |row| {
                        row.child(crate::ember::badge(
                            format!("Installed · {version}"),
                            crate::ember::Tone::Success,
                            cx,
                        ))
                    }),
            );
        if let Some(summary) = manifest["summary"]
            .as_str()
            .filter(|summary| !summary.is_empty())
        {
            view = view.child(caption(summary.to_owned(), cx));
        }
        let Some(settings) = self
            .manage
            .extension_settings
            .as_ref()
            .filter(|settings| settings.engine_id == id)
        else {
            return if self.queue_client.is_none() {
                view.child(caption("Not connected to a host.", cx))
            } else {
                view.child(
                    row()
                        .gap_2()
                        .child(crate::ember::spinner(cx))
                        .child(caption("Loading settings…", cx)),
                )
            };
        };
        if settings.loading {
            return view.child(
                row()
                    .gap_2()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Loading settings…", cx)),
            );
        }
        let busy = settings.busy || self.busy;
        if let Some(error) = &settings.error {
            view = view.child(extension_inline_error(error, cx));
        }
        if settings.editors.is_empty() && settings.error.is_none() {
            view = view.child(caption("This engine exposes no configurable settings.", cx));
        }
        for (index, editor) in settings.editors.iter().enumerate() {
            view = view.child(self.setting_editor_view(index, editor, busy, cx));
        }
        let mut actions = row().gap_2().flex_wrap();
        if !settings.editors.is_empty() {
            let save_id = id.clone();
            actions = actions.child(
                control("ext-save-settings", "Save settings", true, cx)
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.save_extension_settings(save_id.clone(), cx)
                    })),
            );
        }
        let rollback_id = id.clone();
        actions = actions.child(
            control("ext-rollback", "Restore previous version", false, cx)
                .disabled(busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.rollback_extension_engine(rollback_id.clone(), cx)
                })),
        );
        if settings.removing {
            let remove_id = id.clone();
            actions = actions
                .child(
                    control("ext-remove-confirm", "Confirm engine removal", true, cx)
                        .danger()
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.remove_extension_engine(remove_id.clone(), cx)
                        })),
                )
                .child(
                    control("ext-remove-cancel", "Cancel", false, cx)
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(settings) = v.manage.extension_settings.as_mut() {
                                settings.removing = false;
                            }
                            cx.notify();
                        })),
                );
        } else {
            actions = actions.child(
                control("ext-remove", "Remove engine", false, cx)
                    .danger()
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(settings) = v.manage.extension_settings.as_mut() {
                            settings.removing = true;
                            settings.message = None;
                            settings.error = None;
                        }
                        cx.notify();
                    })),
            );
        }
        view = view.child(actions)
            .child(caption(
                "Removing an extension engine only removes the engine installation. Models and files it downloaded remain in your model library.",
                cx,
            ));
        if let Some(message) = &settings.message {
            view = view.child(extension_inline_status(message, cx));
        }
        view
    }

    fn setting_editor_view(
        &self,
        index: usize,
        editor: &SettingEditor,
        busy: bool,
        cx: &Context<Self>,
    ) -> Div {
        let mut block = column().gap_1();
        match &editor.kind {
            SettingKind::Enum { options, value } => {
                let field_label = crate::ember::field_label(editor.title.clone(), cx);
                let current_label = options
                    .iter()
                    .find(|option| *option == value)
                    .map(setting_display)
                    .unwrap_or_else(|| setting_display(value));
                let open = self.manage.extension_settings_open == Some(index);
                let focus = self.manage.extension_settings_focus.clone();
                let trigger_label = format!("{}: {}", editor.title, current_label);
                let mut dropdown = column()
                    .gap_1()
                    .id(("ext-setting-dropdown", index))
                    .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                        if v.close_setting_dropdown() {
                            cx.notify();
                        }
                    }))
                    .when(open, |dropdown| {
                        dropdown.track_focus(&focus).on_key_down(cx.listener(
                            |v, event: &KeyDownEvent, window, cx| {
                                if event.keystroke.key.eq_ignore_ascii_case("escape")
                                    && v.close_setting_dropdown()
                                {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            },
                        ))
                    })
                    .child(
                        crate::ember::select(
                            format!("ext-setting-{index}"),
                            current_label.clone(),
                            None,
                            cx,
                        )
                        .w_full()
                        .aria_expanded(open)
                        .accessibility_label(trigger_label)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.toggle_setting_dropdown(index, window, cx);
                        })),
                    );
                if open {
                    let mut menu = column()
                        .id(("ext-setting-menu", index))
                        .gap(px(2.))
                        .p(px(4.))
                        .rounded(px(radius::CONTROL))
                        .bg(cx.theme().popover)
                        .border_1()
                        .border_color(cx.theme().border)
                        .shadow_lg()
                        .occlude()
                        .max_h(px(240.))
                        .overflow_y_scroll();
                    for (j, option) in options.iter().enumerate() {
                        let selected = option == value;
                        let label = setting_display(option);
                        let next = option.clone();
                        menu = menu.child(
                            crate::ember::button(format!("ext-setting-{index}-{j}"))
                                .ghost()
                                .cursor_pointer()
                                .w_full()
                                .min_w_0()
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(px(radius::CONTROL))
                                .toggled(selected)
                                .accessibility_label(label.clone())
                                .when(selected, |button| {
                                    button.bg(cx.theme().accent).text_color(cx.theme().primary)
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(type_scale::BODY))
                                        .font_weight(if selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .child(label),
                                )
                                .when(selected, |button| {
                                    button.child(
                                        Icon::new(Glyph::Check)
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                })
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.set_setting_enum(index, next.clone());
                                    cx.notify();
                                })),
                        );
                    }
                    dropdown = dropdown.child(menu);
                }
                block = block.child(field_label).child(dropdown);
            }
            SettingKind::Bool(current) => {
                let checked = *current;
                block = block.child(
                    crate::ember::toggle(format!("ext-setting-bool-{index}"))
                        .label(editor.title.clone())
                        .checked(checked)
                        .disabled(busy)
                        .on_change(cx.listener(move |v, on, _, cx| {
                            v.set_setting_bool(index, *on);
                            cx.notify();
                        })),
                );
            }
            SettingKind::Text(input) => {
                block = block
                    .child(crate::ember::field_label(editor.title.clone(), cx))
                    .child(crate::ember::field(input, cx).disabled(busy));
            }
            SettingKind::Area(input) => {
                block = block
                    .child(crate::ember::field_label(editor.title.clone(), cx))
                    .child(crate::ember::text_area(input, cx).disabled(busy));
            }
        }
        if let Some(description) = &editor.description {
            block = block.child(caption(description.clone(), cx));
        }
        if let Some(hint) = setting_hint(&editor.property) {
            block = block.child(caption(hint, cx));
        }
        block
    }

    pub fn recipe_downloads_card(&self, cx: &Context<Self>) -> Div {
        let downloads = &self.manage.extension_downloads;
        let options: Vec<&Value> = downloads
            .engines
            .iter()
            .filter(|manifest| ExtensionDownloads::catalog_nonempty(manifest))
            .collect();
        let loading = self.manage.extension_loading;
        if options.is_empty() && downloads.loaded && downloads.error.is_none() && !loading {
            return div();
        }
        let selection_busy = downloads
            .selection
            .as_ref()
            .is_some_and(|selection| selection.busy);
        let mut card = section_card(cx).child(
            row()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(heading("Recipe model downloads"))
                .child(
                    control(
                        "refresh-recipe-downloads",
                        if loading { "Refreshing…" } else { "Refresh" },
                        false,
                        cx,
                    )
                    .disabled(loading || selection_busy || self.busy)
                    .on_click(cx.listener(|v, _, _, cx| v.load_extension_recipes(cx))),
                ),
        );
        if loading {
            card = card.child(
                row()
                    .gap_2()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Loading recipe catalogs…", cx)),
            );
        }
        if let Some(error) = &downloads.error {
            card = card.child(notice(error, cx));
        }
        let Some(selection) = downloads.selection.as_ref() else {
            if !loading && downloads.error.is_none() {
                card = card.child(caption(
                    "Load installed engine catalogs to download recipe models.",
                    cx,
                ));
            }
            return card;
        };
        let mut engine_choices = crate::ember::group(cx).flex_wrap();
        for (i, manifest) in options.iter().enumerate() {
            let id = text(&manifest["id"]);
            let display_name = text(&manifest["display_name"]);
            let label = if display_name.is_empty() {
                id.clone()
            } else {
                display_name
            };
            let active = downloads.selected_engine.as_deref() == Some(id.as_str());
            let clicked = id.clone();
            engine_choices = engine_choices.child(
                crate::ember::choice_button(format!("ext-dl-engine-{i}"), label, active, cx)
                    .disabled(selection.busy || self.busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.select_download_engine(clicked.clone(), cx)
                    })),
            );
        }
        card = card
            .child(crate::ember::field_label("Engine", cx))
            .child(engine_choices);
        let catalog = downloads
            .selected_engine
            .as_deref()
            .and_then(|id| {
                downloads
                    .engines
                    .iter()
                    .find(|manifest| text(&manifest["id"]) == id)
            })
            .and_then(|manifest| manifest["models"]["catalog"].as_array());
        if let Some(catalog) = catalog {
            let mut model_choices = crate::ember::group(cx).flex_wrap();
            for (i, entry) in catalog.iter().enumerate() {
                let id = text(&entry["id"]);
                let entry_label = text(&entry["label"]);
                let label = if entry_label.is_empty() {
                    id.clone()
                } else {
                    entry_label
                };
                let active = downloads.selected_model.as_deref() == Some(id.as_str());
                let clicked = id.clone();
                model_choices = model_choices.child(
                    crate::ember::choice_button(format!("ext-dl-model-{i}"), label, active, cx)
                        .disabled(selection.busy || self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.select_download_model(clicked.clone(), cx)
                        })),
                );
            }
            card = card
                .child(crate::ember::field_label("Model", cx))
                .child(model_choices);
        }
        let entry = &selection.entry;
        if let Some(label) = entry["recommended"]["label"].as_str() {
            card = card.child(crate::ember::notice_kind(
                format!("Recommended for this host · {label}"),
                crate::ember::NoticeKind::Info,
                cx,
            ));
        }
        for (gi, group) in entry["groups"].as_array().into_iter().flatten().enumerate() {
            let group_id = text(&group["id"]);
            let group_label = text(&group["label"]);
            let min = group["min"].as_u64().unwrap_or(0);
            let max = group["max"].as_u64().unwrap_or(0);
            let selected = selection
                .choices
                .get(&group_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut group_view = column().gap_1().pt_1().child(crate::ember::field_label(
                format!("{group_label} ({min}–{max})"),
                cx,
            ));
            for (oi, option) in group["options"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let option_id = text(&option["id"]);
                let option_label = text(&option["label"]);
                let checked = selected.iter().any(|id| id == &option_id);
                group_view = group_view.child(
                    Checkbox::new(format!("ext-dl-option-{gi}-{oi}"))
                        .label(option_label)
                        .checked(checked)
                        .disabled(selection.busy || self.busy)
                        .on_change(cx.listener(move |v, on, _, cx| {
                            v.toggle_download_option(gi, oi, *on, cx);
                        })),
                );
            }
            card = card.child(group_view);
        }
        let validity = catalog_selection_error(entry, &selection.choices);
        let valid = validity.is_none();
        if let Some(error) = &validity {
            card = card.child(extension_inline_error(error, cx));
        }
        if let Some(plan) = &selection.plan {
            let bytes_local = plan["bytes_local"].as_u64().unwrap_or(0);
            let bytes_to_fetch = plan["bytes_to_fetch"].as_u64().unwrap_or(0);
            card = card
                .child(crate::ember::notice_kind(
                    format!(
                        "{} available locally · {} to download",
                        format_mib(bytes_local),
                        format_mib(bytes_to_fetch)
                    ),
                    crate::ember::NoticeKind::Info,
                    cx,
                ))
                .child(crate::ember::field_label("Selected files", cx));
            let files = plan["bundle"]["files"].as_array();
            if let Some(files) = files {
                for file in files {
                    card = card.child(caption(
                        format!("{}/{}", text(&file["source"]), text(&file["path"])),
                        cx,
                    ));
                }
            }
        }
        let label = if selection.busy {
            if selection.plan.is_some() {
                "Queueing…"
            } else {
                "Reviewing…"
            }
        } else if selection.plan.is_some() {
            "Download selected files"
        } else {
            "Review download"
        };
        card = card.child(
            control("ext-dl-submit", label, true, cx)
                .disabled(selection.busy || self.busy || !valid)
                .on_click(cx.listener(|v, _, _, cx| v.submit_extension_download(cx))),
        );
        if let Some(message) = &selection.message {
            card = card.child(extension_inline_status(message, cx));
        }
        if let Some(error) = &selection.error {
            card = card.child(extension_inline_error(error, cx));
        }
        card
    }
}

fn extension_field(
    label: impl Into<SharedString>,
    input: &Entity<InputState>,
    disabled: bool,
    cx: &App,
) -> Div {
    column()
        .gap_1()
        .child(crate::ember::field_label(label, cx))
        .child(crate::ember::field(input, cx).disabled(disabled))
}

fn install_plan_view(plan: &Value, cx: &App) -> Div {
    let mut view = column()
        .gap_2()
        .pt_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(crate::ember::field_label("Install plan", cx));
    if let Some(warning) = plan["warning"]
        .as_str()
        .filter(|warning| !warning.is_empty())
    {
        view = view.child(crate::ember::notice_kind(
            warning,
            crate::ember::NoticeKind::Warning,
            cx,
        ));
    }
    for line in install_plan_lines(plan) {
        view = view.child(caption(line, cx));
    }
    view
}

#[cfg(test)]
mod tests {
    use super::{
        BTreeMap, ExtensionDownloads, ExtensionSettings, SettingInput, SettingKind,
        build_setting_editors, catalog_choice_body, catalog_selection_error,
        default_catalog_selection, format_mib, install_confirmation_body, install_plan_lines,
        local_install_plan_body, local_install_ready, managed_install_plan_body,
        manifest_needs_native, manifest_requires_checkout, parse_engine_manifest,
        parse_installed_response, parse_recipes_response, set_catalog_choice, setting_hint,
        setting_value, validate_engine_manifest,
    };
    use serde_json::{Value, json};

    fn sample_manifest() -> Value {
        json!({
            "manifest_version": 1,
            "id": "fixture.chat",
            "display_name": "Fixture",
            "version": "1.0",
            "launch": {"argv": ["{executable}", "{port}"]},
            "install": {"method": "external"},
            "models": {"catalog": []}
        })
    }

    #[test]
    fn validates_engine_manifest_shape_and_normalizes_models() {
        let mut manifest = sample_manifest();
        manifest.as_object_mut().unwrap().remove("models");
        let parsed = validate_engine_manifest(manifest).unwrap();
        assert_eq!(parsed["models"], json!({"catalog": []}));

        let bundled = include_str!("../../../engine-extensions/rapid-mlx/engine.json");
        let parsed = parse_engine_manifest(bundled).unwrap();
        assert_eq!(parsed["id"], "brazier.rapid-mlx");

        let mut missing_id = sample_manifest();
        missing_id["id"] = json!("");
        assert!(validate_engine_manifest(missing_id).is_err());

        let mut invalid_id = sample_manifest();
        invalid_id["id"] = json!("Bad.Engine");
        assert!(validate_engine_manifest(invalid_id).is_err());

        let mut missing_argv = sample_manifest();
        missing_argv["launch"] = json!({});
        assert!(validate_engine_manifest(missing_argv).is_err());

        let mut bad_method = sample_manifest();
        bad_method["install"]["method"] = json!("archive");
        assert!(validate_engine_manifest(bad_method).is_err());

        let mut bad_version = sample_manifest();
        bad_version["manifest_version"] = json!(2);
        assert!(validate_engine_manifest(bad_version).is_err());

        assert!(parse_engine_manifest("{").is_err());
        assert!(parse_engine_manifest("[]").is_err());
    }

    #[test]
    fn builds_managed_and_local_install_requests() {
        let manifest = sample_manifest();
        assert_eq!(
            managed_install_plan_body(&manifest),
            json!({"manifest": manifest, "models": []})
        );

        let mut plan = json!({
            "package": {
                "request": {"manifest": manifest, "executable": "/opt/engine", "models": []},
                "executable_sha256": "abc"
            },
            "setup": [],
            "warning": "warning",
            "plan_hash": "hash-1"
        });
        let body = install_confirmation_body(&plan).unwrap();
        assert_eq!(body["plan_hash"], "hash-1");
        assert_eq!(body["request"]["executable"], "/opt/engine");
        plan.as_object_mut().unwrap().remove("package");
        assert!(install_confirmation_body(&plan).is_err());

        let body = local_install_plan_body(
            &manifest,
            " /bin/engine ",
            " /bin/native ",
            "",
            " demo ",
            " /models/demo ",
        );
        assert_eq!(body["executable"], "/bin/engine");
        assert_eq!(body["native_executable"], "/bin/native");
        assert_eq!(body["engine_dir"], Value::Null);
        assert_eq!(
            body["models"],
            json!([{"model_ref": "demo", "path": "/models/demo"}])
        );
        let body = local_install_plan_body(&manifest, "/bin/engine", "", "", "demo", "");
        assert_eq!(body["models"], json!([]));
        assert_eq!(body["native_executable"], Value::Null);

        let mut native = manifest.clone();
        native["launch"]["argv"] = json!(["{executable}", "{native_executable}", "{port}"]);
        assert!(manifest_needs_native(&native));
        assert!(!local_install_ready(&native, "/bin/e", "", "", "", ""));
        assert!(local_install_ready(&native, "/bin/e", "/bin/n", "", "", ""));
        assert!(!local_install_ready(
            &manifest, "/bin/e", "", "", "demo", ""
        ));
        assert!(local_install_ready(
            &manifest,
            "/bin/e",
            "",
            "",
            "demo",
            "/models/demo"
        ));

        let mut checkout = manifest.clone();
        checkout["install"]["requires_checkout"] = json!(true);
        assert!(manifest_requires_checkout(&checkout));
        assert!(!local_install_ready(&checkout, "/bin/e", "", "", "", ""));
        assert!(local_install_ready(
            &checkout,
            "/bin/e",
            "",
            "/checkout",
            "",
            ""
        ));
    }

    #[test]
    fn summarizes_install_plans_for_review() {
        let plan = json!({
            "package": {
                "request": {
                    "manifest": sample_manifest(),
                    "executable": "/bin/engine",
                    "native_executable": "/bin/native",
                    "engine_dir": "/checkout",
                    "models": [{"model_ref": "demo", "path": "/models/demo"}]
                },
                "executable_sha256": "abc123",
                "native_sha256": "def456"
            },
            "setup": [{"label": "Deploy", "program": "uv", "args": ["pip", "install"]}],
            "warning": "This engine executes native code.",
            "plan_hash": "hash"
        });
        let lines = install_plan_lines(&plan).join("\n");
        assert!(lines.contains("Engine: Fixture · 1.0"));
        assert!(lines.contains("Executable: /bin/engine"));
        assert!(lines.contains("Executable SHA-256: abc123"));
        assert!(lines.contains("Native executable: /bin/native"));
        assert!(lines.contains("Engine checkout: /checkout"));
        assert!(lines.contains("Model binding: demo → /models/demo"));
        assert!(lines.contains("Setup: Deploy (uv pip install)"));
    }

    #[test]
    fn parses_and_serializes_setting_values() {
        let boolean = json!({"type": "boolean", "title": "Enabled"});
        assert_eq!(
            setting_value(&boolean, SettingInput::Toggle(true)).unwrap(),
            Some(json!(true))
        );

        let choice = json!({"type": "string", "title": "Mode", "enum": ["fast", "safe"]});
        assert_eq!(
            setting_value(&choice, SettingInput::Enum(json!("safe"))).unwrap(),
            Some(json!("safe"))
        );
        assert!(setting_value(&choice, SettingInput::Enum(json!("turbo"))).is_err());

        let list = json!({"type": "array", "title": "Stop words"});
        assert_eq!(
            setting_value(&list, SettingInput::Lines("alpha\n\n beta \n".into())).unwrap(),
            Some(json!(["alpha", "beta"]))
        );

        let text = json!({"type": "string", "title": "Name"});
        assert_eq!(
            setting_value(&text, SettingInput::Text(" value ".into())).unwrap(),
            Some(json!(" value "))
        );

        let integer = json!({"type": "integer", "title": "Threads", "minimum": 1, "maximum": 8});
        assert_eq!(
            setting_value(&integer, SettingInput::Text("4".into())).unwrap(),
            Some(json!(4))
        );
        assert_eq!(
            setting_value(&integer, SettingInput::Text("".into())).unwrap(),
            None
        );
        assert!(setting_value(&integer, SettingInput::Text("4.5".into())).is_err());
        assert!(setting_value(&integer, SettingInput::Text("9".into())).is_err());

        let number = json!({"type": "number", "title": "Ratio", "minimum": 0.1, "maximum": 0.9});
        assert_eq!(
            setting_value(&number, SettingInput::Text("0.5".into())).unwrap(),
            Some(json!(0.5))
        );
        assert!(setting_value(&number, SettingInput::Text("0.05".into())).is_err());
        assert!(setting_value(&number, SettingInput::Text("nope".into())).is_err());
        assert_eq!(setting_hint(&number).as_deref(), Some("Range: 0.1–0.9"));
    }

    #[test]
    fn validates_catalog_selection_and_recommended_defaults() {
        let entry = json!({
            "id": "model-a",
            "label": "Model A",
            "groups": [
                {
                    "id": "quant",
                    "label": "Weights",
                    "min": 1,
                    "max": 1,
                    "options": [
                        {"id": "q4", "label": "Q4", "files": []},
                        {"id": "q8", "label": "Q8", "files": []}
                    ]
                },
                {
                    "id": "vision",
                    "label": "Vision",
                    "min": 0,
                    "max": 2,
                    "options": [
                        {"id": "a", "label": "A", "files": []},
                        {"id": "b", "label": "B", "files": []}
                    ]
                }
            ],
            "recommended": {"label": "Fast", "choices": {"quant": ["q8"]}}
        });
        let selection = default_catalog_selection("fixture.chat", &entry);
        assert_eq!(selection.entry_id, "model-a");
        assert_eq!(selection.choices["quant"], vec!["q8"]);
        assert!(selection.choices["vision"].is_empty());
        assert!(catalog_selection_error(&entry, &selection.choices).is_none());
        assert_eq!(
            catalog_choice_body(&selection)["choices"]["quant"],
            json!(["q8"])
        );

        let mut choices = selection.choices.clone();
        let quant = &entry["groups"][0];
        set_catalog_choice(&mut choices, quant, "q4", true);
        assert_eq!(choices["quant"], vec!["q4"]);
        set_catalog_choice(&mut choices, quant, "q8", true);
        assert_eq!(choices["quant"], vec!["q8"]);
        set_catalog_choice(&mut choices, quant, "q8", false);
        assert!(choices["quant"].is_empty());
        let invalid = catalog_selection_error(&entry, &choices).unwrap();
        assert!(invalid.contains("exactly 1"));

        let vision = &entry["groups"][1];
        set_catalog_choice(&mut choices, quant, "q4", true);
        set_catalog_choice(&mut choices, vision, "a", true);
        set_catalog_choice(&mut choices, vision, "b", true);
        set_catalog_choice(&mut choices, vision, "a", false);
        assert_eq!(choices["vision"], vec!["b"]);
        assert!(catalog_selection_error(&entry, &choices).is_none());

        let deps = json!({
            "id": "dependent",
            "label": "Dependent",
            "groups": [
                {
                    "id": "g",
                    "label": "G",
                    "min": 1,
                    "max": 1,
                    "options": [
                        {"id": "a", "label": "A", "files": [], "requires": ["h.b"]},
                        {"id": "b", "label": "B", "files": []}
                    ]
                },
                {
                    "id": "h",
                    "label": "H",
                    "min": 0,
                    "max": 1,
                    "options": [
                        {"id": "a", "label": "HA", "files": []},
                        {"id": "b", "label": "HB", "files": [], "conflicts_with": ["g.b"]}
                    ]
                }
            ]
        });
        let mut deps_choices = BTreeMap::new();
        deps_choices.insert("g".to_owned(), vec!["a".to_owned()]);
        deps_choices.insert("h".to_owned(), vec![]);
        assert!(
            catalog_selection_error(&deps, &deps_choices)
                .unwrap()
                .contains("requires")
        );
        deps_choices.insert("h".to_owned(), vec!["b".to_owned()]);
        assert!(catalog_selection_error(&deps, &deps_choices).is_none());
        deps_choices.insert("g".to_owned(), vec!["b".to_owned()]);
        assert!(
            catalog_selection_error(&deps, &deps_choices)
                .unwrap()
                .contains("conflicts")
        );

        assert_eq!(format_mib(1024 * 1024), "1.0 MiB");
    }

    fn catalog_fixture() -> (Value, Value, Value) {
        let entry_a = json!({
            "id": "model-a",
            "label": "Model A",
            "groups": [
                {
                    "id": "quant",
                    "label": "Weights",
                    "min": 1,
                    "max": 1,
                    "options": [
                        {"id": "q4", "label": "Q4", "files": []},
                        {"id": "q8", "label": "Q8", "files": []}
                    ]
                },
                {
                    "id": "vision",
                    "label": "Vision",
                    "min": 0,
                    "max": 2,
                    "options": [
                        {"id": "a", "label": "A", "files": []},
                        {"id": "b", "label": "B", "files": []}
                    ]
                }
            ],
            "recommended": {"label": "Fast", "choices": {"quant": ["q8"]}}
        });
        let entry_b = json!({
            "id": "model-b",
            "label": "Model B",
            "groups": [
                {
                    "id": "quant",
                    "label": "Weights",
                    "min": 1,
                    "max": 1,
                    "options": [
                        {"id": "q4", "label": "Q4", "files": []},
                        {"id": "q8", "label": "Q8", "files": []}
                    ]
                }
            ],
            "recommended": {"label": "Fast", "choices": {"quant": ["q4"]}}
        });
        (entry_a.clone(), entry_a, entry_b)
    }

    fn downloads_fixture(entry_a: &Value, entry_b: &Value) -> ExtensionDownloads {
        let engines = vec![json!({
            "id": "fixture.chat",
            "display_name": "Fixture",
            "models": {"catalog": [entry_a, entry_b]}
        })];
        let mut downloads = ExtensionDownloads {
            engines,
            loaded: true,
            ..Default::default()
        };
        downloads.reconcile();
        downloads
    }

    #[test]
    fn catalog_refresh_preserves_compatible_choices_and_state() {
        let (entry_a, _, entry_b) = catalog_fixture();
        let mut downloads = downloads_fixture(&entry_a, &entry_b);
        assert_eq!(downloads.selected_model.as_deref(), Some("model-a"));
        {
            let selection = downloads.selection.as_mut().unwrap();
            assert_eq!(selection.choices["quant"], vec!["q8"]);
            selection.choices.insert("quant".into(), vec!["q4".into()]);
            selection.choices.insert("vision".into(), vec!["b".into()]);
            selection.plan = Some(json!({"plan_hash": "hash-1"}));
            selection.message = Some("Queued download job-1".into());
            selection.error = Some("old error".into());
        }

        let revision = downloads.revision;
        downloads.reconcile();
        assert_eq!(downloads.revision, revision);
        {
            let selection = downloads.selection.as_ref().unwrap();
            assert_eq!(selection.choices["quant"], vec!["q4"]);
            assert_eq!(selection.choices["vision"], vec!["b"]);
            assert_eq!(selection.plan, Some(json!({"plan_hash": "hash-1"})));
            assert_eq!(selection.message.as_deref(), Some("Queued download job-1"));
            assert_eq!(selection.error.as_deref(), Some("old error"));
        }

        // A changed catalog entry keeps still-valid choices but drops stale plan/feedback.
        let mut updated_a = entry_a.clone();
        updated_a["groups"][0]["options"][0]["files"] = json!(["new-file"]);
        downloads.engines = vec![json!({
            "id": "fixture.chat",
            "display_name": "Fixture",
            "models": {"catalog": [updated_a, entry_b]}
        })];
        downloads.reconcile();
        assert!(downloads.revision > revision);
        {
            let selection = downloads.selection.as_ref().unwrap();
            assert_eq!(selection.choices["quant"], vec!["q4"]);
            assert_eq!(selection.choices["vision"], vec!["b"]);
            assert!(selection.plan.is_none());
            assert!(selection.message.is_none());
            assert!(selection.error.is_none());
        }

        // Removed choices fall back to the updated entry's defaults.
        let mut trimmed_a = entry_a.clone();
        trimmed_a["groups"][0]["options"] = json!([{"id": "q8", "label": "Q8", "files": []}]);
        downloads.engines = vec![json!({
            "id": "fixture.chat",
            "display_name": "Fixture",
            "models": {"catalog": [trimmed_a, entry_b]}
        })];
        downloads.reconcile();
        {
            let selection = downloads.selection.as_ref().unwrap();
            assert_eq!(selection.choices["quant"], vec!["q8"]);
            assert_eq!(selection.choices["vision"], vec!["b"]);
        }
    }

    #[test]
    fn selecting_the_same_download_target_is_a_noop_and_models_reset_choices() {
        let (entry_a, _, entry_b) = catalog_fixture();
        let mut downloads = downloads_fixture(&entry_a, &entry_b);
        {
            let selection = downloads.selection.as_mut().unwrap();
            selection.choices.insert("quant".into(), vec!["q4".into()]);
            selection.plan = Some(json!({"plan_hash": "hash"}));
            selection.message = Some("Queued download".into());
        }
        let revision = downloads.revision;
        downloads.select_engine("fixture.chat".into());
        downloads.select_model("model-a".into());
        assert_eq!(downloads.revision, revision);
        assert_eq!(
            downloads.selection.as_ref().unwrap().choices["quant"],
            vec!["q4"]
        );

        downloads.select_model("model-b".into());
        assert!(downloads.revision > revision);
        let selection = downloads.selection.as_ref().unwrap();
        assert_eq!(selection.entry_id, "model-b");
        assert_eq!(selection.choices["quant"], vec!["q4"]);
        assert!(selection.plan.is_none());
        assert!(selection.message.is_none());
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn changing_any_setting_field_clears_stale_feedback(cx: &mut gpui_kit::TestAppContext) {
        for (key, property) in [
            ("name", json!({"type": "string", "title": "Name"})),
            ("ratio", json!({"type": "number", "title": "Ratio"})),
            ("stops", json!({"type": "array", "title": "Stops"})),
        ] {
            crate::interactions::in_workspace(cx, |view, _, w, cx| {
                let view = view.clone();
                view.update(cx, |v, cx| {
                    let mut properties = serde_json::Map::new();
                    properties.insert(key.into(), property);
                    let editors = build_setting_editors(&properties, &BTreeMap::new(), w, cx);
                    let settings = v.manage.extension_settings.insert(ExtensionSettings {
                        engine_id: "fixture.chat".into(),
                        editors,
                        message: Some("Settings saved".into()),
                        error: Some("stale error".into()),
                        busy: false,
                        loading: false,
                        loaded: true,
                        removing: false,
                        request: 1,
                    });
                    match &settings.editors[0].kind {
                        SettingKind::Text(input) => {
                            let input = input.clone();
                            input.update(cx, |state, cx| state.replace_all("changed", w, cx));
                        }
                        SettingKind::Area(area) => {
                            let area = area.clone();
                            area.update(cx, |state, cx| state.replace_all("alpha", w, cx));
                        }
                        _ => panic!("expected text or area setting"),
                    }
                    cx.defer_in(w, move |v, _, _| {
                        let settings = v.manage.extension_settings.as_ref().unwrap();
                        assert!(settings.message.is_none(), "{key} message");
                        assert!(settings.error.is_none(), "{key} error");
                    });
                });
            })
            .await;
        }

        crate::interactions::in_workspace(cx, |view, _, w, cx| {
            view.update(cx, |v, cx| {
                let properties = json!({
                    "enabled": {"type": "boolean", "title": "Enabled"},
                    "mode": {"type": "string", "title": "Mode", "enum": ["fast", "safe"]}
                });
                let properties = properties.as_object().unwrap().clone();
                let editors = build_setting_editors(&properties, &BTreeMap::new(), w, cx);
                v.manage.extension_settings = Some(ExtensionSettings {
                    engine_id: "fixture.chat".into(),
                    editors,
                    message: None,
                    error: None,
                    busy: false,
                    loading: false,
                    loaded: true,
                    removing: false,
                    request: 1,
                });
                let index = |v: &crate::Desktop, key: &str| {
                    v.manage
                        .extension_settings
                        .as_ref()
                        .unwrap()
                        .editors
                        .iter()
                        .position(|editor| editor.key == key)
                        .unwrap()
                };
                let arm = |v: &mut crate::Desktop| {
                    let settings = v.manage.extension_settings.as_mut().unwrap();
                    settings.message = Some("Settings saved".into());
                    settings.error = Some("stale error".into());
                };
                let clear = |v: &crate::Desktop, field: &str| {
                    let settings = v.manage.extension_settings.as_ref().unwrap();
                    assert!(settings.message.is_none(), "{field} message");
                    assert!(settings.error.is_none(), "{field} error");
                };

                let enabled = index(v, "enabled");
                arm(v);
                v.set_setting_bool(enabled, true);
                clear(v, "enabled");

                let mode = index(v, "mode");
                arm(v);
                v.manage.extension_settings_open = Some(mode);
                v.set_setting_enum(mode, json!("safe"));
                clear(v, "mode");
                assert!(v.manage.extension_settings_open.is_none());
            });
        })
        .await;
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn enum_setting_dropdown_opens_selects_and_dismisses(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::{ScrollDelta, point, px};
        crate::interactions::in_workspace(cx, |view, _, w, cx| {
            view.update(cx, |v, cx| {
                v.page = crate::workspace::Page::Runtimes;
                v.manage.extension_installed = vec![json!({
                    "id": "fixture.chat",
                    "display_name": "Fixture",
                    "version": "1.0",
                    "models": {"catalog": []}
                })];
                v.manage.extension_selected = Some("fixture.chat".into());
                v.manage.extension_active = Some("fixture.chat".into());
                let mut properties = serde_json::Map::new();
                properties.insert(
                    "mode".into(),
                    json!({"type": "string", "title": "Mode", "enum": ["fast", "safe"]}),
                );
                let editors = build_setting_editors(&properties, &BTreeMap::new(), w, cx);
                v.manage.extension_settings = Some(ExtensionSettings {
                    engine_id: "fixture.chat".into(),
                    editors,
                    message: None,
                    error: None,
                    busy: false,
                    loading: false,
                    loaded: true,
                    removing: false,
                    request: 1,
                });
                cx.notify();
            });
            w.render_frame(cx);
            w.scroll(
                "check-rt-updates",
                ScrollDelta::Pixels(point(px(0.), px(-6000.))),
                cx,
            );
            w.render_frame(cx);
            assert!(w.find("ext-setting-0").visible());
            assert!(w.try_find("ext-setting-0-0").is_none());

            w.click("ext-setting-0", cx);
            w.render_frame(cx);
            assert_eq!(view.read(cx).manage.extension_settings_open, Some(0));
            assert!(w.find("ext-setting-0-0").visible());
            assert!(w.find("ext-setting-0-1").visible());

            w.click("ext-setting-0-1", cx);
            w.render_frame(cx);
            let state = view.read(cx);
            assert!(state.manage.extension_settings_open.is_none());
            assert!(matches!(
                &state.manage.extension_settings.as_ref().unwrap().editors[0].kind,
                SettingKind::Enum { value, .. } if value == &json!("safe")
            ));
            assert!(w.try_find("ext-setting-0-1").is_none());

            w.click("ext-setting-0", cx);
            w.render_frame(cx);
            assert_eq!(view.read(cx).manage.extension_settings_open, Some(0));
            w.press("escape", cx);
            w.render_frame(cx);
            assert!(view.read(cx).manage.extension_settings_open.is_none());
        })
        .await;
    }

    #[test]
    fn parses_recipe_and_installed_inventory_responses() {
        let manifest = sample_manifest();
        assert_eq!(
            parse_recipes_response(&json!({"recipes": [manifest]})),
            vec![manifest.clone()]
        );
        assert_eq!(
            parse_recipes_response(&json!({"data": [manifest]})),
            vec![manifest.clone()]
        );
        let installed = parse_installed_response(&json!({
            "extensions": [{"request": {"manifest": manifest}, "executable_sha256": "abc"}]
        }));
        assert_eq!(installed, vec![manifest]);
    }
}
