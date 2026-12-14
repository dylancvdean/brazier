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
                    input.update(cx, |state, cx| {
                        state.set_value(display(&source[key]), w, cx)
                    });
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
            || (self.has_editor(section) && !matches!(self.command(section, cx), Ok(None)))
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
                        id.starts_with("personaplex:")
                            || entries(&m["operations"])
                                .iter()
                                .any(|op| op == "realtime-voice")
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
                    if key == "id" && form.editing.as_ref().is_some_and(Value::is_object) {
                        content = content.child(caption(
                            format!("{label} · {}", text(&form.original[key])),
                            cx,
                        ));
                        continue;
                    }
                    let input = crate::ember::field(&form.inputs[key], cx)
                        .aria_label(label)
                        .disabled(self.busy || (secret && form.clear_key));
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
                Field::Flag(key, label) => content.child(
                    crate::ember::toggle(key)
                        .label(label)
                        .checked(form.draft[key] == true)
                        .disabled(
                            self.busy
                                || (key == "persistent_agent_enabled"
                                    && self.panel["access"]["persistent_agent_allowed"] == false),
                        )
                        .on_change(cx.listener(move |v, on, _, cx| {
                            v.settings.draft[key] = json!(*on);
                            cx.notify()
                        })),
                ),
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
                    let targets = entries(&hw["targets"])
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t["available"] == true && t["id"] != "auto");
                    let automatic = if recommended.is_empty() {
                        "Automatic".into()
                    } else {
                        format!("Automatic · {recommended}")
                    };
                    for (i, id, label) in std::iter::once((0, "auto".to_owned(), automatic))
                        .chain(targets.map(|(i, t)| (i + 1, text(&t["id"]), text(&t["name"]))))
                    {
                        choices = choices.child(
                            self.setting_choice("target", i, &id, label, cx)
                                .icon(Glyph::Cpu),
                        );
                    }
                    content.child(choices)
                }
                Field::PowerTools => {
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
                        content = content
                            .child(
                                crate::ember::toggle(("power-tool", i))
                                    .label(title)
                                    .disabled(self.busy)
                                    .checked(entries(&form.draft["power_tools"]).contains(&name))
                                    .on_change(cx.listener(move |v, on, _, cx| {
                                        let tools = &mut v.settings.draft["power_tools"];
                                        let mut chosen = entries(tools).to_vec();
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
                    content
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
            Chat => body.child(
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
                    )),
            ),
            Agent => body.child(caption(
                "These defaults apply on this host. Open an Agent task to change that session’s tools or permissions.",
                cx,
            )),
            Computer => body.child(task(
                "computer",
                "Permissions and sessions",
                Command::Visit(Page::Computer),
                cx,
            )),
            _ => body,
        }
    }
}
