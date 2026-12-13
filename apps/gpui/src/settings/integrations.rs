use super::*;
use crate::daemon::{Daemon, checked};
use crate::ember::space;
use anyhow::Context as _;
use reqwest::Method;

async fn probe(api: &Daemon, mcp: bool, id: &str) -> Result<Value> {
    let segment = workspace::segment(id)?;
    let path = if mcp {
        format!("/api/v1/mcp/servers/{segment}/refresh")
    } else {
        format!("/api/v1/remote/connections/{segment}/test")
    };
    let response = checked(api.request(Method::POST, &path).json(&json!({}))).await?;
    if mcp {
        api.list("/api/v1/mcp/servers")
            .await?
            .into_iter()
            .find(|server| server["id"] == id)
            .context("Server no longer configured")
    } else {
        Ok(response.json().await?)
    }
}

fn status_text(mcp: bool, result: Option<&Value>) -> String {
    match result {
        None if mcp => "Tool list not checked this session".into(),
        None => "Connection not tested".into(),
        Some(value) if value.is_null() => "Checking…".into(),
        Some(value) if value["reachable"] == false => {
            format!("Unreachable · {}", text(&value["error"]))
        }
        Some(value) if value["error"].is_string() => {
            format!("Check failed · {}", text(&value["error"]))
        }
        Some(value) if mcp => format!("Tools refreshed · {} found", entries(&value["tools"]).len()),
        Some(value) => format!("Reachable · {} models", entries(&value["models"]).len()),
    }
}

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
    fn probe_integration(&mut self, mcp: bool, server: Value, cx: &mut Context<Self>) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let id = text(&server["id"]);
        let key = (self.preference_scope.clone(), mcp, id.clone());
        self.manage
            .integration_status
            .insert(key.clone(), (server.clone(), Value::Null));
        let work = self
            .runtime
            .spawn(async move { probe(&host, mcp, &id).await });
        cx.spawn(async move |this, cx| {
            let result = work
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| r)
                .unwrap_or_else(|error| json!({"error":error.to_string()}));
            let _ = this.update(cx, |v, cx| {
                if key.0 != v.preference_scope {
                    v.manage.integration_status.remove(&key);
                    return;
                }
                let section = if mcp { Mcp } else { Remote };
                let mut server = server;
                let mut refreshed = result.clone();
                refreshed["tools"] = server["tools"].clone();
                if mcp
                    && refreshed == server
                    && result["tools"].is_array()
                    && v.page == Page::Preferences(section)
                    && let Some(rows) = v.panel["data"].as_array_mut()
                    && let Some(current) = rows.iter_mut().find(|entry| **entry == server)
                {
                    current["tools"] = result["tools"].clone();
                    server = current.clone();
                }
                v.manage.integration_status.insert(key, (server, result));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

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
            return body.child(
                section_card(cx)
                    .child(heading(if existing.is_null() {
                        "Add server"
                    } else {
                        "Edit server"
                    }))
                    .child(self.settings_fields(fields, cx)),
            );
        }
        let actions = row()
            .gap(px(space::SM))
            .flex_wrap()
            .child(self.edit_integration(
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
        body = body.child(section_card(cx)
            .child(heading(if mcp { "Tool servers" } else { "OpenAI-compatible servers" }))
            .child(caption(if mcp {
                format!("Add tools over standard input and output. Commands run on {}.", self.host)
            } else {
                "Add models from vLLM, llama-server, or another OpenAI-compatible endpoint to this host’s model library.".to_owned()
            }, cx))
            .child(actions));
        if mcp {
            let preset = json!({
                "id":"blender","name":"Blender bridge","command":"blender-mcp-server",
                "args":[],"enabled":false
            });
            let exists = entries(&self.panel["data"])
                .iter()
                .any(|server| server["id"] == "blender");
            body = body.child(section_card(cx)
                .child(heading("Server recipes"))
                .child(caption("Blender Bridge · control an open Blender scene, edit materials, render and export.", cx))
                .child(caption("Install blender-mcp-server and enable the Blender MCP Bridge add-on before starting the server. The recipe only fills the form.", cx))
                .child(self.edit_integration("blender", if exists { "Already Configured" } else { "Use Blender Recipe…" },
                    section, Value::Null, preset, cx).disabled(self.busy || exists)));
        }
        let servers = entries(&self.panel["data"]);
        if servers.is_empty() {
            body = body.child(caption("No servers configured", cx));
        }
        for (i, server) in servers.iter().enumerate() {
            let id = text(&server["id"]);
            let name = text(&server[if mcp { "name" } else { "label" }]);
            let enabled = server["enabled"] == true;
            let probe_result = self
                .manage
                .integration_status
                .get(&(self.preference_scope.clone(), mcp, id.clone()))
                .filter(|(checked, _)| checked == server)
                .map(|(_, value)| value);
            let probe_running = probe_result.is_some_and(Value::is_null);
            let probe_server = server.clone();
            let toggle = integration(section, server, server.clone(), json!({"enabled":!enabled}))
                .ok()
                .flatten();
            let mut card = section_card(cx)
                .child(heading(format!(
                    "{name} · {}",
                    if enabled { "Enabled" } else { "Disabled" }
                )))
                .child(caption(
                    if mcp {
                        format!(
                            "{} · {} cached tools",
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
                ))
                .child(caption(status_text(mcp, probe_result), cx));
            for tool in entries(&server["tools"]) {
                card = card.child(caption(
                    format!("{} · {}", text(&tool["title"]), text(&tool["description"])),
                    cx,
                ));
            }
            if !mcp
                && let Some(result) = probe_result
                && result["reachable"] == true
            {
                for model in entries(&result["models"]) {
                    card = card.child(caption(text(model), cx));
                }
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
                        control(
                            ("probe-server", i),
                            if mcp {
                                "Refresh Tools"
                            } else {
                                "Test Connection"
                            },
                            false,
                            cx,
                        )
                        .disabled(self.busy || probe_running || (mcp && !enabled))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.probe_integration(mcp, probe_server.clone(), cx)
                        })),
                    )
                    .when_some(toggle, |line, change| {
                        line.child(
                            action(
                                ("toggle-server", i),
                                if enabled { "Disable" } else { "Enable" },
                                change,
                                cx,
                            )
                            .disabled(self.busy || probe_running),
                        )
                    })
                    .child(
                        control(("remove-server", i), "Remove…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.settings.confirm = Some(id.clone());
                                cx.notify()
                            })),
                    )
            };
            body = body.child(card.child(buttons.flex_wrap()));
        }
        if mcp {
            let mut tools = section_card(cx)
                .child(heading("Built-in tools"))
                .child(caption("These tools do not require an MCP server.", cx))
                .child(task(
                    "configure-chat-tools",
                    "Chat Tool Settings",
                    Command::Visit(Page::Tools),
                    cx,
                ));
            for tool in entries(&self.panel["catalog"])
                .iter()
                .filter(|t| t["source"] != "mcp")
            {
                tools = tools.child(caption(
                    format!("{} · {}", text(&tool["title"]), text(&tool["description"])),
                    cx,
                ));
            }
            body = body.child(tools);
        } else {
            body = body.child(task(
                "remote-library",
                "Open Model Library",
                Command::Visit(Page::Models),
                cx,
            ));
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Kind, Remote, display, integration, json, status_text};

    #[test]
    fn connection_status_reports_empty_model_lists_and_per_server_failures() {
        assert_eq!(
            status_text(false, Some(&json!({"reachable":true,"models":[]}))),
            "Reachable · 0 models"
        );
        assert_eq!(
            status_text(false, Some(&json!({"reachable":false,"error":"offline"}))),
            "Unreachable · offline"
        );
        assert_eq!(
            status_text(true, Some(&json!({"tools":[{"name":"example"}]}))),
            "Tools refreshed · 1 found"
        );
    }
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
