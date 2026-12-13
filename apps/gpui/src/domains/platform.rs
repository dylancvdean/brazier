pub(super) mod requests;

use crate::*;
use crate::workspace::Action as A;


pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    let pane = pane.child(view.workspace_panel(cx, |body| match view.page {
        Page::Updates => view.updater.panel(
            body.child(heading("Brazier desktop"))
                .child(format!("Installed · {}", env!("CARGO_PKG_VERSION"))),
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
        body.child(heading("Redacted Support Bundle"))
            .child("Save a diagnostic ZIP to Downloads. Inspect the archive before sharing it.")
            .child(
                task("bundle", "Download Support Bundle…", A::SupportBundle, cx)
                    .disabled(self.busy),
            )
            .child(heading("Report a Problem"))
            .child(
                row()
                    .gap_2()
                    .child(
                        control("copy-summary", "Copy Version Summary", false, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(summary.clone()));
                                v.notice = "Copied version summary.".into();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        control("open-issues", "Report an Issue on GitHub", false, cx).on_click(
                            |_, _, cx| cx.open_url("https://github.com/dylancvdean/brazier/issues"),
                        ),
                    ),
            )
            .child(heading("About"))
            .child(format!(
                "Brazier {version} · {} · Host {host_version}",
                self.host_name()
            ))
            .when(local, |d| {
                d.child(
                    control("reveal-data", "Show Data Folder", false, cx).on_click(|_, _, cx| {
                        cx.reveal_path(&brazier_protocol::desktop::default_data_dir())
                    }),
                )
            })
    }
}
