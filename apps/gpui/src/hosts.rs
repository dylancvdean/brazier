use super::*;
use pairing::Profile;

#[derive(Default)]
pub struct Hosts {
    pub current: Option<Profile>,
    pub saved: Vec<Profile>,
    pub switching: bool,
    loading: bool,
    pub error: Option<String>,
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

    pub fn open_connections(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.picker = Some(Picker::Connections);
        self.underlying_connections = Some(std::mem::replace(
            &mut self.connections,
            connections::Connections::new(w, cx),
        ));
        self.connections.name.read(cx).focus_handle(cx).focus(w, cx);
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
                    Ok(profiles) => v.hosts.saved = profiles,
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
            .tooltip(origin.unwrap_or(name).to_owned())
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
                if v.has_unsaved_edits(cx)
                    && v.guard_host_job(
                        match &id {
                            None => Job::Connect(None),
                            Some(id) => Job::Work(Command::Reconnect(id.clone())),
                        },
                        w,
                        cx,
                    )
                {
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
            rows = if self.picker == Some(Picker::Hosts) {
                rows.child(button)
            } else {
                rows.child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .child(div().flex_1().min_w_0().child(button))
                        .child(self.profile_actions(i, p, self.hosts.selected(p), cx)),
                )
            };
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
