//! Sparkle's controller, user interface and preferences live on the AppKit main thread.
use super::*;

unsafe extern "C" {
    fn brazier_start_updater();
    fn brazier_check_for_updates();
    fn brazier_checks_automatically() -> bool;
    fn brazier_downloads_automatically() -> bool;
    fn brazier_set_automatic_checks(enabled: bool);
    fn brazier_set_automatic_downloads(enabled: bool);
}

pub struct Updater;

impl Updater {
    pub fn new(_: tokio::runtime::Handle, _: &mut Context<Desktop>) -> Self {
        // SAFETY: constructed by the GPUI window on the main thread, after AppKit launch.
        unsafe { brazier_start_updater() };
        Self
    }

    pub fn is_confirming_install(&self) -> bool {
        false
    }

    pub fn check(&self) {
        // SAFETY: only called by main-thread GPUI actions.
        unsafe { brazier_check_for_updates() }
    }

    pub fn check_manual(&self) {
        self.check();
    }

    pub fn banner(
        &self,
        _page: &crate::Page,
        _cx: &gpui_kit::Context<Desktop>,
    ) -> Option<gpui_kit::AnyElement> {
        None
    }

    pub fn install_modal(&self, _cx: &gpui_kit::Context<Desktop>) -> Option<gpui_kit::AnyElement> {
        None
    }

    pub fn panel(&self, body: Stateful<Div>, cx: &Context<Desktop>) -> Stateful<Div> {
        // SAFETY: GPUI render and click callbacks run on the main thread.
        let (checks, downloads) = unsafe {
            (
                brazier_checks_automatically(),
                brazier_downloads_automatically(),
            )
        };
        body.child(
            crate::ember::section_card(cx)
                .child(crate::heading("Desktop updates"))
                .child(
                    control("check-updates", "Check for Updates…", true, cx)
                        .on_click(cx.listener(|v, _, _, _| v.updater.check())),
                )
                .child(
                    crate::ember::toggle("auto-check")
                        .label("Check for updates automatically")
                        .checked(checks)
                        .on_change(cx.listener(move |_, enabled, _, cx| {
                            unsafe { brazier_set_automatic_checks(*enabled) };
                            cx.notify();
                        })),
                )
                .child(
                    crate::ember::toggle("auto-download")
                        .label("Download updates automatically")
                        .checked(downloads)
                        .disabled(!checks)
                        .on_change(cx.listener(move |_, enabled, _, cx| {
                            unsafe { brazier_set_automatic_downloads(*enabled) };
                            cx.notify();
                        })),
                ),
        )
    }
}
