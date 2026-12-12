use super::*;

fn copy(id: &'static str, label: &'static str, value: String, cx: &Context<Desktop>) -> Button {
    control(id, label, false, cx).on_click(cx.listener(move |v, _, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        v.notice = "Copied to clipboard".into();
        if id == "copy-key" {
            v.settings.issued_key = None;
        }
        cx.notify()
    }))
}

impl Desktop {
    pub(super) fn server_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if self.panel["remote"] == true {
            return body
                .child("Switch to this computer to manage its OpenAI-compatible server.")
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
        let port = |key: &str| input(key).parse::<u16>().ok().filter(|p| *p > 0);
        let local = port("local_port");
        let current = access["local_api_port"].as_u64();
        body = body
            .child(heading("Apps on this computer"))
            .child("Use a fixed local address with an API key. Changes take effect immediately.");
        if access.get("local_api_port").is_none() {
            body = body
                .child("Restart with the latest desktop daemon to configure a fixed local port.");
        } else {
            if let Some(n) = current {
                let url = format!("http://127.0.0.1:{n}/v1");
                body = body.child(
                    row()
                        .gap_2()
                        .child(url.clone())
                        .child(copy("copy-url", "Copy URL", url, cx)),
                );
            }
            body = body.child(self.settings_fields(&fields[..1], cx)).child(
                row()
                    .gap_2()
                    .child(
                        action(
                            "open-local",
                            if current.is_some() {
                                "Change Port"
                            } else {
                                "Start Local Server"
                            },
                            Change::LocalPort(local),
                            cx,
                        )
                        .disabled(self.busy || local.is_none() || local.map(u64::from) == current),
                    )
                    .when(current.is_some(), |bar| {
                        bar.child(
                            action(
                                "stop-local",
                                "Stop Local Server",
                                Change::LocalPort(None),
                                cx,
                            )
                            .disabled(self.busy),
                        )
                    }),
            );
        }
        body = body.child(heading("Other devices"));
        if access["listening"] == true {
            body = body.child(format!(
                "HTTPS on port {} · shared with paired devices",
                access["port"]
            ));
            let fingerprint = text(&access["tls_certificate_sha256"]);
            if !fingerprint.is_empty() {
                body = body.child(copy(
                    "copy-cert",
                    "Copy Certificate Fingerprint",
                    fingerprint,
                    cx,
                ));
            }
            if access["managed_by_launcher"] == true {
                body = body.child(caption(
                    "Network access is controlled by the app that started this host.",
                    cx,
                ));
            } else {
                body = body.child(self.confirm_action(
                    "stop-network".into(),
                    "Disable network access",
                    Change::NetworkPort(false, 0),
                    cx,
                ));
            }
        } else {
            let network = port("network_port");
            let enable = action(
                "network",
                "Enable HTTPS Access",
                Change::NetworkPort(true, network.unwrap_or_default()),
                cx,
            );
            body=body.child(caption(
                    "Opening HTTPS lets other devices reach this host on all network interfaces. Clients need a key and the host certificate.",cx))
                .child(self.settings_fields(&fields[1..2],cx))
                .child(enable.disabled(self.busy||network.is_none()));
        }
        body = body.child(heading("API keys")).child(concat!(
            "Use a separate key for each trusted app. A key grants inference access, ",
            "including your conversations and memories on this host."
        ));
        if let Some(key) = &self.settings.issued_key {
            body = body
                .child(
                    "Copy this key now. You can revoke it later, but it cannot be displayed again.",
                )
                .child(copy("copy-key", "Copy New API Key", key.clone(), cx));
        } else {
            let name = input("client_name");
            body = body.child(self.settings_fields(&fields[2..], cx)).child(
                task(
                    "new-key",
                    "Create API Key",
                    Command::IssueKey(name.clone()),
                    cx,
                )
                .disabled(self.busy || name.is_empty()),
            );
        }
        body.child(self.device_list(&self.panel, Page::Preferences(Server), cx))
            .child(task(
                "jit-settings",
                "Model loading settings…",
                Command::Visit(Page::Preferences(Engine)),
                cx,
            ))
    }
}
