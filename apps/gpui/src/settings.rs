//! Settings for the selected host. The daemon owns host configuration. Display
//! and chat-title preferences are local and remain available while offline.
pub mod appearance;
mod automations;
mod integrations;
pub(crate) mod schema;
pub(crate) mod server;
mod skills;
use super::*;
use anyhow::{Result, ensure};
use panels::entries;
use schema::{Field, Kind};
use serde_json::json;
use std::collections::HashMap;
use workspace::preferences::Change;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    Skills,
    Mcp,
    Remote,
    Advanced,
}
use Section::*;
impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Engine => "Engine",
            Chat => "Model & prompt",
            Agent => "Agent",
            Computer => "Computer Use",
            Generate => "Generate",
            Voice => "Voice",
            Web => "Web Search",
            Server => "OpenAI Server",
            Automations => "Automations",
            Skills => "Skills",
            Mcp => "MCP Servers",
            Remote => "Remote Models",
            Advanced => "Advanced",
        }
    }
}

pub enum PendingLeave {
    Entry(shell::Entry),
    #[allow(dead_code)]
    Job(Box<Job>),
}

#[derive(Default)]
pub struct Form {
    original: Value,
    pub(crate) draft: Value,
    pub(crate) inputs: HashMap<&'static str, Entity<InputState>>,
    pub(crate) areas: HashMap<&'static str, Entity<TextareaState>>,
    editing: Option<Value>,
    expanded: Option<&'static str>,
    confirm: Option<String>,
    clear_key: bool,
    pub tab: usize,
    pub issued_key: Option<String>,
    pub pending: Option<PendingLeave>,
    pub conflict: Option<String>,
    pub(crate) auto_id: Option<String>,
    pub(crate) server_tools_open: Option<String>,
    pub(crate) draft_test: Option<Value>,
    record: Option<automations::Record>,
    utc_offset: i32,
    pub(crate) pending_save: bool,
}

impl Form {
    pub(crate) fn has_source(&self) -> bool {
        self.original.as_object().is_some_and(|map| !map.is_empty())
    }

    pub(crate) fn original_str(&self, key: &str) -> String {
        self.original[key].as_str().unwrap_or_default().to_owned()
    }
}

fn display(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            shlex::try_join(items.iter().filter_map(Value::as_str)).unwrap_or_default()
        }
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Number(n) if n.is_f64() => crate::foundation::format_decimal(n.as_f64().unwrap()),
        v => v.to_string(),
    }
}

impl Form {
    pub fn open(section: Section, data: &Value, w: &mut Window, cx: &mut Context<Desktop>) -> Self {
        if matches!(section, Skills | Mcp | Remote) {
            return Self::default();
        }
        let source = if section == Automations {
            &data["settings"]
        } else {
            data
        };
        let mut form = Self::new(schema::fields(section), source, w, cx);
        if section == Automations {
            form.utc_offset = automations::schedule_offset(data);
        }
        form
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
                        .rows(match key {
                            "default_agent_prompt" | "default_chat_prompt" => 6,
                            "dream_prompt" => 5,
                            "instructions" => 14,
                            _ => 3,
                        })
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
                    let value = display(&source[key]);
                    input.update(cx, |state, cx| state.set_value(value, w, cx));
                }
                cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify())
                    .detach();
                form.inputs.insert(key, input);
            }
        }
        let remote_create = fields
            .iter()
            .any(|f| matches!(f, Field::Input("base_url", ..)))
            && source["id"].is_null();
        if remote_create && let Some(trigger) = form.inputs.get("label").cloned() {
            cx.subscribe_in(&trigger, w, |view, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::Change) {
                    integrations::auto_slug_remote(view, w, cx);
                }
                cx.notify();
            })
            .detach();
            let trigger = form.inputs["base_url"].clone();
            cx.subscribe_in(&trigger, w, |view, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::Change) {
                    integrations::auto_slug_remote(view, w, cx);
                }
                cx.notify();
            })
            .detach();
        }
        form
    }

    fn has_editor(&self, section: Section) -> bool {
        match section {
            Skills | Mcp | Remote => self.editing.is_some(),
            Automations => true,
            Server => false,
            _ => true,
        }
    }

    fn command(&self, section: Section, cx: &App) -> Result<Option<Change>> {
        if let Some(record) = self.record {
            let mut patch = self.patch(record.fields(), cx)?;
            if matches!(record, automations::Record::Job) {
                automations::normalize_job_patch(&mut patch, &self.original, self.utc_offset)?;
            }
            return record.command(&self.original, patch);
        }
        let patch = self.patch(schema::fields(section), cx)?;
        if let Some(existing) = &self.editing {
            if section == Skills {
                return skills::change(existing, patch);
            }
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
        if matches!(section, Skills | Mcp | Remote) {
            let Some(existing) = self
                .editing
                .as_ref()
                .filter(|existing| existing.is_object())
            else {
                return true;
            };
            return data["data"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row == existing));
        }
        let source = if section == Automations {
            &data["settings"]
        } else {
            data
        };
        self.original == *source
    }

    pub(crate) fn current_change(&self, section: Section, cx: &App) -> Result<Option<Change>> {
        if section == Server {
            return self.server_change(cx);
        }
        self.command(section, cx)
    }

    pub(crate) fn save_label(&self, section: Section) -> &'static str {
        if section == Engine {
            return "Apply & Restart";
        }
        if matches!(section, Skills | Mcp | Remote)
            && self.editing.as_ref().is_some_and(Value::is_null)
        {
            return if section == Skills {
                "Add Skill"
            } else {
                "Add Server"
            };
        }
        if section == Automations
            && let Some(record) = self.record
        {
            let creating = self
                .editing
                .as_ref()
                .and_then(|source| source["id"].as_str())
                .is_none();
            return record.save_label(creating);
        }
        "Save Changes"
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

    fn schedule_input_visible(&self, key: &str) -> bool {
        if self.record != Some(automations::Record::Job) {
            return true;
        }
        let kind = self.draft["schedule_kind"].as_str().unwrap_or("daily");
        match key {
            "interval_minutes" => kind == "interval",
            "daily_hour" | "daily_minute" => kind == "daily",
            "run_at_local" => kind == "once",
            _ => true,
        }
    }

    pub(crate) fn patch(&self, fields: &[Field], cx: &App) -> Result<Value> {
        let mut changes = json!({});
        for &field in fields {
            let key = match field {
                Field::Input(key, label, kind) => {
                    if !self.schedule_input_visible(key) {
                        continue;
                    }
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

    pub(crate) fn mark_saved(&mut self, section: Section, cx: &App) {
        if matches!(section, Skills | Mcp | Remote | Server) {
            self.clear_key = false;
            return;
        }
        let fields = if let Some(record) = self.record {
            record.fields()
        } else {
            schema::fields(section)
        };
        if let Ok(patch) = self.patch(fields, cx)
            && let Some(patch) = patch.as_object()
        {
            self.acknowledge(patch);
        }
        self.clear_key = false;
    }

    fn field_error(&self, key: &str, label: &str, kind: Kind, cx: &App) -> Option<String> {
        if matches!(kind, Kind::Password) {
            return None;
        }
        let raw = self.inputs.get(key)?.read(cx).value().trim().to_owned();
        if key == "client_name" {
            let len = raw.chars().count();
            if len > 80 {
                return Some("Key names can be up to 80 characters.".into());
            }
            return None;
        }
        if raw.is_empty() && !matches!(kind, Kind::Required(_)) {
            return None;
        }
        if key == "id"
            && self.inputs.contains_key("base_url")
            && !raw.is_empty()
            && (raw.chars().count() > 64
                || !raw
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
        {
            return Some(
                "Connection IDs may only contain letters, digits, - and _ (up to 64 characters)."
                    .into(),
            );
        }
        if key == "base_url"
            && !raw.is_empty()
            && (!(raw.starts_with("http://") || raw.starts_with("https://"))
                || reqwest::Url::parse(&raw).is_err())
        {
            return Some("Enter an HTTP or HTTPS server URL.".into());
        }
        kind.parse(label, &raw)
            .err()
            .map(|error| format!("{error:#}"))
    }
}

// Keep actions and segmented choices at the same scale throughout Preferences.
fn compact_button(button: Button) -> Button {
    button
        .h(px(size::COMPACT_HEIGHT))
        .px(px(space::SM))
        .text_size(px(type_scale::LABEL))
        .rounded(px(radius::CONTROL))
}

fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    compact_button(ember::control(id, label, active, cx))
}

fn choice_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    compact_button(ember::choice_button(id, label, active, cx))
}

fn task(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    action: Command,
    cx: &Context<Desktop>,
) -> Button {
    compact_button(panels::task(id, label, action, cx))
}

/// One settings row: label (and optional help) on the left, control on the right.
fn permission_label(state: &str) -> String {
    match state {
        "granted" => "Allowed".into(),
        "denied" | "missing" => "Not allowed".into(),
        "" => "Unknown".into(),
        other => crate::connections::sentence_case(other),
    }
}

pub(crate) fn setting_row(
    label: impl Into<SharedString>,
    help: Option<&'static str>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    row()
        .w_full()
        .gap(px(space::SM))
        .justify_between()
        .flex_wrap()
        .child(setting_label(label, help, cx))
        .child(
            row()
                .flex_shrink_0()
                .max_w_full()
                .justify_end()
                .child(control),
        )
}

fn setting_label(label: impl Into<SharedString>, help: Option<&'static str>, cx: &App) -> Div {
    column()
        .flex_1()
        .min_w(px(144.))
        .gap(px(space::HAIR))
        .child(
            div()
                .text_size(px(type_scale::BODY))
                .text_color(cx.theme().foreground)
                .child(label.into()),
        )
        .when_some(help, |d, help| d.child(caption(help, cx)))
}

/// Separate consecutive setting rows with a hairline divider.
pub(crate) fn divided(item: Div, first: &mut bool, cx: &App) -> Div {
    let item = if *first {
        item
    } else {
        item.pt(px(space::COMPACT))
            .border_t_1()
            .border_color(cx.theme().border)
    };
    *first = false;
    item
}

/// Compact heading for use inside a settings card.
pub(crate) fn card_heading(label: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(type_scale::BODY))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

fn settings_inset(cx: &App) -> Div {
    column()
        .gap(px(space::XS))
        .p(px(space::MD))
        .rounded(px(radius::GROUP))
        .bg(cx.theme().muted.opacity(0.45))
}

pub(crate) fn settings_card(cx: &App) -> Div {
    card(cx, radius::CARD)
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .p(px(space::LG))
        .flex_shrink_0()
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
        let mut content = column().gap(px(space::SM)).child(setting_row(
            label,
            schema::help(key),
            compact_button(crate::ember::select(
                key,
                if id.is_empty() {
                    "Automatic".to_owned()
                } else {
                    crate::domains::models::picker_name(&id)
                },
                Some(Glyph::Box),
                cx,
            ))
            .disabled(self.busy)
            .on_click(cx.listener(move |v, _, _, cx| {
                v.settings.expanded = (!active).then_some(key);
                cx.notify()
            })),
            cx,
        ));
        if active {
            let mut list = row().gap_1().flex_wrap().justify_end();
            list = list.child(self.setting_choice(key, 0, "", "Automatic".into(), cx));
            for (i, m) in self.models.iter().enumerate() {
                let id = text(&m["id"]);
                let usable = match key {
                    "default_voice_model" => crate::domains::voice::is_compatible_voice_model(m),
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
                    let name = crate::domains::models::picker_name(&id);
                    list = list.child(self.setting_choice(key, i + 1, &id, name, cx));
                }
            }
            content = content.child(list);
        }
        content
    }

    pub(crate) fn prompt_options(
        disabled: bool,
        area: &Entity<TextareaState>,
        agent: bool,
        cx: &Context<Self>,
    ) -> Div {
        use brazier_protocol::prompts::{AGENT, COMMON};
        let mut options = row().flex_wrap().gap_1();
        let symbols = COMMON.iter().chain(AGENT.iter().filter(|_| agent));
        for (index, &(name, help)) in symbols.enumerate() {
            let token = format!("{{{name}}}");
            let area = area.clone();
            options = options.child(
                control(("prompt-symbol", index), token.clone(), false, cx)
                    .tooltip(help)
                    .disabled(disabled)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        area.update(cx, |input, cx| input.replace(token.clone(), window, cx));
                        area.read(cx).focus_handle(cx).focus(window, cx);
                        cx.notify();
                    })),
            );
        }
        column().gap(px(space::XS))
            .child(options)
            .child(caption("Click to insert at the cursor. Put changing values last for better prompt reuse. Dates and times use the host clock.", cx))
    }

    // Pair adjacent numeric controls. A pair wraps back into a single column
    // when there isn't room for both labels and their inputs.
    fn preference_rows(&self, fields: &[Field], cx: &Context<Self>) -> Div {
        let numeric = |field: &Field| {
            matches!(
                field,
                Field::Input(
                    _,
                    _,
                    Kind::Integer(..) | Kind::Optional(..) | Kind::Decimal(..)
                )
            )
        };
        let mut rows = column().gap(px(space::COMPACT));
        let mut first = true;
        for run in fields.chunk_by(|a, b| numeric(a) == numeric(b)) {
            if !numeric(&run[0]) {
                rows = rows.child(divided(self.settings_fields(run, cx), &mut first, cx));
                continue;
            }
            for pair in run.chunks(2) {
                let mut line = row().w_full().items_start().flex_wrap().gap(px(space::LG));
                for field in pair {
                    line = line.child(
                        div()
                            .w(px(312.))
                            .min_w_0()
                            .flex_grow(1.)
                            .child(self.settings_fields(std::slice::from_ref(field), cx)),
                    );
                }
                rows = rows.child(divided(line, &mut first, cx));
            }
        }
        rows
    }

    fn settings_fields(&self, fields: &[Field], cx: &Context<Self>) -> Div {
        let form = &self.settings;
        let mut content = column()
            .gap(px(space::COMPACT))
            .text_size(px(type_scale::BODY));
        let mut first = true;
        for &field in fields {
            let item: Div = match field {
                Field::Multiline(key, label) => column()
                    .gap(px(space::SM))
                    .child(setting_label(label, schema::help(key), cx))
                    .child(crate::ember::text_area(&form.areas[key], cx).disabled(self.busy))
                    .when(
                        matches!(key, "default_chat_prompt" | "default_agent_prompt"),
                        |d| {
                            let default_prompt = if key == "default_agent_prompt" {
                                text(&form.original["factory_agent_prompt"])
                            } else {
                                let from_host = text(&form.original["factory_chat_prompt"]);
                                if from_host.is_empty() {
                                    brazier_protocol::prompts::DEFAULT_CHAT.to_owned()
                                } else {
                                    from_host
                                }
                            };
                            let current_prompt = form.areas[key].read(cx).value().to_string();
                            let at_default =
                                default_prompt.is_empty() || current_prompt == default_prompt;
                            d.child(Self::prompt_options(
                                self.busy,
                                &form.areas[key],
                                key == "default_agent_prompt",
                                cx,
                            ))
                            .child(
                                control("restore-system-prompt", "Restore default", false, cx)
                                    .disabled(self.busy || at_default)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        if default_prompt.is_empty() {
                                            return;
                                        }
                                        let value = default_prompt.clone();
                                        v.settings.areas[key]
                                            .update(cx, |area, cx| area.set_value(value, w, cx));
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
                Field::RunAs => {
                    let mut choices = crate::ember::group(cx)
                        .flex_wrap()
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
                    setting_row("Run as", None, choices, cx)
                }
                Field::Heading(label) => {
                    content = content.child(
                        crate::ember::section_label(label.to_uppercase(), cx)
                            .when(!first, |d| d.mt(px(space::SM))),
                    );
                    first = true;
                    continue;
                }
                Field::Hint(label) => div().child(hint(label, cx)),
                Field::Input(key, label, kind) => {
                    let secret = matches!(kind, Kind::Password);
                    if key == "brave_api_key"
                        && form.draft["web_search_provider"].as_str() != Some("brave")
                    {
                        continue;
                    }
                    if key == "id" && form.editing.as_ref().is_some_and(Value::is_object) {
                        content = content.child(divided(
                            setting_row(label, None, caption(text(&form.original[key]), cx), cx),
                            &mut first,
                            cx,
                        ));
                        continue;
                    }
                    if !form.schedule_input_visible(key) {
                        continue;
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
                        .small()
                        .h(px(size::CONTROL_HEIGHT))
                        .px(px(space::SM))
                        .aria_label(label)
                        .disabled(
                            self.busy
                                || (secret && form.clear_key)
                                || gated
                                || (key == "server_port" && form.draft["enabled"] != true),
                        );
                    let wide = secret
                        || matches!(kind, Kind::Text(_) | Kind::Required(_) | Kind::Arguments)
                        || key.ends_with("_url")
                        || key.ends_with("_path");
                    let mut item = column().gap(px(space::SM)).child(setting_row(
                        label,
                        schema::help(key),
                        div()
                            .w(px(if wide { 264. } else { 112. }))
                            .max_w_full()
                            .child(input),
                        cx,
                    ));
                    let error = if key == "server_port" && form.draft["enabled"] != true {
                        None
                    } else {
                        form.field_error(key, label, kind, cx)
                    };
                    if let Some(error) = error {
                        let error = div()
                            .id(format!("settings-error-{key}"))
                            .role(Role::Alert)
                            .aria_label(error.clone())
                            .text_size(px(type_scale::LABEL))
                            .text_color(cx.theme().danger)
                            .child(error);
                        #[cfg(test)]
                        let error = {
                            use gpui_kit::TestSupportExt as _;
                            error.test_support()
                        };
                        item = item.child(error);
                    }
                    let mut key_actions = row().gap(px(space::SM)).flex_wrap();
                    if key == "brave_api_key" {
                        if form.original["key_saved"] == true && !form.clear_key {
                            let suffix = form.original["brave_key_suffix"]
                                .as_str()
                                .unwrap_or_default();
                            item = item.child(caption(format!("Saved key · ••••••••{suffix}"), cx));
                        }
                        key_actions = key_actions.child(
                            control("brave-key-docs", "Get a Brave Search API key", false, cx)
                                .on_click(|_, _, cx| {
                                    cx.open_url("https://api-dashboard.search.brave.com/app/keys")
                                }),
                        );
                    }
                    if key == "brave_api_key"
                        && form.original["key_saved"] != true
                        && form.inputs[key].read(cx).value().trim().is_empty()
                    {
                        item = item.child(
                            caption("Add a Brave API key to use web search.", cx)
                                .text_color(cx.theme().danger),
                        );
                    }
                    if secret
                        && (form.original["key_saved"] == true
                            || form.original["has_api_key"] == true)
                    {
                        key_actions = key_actions.child(
                            control(
                                "clear-key",
                                if form.clear_key {
                                    "Undo removal"
                                } else if key == "notify_webhook_url" {
                                    "Remove saved webhook"
                                } else {
                                    "Remove saved API key"
                                },
                                false,
                                cx,
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(
                                move |v, _, window, cx| {
                                    if v.settings.clear_key {
                                        v.settings.clear_key = false;
                                        cx.notify();
                                        return;
                                    }
                                    let input = v.settings.inputs[key].clone();
                                    let answer = window.prompt(
                                        PromptLevel::Warning,
                                        if key == "notify_webhook_url" {
                                            "Remove saved webhook?"
                                        } else {
                                            "Remove saved API key?"
                                        },
                                        Some("Removal takes effect when you save these settings."),
                                        &[
                                            PromptButton::Cancel("Cancel".into()),
                                            PromptButton::Other("Remove".into()),
                                        ],
                                        cx,
                                    );
                                    cx.spawn_in(window, async move |this, cx| {
                                        if answer.await == Ok(1) {
                                            let _ = this.update(cx, |v, cx| {
                                                if v.settings.inputs.get(key) == Some(&input) {
                                                    v.settings.clear_key = true;
                                                    cx.notify();
                                                }
                                            });
                                        }
                                    })
                                    .detach();
                                },
                            )),
                        );
                    }
                    item.when(key == "brave_api_key" || secret, |item| {
                        item.child(key_actions)
                    })
                }
                Field::Flag(key, label) => {
                    let gated = (key == "reload_llm_after_generation"
                        && form.draft["generation_memory_policy"] == "coresident")
                        || (key == "persistent_agent_enabled"
                            && self.panel["access"]["persistent_agent_allowed"] == false);
                    let toggle = crate::ember::toggle(key)
                        .accessibility_label(label)
                        .checked(form.draft[key] == true)
                        .disabled(self.busy || gated)
                        .on_change(cx.listener(move |v, on, _, cx| {
                            v.settings.draft[key] = json!(*on);
                            cx.notify()
                        }));
                    setting_row(label, schema::help(key), toggle, cx)
                }
                Field::Choice(key, label, values) => {
                    let mut choices = crate::ember::group(cx).flex_wrap();
                    for (i, (value, name)) in values.iter().enumerate() {
                        choices =
                            choices.child(self.setting_choice(key, i, value, name.to_string(), cx));
                    }
                    setting_row(label, schema::help(key), choices, cx)
                }
                Field::Model(key, label) => {
                    if key == "fallback_model"
                        && form.record.is_none()
                        && form.draft["model_selection_policy"].as_str()
                            != Some("auto_fit_fallback")
                    {
                        continue;
                    }
                    self.model_setting(key, label, cx)
                }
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
                    let automatic_selected =
                        form.draft["target"].as_str().unwrap_or("auto") == "auto";
                    choices = choices.child(
                        self.setting_choice("target", 0, "auto", automatic, cx)
                            .icon(Glyph::Cpu)
                            .disabled(self.busy || !available_auto)
                            .tooltip(if recommended.is_empty() {
                                "Let Brazier choose the acceleration target"
                            } else {
                                "Let Brazier choose; the recommended target is shown on the button"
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
                    column()
                        .gap(px(space::SM))
                        .child(setting_label("Hardware target", schema::help("target"), cx))
                        .child(choices)
                        .child(details)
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
                        let toggle = crate::ember::toggle(("power-tool", i))
                            .accessibility_label(title.clone())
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
                            }));
                        let row = row()
                            .w_full()
                            .gap(px(space::LG))
                            .justify_between()
                            .child(
                                column()
                                    .flex_1()
                                    .min_w(px(180.))
                                    .gap(px(space::HAIR))
                                    .child(div().text_color(cx.theme().foreground).child(title))
                                    .child(caption(text(&tool["description"]), cx)),
                            )
                            .child(toggle);
                        content = content.child(divided(row, &mut first, cx));
                    }
                    div().child(caption(
                        "Defaults for new Heavy tasks. Each task can change its own set in the Agent tools menu.",
                        cx,
                    ))
                }
            };
            content = content.child(divided(item, &mut first, cx));
        }
        content
    }

    pub fn settings_leave_dialog(&self, section: Section, cx: &Context<Self>) -> Div {
        let editing = self.settings.has_editor(section);
        let change = if section == Server && self.server_keys_missing() {
            Err(anyhow::anyhow!(
                "Generate an API key before enabling the server with key authentication."
            ))
        } else if editing || section == Server {
            self.settings.current_change(section, cx)
        } else {
            Ok(None)
        };
        let can_save = matches!(&change, Ok(Some(_)));
        let mut controls = row()
            .w_full()
            .justify_end()
            .gap(px(space::SM))
            .flex_wrap()
            .child(
                control("keep-settings", "Cancel", false, cx)
                    .track_focus(&self.confirm_focus.cancel)
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.confirm_focus.close(w, cx);
                        v.settings.pending = None;
                        cx.notify()
                    })),
            )
            .child(
                control("discard-settings", "Discard", false, cx)
                    .danger()
                    .track_focus(&self.confirm_tertiary_focus)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.confirm_focus.close(w, cx);
                        let pending = v.settings.pending.take();
                        v.settings = Form::open(section, &v.panel, w, cx);
                        if section != Automations {
                            v.settings.tab = 0;
                        }
                        if let Some(pending) = pending {
                            v.run_pending_leave(pending, w, cx);
                        }
                    })),
            );
        if editing || section == Server {
            controls = controls.child(
                control("save-leave-settings", "Save Changes", true, cx)
                    .track_focus(&self.confirm_focus.confirm)
                    .disabled(self.busy || !can_save)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Ok(Some(change)) = v.settings.current_change(section, cx) {
                            v.confirm_focus.close(w, cx);
                            if let Change::OpenAiServer(payload) = change {
                                v.pending_confirm = Some(ConfirmAction::ServerSave { payload });
                                v.confirm_focus.open(true, w, cx);
                            } else {
                                let pending = v.settings.pending.take();
                                v.after_configure = pending;
                                v.settings.pending_save = true;
                                v.start(Job::Work(Command::Configure(change)));
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        if let Err(error) = &change {
            controls = controls.child(
                div()
                    .text_size(px(type_scale::LABEL))
                    .text_color(cx.theme().danger)
                    .child(format!("{error:#}")),
            );
        }
        let message = if self.settings.issued_key.is_some() {
            "You generated a new API key. Save changes before leaving, or discard them?"
        } else {
            "Save changes before leaving this page?"
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .bg(cx.theme().overlay)
            .child(
                card(cx, radius::CARD)
                    .id("settings-leave-dialog")
                    .role(Role::AlertDialog)
                    .aria_label("Unsaved changes")
                    .aria_description(message)
                    .track_focus(&self.confirm_focus.dialog)
                    .focus_trap("settings-leave-focus", &self.confirm_focus.dialog)
                    .flex()
                    .flex_col()
                    .w(px(440.))
                    .max_w(relative(0.92))
                    .p_5()
                    .gap_3()
                    .shadow_xl()
                    .child(heading("Unsaved changes"))
                    .child(message)
                    .child(controls),
            )
    }

    pub fn settings_footer(&self, section: Section, cx: &Context<Self>) -> Option<Div> {
        let bar = row()
            .bg(cx.theme().group_box)
            .w_full()
            .justify_end()
            .gap(px(space::SM))
            .px_4()
            .py_2()
            .flex_shrink_0()
            .border_t_1()
            .border_color(cx.theme().border);
        if section == Server {
            return None;
        }
        let dirty = self.settings.dirty(section, cx);
        let has_editor = self.settings.has_editor(section);
        if !has_editor && !dirty {
            return None;
        }
        Some(bar.child(self.settings_buttons(
            section,
            self.settings.current_change(section, cx),
            cx,
        )))
    }

    pub(crate) fn run_pending_leave(
        &mut self,
        pending: PendingLeave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match pending {
            PendingLeave::Entry(entry) => self.execute(&entry, window, cx),
            PendingLeave::Job(job) => {
                self.start(*job);
                cx.notify();
            }
        }
    }

    fn settings_buttons(
        &self,
        section: Section,
        change: Result<Option<Change>>,
        cx: &Context<Self>,
    ) -> Div {
        let mut bar = row().w_full().gap(px(space::SM)).flex_wrap();
        let disabled = self.busy || matches!(change, Ok(None));
        let editing = self.settings.editing.is_some() || self.settings.record.is_some();
        let tab = self.settings.tab;
        let label = if editing { "Cancel" } else { "Revert" };
        let save_label = self.settings.save_label(section);
        if let Err(e) = &change {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(type_scale::LABEL))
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
                    v.status.clear();
                    cx.notify()
                })),
        )
        .child(
            control("save-settings", save_label, true, cx)
                .disabled(self.busy || command.is_none())
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(command) = command.clone() {
                        v.settings.pending_save = true;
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
        if let Some(conflict) = &self.settings.conflict {
            body = body.child(crate::ember::notice_kind(
                conflict.clone(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        match section {
            Skills => return self.skills_panel(body, cx),
            Mcp | Remote => return self.integration_panel(body, section, cx),
            Automations => return self.automations_panel(body, cx),
            Server => return self.server_panel(body, cx),
            _ => {}
        }
        for group in schema::fields(section).chunk_by(|_, next| !matches!(next, Field::Heading(_)))
        {
            let mut card = settings_card(cx);
            let fields = if let [Field::Heading(label), rest @ ..] = group {
                card = card.child(card_heading(*label));
                rest
            } else {
                group
            };
            if !fields.is_empty() {
                body = body.child(card.child(self.preference_rows(fields, cx)));
            }
        }
        match section {
            Engine => body.child(
                settings_card(cx)
                    .child(card_heading("Model folders and served models"))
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
                    settings_card(cx)
                        .child(card_heading("Set up live voice"))
                        .child(caption(
                            "Live voice needs a voice model and the vLLM-Omni or Fish MLX runtime.",
                            cx,
                        ))
                        .child(
                            row()
                                .gap(px(space::SM))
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
                .when(
                    self.panel["features"]["audio_interfaces"]["batch_asr"]["available"] == false,
                    |d| {
                        d.child(caption(
                            "Whisper is not installed on this host. Install it from Runtimes to transcribe audio files.",
                            cx,
                        ))
                    },
                ),
            Chat => {
                let prefs = &self.panel["memory_preferences"];
                let enabled = prefs["enabled"] != false;
                let card = settings_card(cx)
                    .child(card_heading("Chat memory"))
                    .child(caption(
                        "The model can search and save memories when the memory tool is enabled. Incognito conversations never read or write memories.",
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
                body.child(card).child(
                    row()
                        .flex_wrap()
                        .gap(px(space::SM))
                        .child(task(
                            "chat-options",
                            "Sampling & history",
                            Command::Visit(Page::Settings),
                            cx,
                        ))
                        .child(task("memory", "Memory", Command::Visit(Page::Memories), cx))
                        .child(task(
                            "chat-tools",
                            "Chat Tools",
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
                "Change tools and permissions for individual tasks in Agent.",
                cx,
            )),
            Computer => {
                let chat = &self.chat_computer;
                let desktop_available = self.chat_desktop_available();
                let agent_cfg = &self.computer.agent_config;
                let agent_on = self.computer.agent_without_asking;
                let local_linux = cfg!(target_os = "linux")
                    && self.queue_client.as_ref().is_some_and(|c| c.local_control);
                let availability = setting_row(
                    "Use a computer in chat",
                    Some("Chat models can look at and control what you turn on below. Off by default in Chat and remembered once changed."),
                        crate::ember::toggle("computer-chat-enabled")
                            .accessibility_label("Use a computer in chat")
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
                    cx,
                );
                let targets = [
                    ("browser", "Browser", "Chat can use a browser of its own, separate from yours.", true),
                    (
                        "desktop",
                        "This Computer",
                        if desktop_available {
                            "Chat can use your own screen, keyboard and mouse."
                        } else {
                            "Needs a local macOS or Linux host."
                        },
                        desktop_available,
                    ),
                    ("android", "Android", "Chat can view and control connected Android devices or AVD emulators.", true),
                    ("ios_simulator", "iOS Simulator", "Chat can view and control booted macOS Xcode iOS Simulators.", true),
                    ("isolated", "Isolated Desktop", "Chat can use the desktop set up below.", true),
                ]
                .into_iter()
                .filter(|(target, ..)| *target != "isolated" || self.chat_isolated_available())
                .map(|(target, label, detail, available)| {
                    setting_row(
                        label,
                        Some(detail),
                        crate::ember::toggle(format!("computer-chat-{target}"))
                            .accessibility_label(label)
                            .checked(chat.targets.contains(target))
                            .disabled(self.busy || !chat.enabled || !available)
                            .on_change(cx.listener(move |v, on, _, cx| {
                                v.update_chat_computer(v.chat_computer.with_target(target, *on));
                                cx.notify();
                            })),
                        cx,
                    )
                })
                .collect::<Vec<_>>();
                let isolated = (cfg!(target_os = "linux") && desktop_available).then(|| {
                    setting_row(
                        "Isolated desktop (experimental)",
                        Some("Lets chat open apps on a desktop you do not see, away from your screen, keyboard and mouse. Those apps can still read and change your files. Needs KDE's KWin and Bubblewrap."),
                        crate::ember::toggle("computer-chat-isolated-desktop")
                            .accessibility_label("Isolated desktop")
                            .checked(chat.isolated_desktop)
                            .disabled(self.busy)
                            .on_change(cx.listener(|v, on, _, cx| {
                                let mut config = v.chat_computer.clone();
                                config.isolated_desktop = *on;
                                if !*on {
                                    config.targets.remove("isolated");
                                    if config.targets.is_empty() {
                                        config.targets.insert("browser".into());
                                    }
                                }
                                v.update_chat_computer(config);
                                cx.notify();
                            })),
                        cx,
                    )
                });
                let agent_targets = [
                    ("browser", "Browser", "Agent Computer Use can drive a dedicated browser."),
                    ("android", "Android", "Agent Computer Use can list, boot, and drive Android emulators or ADB devices."),
                    ("ios_simulator", "iOS Simulator", "Agent Computer Use can list, boot, and drive macOS Xcode iOS Simulators."),
                    ("isolated", "Isolated Desktop", "Agent Computer Use can launch and drive apps in an isolated Linux desktop."),
                ]
                .into_iter()
                .filter(|(target, ..)| *target != "isolated" || local_linux)
                .map(|(target, label, detail)| {
                    setting_row(
                        label,
                        Some(detail),
                        crate::ember::toggle(format!("computer-agent-target-{target}"))
                            .accessibility_label(format!("Agent Computer Use {label}"))
                            .checked(agent_cfg.targets.contains(target))
                            .disabled(self.busy)
                            .on_change(cx.listener(move |v, on, _, cx| {
                                let heavy = v.fields.agent_settings.heavy;
                                let (next, _) = v.computer.agent_config.with_target(heavy, target, *on);
                                if let Err(error) = v.computer.set_agent_config(next) {
                                    v.status = format!("Could not save computer use preference · {error:#}");
                                }
                                cx.notify();
                            })),
                        cx,
                    )
                })
                .collect::<Vec<_>>();
                body = body
                    .child(self.computer_setup_card(cx))
                    .child(self.computer_permissions_card(cx));
                body.child(
                    settings_card(cx)
                        .child(card_heading("Chat computer use"))
                        .child(availability)
                        .children(targets)
                        .children(isolated)
                        .child(setting_row(
                            "Chat acts without asking",
                            Some("Chat can click and type without your approval while Brazier is open. Starting an app on the isolated desktop always asks."),
                            crate::ember::toggle("computer-chat-without-asking")
                                .accessibility_label("Chat acts without asking")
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
                            cx,
                        )),
                )
                .child(
                    settings_card(cx)
                        .child(card_heading("Agent computer use"))
                        .child(caption(
                            "On by default in Heavy mode when the OS sandbox is trusted, off by default in Light mode. Your choices are remembered for this host.",
                            cx,
                        ))
                        .children(agent_targets)
                        .child(setting_row(
                            "Agents act without asking",
                            Some("Computer Use actions on this host are automatically approved while Brazier is open, including for background tasks."),
                            crate::ember::toggle("computer-agent-without-asking")
                                .accessibility_label("Agents act without asking")
                                .checked(agent_on)
                                .disabled(self.busy)
                                .on_change(cx.listener(|v, on, _, cx| {
                                    if let Err(error) = v.computer.set_agent_without_asking(*on) {
                                        v.status = format!("Could not save computer use preference · {error:#}");
                                    }
                                    cx.notify();
                                })),
                            cx,
                        )),
                )
                .child(task(
                    "computer",
                    "Open Computer Use",
                    Command::Visit(Page::Computer),
                    cx,
                ))
            }
            _ => body,
        }
    }

    fn computer_setup_card(&self, cx: &Context<Self>) -> Div {
        let setup = &self.panel["setup"];
        if !setup.is_object() {
            return settings_card(cx)
                .child(card_heading("Vision model and browser"))
                .child(caption(
                    "Computer Use setup details are not available yet. Refresh to check the recommended vision model and Chromium browser.",
                    cx,
                ))
                .child(task(
                    "computer-setup-refresh",
                    "Check setup",
                    Command::Visit(Page::Preferences(Section::Computer)),
                    cx,
                ));
        }
        let browser = &setup["browser"];
        let browser_available = browser["available"].as_bool();
        let executable = text(&browser["executable"]);
        let requirement = text(&browser["requirement"]);
        let browser_tone = if browser_available == Some(true) {
            crate::ember::Tone::Success
        } else {
            crate::ember::Tone::Warning
        };
        let mut card = settings_card(cx)
            .child(card_heading("Vision model and browser"))
            .child(caption(
                "Computer Use needs a vision model, and browser sessions need Google Chrome or Chromium.",
                cx,
            ))
            .when(browser_available != Some(false), |card| card.child(
                row().flex_wrap().gap(px(space::SM))
                    .child(crate::ember::badge(
                        match browser_available {
                            Some(true) => "Browser ready",
                            _ => "Browser status unknown",
                        },
                        browser_tone,
                        cx,
                    ))
                    .when(!executable.is_empty(), |t| {
                        t.child(caption(executable, cx))
                    }),
            ));
        if browser_available == Some(false) {
            let message = if requirement.is_empty() {
                "Browser Computer Use requires a Chromium-family browser (Chromium or Google Chrome).".to_owned()
            } else {
                requirement
            };
            card = card
                .child(
                    crate::ember::notice_kind(message, crate::ember::NoticeKind::Warning, cx)
                        .mx_0(),
                )
                .child(hint(
                    "Once it is installed, choose Check again. Sessions use their own profile, never your browsing data.",
                    cx,
                ));
        } else if browser_available == Some(true) {
            card = card.child(hint(
                "Chromium-family browser ready for isolated browser sessions. Desktop sessions use the OS permissions below.",
                cx,
            ));
        }

        let android = &setup["android"];
        let ios = &setup["ios_simulator"];
        let isolated = &setup["isolated"];
        if android.is_object() || ios.is_object() || isolated.is_object() {
            let mut devices_box = settings_inset(cx).child(crate::ember::section_label(
                "Mobile devices & isolated desktop",
                cx,
            ));
            if android.is_object() {
                let adb_ok = android["available"] == true;
                let online_count = entries(&android["devices"])
                    .iter()
                    .filter(|d| d["online"] == true)
                    .count();
                let avd_count = entries(&android["avds"]).len();
                let summary = if adb_ok {
                    format!("Android ready · {online_count} online · {avd_count} AVDs")
                } else {
                    "Android `adb` not found".to_owned()
                };
                devices_box = devices_box
                    .child(
                        row()
                            .flex_wrap()
                            .gap(px(space::SM))
                            .child(crate::ember::badge(
                                summary,
                                if adb_ok {
                                    crate::ember::Tone::Success
                                } else {
                                    crate::ember::Tone::Neutral
                                },
                                cx,
                            ))
                            .when_some(
                                android["adb_path"].as_str().filter(|s| !s.is_empty()),
                                |r, p| r.child(caption(p.to_owned(), cx)),
                            ),
                    )
                    .when(!adb_ok, |b| {
                        b.when_some(android["requirement"].as_str(), |b, req| {
                            b.child(hint(req.to_owned(), cx))
                        })
                    });
            }
            if ios.is_object() {
                let sim_ok = ios["available"] == true;
                let idb_ok = ios["idb_available"] == true;
                let booted = entries(&ios["devices"])
                    .iter()
                    .filter(|d| d["booted"] == true)
                    .count();
                let total = entries(&ios["devices"]).len();
                let label = if sim_ok && idb_ok {
                    format!("iOS Simulator ready · {booted}/{total} booted · idb")
                } else if sim_ok {
                    format!("iOS Simulator (simctl) · {booted}/{total} booted")
                } else if ios["supported_os"] == true {
                    "Xcode simctl not found".to_owned()
                } else {
                    "iOS Simulator (macOS host only)".to_owned()
                };
                devices_box = devices_box
                    .child(crate::ember::badge(
                        label,
                        if sim_ok && idb_ok {
                            crate::ember::Tone::Success
                        } else if sim_ok {
                            crate::ember::Tone::Warning
                        } else {
                            crate::ember::Tone::Neutral
                        },
                        cx,
                    ))
                    .when_some(
                        ios["requirement"]
                            .as_str()
                            .or_else(|| ios["input_hint"].as_str())
                            .filter(|s| !s.is_empty()),
                        |b, msg| b.child(hint(msg.to_owned(), cx)),
                    );
            }
            if isolated.is_object() && cfg!(target_os = "linux") {
                let iso_ok = isolated["available"] == true;
                devices_box = devices_box
                    .child(crate::ember::badge(
                        if iso_ok {
                            "Isolated Desktop ready"
                        } else {
                            "Isolated Desktop missing dependencies"
                        },
                        if iso_ok {
                            crate::ember::Tone::Success
                        } else {
                            crate::ember::Tone::Neutral
                        },
                        cx,
                    ))
                    .when(!iso_ok, |b| {
                        b.when_some(isolated["requirement"].as_str(), |b, req| {
                            b.child(hint(req.to_owned(), cx))
                        })
                    });
            }
            card = card.child(devices_box);
        }

        let recommended = &setup["recommended"];
        let installed_models = entries(&setup["installed_models"]);
        let installed = |entry: &Value| {
            let repo = text(&entry["repo_id"]).to_lowercase();
            let name = repo
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .trim_end_matches("-gguf");
            !name.is_empty()
                && installed_models.iter().any(|model| {
                    text(&model["repo_id"]).to_lowercase() == repo
                        || text(&model["id"]).to_lowercase().contains(name)
                })
        };
        let recommended_installed = installed(recommended);
        let setups = entries(&self.panel["setups"]);
        let computer_setups: Vec<&Value> = setups
            .iter()
            .filter(|setup| {
                entries(&setup["categories"])
                    .iter()
                    .any(|category| category == "computer_use")
            })
            .collect();
        let setup_active = computer_setups
            .iter()
            .any(|setup| setup["can_cancel"] == true);

        if recommended.is_object() {
            let label = if text(&recommended["label"]).is_empty() {
                "Recommended vision model".to_owned()
            } else {
                text(&recommended["label"])
            };
            let summary = text(&recommended["summary"]);
            let quant = text(&recommended["quant"]);
            let bytes = recommended["bytes"].as_u64().unwrap_or(0);
            let mut recommendation = settings_inset(cx)
                .child(crate::ember::section_label("Recommended for this host", cx))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(label.clone()));
            if !summary.is_empty() {
                recommendation = recommendation.child(hint(summary, cx));
            }
            let mut details = Vec::new();
            if !quant.is_empty() {
                details.push(quant);
            }
            if bytes > 0 {
                details.push(crate::domains::models::downloads::format_bytes(bytes));
            }
            if !details.is_empty() {
                recommendation = recommendation.child(caption(details.join(" · "), cx));
            }
            recommendation = recommendation.child(
                task(
                    "computer-setup-install",
                    if recommended_installed {
                        "Installed".to_owned()
                    } else if setup_active {
                        "Setup in progress".to_owned()
                    } else {
                        format!("Install {label}")
                    },
                    Command::ComputerSetupInstall(
                        recommended.clone(),
                        Page::Preferences(Section::Computer),
                    ),
                    cx,
                )
                .map(|b| crate::ember::accent_tint(b, cx))
                .disabled(self.busy || recommended_installed || setup_active),
            );
            card = card.child(recommendation);
        }
        if !installed_models.is_empty() {
            card = card.child(caption(
                format!(
                    "Computer-use vision models installed on this host: {}",
                    installed_models
                        .iter()
                        .map(|model| crate::ember::model_name(&text(&model["id"])))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                cx,
            ));
        }

        if !computer_setups.is_empty() {
            let mut list = column()
                .gap(px(space::SM))
                .child(crate::ember::section_label("Setup progress", cx));
            let groups = crate::domains::models::downloads::groups(
                &self.downloads,
                entries(&self.panel["setups"]),
            );
            for (index, setup) in computer_setups.iter().enumerate() {
                if let Some(group) = groups.iter().find(|group| group.setup == Some(*setup)) {
                    list = list.child(self.download_job_row(
                        "computer-download",
                        index,
                        group,
                        true,
                        cx,
                    ));
                    continue;
                }
                let id = text(&setup["id"]);
                let title = text(&setup["title"]);
                let status = text(&setup["status"]);
                let percent = setup["progress"]["percent"]
                    .as_f64()
                    .unwrap_or(0.)
                    .clamp(0., 100.);
                let completed = setup["progress"]["completed"].as_u64().unwrap_or(0);
                let total = setup["progress"]["total"].as_u64().unwrap_or(0);
                let current = text(&setup["progress"]["current_step"]);
                let current = if current.to_ascii_lowercase().ends_with(".gguf") {
                    String::new()
                } else {
                    current
                };
                let error = text(&setup["error"]);
                let tone = if status == "completed" {
                    crate::ember::Tone::Success
                } else if matches!(status.as_str(), "failed" | "cancelled") {
                    crate::ember::Tone::Danger
                } else if matches!(status.as_str(), "paused" | "pending") {
                    crate::ember::Tone::Warning
                } else {
                    crate::ember::Tone::Info
                };
                let mut item = settings_inset(cx)
                    .child(
                        row()
                            .flex_wrap()
                            .gap(px(space::SM))
                            .justify_between()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(
                                if title.is_empty() {
                                    "Computer Use setup".to_owned()
                                } else {
                                    title
                                },
                            ))
                            .child(crate::ember::badge(status.clone(), tone, cx)),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(space::COMPACT))
                            .rounded_full()
                            .bg(cx.theme().border)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative((percent / 100.) as f32))
                                    .rounded_full()
                                    .bg(cx.theme().primary),
                            ),
                    )
                    .child(caption(
                        format!(
                            "{completed} of {total} steps · {:.0}%{}",
                            percent,
                            if current.is_empty() {
                                String::new()
                            } else {
                                format!(" · {current}")
                            }
                        ),
                        cx,
                    ));
                if !error.is_empty() {
                    item = item.child(caption(error, cx).text_color(cx.theme().danger));
                }
                let mut controls = row().flex_wrap().gap(px(space::SM));
                if setup["can_cancel"] == true {
                    controls = controls.child(
                        task(
                            ("computer-setup-cancel", index),
                            "Cancel setup",
                            Command::ComputerSetupCancel(id.clone()),
                            cx,
                        )
                        .danger()
                        .disabled(self.busy),
                    );
                }
                item = item.child(controls);
                for (step_index, step) in entries(&setup["steps"]).iter().enumerate() {
                    let job_id = text(&step["job_id"]);
                    let status = text(&step["status"]);
                    let label = text(&step["label"]);
                    let label = if label.to_ascii_lowercase().ends_with(".gguf") {
                        "Model download".to_owned()
                    } else {
                        label
                    };
                    let mut row = row()
                        .flex_wrap()
                        .gap(px(space::SM))
                        .justify_between()
                        .child(caption(label, cx))
                        .child(crate::ember::badge(
                            status.clone(),
                            crate::ember::Tone::from_status(&status),
                            cx,
                        ));
                    if !job_id.is_empty() {
                        if matches!(
                            status.as_str(),
                            "paused" | "failed" | "cancelled" | "canceled"
                        ) {
                            row = row.child(
                                task(
                                    format!("computer-setup-resume-{index}-{step_index}"),
                                    if status == "paused" {
                                        "Resume"
                                    } else {
                                        "Retry"
                                    },
                                    Command::ComputerTransfer(job_id.clone(), "resume".to_owned()),
                                    cx,
                                )
                                .disabled(self.busy),
                            );
                        } else if matches!(
                            status.as_str(),
                            "pending" | "downloading" | "running" | "queued"
                        ) {
                            row = row.child(
                                task(
                                    format!("computer-setup-pause-{index}-{step_index}"),
                                    "Pause",
                                    Command::ComputerTransfer(job_id.clone(), "pause".to_owned()),
                                    cx,
                                )
                                .disabled(self.busy),
                            );
                        }
                    }
                    item = item.child(row);
                }
                list = list.child(item);
            }
            card = card.child(list);
        }

        let recipes = entries(&setup["recipes"]);
        if !recipes.is_empty() {
            let (open, toggle) =
                self.disclosure("computer:sizes".into(), "Other sizes and manual setup", cx);
            let mut section = column()
                .gap(px(space::SM))
                .pt(px(space::SM))
                .border_t_1()
                .border_color(cx.theme().border)
                .child(row().child(toggle));
            for (index, recipe) in recipes.iter().enumerate().filter(|_| open) {
                let id = text(&recipe["id"]);
                let label = text(&recipe["label"]);
                let mut actions = row().flex_wrap().gap(px(space::SM));
                let hf = text(&recipe["hf_id"]);
                let summary = text(&recipe["summary"]);
                let command = entries(&recipe["vllm_serve"]["command"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut item = column()
                    .gap(px(space::XS))
                    .p(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(cx.theme().muted.opacity(0.35))
                    .child(
                        row()
                            .flex_wrap()
                            .gap(px(space::SM))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                            .when(!hf.is_empty(), |t| t.child(caption(hf, cx))),
                    );
                if !summary.is_empty() {
                    item = item.child(caption(summary, cx));
                }
                let local = &recipe["local"];
                if local["files"]
                    .as_array()
                    .is_some_and(|files| !files.is_empty())
                    && local["companion_files"]
                        .as_array()
                        .is_some_and(|files| !files.is_empty())
                {
                    let already_installed = installed(local);
                    let size = crate::domains::models::downloads::format_bytes(
                        local["bytes"].as_u64().unwrap_or(0),
                    );
                    let label = if already_installed {
                        "Installed".to_owned()
                    } else {
                        format!("Install · {size}")
                    };
                    actions = actions.child(
                        task(
                            ("install-fara", index),
                            label,
                            Command::ComputerSetupInstall(
                                local.clone(),
                                Page::Preferences(Section::Computer),
                            ),
                            cx,
                        )
                        .disabled(self.busy || setup_active || already_installed),
                    );
                    if local["tight"] == true {
                        item = item.child(caption(
                            "Probably too large for this computer’s memory.",
                            cx,
                        ));
                    }
                }
                if !command.is_empty() {
                    actions = actions.child(compact_button(crate::ember::copy_button(
                        ("copy-fara-recipe", index),
                        format!("fara-recipe-{id}"),
                        "Copy vLLM command",
                        command,
                        self.copy_feedback_is_copied(&format!("fara-recipe-{id}")),
                        cx,
                    )));
                }
                section = section.child(item.child(actions));
            }
            card = card.child(section);
        }
        card.child(
            row()
                .flex_wrap()
                .gap(px(space::SM))
                .child(task(
                    "computer-setup-check",
                    "Check again",
                    Command::Visit(Page::Preferences(Section::Computer)),
                    cx,
                ))
                .child(task(
                    "computer-setup-remote",
                    "Remote Models",
                    Command::Visit(Page::Preferences(Section::Remote)),
                    cx,
                ))
                .child(task(
                    "computer-setup-runtimes",
                    "Runtimes",
                    Command::Visit(Page::Runtimes),
                    cx,
                )),
        )
    }

    fn computer_permissions_card(&self, cx: &Context<Self>) -> Div {
        let setup = &self.panel["setup"];
        let permissions = &setup["os_permissions"];
        if !permissions.is_object() {
            return settings_card(cx)
                .child(card_heading("Desktop permissions"))
                .child(caption(
                    "Permission status is not available. Connect to this computer or refresh to check it.",
                    cx,
                ));
        }
        let screen = text(&permissions["screen_capture"]);
        let input = text(&permissions["input_injection"]);
        let platform = text(&permissions["platform"]);
        let display_server = text(&permissions["display_server"]);
        let detail = text(&permissions["detail"]);
        let settings_hint = text(&permissions["settings_hint"]);
        let tone = |state: &str| {
            if state == "granted" {
                crate::ember::Tone::Success
            } else if matches!(state, "denied" | "missing") {
                crate::ember::Tone::Warning
            } else {
                crate::ember::Tone::Neutral
            }
        };
        let mut card = settings_card(cx)
            .child(card_heading("Desktop permissions"))
            .child(caption(
                "Both are needed before a session can control this computer. Browser sessions do not use them.",
                cx,
            ))
            .when(platform == "linux" && !display_server.is_empty(), |d| {
                d.child(caption(
                    format!("Display server · {display_server}"),
                    cx,
                ))
            })
            .child(
                row().flex_wrap()
                    .gap(px(space::SM))
                    .child(crate::ember::badge(
                        format!("Screen recording · {}", permission_label(&screen)),
                        tone(&screen),
                        cx,
                    ))
                    .child(crate::ember::badge(
                        format!("Keyboard and mouse · {}", permission_label(&input)),
                        tone(&input),
                        cx,
                    )),
            );
        if !detail.is_empty() {
            card = card.child(caption(detail, cx));
        }
        // The macOS buttons below open these exact panes.
        if !settings_hint.is_empty() && platform != "macos" {
            card = card.child(hint(settings_hint, cx));
        }
        if platform == "macos" {
            card = card.child(crate::domains::computer::mac_settings_links(cx));
        } else if platform == "linux" {
            card = card.child(hint(
                "Linux: X11 needs no extra grant in the logged-in session. Wayland uses the desktop portal and may need the Input Guard keyboard safety fallback below.",
                cx,
            ));
        }
        let local_control = setup["local_control"] == true;
        if !local_control {
            card = card.child(hint(
                "Permissions can only be changed on the computer that runs these sessions. This connection can run browser sessions.",
                cx,
            ));
        }
        card = card
            .child(
                row()
                    .flex_wrap()
                    .gap(px(space::SM))
                    .when(local_control, |t| {
                        t.child(
                            task(
                                "settings-request-computer-permissions",
                                "Request access",
                                Command::RequestComputerOsPermissions,
                                cx,
                            )
                            .disabled(self.busy),
                        )
                    })
                    .child(
                        task(
                            "settings-check-computer-permissions",
                            "Check again",
                            Command::Visit(Page::Preferences(Section::Computer)),
                            cx,
                        )
                        .disabled(self.busy),
                    )
                    .when(local_control, |t| {
                        t.child(
                            task(
                                "settings-revoke-desktop",
                                "Revoke desktop access",
                                Command::RevokeDesktop,
                                cx,
                            )
                            .disabled(self.busy),
                        )
                    }),
            )
            .child(hint(
                format!("Sessions see your whole screen, so hide anything private. Press {} to stop at any time. Each run ends after 12 steps or 10 minutes.", crate::domains::computer::stop_key()),
                cx,
            ));
        let guard = &self.panel["input_guard"];
        if guard["supported"] == true {
            let (status, setup_label) = match (
                guard["installed"] == true,
                guard["ready"] == true,
                guard["current"] == true,
            ) {
                (false, _, _) => ("Not installed", Some("Install")),
                (true, false, _) => ("Needs repair", Some("Repair")),
                (true, true, false) => ("Update available", Some("Update")),
                (true, true, true) => ("Ready", None),
            };
            card = card
                .child(card_heading("Keyboard safety fallback (Input Guard)"))
                .child(caption(
                    "Used when the Wayland portal cannot register the emergency shortcut. It recognizes only Ctrl+Shift+Esc while Computer Use is active.",
                    cx,
                ))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(space::SM))
                        .child(crate::ember::badge(
                            status,
                            if setup_label.is_none() {
                                crate::ember::Tone::Success
                            } else {
                                crate::ember::Tone::Warning
                            },
                            cx,
                        ))
                        .when_some(guard["version"].as_str(), |d, version| {
                            d.child(caption(format!("Version {version}"), cx))
                        }),
                )
                .child(caption(text(&guard["detail"]), cx))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(space::SM))
                        .when_some(setup_label, |d, label| {
                            d.child(
                                task("setup-input-guard", label, Command::SetupInputGuard, cx)
                                    .disabled(self.busy),
                            )
                        })
                        .child(
                            task(
                                "check-input-guard",
                                "Check status",
                                Command::Visit(Page::Preferences(Section::Computer)),
                                cx,
                            )
                            .disabled(self.busy),
                        ),
                );
        }
        card
    }
}
