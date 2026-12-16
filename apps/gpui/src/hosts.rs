use super::*;
use pairing::{HostHealth, Profile};

#[derive(Default)]
pub struct Hosts {
    pub current: Option<Profile>,
    pub saved: Vec<Profile>,
    pub switching: bool,
    loading: bool,
    pub error: Option<String>,
    pub health: std::collections::HashMap<String, HostHealth>,
}

const LOCAL: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This computer"
};

impl Hosts {
    fn selected(&self, profile: &Profile) -> bool {
        self.current
            .as_ref()
            .is_some_and(|p| p.id == profile.id && p.origin == profile.origin)
    }
}

impl Desktop {
    pub fn host_name(&self) -> &str {
        if self.host == "This computer" {
            LOCAL
        } else if let Some(profile) = &self.hosts.current {
            &profile.name
        } else {
            &self.host
        }
    }

    pub fn probe_host(&mut self, profile: Profile, cx: &mut Context<Self>) {
        let id = profile.id.clone();
        self.hosts.health.insert(id.clone(), HostHealth::Checking);
        let work = self.runtime.spawn(async move { pairing::ping(&profile).await });
        cx.spawn(async move |this, cx| {
            let health = work.await.unwrap_or_else(|error| {
                HostHealth::Unreachable(format!("Health check failed · {error}"))
            });
            let _ = this.update(cx, |v, cx| {
                if v.hosts.saved.iter().any(|p| p.id == id) {
                    v.hosts.health.insert(id, health);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn probe_saved_hosts(&mut self, cx: &mut Context<Self>) {
        for profile in self.hosts.saved.clone() {
            let already = self
                .hosts
                .health
                .get(&profile.id)
                .is_some_and(|health| *health == HostHealth::Checking);
            if !already {
                self.probe_host(profile, cx);
            }
        }
    }

    pub fn rename_saved_host(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            self.connections.error = Some("Enter a host name.".into());
            cx.notify();
            return;
        }
        let work_id = id.clone();
        let work = self.runtime.spawn(async move {
            let profile = pairing::rename_profile(&work_id, &name).await?;
            anyhow::Ok(profile)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok(profile) => {
                        if let Some(saved) = v.hosts.saved.iter_mut().find(|p| p.id == id) {
                            *saved = profile.clone();
                        }
                        if v.hosts.current.as_ref().is_some_and(|p| p.id == id) {
                            v.hosts.current = Some(profile.clone());
                        }
                        if v.host == profile.origin {
                            v.host = profile.origin.clone();
                        }
                        v.notice = format!("Renamed host to {}.", profile.name);
                        v.connections.error = None;
                        cx.notify();
                    }
                    Err(error) => {
                        v.connections.error = Some(format!("{error:#}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn clear_saved_key(&mut self, id: String, cx: &mut Context<Self>) {
        let work_id = id.clone();
        let work = self.runtime.spawn(async move {
            let profile = pairing::clear_api_key(&work_id).await?;
            anyhow::Ok(profile)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok(profile) => {
                        if let Some(saved) = v.hosts.saved.iter_mut().find(|p| p.id == id) {
                            *saved = profile.clone();
                        }
                        if v.hosts.current.as_ref().is_some_and(|p| p.id == id) {
                            v.hosts.current = Some(profile);
                        }
                        v.connections.confirm = None;
                        v.connections.error = None;
                        v.notice = "Cleared the saved API key for this host. The host profile was kept.".into();
                        cx.notify();
                    }
                    Err(error) => {
                        v.connections.error = Some(format!("Could not clear the saved key · {error:#}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn open_connections(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.picker = Some(Picker::Connections);
        self.underlying_connections = Some(std::mem::replace(
            &mut self.connections,
            connections::Connections::new(w, cx),
        ));
        self.connections.name.read(cx).focus_handle(cx).focus(w, cx);
        self.probe_saved_hosts(cx);
        cx.notify();
    }

    pub fn restore_connections(&mut self) {
        if let Some(form) = self.underlying_connections.take() {
            self.connections = form;
        }
    }

    pub fn open_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_return = window.focused(cx);
        self.picker = Some(Picker::Hosts);
        self.overlay_focus.focus(window, cx);
        self.hosts.error = None;
        self.refresh_hosts(cx);
        cx.notify();
    }

    // Reading the OS credential store must not take over the current page, clear a draft
    // or compete with a streaming request on the session worker.
    pub fn refresh_hosts(&mut self, cx: &mut Context<Self>) {
        if self.hosts.loading {
            return;
        }
        self.hosts.loading = true;
        self.hosts.error = None;
        let profiles = self.runtime.spawn(pairing::saved());
        cx.spawn(async move |this, cx| {
            let result = profiles
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = this.update(cx, |v, cx| {
                v.hosts.loading = false;
                match result {
                    Ok(profiles) => {
                        v.hosts.saved = profiles;
                        v.hosts.health.retain(|id, _| v.hosts.saved.iter().any(|p| &p.id == id));
                        v.probe_saved_hosts(cx);
                    }
                    Err(e) => {
                        v.hosts.saved.clear();
                        v.hosts.error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn host_row(
        &self,
        index: usize,
        name: &str,
        origin: Option<&str>,
        selected: bool,
        id: Option<String>,
        cx: &Context<Self>,
    ) -> Button {
        let remote = origin.is_some();
        let current = selected
            && ((self.picker == Some(Picker::Hosts)
                && self.sync_error.is_none()
                && (self.queue_client.is_some() || self.status.is_empty()))
                || (remote && id.is_none()));
        crate::ember::button(("host-option", index))
            .ghost()
            .cursor_pointer()
            .w_full()
            .h(px(44.))
            .px_2()
            .flex_shrink_0()
            .disabled(self.busy)
            .toggled(selected)
            .accessibility_label(name.to_owned())
            .tooltip(match (origin, id.as_deref().and_then(|id| self.hosts.health.get(id))) {
                (Some(origin), Some(health)) => format!("{origin} · {} · {}", health.label(), health.detail()),
                (Some(origin), None) => origin.to_owned(),
                (None, _) => name.to_owned(),
            })
            .child(Icon::new(if remote { Glyph::Cloud } else { Glyph::Monitor }).small())
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().truncate().text_size(px(13.)).child(name.to_owned()))
                    .when_some(origin, |d, origin| {
                        d.child(
                            crate::ember::middle_ellipsis(
                                ("host-origin", index),
                                origin.trim_start_matches("https://").to_owned(),
                                cx,
                            )
                            .text_size(px(type_scale::CAPTION))
                            .text_color(cx.theme().muted_foreground)
                            .line_height(relative(1.4)),
                        )
                    }),
            )
            .when(
                self.picker != Some(Picker::Hosts) && !(remote && id.is_none()),
                |b| b.child(caption(if selected { "Reconnect" } else { "Connect" }, cx)),
            )
            .when(selected, |b| {
                b.bg(cx.theme().accent).child(
                    Icon::new(Glyph::Check)
                        .small()
                        .text_color(cx.theme().primary),
                )
            })
            .on_click(cx.listener(move |v, _, w, cx| {
                if v.busy {
                    return;
                }
                let quick = v.picker == Some(Picker::Hosts);
                if current {
                    if quick {
                        v.dismiss_picker(w, cx);
                    }
                    return;
                }
                let job = match &id {
                    None => Job::Connect(None),
                    Some(id) => Job::Work(Command::Reconnect(id.clone())),
                };
                if let Page::Preferences(section) = v.page
                    && v.settings.dirty(section, cx)
                {
                    v.settings.pending = Some(crate::settings::PendingLeave::Job(Box::new(job)));
                    v.picker = None;
                    cx.notify();
                    return;
                }
                v.start(job);
                if quick && v.busy {
                    v.picker = Some(Picker::Hosts);
                    v.overlay_focus.focus(w, cx);
                }
                cx.notify();
            }))
    }

    pub fn host_health_row(&self, index: usize, profile: &Profile, cx: &Context<Self>) -> Div {
        let health = self.hosts.health.get(&profile.id);
        let (label, detail, tone) = match health {
            Some(health) => (
                health.label().to_owned(),
                health.detail().to_owned(),
                health.tone(),
            ),
            None => (
                "Not tested".to_owned(),
                "Use Test to probe this host without switching.".to_owned(),
                crate::ember::Tone::Neutral,
            ),
        };
        let color = crate::ember::tone_color(tone, cx);
        let id_clear = profile.id.clone();
        let mut actions = row().gap_1().flex_wrap();
        actions = actions.child(
            control(("test-host", index), "Test", false, cx)
                .disabled(self.busy || matches!(health, Some(HostHealth::Checking)))
                .on_click(cx.listener({
                    let profile = profile.clone();
                    move |v, _, _, cx| v.probe_host(profile.clone(), cx)
                })),
        );
        actions = actions.child(
            control(("reconnect-host", index), "Reconnect", false, cx)
                .disabled(self.busy)
                .tooltip("Reconnect and switch to this host")
                .on_click(cx.listener({
                    let id = profile.id.clone();
                    move |v, _, _, cx| {
                        if let Page::Preferences(section) = v.page
                            && v.settings.dirty(section, cx)
                        {
                            v.settings.pending = Some(crate::settings::PendingLeave::Job(
                                Box::new(Job::Work(Command::Reconnect(id.clone()))),
                            ));
                            cx.notify();
                            return;
                        }
                        v.start(Job::Work(Command::Reconnect(id.clone())));
                        cx.notify();
                    }
                })),
        );
        if profile.has_key {
            actions = actions.child(
                control(("clear-host-key", index), "Clear Key…", false, cx)
                    .disabled(self.busy)
                    .tooltip("Remove the saved API key while keeping this host profile")
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.pending_confirm = Some(crate::PendingConfirm::ClearHostKey {
                            id: id_clear.clone(),
                        });
                        v.confirm_focus.open(true, window, cx);
                        cx.notify();
                    })),
            );
        }
        column()
            .gap(px(2.))
            .pl_2()
            .pr_1()
            .pb_1()
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .child(div().size(px(8.)).rounded_full().bg(color).flex_shrink_0())
                    .child(div().text_size(px(12.)).text_color(color).child(label))
                    .child(
                        crate::ember::ellipsis(("host-health-detail", index), detail, cx)
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .min_w_0(),
                    ),
            )
            .child(actions)
    }

    pub fn host_list(&self, cx: &Context<Self>) -> Div {
        let local = self.host == "This computer";
        let mut rows = column()
            .id("host-list")
            .overflow_y_scroll()
            .max_h(px(280.))
            .gap(px(2.))
            .child(self.host_row(0, LOCAL, None, local, None, cx));
        if !local && !self.hosts.saved.iter().any(|p| self.hosts.selected(p)) {
            rows = rows.child(self.host_row(1, self.host_name(), Some(&self.host), true, None, cx));
        }
        for (i, p) in self.hosts.saved.iter().enumerate() {
            let button = self.host_row(
                i + 2,
                &p.name,
                Some(&p.origin),
                self.hosts.selected(p),
                Some(p.id.clone()),
                cx,
            );
            let entry = if self.picker == Some(Picker::Hosts) {
                column().gap(px(1.)).child(button).child(self.host_health_row(i + 2, p, cx))
            } else {
                column()
                    .gap(px(1.))
                    .child(
                        row()
                            .gap_1()
                            .flex_shrink_0()
                            .child(div().flex_1().min_w_0().child(button))
                            .child(self.profile_actions(i, p, self.hosts.selected(p), cx)),
                    )
                    .child(self.host_health_row(i + 2, p, cx))
            };
            rows = rows.child(entry);
        }
        column()
            .gap_1()
            .child(rows)
            .when(self.hosts.loading, |d| {
                d.child(caption("Loading saved hosts…", cx))
            })
            .when_some(self.hosts.error.as_ref(), |d, err| d.child(notice(err, cx)))
    }

    pub fn host_popover(&self, cx: &Context<Self>) -> Div {
        card(cx, radius::CARD)
            .absolute()
            .left(px(self.sidebar_width.as_f32() + 10.))
            .bottom(px(10.))
            .w(px(268.))
            .track_focus(&self.overlay_focus)
            .occlude()
            .shadow_xl()
            .p(px(space::MD))
            .flex()
            .flex_col()
            .gap(px(space::SM))
            .child(
                row()
                    .px_1()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Hosts"))
                    .child(
                        icon_button("refresh-hosts", Glyph::RefreshCw, "Refresh saved hosts")
                            .ghost()
                            .size(px(22.))
                            .disabled(self.hosts.loading || self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.refresh_hosts(cx))),
                    ),
            )
            .child(self.host_list(cx))
            .when(self.busy && self.hosts.switching, |d| {
                d.child(caption("Connecting…", cx))
            })
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(
                list_button("manage-hosts", "Manage Connections…".into(), false, cx)
                    .icon(Glyph::Settings)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.open_connections(w, cx);
                    })),
            )
    }
}
