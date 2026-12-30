//! The sidebar sheet and Manage pages use the same connection forms. Keep their
//! server responses separate from the chat, model or agent panel under the sheet.
use super::*;
use brazier_protocol::{
    nearby::{Browser, Host as Nearby},
    pairing_code::Code,
};
use pairing::{Connection, Invitation, Profile, Route, remaining};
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
    editing_profile: Option<Profile>,
    allow_private_http: bool,
    code: Entity<InputState>,
    /// Where the typed code is from, when the host is not found by itself.
    host_address: Entity<InputState>,
    /// Hosts with an invitation waiting, while the Pair form is open.
    pub(crate) nearby: Vec<Nearby>,
    nearby_choice: Option<String>,
    search: Option<Task<()>>,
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
    rename_user: Option<String>,
    rename_user_name: Entity<InputState>,
    member_folder: Option<(String, String, bool)>,
    pub devices: Value,
    pub invite: Option<(Value, Arc<Image>)>,
    pub confirm: Option<String>,
    confirm_repair: bool,
    pub error: Option<String>,
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn scopes(value: &Value) -> String {
    items(&value["scopes"])
        .filter_map(Value::as_str)
        .map(scope_label)
        .collect::<Vec<_>>()
        .join(", ")
}

fn value(field: &Entity<InputState>, cx: &App) -> String {
    field.read(cx).value().trim().to_owned()
}

fn input(label: &'static str, field: &Entity<InputState>, cx: &App) -> Div {
    row().gap_2().child(caption(label, cx).w(px(132.))).child(
        div()
            .flex_1()
            .min_w_0()
            .child(crate::ember::field(field, cx).aria_label(label)),
    )
}

impl Connections {
    pub fn new(w: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let code = cx.new(|cx| {
            InputState::new(w, cx).placeholder("Code from the host, such as 123-456-789")
        });
        cx.subscribe_in(&code, w, |v, code, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                v.review_invitation(cx);
            } else if matches!(event, InputEvent::Change) {
                // A pasted invitation carries a longer secret than the short
                // code on the host's screen, so do not show it.
                let secret = code.read(cx).value().len() > 24;
                code.update(cx, |s, cx| s.set_masked(secret, w, cx));
            }
            cx.notify();
        })
        .detach();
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
            key: field("API key (optional when authentication is disabled)", true),
            pin: field("Optional for a self-signed certificate", false),
            editing: None,
            editing_profile: None,
            allow_private_http: false,
            code,
            host_address: field("Only if it is not listed, such as 192.168.1.20", false),
            nearby: Vec::new(),
            nearby_choice: None,
            search: None,
            review: Value::Null,
            device: field("Device name (optional)", false),
            address: field("https://host.example", false),
            certificate: field("For self-signed certificates", false),
            advanced: false,
            route: Route::Automatic,
            scopes: [true, false, false],
            user: None,
            new_user: field("New user’s name", false),
            rename_user_name: field("User’s name", false),
            rename_user: None,
            member_folder: None,
            host_name: field("Host’s name", false),
            devices: Value::Null,
            invite: None,
            confirm: None,
            confirm_repair: false,
            error: None,
        }
    }

    pub fn pending(&self) -> bool {
        self.invite.is_some() || items(&self.devices["invites"]).any(|p| remaining(p).is_some())
    }

    pub fn expire(&mut self) {
        if let Some((invite, _)) = &self.invite
            && seconds_left(&invite["expiresAt"]) == 0
        {
            self.invite = None;
        }
    }

    pub fn update_devices(&mut self, data: Value) {
        if let Some((invite, _)) = &self.invite
            && !items(&data["invites"])
                .any(|p| p["id"] == invite["pairingId"] && remaining(p).is_some())
        {
            self.invite = None;
        }
        self.devices = data;
    }

    pub fn update_users(&mut self, data: &Value, w: &mut Window, cx: &mut Context<Desktop>) {
        self.confirm = None;
        self.rename_user = None;
        self.member_folder = None;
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

    pub(crate) fn edit(
        &mut self,
        profile: Option<&Profile>,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.tab = Tab::Add;
        self.editing = profile.map(|p| p.id.clone());
        self.editing_profile = profile.cloned();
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

    /// The host a typed code is for: the chosen one, or the only one.
    fn nearby_host(&self) -> Option<&Nearby> {
        match &self.nearby_choice {
            Some(id) => self.nearby.iter().find(|host| host.instance_id == *id),
            None => None,
        }
        .or(match self.nearby.as_slice() {
            [only] => Some(only),
            _ => None,
        })
    }

    fn device_allowed_scopes(&self) -> Option<Vec<&'static str>> {
        let scopes = self.devices["session"]["access"]["allowed_scopes"].as_array()?;
        Some(
            scopes
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|scope| {
                    SCOPES
                        .iter()
                        .find(|(key, _)| *key == scope)
                        .map(|(key, _)| *key)
                })
                .collect(),
        )
    }

    fn invitation(&self, cx: &App) -> Invitation {
        let allowed = self.device_allowed_scopes();
        Invitation {
            name: value(&self.device, cx),
            scopes: SCOPES
                .into_iter()
                .zip(self.scopes)
                .filter_map(|((key, _), on)| {
                    (on && allowed
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(&key)))
                    .then_some(key)
                })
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

    /// Watch the network for hosts with an invitation waiting, only for as
    /// long as the form that lists them is on screen.
    pub fn watch_nearby_hosts(&mut self, cx: &mut Context<Self>) {
        let c = &mut self.connections;
        let wanted = c.tab == Tab::Pair
            && !c.review.is_object()
            && (self.picker == Some(Picker::Connections) || self.page == Page::Host);
        if !wanted {
            c.search = None;
            c.nearby.clear();
            return;
        }
        // Tests must not depend on what is on the network around them.
        if c.search.is_some() || cfg!(test) {
            return;
        }
        let Ok(mut browser) = Browser::new() else {
            return;
        };
        c.search = Some(cx.spawn(async move |view, cx| {
            while let Some(hosts) = browser.changed().await {
                let shown = view.update(cx, |v, cx| {
                    v.connections.nearby = hosts
                        .into_iter()
                        .filter(|host| host.pairing_name.is_some())
                        .collect();
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
        }));
    }

    fn review_invitation(&mut self, cx: &mut Context<Self>) {
        let c = &mut self.connections;
        let entered = value(&c.code, cx);
        if self.busy || entered.is_empty() {
            return;
        }
        c.error = None;
        let address = value(&c.host_address, cx);
        let command = if Code::parse(&entered).is_some() {
            let origins = if address.is_empty() {
                c.nearby_host()
                    .map(|host| host.origins.clone())
                    .ok_or_else(|| {
                        if c.nearby.is_empty() {
                            "No host found yet. Create the invitation on the host first, or enter the host’s address."
                        } else {
                            "Choose the host that shows this code."
                        }
                        .to_owned()
                    })
            } else {
                crate::pairing::typed_origin(&address)
                    .map(|origin| vec![origin])
                    .map_err(|error| format!("{error:#}"))
            };
            origins.map(|origins| Command::CheckCode(entered, origins))
        } else if entered
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c.is_whitespace())
        {
            Err("The code has 9 digits. Check it on the host.".to_owned())
        } else {
            Ok(Command::CheckInvite(entered))
        };
        match command {
            Ok(command) => self.start(Job::Work(command)),
            Err(error) => c.error = Some(error),
        }
        cx.notify();
    }

    /// Where a typed code goes: nearby hosts first, an address for the rest.
    fn nearby_hosts(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let typed = !value(&c.host_address, cx).is_empty();
        let chosen = c
            .nearby_host()
            .filter(|_| !typed)
            .map(|host| host.instance_id.as_str());
        let mut list = column().gap_1();
        for (i, host) in c.nearby.iter().enumerate() {
            let id = host.instance_id.clone();
            let name = host.pairing_name.clone().unwrap_or_default();
            let address = host.origins.first().cloned().unwrap_or_default();
            let selected = chosen == Some(id.as_str());
            list = list.child(
                control(
                    ("nearby-host", i),
                    format!("{name} · {}", address.trim_start_matches("https://")),
                    selected,
                    cx,
                )
                .icon(if selected {
                    Glyph::CircleCheck
                } else {
                    Glyph::Cloud
                })
                .toggled(selected)
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, w, cx| {
                    let c = &mut v.connections;
                    c.nearby_choice = Some(id.clone());
                    c.error = None;
                    c.host_address.update(cx, |s, cx| s.set_value("", w, cx));
                    c.code.read(cx).focus_handle(cx).focus(w, cx);
                    cx.notify();
                })),
            );
        }
        column()
            .gap_2()
            .child(caption(
                match c.nearby.len() {
                    0 => "Looking for hosts with an invitation waiting on this network…",
                    1 => "Found on this network",
                    _ => "Choose the host that shows the code",
                },
                cx,
            ))
            .when(!c.nearby.is_empty(), |d| d.child(list))
            .child(input("Host address", &c.host_address, cx))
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
            if tab == Tab::Invite
                && (self.picker != Some(Picker::Connections) || !self.can_manage())
            {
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
                        v.watch_nearby_hosts(cx);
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
            .when_some(c.error.as_ref(), |d, error| {
                d.child(crate::ember::notice_kind(
                    error.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ))
            })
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
                    .disabled(self.busy || value(&c.origin, cx).is_empty())
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let c = &v.connections;
                        let address = value(&c.origin, cx);
                        let pin = value(&c.pin, cx);
                        let key_value = value(&c.key, cx);
                        let name = value(&c.name, cx);
                        if save
                            && key_value.is_empty()
                            && let Some(profile) = c.editing_profile.clone()
                            && address == profile.origin
                            && pin == profile.pin
                            && profile.origin.starts_with("http://") == c.allow_private_http
                            && name != profile.name
                        {
                            // A rename is local metadata only: keep the stored credential and
                            // never require the host to be reachable.
                            v.connections.edit(None, w, cx);
                            v.rename_saved_host(profile.id, name, cx);
                            return;
                        }
                        let form = Connection {
                            id: c.editing.clone(),
                            name,
                            address,
                            pin,
                            key: key_value,
                            save,
                            allow_private_http: c.allow_private_http,
                        };
                        if v.has_unsaved_edits(cx) {
                            let guard_form = Connection {
                                id: form.id.clone(),
                                name: form.name.clone(),
                                address: form.address.clone(),
                                pin: form.pin.clone(),
                                key: form.key.clone(),
                                save: form.save,
                                allow_private_http: form.allow_private_http,
                            };
                            if v.guard_host_job(Job::Connect(Some(guard_form)), w, cx) {
                                return;
                            }
                        }
                        v.connections.key.update(cx, |s, cx| s.set_value("", w, cx));
                        v.start(Job::Connect(Some(form)));
                        cx.notify()
                    })),
            );
        }
        section_card(cx)
            .gap_3()
            .child(heading("Connect to a host"))
            .child(input("Name", &c.name, cx))
            .child(input("Host origin", &c.origin, cx))
            .child(input("API key", &c.key, cx))
            .child(input("Certificate SHA-256", &c.pin, cx))
            .child(
                crate::ember::toggle("private-http")
                    .label("Allow private-network HTTP")
                    .checked(c.allow_private_http)
                    .disabled(self.busy)
                    .on_change(cx.listener(|v, _, _, cx| {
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
                    "Leave the key blank to keep it for this address and certificate. Changing only the name saves locally without reconnecting.",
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
                                Ok(Some(runtime.spawn_blocking(move || crate::pairing::import_qr(&path)).await??))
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
                            let Some(code) = crate::pairing::scan_qr().await else {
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
                .on_click(cx.listener(|v, _, _, cx| v.review_invitation(cx)));
            let pasted = value(&c.code, cx).len() > 24;
            section_card(cx)
                .child(heading("Pair with a Host"))
                .child("On the other computer, open Connections → Invite Devices and create an invitation. Then enter the code it shows, or paste the full invitation.")
                .child(crate::ember::field(&c.code, cx).aria_label("Pairing code"))
                .when(!pasted, |d| d.child(self.nearby_hosts(cx)))
                .child(actions.child(paste).child(review))
        } else {
            let expires_at = review["pairing"]["expires_at"]
                .as_u64()
                .or_else(|| review["pairing"]["expiresAt"].as_u64());
            let expired = expires_at.is_some_and(|at| at <= now_epoch());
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
                    .disabled(self.busy || expired),
                );
            actions = actions.child(
                task(
                    "save-invite",
                    "Pair and Save",
                    Command::Claim(c.review.clone(), true),
                    cx,
                )
                .disabled(self.busy || expired),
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
            if let Some(at) = expires_at.filter(|_| !expired) {
                let seconds = at.saturating_sub(now_epoch());
                body = body.child(
                    caption(
                        format!("Invitation expires in {}m {}s", seconds / 60, seconds % 60),
                        cx,
                    )
                    .text_color(if seconds <= 60 {
                        cx.theme().danger
                    } else {
                        cx.theme().secondary_foreground
                    }),
                );
            }
            if expired {
                body = body.child(crate::ember::notice_kind(
                    "This invitation has expired. Ask the host for a new one.",
                    crate::ember::NoticeKind::Warning,
                    cx,
                ));
            }
            let data_scope = &review["data_scope"];
            if data_scope.is_object() {
                let summary = text(&data_scope["summary"]);
                let scope_lines = items(&data_scope["scopes"])
                    .filter_map(|scope| {
                        Some(format!(
                            "{} · {}",
                            scope["scope"].as_str()?,
                            scope["summary"].as_str()?
                        ))
                    })
                    .collect::<Vec<_>>();
                let mut card = column()
                    .gap_1()
                    .p_2()
                    .rounded(px(7.))
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(caption("What this device can see", cx))
                    .when(!summary.is_empty(), |d| d.child(summary))
                    .when(!scope_lines.is_empty(), |d| {
                        d.child(caption(scope_lines.join("\n"), cx))
                    });
                if data_scope["can_read_other_users_data"] == false {
                    card = card.child(caption(
                        "Private data stays with its owner. Other members cannot see each other's conversations, memories or files.",
                        cx,
                    ));
                }
                if data_scope["host_computer_access"] == true {
                    card = card.child(
                        caption(
                            "Agent access lets this device edit files and run commands on this host's computer.",
                            cx,
                        )
                        .text_color(cx.theme().warning),
                    );
                }
                body = body.child(card);
            }
            body = body.child(caption(
                if review["user"]["role"] == "admin" {
                    "Joining as the host owner gives this device full access to the host and its users."
                } else {
                    "This is a member device for this user. The host admin can see and revoke it at any time; it does not gain access to other users' data."
                },
                cx,
            ));
            for warning in items(&review["warnings"])
                .filter_map(|v| v["message"].as_str().or_else(|| v.as_str()))
            {
                body = body.child(notice(warning, cx));
            }
            let reachability = if review["preview_reachability"].is_object() {
                &review["preview_reachability"]
            } else {
                &review["previewReachability"]
            };
            if reachability.is_object() {
                let mut reach = caption("Reachability", cx);
                if let Some(advice) = reachability["advice"].as_str().filter(|a| !a.is_empty()) {
                    let warning = reachability["listening"] == false
                        || reachability["has_lan_address"] == false
                        || reachability["listener_available"] == false;
                    reach = reach.child(
                        caption(advice.to_owned(), cx)
                            .when(warning, |d| d.text_color(cx.theme().warning)),
                    );
                }
                let addresses: Vec<&Value> = items(&reachability["addresses"]).collect();
                if !addresses.is_empty() {
                    let lines = addresses
                        .iter()
                        .filter_map(|entry| {
                            let address = entry["address"].as_str()?;
                            let scope = match entry["scope"].as_str() {
                                Some("tailscale") => "Tailscale",
                                Some("lan") => "Local network",
                                _ => "Network",
                            };
                            Some(match entry["url"].as_str() {
                                Some(url) if !url.is_empty() => {
                                    format!("{scope} · {address} · {url}")
                                }
                                _ => format!("{scope} · {address}"),
                            })
                        })
                        .collect::<Vec<_>>();
                    if !lines.is_empty() {
                        reach = reach.child(caption(lines.join("\n"), cx));
                    }
                }
                body = body.child(reach);
            }
            body.child(actions)
        }
    }

    pub fn invitation_form(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let data = &c.devices;
        let local = self.host == "This computer";
        let listening = data["access"]["listening"] == true;
        let access = self.access_json();
        let can_manage = access["can_manage"].as_bool().unwrap_or(true);
        let mut body = section_card(cx);
        if access.is_object() {
            body = body.child(access_summary(&access, cx));
        }
        if !can_manage {
            return body
                .child(notice(
                    "Creating invitations and managing paired devices requires the management scope. This device can still chat and use the data allowed to its signed-in user.",
                    cx,
                ))
                .when(
                    !text(&access["data_scope"]["description"]).is_empty(),
                    |d| d.child(caption(text(&access["data_scope"]["description"]), cx)),
                );
        }
        if local && data["access"]["identity_damaged"] == true {
            body = body.child(notice(
                "The pairing certificate is damaged. HTTPS is off. Use Re-pair to replace it.",
                cx,
            ));
        }
        if let Some((invite, image)) = &c.invite {
            let encoded = crate::pairing::encode(invite);
            let short_code = text(&invite["shortCode"]);
            let seconds = seconds_left(&invite["expiresAt"]);
            if seconds > 0 {
                body=body.child(heading("Scan with the Other Device"))
                    .child(row().gap_3().child(img(image.clone()).size(px(210.)).flex_shrink_0())
                        .child(column().gap_2().flex_1().min_w_0()
                            .when(!short_code.is_empty(), |d| {
                                d.child(caption("Or type this code on the other computer", cx))
                                    .child(
                                        div()
                                            .id("pairing-code")
                                            .role(Role::Status)
                                            .aria_label(format!("Pairing code {short_code}"))
                                            .text_size(px(28.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(short_code.clone()),
                                    )
                            })
                            .child(div().truncate().child(
                                // As it is typed on the other computer.
                                text(&invite["origin"]).trim_start_matches("https://").to_owned(),
                            ))
                            .child(caption(format!("Expires in {}m {}s",seconds/60,seconds%60),cx))
                            .child(
                                crate::ember::copy_button(
                                    "copy-invite",
                                    "copy-invite",
                                    "Copy Invitation",
                                    encoded.clone(),
                                    self.copy_feedback_is_copied("copy-invite"),
                                    cx,
                                )
                                .map(|b| crate::ember::accent_tint(b, cx)),
                            )
                            .child("On the other device, open Connections → Pair. Keep this invitation private.")));
            }
            if let Some(reach) = invite.get("previewReachability").filter(|r| r.is_object()) {
                if let Some(advice) = reach["advice"].as_str().filter(|a| !a.is_empty()) {
                    body = body.child(notice(advice, cx));
                }
                for address in items(&reach["addresses"]) {
                    let scope = match address["scope"].as_str() {
                        Some("tailscale") => "Tailscale",
                        Some("lan") => "Local network",
                        _ => "Network",
                    };
                    let detail = address["url"]
                        .as_str()
                        .unwrap_or_else(|| address["address"].as_str().unwrap_or(""));
                    if !detail.is_empty() {
                        body = body.child(caption(format!("Suggested · {scope} · {detail}"), cx));
                    }
                }
            }
            for warning in invite
                .get("warnings")
                .into_iter()
                .flat_map(items)
                .filter_map(|w| w["message"].as_str().or_else(|| w.as_str()))
            {
                body = body.child(notice(warning, cx));
            }
        }
        body = body
            .child(heading("Create a one-time invitation"))
            .child(crate::ember::field(&c.device, cx));
        let allowed_scopes: Option<Vec<&str>> = access["allowed_scopes"]
            .as_array()
            .map(|scopes| scopes.iter().filter_map(Value::as_str).collect());
        for (i, (key, label)) in SCOPES.into_iter().enumerate() {
            let allowed = allowed_scopes
                .as_ref()
                .is_none_or(|scopes| scopes.contains(&key));
            if !allowed {
                continue;
            }
            body = body.child(
                crate::ember::toggle(key)
                    .label(label)
                    .checked(c.scopes[i])
                    .disabled(self.busy)
                    .on_change(cx.listener(move |v, enabled, _, cx| {
                        v.connections.scopes[i] = *enabled;
                        cx.notify()
                    })),
            );
        }
        if let Some(scopes) = allowed_scopes
            .as_ref()
            .filter(|scopes| scopes.len() < SCOPES.len())
        {
            body = body.child(caption(
                format!(
                    "This device may only grant the scopes allowed to it: {}.",
                    scopes.join(", ")
                ),
                cx,
            ));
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
        body = body.child(caption(
            "Members only see their own conversations, memories, generations, files and agent sessions on this host. Inviting a member device does not expose another user's private data.",
            cx,
        ));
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
            let port = data["access"]["openai_server"]["port"]
                .as_u64()
                .or_else(|| data["access"]["port"].as_u64())
                .filter(|&p| p > 0)
                .unwrap_or(7614);
            body = body.child(caption(
                format!(
                    "Creating an invitation opens HTTPS on all interfaces on port {port}. Use a trusted network. Paired devices keep access until you remove them."
                ),
                cx,
            ));
        }
        let any_scope = SCOPES.into_iter().enumerate().any(|(i, (key, _))| {
            c.scopes[i]
                && allowed_scopes
                    .as_ref()
                    .is_none_or(|scopes| scopes.contains(&key))
        });
        body = body
            .child(
                control("create-invite", "Create Invitation", true, cx)
                    .disabled(self.busy || !valid_user || !any_scope || data.is_null())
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
                            .child(
                                row().gap_2().flex_wrap().child(name.to_owned()).when_some(
                                    p["user_name"]
                                        .as_str()
                                        .or_else(|| p["assigned_user_name"].as_str())
                                        .filter(|n| !n.is_empty()),
                                    |r, user| r.child(caption(format!("for {user}"), cx)),
                                ),
                            )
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
        if local && data["access"]["can_repair"] == true {
            body = if c.confirm_repair {
                body.child(notice(
                    "Replace this host’s pairing certificate? Every paired device will be disconnected and must re-pair. Pending invitations will be cancelled.",
                    cx,
                ))
                .child(row().gap_2().child(
                    control("cancel-repair", "Cancel", false, cx).on_click(cx.listener(|v, _, _, cx| {
                        v.connections.confirm_repair = false;
                        cx.notify();
                    })),
                ).child(control("confirm-repair", "Re-pair", false, cx).danger().disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.connections.confirm_repair = false;
                        v.start(Job::Work(Command::RepairDevices));
                        cx.notify();
                    }))))
            } else {
                body.child(
                    control("re-pair", "Re-pair…", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.connections.confirm_repair = true;
                            cx.notify();
                        })),
                )
            };
        }
        if local && listening {
            body = body.child(
                row()
                    .gap_2()
                    .child(caption(
                        format!("HTTPS open on port {}", data["access"]["port"]),
                        cx,
                    ))
                    .child(
                        task("access", "Turn off pairing", Command::Access(false), cx)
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

    pub fn device_list(&self, data: &Value, page: Page, cx: &Context<Self>) -> Div {
        let mut body = section_card(cx).child(heading("Paired Devices and API Keys"));
        if items(&data["clients"]).next().is_none() {
            body = body.child(caption("No paired devices", cx));
        }
        for (i, d) in items(&data["clients"]).enumerate() {
            let id = text(&d["id"]);
            let confirm = self.connections.confirm.as_ref() == Some(&id);
            let mut detail = Vec::new();
            if !d["revoked_at"].is_null() {
                detail.push("Revoked".to_owned());
            } else {
                detail.push(scopes(d));
            }
            if let Some(owner) = d["user_name"]
                .as_str()
                .or_else(|| d["user"]["name"].as_str())
                .filter(|name| !name.is_empty())
            {
                detail.push(format!("user {owner}"));
            }
            for (field, label) in [("created_at", "created"), ("last_used_at", "last used")] {
                if let Some(value) = d[field].as_str().filter(|v| !v.is_empty()) {
                    detail.push(format!(
                        "{label} {}",
                        crate::ember::humanize_timestamp(value)
                    ));
                }
            }
            let mut line = row().gap_2().child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(
                        if text(&d["name"]).is_empty() {
                            "Unnamed device".to_owned()
                        } else {
                            text(&d["name"])
                        },
                    ))
                    .child(caption(detail.join(" · "), cx)),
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

    fn member_folders(
        &self,
        user: &Value,
        folders: &[Value],
        index: usize,
        cx: &Context<Self>,
    ) -> Div {
        let id = text(&user["id"]);
        let name = text(&user["name"]);
        let mut body = column()
            .gap(px(space::SM))
            .child(caption("Agent folders", cx));
        for (n, path) in folders.iter().filter_map(Value::as_str).enumerate() {
            let user = id.clone();
            let chosen = path.to_owned();
            body = body.child(
                row()
                    .w_full()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(caption(chosen.clone(), cx)))
                    .child(
                        control(
                            format!("stop-sharing-{index}-{n}"),
                            "Stop sharing…",
                            false,
                            cx,
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.connections.member_folder =
                                Some((user.clone(), chosen.clone(), false));
                            cx.notify();
                        })),
                    ),
            );
        }
        if let Some((_, path, share)) = self
            .connections
            .member_folder
            .as_ref()
            .filter(|(member, _, _)| member == &id)
        {
            let warning = if *share {
                format!(
                    "Share {path} with {name}? Their paired devices with Agent access can read and edit files and run commands in this folder."
                )
            } else {
                format!(
                    "Stop sharing {path} with {name}? This cancels their runs here and blocks their saved tasks until the folder is shared again. Files stay on this host."
                )
            };
            return body
                .child(crate::ember::notice_kind(
                    warning,
                    crate::ember::NoticeKind::Warning,
                    cx,
                ))
                .child(
                    row()
                        .gap_2()
                        .child(
                            control(("cancel-member-folder", index), "Cancel", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.connections.member_folder = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            task(
                                ("confirm-member-folder", index),
                                if *share {
                                    "Share folder"
                                } else {
                                    "Stop sharing"
                                },
                                Command::SetMemberWorkspace {
                                    user: id,
                                    path: path.clone(),
                                    share: *share,
                                },
                                cx,
                            )
                            .when(!share, |button| button.danger())
                            .disabled(self.busy),
                        ),
                );
        }
        if user["agent_allowed"] != true {
            return body;
        }
        body.child(
            control(("choose-member-folder", index), "Choose folder…", false, cx)
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, window, cx| {
                    let generation = v.connection_generation;
                    let user = id.clone();
                    let picker = cx.prompt_for_paths(PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: Some("Choose project folder".into()),
                    });
                    cx.spawn_in(window, async move |view, cx| {
                        let selected = picker.await;
                        let _ = view.update_in(cx, |v, _, cx| {
                            if v.connection_generation != generation
                                || v.page != Page::Users
                                || v.hosts.current.is_some()
                                || v.busy
                            {
                                return;
                            }
                            match selected {
                                Ok(Ok(Some(paths))) => {
                                    if let Some(path) = paths.first() {
                                        v.connections.member_folder =
                                            Some((user, path.display().to_string(), true));
                                    }
                                }
                                Ok(Ok(None)) => {}
                                _ => v.notice = "Could not open the folder picker.".into(),
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                })),
        )
    }

    pub fn users_panel(&self, cx: &Context<Self>) -> Div {
        let c = &self.connections;
        let access = self.access_json();
        let can_administer = self.can_administer_users();
        let mut body = section_card(cx);
        if !can_administer && access.is_object() {
            body = body.child(access_summary(&access, cx));
        }
        if !can_administer {
            return body
                .child(notice(
                    "Users and device administration requires the host owner or an administrator grant. This device can still use the features allowed to its signed-in user.",
                    cx,
                ))
                .when(
                    access["admin_scope_missing"].as_bool() == Some(true),
                    |d| d.child(caption("This user owns the host, but this device was not granted the management scope.", cx)),
                );
        }
        let host = value(&c.host_name, cx);
        let user = value(&c.new_user, cx);
        let computer_name = text(&self.panel["daemon"]["computer_name"]);
        let identity = section_card(cx)
            .child(heading("Host Identity"))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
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
                    )
                    .child(
                        task(
                            "reset-host-name",
                            "Reset to Computer Name",
                            Command::ResetHostName,
                            cx,
                        )
                        .disabled(
                            self.busy
                                || computer_name.is_empty()
                                || self.panel["daemon"]["custom_name"].is_null()
                                    && self.panel["daemon"]["display_name"] == computer_name,
                        )
                        .tooltip(match computer_name.as_str() {
                            "" => "This host did not report a computer name".to_owned(),
                            name => format!("Use {name} for this host"),
                        }),
                    ),
            )
            .when(!computer_name.is_empty(), |d| {
                d.child(caption(format!("Computer name · {computer_name}"), cx))
            });
        let mut users_card = section_card(cx).child(heading("Users"));
        let host_warning = text(&self.panel["warning"]);
        if items(&self.panel["users"]).any(|u| u["role"] == "member") && !host_warning.is_empty() {
            users_card = users_card.child(notice(&host_warning, cx));
        }
        let agent_warning = if host_warning.is_empty() {
            "Enabling Agent access lets this member's paired devices edit files and run commands on this host. Only enable it for someone you trust.".to_owned()
        } else {
            host_warning
        };
        users_card = users_card.child(caption(
            "A member's paired devices reach this host's files, commands and desktop only if you allow Agent access or Computer use. Removing a user deletes their data on this host.",
            cx,
        ));
        let mut body = users_card;
        for (i, u) in items(&self.panel["users"]).enumerate() {
            let id = text(&u["id"]);
            let member = u["role"] == "member";
            let owner = !member && u["role"] == "admin";
            let role_label = if owner {
                "Owner".to_owned()
            } else if member {
                "Member".to_owned()
            } else {
                text(&u["role"])
            };
            let devices = u["device_count"].as_u64().unwrap_or_default();
            body = body.child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(text(&u["name"])),
                            )
                            .when(owner, |r| {
                                r.child(crate::ember::badge(
                                    "Owner",
                                    crate::ember::Tone::Accent,
                                    cx,
                                ))
                            }),
                    )
                    .child(caption(
                        format!(
                            "{} · {} {}",
                            role_label,
                            devices,
                            if devices == 1 { "device" } else { "devices" }
                        ),
                        cx,
                    )),
            );
            let mut actions = row().gap_2().flex_wrap();
            if c.rename_user.as_deref() == Some(id.as_str()) {
                let name_value = c.rename_user_name.read(cx).value().trim().to_owned();
                body = body.child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(crate::ember::field(&c.rename_user_name, cx)),
                        )
                        .child(
                            task(
                                ("save-user-name", i),
                                "Save Name",
                                Command::RenameUser(id.clone(), name_value.clone()),
                                cx,
                            )
                            .disabled(self.busy || name_value.is_empty()),
                        )
                        .child(
                            control(("cancel-user-name", i), "Cancel", false, cx).on_click(
                                cx.listener(|v, _, _, cx| {
                                    v.connections.rename_user = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            } else {
                let current_name = text(&u["name"]);
                actions = actions.child(
                    control(("rename-user", i), "Rename…", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener({
                            let id = id.clone();
                            let current_name = current_name.clone();
                            move |v, _, w, cx| {
                                v.connections.rename_user = Some(id.clone());
                                v.connections
                                    .rename_user_name
                                    .update(cx, |s, cx| s.set_value(current_name.clone(), w, cx));
                                cx.notify();
                            }
                        })),
                );
            }
            if devices > 0 {
                let revoke_key = format!("revoke-devices-{id}");
                if c.confirm.as_ref() == Some(&revoke_key) {
                    body = body.child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(caption(
                                format!("Revoke all {devices} device(s) for {}?", text(&u["name"])),
                                cx,
                            ))
                            .child(
                                control(("cancel-revoke-devices", i), "Cancel", false, cx)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.connections.confirm = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                task(
                                    ("confirm-revoke-devices", i),
                                    "Revoke All Devices",
                                    Command::RevokeUserDevices(id.clone()),
                                    cx,
                                )
                                .danger()
                                .disabled(self.busy),
                            ),
                    );
                } else {
                    actions = actions.child(
                        control(("revoke-user-devices", i), "Revoke All Devices…", false, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.connections.confirm = Some(revoke_key.clone());
                                cx.notify();
                            })),
                    );
                }
            }
            body = body.child(actions);
            for (key, label) in [
                ("agent_allowed", "Agent access"),
                ("remote_computer_use", "Computer use from paired devices"),
            ] {
                if !member && key == "agent_allowed" {
                    continue;
                }
                if key == "remote_computer_use" && u[key].is_null() {
                    continue;
                }
                let closure_id = id.clone();
                let confirm_key = format!("agent-enable-{id}");
                body = body.child(
                    crate::ember::toggle((key, i))
                        .label(label)
                        .checked(u[key] == true)
                        .disabled(
                            self.busy
                                || (key == "remote_computer_use"
                                    && u["agent_allowed"] != true
                                    && u[key] != true),
                        )
                        .on_change(cx.listener(move |v, on, _, cx| {
                            if key == "agent_allowed" && *on {
                                v.connections.confirm = Some(confirm_key.clone());
                            } else {
                                let mut patch = serde_json::json!({(key):*on});
                                if key == "agent_allowed" && !on {
                                    patch["remote_computer_use"] = Value::Bool(false);
                                }
                                v.start(Job::Work(Command::EditUser(closure_id.clone(), patch)));
                            }
                            cx.notify()
                        })),
                );
                if key == "agent_allowed" {
                    let confirm_key = format!("agent-enable-{id}");
                    if c.confirm.as_ref() == Some(&confirm_key) && u["agent_allowed"] != true {
                        body = body
                            .child(crate::ember::notice_kind(
                                agent_warning.clone(),
                                crate::ember::NoticeKind::Warning,
                                cx,
                            ))
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        control(("cancel-agent-access", i), "Cancel", false, cx)
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.connections.confirm = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        control(
                                            ("confirm-agent-access", i),
                                            "Enable Agent access",
                                            true,
                                            cx,
                                        )
                                        .disabled(self.busy)
                                        .on_click(
                                            cx.listener({
                                                let id = id.clone();
                                                move |v, _, _, cx| {
                                                    v.connections.confirm = None;
                                                    v.start(Job::Work(Command::EditUser(
                                                        id.clone(),
                                                        serde_json::json!({"agent_allowed": true}),
                                                    )));
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    ),
                            );
                    }
                }
            }
            if member
                && self.hosts.current.is_none()
                && let Some(folders) = u["agent_workspaces"].as_array()
                && (u["agent_allowed"] == true || !folders.is_empty())
            {
                body = body.child(self.member_folders(u, folders, i, cx));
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
        let users_section = body.child(
            row()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::ember::field(&c.new_user, cx)),
                )
                .child(
                    task("add-user", "Add User", Command::AddUser(user.clone()), cx)
                        .disabled(self.busy || user.is_empty()),
                ),
        );
        column()
            .w_full()
            .gap(px(space::MD))
            .child(identity)
            .when(access.is_object(), |d| d.child(access_summary(&access, cx)))
            .child(users_section)
            .child(self.device_list(&self.panel, Page::Users, cx))
    }
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn seconds_left(expiry: &Value) -> u64 {
    expiry.as_u64().unwrap_or_default().saturating_sub(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}

/// The names used on the invitation form for the scopes a host reports.
fn scope_label(scope: &str) -> String {
    SCOPES
        .iter()
        .find(|(key, _)| *key == scope)
        .map_or_else(|| scope.to_owned(), |(_, label)| (*label).to_owned())
}

pub(crate) fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn access_summary(access: &Value, cx: &App) -> Div {
    let device = &access["device"];
    let mut card = section_card(cx).child(heading("This device on this host"));
    let name = text(&access["membership"]["user_name"]);
    let role = text(&access["role"]);
    if name.is_empty() && role.is_empty() {
        card = card.child(caption(
            "Host identity and access details are unavailable until the host responds.",
            cx,
        ));
    } else {
        card = card.child(format!(
            "{} · {} · {}",
            if name.is_empty() {
                "Unknown user".to_owned()
            } else {
                name
            },
            if role.is_empty() {
                "unknown role".to_owned()
            } else {
                sentence_case(&role)
            },
            if access["can_manage"] == true {
                "can manage this host"
            } else {
                "cannot manage this host"
            }
        ));
        // The host's own app signs in with a built-in key, which has no device
        // name worth showing.
        let device_name = text(&device["name"]);
        if device["kind"] != "bootstrap" && !device_name.is_empty() {
            card = card.child(caption(format!("Paired as {device_name}"), cx));
        }
    }
    let scopes = items(&access["allowed_scopes"])
        .filter_map(Value::as_str)
        .map(scope_label)
        .collect::<Vec<_>>();
    if !scopes.is_empty() {
        card = card.child(caption(format!("Can use · {}", scopes.join(", ")), cx));
    }
    if let Some(description) = access["data_scope"]["description"]
        .as_str()
        .filter(|d| !d.is_empty())
    {
        card = card.child(caption(description.to_owned(), cx));
    }
    for warning in
        items(&access["warnings"]).filter_map(|w| w["message"].as_str().or_else(|| w.as_str()))
    {
        card = card.child(caption(warning.to_owned(), cx).text_color(cx.theme().warning));
    }
    card
}
