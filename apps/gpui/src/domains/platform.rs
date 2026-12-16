pub(super) mod requests;

use crate::*;
use crate::workspace::Action as A;


pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    let pane = pane.child(view.workspace_panel(cx, |body| match view.page {
        Page::Updates => view.updater.panel(
            body.child(section_card(cx)
                .child(heading("Brazier Desktop"))
                .child(caption(format!("Installed · {}", env!("CARGO_PKG_VERSION")), cx))),
            cx,
        ),
        Page::Customization => view.customization_panel(body, cx),
        Page::Modes => view.modes_panel(body, cx),
        Page::Support => view.support_panel(body, cx),
        Page::Devices => body.child(view.invitation_form(cx)),
        Page::Users => body.child(view.users_panel(cx)),
        Page::Host => body.child(view.connections_panel(cx)),
        Page::Preferences(section) => view.preferences_panel(body, section, cx),
        _ => unreachable!(),
    }));
    if let Page::Preferences(section) = view.page { pane.children(view.settings_footer(section, cx)) } else { pane }
}

impl Desktop {
    fn support_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let local = self.host == "This computer";
        let version = env!("CARGO_PKG_VERSION");
        let host_version = text(&self.panel["version"]);
        let summary = format!(
            "Brazier {version}\n{} {}\nHost {host_version} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if local { "local" } else { "remote" }
        );
        body.child(section_card(cx).child(heading("Redacted Support Bundle"))
            .child(caption("Export engine, runtime and hardware details. Conversations, credentials and logs are excluded. Inspect the ZIP before sharing it.", cx))
            .child(caption("Redaction detail · Removed: conversation messages and titles, saved API keys, pairing secrets, tokens, credentials, prompts, file contents and log bodies. Kept: app/host versions, OS and architecture, hardware capabilities, runtime status, non-secret settings and redacted diagnostics. Always inspect the ZIP before sharing.", cx))
            .when_some(self.support_bundle.as_ref(), |card, path| {
                card.child(
                    row()
                        .gap(px(space::SM))
                        .flex_wrap()
                        .items_center()
                        .child({
                            let el = crate::ember::middle_ellipsis(
                                "support-bundle-path",
                                path.display().to_string(),
                                cx,
                            )
                            .flex_1()
                            .min_w(px(160.))
                            .role(Role::Status)
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground);
                            #[cfg(test)]
                            let el = {
                                use gpui_kit::TestSupportExt as _;
                                el.test_support()
                            };
                            el
                        })
                        .child(
                            control("reveal-bundle", "Reveal in File Manager", false, cx).on_click({
                                let path = path.clone();
                                move |_, _, cx| cx.reveal_path(&path)
                            }),
                        ),
                )
            })
            .child(
                row().gap(px(space::SM)).flex_wrap().child(control("bundle", "Save Support Bundle…", true, cx)
                    .disabled(self.busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        let directory = std::env::home_dir().unwrap_or_else(brazier_protocol::desktop::default_data_dir);
                        let downloads = directory.join("Downloads");
                        let picker = cx.prompt_for_new_path(
                            if downloads.is_dir() { &downloads } else { &directory },
                            Some("brazier-support.zip"),
                        );
                        let host = v.host.clone();
                        cx.spawn(async move |view, cx| {
                            let selected = picker.await;
                            let _ = view.update(cx, |v, cx| {
                                if v.host != host || v.page != Page::Support || v.busy {
                                    return;
                                }
                                match selected {
                                    Ok(Ok(Some(path))) => v.start(Job::Work(A::SupportBundle(Some(path)))),
                                    Ok(Ok(None)) => {}
                                    _ => v.status = "Could not open the save dialog. Use Save to Downloads instead.".into(),
                                }
                                cx.notify();
                            });
                        }).detach();
                    }))).child(
                        task("bundle-downloads", "Save to Downloads", A::SupportBundle(None), cx)
                            .disabled(self.busy),
                    ),
            ))
            .child(section_card(cx).child(heading("Report a Problem"))
            .child(
                row()
                    .gap_2()
                    .child(
                        crate::ember::copy_button(
                            "copy-summary",
                            "copy-summary",
                            "Copy Version Summary",
                            summary.clone(),
                            self.copy_feedback_is_copied("copy-summary"),
                            cx,
                        ),
                    )
                    .child(
                        control("open-issues", "Report an Issue on GitHub", false, cx).on_click(
                            |_, _, cx| cx.open_url("https://github.com/dylancvdean/brazier/issues"),
                        ),
                    ),
            ))
            .child(section_card(cx).child(heading("About"))
            .child(caption(format!(
                "Brazier {version} · {} · Host {host_version}",
                self.host_name()
            ), cx)))
            .when(local, |d| {
                d.child(section_card(cx)
                    .child(heading("Local Daemon"))
                    .child(caption("Reconnect to the daemon on this computer. If Brazier started it, this restarts it and interrupts any active local work.", cx))
                    .child(row().gap(px(space::SM)).flex_wrap().child(
                        control("recover-daemon", "Recover Local Daemon", true, cx)
                            .disabled(self.busy || self.streaming)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.start(Job::RecoverLocal);
                                cx.notify();
                            })),
                    ).child(
                    control("reveal-data", "Show Data Folder", false, cx).on_click(|_, _, cx| {
                        cx.reveal_path(&brazier_protocol::desktop::default_data_dir())
                    }),
                )))
            })
    }
}
