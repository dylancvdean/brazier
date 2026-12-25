use super::*;

/// What the form saves: only the fields the host accepts, with the name fixed
/// once the skill exists.
pub(super) fn change(existing: &Value, patch: Value) -> Result<Option<Change>> {
    let creating = existing.is_null();
    if !creating && patch == json!({}) {
        return Ok(None);
    }
    let mut body = patch;
    if creating {
        body["id"] = json!(text(&body["id"]).trim());
        for (key, label) in [
            ("description", "Describe when to use the skill."),
            ("instructions", "Write the skill's instructions."),
        ] {
            ensure!(!text(&body[key]).trim().is_empty(), "{label}");
        }
    } else {
        ensure!(
            body["id"].is_null() || body["id"] == existing["id"],
            "A skill can't be renamed. Add a new one instead."
        );
        for (key, label) in [
            ("description", "Describe when to use the skill."),
            ("instructions", "Write the skill's instructions."),
        ] {
            if let Some(value) = body.get(key) {
                ensure!(!text(value).trim().is_empty(), "{label}");
            }
        }
        body["id"] = existing["id"].clone();
    }
    Ok(Some(Change::Integration(
        Skills,
        existing.is_object().then(|| existing.clone()),
        body,
    )))
}

impl Desktop {
    fn edit_skill(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        existing: Value,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label, false, cx)
            .disabled(self.busy)
            .on_click(cx.listener(move |v, _, w, cx| {
                let source = if existing.is_null() {
                    json!({})
                } else {
                    existing.clone()
                };
                v.settings = Form::new(schema::fields(Skills), &source, w, cx);
                v.settings.editing = Some(existing.clone());
                v.notice.clear();
                v.settings.inputs[if existing.is_null() {
                    "id"
                } else {
                    "description"
                }]
                .read(cx)
                .focus_handle(cx)
                .focus(w, cx);
                cx.notify()
            }))
    }

    pub(super) fn skills_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if let Some(existing) = &self.settings.editing {
            let fields = schema::fields(Skills);
            let editable_fields = if existing.is_null() {
                fields
            } else {
                &fields[1..]
            };
            return body.child(
                settings_card(cx)
                    .child(card_heading(if existing.is_null() {
                        "Add skill".to_owned()
                    } else {
                        format!("Edit {}", text(&existing["id"]))
                    }))
                    .when(!existing.is_null(), |card| {
                        card.child(caption(
                            format!(
                                "Skill name: {} (cannot be renamed after creation)",
                                text(&existing["id"])
                            ),
                            cx,
                        ))
                    })
                    .child(self.settings_fields(editable_fields, cx)),
            );
        }
        body = body.child(
            settings_card(cx)
                .child(card_heading("Agent skills"))
                .child(caption(
                    "Instructions the agent loads when a task calls for them, in Light and Heavy mode. It sees only names and descriptions until then.",
                    cx,
                ))
                .child(caption(
                    format!(
                        "Skills in .agents, .claude and .codex folders on {} appear here too. A workspace can add its own in the same folders. New sessions pick up the skill tool; sessions from before this version keep their tool list.",
                        self.host_name()
                    ),
                    cx,
                ))
                .child(row().child(self.edit_skill("new-skill", "Add Skill", Value::Null, cx))),
        );
        let skills = entries(&self.panel["data"]);
        if skills.is_empty() {
            body = body.child(caption("No skills yet", cx));
        }
        for (i, skill) in skills.iter().enumerate() {
            let id = text(&skill["id"]);
            let enabled = skill["enabled"] == true;
            let managed = skill["managed"] == true;
            let toggle = Change::Integration(
                Skills,
                Some(skill.clone()),
                json!({"id": id, "enabled": !enabled}),
            );
            let mut buttons = row().gap(px(space::SM)).flex_wrap();
            if managed {
                buttons =
                    buttons.child(self.edit_skill(("edit-skill", i), "Edit…", skill.clone(), cx));
            }
            buttons = buttons.child(
                action(
                    ("toggle-skill", i),
                    if enabled { "Disable" } else { "Enable" },
                    toggle,
                    cx,
                )
                .disabled(self.busy),
            );
            if managed {
                let id = id.clone();
                buttons = buttons.child(
                    control(("remove-skill", i), "Remove…", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.pending_confirm = Some(crate::ConfirmAction::RemoveIntegration {
                                section: Skills,
                                id: id.clone(),
                                name: id.clone(),
                            });
                            v.confirm_focus.open(true, w, cx);
                            cx.notify();
                        })),
                );
            }
            body = body.child(
                settings_card(cx)
                    .child(card_heading(format!(
                        "{id} · {}",
                        if enabled { "Enabled" } else { "Disabled" }
                    )))
                    .child(caption(text(&skill["description"]), cx))
                    .when(!managed, |card| {
                        card.child(caption(text(&skill["path"]), cx))
                    })
                    .child(buttons),
            );
        }
        body
    }
}
