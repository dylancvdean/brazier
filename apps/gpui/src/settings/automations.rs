use super::*;
use reqwest::Method;
use schema::Kind::*;

const DEFAULT_CADENCE_MINUTES: u64 = 720;

fn schedule_defaults() -> Value {
    json!({
        "schedule_kind":"daily", "daily_hour":9, "daily_minute":0,
        "interval_minutes":DEFAULT_CADENCE_MINUTES, "missed_policy":"coalesce", "enabled":true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn schedule_defaults_to_nine_am_and_has_a_twelve_hour_interval_option() -> Result<()> {
        let source = schedule_defaults();
        for (kind, hour, minute, interval) in [
            ("daily", json!(9), json!(0), Value::Null),
            ("interval", Value::Null, Value::Null, json!(720)),
        ] {
            let change = Record::Job.command(
                &source,
                json!({"name":"Briefing","prompt":"Summarize.","schedule_kind":kind}),
            )?;
            let Some(Change::Automation(Method::POST, path, body)) = change else {
                panic!("Expected a new job");
            };
            assert_eq!(path, "jobs");
            assert_eq!(body["enabled"], true);
            assert_eq!(body["daily_hour"], hour);
            assert_eq!(body["daily_minute"], minute);
            assert_eq!(body["interval_minutes"], interval);
        }
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn new_schedules_inherit_zot_tools() -> Result<()> {
        for agent_id in [Some("restricted-zot"), None] {
            let Some(Change::Automation(Method::POST, _, body)) = Record::Job.command(
                &schedule_defaults(),
                json!({"name":"Briefing","prompt":"Summarize.","agent_id":agent_id}),
            )?
            else {
                panic!("Expected a new job");
            };
            let job: brazier_protocol::automations::CreateScheduledJob =
                serde_json::from_value(body)?;
            assert_eq!(job.agent_id.as_deref(), agent_id);
            assert_eq!(
                job.allowed_tools,
                if agent_id.is_some() {
                    vec![]
                } else {
                    brazier_protocol::automations::default_zot_tools()
                }
            );
        }
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn reassigning_a_standalone_schedule_clears_its_tool_override() -> Result<()> {
        let mut source = schedule_defaults();
        source["id"] = json!("job");
        source["prompt"] = json!("Summarize.");
        source["allowed_tools"] = json!(brazier_protocol::automations::default_zot_tools());
        let Some(Change::Automation(Method::PATCH, path, body)) =
            Record::Job.command(&source, json!({"agent_id":"restricted-zot"}))?
        else {
            panic!("Expected a schedule update");
        };
        assert_eq!(path, "jobs/job");
        let patch: brazier_protocol::automations::UpdateScheduledJob =
            serde_json::from_value(body)?;
        assert_eq!(patch.agent_id, Some(Some("restricted-zot".into())));
        assert_eq!(patch.allowed_tools, Some(Vec::new()));
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn making_a_zot_schedule_standalone_restores_default_tools() -> Result<()> {
        let mut source = schedule_defaults();
        source["id"] = json!("job");
        source["prompt"] = json!("Summarize.");
        source["agent_id"] = json!("restricted-zot");
        source["allowed_tools"] = json!([]);
        let Some(Change::Automation(Method::PATCH, _, body)) =
            Record::Job.command(&source, json!({"agent_id":null}))?
        else {
            panic!("Expected a schedule update");
        };
        let patch: brazier_protocol::automations::UpdateScheduledJob =
            serde_json::from_value(body)?;
        assert_eq!(patch.agent_id, Some(None));
        assert_eq!(
            patch.allowed_tools,
            Some(brazier_protocol::automations::default_zot_tools())
        );

        let Some(Change::Automation(Method::PATCH, _, body)) =
            Record::Job.command(&source, json!({"name":"Renamed"}))?
        else {
            panic!("Expected a schedule update");
        };
        assert!(body.get("allowed_tools").is_none());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn webhook_changes_stay_in_host_automation_settings() -> Result<()> {
        for invalid in ["ftp://example.com", "https://", "not a URL"] {
            assert!(settings_change(&Value::Null, json!({"notify_webhook_url":invalid})).is_err());
        }
        assert!(
            settings_change(
                &Value::Null,
                json!({"notify_webhook_url":"https://api.pushover.net/1/messages.json"})
            )
            .is_err()
        );
        let pushover = format!(
            "https://api.pushover.net/1/messages.json#{}:{}",
            "a".repeat(30),
            "b".repeat(30)
        );
        for valid in [
            json!("https://ntfy.sh/my-topic"),
            json!(pushover),
            Value::Null,
        ] {
            let changes = json!({"notify_webhook_url":valid});
            let Change::Settings(Section::Automations, original, patch) =
                settings_change(&Value::Null, changes.clone())?
            else {
                panic!("Expected host Automation settings");
            };
            assert_eq!(original, Value::Null);
            assert_eq!(patch, changes);
        }
        Ok(())
    }
}

fn schedule_summary(job: &Value) -> String {
    match job["schedule_kind"].as_str() {
        Some("daily") => {
            let hour = job["daily_hour"].as_u64().unwrap_or(9);
            let minute = job["daily_minute"].as_u64().unwrap_or(0);
            format!("Daily at {hour:02}:{minute:02}")
        }
        Some("interval") => {
            let minutes = job["interval_minutes"]
                .as_u64()
                .unwrap_or(DEFAULT_CADENCE_MINUTES);
            format!("Every {}", crate::zots::format_cadence(minutes))
        }
        _ => text(&job["schedule_kind"]),
    }
}

pub(super) fn settings_change(source: &Value, mut patch: Value) -> Result<Change> {
    if patch["enabled"] == true || patch["persistent_agent_enabled"] == true {
        patch["onboarding_completed"] = json!(true);
    }
    let empty = |key: &str| patch.get(key).unwrap_or(&source[key]).is_null();
    ensure!(
        empty("window_start_hour") == empty("window_end_hour"),
        "Set both hours or leave both blank."
    );
    if let Some(webhook) = patch["notify_webhook_url"].as_str() {
        ensure!(
            webhook.len() <= 2048
                && reqwest::Url::parse(webhook)
                    .is_ok_and(
                        |url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                    ),
            "Enter an HTTP or HTTPS notification webhook URL with a host."
        );
        let url = reqwest::Url::parse(webhook)?;
        if url.host_str() == Some("api.pushover.net") {
            let valid_key =
                |key: &str| key.len() == 30 && key.bytes().all(|b| b.is_ascii_alphanumeric());
            ensure!(
                url.scheme() == "https"
                    && url.path() == "/1/messages.json"
                    && url
                        .fragment()
                        .and_then(|fragment| fragment.split_once(':'))
                        .is_some_and(|(token, user)| valid_key(token) && valid_key(user)),
                "For Pushover, enter https://api.pushover.net/1/messages.json#APP_TOKEN:USER_KEY."
            );
        }
    }
    Ok(Change::Settings(Automations, Value::Null, patch))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Record {
    Zot,
    Goal,
    Job,
    Access,
    Dream,
    Steer,
}

impl Record {
    pub(super) fn fields(self) -> &'static [Field] {
        use Field::*;
        match self {
            Self::Steer => &[Multiline("note", "Steering note for the next review")],
            Self::Dream => &[
                Choice(
                    "dreaming",
                    "Dreaming",
                    &[("off", "Off"), ("ask", "Ask first"), ("auto", "Automatic")],
                ),
                Input("dream_interval_days", "Interval in days", Integer(1, 365)),
                Multiline("dream_prompt", "Dreaming prompt"),
            ],
            Self::Zot => &[
                Input("name", "Name", Required("Zot name")),
                Input("role_description", "Role", Text("What this Zot does")),
                Multiline("instructions", "Instructions"),
                Model("model", "Chat model"),
                Flag("use_shared_memory", "Allow access to shared memory"),
            ],
            Self::Goal => &[
                Input("title", "Goal", Required("What to achieve")),
                Multiline("instructions", "Instructions"),
                Input(
                    "success_criteria",
                    "Success criteria",
                    Text("How to recognize completion"),
                ),
                Input(
                    "cadence_minutes",
                    "Review every (minutes)",
                    Integer(1, i32::MAX as i64),
                ),
            ],
            Self::Job => &[
                Input("name", "Name", Required("Task name")),
                Multiline("prompt", "Task instructions"),
                RunAs,
                Model("model", "Chat model"),
                Choice(
                    "schedule_kind",
                    "Repeat",
                    &[("interval", "Interval"), ("daily", "Daily")],
                ),
                Input(
                    "interval_minutes",
                    "Interval (minutes)",
                    Optional(1, i32::MAX as i64),
                ),
                Input("daily_hour", "Daily hour (0–23)", Optional(0, 23)),
                Input("daily_minute", "Daily minute (0–59)", Optional(0, 59)),
                Choice(
                    "missed_policy",
                    "Missed runs",
                    &[("coalesce", "Catch up once"), ("skip", "Skip")],
                ),
                Flag("enabled", "Enable schedule"),
            ],
            Self::Access => &[
                Flag("persistent_agent_allowed", "Allow members to use Zots"),
                Flag("additional_agents_allowed", "Allow additional Zots"),
                Input(
                    "max_additional_agents",
                    "Additional Zots per member",
                    Integer(0, 1000),
                ),
            ],
        }
    }

    pub(super) fn command(self, source: &Value, mut changes: Value) -> Result<Option<Change>> {
        let create = source["id"].is_null();
        if (!create || matches!(self, Self::Access | Self::Dream)) && changes == json!({}) {
            return Ok(None);
        }
        let mut merged = source.clone();
        merged
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        let path = match self {
            Self::Steer => {
                return Ok(Some(Change::Automation(
                    Method::POST,
                    format!("goals/{}/steer", text(&source["id"])),
                    changes,
                )));
            }
            Self::Dream => {
                return Ok(Some(Change::DreamSettings(changes)));
            }
            Self::Access => {
                return Ok(Some(Change::Automation(
                    Method::PUT,
                    "access/defaults".into(),
                    merged,
                )));
            }
            Self::Zot => "agents".to_string(),
            Self::Goal if create => format!("agents/{}/goals", text(&source["agent_id"])),
            Self::Goal => "goals".to_string(),
            Self::Job => {
                if create && merged["agent_id"].is_string() {
                    merged["allowed_tools"] = json!([]);
                } else if changes["agent_id"].is_string()
                    && changes["agent_id"] != source["agent_id"]
                {
                    changes["allowed_tools"] = json!([]);
                } else if source["agent_id"].is_string()
                    && changes.get("agent_id") == Some(&Value::Null)
                {
                    changes["allowed_tools"] =
                        json!(brazier_protocol::automations::default_zot_tools());
                }
                ensure!(
                    source["kind"] == "dreaming" || !text(&merged["prompt"]).is_empty(),
                    "Enter a task prompt."
                );
                let kind_changed = changes.get("schedule_kind").is_some();
                match merged["schedule_kind"].as_str() {
                    Some("daily") => {
                        ensure!(
                            merged["daily_hour"].is_number() && merged["daily_minute"].is_number(),
                            "Enter the hour and minute for the daily run."
                        );
                        merged["interval_minutes"] = Value::Null;
                        if kind_changed {
                            changes["interval_minutes"] = Value::Null;
                        }
                    }
                    Some("interval") => {
                        ensure!(
                            merged["interval_minutes"].is_number(),
                            "Enter the interval in minutes."
                        );
                        for key in ["daily_hour", "daily_minute"] {
                            merged[key] = Value::Null;
                            if kind_changed {
                                changes[key] = Value::Null;
                            }
                        }
                    }
                    _ => {}
                }
                "jobs".into()
            }
        };
        if create {
            changes = merged;
        }
        for key in [
            "role_description",
            "instructions",
            "success_criteria",
            "prompt",
        ] {
            if changes.get(key) == Some(&Value::Null) {
                changes[key] = json!("");
            }
        }
        let (method, url) = if create {
            (Method::POST, path)
        } else {
            (Method::PATCH, format!("{path}/{}", text(&source["id"])))
        };
        Ok(Some(Change::Automation(method, url, changes)))
    }
}

fn run(path: impl Into<String>) -> Change {
    Change::Automation(Method::POST, path.into(), json!({}))
}

impl Desktop {
    fn automation_editor(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        kind: Record,
        source: Value,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label, false, cx)
            .disabled(self.busy)
            .on_click(cx.listener(move |v, _, w, cx| {
                let mut source = source.clone();
                if matches!(kind, Record::Dream) && source["dream_prompt"].is_null() {
                    let default = v.panel["default_dream_prompt"].clone();
                    if default.is_string() {
                        source["dream_prompt"] = default;
                    }
                }
                let mut form = Form::new(kind.fields(), &source, w, cx);
                form.editing = Some(source.clone());
                form.record = Some(kind);
                form.tab = v.settings.tab;
                v.settings = form;
                v.notice.clear();
                cx.notify()
            }))
    }

    pub(super) fn confirm_action(
        &self,
        key: String,
        label: &'static str,
        change: Change,
        cx: &Context<Self>,
    ) -> Div {
        let id = SharedString::from(key.clone());
        if self.settings.confirm.as_ref() == Some(&key) {
            row()
                .gap_2()
                .child(
                    control("cancel-action", "Cancel", false, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.settings.confirm = None;
                            cx.notify()
                        },
                    )),
                )
                .child(action(id, label, change, cx).danger().disabled(self.busy))
        } else {
            row().child(
                control(id, format!("{label}…"), false, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.settings.confirm = Some(key.clone());
                        cx.notify()
                    })),
            )
        }
    }

    pub(super) fn automations_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let form = &self.settings;
        let data = &self.panel;
        if let Some(record) = form.record {
            let fields = record.fields();
            body = body.child(self.settings_fields(fields, cx));
            if matches!(record, Record::Dream) {
                body = body
                    .child(
                        control("default-prompt", "Reset to Default", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.settings.areas["dream_prompt"]
                                    .update(cx, |s, cx| s.set_value("", w, cx));
                                cx.notify()
                            })),
                    )
                    .child(caption(
                        "Leave the prompt empty to use the built-in instructions.",
                        cx,
                    ));
            }
            return body;
        }
        let fields = schema::fields(Automations);
        let patch = form.patch(fields, cx);
        let dirty = !matches!(&patch,Ok(p) if *p==json!({}));
        let mut tabs = row().flex_wrap().gap_1();
        for (i, name) in [
            "Limits",
            "Zots & Goals",
            "Schedules",
            "Dreaming",
            "Activity",
        ]
        .into_iter()
        .enumerate()
        {
            tabs = tabs.child(
                segment(("automation-tab", i), name, i == form.tab, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.settings.tab = i;
                        v.settings.confirm = None;
                        v.settings.expanded = None;
                        cx.notify()
                    })),
            );
        }
        let usage = &data["usage_today"];
        body = body.child(tabs).child(caption(
            format!(
                "{} active  ·  {} runs today  ·  {} tokens",
                usage["active_runs"], usage["runs_today"], usage["tokens_today"]
            ),
            cx,
        ));
        let resources = &data["host_resources"];
        let mut resource_parts = Vec::new();
        if let (Some(avail), Some(total)) = (
            resources["available_memory_bytes"].as_f64(),
            resources["total_memory_bytes"].as_f64(),
        ) {
            resource_parts.push(format!(
                "RAM: {:.1} GiB free / {:.1} GiB",
                avail / 1024.0_f64.powi(3),
                total / 1024.0_f64.powi(3)
            ));
        }
        if let Some(ac) = resources["on_ac_power"].as_bool() {
            resource_parts.push(format!(
                "Power: {}{}",
                if ac { "AC" } else { "Battery" },
                resources["battery_percent"]
                    .as_u64()
                    .map(|p| format!(" ({p}%)"))
                    .unwrap_or_default()
            ));
        }
        if let Some(load) = resources["cpu_load_ratio"].as_f64() {
            resource_parts.push(format!("CPU load: {}%", (load * 100.0).round()));
        }
        if let Some(model) = resources["loaded_chat_model"]
            .as_str()
            .filter(|m| !m.is_empty())
        {
            resource_parts.push(format!("Loaded model: {}", crate::ember::model_name(model)));
        }
        if !resource_parts.is_empty() {
            body = body.child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .px_3()
                    .py_2()
                    .rounded(px(radius::GROUP))
                    .bg(cx.theme().muted)
                    .children(resource_parts.into_iter().map(|part| caption(part, cx))),
            );
        }
        if let Some(reason) = resources["launch_blocked_reason"]
            .as_str()
            .filter(|reason| !reason.is_empty())
        {
            body = body.child(crate::ember::notice_kind(
                reason.to_owned(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        match form.tab {
            0 => {
                let paused = data["settings"]["paused"] == true;
                let stopped = !data["settings"]["stopped_at"].is_null();
                let enabled = data["settings"]["enabled"] == true;
                let status = if stopped {
                    "Stopped"
                } else if !enabled {
                    "Off"
                } else if paused {
                    "Paused"
                } else {
                    "Active"
                };
                let status_tone = crate::ember::Tone::from_status(status);
                body = body.child(
                    row()
                        .gap_2()
                        .child(caption("Status", cx))
                        .child(crate::ember::badge(status, status_tone, cx)),
                );
                let actions = if !enabled || stopped {
                    let (timezone, offset) = crate::zots::local_timezone();
                    row().gap_2().child(
                        action(
                            "enable-automations",
                            "Enable Automations",
                            Change::Automation(
                                Method::PUT,
                                "settings".into(),
                                json!({
                                    "enabled": true,
                                    "paused": false,
                                    "onboarding_completed": true,
                                    "timezone": timezone,
                                    "utc_offset_minutes": offset
                                }),
                            ),
                            cx,
                        )
                        .disabled(self.busy || dirty),
                    )
                } else {
                    row()
                        .gap_2()
                        .child(
                            action(
                                "pause-automations",
                                if paused { "Resume" } else { "Pause" },
                                run(if paused { "resume" } else { "pause" }),
                                cx,
                            )
                            .disabled(self.busy || dirty),
                        )
                        .child(self.confirm_action(
                            "stop-all".into(),
                            "Stop all background work",
                            run("stop"),
                            cx,
                        ))
                };
                body = body.child(actions);
                if data["admin_access"]["defaults"].is_object() {
                    body = body.child(heading("Member access and quotas")).child(
                        self.automation_editor(
                            "access",
                            "Member defaults…",
                            Record::Access,
                            data["admin_access"]["defaults"].clone(),
                            cx,
                        ),
                    );
                    for (i, member) in entries(&data["admin_access"]["users"]).iter().enumerate() {
                        let path = format!("access/users/{}", text(&member["user_id"]));
                        let policy = member["override_policy"].clone();
                        let is_admin = member["is_admin"] == true;
                        let effective = &member["effective"];
                        let stats = format!(
                            "{} of {} extra Zots · {} runs today",
                            effective["active_additional_agents"],
                            effective["max_additional_agents"],
                            member["runs_today"]
                        );
                        let mut access_row = column().gap(px(space::XS)).child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(text(&member["user_name"])),
                                )
                                .when(is_admin, |r| {
                                    r.child(crate::ember::badge(
                                        "Admin",
                                        crate::ember::Tone::Neutral,
                                        cx,
                                    ))
                                })
                                .child(caption(stats, cx)),
                        );
                        if !is_admin {
                            let toggle = crate::ember::toggle(("zot-access", i))
                                .checked(effective["persistent_agent_allowed"] == true)
                                .label(format!("Allow {} to use Zot", text(&member["user_name"])))
                                .disabled(self.busy || dirty)
                                .on_change(cx.listener(move |v, on, _, cx| {
                                    let patch = json!({
                                        "persistent_agent_allowed": *on,
                                        "additional_agents_allowed": policy["additional_agents_allowed"],
                                        "max_additional_agents": policy["max_additional_agents"]
                                    });
                                    let change = Change::Automation(Method::PUT, path.clone(), patch);
                                    v.start(Job::Work(Command::Configure(change)));
                                    cx.notify()
                                }));
                            access_row = access_row.child(toggle);
                        }
                        body = body.child(
                            access_row
                                .pt_2()
                                .border_t_1()
                                .border_color(cx.theme().border),
                        );
                    }
                }
                body = body.child(caption(
                    "Zot enablement, notification webhook, and host limits apply to every background run on this host.",
                    cx,
                ));
                body.child(caption(
                    "Notification destinations: an ntfy topic or a compatible HTTP(S) webhook.",
                    cx,
                ))
                .child(self.settings_fields(fields, cx))
            }
            1 => {
                let access = &data["access"];
                let can_add = data["settings"]["persistent_agent_enabled"] == true
                    && access["additional_agents_allowed"] == true
                    && access["available_additional_slots"]
                        .as_u64()
                        .unwrap_or_default()
                        > 0
                    && access["over_quota"] != true;
                if access["max_additional_agents"].as_u64().is_some() {
                    body = body.child(caption(
                        format!(
                            "{} of {} additional Zot slots available",
                            access["available_additional_slots"], access["max_additional_agents"]
                        ),
                        cx,
                    ));
                }
                body = body.child(
                    self.automation_editor(
                        "new-zot",
                        "New Zot…",
                        Record::Zot,
                        json!({"use_shared_memory":true}),
                        cx,
                    )
                    .disabled(!can_add || self.busy)
                    .tooltip(if can_add {
                        "Create a named Zot"
                    } else {
                        "Zots are disabled or no additional Zot slots are available"
                    }),
                );
                if entries(&data["agents"]).is_empty() {
                    body = body.child(crate::ember::empty_state(
                        Glyph::Sparkles,
                        "No Zots on this host",
                        "Create a named Zot or use the primary Zot to get started.",
                        cx,
                    ));
                }
                for (i, zot) in entries(&data["agents"]).iter().enumerate() {
                    let id = text(&zot["id"]);
                    let status = text(&zot["status"]);
                    let (label, op) = match status.as_str() {
                        "retired" => ("Restore", "restore"),
                        "paused" | "needs_input" => ("Resume", "resume"),
                        "completed" => ("Reopen", "resume"),
                        _ => ("Pause", "pause"),
                    };
                    let mut bar = row()
                        .gap_2()
                        .flex_wrap()
                        .child(self.automation_editor(
                            ("edit-zot", i),
                            "Edit…",
                            Record::Zot,
                            zot.clone(),
                            cx,
                        ))
                        .child(
                            action(
                                ("zot-state", i),
                                label,
                                run(format!("agents/{id}/{op}")),
                                cx,
                            )
                            .disabled(self.busy || (status == "retired" && !can_add)),
                        );
                    if status != "retired" {
                        bar = bar.child(self.automation_editor(
                            ("new-goal", i),
                            "New Goal…",
                            Record::Goal,
                            json!({"agent_id":id,"cadence_minutes":DEFAULT_CADENCE_MINUTES}),
                            cx,
                        ));
                        if zot["is_primary"] != true {
                            bar = bar.child(self.confirm_action(
                                format!("retire-{i}"),
                                "Retire",
                                run(format!("agents/{id}/retire")),
                                cx,
                            ));
                        }
                    }
                    body = body
                        .child(heading(format!("{} · {status}", text(&zot["name"]))))
                        .child(bar);
                    for (j, goal) in entries(&data["goals"])
                        .iter()
                        .enumerate()
                        .filter(|(_, g)| g["agent_id"] == id)
                    {
                        let status = text(&goal["status"]);
                        let cadence = goal["cadence_minutes"].as_u64().unwrap_or_default();
                        body = body
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(text(&goal["title"])),
                                    )
                                    .child(crate::ember::badge(
                                        crate::zots::goal_status_label(&status),
                                        crate::zots::goal_status_tone(&status),
                                        cx,
                                    )),
                            )
                            .child(caption(
                                format!(
                                    "Review every {} · {}",
                                    crate::zots::format_cadence(cadence),
                                    text(&goal["progress_summary"])
                                ),
                                cx,
                            ))
                            .when(
                                goal["steering_note"]
                                    .as_str()
                                    .is_some_and(|note| !note.is_empty()),
                                |d| {
                                    d.child(caption(
                                        format!(
                                            "Steering queued: {}",
                                            text(&goal["steering_note"])
                                        ),
                                        cx,
                                    ))
                                },
                            )
                            .child(self.automation_row(j, goal, false, cx));
                    }
                }
                body
            }
            2 => {
                body = body.child(self.automation_editor(
                    "new-job",
                    "New Task…",
                    Record::Job,
                    schedule_defaults(),
                    cx,
                ));
                if entries(&data["jobs"]).is_empty() {
                    body = body.child(crate::ember::empty_state(
                        Glyph::RefreshCw,
                        "No scheduled tasks yet",
                        "Add a task to run on a repeating schedule or every day at a chosen time.",
                        cx,
                    ));
                }
                for (i, job) in entries(&data["jobs"]).iter().enumerate() {
                    let enabled = job["enabled"] == true;
                    body = body
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(text(&job["name"])),
                                )
                                .child(crate::ember::badge(
                                    schedule_summary(job),
                                    crate::ember::Tone::Info,
                                    cx,
                                ))
                                .child(crate::ember::badge(
                                    if enabled { "Enabled" } else { "Paused" },
                                    if enabled {
                                        crate::ember::Tone::Success
                                    } else {
                                        crate::ember::Tone::Warning
                                    },
                                    cx,
                                )),
                        )
                        .child(caption(text(&job["prompt"]), cx))
                        .child(self.automation_row(i, job, true, cx));
                    for key in ["last_result", "defer_reason"] {
                        if let Some(note) = job[key].as_str() {
                            body = body.child(caption(note.to_owned(), cx));
                        }
                    }
                }
                body
            }
            3 => {
                body = body
                    .child(heading("Dreaming"))
                    .child(hint(
                        "Consolidate recent conversations into saved memories. Ask first lets you review what will be considered before running; Automatic runs on the configured interval.",
                        cx,
                    ));
                let memory = &data["memory_preference"];
                if memory["enabled"] == false {
                    body = body.child(crate::ember::notice_kind(
                        "Memory is disabled on this host. Enable memory before dreaming can run.",
                        crate::ember::NoticeKind::Warning,
                        cx,
                    ));
                }
                if let Some(last) = data["dream_last_success_ms"].as_i64()
                    && let Some(local) = chrono::DateTime::from_timestamp_millis(last)
                {
                    body = body.child(caption(
                        format!(
                            "Last consolidated {}",
                            local
                                .with_timezone(&chrono::Local)
                                .format("%b %-d, %Y at %-I:%M %p")
                        ),
                        cx,
                    ));
                }
                if memory.is_object() {
                    body = body.child(self.automation_editor(
                        "dream-settings",
                        "Mode, Interval and Prompt…",
                        Record::Dream,
                        memory.clone(),
                        cx,
                    ));
                    if memory["enabled"] == false {
                        body = body.child(task(
                            "enable-memory",
                            "Open memory settings",
                            Command::Visit(Page::Memories),
                            cx,
                        ));
                    }
                }
                let pending = &data["pending_dream"];
                if pending.is_object() {
                    let sources = pending["source_count"].as_u64().unwrap_or_default();
                    let mut callout = column()
                        .gap_2()
                        .p_3()
                        .rounded(px(radius::GROUP))
                        .bg(cx.theme().warning.opacity(0.10))
                        .border_1()
                        .border_color(cx.theme().warning.opacity(0.32))
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    Icon::new(Glyph::TriangleAlert)
                                        .small()
                                        .text_color(cx.theme().warning),
                                )
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Approval needed before dreaming"),
                                ),
                        )
                        .child(caption(text(&pending["reason"]), cx));
                    if sources > 0 {
                        callout = callout.child(caption(
                            format!(
                                "{sources} recent {} will be considered",
                                if sources == 1 {
                                    "conversation"
                                } else {
                                    "conversations"
                                }
                            ),
                            cx,
                        ));
                    }
                    body = body.child(callout).child(
                        row()
                            .gap_2()
                            .child(
                                action(
                                    "approve-dream",
                                    "Approve & dream",
                                    run("dream/approve"),
                                    cx,
                                )
                                .disabled(self.busy)
                                .primary(),
                            )
                            .child(
                                action("decline-dream", "Not now", run("dream/decline"), cx)
                                    .disabled(self.busy),
                            ),
                    );
                } else {
                    body = body.child(
                        action("run-dream", "Run Now", run("dream/run"), cx)
                            .disabled(self.busy || memory["enabled"] == false),
                    );
                }
                let history = entries(&data["dream_history"]);
                if history.is_empty() {
                    body = body.child(caption("No dreaming runs yet.", cx));
                }
                for (i, dream) in history.iter().enumerate() {
                    let status = text(&dream["status"]);
                    let changes = entries(&dream["changes"]);
                    body = body.child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(caption(text(&dream["created_at"]), cx))
                            .child(crate::ember::badge(
                                crate::zots::goal_status_label(&status),
                                crate::zots::goal_status_tone(&status),
                                cx,
                            ))
                            .when(!changes.is_empty(), |r| {
                                r.child(caption(
                                    format!(
                                        "{} {}",
                                        changes.len(),
                                        if changes.len() == 1 {
                                            "change"
                                        } else {
                                            "changes"
                                        }
                                    ),
                                    cx,
                                ))
                            }),
                    );
                    if changes.is_empty() {
                        body = body.child(caption("No memory changes.", cx));
                    }
                    for change in changes {
                        body = body.child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(crate::ember::badge(
                                    text(&change["action"]),
                                    crate::ember::Tone::Neutral,
                                    cx,
                                ))
                                .child(caption(
                                    format!(
                                        "{} → {}",
                                        text(&change["before_text"]),
                                        text(&change["after_text"])
                                    ),
                                    cx,
                                )),
                        );
                    }
                    if dream["reverted_at"].is_null()
                        && dream["status"] == "applied"
                        && !changes.is_empty()
                    {
                        body = body.child(self.confirm_action(
                            format!("revert-{i}"),
                            "Revert memory changes",
                            run(format!("dream/history/{}/revert", text(&dream["id"]))),
                            cx,
                        ));
                    }
                }
                body
            }
            _ => {
                let activity = entries(&data["activity"]);
                if activity.is_empty() {
                    body = body.child(crate::ember::empty_state(
                        Glyph::RefreshCw,
                        "No recent activity",
                        "Background runs and scheduled tasks will appear here.",
                        cx,
                    ));
                }
                for (i, item) in activity.iter().enumerate() {
                    let status = text(&item["status"]);
                    let mut meta = Vec::new();
                    if let Some(model) = item["model"].as_str().filter(|m| !m.is_empty()) {
                        meta.push(crate::ember::model_name(model));
                    }
                    if let Some(tokens) = item["tokens"]
                        .as_u64()
                        .or_else(|| item["tokens_used"].as_u64())
                    {
                        meta.push(format!("{tokens} tokens"));
                    }
                    if let Some(ms) = item["elapsed_ms"]
                        .as_u64()
                        .or_else(|| item["duration_ms"].as_u64())
                    {
                        meta.push(format!("{:.1}s", ms as f64 / 1000.));
                    }
                    body = body.child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .pt_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(text(&item["title"])),
                            )
                            .child(crate::ember::badge(
                                crate::zots::goal_status_label(&status),
                                crate::zots::goal_status_tone(&status),
                                cx,
                            ))
                            .child(caption(text(&item["created_at"]), cx))
                            .when(!meta.is_empty(), |r| r.child(caption(meta.join(" · "), cx))),
                    );
                    if !text(&item["summary"]).is_empty() {
                        body = body.child(caption(text(&item["summary"]), cx));
                    }
                    if let Some(detail) = item["detail"].as_str() {
                        body = body.child(
                            card(cx, radius::GROUP)
                                .p(px(space::SM))
                                .child(div().text_size(px(12.)).child(detail.to_owned())),
                        );
                    }
                    if item["finished_at"].is_null() {
                        body = body.child(
                            action(
                                ("cancel-run", i),
                                "Cancel Run",
                                run(format!("activity/{}/cancel", text(&item["id"]))),
                                cx,
                            )
                            .disabled(self.busy),
                        );
                    }
                }
                body
            }
        }
    }

    fn automation_row(&self, i: usize, item: &Value, job: bool, cx: &Context<Self>) -> Div {
        let status = text(&item["status"]);
        let (collection, record, enabled) = if job {
            ("jobs", Record::Job, item["enabled"] == true)
        } else {
            (
                "goals",
                Record::Goal,
                matches!(status.as_str(), "active" | "needs_input"),
            )
        };
        let path = format!("{collection}/{}", text(&item["id"]));
        let patch = if job {
            json!({"enabled":!enabled})
        } else {
            json!({"status":if enabled{"paused"}else{"active"}})
        };
        let complete_patch = json!({"status":"completed"});
        row()
            .gap_2()
            .flex_wrap()
            .child(self.automation_editor(("edit-run", i), "Edit…", record, item.clone(), cx))
            .when(!job, |bar| {
                bar.child(self.automation_editor(
                    ("steer", i),
                    "Steer…",
                    Record::Steer,
                    json!({"id":item["id"],"note":item["steering_note"]}),
                    cx,
                ))
            })
            .child(
                action(
                    ("toggle-run", i),
                    if job {
                        if enabled { "Disable" } else { "Enable" }
                    } else if enabled {
                        "Pause"
                    } else {
                        "Resume"
                    },
                    Change::Automation(Method::PATCH, path.clone(), patch),
                    cx,
                )
                .disabled(self.busy),
            )
            .when(!job && status != "completed", |bar| {
                bar.child(
                    action(
                        ("complete-run", i),
                        "Complete",
                        Change::Automation(Method::PATCH, path.clone(), complete_patch),
                        cx,
                    )
                    .disabled(self.busy),
                )
            })
            .child(
                action(("start-run", i), "Run Now", run(format!("{path}/run")), cx)
                    .disabled(self.busy),
            )
            .child(self.confirm_action(
                format!("delete-{i}"),
                "Delete",
                Change::Automation(Method::DELETE, path, json!({})),
                cx,
            ))
    }
}
