use super::*;

pub(super) fn integration(
    section: Section,
    existing: &Value,
    mut draft: Value,
    patch: Value,
) -> Result<Option<Change>> {
    if existing.is_object() && patch == json!({}) {
        return Ok(None);
    }
    draft
        .as_object_mut()
        .unwrap()
        .extend(patch.as_object().unwrap().clone());
    if section == Remote {
        draft["id"] = json!(text(&draft["id"]).to_ascii_lowercase());
        if existing.is_object() && existing["base_url"] != draft["base_url"] {
            ensure!(
                !existing["certificate_sha256"].is_string(),
                "Add a new connection to change a pinned server address."
            );
            ensure!(
                existing["has_api_key"] != true || draft["api_key"].is_string(),
                "Enter a new key or remove the saved key before changing the address."
            );
            // Never let the host reuse credentials on an address change.
            if draft["api_key"].is_null() {
                draft["api_key"] = json!("");
            }
        }
    }
    let keys: &[&str] = if section == Mcp {
        &["id", "name", "command", "args", "enabled"]
    } else {
        &[
            "id",
            "label",
            "base_url",
            "enabled",
            "llama_cpp_compatible",
            "api_key",
        ]
    };
    draft
        .as_object_mut()
        .unwrap()
        .retain(|k, _| keys.contains(&k.as_str()));
    Ok(Some(Change::Integration(
        section,
        existing.is_object().then(|| existing.clone()),
        draft,
    )))
}

impl Desktop {
    fn edit_integration(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        section: Section,
        existing: Value,
        source: Value,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label, false, cx)
            .disabled(self.busy)
            .on_click(cx.listener(move |v, _, w, cx| {
                v.settings = Form::new(schema::fields(section), &source, w, cx);
                v.settings.editing = Some(existing.clone());
                v.notice.clear();
                v.settings.inputs[if existing.is_null() {
                    "id"
                } else if section == Mcp {
                    "name"
                } else {
                    "label"
                }]
                .read(cx)
                .focus_handle(cx)
                .focus(w, cx);
                cx.notify()
            }))
    }

    pub(super) fn integration_panel(
        &self,
        mut body: Stateful<Div>,
        section: Section,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mcp = section == Mcp;
        if let Some(existing) = &self.settings.editing {
            let fields = schema::fields(section);
            return body
                .child(heading(if existing.is_null() {
                    "Add server"
                } else {
                    "Edit server"
                }))
                .child(self.settings_fields(fields, cx));
        }
        let mut actions = row().gap_2().child(self.edit_integration(
            "new-server",
            "Add Server…",
            section,
            Value::Null,
            if mcp {
                json!({"enabled":false,"args":[]})
            } else {
                json!({"enabled":true,"llama_cpp_compatible":false})
            },
            cx,
        ));
        if mcp {
            let preset = json!({
                "id":"blender","name":"Blender bridge","command":"blender-mcp-server",
                "args":[],"enabled":false
            });
            actions = actions.child(self.edit_integration(
                "blender",
                "Blender Bridge…",
                section,
                Value::Null,
                preset,
                cx,
            ));
        }
        body = body
            .child(if mcp {
                "Connect tool servers over standard input and output."
            } else {
                "Add models from an OpenAI-compatible endpoint to this host’s library."
            })
            .child(actions);
        let servers = entries(&self.panel["data"]);
        if servers.is_empty() {
            body = body.child(caption("No servers configured", cx));
        }
        for (i, server) in servers.iter().enumerate() {
            let id = text(&server["id"]);
            let name = text(&server[if mcp { "name" } else { "label" }]);
            let enabled = server["enabled"] == true;
            body = body
                .child(heading(format!(
                    "{name} · {}",
                    if enabled { "Enabled" } else { "Disabled" }
                )))
                .child(caption(
                    if mcp {
                        format!(
                            "{} · {} tools",
                            text(&server["command"]),
                            entries(&server["tools"]).len()
                        )
                    } else {
                        format!(
                            "{} · {}",
                            text(&server["base_url"]),
                            if server["has_api_key"] == true {
                                "Key saved"
                            } else {
                                "No key"
                            }
                        )
                    },
                    cx,
                ));
            for tool in entries(&server["tools"]) {
                body = body.child(caption(
                    format!("{} · {}", text(&tool["title"]), text(&tool["description"])),
                    cx,
                ));
            }
            let buttons = if self.settings.confirm.as_ref() == Some(&id) {
                row()
                    .gap_2()
                    .child(format!("Remove {name}?"))
                    .child(control(("cancel-remove", i), "Cancel", false, cx).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.settings.confirm = None;
                            cx.notify()
                        }),
                    ))
                    .child(
                        action(
                            ("confirm-remove", i),
                            "Remove",
                            Change::Remove(section, id),
                            cx,
                        )
                        .disabled(self.busy),
                    )
            } else {
                row()
                    .gap_2()
                    .child(self.edit_integration(
                        ("edit-server", i),
                        "Edit…",
                        section,
                        server.clone(),
                        server.clone(),
                        cx,
                    ))
                    .child(
                        action(
                            ("probe-server", i),
                            if mcp {
                                "Refresh Tools"
                            } else {
                                "Test Connection"
                            },
                            Change::Probe(section, id.clone()),
                            cx,
                        )
                        .disabled(self.busy || (mcp && !enabled)),
                    )
                    .child(
                        control(("remove-server", i), "Remove…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.settings.confirm = Some(id.clone());
                                cx.notify()
                            })),
                    )
            };
            body = body.child(buttons);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Kind, Remote, display, integration, json};
    #[test]
    fn remote_edits_do_not_transfer_credentials() {
        let server = json!({"id":"lab","label":"Lab","base_url":"https://lab","has_api_key":true,"enabled":true});
        let edit = |patch| integration(Remote, &server, server.clone(), patch);
        assert!(edit(json!({"base_url":"https://other"})).is_err());
        let Some(Change::Integration(_, _, body)) = edit(json!({"enabled":false})).unwrap() else {
            panic!()
        };
        assert!(body.get("api_key").is_none());
        let Some(Change::Integration(_, _, body)) =
            edit(json!({"base_url":"https://other","api_key":""})).unwrap()
        else {
            panic!()
        };
        assert_eq!(body["api_key"], "");
    }
    #[test]
    fn mcp_arguments_round_trip() {
        let args = json!(["a b", "--test", "one'two", ""]);
        assert_eq!(
            Kind::Arguments.parse("Arguments", &display(&args)).unwrap(),
            args
        );
        assert!(Kind::Arguments.parse("Arguments", "'unclosed").is_err());
    }
}
