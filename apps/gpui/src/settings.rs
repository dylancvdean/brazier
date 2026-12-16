//! Settings for the selected host. The daemon owns host configuration. Display
//! and chat-title preferences are local and remain available while offline.
pub mod appearance;
mod automations;
mod integrations;
pub(crate) mod schema;
mod server;
use super::*;
use anyhow::{Result, ensure};
use panels::entries;
use schema::{Field, Kind};
use serde_json::json;
use std::collections::HashMap;
use workspace::preferences::Change;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Engine,
    Chat,
    Agent,
    Computer,
    Generate,
    Voice,
    Web,
    Server,
    Automations,
    Mcp,
    Remote,
    Advanced,
}
use Section::*;
impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Engine => "Engine",
            Chat => "Chat",
            Agent => "Agent",
            Computer => "Computer Use",
            Generate => "Generate",
            Voice => "Voice",
            Web => "Web Search",
            Server => "OpenAI Server",
            Automations => "Automations",
            Mcp => "MCP Servers",
            Remote => "Remote Models",
            Advanced => "Advanced",
        }
    }
}

#[derive(Default)]
pub struct Form {
    original: Value,
    pub(crate) draft: Value,
    pub(crate) inputs: HashMap<&'static str, Entity<InputState>>,
    areas: HashMap<&'static str, Entity<TextareaState>>,
    editing: Option<Value>,
    expanded: Option<&'static str>,
    confirm: Option<String>,
    clear_key: bool,
    pub tab: usize,
    pub issued_key: Option<String>,
    pub pending: Option<shell::Entry>,
    record: Option<automations::Record>,
}

fn display(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            shlex::try_join(items.iter().filter_map(Value::as_str)).unwrap_or_default()
        }
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

impl Form {
    pub fn open(section: Section, data: &Value, w: &mut Window, cx: &mut Context<Desktop>) -> Self {
        if matches!(section, Mcp | Remote) {
            return Self::default();
        }
        let source = if section == Automations {
            &data["settings"]
        } else {
            data
        };
        Self::new(schema::fields(section), source, w, cx)
    }

    pub(crate) fn new(
        fields: &[Field],
        source: &Value,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let mut form = Self {
            original: source.clone(),
            draft: source.clone(),
            ..Default::default()
        };
        for &field in fields {
            if let Field::Multiline(key, label) = field {
                let area = cx.new(|cx| {
                    TextareaState::new(w, cx)
                        .rows(if key == "dream_prompt" { 8 } else { 3 })
                        .placeholder(label)
                });
                area.update(cx, |s, cx| s.set_value(text(&source[key]), w, cx));
                cx.subscribe(&area, |_, _, _: &InputEvent, cx| cx.notify())
                    .detach();
                form.areas.insert(key, area);
            }
            if let Field::Input(key, _, kind) = field {
                let secret = matches!(kind, Kind::Password);
                let hint = if key == "notify_webhook_url" && source["key_saved"] == true {
                    "Leave blank to keep the saved URL".into()
                } else if secret && source["key_saved"] != true && source["has_api_key"] != true {
                    "Optional".into()
                } else {
                    kind.hint()
                };
                let input = cx.new(|cx| InputState::new(w, cx).masked(secret).placeholder(hint));
                if !secret && !source[key].is_null() {
                    let value = match kind {
                        Kind::Decimal(..) => source[key]
                            .as_f64()
                            .map(crate::ember::format_decimal)
                            .unwrap_or_else(|| display(&source[key])),
                        _ => display(&source[key]),
                    };
                    input.update(cx, |state, cx| state.set_value(value, w, cx));
                }
                cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify())
                    .detach();
                form.inputs.insert(key, input);
            }
        }
        form
    }

    fn has_editor(&self, section: Section) -> bool {
        match section {
            Mcp | Remote => self.editing.is_some(),
            Automations => self.tab == 0 || self.record.is_some(),
            Server => false,
            _ => true,
        }
    }

    fn command(&self, section: Section, cx: &App) -> Result<Option<Change>> {
        if let Some(record) = self.record {
            return record.command(&self.original, self.patch(record.fields(), cx)?);
        }
        let patch = self.patch(schema::fields(section), cx)?;
        if let Some(existing) = &self.editing {
            return integrations::integration(section, existing, self.original.clone(), patch);
        }
        if patch == json!({}) {
            return Ok(None);
        }
        if section == Automations {
            return automations::settings_change(&self.original, patch).map(Some);
        }
        Ok(Some(Change::Settings(
            section,
            self.original.clone(),
            patch,
        )))
    }

    pub fn dirty(&self, section: Section, cx: &App) -> bool {
        self.issued_key.is_some()
            || (section == Server && self.server_dirty(cx))
            || (self.has_editor(section) && self.has_unsaved_changes(section, cx))
    }

    pub(crate) fn source_matches(&self, section: Section, data: &Value) -> bool {
        if matches!(section, Mcp | Remote) {
            return true;
        }
        let source = if section == Automations {
            &data["settings"]
        } else {
            data
        };
        self.original == *source
    }

    fn has_unsaved_changes(&self, section: Section, cx: &App) -> bool {
        if self.clear_key {
            return true;
        }
        if self.record.is_some() || self.editing.is_some() {
            return !matches!(self.command(section, cx), Ok(None));
        }
        for &field in schema::fields(section) {
            match field {
                Field::Input(key, _, kind) => {
                    if matches!(kind, Kind::Password) {
                        if !self.inputs[key].read(cx).value().trim().is_empty() {
                            return true;
                        }
                        continue;
                    }
                    if self.inputs[key].read(cx).value().as_ref() != display(&self.original[key]) {
                        return true;
                    }
                }
                Field::Multiline(key, _) => {
                    if self.areas[key].read(cx).value().as_ref() != text(&self.original[key]) {
                        return true;
                    }
                }
                Field::Flag(k, _) | Field::Model(k, _) | Field::Choice(k, ..) => {
                    if self.original[k] != self.draft[k] {
                        return true;
                    }
                }
                Field::RunAs => {
                    if self.original["agent_id"] != self.draft["agent_id"] {
                        return true;
                    }
                }
                Field::Targets => {
                    if self.original["target"] != self.draft["target"] {
                        return true;
                    }
                }
                Field::PowerTools => {
                    if self.original["power_tools"] != self.draft["power_tools"] {
                        return true;
                    }
                }
                Field::Heading(_) | Field::Hint(_) => {}
            }
        }
        false
    }

    pub(crate) fn patch(&self, fields: &[Field], cx: &App) -> Result<Value> {
        let mut changes = json!({});
        for &field in fields {
            let key = match field {
                Field::Input(key, label, kind) => {
                    let raw = self.inputs[key].read(cx).value();
                    let value = if matches!(kind, Kind::Password) {
                        if self.clear_key {
                            if key != "api_key" {
                                Value::Null
                            } else {
                                json!("")
                            }
                        } else if raw.trim().is_empty() {
                            continue;
                        } else {
                            json!(raw.trim())
                        }
                    } else {
                        if raw.as_ref() == display(&self.original[key])
                            && !matches!(kind, Kind::Required(_))
                        {
                            continue;
                        }
                        let parsed = kind.parse(label, &raw)?;
                        if parsed == self.original[key] {
                            continue;
                        }
                        parsed
                    };
                    changes[key] = value;
                    continue;
                }
                Field::Flag(k, _) | Field::Model(k, _) | Field::Choice(k, ..) => k,
                Field::Multiline(key, _) => {
                    let value = self.areas[key].read(cx).value();
                    if value.as_ref() != text(&self.original[key]) {
                        changes[key] = json!(value.trim());
                    }
                    continue;
                }
                Field::RunAs => "agent_id",
                Field::Targets => "target",
                Field::PowerTools => "power_tools",
                _ => continue,
            };
            if self.original[key] != self.draft[key] {
                changes[key] = self.draft[key].clone();
            }
        }
        Ok(changes)
    }

    pub(crate) fn acknowledge(&mut self, patch: &serde_json::Map<String, Value>) {
        for (key, value) in patch {
            self.original[key] = value.clone();
        }
    }
}

fn action(
    id: impl Into<ElementId>,
    label: &'static str,
    change: Change,
    cx: &Context<Desktop>,
) -> Button {
    task(id, label, Command::Configure(change), cx)
}

impl Desktop {
    fn setting_choice(
        &self,
        key: &'static str,
        i: usize,
        value: &str,
        label: String,
        cx: &Context<Self>,
    ) -> Button {
        let selected = self.settings.draft[key] == value
            || (value.is_empty() && self.settings.draft[key].is_null());
        let unavailable = key == "default_runtime_id"
            && entries(&self.panel["capabilities"]["runtimes"])
                .iter()
                .any(|r| r["id"] == value && r["available"] == false);
        let value = value.to_owned();
        choice_button((key, i), label, selected, cx)
            .disabled(self.busy || unavailable)
            .on_click(cx.listener(move |v, _, w, cx| {
                v.settings.draft[key] = if value.is_empty() {
                    Value::Null
                } else {
                    json!(value)
                };
                if key == "target" {
                    let layers = &v.settings.inputs["gpu_layers"];
                    if value == "cpu" || layers.read(cx).value().as_ref() == "0" {
                        layers.update(cx, |s, cx| {
                            s.set_value(if value == "cpu" { "0" } else { "-1" }, w, cx)
                        });
                    }
                }
                v.settings.expanded = None;
                cx.notify()
            }))
    }

    fn model_setting(&self, key: &'static str, label: &'static str, cx: &Context<Self>) -> Div {
        let active = self.settings.expanded == Some(key);
        let id = text(&self.settings.draft[key]);
        let mut content = column().gap_2().child(
            row()
                .gap_2()
                .flex_wrap()
                .justify_between()
                .child(label)
                .child(
                    crate::ember::select(
                        key,
                        if id.is_empty() {
                            "Automatic".to_owned()
                        } else {
                            model_name(&id)
                        },
                        Some(Glyph::Box),
                        cx,
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.settings.expanded = (!active).then_some(key);
                        cx.notify()
                    })),
                ),
        );
        if active {
            content = content.child(self.setting_choice(key, 0, "", "Automatic".into(), cx));
            for (i, m) in self.models.iter().enumerate() {
                let id = text(&m["id"]);
                let usable = match key {
                    "default_voice_model" => {
                        id.starts_with("vllm-omni:")
                            || id.starts_with("fish-mlx:")
                            || entries(&m["operations"])
                                .iter()
                                .any(|op| op == "realtime-voice")
                    }
                    "whisper_model" => id.starts_with("whisper:") || m["engine"] == "whisper.cpp",
                    "streaming_asr_model" => {
                        id.starts_with("streaming-asr:") || m["engine"] == "streaming-asr"
                    }
                    "default_image_gen_model" => panels::supports_media(m, "image"),
                    "default_video_gen_model" => panels::supports_media(m, "video"),
                    "fallback_model" => chat_model(m) && !id.starts_with("remote:"),
                    _ => chat_model(m),
                };
                if usable {
                    content =
                        content.child(self.setting_choice(key, i + 1, &id, model_name(&id), cx));
                }
            }
        }
        content
    }

    fn settings_fields(&self, fields: &[Field], cx: &Context<Self>) -> Div {
        let form = &self.settings;
        let mut content = column().gap_3().text_size(px(13.));
        for &field in fields {
            content = match field {
                Field::Multiline(key, label) => content
                    .child(caption(label, cx))
                    .child(crate::ember::text_area(&form.areas[key], cx).disabled(self.busy)),
                Field::RunAs => {
                    let mut choices = row()
                        .gap_2()
                        .flex_wrap()
                        .child("Run as")
                        .child(self.setting_choice("agent_id", 0, "", "Standalone".into(), cx));
                    for (i, agent) in entries(&self.panel["agents"])
                        .iter()
                        .filter(|a| a["status"] != "retired")
                        .enumerate()
                    {
                        choices = choices.child(self.setting_choice(
                            "agent_id",
                            i + 1,
                            &text(&agent["id"]),
                            text(&agent["name"]),
                            cx,
                        ));
                    }
                    content.child(choices)
                }
                Field::Heading(label) => content.child(
                    heading(label)
                        .mt_2()
                        .pt_4()
                        .border_t_1()
                        .border_color(cx.theme().border),
                ),
                Field::Hint(label) => content.child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().secondary_foreground)
                        .child(label),
                ),
                Field::Input(key, label, kind) => {
                    let secret = matches!(kind, Kind::Password);
                    if key == "brave_api_key"
                        && form.draft["web_search_provider"].as_str() != Some("brave")
                    {
                        continue;
                    }
                    if key == "id" && form.editing.as_ref().is_some_and(Value::is_object) {
                        content = content.child(caption(
                            format!("{label} · {}", text(&form.original[key])),
                            cx,
                        ));
                        continue;
                    }
                    if key == "fallback_model"
                        && form.record.is_none()
                        && form.draft["model_selection_policy"].as_str()
                            != Some("auto_fit_fallback")
                    {
                        continue;
                    }
                    if form.record == Some(automations::Record::Job) {
                        let kind = form.draft["schedule_kind"].as_str().unwrap_or("daily");
                        if (key == "interval_minutes" && kind != "interval")
                            || (matches!(key, "daily_hour" | "daily_minute") && kind != "daily")
                        {
                            continue;
                        }
                    }
                    let gated = match key {
                        "gpu_layers" => form.draft["target"] == "cpu",
                        "generation_memory_headroom_mb" => {
                            !form.draft["generation_memory_policy"].is_null()
                                && form.draft["generation_memory_policy"] != "auto"
                        }
                        _ => false,
                    };
                    let input = crate::ember::field(&form.inputs[key], cx)
                        .aria_label(label)
                        .disabled(
                            self.busy
                                || (secret && form.clear_key)
                                || gated
                                || (key == "server_port" && form.draft["enabled"] != true),
                        );
                    content = content.child(
                        row()
                            .gap_3()
                            .child(
                                div()
                                    .w(relative(0.40))
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(label),
                            )
                            .child(div().flex_1().min_w_0().child(input)),
                    );
                    if let Some(help) = schema::help(key) {
                        content = content.child(crate::ember::caption(help, cx));
                    }
                    if key == "brave_api_key"
                        && form.original["key_saved"] != true
                        && form.inputs[key].read(cx).value().trim().is_empty()
                    {
                        content = content.child(
                            caption(
                                "Brave is selected but no API key is saved; web search will fail until one is set.",
                                cx,
                            )
                            .text_color(cx.theme().danger),
                        );
                    }
                    if secret
                        && (form.original["key_saved"] == true
                            || form.original["has_api_key"] == true)
                    {
                        content = content.child(
                            crate::ember::toggle("clear-key")
                                .checked(form.clear_key)
                                .disabled(self.busy)
                                .label(if key == "notify_webhook_url" {
                                    "Remove saved webhook"
                                } else {
                                    "Remove saved API key"
                                })
                                .on_change(cx.listener(|v, on, _, cx| {
                                    v.settings.clear_key = *on;
                                    cx.notify()
                                })),
                        );
                    }
                    content
                }
                Field::Flag(key, label) => {
                    let gated = (key == "reload_llm_after_generation"
                        && form.draft["generation_memory_policy"] == "coresident")
                        || (key == "persistent_agent_enabled"
                            && self.panel["access"]["persistent_agent_allowed"] == false);
                    content.child(
                        crate::ember::toggle(key)
                            .label(label)
                            .checked(form.draft[key] == true)
                            .disabled(self.busy || gated)
                            .on_change(cx.listener(move |v, on, _, cx| {
                                v.settings.draft[key] = json!(*on);
                                cx.notify()
                            })),
                    )
                }
                Field::Choice(key, label, values) => {
                    let mut choices = crate::ember::group(cx).flex_wrap();
                    for (i, (value, name)) in values.iter().enumerate() {
                        choices =
                            choices.child(self.setting_choice(key, i, value, name.to_string(), cx));
                    }
                    content.child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(div().flex_1().min_w(px(140.)).child(label))
                            .child(choices),
                    )
                }
                Field::Model(key, label) => content.child(self.model_setting(key, label, cx)),
                Field::Targets => {
                    let hw = &self.panel["hardware"];
                    let recommended = text(&hw["recommended_target"]);
                    let mut choices = crate::ember::group(cx).flex_wrap().self_start();
                    let mut available_auto = true;
                    let mut details = column().gap_1();
                    for (i, target) in entries(&hw["targets"]).iter().enumerate() {
                        let id = text(&target["id"]);
                        let name = text(&target["name"]);
                        let available = target["available"] == true;
                        let detail = text(&target["detail"]);
                        if id == "auto" {
                            available_auto = available;
                            continue;
                        }
                        let label = if target["recommended"] == true {
                            format!("{name} · Recommended")
                        } else if !available {
                            format!("{name} · Unavailable")
                        } else {
                            name.clone()
                        };
                        let selected = form.draft["target"].as_str().unwrap_or("auto") == id;
                        let button = self
                            .setting_choice("target", i + 1, &id, label, cx)
                            .icon(Glyph::Cpu)
                            .disabled(self.busy || !available)
                            .tooltip(if detail.is_empty() {
                                if available {
                                    format!("Use {name}")
                                } else {
                                    format!("{name} is not available on this host")
                                }
                            } else {
                                detail.clone()
                            });
                        choices = choices.child(button);
                        if selected || !available || target["recommended"] == true {
                            let mut line = caption(
                                format!(
                                    "{name}{} · {}",
                                    if selected { " (selected)" } else { "" },
                                    if detail.is_empty() {
                                        if available {
                                            "Available on this host"
                                        } else {
                                            "Unavailable on this host"
                                        }
                                    } else {
                                        detail.as_str()
                                    }
                                ),
                                cx,
                            );
                            if selected {
                                line = line.text_color(cx.theme().primary);
                            }
                            details = details.child(line);
                        }
                    }
                    let automatic = if recommended.is_empty() {
                        "Automatic".into()
                    } else {
                        format!("Automatic · {recommended}")
                    };
                    let automatic_selected = form.draft["target"].as_str().unwrap_or("auto") == "auto";
                    choices = choices.child(
                        self.setting_choice("target", 0, "auto", automatic, cx)
                            .icon(Glyph::Cpu)
                            .disabled(self.busy || !available_auto)
                            .tooltip(if recommended.is_empty() {
                                "Let Brazier choose the acceleration target"
                            } else {
                                "Let Brazier choose; the recommended target is shown above"
                            }),
                    );
                    if automatic_selected {
                        details = details.child(caption(
                            if recommended.is_empty() {
                                "Automatic chooses the best available target for this hardware when a model loads."
                            } else {
                                "Automatic currently resolves to the recommended target shown on the button."
                            },
                            cx,
                        ));
                    }
                    content.child(choices).child(details)
                }
                Field::PowerTools => {
                    let all_power_tools: Vec<Value> = entries(&self.panel["catalog"])
                        .iter()
                        .filter(|t| t["power_tool"] == true)
                        .map(|tool| tool["name"].clone())
                        .collect();
                    let default_all = form.draft["power_tools"].is_null();
                    for (i, tool) in entries(&self.panel["catalog"])
                        .iter()
                        .filter(|t| t["power_tool"] == true)
                        .enumerate()
                    {
                        let name = tool["name"].clone();
                        let title = tool["label"]
                            .as_str()
                            .unwrap_or_else(|| name.as_str().unwrap_or_default())
                            .to_owned();
                        let checked = if default_all {
                            all_power_tools.contains(&name)
                        } else {
                            entries(&form.draft["power_tools"]).contains(&name)
                        };
                        let all_for_toggle = all_power_tools.clone();
                        content = content
                            .child(
                                crate::ember::toggle(("power-tool", i))
                                    .label(title)
                                    .disabled(self.busy)
                                    .checked(checked)
                                    .on_change(cx.listener(move |v, on, _, cx| {
                                        let tools = &mut v.settings.draft["power_tools"];
                                        let mut chosen = if tools.is_null() {
                                            all_for_toggle.clone()
                                        } else {
                                            entries(tools).to_vec()
                                        };
                                        chosen.retain(|tool| *tool != name);
                                        if *on {
                                            chosen.push(name.clone());
                                        }
                                        *tools = Value::Array(chosen);
                                        cx.notify()
                                    })),
                            )
                            .child(caption(text(&tool["description"]), cx));
                    }
                    content.child(caption(
                        "Defaults for new Powerful tasks. Each task can change its own set in the Session tools menu.",
                        cx,
                    ))
                }
            }
        }
        content
    }

    pub fn settings_footer(&self, section: Section, cx: &Context<Self>) -> Option<Div> {
        let bar = row()
            .bg(cx.theme().group_box)
            .w_full()
            .justify_end()
            .gap_2()
            .px_5()
            .py_3()
            .flex_shrink_0()
            .border_t_1()
            .border_color(cx.theme().border);
        if let Some(entry) = self.settings.pending.clone() {
            return Some(
                bar.child(if self.settings.issued_key.is_some() {
                    "Leave without copying the new key?"
                } else {
                    "Discard unsaved changes?"
                })
                .child(
                    control("keep-settings", "Stay", true, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.settings.pending = None;
                            cx.notify()
                        },
                    )),
                )
                .child(
                    control("discard-settings", "Discard", false, cx)
                        .danger()
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.settings = Form::open(section, &v.panel, w, cx);
                            v.execute(&entry, w, cx)
                        })),
                ),
            );
        }
        self.settings.has_editor(section).then(|| {
            bar.child(self.settings_buttons(section, self.settings.command(section, cx), cx))
        })
    }

    fn settings_buttons(
        &self,
        section: Section,
        change: Result<Option<Change>>,
        cx: &Context<Self>,
    ) -> Div {
        let mut bar = row().w_full().gap_2().flex_wrap();
        let disabled = self.busy || matches!(change, Ok(None));
        let editing = self.settings.editing.is_some();
        let tab = self.settings.tab;
        let label = if editing { "Cancel" } else { "Revert" };
        if let Err(e) = &change {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(cx.theme().danger)
                    .child(e.to_string()),
            );
        } else {
            bar = bar.child(div().flex_1().when(matches!(change, Ok(Some(_))), |d| {
                d.child(caption("Unsaved changes", cx).text_color(cx.theme().primary))
            }));
        }
        let command = change.ok().flatten();
        bar.child(
            control("revert-settings", label, false, cx)
                .disabled(self.busy || (!editing && disabled))
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.settings = Form::open(section, &v.panel, w, cx);
                    v.settings.tab = tab;
                    v.notice.clear();
                    cx.notify()
                })),
        )
        .child(
            control("save-settings", "Save Changes", true, cx)
                .disabled(self.busy || command.is_none())
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(command) = command.clone() {
                        v.start(Job::Work(Command::Configure(command)));
                        cx.notify()
                    }
                })),
        )
    }

    pub fn preferences_panel(
        &self,
        mut body: Stateful<Div>,
        section: Section,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        match section {
            Mcp | Remote => return self.integration_panel(body, section, cx),
            Automations => return self.automations_panel(body, cx),
            Server => return self.server_panel(body, cx),
            _ => {}
        }
        let summary = match section {
            Engine => {
                "Host-wide inference defaults: hardware target, context, sampling, loading, and runtime builds."
            }
            Chat => "Default chat model and conversation memory preferences for this host.",
            Agent => "Defaults for new agent tasks on this host.",
            Computer => "Chat and agent computer use, permissions, and desktop safety.",
            Generate => "Default image and video models and how generations are shared with chat.",
            Voice => "Default voice model and persona used when no model is selected.",
            Web => "Search provider, SafeSearch, and region for chat and tools.",
            Server => "OpenAI-compatible API server for other apps on your network.",
            Automations => "Global Zot settings, schedules, dreaming, and resource limits.",
            Mcp | Remote => "",
            Advanced => "Experimental features.",
        };
        if !summary.is_empty() {
            body = body.child(hint(summary, cx));
        }
        let fields = schema::fields(section);
        for group in fields.chunk_by(|_, next| !matches!(next, Field::Heading(_))) {
            let mut card = section_card(cx);
            let fields = if let [Field::Heading(label), rest @ ..] = group {
                card = card.child(
                    heading(*label)
                        .mt_0()
                        .pb_3()
                        .border_b_1()
                        .border_color(cx.theme().border),
                );
                rest
            } else {
                group
            };
            body = body.child(card.child(self.settings_fields(fields, cx)));
        }
        match section {
            Engine => body.child(
                section_card(cx)
                    .child(heading("Model folders and served models"))
                    .child(caption(
                        "Manage shared model folders and vLLM launch options on this host.",
                        cx,
                    ))
                    .child(
                        row()
                            .gap(px(ember::space::SM))
                            .flex_wrap()
                            .child(task(
                                "engine-library",
                                "External Model Folders",
                                Command::Visit(Page::Models),
                                cx,
                            ))
                            .child(task(
                                "engine-vllm",
                                "vLLM Served Models",
                                Command::Visit(Page::Runtimes),
                                cx,
                            )),
                    ),
            ),
            Voice => body
                .child(self.voice_preferences_card(cx))
                .child(
                    section_card(cx)
                        .child(heading("Voice & transcription"))
                        .child(caption(
                            "The default voice model and persona are used when no model is selected in Voice. Realtime voice requires a vLLM-Omni or Fish MLX runtime.",
                            cx,
                        ))
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(task(
                                    "voice-open",
                                    "Open Voice",
                                    Command::Visit(Page::Voice),
                                    cx,
                                ))
                                .child(task(
                                    "voice-runtimes",
                                    "Runtimes",
                                    Command::Visit(Page::Runtimes),
                                    cx,
                                ))
                                .child(task(
                                    "voice-recommendations",
                                    "Voice models",
                                    Command::Visit(Page::Recommendations),
                                    cx,
                                )),
                        ),
                )
                .child(caption(
                    if self.panel["features"]["audio_interfaces"]["batch_asr"]["available"] == true {
                        "Batch ASR is available on this host."
                    } else {
                        "Batch ASR is not installed on this host yet."
                    },
                    cx,
                )),
            Chat => {
                let prefs = &self.panel["memory_preferences"];
                let enabled = prefs["enabled"] != false;
                let card = section_card(cx)
                    .child(heading("Chat memory"))
                    .child(caption(
                        "Relevant memories are added to each chat turn, and the model can save and recall them. Incognito conversations never read or write memories.",
                        cx,
                    ))
                    .child(
                        crate::ember::toggle("chat-memory-enabled")
                            .label("Remember across conversations")
                            .checked(enabled)
                            .disabled(self.busy)
                            .on_change(cx.listener(|v, on, _, cx| {
                                v.start(Job::Work(Command::Configure(
                                    workspace::preferences::Change::MemoryPreference(
                                        json!({"enabled": *on}),
                                    ),
                                )));
                                cx.notify();
                            })),
                    );
                let card = card.when(enabled, |card| {
                    card.child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(caption("Memories recalled per turn", cx))
                            .child(
                                div()
                                    .max_w(px(space::LG * 4.))
                                    .child(crate::ember::field(&self.recall_count, cx)),
                            )
                            .child(caption("Recalled characters per turn", cx))
                            .child(
                                div()
                                    .max_w(px(space::LG * 4.))
                                    .child(crate::ember::field(&self.recall_chars, cx)),
                            )
                            .child(
                                control("chat-memory-save", "Save", false, cx).on_click(
                                    cx.listener(|v, _, _, cx| {
                                        let count = v
                                            .recall_count
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .parse::<u32>();
                                        let chars = v
                                            .recall_chars
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .parse::<u32>();
                                        match (count, chars) {
                                            (Ok(count), Ok(chars))
                                                if count <= 100 && chars <= 40_000 =>
                                            {
                                                v.start(Job::Work(Command::Configure(
                                                    workspace::preferences::Change::MemoryPreference(
                                                        json!({
                                                            "recall_count": count,
                                                            "recall_chars": chars
                                                        }),
                                                    ),
                                                )));
                                            }
                                            _ => {
                                                v.status =
                                                    "Enter 0–100 memories and 0–40,000 characters."
                                                        .into()
                                            }
                                        }
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                });
                body.child(card).child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(task(
                            "chat-options",
                            "Conversation options",
                            Command::Visit(Page::Settings),
                            cx,
                        ))
                        .child(task("memory", "Memory", Command::Visit(Page::Memories), cx))
                        .child(task(
                            "chat-tools",
                            "Chat tools",
                            Command::Visit(Page::Tools),
                            cx,
                        ))
                        .child(task(
                            "manage-dreaming",
                            "Manage dreaming in Automations",
                            Command::Visit(Page::Preferences(Section::Automations)),
                            cx,
                        )),
                )
            }
            Agent => body.child(caption(
                "These defaults apply on this host. Open an Agent task to change that session’s tools or permissions.",
                cx,
            )),
            Computer => {
                let chat = &self.chat_computer;
                let desktop_available = self.chat_desktop_available();
                let chat_target = chat.target.clone();
                let agent_on = self.computer.agent_without_asking;
                let availability = row()
                    .gap_2()
                    .flex_wrap()
                    .child(caption("In chat", cx))
                    .child(
                        crate::ember::toggle("computer-chat-enabled")
                            .label("Computer Use")
                            .checked(chat.enabled)
                            .disabled(self.busy)
                            .on_change(cx.listener(move |v, on, _, cx| {
                                v.update_chat_computer(
                                    crate::domains::computer::chat_hook::ChatComputerConfig {
                                        enabled: *on,
                                        ..v.chat_computer.clone()
                                    },
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        choice_button("computer-chat-browser", "Browser", chat_target == "browser", cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.update_chat_computer(
                                    crate::domains::computer::chat_hook::ChatComputerConfig {
                                        target: "browser".into(),
                                        ..v.chat_computer.clone()
                                    },
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        choice_button(
                            "computer-chat-desktop",
                            "This Computer",
                            chat_target == "desktop",
                            cx,
                        )
                        .disabled(self.busy || !desktop_available)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.update_chat_computer(
                                crate::domains::computer::chat_hook::ChatComputerConfig {
                                    target: "desktop".into(),
                                    ..v.chat_computer.clone()
                                },
                            );
                            cx.notify();
                        })),
                    )
                    .child(caption(
                        if desktop_available {
                            "Desktop control uses this computer's screen."
                        } else {
                            "Desktop control requires a local macOS or Linux host."
                        },
                        cx,
                    ));
                body.child(
                    section_card(cx)
                        .child(heading("Chat and agent computer use"))
                        .child(availability)
                        .child(
                            crate::ember::toggle("computer-chat-without-asking")
                                .label("In chat · Allow without asking")
                                .checked(chat.without_asking)
                                .disabled(self.busy)
                                .on_change(cx.listener(|v, on, _, cx| {
                                    v.update_chat_computer(
                                        crate::domains::computer::chat_hook::ChatComputerConfig {
                                            without_asking: *on,
                                            ..v.chat_computer.clone()
                                        },
                                    );
                                    cx.notify();
                                })),
                        )
                        .child(
                            crate::ember::toggle("computer-agent-without-asking")
                                .label("In agent · Allow without asking")
                                .checked(agent_on)
                                .disabled(self.busy)
                                .on_change(cx.listener(|v, on, _, cx| {
                                    if let Err(error) = v.computer.set_agent_without_asking(*on) {
                                        v.status = format!("Could not save computer use preference · {error:#}");
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(caption(
                            "When on in agent, computer_use approvals on this computer are answered automatically while Brazier is open. Every click and keystroke happens immediately.",
                            cx,
                        )),
                )
                .child(task(
                    "computer",
                    "Permissions and sessions",
                    Command::Visit(Page::Computer),
                    cx,
                ))
            }
            _ => body,
        }
    }
}
