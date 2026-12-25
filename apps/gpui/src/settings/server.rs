use super::*;

fn valid_key_name(name: &str) -> bool {
    let len = name.trim().chars().count();
    (1..=80).contains(&len)
}

const NO_KEY_WARNING: &str = "Anyone who can reach this server can call Brazier, including agent and management APIs. Keep this off only on an isolated, trusted network.";

pub(crate) fn curl_snippet(base_url: &str, model: &str, key_required: bool) -> String {
    let model = if model.trim().is_empty() {
        "local-model"
    } else {
        model.trim()
    };
    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let body = json!({
        "model": model,
        "messages": [{"role":"user","content":"Hello"}]
    })
    .to_string()
    .replace('\'', "'\\''");
    let mut lines = vec![
        format!("curl {endpoint} \\"),
        "  -H \"Content-Type: application/json\" \\".to_owned(),
    ];
    if key_required {
        lines.push("  -H \"Authorization: Bearer $BRAZIER_API_KEY\" \\".to_owned());
    }
    lines.push(format!("  -d '{body}'"));
    lines.join("\n")
}

fn server_url(
    localhost: bool,
    port: u16,
    lan: Option<&str>,
    certified: &[Value],
) -> Option<String> {
    if localhost {
        Some(format!("http://127.0.0.1:{port}/v1"))
    } else {
        let addresses = certified
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|address| address.parse::<std::net::IpAddr>().ok());
        let preferred = lan.and_then(|ip| ip.parse().ok());
        let ip = addresses
            .clone()
            .find(|&ip| Some(ip) == preferred)
            .or_else(|| addresses.into_iter().next())?;
        Some(format!(
            "https://{}/v1",
            std::net::SocketAddr::new(ip, port)
        ))
    }
}

fn copy(
    id: &'static str,
    label: &'static str,
    value: String,
    copied: bool,
    cx: &Context<Desktop>,
) -> Button {
    crate::ember::copy_button(id, id, label, value, copied, cx)
}

impl Form {
    pub(super) fn server_payload(&self, cx: &App) -> Result<Value> {
        let port = self
            .inputs
            .get("server_port")
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let port = match Kind::Integer(1, 65535).parse("Port", &port)? {
            Value::Number(number) => number.as_u64().unwrap_or(0) as u16,
            _ => 0,
        };
        let draft = &self.draft;
        let enabled = draft["enabled"] == true;
        let localhost = draft["localhost_only"] != false;
        let require_key = !localhost || draft["require_api_key"] != false;
        let mut payload = json!({
            "enabled": enabled,
            "localhost_only": localhost,
            "require_api_key": require_key,
            "port": port,
            "allow_insecure_remote": enabled && !localhost && draft["allow_insecure_remote"] == true
        });
        if self.original["jit_loading"].is_boolean() {
            payload["jit_loading"] = json!(draft["jit_loading"] == true);
        }
        Ok(payload)
    }

    pub(super) fn server_change(&self, cx: &App) -> Result<Option<Change>> {
        if self.original["remote"] == true || !self.server_dirty(cx) {
            return Ok(None);
        }
        Ok(Some(Change::OpenAiServer(self.server_payload(cx)?)))
    }

    pub(super) fn server_dirty(&self, cx: &App) -> bool {
        [
            "enabled",
            "localhost_only",
            "require_api_key",
            "allow_insecure_remote",
        ]
        .into_iter()
        .any(|key| self.draft[key] != self.original[key])
            || (self.original["jit_loading"].is_boolean()
                && self.draft["jit_loading"] != self.original["jit_loading"])
            || self.inputs.get("server_port").is_some_and(|input| {
                input.read(cx).value().trim() != display(&self.original["server_port"])
            })
    }
}

impl Desktop {
    pub(crate) fn server_keys_missing(&self) -> bool {
        let draft = &self.settings.draft;
        let enabled = draft["enabled"] == true;
        let localhost = draft["localhost_only"] != false;
        let require_key = !localhost || draft["require_api_key"] != false;
        let has_keys = self.panel["clients"].as_array().is_some_and(|clients| {
            clients.iter().any(|client| {
                client["revoked_at"].is_null()
                    && client["scopes"]
                        .as_array()
                        .is_some_and(|scopes| scopes.iter().any(|scope| scope == "inference"))
            })
        });
        enabled && require_key && !has_keys
    }

    pub(super) fn server_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        if self.panel["remote"] == true {
            let host = self.host_name().to_owned();
            return body
                .child(format!(
                    "OpenAI Server is managed by {host}. Switch to this computer to manage the local server."
                ))
                .child(
                    control("connect-local", "Switch to This Computer", false, cx).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.start(Job::Connect(None));
                            cx.notify()
                        }),
                    ),
                );
        }
        let access = &self.panel["access"];
        let fields = schema::fields(Server);
        let input = |key: &str| self.settings.inputs[key].read(cx).value().trim().to_owned();
        let port = input("server_port")
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0);
        let draft = &self.settings.draft;
        let enabled = draft["enabled"] == true;
        let localhost = draft["localhost_only"] != false;
        let require_key = !localhost || draft["require_api_key"] != false;
        let managed = access["managed_by_launcher"] == true;
        let editable = access["openai_server"].is_object() && !managed;
        let has_keys = self.panel["clients"].as_array().is_some_and(|clients| {
            clients.iter().any(|client| {
                client["revoked_at"].is_null()
                    && client["scopes"]
                        .as_array()
                        .is_some_and(|scopes| scopes.iter().any(|scope| scope == "inference"))
            })
        });
        let keys_missing = enabled && require_key && !has_keys;
        let paired = access["paired_remote_access"] == true;
        let lan = self.panel["lan_address"].as_str();
        let certified = entries(&access["tls_local_addresses"]);
        let base = if !enabled {
            Some("Off. Only Brazier can use these models.".into())
        } else {
            port.and_then(|port| server_url(localhost, port, lan, certified))
        };
        let url_copied = self.copy_feedback_is_copied("copy-url");
        let curl_copied = self.copy_feedback_is_copied("copy-curl");
        let cert_copied = self.copy_feedback_is_copied("copy-cert");
        let key_copied = self.copy_feedback_is_copied("copy-key");
        let switch = |key, label: &'static str, help, checked, disabled| {
            let toggle = crate::ember::toggle(key)
                .accessibility_label(label)
                .checked(checked)
                .disabled(self.busy || !editable || disabled)
                .on_change(cx.listener(move |v, on: &bool, _, cx| {
                    v.settings.draft[key] = json!(*on);
                    if key == "localhost_only" && !*on {
                        v.settings.draft["require_api_key"] = json!(true);
                    }
                    if key == "localhost_only" {
                        v.settings.draft["allow_insecure_remote"] = json!(false);
                    }
                    cx.notify()
                }));
            setting_row(label, Some(help), toggle, cx)
        };
        let network = settings_card(cx)
            .child(card_heading("Network access"))
            .child(caption("Serve local models to any app that speaks the OpenAI API.", cx))
            .child(switch("enabled", "Enable network server", "Serves the OpenAI-compatible API on the port below.", enabled, false))
            .child(switch("localhost_only", "Listen on localhost only", "Only this computer can connect. Turn off to accept other devices on your network.", localhost, !enabled))
            .when(enabled && !localhost, |card| card
                .child(switch("allow_insecure_remote", "Also allow plaintext HTTP from other devices",
                    "Only for clients that cannot use HTTPS.",
                    draft["allow_insecure_remote"] == true, false))
                .when(draft["allow_insecure_remote"] == true, |card| card.child(
                    caption("API keys and messages are sent unencrypted.", cx)
                        .text_color(cx.theme().danger))))
            .when(paired && (!enabled || localhost), |card| card.child(caption(
                format!("Paired devices keep this computer reachable from your network over HTTPS on port {}. After you revoke the last one in Users and devices, Brazier returns to local-only at next launch.", access["port"]),
                cx,
            )))
            .when(!editable, |card| card.child(caption(
                if managed {
                    "Network access is controlled by the app that started this host."
                } else {
                    "Restart with the latest desktop daemon to configure this server."
                },
                cx,
            )))
            .when(editable, |card| card.child(self.settings_fields(&fields[..1], cx)))
            .when(enabled && !localhost && port.is_some() && base.is_none(), |card| {
                card.child(caption(if lan.is_none() {
                    "Connect to a local network or Tailscale to copy the server URL."
                } else if access["listening"] != true {
                    "Save these settings to start the server and check its HTTPS address."
                } else {
                    "The current certificate does not cover this network address. Use a trusted HTTPS proxy for clients that require hostname verification."
                }, cx))
            })
            .when(enabled && !localhost && base.is_some(), |card| card.child(caption(
                "Clients must explicitly trust Brazier’s self-signed certificate to use this HTTPS URL.", cx,
            )))
            .when_some(base, |card, url| {
                let model = self
                    .models
                    .iter()
                    .find(|model| model["id"] == self.model)
                    .or_else(|| self.models.iter().find(|model| crate::panels::chat_model(model)))
                    .map(|model| text(&model["id"]))
                    .unwrap_or_default();
                let snippet = curl_snippet(&url, &model, require_key);
                card.child(row().gap(px(space::SM)).flex_wrap().child(url.clone())
                    .when(enabled, |bar| {
                        bar.child(copy("copy-url", "Copy URL", url, url_copied, cx))
                            .child(crate::ember::copy_button(
                                "copy-curl",
                                "copy-curl",
                                "Copy curl",
                                snippet,
                                curl_copied,
                                cx,
                            ))
                    }))
            })
            .when(access["listening"] == true, |card| card.child(copy(
                "copy-cert",
                "Copy Certificate Fingerprint",
                text(&access["tls_certificate_sha256"]),
                cert_copied,
                cx,
            )));

        let mut auth =
            settings_card(cx)
                .child(card_heading("Authentication"))
                .child(switch(
                    "require_api_key",
                    "Require API key",
                    "Keys are shown in full only once, when created.",
                    require_key,
                    !enabled || !localhost,
                ))
                .when(enabled && !require_key, |card| {
                    card.child(caption(NO_KEY_WARNING, cx).text_color(cx.theme().danger))
                })
                .when(enabled && !require_key && paired, |card| {
                    card.child(caption(
                "Authentication stays on while paired devices keep the network listener open.",
                cx,
            ))
                })
                .when(keys_missing, |card| {
                    card.child(caption(
                "Add at least one API key before enabling the server with authentication.",
                cx,
            ).text_color(cx.theme().danger))
                });
        if let Some(key) = &self.settings.issued_key {
            auth = auth
                .child(
                    "Copy this key now. You can revoke it later; it will also hide automatically.",
                )
                .child(
                    div()
                        .w_full()
                        .rounded(px(radius::CONTROL))
                        .bg(cx.theme().background)
                        .border_1()
                        .border_color(cx.theme().border)
                        .p_2()
                        .font_family("monospace")
                        .text_size(px(type_scale::CAPTION))
                        .child(key.clone()),
                )
                .child(
                    row()
                        .gap(px(space::SM))
                        .child(copy(
                            "copy-key",
                            "Copy New API Key",
                            key.clone(),
                            key_copied,
                            cx,
                        ))
                        .child(control("hide-key", "Hide", false, cx).on_click(cx.listener(
                            |v, _, _, cx| {
                                v.settings.issued_key = None;
                                cx.notify();
                            },
                        ))),
                );
        } else if enabled && require_key {
            let name_state = self.settings.inputs["client_name"].clone();
            auth = auth
                .child(
                    div()
                        .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                            let key = &event.keystroke;
                            if key.key == "enter"
                                && !key.modifiers.shift
                                && !key.modifiers.alt
                                && !name_state.read(cx).is_composing()
                            {
                                let name = v
                                    .settings
                                    .inputs
                                    .get("client_name")
                                    .map(|input| input.read(cx).value().trim().to_owned())
                                    .unwrap_or_default();
                                let len = name.chars().count();
                                if (1..=80).contains(&len) && !v.busy {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    v.start(Job::Work(Command::IssueKey(name)));
                                    cx.notify();
                                }
                            }
                        }))
                        .child(self.settings_fields(&fields[1..], cx)),
                )
                .child(caption(
                    "Key name · 1–80 characters. Press Return to generate.",
                    cx,
                ))
                .child(
                    control("new-key", "Generate key", true, cx)
                        .disabled(
                            self.busy
                                || !valid_key_name(
                                    self.settings.inputs["client_name"]
                                        .read(cx)
                                        .value()
                                        .as_ref(),
                                ),
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            let name = v
                                .settings
                                .inputs
                                .get("client_name")
                                .map(|input| input.read(cx).value().trim().to_owned())
                                .unwrap_or_default();
                            if !valid_key_name(&name) {
                                return;
                            }
                            v.start(Job::Work(Command::IssueKey(name)));
                            cx.notify();
                        })),
                );
        }
        let jit_loading = draft["jit_loading"] == true;
        let loading = settings_card(cx)
            .child(card_heading("Model loading"))
            .when(self.settings.original["jit_loading"].is_boolean(), |card| {
                card.child(setting_row(
                    "Load models on demand",
                    Some("API requests can load the selected model when it is not in memory."),
                    crate::ember::toggle("jit-loading")
                        .accessibility_label("Load models on demand")
                        .checked(jit_loading)
                        .disabled(self.busy || !editable)
                        .on_change(cx.listener(|v, on, _, cx| {
                            v.settings.draft["jit_loading"] = json!(*on);
                            cx.notify();
                        })),
                    cx,
                ))
            })
            .child(task(
                "jit-settings",
                "Model loading settings…",
                Command::Visit(Page::Preferences(Engine)),
                cx,
            ));
        let payload = self.settings.server_payload(cx);
        let mut save = control("save-server", "Save server settings", true, cx)
            .disabled(self.busy || !editable || port.is_none() || keys_missing || payload.is_err());
        if let Ok(payload) = payload {
            save = save.on_click(cx.listener(move |v, _, w, cx| {
                v.pending_confirm = Some(crate::ConfirmAction::ServerSave {
                    payload: payload.clone(),
                });
                v.confirm_focus.open(true, w, cx);
                cx.notify();
            }));
        }
        body.child(network)
            .child(auth)
            .child(loading)
            .child(row().justify_end().child(save))
            .when(require_key, |body| body.child(self.server_keys_list(cx)))
    }
    fn server_keys_list(&self, cx: &Context<Self>) -> Div {
        let clients: Vec<(usize, &Value)> = self.panel["clients"]
            .as_array()
            .map(|clients| {
                clients
                    .iter()
                    .enumerate()
                    .filter(|(_, client)| {
                        client["scopes"]
                            .as_array()
                            .is_some_and(|scopes| scopes.iter().any(|scope| scope == "inference"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut body = settings_card(cx).child(
            row()
                .justify_between()
                .gap(px(space::SM))
                .child(card_heading("API keys"))
                .child(caption(
                    format!(
                        "{} active",
                        clients
                            .iter()
                            .filter(|(_, client)| client["revoked_at"].is_null())
                            .count()
                    ),
                    cx,
                )),
        );
        if clients.is_empty() {
            body = body.child(caption("No inference API keys yet.", cx));
        }
        for (i, d) in clients {
            let id = text(&d["id"]);
            let name = text(&d["name"]);
            let name = if name.is_empty() {
                "Unnamed key".to_owned()
            } else {
                name
            };
            let confirm = self.connections.confirm.as_ref() == Some(&format!("server-key-{id}"));
            let revoked = !d["revoked_at"].is_null();
            let mut detail = Vec::new();
            if let Some(created) = d["created_at"].as_str().filter(|s| !s.is_empty()) {
                detail.push(format!(
                    "created {}",
                    crate::foundation::humanize_timestamp(created)
                ));
            }
            if let Some(used) = d["last_used_at"].as_str().filter(|s| !s.is_empty()) {
                detail.push(format!(
                    "last used {}",
                    crate::foundation::humanize_timestamp(used)
                ));
            }
            if revoked {
                detail.push("Revoked".into());
            }
            let mut line = row()
                .pt_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .gap(px(space::SM))
                .justify_between()
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).child(name))
                        .when(!detail.is_empty(), |d| {
                            d.child(caption(detail.join(" · "), cx))
                        }),
                );
            if !revoked {
                line = if confirm {
                    line.child(caption("Revoke this key?", cx))
                        .child(control(("cancel-revoke", i), "Cancel", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.connections.confirm = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            task(
                                ("revoke", i),
                                "Revoke",
                                Command::Revoke("clients", id, Page::Preferences(Server)),
                                cx,
                            )
                            .danger()
                            .disabled(self.busy),
                        )
                } else {
                    let key = format!("server-key-{id}");
                    line.child(
                        control(("revoke-api-key", i), "Revoke…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.connections.confirm = Some(key.clone());
                                cx.notify();
                            })),
                    )
                };
            }
            body = body.child(line);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::server_url;

    #[test]
    fn key_names_must_be_one_to_eighty_characters() {
        assert!(!super::valid_key_name(""));
        assert!(!super::valid_key_name("   "));
        assert!(super::valid_key_name("a"));
        assert!(super::valid_key_name(&"x".repeat(80)));
        assert!(!super::valid_key_name(&"x".repeat(81)));
    }

    #[test]
    fn curl_snippet_uses_the_port_model_and_optional_key() {
        let plain = super::curl_snippet("http://127.0.0.1:7614/v1", "", false);
        assert!(plain.contains("http://127.0.0.1:7614/v1/chat/completions"));
        assert!(plain.contains("\"model\":\"local-model\""));
        assert!(!plain.contains("Authorization"));
        let keyed = super::curl_snippet("https://192.168.1.5:8080/v1", "gguf:org/model.gguf", true);
        assert!(keyed.contains("https://192.168.1.5:8080/v1/chat/completions"));
        assert!(keyed.contains("\"model\":\"gguf:org/model.gguf\""));
        assert!(keyed.contains("Authorization: Bearer $BRAZIER_API_KEY"));
    }

    #[test]
    fn network_url_prefers_the_detected_address_but_falls_back_to_a_certified_address() {
        assert_eq!(
            server_url(
                false,
                7614,
                Some("192.168.1.5"),
                &[
                    serde_json::json!("100.64.0.1"),
                    serde_json::json!("192.168.1.5")
                ]
            )
            .as_deref(),
            Some("https://192.168.1.5:7614/v1")
        );
        assert_eq!(
            server_url(
                false,
                7614,
                Some("192.168.1.5"),
                &[serde_json::json!("100.64.0.1")]
            )
            .as_deref(),
            Some("https://100.64.0.1:7614/v1")
        );
        assert_eq!(
            server_url(false, 7614, None, &[serde_json::json!("fd00::1")]).as_deref(),
            Some("https://[fd00::1]:7614/v1")
        );
        assert_eq!(server_url(false, 7614, None, &[]), None);
        assert_eq!(
            server_url(true, 7614, None, &[]).as_deref(),
            Some("http://127.0.0.1:7614/v1")
        );
    }
}
