//! GitHub publishes both legacy and native installers. Only consider releases
//! with the GPUI marker, a matching architecture and a complete checksum set.
use super::{Desktop, control, row};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, channel::mpsc};
use gpui_kit::assets::IconName as Glyph;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::{Context as ViewContext, Div, Stateful, Window, div, prelude::*, px, relative};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{path::PathBuf, time::Duration};
use tokio::io::AsyncWriteExt;

enum State {
    Idle,
    Checking,
    Current,
    Available {
        version: Version,
        notes: String,
    },
    Downloading {
        bytes: u64,
        total: Option<u64>,
        version: Version,
        notes: String,
    },
    Verified {
        package: Package,
        version: Version,
        notes: String,
    },
    Failed(String),
}

impl State {
    fn version(&self) -> Option<&Version> {
        match self {
            State::Available { version, .. }
            | State::Downloading { version, .. }
            | State::Verified { version, .. } => Some(version),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct Release {
    version: Version,
    notes: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct UpdatePreferences {
    check_on_startup: bool,
    auto_download: bool,
    skipped_version: Option<String>,
    last_checked: Option<i64>,
}

impl Default for UpdatePreferences {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            auto_download: false,
            skipped_version: None,
            last_checked: None,
        }
    }
}

impl UpdatePreferences {
    fn load(path: &std::path::Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, path: &std::path::Path) -> Result<()> {
        let directory = path.parent().context("Missing update settings folder")?;
        std::fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.persist(path)?;
        Ok(())
    }
}

/// Installer requests have their own lifetime. Changing host or starting a chat
/// must neither cancel a download nor route its result to the active workspace.
pub struct Updater {
    runtime: tokio::runtime::Handle,
    sender: mpsc::UnboundedSender<(u64, State)>,
    generation: u64,
    state: State,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    preferences: UpdatePreferences,
    path: PathBuf,
    preference_error: Option<String>,
    confirm_focus: crate::ember::ConfirmFocus,
    confirm_install: bool,
    dismissed_banner: Option<String>,
}

impl Updater {
    pub fn is_confirming_install(&self) -> bool {
        self.confirm_install
    }

    pub fn new(runtime: tokio::runtime::Handle, cx: &mut ViewContext<Desktop>) -> Self {
        let (sender, mut events) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            while let Some((generation, state)) = events.next().await {
                if this
                    .update(cx, |v, cx| {
                        if generation != v.updater.generation {
                            return;
                        }
                        let auto_download = matches!(v.updater.state, State::Checking)
                            && matches!(&state, State::Available { .. })
                            && v.updater.preferences.auto_download;
                        if !matches!(&state, State::Downloading { .. }) {
                            v.updater.cancel = None;
                        }
                        if matches!(
                            state,
                            State::Current | State::Available { .. } | State::Verified { .. }
                        ) {
                            let checked = crate::ember::now_unix_secs();
                            v.updater.preferences.last_checked = Some(checked);
                            if v.updater.preferences.save(&v.updater.path).is_err()
                                && v.updater.preference_error.is_none()
                            {
                                v.updater.preference_error =
                                    Some("Could not save desktop update preferences.".into());
                            }
                        }
                        v.updater.state = state;
                        if auto_download {
                            v.updater.download();
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let path = brazier_protocol::desktop::default_data_dir().join("gpui-update-settings.json");
        let (preferences, preference_error) = match UpdatePreferences::load(&path) {
            Ok(value) => (value, None),
            Err(_) => (
                UpdatePreferences {
                    check_on_startup: false,
                    auto_download: false,
                    ..Default::default()
                },
                Some("Could not read desktop update preferences.".into()),
            ),
        };
        let mut updater = Self {
            runtime,
            sender,
            generation: 0,
            state: State::Idle,
            cancel: None,
            preferences,
            path,
            preference_error,
            confirm_focus: crate::ember::ConfirmFocus::new(cx),
            confirm_install: false,
            dismissed_banner: None,
        };
        if updater.preferences.check_on_startup && asset().is_ok() {
            updater.check();
        }
        updater
    }

    fn toggle_preference(&mut self, startup: bool) {
        let mut next = self.preferences.clone();
        if startup {
            next.check_on_startup = !next.check_on_startup;
            if !next.check_on_startup {
                next.auto_download = false;
            }
        } else {
            next.auto_download = !next.auto_download;
        }
        self.preferences = next;
        self.save_preferences();
    }

    fn save_preferences(&mut self) {
        match self.preferences.save(&self.path) {
            Ok(()) => self.preference_error = None,
            Err(_) => {
                self.preference_error = Some("Could not save desktop update preferences.".into());
            }
        }
    }

    fn skip_version(&mut self, cx: &mut ViewContext<Desktop>) {
        let Some(version) = self.state.version().map(Version::to_string) else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        self.preferences.skipped_version = Some(version);
        self.save_preferences();
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        self.state = State::Current;
        self.dismissed_banner = None;
        self.confirm_install = false;
        cx.notify();
    }

    fn dismiss_banner(&mut self, cx: &mut ViewContext<Desktop>) {
        if let Some(version) = self.state.version().map(Version::to_string) {
            self.dismissed_banner = Some(version);
        }
        cx.notify();
    }

    fn request_install(&mut self, window: &mut Window, cx: &mut ViewContext<Desktop>) {
        if !matches!(self.state, State::Verified { .. }) {
            return;
        }
        self.confirm_install = true;
        self.confirm_focus.open(true, window, cx);
        cx.notify();
    }

    fn cancel_install(&mut self, window: &mut Window, cx: &mut ViewContext<Desktop>) {
        self.confirm_install = false;
        self.confirm_focus.close(window, cx);
        cx.notify();
    }

    pub fn check(&mut self) {
        self.check_with(false);
    }

    /// Manual check clears any previously skipped version and re-checks even
    /// if an earlier update was already downloaded.
    pub fn check_manual(&mut self) {
        if self.preferences.skipped_version.take().is_some() {
            self.save_preferences();
        }
        self.dismissed_banner = None;
        self.check_with(true);
    }

    fn check_with(&mut self, manual: bool) {
        if matches!(self.state, State::Checking | State::Downloading { .. })
            || (!manual && matches!(self.state, State::Verified { .. }))
        {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.state = State::Checking;
        let skipped = if manual {
            None
        } else {
            self.preferences.skipped_version.clone()
        };
        let sender = self.sender.clone();
        self.runtime.spawn(async move {
            let state = match check().await {
                Ok(Some(release))
                    if skipped.as_deref() == Some(release.version.to_string().as_str()) =>
                {
                    State::Current
                }
                Ok(Some(release)) => State::Available {
                    version: release.version,
                    notes: release.notes,
                },
                Ok(None) => State::Current,
                Err(e) => State::Failed(format!("{e:#}")),
            };
            let _ = sender.unbounded_send((generation, state));
        });
    }

    fn download(&mut self) {
        let State::Available { version, notes } = &self.state else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let version = version.clone();
        let notes = notes.clone();
        let sender = self.sender.clone();
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        self.cancel = Some(cancel);
        self.state = State::Downloading {
            bytes: 0,
            total: None,
            version: version.clone(),
            notes: notes.clone(),
        };
        self.runtime.spawn(async move {
            let state = tokio::select! {
                result = download(&version, &notes, generation, &sender) => match result {
                    Ok(path) => State::Verified { package: path, version, notes },
                    Err(e) => State::Failed(format!("{e:#}")),
                },
                _ = cancelled => State::Available { version, notes },
            };
            let _ = sender.unbounded_send((generation, state));
        });
    }

    pub fn panel(&self, mut body: Stateful<Div>, cx: &ViewContext<Desktop>) -> Stateful<Div> {
        if let Err(error) = asset() {
            return body.child(
                crate::ember::section_card(cx)
                    .child(crate::heading("Desktop updates"))
                    .child(crate::ember::hint(error.to_string(), cx)),
            );
        }
        let prefs = crate::ember::section_card(cx)
            .child(crate::heading("Update Preferences"))
            .child(crate::ember::caption(
                "Downloads are signature-checked. You choose when to install and restart.",
                cx,
            ))
            .child(
                crate::ember::toggle("update-check-on-startup")
                    .label("Check for updates on startup")
                    .checked(self.preferences.check_on_startup)
                    .disabled(matches!(
                        self.state,
                        State::Checking | State::Downloading { .. }
                    ))
                    .on_change(cx.listener(|v, _, _, cx| {
                        v.updater.toggle_preference(true);
                        cx.notify();
                    })),
            )
            .child(
                crate::ember::toggle("update-auto-download")
                    .label("Download available updates automatically")
                    .checked(self.preferences.auto_download)
                    .disabled(
                        !self.preferences.check_on_startup
                            || matches!(self.state, State::Checking | State::Downloading { .. }),
                    )
                    .on_change(cx.listener(|v, _, _, cx| {
                        v.updater.toggle_preference(false);
                        cx.notify();
                    })),
            )
            .when(!self.preferences.check_on_startup, |d| {
                d.child(crate::ember::caption(
                    "Turn on startup checks before enabling automatic downloads.",
                    cx,
                ))
            });
        body = body.child(prefs.when_some(self.preference_error.as_ref(), |d, error| {
            d.child(crate::ember::notice_kind(
                error.clone(),
                crate::ember::NoticeKind::Error,
                cx,
            ))
        }));
        let installed = format!("Installed version · v{}", env!("CARGO_PKG_VERSION"));
        let last_checked = self
            .preferences
            .last_checked
            .map(crate::ember::format_datetime_secs)
            .unwrap_or_else(|| "Never".into());
        let mut status = crate::ember::section_card(cx)
            .child(crate::heading("Desktop updates"))
            .child(crate::ember::caption(installed, cx))
            .child(crate::ember::caption(
                format!("Last checked · {last_checked}"),
                cx,
            ))
            .when_some(self.preferences.skipped_version.as_ref(), |d, version| {
                d.child(crate::ember::caption(
                    format!("Skipped version · v{version}"),
                    cx,
                ))
            });
        match &self.state {
            State::Idle => {
                status = status.child(crate::ember::caption("No update check has run yet.", cx));
            }
            State::Checking => {
                status = status.child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(crate::ember::spinner(cx))
                        .child("Checking for updates…"),
                );
            }
            State::Current => {
                status = status.child(crate::ember::notice_kind(
                    "Brazier Desktop is up to date.",
                    crate::ember::NoticeKind::Success,
                    cx,
                ));
            }
            State::Failed(error) => {
                status = status.child(crate::ember::notice_kind(
                    error.clone(),
                    crate::ember::NoticeKind::Error,
                    cx,
                ));
            }
            State::Available { version, notes } => {
                status =
                    status
                        .child(format!("Brazier {version} is available."))
                        .when_some(
                            (!notes.trim().is_empty()).then_some(notes.as_str()),
                            |d, notes| d.child(release_notes(cx, notes)),
                        )
                        .child(
                            row()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    control("download-update", "Download update", true, cx)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.updater.download();
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    control("skip-update", "Skip this version", false, cx)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.updater.skip_version(cx);
                                        })),
                                ),
                        );
            }
            State::Downloading {
                bytes,
                total,
                notes,
                ..
            } => {
                let progress = match total {
                    Some(total) if *total > 0 => {
                        let pct = ((*bytes as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
                        format!(
                            "{} of {} ({pct:.0}%)",
                            crate::domains::models::downloads::format_bytes(*bytes),
                            crate::domains::models::downloads::format_bytes(*total),
                        )
                    }
                    _ => crate::domains::models::downloads::format_bytes(*bytes),
                };
                let frac = match total {
                    Some(total) if *total > 0 => {
                        Some((*bytes as f32 / *total as f32).clamp(0.0, 1.0))
                    }
                    _ => None,
                };
                status = status
                    .when_some(
                        (!notes.trim().is_empty()).then_some(notes.as_str()),
                        |d, notes| d.child(release_notes(cx, notes)),
                    )
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(crate::ember::spinner(cx))
                            .child(format!("Downloading · {progress}")),
                    )
                    .when_some(frac, |d, frac| {
                        d.child(
                            div()
                                .h(px(5.))
                                .w_full()
                                .rounded_full()
                                .bg(cx.theme().secondary)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(cx.theme().primary),
                                ),
                        )
                    })
                    .child(
                        control("cancel-update", "Cancel download", false, cx).on_click(
                            cx.listener(|v, _, _, _| {
                                if let Some(cancel) = v.updater.cancel.take() {
                                    let _ = cancel.send(());
                                }
                            }),
                        ),
                    );
            }
            State::Verified { version, notes, .. } => {
                status = status
                    .when_some((!notes.trim().is_empty()).then_some(notes.as_str()), |d, notes| {
                        d.child(release_notes(cx, notes))
                    })
                    .child(crate::ember::notice_kind(
                        "Update verified. Save your work before restarting.",
                        crate::ember::NoticeKind::Info,
                        cx,
                    ))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                control("install-update", "Install and restart", true, cx)
                                    .on_click(cx.listener(|v, _, window, cx| {
                                        if v.busy {
                                            v.status =
                                                "Wait for the current task to finish before restarting."
                                                    .into();
                                            cx.notify();
                                        } else {
                                            v.updater.request_install(window, cx);
                                        }
                                    })),
                            )
                            .child(
                                control("skip-update", "Skip this version", false, cx).on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.updater.skip_version(cx);
                                    }),
                                ),
                            ),
                    );
                status = status.child(crate::ember::caption(
                    format!("Ready to install · v{version}"),
                    cx,
                ));
            }
        }
        let checking = matches!(self.state, State::Checking | State::Downloading { .. });
        status = status.child(
            control(
                "check-updates",
                if checking {
                    "Checking…"
                } else {
                    "Check for Updates…"
                },
                true,
                cx,
            )
            .disabled(checking)
            .on_click(cx.listener(|v, _, _, cx| {
                v.updater.check_manual();
                cx.notify();
            })),
        );
        body.child(status)
    }

    /// In-app update notice shown outside the Customization/Updates page when
    /// an automatic check finds an update or a background download completes.
    pub fn banner(
        &self,
        page: &crate::Page,
        cx: &ViewContext<Desktop>,
    ) -> Option<gpui_kit::AnyElement> {
        if matches!(page, crate::Page::Customization | crate::Page::Updates) {
            return None;
        }
        let version = self.state.version()?.to_string();
        if self.dismissed_banner.as_deref() == Some(version.as_str()) {
            return None;
        }
        let available = matches!(self.state, State::Available { .. });
        let verified = matches!(self.state, State::Verified { .. });
        if !available && !verified {
            return None;
        }
        let message = if verified {
            format!("Brazier {version} is downloaded and ready to install.")
        } else {
            format!("Brazier {version} is available.")
        };
        let suffix_dismiss = version.clone();
        let mut row = row()
            .id("update-banner")
            .mx_5()
            .my_1()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(px(crate::ember::radius::GROUP))
            .bg(cx.theme().primary.opacity(0.10))
            .border_1()
            .border_color(cx.theme().primary.opacity(0.32))
            .role(gpui_kit::Role::Status)
            .child(
                Icon::new(Glyph::CircleArrowDown)
                    .small()
                    .text_color(cx.theme().primary),
            )
            .child(div().flex_1().min_w_0().child(message));
        if verified {
            row = row.child(
                control("banner-install-update", "Install…", true, cx).on_click(cx.listener(
                    |v, _, window, cx| {
                        if let Some(reason) = v.update_install_blocker(cx) {
                            v.status = reason.into();
                            cx.notify();
                        } else {
                            v.updater.request_install(window, cx);
                        }
                    },
                )),
            );
        } else {
            row = row
                .child(
                    control("banner-download-update", "Download", true, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.updater.download();
                            cx.notify();
                        },
                    )),
                )
                .child(
                    control("banner-skip-update", "Skip", false, cx).on_click(cx.listener(
                        |v, _, _, cx| {
                            v.updater.skip_version(cx);
                        },
                    )),
                );
        }
        row = row
            .child(
                control("banner-view-update", "Details", false, cx).on_click(cx.listener(
                    |v, _, window, cx| {
                        v.execute(
                            &crate::shell::Entry::Visit(crate::Page::Customization),
                            window,
                            cx,
                        );
                    },
                )),
            )
            .child(
                crate::ember::icon_button("banner-dismiss-update", Glyph::X, "Dismiss")
                    .ghost()
                    .size(px(crate::ember::size::ICON_TARGET))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let _ = &suffix_dismiss;
                        v.updater.dismiss_banner(cx);
                    })),
            );
        Some(row.into_any_element())
    }

    /// Modal shown when the user chooses Install and restart.
    pub fn install_modal(&self, cx: &ViewContext<Desktop>) -> Option<gpui_kit::AnyElement> {
        if !self.confirm_install {
            return None;
        }
        let State::Verified { version, .. } = &self.state else {
            return None;
        };
        let title = format!("Install Brazier {version}?");
        let message = "Brazier will install the verified update and restart. Save your work before continuing.";
        let cancel = cx.weak_entity();
        let confirm = cx.weak_entity();
        let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
            let _ = cancel.update(cx, |v, cx| v.updater.cancel_install(window, cx));
        };
        let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
            let _ = confirm.update(cx, |v, cx| v.confirm_update_install(window, cx));
        };
        Some(crate::ember::confirm_dialog(
            "update-install",
            title,
            message,
            "Install and Restart",
            true,
            false,
            &self.confirm_focus,
            on_cancel,
            on_confirm,
            cx,
        ))
    }
}

fn release_notes(cx: &ViewContext<Desktop>, notes: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .child(crate::ember::caption("Release notes", cx))
        .child(
            div()
                .id("update-release-notes")
                .max_h(px(140.))
                .overflow_y_scroll()
                .rounded(px(crate::ember::radius::CONTROL))
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .p_2()
                .text_size(px(12.))
                .line_height(relative(1.45))
                .child(notes.to_owned()),
        )
}

impl Desktop {
    pub(crate) fn update_install_blocker(&self, cx: &gpui_kit::App) -> Option<&'static str> {
        if self.busy || self.streaming || self.watching {
            return Some("Wait for the current response or task to finish before restarting.");
        }
        if self.download_in_flight > 0 {
            return Some("Wait for active downloads to finish before restarting.");
        }
        if self.has_unsaved_edits(cx) {
            return Some("Save or discard your unsaved edits before restarting.");
        }
        if self.options.private && self.incognito_has_content(cx) {
            return Some("Close or finish your incognito chat before restarting.");
        }
        None
    }

    pub(crate) fn confirm_update_install(
        &mut self,
        window: &mut Window,
        cx: &mut ViewContext<Desktop>,
    ) {
        self.updater.confirm_install = false;
        self.updater.confirm_focus.close(window, cx);
        if let Some(reason) = self.update_install_blocker(cx) {
            self.status = reason.into();
            cx.notify();
            return;
        }
        if let State::Verified { package, .. } =
            std::mem::replace(&mut self.updater.state, State::Idle)
        {
            match package.install() {
                Ok(()) => cx.quit(),
                Err(error) => {
                    self.updater.state = State::Failed(format!("{error:#}"));
                }
            }
        }
        cx.notify();
    }
}

const REPO: &str = "dylancvdean/brazier";
fn asset() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => bail!("In-place updates require the Brazier release app bundle."),
        ("windows", "x86_64") => {
            ensure!(
                std::env::current_exe()?
                    .with_file_name("Uninstall Brazier.exe")
                    .is_file(),
                "Use the installed Windows application to update."
            );
            Ok("Brazier-Setup.exe")
        }
        ("linux", "x86_64") if std::env::var_os("BRAZIER_INSTALLED").is_none() => {
            appimage()?;
            Ok("Brazier.AppImage")
        }
        _ => bail!("Use your system package manager or build this version from source"),
    }
}
fn select_release(
    releases: &Value,
    installed: &Version,
    file: &str,
    skipped: Option<&Version>,
) -> Option<Release> {
    releases
        .as_array()?
        .iter()
        .filter_map(|r| {
            if r["draft"] != false {
                return None;
            }
            let version = Version::parse(r["tag_name"].as_str()?.strip_prefix('v')?).ok()?;
            if version.cmp_precedence(installed).is_le()
                || (installed.pre.is_empty()
                    && (!version.pre.is_empty() || r["prerelease"] == true))
                || skipped.is_some_and(|skipped| skipped == &version)
            {
                return None;
            }
            let files = r["assets"].as_array()?;
            let complete = [file, "gpui.json.sig", "gpui.json"]
                .iter()
                .all(|name| files.iter().any(|asset| asset["name"] == *name));
            complete.then(|| Release {
                version,
                notes: r["body"].as_str().unwrap_or("").trim().to_owned(),
            })
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

#[cfg_attr(not(test), allow(dead_code))]
fn select(releases: &Value, installed: &Version, file: &str) -> Option<Version> {
    select_release(releases, installed, file, None).map(|release| release.version)
}
fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("Brazier/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .build()?)
}
async fn check() -> Result<Option<Release>> {
    let file = asset()?;
    let releases = client()?
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases?per_page=30"
        ))
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    Ok(select_release(
        &releases,
        &Version::parse(env!("CARGO_PKG_VERSION"))?,
        file,
        None,
    ))
}
fn appimage() -> Result<PathBuf> {
    let path =
        PathBuf::from(std::env::var_os("APPIMAGE").context("Run the Brazier AppImage to update.")?)
            .canonicalize()?;
    let root = PathBuf::from(std::env::var_os("APPDIR").context("Missing AppImage mount")?)
        .canonicalize()?;
    ensure!(
        path.is_file() && std::env::current_exe()?.starts_with(root),
        "Not running from the AppImage"
    );
    Ok(path)
}

fn verified_digest(
    key: &[u8],
    manifest: &[u8],
    signature: &str,
    version: &Version,
    file: &str,
) -> Result<Vec<u8>> {
    use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
    UnparsedPublicKey::new(&ED25519, key)
        .verify(manifest, &STANDARD.decode(signature.trim())?)
        .map_err(|_| anyhow::anyhow!("Invalid update signature"))?;
    let data: Value = serde_json::from_slice(manifest)?;
    ensure!(
        data["version"] == version.to_string() && data["frontend"] == "gpui",
        "Wrong update package"
    );
    let hash = data["sha512"][file]
        .as_str()
        .context("Missing package checksum")?;
    ensure!(hash.len() == 128, "Invalid SHA-512 digest");
    Ok(hex::decode(hash)?)
}

struct Package {
    staged: tempfile::TempPath,
    #[cfg(windows)]
    digest: String,
}

async fn download(
    version: &Version,
    notes: &str,
    generation: u64,
    sender: &mpsc::UnboundedSender<(u64, State)>,
) -> Result<Package> {
    ensure!(
        version
            .cmp_precedence(&Version::parse(env!("CARGO_PKG_VERSION"))?)
            .is_gt(),
        "Already up to date"
    );
    let file = asset()?;
    let base = format!("https://github.com/{REPO}/releases/download/v{version}");
    let client = client()?;
    let manifest = client
        .get(format!("{base}/gpui.json"))
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let signature = client
        .get(format!("{base}/gpui.json.sig"))
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let key = STANDARD.decode(include_str!("../update-key.txt").trim())?;
    let expected = verified_digest(&key, &manifest, &signature, version, file)?;
    let mut source = client
        .get(format!("{base}/{file}"))
        .timeout(Duration::from_secs(600))
        .send()
        .await?
        .error_for_status()?;
    let dir = if cfg!(target_os = "linux") {
        appimage()?
            .parent()
            .context("Missing AppImage directory")?
            .to_owned()
    } else {
        std::env::temp_dir()
    };
    let temp = tempfile::Builder::new()
        .prefix(".brazier-update-")
        .suffix(if cfg!(windows) { ".exe" } else { ".tmp" })
        .tempfile_in(dir)?;
    let mut writer = tokio::fs::File::from_std(temp.reopen()?);
    let mut hash = Sha512::new();
    let mut total = 0u64;
    let size = source.content_length();
    let mut mark = 0;
    while let Some(bytes) = source.chunk().await? {
        total += bytes.len() as u64;
        ensure!(total < 1024 * 1024 * 1024, "Installer too large");
        hash.update(&bytes);
        writer.write_all(&bytes).await?;
        if total >= mark {
            let _ = sender.unbounded_send((
                generation,
                State::Downloading {
                    bytes: total,
                    total: size,
                    version: version.clone(),
                    notes: notes.to_owned(),
                },
            ));
            mark = total + 1_000_000;
        }
    }
    writer.flush().await?;
    writer.sync_all().await?;
    drop(writer);
    ensure!(
        hash.finalize().as_slice() == expected,
        "Installer checksum mismatch"
    );
    Ok(Package {
        staged: temp.into_temp_path(),
        #[cfg(windows)]
        digest: hex::encode(expected),
    })
}

impl Package {
    #[cfg(target_os = "linux")]
    fn install(self) -> Result<()> {
        let target = appimage()?;
        replace_image(self.staged, &target)?;
        let _ = RESTART.set(target);
        Ok(())
    }

    #[cfg(windows)]
    fn install(self) -> Result<()> {
        use std::os::windows::process::CommandExt;
        let executable = std::env::current_exe()?;
        let system =
            PathBuf::from(std::env::var_os("SystemRoot").context("Missing Windows directory")?);
        let path = self.staged.keep()?;
        let result = std::process::Command::new(
            system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        )
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("../install-update.ps1"),
        ])
        .env("BRAZIER_PARENT", std::process::id().to_string())
        .env("BRAZIER_SETUP", &path)
        .env("BRAZIER_SHA512", self.digest)
        .env(
            "BRAZIER_ROOT",
            executable
                .parent()
                .context("Missing installation directory")?,
        )
        .spawn();
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result.context("Cannot start Windows updater")?;
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn install(self) -> Result<()> {
        drop(self.staged);
        bail!("Use the release app bundle")
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn replace_image(staged: tempfile::TempPath, target: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(target)?.permissions().mode() & 0o777;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode | 0o700))?;
    staged
        .persist(target)
        .context("Cannot replace the AppImage")?;
    Ok(())
}

#[cfg(target_os = "linux")]
static RESTART: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
pub fn restart_after_shutdown() {
    if let Some(path) = RESTART.get() {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(path)
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env_remove("ARGV0")
            .env_remove("LD_LIBRARY_PATH")
            .exec();
        eprintln!("Could not restart Brazier: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_preferences_round_trip_with_secure_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("updates.json");
        let defaults = UpdatePreferences::load(&path)?;
        assert!(defaults.check_on_startup);
        assert!(!defaults.auto_download);
        UpdatePreferences {
            check_on_startup: false,
            auto_download: true,
            skipped_version: None,
            last_checked: None,
        }
        .save(&path)?;
        let saved = UpdatePreferences::load(&path)?;
        assert!(!saved.check_on_startup);
        assert!(saved.auto_download);
        Ok(())
    }
    use serde_json::json;
    #[test]
    fn choose_native_only() {
        let mut release = json!({"tag_name":"v1.1.0-beta.3","draft":false,"prerelease":false,"assets":[{"name":"Brazier.dmg"},{"name":"gpui.json.sig"}]});
        let current = Version::parse("1.0.0-beta.1").unwrap();
        assert!(select(&json!([release]), &current, "Brazier.dmg").is_none());
        release["assets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"gpui.json"}));
        assert!(select(&json!([release]), &current, "Brazier.dmg").is_some());
        assert!(
            select(
                &json!([release]),
                &Version::parse("1.0.0").unwrap(),
                "Brazier.dmg"
            )
            .is_none()
        );
        assert!(select(&json!([release]), &current, "Brazier.AppImage").is_none());
    }

    #[test]
    fn skipped_version_is_ignored_and_release_notes_are_kept() {
        let release = json!({
            "tag_name":"v1.1.0",
            "draft":false,
            "prerelease":false,
            "body":"Fixes and polish.",
            "assets":[{"name":"Brazier-Setup.exe"},{"name":"gpui.json"},{"name":"gpui.json.sig"}]
        });
        let installed = Version::parse("1.0.0").unwrap();
        let selected =
            select_release(&json!([release]), &installed, "Brazier-Setup.exe", None).unwrap();
        assert_eq!(selected.version, Version::new(1, 1, 0));
        assert_eq!(selected.notes, "Fixes and polish.");
        assert!(
            select_release(
                &json!([release]),
                &installed,
                "Brazier-Setup.exe",
                Some(&Version::new(1, 1, 0))
            )
            .is_none()
        );
    }

    #[test]
    fn signature_binds_version_platform_and_hash() {
        use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key = pair.public_key().as_ref();
        let file = "Brazier-Setup.exe";
        let version = Version::new(1, 2, 3);
        let manifest =
            json!({"frontend":"gpui","version":"1.2.3","sha512":{(file):"ab".repeat(64)}})
                .to_string();
        let bytes = manifest.as_bytes();
        let sig = STANDARD.encode(pair.sign(bytes).as_ref());
        assert_eq!(
            verified_digest(key, bytes, &sig, &version, file).unwrap(),
            vec![0xab; 64]
        );
        assert!(verified_digest(key, bytes, &sig, &Version::new(1, 2, 4), file).is_err());
        assert!(verified_digest(key, bytes, &sig, &version, "Brazier.AppImage").is_err());
        assert!(
            verified_digest(
                key,
                manifest.replace("ab", "cd").as_bytes(),
                &sig,
                &version,
                file
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn image_replacement_preserves_running_copy_and_executable_mode() {
        use std::{
            io::{Read, Write},
            os::unix::fs::PermissionsExt,
        };
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("My Brazier.AppImage");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut running = std::fs::File::open(&target).unwrap();
        let mut staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(b"new").unwrap();
        replace_image(staged.into_temp_path(), &target).unwrap();
        let mut data = String::new();
        running.read_to_string(&mut data).unwrap();
        assert_eq!(data, "old");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(
            std::fs::metadata(target).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
