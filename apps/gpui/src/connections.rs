//! The sidebar sheet and Manage pages use the same connection forms. Keep their
//! server responses separate from the chat, model or agent panel under the sheet.
use super::*;
use pairing::{Connection, Invitation, InvitationEndpoint, Profile, Route, remaining};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Add,
    Pair,
    Invite,
}

const SCOPES: [(&str, &str); 3] = [
    ("inference", "Chat and generation"),
    ("management", "Manage this host"),
    ("agent", "Agent and computer use"),
];

pub struct Connections {
    tab: Tab,
    pub name: Entity<InputState>,
    origin: Entity<InputState>,
    pin: Entity<InputState>,
    key: Entity<InputState>,
    editing: Option<String>,
    allow_private_http: bool,
    code: Entity<InputState>,
    pub review: Value,
    device: Entity<InputState>,
    address: Entity<InputState>,
    certificate: Entity<InputState>,
    advanced: bool,
    route: Route,
    scopes: [bool; 3],
    user: Option<String>,
    host_name: Entity<InputState>,
    new_user: Entity<InputState>,
    devices: Value,
    pub invite: Option<(Value, Arc<Image>, InvitationEndpoint)>,
    pub copied: bool,
    pub confirm: Option<String>,
    pub error: Option<String>,
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn scopes(value: &Value) -> String {
    items(&value["scopes"])
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn value(field: &Entity<InputState>, cx: &App) -> String {
    field.read(cx).value().trim().to_owned()
}

fn input(label: &'static str, field: &Entity<InputState>, cx: &App) -> Div {
    row()
        .gap_2()
        .child(caption(label, cx).w(px(132.)))
        .child(div().flex_1().min_w_0().child(Input::new(field)))
}

impl Connections {
    pub fn new(w: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let mut field = |label: &'static str, secret: bool| {
            let input = cx.new(|cx| InputState::new(w, cx).masked(secret).placeholder(label));
            cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
            input
        };
        Self {
            tab: Tab::Add,
            name: field("Host’s name", false),
            origin: field("https://host.example:7614", false),
            key: field("API key", true),
            pin: field("Optional for a self-signed certificate", false),
            editing: None,
            allow_private_http: false,
            code: field("Paste a one-time pairing invitation", true),
            review: Value::Null,
            device: field("Device name (optional)", false),
            address: field("https://host.example", false),
            certificate: field("For self-signed certificates", false),
            advanced: false,
            route: Route::Automatic,
            scopes: [true, false, false],
            user: None,
            new_user: field("New user’s name", false),
            host_name: field("Host’s name", false),
            devices: Value::Null,
            invite: None,
            copied: false,
            confirm: None,
            error: None,
        }
    }

    pub fn pending(&self) -> bool {
        self.invite.is_some() || items(&self.devices["invites"]).any(|p| remaining(p).is_some())
    }

    pub fn expire(&mut self) {
        if let Some((invite, _, _)) = &self.invite
            && seconds_left(&invite["expiresAt"]) == 0
        {
            self.invite = None;
        }
    }

    pub fn update_devices(&mut self, data: Value) {
        let access = &data["access"];
        if let Some((invite, _, endpoint)) = &self.invite
            && ((*endpoint == InvitationEndpoint::LocalListener
                && (access["listening"] == false
                    || access["tls_certificate_sha256"]
                        .as_str()
                        .is_some_and(|fingerprint| {
                            invite["certificateSha256"].as_str() != Some(fingerprint)
                        })))
                || !items(&data["invites"])
                    .any(|p| p["id"] == invite["pairingId"] && remaining(p).is_some()))
        {
            self.invite = None;
        }
        self.devices = data;
    }

    pub fn certificate_reissued(&mut self, status: &serde_json::Map<String, Value>) {
        self.invite = None;
        let mut devices = self.devices.clone();
        if let Some(access) = devices["access"].as_object_mut() {
            access.extend(status.clone());
            self.update_devices(devices);
        }
    }

    pub fn update_users(&mut self, data: &Value, w: &mut Window, cx: &mut Context<Desktop>) {
        self.confirm = None;
        self.new_user.update(cx, |s, cx| s.set_value("", w, cx));
        self.host_name.update(cx, |s, cx| {
            s.set_value(text(&data["daemon"]["display_name"]), w, cx)
        });
    }

    pub fn clear_edit(&mut self, id: &str, w: &mut Window, cx: &mut Context<Desktop>) {
        if self.editing.as_deref() == Some(id) {
            self.edit(None, w, cx);
        }
    }

    fn edit(&mut self, profile: Option<&Profile>, w: &mut Window, cx: &mut Context<Desktop>) {
        self.tab = Tab::Add;
        self.editing = profile.map(|p| p.id.clone());
        self.allow_private_http = profile.is_some_and(|p| p.origin.starts_with("http://"));
        for (field, content) in [
            (&self.name, profile.map(|p| &p.name)),
            (&self.origin, profile.map(|p| &p.origin)),
            (&self.pin, profile.map(|p| &p.pin)),
            (&self.key, None),
        ] {
            field.update(cx, |s, cx| {
                s.set_value(content.cloned().unwrap_or_default(), w, cx)
            });
        }
        self.name.read(cx).focus_handle(cx).focus(w, cx);
    }

    fn invitation(&self, cx: &App) -> Invitation {
        Invitation {
            name: value(&self.device, cx),
            scopes: SCOPES
                .into_iter()
                .zip(self.scopes)
                .filter_map(|((key, _), on)| on.then_some(key))
                .collect(),
            user: self.user.clone(),
            route: self.route,
            address: value(&self.address, cx),
            pin: value(&self.certificate, cx),
        }
    }
}

impl Desktop {
    pub fn showing_invitations(&self) -> bool {
        if self.picker == Some(Picker::Connections) {
            self.connections.tab == Tab::Invite
        } else {
            self.page == Page::Devices
        }
    }

    pub fn profile_actions(
        &self,
        i: usize,
        p: &Profile,
        selected: bool,
        cx: &Context<Self>,
    ) -> Div {
        let profile = p.clone();
        let id = p.id.clone();
        let confirm = self.connections.confirm.as_ref() == Some(&id);
        row()
            .gap_1()
            .child(
                control(
                    ("edit-host", i),
                    if confirm { "Cancel" } else { "Edit" },
                    false,
                    cx,
                )
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, w, cx| {
                    if !confirm {
                        v.connections.edit(Some(&profile), w, cx);
                    }
                    v.connections.confirm = None;
                    cx.notify()
                })),
            )
            .child(
                control(
                    ("forget-host", i),
                    if confirm { "Forget Host" } else { "Forget…" },
                    confirm,
                    cx,
                )
                .disabled(self.busy || selected)
                .tooltip(if selected {
                    "Switch hosts before forgetting this connection"
                } else {
                    "Remove this saved host from Keychain"
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    if confirm {
                        v.start(Job::Work(Command::Forget(id.clone())));
                    } else {
                        v.connections.confirm = Some(id.clone());
                    }
                    cx.notify()
                })),
            )
    }

    pub fn connections_panel(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let mut tabs = group(cx).self_center();
        for (label, tab) in [
            ("Add Host", Tab::Add),
            ("Pair", Tab::Pair),
            ("Invite Devices", Tab::Invite),
        ] {
            if tab == Tab::Invite && self.picker != Some(Picker::Connections) {
                continue;
            }
            tabs = tabs.child(
                segment(label, label, c.tab == tab, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.connections.tab = tab;
                        v.connections.confirm = None;
                        v.connections.error = None;
                        match tab {
                            Tab::Add => v.connections.name.read(cx).focus_handle(cx).focus(w, cx),
                            Tab::Pair => v.connections.code.read(cx).focus_handle(cx).focus(w, cx),
                            Tab::Invite => v.start(Job::Work(Command::Visit(Page::Devices))),
                        }
                        cx.notify();
                    })),
            );
        }
        column()
            .gap_3()
            .flex_shrink_0()
            .child(
                section_card(cx)
                    .child(heading("Available Hosts"))
                    .child(self.host_list(cx)),
            )
            .child(tabs)
            .child(match c.tab {
                Tab::Add => self.add_host(cx),
                Tab::Pair => self.pair_host(cx),
                Tab::Invite => self.invitation_form(cx),
            })
    }

    fn add_host(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let editing = c.editing.is_some();
        let mut actions = row().justify_end().gap_2();
        if editing {
            actions = actions.child(
                control("cancel-edit", "Cancel", false, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.connections.edit(None, w, cx);
                        cx.notify()
                    })),
            );
        }
        for (id, label, save) in [
            ("connect", "Connect Once", false),
            (
                "save-host",
                if editing {
                    "Save Changes"
                } else {
                    "Verify and Save"
                },
                true,
            ),
        ] {
            if !save && editing {
                continue;
            }
            actions = actions.child(
                control(id, label, save, cx)
                    .disabled(
                        self.busy
                            || value(&c.origin, cx).is_empty()
                            || (!editing && value(&c.key, cx).is_empty()),
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let c = &v.connections;
                        let form = Connection {
                            id: c.editing.clone(),
                            name: value(&c.name, cx),
                            address: value(&c.origin, cx),
                            pin: value(&c.pin, cx),
                            key: value(&c.key, cx),
                            save,
                            allow_private_http: c.allow_private_http,
                        };
                        c.key.update(cx, |s, cx| s.set_value("", w, cx));
                        v.start(Job::Connect(Some(form)));
                        cx.notify()
                    })),
            );
        }
        section_card(cx)
            .gap_3()
            .child(panel_title(Glyph::Cloud, "Connect to a Host", cx))
            .child(input("Name", &c.name, cx))
            .child(input("Host origin", &c.origin, cx))
            .child(input("API key", &c.key, cx))
            .child(input("Certificate SHA-256", &c.pin, cx))
            .child(
                choice_button("private-http", "Allow private-network HTTP", c.allow_private_http, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.connections.allow_private_http = !v.connections.allow_private_http;
                        cx.notify();
                    })),
            )
            .when(c.allow_private_http, |d| {
                d.child(notice(
                    "HTTP exposes your key and requests to the network. Use HTTPS unless you trust this private network. HTTP requires a private IP address.",
                    cx,
                ))
            })
            .when(editing, |d| {
                d.child(caption(
                    "Leave the key blank to keep it for this address and certificate.",
                    cx,
                ))
            })
            .child(caption(
                "Switching hosts clears the current draft, attachments and tool selection.",
                cx,
            ))
            .child(actions)
    }

    fn pair_host(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let review = &c.review["preview"];
        if !review.is_object() {
            let actions = row().gap(px(space::SM)).flex_wrap().justify_end();
            let actions = actions.child(
                control("import-qr", "Open QR Image…", false, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, w, cx| {
                        let picker = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Open an invitation PNG".into()),
                        });
                        let runtime = v.runtime.clone();
                        let field = v.connections.code.clone();
                        cx.spawn_in(w, async move |view, cx| {
                            let result = async {
                                let Some(path) = picker.await??.and_then(|paths| paths.into_iter().next()) else {
                                    return Ok::<_, anyhow::Error>(None);
                                };
                                Ok(Some(runtime.spawn_blocking(move || crate::scanner::import(&path)).await??))
                            }.await;
                            let _ = view.update_in(cx, |v, w, cx| {
                                if v.connections.code != field || v.connections.tab != Tab::Pair || v.busy {
                                    return;
                                }
                                match result {
                                    Ok(Some(code)) => {
                                        v.connections.error = None;
                                        field.update(cx, |s, cx| s.set_value(code, w, cx));
                                    }
                                    Ok(None) => {}
                                    Err(_) => {
                                        v.connections.error = Some("Could not read a Brazier invitation. Choose a PNG with one invitation QR code.".into());
                                    }
                                }
                                cx.notify();
                            });
                        }).detach();
                    })),
            );
            #[cfg(mac_bundle)]
            let actions = actions.child(
                control("scan-invite", "Scan QR Code", false, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|_, _, w, cx| {
                        cx.spawn_in(w, async move |view, cx| {
                            let Some(code) = crate::scanner::scan().await else {
                                return;
                            };
                            let _ = view.update_in(cx, |v, w, cx| {
                                v.connections
                                    .code
                                    .update(cx, |s, cx| s.set_value(code, w, cx));
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            );
            let paste = control("paste-invite", "Paste", false, cx)
                .disabled(self.busy)
                .on_click(cx.listener(|v, _, w, cx| {
                    if let Some(data) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        v.connections
                            .code
                            .update(cx, |s, cx| s.set_value(data.trim().to_owned(), w, cx));
                    }
                    cx.notify();
                }));
            let review = control("review-invite", "Review Invitation", true, cx)
                .disabled(self.busy || value(&c.code, cx).is_empty())
                .on_click(cx.listener(|v, _, _, cx| {
                    v.start(Job::Work(Command::CheckInvite(value(
                        &v.connections.code,
                        cx,
                    ))));
                    cx.notify();
                }));
            section_card(cx)
                .child(heading("Pair with a Host"))
                .child("Use an invitation from a trusted host. Review sends the one-time code to that host to check its identity and permissions.")
                .child(Input::new(&c.code))
                .child(actions.child(paste).child(review))
        } else {
            let mut actions = row()
                .gap_2()
                .child(
                    control("back-invite", "Back", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.connections.review = Value::Null;
                            v.connections.error = None;
                            v.connections.code.read(cx).focus_handle(cx).focus(w, cx);
                            cx.notify()
                        })),
                )
                .child(
                    task(
                        "claim",
                        "Pair Once",
                        Command::Claim(c.review.clone(), false),
                        cx,
                    )
                    .disabled(self.busy),
                );
            actions = actions.child(
                task(
                    "save-invite",
                    "Pair and Save",
                    Command::Claim(c.review.clone(), true),
                    cx,
                )
                .disabled(self.busy),
            );
            let mut body = section_card(cx)
                .gap_2()
                .child(heading(format!(
                    "Join {} as {}",
                    text(&review["daemon"]["display_name"]),
                    text(&review["user"]["name"])
                )))
                .child(text(&c.review["origin"]))
                .child(format!(
                    "Device · {}",
                    review["pairing"]["client_name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Brazier desktop")
                ))
                .child(format!("Permissions · {}", scopes(&review["pairing"])))
                .child(caption(
                    format!(
                        "Certificate · {}",
                        c.review["invite"]["certificateSha256"]
                            .as_str()
                            .unwrap_or("System trust")
                    ),
                    cx,
                ));
            for warning in items(&review["warnings"]).filter_map(|v| v["message"].as_str()) {
                body = body.child(notice(warning, cx));
            }
            body.child(actions)
        }
    }

    pub fn invitation_form(&self, cx: &Context<Self>) -> Div {
        use gpui_kit::component::switch::Switch;
        let c = &self.connections;
        let data = &c.devices;
        let local = self.host == "This computer";
        let listening = data["access"]["listening"] == true;
        let mut body = section_card(cx).when(local, |body| {
            body.children(self.certificate_notice(&data["access"], cx))
        });
        if let Some((invite, image, _)) = &c.invite {
            let encoded = format!("brazier-pairing:{invite}");
            let seconds = seconds_left(&invite["expiresAt"]);
            if seconds > 0 {
                body=body.child(heading("Scan with the Other Device"))
                    .child(row().gap_3().child(img(image.clone()).size(px(210.)).flex_shrink_0())
                        .child(column().gap_2().flex_1().min_w_0()
                            .child(div().truncate().child(text(&invite["origin"])))
                            .child(caption(format!("Expires in {}m {}s",seconds/60,seconds%60),cx))
                            .child(control("copy-invite",if c.copied {"Copied"} else {"Copy Invitation"},true,cx)
                                .on_click(cx.listener(move|v,_,_,cx|{
                                    cx.write_to_clipboard(ClipboardItem::new_string(encoded.clone()));
                                    v.connections.copied=true;
                                    cx.notify()
                                })))
                            .child("Open Connections → Pair on the other device. Keep this invitation private.")));
            }
        }
        body = body
            .child(panel_title(
                Glyph::Users,
                "Create a One-Time Invitation",
                cx,
            ))
            .child(Input::new(&c.device));
        for (i, (key, label)) in SCOPES.into_iter().enumerate() {
            body = body.child(
                Switch::new(key)
                    .label(label)
                    .checked(c.scopes[i])
                    .disabled(self.busy)
                    .on_change(cx.listener(move |v, enabled, _, cx| {
                        v.connections.scopes[i] = *enabled;
                        cx.notify()
                    })),
            );
        }
        if c.scopes[1] || c.scopes[2] {
            body = body.child(notice(
                concat!(
                    "Share only with trusted people. Management controls this host. ",
                    "Agent can read and change files and run commands as this computer’s user."
                ),
                cx,
            ));
        }
        let mut valid_user = c.user.is_none();
        if items(&data["users"]).any(|u| u["role"] == "member") || !valid_user {
            let mut users = row()
                .flex_wrap()
                .gap_1()
                .child(caption("Signs in as", cx))
                .child(
                    control("owner", "Me", c.user.is_none(), cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.connections.user = None;
                            cx.notify()
                        })),
                );
            for (i, user) in items(&data["users"])
                .filter(|u| u["role"] == "member")
                .enumerate()
            {
                let id = text(&user["id"]);
                let selected = c.user.as_ref() == Some(&id);
                if selected {
                    valid_user = !c.scopes[2] || user["agent_allowed"] == true;
                }
                users = users.child(
                    control(("member", i), text(&user["name"]), selected, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.connections.user = Some(id.clone());
                            cx.notify()
                        })),
                );
            }
            body = body.child(users).when(!valid_user, |d| {
                d.child(caption(
                    "Choose an available user or turn off Agent access.",
                    cx,
                ))
            });
        }
        if local {
            let mut routes = group(cx);
            for (label, route) in [
                ("Automatic", Route::Automatic),
                ("Local network", Route::Lan),
                ("Tailscale", Route::Tailscale),
            ] {
                routes = routes.child(
                    segment(label, label, c.route == route, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.connections.route = route;
                            cx.notify()
                        })),
                );
            }
            body = body
                .child(row().gap_2().child(caption("Network", cx)).child(routes))
                .when(c.route == Route::Tailscale, |d| {
                    d.child(caption("Both devices must be on the same tailnet.", cx))
                });
        }
        body = body.child(
            control("advanced-invite", "Advanced", false, cx)
                .icon(if c.advanced {
                    Glyph::ChevronDown
                } else {
                    Glyph::ChevronRight
                })
                .on_click(cx.listener(|v, _, _, cx| {
                    v.connections.advanced = !v.connections.advanced;
                    cx.notify()
                })),
        );
        if c.advanced {
            body = body.child(caption(
                "Leave blank to use the selected network or connected host. Override for a reverse proxy.",
                cx,
            ))
                .child(input("HTTPS address",&c.address,cx))
                .child(input("Certificate SHA-256",&c.certificate,cx));
        }
        let custom = !value(&c.address, cx).is_empty();
        if !c.advanced && custom {
            body = body.child(caption(
                format!("Custom address · {}", value(&c.address, cx)),
                cx,
            ));
        }
        if local && !custom && !listening {
            body = body.child(caption(
                concat!(
                    "Creating an invitation opens HTTPS on all interfaces on port 7614. ",
                    "Use a trusted network. Access stays on until you disable it."
                ),
                cx,
            ));
        }
        body = body
            .child(
                control("create-invite", "Create Invitation", true, cx)
                    .disabled(
                        self.busy || !valid_user || !c.scopes.contains(&true) || data.is_null(),
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        let mut form = v.connections.invitation(cx);
                        if form.address.is_empty()
                            && form.pin.is_empty()
                            && let Some(profile) = &v.hosts.current
                        {
                            form.pin = profile.pin.clone();
                        }
                        v.start(Job::Work(Command::Invite(form)));
                        cx.notify()
                    })),
            )
            .child(heading("Pending Invitations"));
        let mut pending = 0;
        for (i, p) in items(&data["invites"]).enumerate() {
            let Some(left) = remaining(p) else {
                continue;
            };
            pending += 1;
            let name = p["client_name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("New device");
            body = body.child(
                row()
                    .gap_2()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(name.to_owned())
                            .child(caption(
                                format!("{} · expires in {}m {}s", scopes(p), left / 60, left % 60),
                                cx,
                            )),
                    )
                    .child(
                        task(
                            ("cancel-invite", i),
                            "Cancel",
                            Command::Revoke("pairings", text(&p["id"]), Page::Devices),
                            cx,
                        )
                        .disabled(self.busy),
                    ),
            );
        }
        if pending == 0 {
            body = body.child(caption("No pending invitations", cx));
        }
        body = body.child(self.device_list(data, Page::Devices, cx));
        if local && listening {
            body = body.child(
                row()
                    .gap_2()
                    .child(caption(
                        format!("HTTPS open on port {}", data["access"]["port"]),
                        cx,
                    ))
                    .child(
                        task(
                            "access",
                            "Disable network access",
                            Command::Access(false),
                            cx,
                        )
                        .disabled(self.busy),
                    ),
            );
        }
        body.child(
            task(
                "reload-invites",
                "Refresh",
                Command::Visit(Page::Devices),
                cx,
            )
            .disabled(self.busy),
        )
    }

    pub(crate) fn certificate_notice(&self, access: &Value, cx: &Context<Self>) -> Option<Div> {
        let address = access["tls_advertised_address"].as_str()?;
        if access["tls_address_mismatch"] != true {
            return None;
        }
        let confirming = self.connections.confirm.as_deref() == Some("reissue-certificate");
        let mut body = column().gap_2().child(notice(
            &format!("The HTTPS certificate does not cover {address}. Clients that verify the host name or IP address will fail to connect."),
            cx,
        ));
        if confirming {
            body = body
                .child("Every paired device must re-pair with a new invitation. Continue?")
                .child(
                    row()
                        .gap_2()
                        .child(
                            control("cancel-reissue-certificate", "Cancel", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.connections.confirm = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            control(
                                "confirm-reissue-certificate",
                                "Re-issue and require re-pairing",
                                true,
                                cx,
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.connections.confirm = None;
                                v.start(Job::Work(Command::ReissueCertificate));
                                cx.notify();
                            })),
                        ),
                );
        } else {
            body = body.child(
                control("reissue-certificate", "Re-issue certificate…", false, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.connections.confirm = Some("reissue-certificate".into());
                        cx.notify();
                    })),
            );
        }
        Some(body)
    }

    pub fn device_list(&self, data: &Value, page: Page, cx: &Context<Self>) -> Div {
        let mut body = section_card(cx).child(heading("Paired Devices and API Keys"));
        if items(&data["clients"]).next().is_none() {
            body = body.child(caption("No paired devices", cx));
        }
        for (i, d) in items(&data["clients"]).enumerate() {
            let id = text(&d["id"]);
            let confirm = self.connections.confirm.as_ref() == Some(&id);
            let mut line =
                row()
                    .gap_2()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(text(&d["name"]))
                            .child(caption(
                                if d["revoked_at"].is_null() {
                                    scopes(d)
                                } else {
                                    "Revoked".into()
                                },
                                cx,
                            )),
                    );
            if d["revoked_at"].is_null() {
                line = if confirm {
                    line.child("Revoke access?")
                        .child(control(("cancel-revoke", i), "Cancel", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.connections.confirm = None;
                                cx.notify()
                            }),
                        ))
                        .child(
                            task(
                                ("revoke", i),
                                "Revoke",
                                Command::Revoke("clients", id, page.clone()),
                                cx,
                            )
                            .disabled(self.busy),
                        )
                } else {
                    line.child(
                        control(("revoke-device", i), "Revoke…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.connections.confirm = Some(id.clone());
                                cx.notify()
                            })),
                    )
                };
            }
            body = body.child(line);
        }
        body
    }

    pub fn users_panel(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let host = value(&c.host_name, cx);
        let user = value(&c.new_user, cx);
        let mut body = section_card(cx)
            .child(heading("Host Identity"))
            .child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(input("Host name", &c.host_name, cx)))
                    .child(
                        task(
                            "rename-host",
                            "Rename",
                            Command::RenameHost(host.clone()),
                            cx,
                        )
                        .disabled(
                            self.busy
                                || host.is_empty()
                                || self.panel["daemon"]["display_name"] == host,
                        ),
                    ),
            )
            .child(heading("Users"));
        if items(&self.panel["users"]).any(|u| u["role"] == "member") {
            body = body.child(notice(&text(&self.panel["warning"]), cx));
        }
        for (i, u) in items(&self.panel["users"]).enumerate() {
            body = body.child(
                row()
                    .justify_between()
                    .child(text(&u["name"]))
                    .child(caption(
                        format!("{} · {} devices", text(&u["role"]), u["device_count"]),
                        cx,
                    )),
            );
            use gpui_kit::component::switch::Switch;
            let id = text(&u["id"]);
            let member = u["role"] == "member";
            for (key, label) in [
                ("agent_allowed", "Agent access"),
                ("remote_computer_use", "Computer use from paired devices"),
            ] {
                if !member && key == "agent_allowed" {
                    continue;
                }
                let id = id.clone();
                body = body.child(
                    Switch::new((key, i))
                        .label(label)
                        .checked(u[key] == true)
                        .disabled(
                            self.busy
                                || (key == "remote_computer_use"
                                    && u["agent_allowed"] != true
                                    && u[key] != true),
                        )
                        .on_change(cx.listener(move |v, on, _, cx| {
                            let mut patch = serde_json::json!({(key):*on});
                            if key == "agent_allowed" && !on {
                                patch["remote_computer_use"] = Value::Bool(false);
                            }
                            v.start(Job::Work(Command::EditUser(id.clone(), patch)));
                            cx.notify()
                        })),
                );
            }
            if member {
                let key = format!("user-{id}");
                if c.confirm.as_ref() == Some(&key) {
                    body=body.child(notice("Removing this user signs out their devices and permanently deletes their chats, memories, generations, sessions and files.",cx))
                        .child(row().gap_2().child(control(("cancel-user",i),"Cancel",false,cx).on_click(cx.listener(|v,_,_,cx|{v.connections.confirm=None;cx.notify()})))
                            .child(task(("delete-user",i),"Delete User and Data",Command::Revoke("users",id,Page::Users),cx).disabled(self.busy)));
                } else {
                    body = body.child(
                        control(("remove-user", i), "Remove User…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.connections.confirm = Some(key.clone());
                                cx.notify()
                            })),
                    );
                }
            }
        }
        body.child(
            row()
                .gap_2()
                .child(div().flex_1().child(Input::new(&c.new_user)))
                .child(
                    task("add-user", "Add User", Command::AddUser(user.clone()), cx)
                        .disabled(self.busy || user.is_empty()),
                ),
        )
        .child(self.device_list(&self.panel, Page::Users, cx))
    }
}

fn seconds_left(expiry: &Value) -> u64 {
    expiry.as_u64().unwrap_or_default().saturating_sub(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}
