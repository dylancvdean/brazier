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

/// The scheduler uses the saved offset. The daemon keeps it on the host's
/// clock, which can differ from the client editing a remote host.
pub(super) fn schedule_offset(data: &Value) -> i32 {
    data["settings"]["utc_offset_minutes"]
        .as_i64()
        .or_else(|| data["system_utc_offset_minutes"].as_i64())
        .unwrap_or_else(|| crate::zots::local_timezone().1)
        .clamp(-720, 840) as i32
}

fn offset_label(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.unsigned_abs();
    format!("UTC{sign}{:02}:{:02}", abs / 60, abs % 60)
}

fn parse_local_datetime_ms(raw: &str, offset_minutes: i32) -> Result<i64> {
    let raw = raw.trim();
    let naive = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M"))
        .map_err(|_| anyhow::anyhow!("Enter a date and time as YYYY-MM-DD HH:MM."))?;
    Ok(naive.and_utc().timestamp_millis() - i64::from(offset_minutes) * 60_000)
}

fn format_local_datetime_input(ms: i64, offset_minutes: i32) -> String {
    ms.checked_add(i64::from(offset_minutes) * 60_000)
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

pub(super) fn normalize_job_patch(
    patch: &mut Value,
    original: &Value,
    offset_minutes: i32,
) -> Result<()> {
    let Some(object) = patch.as_object_mut() else {
        return Ok(());
    };
    let Some(raw) = object.remove("run_at_local") else {
        return Ok(());
    };
    let kind = patch
        .get("schedule_kind")
        .and_then(Value::as_str)
        .or_else(|| original["schedule_kind"].as_str())
        .unwrap_or("daily");
    let raw = raw.as_str().map(str::trim).unwrap_or_default();
    if kind != "once" {
        return Ok(());
    }
    if raw.is_empty() {
        if patch["run_at_ms"].as_i64().is_none() {
            anyhow::bail!("Choose a date and time for the one-time task.");
        }
        return Ok(());
    }
    let ms = parse_local_datetime_ms(raw, offset_minutes)?;
    let now = chrono::Utc::now().timestamp_millis();
    ensure!(
        ms > now,
        "Choose a future date and time for the one-time task."
    );
    patch["run_at_ms"] = json!(ms);
    Ok(())
}

fn gib_to_mib(gib: f64) -> i64 {
    (gib * 1024.0).round() as i64
}

fn mib_to_gib_label(mib: i64) -> String {
    if mib <= 0 {
        "Not limited".into()
    } else {
        format!("{:.2} GiB", mib as f64 / 1024.0)
    }
}

fn schedule_preview(
    kind: &str,
    interval_minutes: Option<i64>,
    hour: Option<u8>,
    minute: Option<u8>,
    run_at_ms: Option<i64>,
    now_ms: i64,
    offset_minutes: i32,
) -> Result<String> {
    let (summary, next) = match kind {
        "once" => {
            let at = run_at_ms.filter(|ms| *ms > now_ms).ok_or_else(|| {
                anyhow::anyhow!("Choose a future date and time for the one-time task.")
            })?;
            ("Once".into(), at)
        }
        "interval" => {
            let minutes = interval_minutes
                .filter(|m| (1..=i64::from(i32::MAX)).contains(m))
                .ok_or_else(|| anyhow::anyhow!("Enter a valid interval in whole minutes."))?;
            let next = now_ms
                .checked_add(minutes * 60_000)
                .ok_or_else(|| anyhow::anyhow!("This interval is too long."))?;
            (
                format!("Every {}", crate::zots::format_cadence(minutes as u64)),
                next,
            )
        }
        _ => {
            let (Some(hour @ 0..=23), Some(minute @ 0..=59)) = (hour, minute) else {
                anyhow::bail!("Enter an hour from 0 to 23 and a minute from 0 to 59.");
            };
            let day_ms = 24 * 60 * 60_000;
            let local_now = now_ms + i64::from(offset_minutes) * 60_000;
            let at = (i64::from(hour) * 60 + i64::from(minute)) * 60_000;
            let remaining = (at - local_now.rem_euclid(day_ms)).rem_euclid(day_ms);
            let next = now_ms + if remaining == 0 { day_ms } else { remaining };
            (format!("Daily at {hour:02}:{minute:02}"), next)
        }
    };
    let next = format_local_datetime_input(next, offset_minutes);
    ensure!(!next.is_empty(), "Choose an earlier date.");
    let offset = offset_label(offset_minutes);
    Ok(if kind == "once" {
        format!("Once at {next} ({offset})")
    } else {
        format!("{summary} · Next run {next} ({offset})")
    })
}

fn schedule_summary(job: &Value) -> String {
    if let Some(summary) = job["schedule_summary"]
        .as_str()
        .filter(|summary| !summary.is_empty())
    {
        return summary.to_owned();
    }
    match job["schedule_kind"].as_str() {
        Some("once") => job["run_at_ms"]
            .as_i64()
            .map(|ms| format!("Once at {}", crate::ember::format_datetime_millis(ms)))
            .unwrap_or_else(|| "Once".into()),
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
    pub(super) fn save_label(self, create: bool) -> &'static str {
        match (self, create) {
            (Self::Job, true) => "Create Task",
            (Self::Job, false) => "Save Task",
            (Self::Goal, true) => "Create Goal",
            (Self::Goal, false) => "Save Goal",
            (Self::Zot, true) => "Create Zot",
            (Self::Zot, false) => "Save Zot",
            (Self::Steer, _) => "Send steering note",
            (Self::Access, _) => "Save member defaults",
            (Self::Dream, _) => "Save dreaming settings",
        }
    }

    pub(super) fn title(self, create: bool) -> &'static str {
        match (self, create) {
            (Self::Job, true) => "New Task",
            (Self::Job, false) => "Edit Task",
            (Self::Goal, true) => "New Goal",
            (Self::Goal, false) => "Edit Goal",
            (Self::Zot, true) => "New Zot",
            (Self::Zot, false) => "Edit Zot",
            (Self::Steer, _) => "Steer Goal",
            (Self::Access, _) => "Member defaults",
            (Self::Dream, _) => "Dreaming settings",
        }
    }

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
                    "Cadence",
                    &[
                        ("interval", "Interval"),
                        ("daily", "Daily"),
                        ("once", "Once"),
                    ],
                ),
                Input(
                    "run_at_local",
                    "One-time run (host schedule time)",
                    Text("YYYY-MM-DD HH:MM"),
                ),
                Input(
                    "interval_minutes",
                    "Interval (minutes)",
                    Optional(1, i32::MAX as i64),
                ),
                Input("daily_hour", "Daily time — hour (0–23)", Optional(0, 23)),
                Input(
                    "daily_minute",
                    "Daily time — minute (0–59)",
                    Optional(0, 59),
                ),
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
                        merged["run_at_ms"] = Value::Null;
                        if kind_changed {
                            changes["interval_minutes"] = Value::Null;
                            changes["run_at_ms"] = Value::Null;
                        }
                    }
                    Some("interval") => {
                        ensure!(
                            merged["interval_minutes"].is_number(),
                            "Enter the interval in minutes."
                        );
                        for key in ["daily_hour", "daily_minute", "run_at_ms"] {
                            merged[key] = Value::Null;
                            if kind_changed {
                                changes[key] = Value::Null;
                            }
                        }
                    }
                    Some("once") => {
                        let run_at = merged["run_at_ms"].as_i64().ok_or_else(|| {
                            anyhow::anyhow!("Choose a date and time for the one-time task.")
                        })?;
                        let now = chrono::Utc::now().timestamp_millis();
                        ensure!(
                            run_at > now,
                            "Choose a future date and time for the one-time task."
                        );
                        for key in ["interval_minutes", "daily_hour", "daily_minute"] {
                            merged[key] = Value::Null;
                            if kind_changed {
                                changes[key] = Value::Null;
                            }
                        }
                    }
                    other => {
                        anyhow::bail!("Unknown schedule cadence: {}", other.unwrap_or("missing"))
                    }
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
                if v.settings.record.is_none() && v.settings.dirty(Automations, cx) {
                    v.notice = "Save or revert changes before editing a record.".into();
                    cx.notify();
                    return;
                }
                let mut source = source.clone();
                if matches!(kind, Record::Dream) && source["dream_prompt"].is_null() {
                    let default = v.panel["default_dream_prompt"].clone();
                    if default.is_string() {
                        source["dream_prompt"] = default;
                    }
                }
                let offset = schedule_offset(&v.panel);
                if matches!(kind, Record::Job)
                    && source["run_at_local"].is_null()
                    && let Some(ms) = source["run_at_ms"].as_i64()
                {
                    source["run_at_local"] = json!(format_local_datetime_input(ms, offset));
                }
                let mut form = Form::new(kind.fields(), &source, w, cx);
                form.utc_offset = offset;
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
                .gap(px(space::SM))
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

    fn job_schedule_controls(&self, cx: &Context<Self>) -> Div {
        let form = &self.settings;
        let offset = form.utc_offset;
        let read = |key: &'static str| -> String {
            form.inputs
                .get(key)
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default()
        };
        let kind = {
            let value = text(&form.draft["schedule_kind"]);
            if value.is_empty() {
                text(&form.original["schedule_kind"])
            } else {
                value
            }
        };
        let interval = read("interval_minutes").trim().parse::<i64>().ok();
        let hour = read("daily_hour").trim().parse::<u8>().ok();
        let minute = read("daily_minute").trim().parse::<u8>().ok();
        let run_raw = read("run_at_local");
        let run_at_ms = parse_local_datetime_ms(&run_raw, offset).ok();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let preview = schedule_preview(&kind, interval, hour, minute, run_at_ms, now_ms, offset);
        let default_once = format_local_datetime_input(now_ms + 60 * 60_000, offset);

        let time_presets = row().gap(px(space::XS)).flex_wrap().children(
            [
                ("09:00", "9", "0"),
                ("12:00", "12", "0"),
                ("18:00", "18", "0"),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (label, hour, minute))| {
                control(("schedule-time", i), label, false, cx).on_click(cx.listener(
                    move |v, _, window, cx| {
                        v.settings.draft["schedule_kind"] = json!("daily");
                        if let Some(input) = v.settings.inputs.get("daily_hour") {
                            input.update(cx, |state, cx| state.set_value(hour, window, cx));
                        }
                        if let Some(input) = v.settings.inputs.get("daily_minute") {
                            input.update(cx, |state, cx| state.set_value(minute, window, cx));
                        }
                        cx.notify();
                    },
                ))
            }),
        );
        let once_presets = row()
            .gap(px(space::XS))
            .flex_wrap()
            .child(
                control(("schedule-once", 0usize), "In 1 hour", false, cx).on_click({
                    let default_once = default_once.clone();
                    cx.listener(move |v, _, window, cx| {
                        v.settings.draft["schedule_kind"] = json!("once");
                        if let Some(input) = v.settings.inputs.get("run_at_local") {
                            input.update(cx, |state, cx| {
                                state.set_value(default_once.clone(), window, cx)
                            });
                        }
                        cx.notify();
                    })
                }),
            )
            .child(
                control(("schedule-once", 1usize), "Tomorrow 09:00", false, cx).on_click({
                    let tomorrow = {
                        let local_now =
                            chrono::Utc::now().timestamp_millis() + i64::from(offset) * 60_000;
                        let day_ms = 24 * 60 * 60_000;
                        let tomorrow_ms =
                            local_now.div_euclid(day_ms) * day_ms + day_ms + 9 * 60 * 60_000;
                        format_local_datetime_input(
                            tomorrow_ms - i64::from(offset) * 60_000,
                            offset,
                        )
                    };
                    cx.listener(move |v, _, window, cx| {
                        v.settings.draft["schedule_kind"] = json!("once");
                        if let Some(input) = v.settings.inputs.get("run_at_local") {
                            input.update(cx, |state, cx| {
                                state.set_value(tomorrow.clone(), window, cx)
                            });
                        }
                        cx.notify();
                    })
                }),
            );
        let existing_next = form.original["next_run_at_local"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        settings_card(cx)
            .child(card_heading("Schedule"))
            .child(caption("Cadence presets", cx))
            .child(
                row()
                    .gap(px(space::XS))
                    .flex_wrap()
                    .child(self.self_preset(
                        "Every 15m",
                        "interval",
                        Some("15"),
                        None,
                        None,
                        false,
                        cx,
                        ("schedule-preset", 0usize),
                    ))
                    .child(self.self_preset(
                        "Hourly",
                        "interval",
                        Some("60"),
                        None,
                        None,
                        false,
                        cx,
                        ("schedule-preset", 1usize),
                    ))
                    .child(self.self_preset(
                        "Every 4h",
                        "interval",
                        Some("240"),
                        None,
                        None,
                        false,
                        cx,
                        ("schedule-preset", 2usize),
                    ))
                    .child(self.self_preset(
                        "Every 12h",
                        "interval",
                        Some("720"),
                        None,
                        None,
                        false,
                        cx,
                        ("schedule-preset", 3usize),
                    ))
                    .child(self.self_preset(
                        "Daily 9:00",
                        "daily",
                        None,
                        Some("9"),
                        Some("0"),
                        false,
                        cx,
                        ("schedule-preset", 4usize),
                    ))
                    .child(self.self_preset(
                        "Once",
                        "once",
                        None,
                        None,
                        None,
                        true,
                        cx,
                        ("schedule-preset", 5usize),
                    )),
            )
            .when(kind == "daily", |d| {
                d.child(caption("Daily time presets", cx))
                    .child(time_presets)
            })
            .when(kind == "once", |d| {
                d.child(caption("One-time presets", cx)).child(once_presets)
            })
            .child(match preview {
                Ok(summary) => caption(summary, cx),
                Err(error) => caption(error.to_string(), cx).text_color(cx.theme().danger),
            })
            .when_some(existing_next, |d, next| {
                d.child(caption(format!("Currently scheduled for {next}"), cx))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn self_preset(
        &self,
        label: &'static str,
        kind: &'static str,
        interval: Option<&'static str>,
        hour: Option<&'static str>,
        minute: Option<&'static str>,
        once: bool,
        cx: &Context<Self>,
        id: (&'static str, usize),
    ) -> Button {
        let offset = self.settings.utc_offset;
        let default_once = format_local_datetime_input(
            chrono::Utc::now().timestamp_millis() + 60 * 60_000,
            offset,
        );
        control(id, label, false, cx).on_click(cx.listener(move |v, _, window, cx| {
            v.settings.draft["schedule_kind"] = json!(kind);
            if let Some(input) = v.settings.inputs.get("interval_minutes") {
                input.update(cx, |state, cx| {
                    state.set_value(interval.unwrap_or_default(), window, cx)
                });
            }
            if let Some(input) = v.settings.inputs.get("daily_hour") {
                input.update(cx, |state, cx| {
                    state.set_value(hour.unwrap_or_default(), window, cx)
                });
            }
            if let Some(input) = v.settings.inputs.get("daily_minute") {
                input.update(cx, |state, cx| {
                    state.set_value(minute.unwrap_or_default(), window, cx)
                });
            }
            if once
                && let Some(input) = v.settings.inputs.get("run_at_local")
                && input.read(cx).value().trim().is_empty()
            {
                input.update(cx, |state, cx| {
                    state.set_value(default_once.clone(), window, cx)
                });
            }
            cx.notify();
        }))
    }

    fn automation_time_window_card(&self, cx: &Context<Self>) -> Div {
        let form = &self.settings;
        let start_value = form
            .inputs
            .get("window_start_hour")
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let end_value = form
            .inputs
            .get("window_end_hour")
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let enabled = !start_value.trim().is_empty() || !end_value.trim().is_empty();
        let offset = offset_label(schedule_offset(&self.panel));
        settings_card(cx)
            .child(card_heading("When to run"))
            .child(caption(
                format!("Scheduled times use {offset} on this host."),
                cx,
            ))
            .child(
                crate::ember::toggle("automation-window-enabled")
                    .label("Only run during a time window")
                    .checked(enabled)
                    .disabled(self.busy)
                    .on_change(cx.listener(|v, on, window, cx| {
                        let on = *on;
                        if let Some(input) = v.settings.inputs.get("window_start_hour") {
                            input.update(cx, |state, cx| {
                                state.set_value(if on { "22" } else { "" }, window, cx)
                            });
                        }
                        if let Some(input) = v.settings.inputs.get("window_end_hour") {
                            input.update(cx, |state, cx| {
                                state.set_value(if on { "7" } else { "" }, window, cx)
                            });
                        }
                        cx.notify();
                    })),
            )
            .when(enabled, |d| {
                let mut row_div = row().gap(px(space::MD)).flex_wrap();
                if let (Some(start), Some(end)) = (
                    form.inputs.get("window_start_hour"),
                    form.inputs.get("window_end_hour"),
                ) {
                    row_div = row_div
                        .child(
                            column().gap(px(space::XS))
                                .child(caption("Start hour (0–23)", cx))
                                .child(div().w(px(120.)).child(crate::ember::field(start, cx).small())),
                        )
                        .child(
                            column().gap(px(space::XS))
                                .child(caption("End hour (0–23)", cx))
                                .child(div().w(px(120.)).child(crate::ember::field(end, cx).small())),
                        );
                }
                d.child(row_div).child(caption(
                    "Outside this window automatic runs are deferred using the host time zone above.",
                    cx,
                ))
            })
    }

    fn automation_resource_limits_card(&self, cx: &Context<Self>) -> Div {
        let form = &self.settings;
        let row_for = |label: &'static str,
                       unit: &'static str,
                       key: &'static str,
                       presets: Vec<(&'static str, i64)>,
                       allow_clear: bool,
                       cx: &Context<Self>| {
            let Some(input) = form.inputs.get(key) else {
                return column();
            };
            let raw = input.read(cx).value().trim().to_owned();
            let current = raw.parse::<i64>().ok();
            let human = if unit == "GiB" || unit == "MiB" {
                current
                    .map(mib_to_gib_label)
                    .unwrap_or_else(|| "Not limited".into())
            } else {
                current
                    .map(|value| format!("{value}%"))
                    .unwrap_or_else(|| "Not limited".into())
            };
            let mut presets_row = row().gap(px(space::XS)).flex_wrap();
            for (j, (preset_label, preset_value)) in presets.into_iter().enumerate() {
                presets_row = presets_row.child(
                    control((key, j), preset_label, current == Some(preset_value), cx).on_click(
                        cx.listener(move |v, _, window, cx| {
                            if let Some(input) = v.settings.inputs.get(key) {
                                input.update(cx, |state, cx| {
                                    state.set_value(preset_value.to_string(), window, cx)
                                });
                            }
                            cx.notify();
                        }),
                    ),
                );
            }
            if allow_clear {
                presets_row = presets_row.child(
                    control((key, 99usize), "No limit", current.is_none(), cx).on_click(
                        cx.listener(move |v, _, window, cx| {
                            if let Some(input) = v.settings.inputs.get(key) {
                                input.update(cx, |state, cx| state.set_value("", window, cx));
                            }
                            cx.notify();
                        }),
                    ),
                );
            }
            column()
                .gap(px(space::XS))
                .child(
                    row()
                        .gap(px(space::SM))
                        .flex_wrap()
                        .items_center()
                        .child(div().font_weight(FontWeight::MEDIUM).child(label))
                        .child(caption(format!("Current: {human}"), cx)),
                )
                .child(presets_row)
                .child(
                    row()
                        .gap(px(space::SM))
                        .items_center()
                        .child(
                            div()
                                .w(px(160.))
                                .child(crate::ember::field(input, cx).small()),
                        )
                        .child(caption(format!("Or type a value in {unit}"), cx)),
                )
        };
        let min_mem_presets: Vec<(&'static str, i64)> = vec![
            ("1 GiB", gib_to_mib(1.0)),
            ("2 GiB", gib_to_mib(2.0)),
            ("4 GiB", gib_to_mib(4.0)),
            ("8 GiB", gib_to_mib(8.0)),
        ];
        let max_model_presets: Vec<(&'static str, i64)> = vec![
            ("4 GiB", gib_to_mib(4.0)),
            ("8 GiB", gib_to_mib(8.0)),
            ("16 GiB", gib_to_mib(16.0)),
            ("32 GiB", gib_to_mib(32.0)),
        ];
        settings_card(cx)
            .child(card_heading("Resource limits"))
            .child(caption(
                "Background work waits while the host is past any of these limits.",
                cx,
            ))
            .child(row_for(
                "Minimum free memory",
                "MiB",
                "min_free_memory_mb",
                min_mem_presets,
                true,
                cx,
            ))
            .child(row_for(
                "Maximum model size",
                "MiB",
                "max_background_memory_mb",
                max_model_presets,
                true,
                cx,
            ))
            .child(row_for(
                "Maximum CPU load",
                "%",
                "max_cpu_load_percent",
                vec![("25%", 25), ("50%", 50), ("75%", 75), ("90%", 90)],
                true,
                cx,
            ))
    }

    fn refresh_automations_panel(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.settings.dirty(Automations, cx) {
            self.notice = "Save or revert changes before refreshing Automations.".into();
            cx.notify();
            return;
        }
        self.start(Job::Work(Command::Visit(Page::Preferences(Automations))));
    }

    fn load_more_automation_activity(&mut self, cx: &mut Context<Self>) {
        if self.automation_activity_loading {
            return;
        }
        let Some(client) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let host = client.generation;
        let offset = entries(&self.panel["activity"]).len();
        self.automation_activity_loading = true;
        let handle = self.runtime.spawn(async move {
            let value = crate::workspace::get(
                &client,
                &format!("/api/v1/automations/activity?limit=50&offset={offset}"),
            )
            .await?;
            let data = value["data"].as_array().cloned().unwrap_or_default();
            let total = value["total"].as_i64().unwrap_or_default();
            Ok::<(Vec<Value>, i64), anyhow::Error>((data, total))
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |view, cx| {
                if view.connection_generation != host {
                    return;
                }
                view.automation_activity_loading = false;
                match result {
                    Ok((data, total)) => {
                        if let Some(existing) = view.panel["activity"].as_array_mut() {
                            existing.extend(data);
                        }
                        view.panel["activity_total"] = json!(total);
                        view.panel["activity_offset"] =
                            json!(entries(&view.panel["activity"]).len());
                    }
                    Err(error) => view.notice = format!("Could not load activity: {error:#}"),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn automations_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let form = &self.settings;
        let data = &self.panel;
        if let Some(record) = form.record {
            let create = form.original["id"].is_null();
            let fields = record.fields();
            let owning_zot = form.original["agent_id"].as_str().and_then(|id| {
                entries(&data["agents"])
                    .iter()
                    .find(|agent| agent["id"] == id)
                    .map(|agent| text(&agent["name"]))
            });
            let context = match record {
                Record::Job => format!(
                    "{} · Owning Zot: {}",
                    if create {
                        "Create a scheduled task"
                    } else {
                        "Edit scheduled task"
                    },
                    owning_zot.unwrap_or_else(|| "Standalone".into())
                ),
                Record::Goal => format!(
                    "{} · Owning Zot: {}",
                    if create {
                        "Create a goal for this Zot"
                    } else {
                        "Edit goal"
                    },
                    owning_zot.unwrap_or_else(|| "Unknown Zot".into())
                ),
                Record::Zot => {
                    if create {
                        "Create a named persistent Zot".to_owned()
                    } else {
                        "Edit persistent Zot identity and instructions".to_owned()
                    }
                }
                Record::Steer => "Send a steering note for the next review".to_owned(),
                Record::Access => "Default access and quota policy for members".to_owned(),
                Record::Dream => "Choose how dreaming runs and customize its prompt".to_owned(),
            };
            let cancel_tab = form.tab;
            let mut editor = column().gap(px(space::MD)).w_full().child(
                settings_card(cx)
                    .child(
                        row()
                            .justify_between()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(card_heading(record.title(create)))
                            .child(
                                control("close-automation-editor", "Cancel", false, cx).on_click(
                                    cx.listener(move |v, _, window, cx| {
                                        v.settings = Form::open(Automations, &v.panel, window, cx);
                                        v.settings.tab = cancel_tab;
                                        v.notice.clear();
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(caption(context, cx)),
            );
            editor = editor.child(settings_card(cx).child(self.settings_fields(fields, cx)));
            if matches!(record, Record::Job) {
                editor = editor.child(self.job_schedule_controls(cx));
            }
            if matches!(record, Record::Dream) {
                editor = editor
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
            return body.child(editor);
        }
        let fields = schema::fields(Automations);
        let patch = form.patch(fields, cx);
        let dirty = !matches!(&patch, Ok(p) if *p == json!({}));
        let mut tabs = crate::ember::group(cx).flex_wrap();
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
                usage["active_runs"].as_u64().unwrap_or(0),
                usage["runs_today"].as_u64().unwrap_or(0),
                usage["tokens_today"].as_u64().unwrap_or(0)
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
        if let Some(gpu) = resources["gpu_busy_percent"].as_u64() {
            resource_parts.push(format!("GPU: {gpu}%"));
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
                    .gap(px(space::SM))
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
                let actions = if !enabled || stopped {
                    let (fallback_timezone, fallback_offset) = crate::zots::local_timezone();
                    let timezone = data["system_timezone"]
                        .as_str()
                        .filter(|zone| !zone.is_empty())
                        .map(str::to_owned)
                        .unwrap_or(fallback_timezone);
                    let offset = data["system_utc_offset_minutes"]
                        .as_i64()
                        .unwrap_or(fallback_offset);
                    row().gap(px(space::SM)).child(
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
                        .gap(px(space::SM))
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
                body = body.child(
                    settings_card(cx).child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(card_heading("Background work"))
                            .child(crate::ember::badge(status, status_tone, cx))
                            .child(div().flex_1())
                            .child(actions),
                    ),
                );
                if data["admin_access"]["defaults"].is_object() {
                    let mut members = settings_card(cx).child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .child(card_heading("Member access and quotas"))
                            .child(div().flex_1())
                            .child(self.automation_editor(
                                "access",
                                "Member defaults…",
                                Record::Access,
                                data["admin_access"]["defaults"].clone(),
                                cx,
                            )),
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
                        let user_id = text(&member["user_id"]);
                        let max_additional = effective["max_additional_agents"]
                            .as_i64()
                            .unwrap_or_default();
                        let max_path = format!("access/users/{user_id}");
                        let max_policy = policy.clone();
                        let make_max_change = |delta: i64, path: String, policy: Value| {
                            let new_max = (max_additional + delta).clamp(0, 100);
                            let patch = json!({
                                "persistent_agent_allowed": policy["persistent_agent_allowed"],
                                "additional_agents_allowed": policy["additional_agents_allowed"],
                                "max_additional_agents": new_max
                            });
                            Change::Automation(Method::PUT, path, patch)
                        };
                        let minus_change =
                            make_max_change(-1, max_path.clone(), max_policy.clone());
                        let plus_change = make_max_change(1, max_path.clone(), max_policy.clone());
                        let mut access_row = column().gap(px(space::XS)).child(
                            row()
                                .gap(px(space::SM))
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
                                .child(caption(stats, cx))
                                .when(!is_admin, |r| {
                                    r.child(
                                        control(("member-max-minus", i), "−", false, cx)
                                            .accessibility_label(format!(
                                                "Decrease maximum additional Zots for {}",
                                                text(&member["user_name"])
                                            ))
                                            .disabled(self.busy || dirty || max_additional <= 0)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.start(Job::Work(Command::Configure(
                                                    minus_change.clone(),
                                                )));
                                                cx.notify();
                                            })),
                                    )
                                    .child(caption(
                                        format!("Max additional Zots: {max_additional}"),
                                        cx,
                                    ))
                                    .child(
                                        control(("member-max-plus", i), "+", false, cx)
                                            .accessibility_label(format!(
                                                "Increase maximum additional Zots for {}",
                                                text(&member["user_name"])
                                            ))
                                            .disabled(self.busy || dirty || max_additional >= 100)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.start(Job::Work(Command::Configure(
                                                    plus_change.clone(),
                                                )));
                                                cx.notify();
                                            })),
                                    )
                                }),
                        );
                        if !is_admin {
                            let extra_path = path.clone();
                            let extra_policy = policy.clone();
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
                            let extra_toggle = crate::ember::toggle(("zot-extra-access", i))
                                .checked(effective["additional_agents_allowed"] == true)
                                .label(format!(
                                    "Allow {} to create additional Zots",
                                    text(&member["user_name"])
                                ))
                                .disabled(
                                    self.busy
                                        || dirty
                                        || effective["persistent_agent_allowed"] != true,
                                )
                                .on_change(cx.listener(move |v, on, _, cx| {
                                    let patch = json!({
                                        "persistent_agent_allowed": extra_policy["persistent_agent_allowed"],
                                        "additional_agents_allowed": *on,
                                        "max_additional_agents": extra_policy["max_additional_agents"]
                                    });
                                    let change =
                                        Change::Automation(Method::PUT, extra_path.clone(), patch);
                                    v.start(Job::Work(Command::Configure(change)));
                                    cx.notify()
                                }));
                            access_row = access_row.child(toggle).child(extra_toggle);
                        }
                        members = members.child(
                            access_row
                                .pt_2()
                                .border_t_1()
                                .border_color(cx.theme().border),
                        );
                    }
                    body = body.child(members);
                }
                let custom_keys = [
                    "window_start_hour",
                    "window_end_hour",
                    "min_free_memory_mb",
                    "max_background_memory_mb",
                    "max_cpu_load_percent",
                ];
                let generic_fields: Vec<Field> = fields
                    .iter()
                    .copied()
                    .filter(|field| match field {
                        // While background work is off, the card above turns it on.
                        Field::Flag("enabled", _) => enabled,
                        Field::Input(key, ..) if custom_keys.contains(key) => false,
                        Field::Model(key, ..) if *key == "dream_model" => false,
                        Field::Heading("Resource limits") | Field::Heading("When to run") => false,
                        _ => true,
                    })
                    .collect();
                body.child(
                    settings_card(cx)
                        .child(card_heading("Limits for every background run"))
                        .child(self.settings_fields(&generic_fields, cx)),
                )
                .child(self.automation_time_window_card(cx))
                .child(self.automation_resource_limits_card(cx))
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
                        .gap(px(space::SM))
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
                        .child(card_heading(format!("{} · {status}", text(&zot["name"]))))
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
                                    .gap(px(space::SM))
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
                                    "{}{}",
                                    if cadence == 0 {
                                        "Manual review".to_owned()
                                    } else {
                                        format!(
                                            "Review every {}",
                                            crate::zots::format_cadence(cadence)
                                        )
                                    },
                                    goal["progress_summary"]
                                        .as_str()
                                        .filter(|s| !s.is_empty())
                                        .map(|s| format!(" · {s}"))
                                        .unwrap_or_default()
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
                    let owner = job["owner"]["name"]
                        .as_str()
                        .or_else(|| job["owner_id"].as_str())
                        .filter(|owner| !owner.is_empty())
                        .unwrap_or("This user");
                    let zot = job["agent_name"]
                        .as_str()
                        .or_else(|| job["zot"]["name"].as_str())
                        .filter(|name| !name.is_empty())
                        .or_else(|| {
                            job["agent_id"].as_str().and_then(|aid| {
                                entries(&data["agents"])
                                    .iter()
                                    .find(|a| a["id"].as_str() == Some(aid))
                                    .and_then(|a| a["name"].as_str())
                            })
                        })
                        .unwrap_or("Standalone");
                    let effective_model = job["effective_model"]
                        .as_str()
                        .or_else(|| job["model"].as_str())
                        .filter(|model| !model.is_empty())
                        .map(crate::ember::model_name)
                        .unwrap_or_else(|| "Host default chat model".into());
                    let tool_count = job["tool_count"].as_u64().unwrap_or_else(|| {
                        let effective = entries(&job["effective_tools"]);
                        if !effective.is_empty() {
                            effective.len() as u64
                        } else {
                            entries(&job["allowed_tools"]).len() as u64
                        }
                    });
                    let next_run = job["next_run_at_local"]
                        .as_str()
                        .filter(|next| !next.is_empty())
                        .map(str::to_owned)
                        .or_else(|| {
                            job["next_run_at_ms"]
                                .as_i64()
                                .filter(|ms| *ms > 0)
                                .map(crate::foundation::format_datetime_millis)
                        });
                    let mut job_card = settings_card(cx)
                        .gap(px(space::SM))
                        .child(
                            row()
                                .gap(px(space::SM))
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
                        .child(caption(
                            format!(
                                "Owner: {owner} · Zot: {zot} · Model: {effective_model} · {tool_count} {}",
                                if tool_count == 1 { "tool" } else { "tools" }
                            ),
                            cx,
                        ))
                        .when_some(next_run, |card, next| {
                            card.child(caption(format!("Next run: {next}"), cx))
                        })
                        .child(self.automation_row(i, job, true, cx));
                    if let Some(result) = job["last_result"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        job_card = job_card.child(caption(format!("Last result: {result}"), cx));
                    }
                    if let Some(reason) = job["defer_reason"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        job_card = job_card.child(
                            caption(format!("Deferred: {reason}"), cx)
                                .text_color(cx.theme().warning),
                        );
                    }
                    body = body.child(job_card);
                }
                body
            }
            3 => {
                body = body
                    .child(card_heading("Dreaming"))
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
                if let Some(last) = data["dream_last_success_ms"].as_i64() {
                    body = body.child(caption(
                        format!(
                            "Last consolidated {}",
                            crate::ember::format_datetime_millis(last)
                        ),
                        cx,
                    ));
                } else {
                    body = body.child(caption("Last consolidated: never", cx));
                }
                if let Some(last) = data["dream_last_attempt_ms"].as_i64() {
                    body = body.child(caption(
                        format!(
                            "Last attempt {}",
                            crate::ember::format_datetime_millis(last)
                        ),
                        cx,
                    ));
                } else {
                    body = body.child(caption("Last attempt: never", cx));
                }
                body = body.child(
                    settings_card(cx)
                        .child(self.model_setting("dream_model", "Dreaming model", cx))
                        .child(caption(
                            "Dreaming uses the configured model, or the host default chat model when Automatic.",
                            cx,
                        )),
                );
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
                        .gap(px(space::SM))
                        .p_3()
                        .rounded(px(radius::GROUP))
                        .bg(cx.theme().warning.opacity(0.10))
                        .border_1()
                        .border_color(cx.theme().warning.opacity(0.32))
                        .child(
                            row()
                                .gap(px(space::SM))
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
                            .gap(px(space::SM))
                            .child(
                                action(
                                    "approve-dream",
                                    "Approve & dream",
                                    run("dream/approve"),
                                    cx,
                                )
                                .disabled(self.busy)
                                .map(|b| crate::ember::accent_tint(b, cx)),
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
                    let created = dream["created_count"].as_u64().unwrap_or_else(|| {
                        changes
                            .iter()
                            .filter(|change| change["action"] == "created")
                            .count() as u64
                    });
                    let updated = dream["updated_count"].as_u64().unwrap_or_else(|| {
                        changes
                            .iter()
                            .filter(|change| change["action"] == "updated")
                            .count() as u64
                    });
                    let deleted = dream["deleted_count"].as_u64().unwrap_or_else(|| {
                        changes
                            .iter()
                            .filter(|change| change["action"] == "deleted")
                            .count() as u64
                    });
                    let when = if let Some(local) = dream["local_created_at"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        local.to_owned()
                    } else if let Some(ms) = dream["created_at_ms"].as_i64().filter(|ms| *ms > 0) {
                        crate::ember::format_datetime_millis(ms)
                    } else {
                        crate::ember::humanize_timestamp(&text(&dream["created_at"]))
                    };
                    let model = dream["model"]
                        .as_str()
                        .filter(|model| !model.is_empty())
                        .map(crate::ember::model_name);
                    body = body.child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .pt_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(caption(when, cx))
                            .child(crate::ember::badge(
                                crate::zots::goal_status_label(&status),
                                crate::zots::goal_status_tone(&status),
                                cx,
                            ))
                            .when_some(model, |r, model| r.child(caption(model, cx)))
                            .child(caption(
                                format!("{created} added · {updated} updated · {deleted} removed"),
                                cx,
                            )),
                    );
                    if let Some(reverted) = dream["reverted_at_ms"].as_i64().filter(|ms| *ms > 0) {
                        body = body.child(caption(
                            format!(
                                "Reverted {}",
                                crate::ember::format_datetime_millis(reverted)
                            ),
                            cx,
                        ));
                    }
                    if changes.is_empty() {
                        body = body.child(caption(
                            dream["summary"]
                                .as_str()
                                .filter(|summary| !summary.is_empty())
                                .unwrap_or("No memory changes."),
                            cx,
                        ));
                    }
                    for change in changes {
                        body = body.child(
                            row()
                                .gap(px(space::SM))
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
                let total = data["activity_total"]
                    .as_u64()
                    .unwrap_or(activity.len() as u64)
                    .max(activity.len() as u64);
                body = body.child(
                    row()
                        .justify_between()
                        .gap(px(space::SM))
                        .flex_wrap()
                        .child(card_heading("Recent Activity"))
                        .child(
                            row()
                                .gap(px(space::SM))
                                .flex_wrap()
                                .child(caption(
                                    format!("{} of {total} entries", activity.len()),
                                    cx,
                                ))
                                .child(
                                    control("refresh-automation-activity", "Refresh", false, cx)
                                        .disabled(self.busy || self.automation_activity_loading)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.refresh_automations_panel(cx);
                                        })),
                                ),
                        ),
                );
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
                    let when = if let Some(ms) = item["created_at_ms"].as_i64().filter(|ms| *ms > 0)
                    {
                        crate::ember::format_datetime_millis(ms)
                    } else {
                        crate::ember::humanize_timestamp(&text(&item["created_at"]))
                    };
                    body = body.child(
                        row()
                            .gap(px(space::SM))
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
                            .child(caption(when, cx))
                            .when(!meta.is_empty(), |r| r.child(caption(meta.join(" · "), cx))),
                    );
                    let summary = item["summary_text"]
                        .as_str()
                        .or_else(|| item["summary"].as_str())
                        .unwrap_or_default();
                    if !summary.is_empty() {
                        body = body.child(caption(summary.to_owned(), cx));
                    }
                    if let Some(detail) =
                        item["detail"].as_str().filter(|detail| !detail.is_empty())
                    {
                        let escaped = detail
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;");
                        let copy_key = format!("copy-automation-activity-{}", text(&item["id"]));
                        body = body.child(
                            card(cx, radius::GROUP)
                                .p(px(space::SM))
                                .gap(px(space::SM))
                                .child(
                                    row()
                                        .justify_between()
                                        .gap(px(space::SM))
                                        .child(caption("Result", cx))
                                        .child(crate::ember::copy_button(
                                            ("copy-automation-activity", i),
                                            copy_key.clone(),
                                            "Copy result",
                                            detail.to_owned(),
                                            self.copy_feedback_is_copied(&copy_key),
                                            cx,
                                        )),
                                )
                                .child(
                                    div()
                                        .id(("automation-activity-detail", i))
                                        .max_h(px(240.))
                                        .overflow_y_scroll()
                                        .child(
                                            gpui_kit::component::text::TextView::html(
                                                ("automation-activity-text", i),
                                                format!("<pre>{escaped}</pre>"),
                                            )
                                            .selectable(true)
                                            .text_size(px(type_scale::LABEL)),
                                        ),
                                ),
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
                if activity.len() < total as usize || self.automation_activity_loading {
                    body = body.child(
                        row()
                            .gap(px(space::SM))
                            .pt_2()
                            .when(self.automation_activity_loading, |r| {
                                r.child(crate::ember::spinner(cx))
                            })
                            .child(
                                control(
                                    "load-more-automation-activity",
                                    if self.automation_activity_loading {
                                        "Loading activity…"
                                    } else {
                                        "Load more activity"
                                    },
                                    false,
                                    cx,
                                )
                                .disabled(self.automation_activity_loading)
                                .on_click(cx.listener(
                                    |v, _, _, cx| {
                                        v.load_more_automation_activity(cx);
                                    },
                                )),
                            ),
                    );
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
            .gap(px(space::SM))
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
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

    #[test]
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

    #[test]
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

    #[test]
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

    #[test]
    fn once_cadence_requires_a_future_local_time_and_clears_repeating_fields() -> Result<()> {
        let offset = -420;
        let future_ms = chrono::Utc::now().timestamp_millis() + 2 * 60 * 60_000;
        let future_local = super::format_local_datetime_input(future_ms, offset);
        let expected_ms = future_ms - future_ms.rem_euclid(60_000);
        assert_eq!(
            super::parse_local_datetime_ms(&future_local, offset)?,
            expected_ms
        );

        let mut patch = json!({"schedule_kind":"once","run_at_local":future_local});
        super::normalize_job_patch(&mut patch, &json!({}), offset)?;
        assert_eq!(patch["run_at_ms"], expected_ms);
        assert!(patch.get("run_at_local").is_none());

        let past_local = super::format_local_datetime_input(
            chrono::Utc::now().timestamp_millis() - 60_000,
            offset,
        );
        let mut past = json!({"schedule_kind":"once","run_at_local":past_local});
        assert!(super::normalize_job_patch(&mut past, &json!({}), offset).is_err());

        let future = chrono::Utc::now().timestamp_millis() + 3_600_000;
        let Some(Change::Automation(Method::POST, path, body)) = Record::Job.command(
            &schedule_defaults(),
            json!({
                "name":"One shot",
                "prompt":"Run once",
                "schedule_kind":"once",
                "run_at_ms":future
            }),
        )?
        else {
            panic!("Expected one-time task create");
        };
        assert_eq!(path, "jobs");
        assert_eq!(body["schedule_kind"], "once");
        assert_eq!(body["run_at_ms"], future);
        assert!(body["interval_minutes"].is_null());
        assert!(body["daily_hour"].is_null());

        let Some(Change::Automation(Method::PATCH, _, body)) = Record::Job.command(
            &json!({
                "id":"job","kind":"agent_prompt","prompt":"Run once",
                "schedule_kind":"daily","daily_hour":9,"daily_minute":0,
                "enabled":true,"allowed_tools":[]
            }),
            json!({"schedule_kind":"once","run_at_ms":future}),
        )?
        else {
            panic!("Expected one-time task update");
        };
        assert!(body["interval_minutes"].is_null());
        assert!(body["daily_hour"].is_null());
        assert_eq!(body["run_at_ms"], future);

        assert!(
            Record::Job
                .command(
                    &schedule_defaults(),
                    json!({
                        "name":"Missing time","prompt":"Run once","schedule_kind":"once"
                    })
                )
                .is_err()
        );
        assert!(
            Record::Job
                .command(
                    &schedule_defaults(),
                    json!({
                        "name":"Past","prompt":"Run once","schedule_kind":"once","run_at_ms":1
                    })
                )
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn resource_limits_and_interval_previews_use_the_expected_units() {
        assert_eq!(super::gib_to_mib(1.0), 1024);
        assert_eq!(super::gib_to_mib(2.5), 2560);
        let next = schedule_preview("interval", Some(60), None, None, None, 0, 0).unwrap();
        assert_eq!(next, "Every hour · Next run 1970-01-01 01:00 (UTC+00:00)");
    }

    #[test]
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

    #[test]
    fn schedule_previews_use_the_saved_offset_and_skip_invalid_values() {
        let offset = schedule_offset(
            &json!({"system_utc_offset_minutes":0,"settings":{"utc_offset_minutes":-210}}),
        );
        assert_eq!(offset, -210);
        let next = schedule_preview("daily", None, Some(20), Some(30), None, 0, offset).unwrap();
        assert_eq!(
            next,
            "Daily at 20:30 · Next run 1970-01-01 20:30 (UTC-03:30)"
        );
        assert_eq!(
            schedule_preview("once", None, None, None, Some(60_000), 0, 345).unwrap(),
            "Once at 1970-01-01 05:46 (UTC+05:45)"
        );
        for interval in [None, Some(0), Some(i64::MAX)] {
            assert!(schedule_preview("interval", interval, None, None, None, 0, 0).is_err());
        }
        assert!(schedule_preview("daily", None, Some(25), Some(61), None, 0, 0).is_err());
        assert!(
            normalize_job_patch(
                &mut json!({"run_at_local":null}),
                &json!({"schedule_kind":"once","run_at_ms":i64::MAX}),
                0
            )
            .is_err()
        );
    }

    #[cfg(not(sparkle))]
    #[gpui_kit::test]
    async fn schedule_hidden_fields_cannot_prevent_saving_a_valid_daily_job(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::interactions::in_workspace(cx, |view, _, w, cx| {
            view.update(cx, |_, cx| {
                let source = json!({"id":"one","name":"Daily","prompt":"Run","schedule_kind":"daily","daily_hour":9,"daily_minute":0});
                let mut form = Form::new(Record::Job.fields(),&source,w,cx);
                form.record = Some(Record::Job);
                form.inputs["interval_minutes"].update(cx, |input,cx| input.set_value("not valid",w,cx));
                form.inputs["daily_hour"].update(cx, |input,cx| input.set_value("12",w,cx));
                let Some(Change::Automation(Method::PATCH,_,patch)) = form.command(Automations,cx).unwrap() else { panic!("expected a schedule edit") };
                assert_eq!(patch,json!({"daily_hour":12}));
                form.draft["schedule_kind"]=json!("interval");
                assert!(form.command(Automations,cx).is_err());
            });
        }).await;
    }
}
