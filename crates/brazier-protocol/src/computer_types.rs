//! Shared wire types for Computer Use mode.
//!
//! Models emit dialect-specific actions (Fara XML, OpenAI tools, …). Adapters
//! translate those into [`ComputerAction`], and drivers execute the normalized
//! form against a browser or desktop target.

use serde::{Deserialize, Serialize};

use crate::execution_location::ExecutionLocation;

/// Fara predicts pointer positions in this square model-display space rather
/// than in framebuffer pixels.
pub const FARA_DISPLAY_SIZE: f64 = 1000.0;

/// Where computer-use actions run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerTarget {
    Browser,
    Desktop,
    /// A desktop of the agent's own, which the user does not see. Linux only.
    Isolated,
    /// An Android Emulator or USB/network ADB device (cross-platform).
    Android,
    /// An Xcode iOS Simulator on macOS.
    IosSimulator,
}

impl ComputerTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Desktop => "desktop",
            Self::Isolated => "isolated",
            Self::Android => "android",
            Self::IosSimulator => "ios_simulator",
        }
    }

    pub fn is_mobile(self) -> bool {
        matches!(self, Self::Android | Self::IosSimulator)
    }
}

/// Permission mode for a computer-use session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComputerPermissionMode {
    /// Ask before navigate, type, click, and credentialed-site work.
    #[default]
    Ask,
    /// Only browser/sandbox targets; host desktop refused.
    BrowserOnly,
    /// Explicit opt-out of prompting for low-risk browser actions.
    SkipPermissions,
    /// Explicitly allow every supported action in this Computer Use session.
    /// The UI keeps the global Escape emergency stop visible while this mode is active.
    AllowAll,
}

impl ComputerPermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::BrowserOnly => "browser-only",
            Self::SkipPermissions => "skip-permissions",
            Self::AllowAll => "allow-all",
        }
    }
}

/// Viewport metadata so coordinate dialects can be scaled.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ComputerViewport {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_pixel_ratio: Option<f32>,
}

impl Default for ComputerViewport {
    fn default() -> Self {
        Self {
            // Fara1.5 is most commonly trained and evaluated at this viewport.
            width: 1440,
            height: 900,
            device_pixel_ratio: Some(1.0),
        }
    }
}

#[cfg(test)]
mod viewport_tests {
    use super::{ComputerAction, ComputerViewport};

    #[test]
    fn default_matches_fara_grounding_viewport() {
        let viewport = ComputerViewport::default();
        assert_eq!((viewport.width, viewport.height), (1440, 900));
        assert_eq!(viewport.device_pixel_ratio, Some(1.0));
    }

    #[test]
    fn points_outside_the_screen_are_refused() {
        assert!(
            ComputerAction::LeftClick { x: 0.0, y: 1000.0 }
                .check_points()
                .is_ok()
        );
        assert!(ComputerAction::Screenshot.check_points().is_ok());
        for (x, y) in [(99_999.0, -5.0), (f64::NAN, 1.0)] {
            assert!(ComputerAction::LeftClick { x, y }.check_points().is_err());
        }
        let drag = ComputerAction::LeftClickDrag {
            start_x: 1.0,
            start_y: 1.0,
            end_x: 1.0,
            end_y: 1001.0,
        };
        assert!(drag.check_points().unwrap_err().contains("1001"));
    }

    #[test]
    fn scales_fara_coordinates_to_the_captured_viewport() {
        let viewport = ComputerViewport {
            width: 1920,
            height: 1080,
            device_pixel_ratio: Some(1.0),
        };
        assert_eq!(
            ComputerAction::LeftClick { x: 500.0, y: 250.0 }.scaled_for_viewport(&viewport),
            ComputerAction::LeftClick { x: 960.0, y: 270.0 },
        );
        assert_eq!(
            ComputerAction::LeftClick { x: 1000., y: 1000. }.scaled_for_viewport(&viewport),
            ComputerAction::LeftClick { x: 1919., y: 1079. },
        );
    }
}

/// Normalized computer-use action set shared by every model adapter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ComputerAction {
    Screenshot,
    LeftClick {
        x: f64,
        y: f64,
    },
    RightClick {
        x: f64,
        y: f64,
    },
    DoubleClick {
        x: f64,
        y: f64,
    },
    TripleClick {
        x: f64,
        y: f64,
    },
    MouseMove {
        x: f64,
        y: f64,
    },
    LeftClickDrag {
        start_x: f64,
        start_y: f64,
        end_x: f64,
        end_y: f64,
    },
    Type {
        text: String,
    },
    Keypress {
        keys: Vec<String>,
    },
    Scroll {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Wait {
        #[serde(default = "default_wait_ms")]
        milliseconds: u64,
    },
    VisitUrl {
        url: String,
    },
    WebSearch {
        query: String,
    },
    /// Go back one page in the browser's history.
    HistoryBack,
    /// Run a command line in the isolated desktop.
    LaunchApp {
        command: String,
    },
    Memorize {
        fact: String,
    },
    AskUser {
        question: String,
    },
    Terminate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<String>,
    },
}

fn default_wait_ms() -> u64 {
    1000
}

impl ComputerAction {
    /// Refuse a point outside the 0..1000 model display, so a model that aimed
    /// wrong can correct itself instead of having the screen edge clicked.
    pub fn check_points(&self) -> Result<(), String> {
        let points = match *self {
            Self::LeftClick { x, y }
            | Self::RightClick { x, y }
            | Self::DoubleClick { x, y }
            | Self::TripleClick { x, y }
            | Self::MouseMove { x, y }
            | Self::Scroll { x, y, .. } => vec![(x, y)],
            Self::LeftClickDrag {
                start_x,
                start_y,
                end_x,
                end_y,
            } => vec![(start_x, start_y), (end_x, end_y)],
            _ => Vec::new(),
        };
        let range = 0.0..=FARA_DISPLAY_SIZE;
        match points
            .into_iter()
            .find(|(x, y)| !range.contains(x) || !range.contains(y))
        {
            Some((x, y)) => Err(format!(
                "Point ({x}, {y}) is outside the screen. Coordinates run from 0 to {FARA_DISPLAY_SIZE} on both axes; nothing was done."
            )),
            None => Ok(()),
        }
    }

    /// Convert Fara's 0..1000 model-display coordinates into pixels in the
    /// captured viewport. Scroll deltas are wheel/pixel movement, so only the
    /// scroll anchor is rescaled.
    pub fn scaled_for_viewport(&self, viewport: &ComputerViewport) -> Self {
        let scale_x = viewport.width as f64 / FARA_DISPLAY_SIZE;
        let scale_y = viewport.height as f64 / FARA_DISPLAY_SIZE;
        let point = |x: f64, y: f64| {
            (
                (x.clamp(0.0, FARA_DISPLAY_SIZE) * scale_x)
                    .min(viewport.width.saturating_sub(1) as f64),
                (y.clamp(0.0, FARA_DISPLAY_SIZE) * scale_y)
                    .min(viewport.height.saturating_sub(1) as f64),
            )
        };
        match self {
            Self::LeftClick { x, y } => {
                let (x, y) = point(*x, *y);
                Self::LeftClick { x, y }
            }
            Self::RightClick { x, y } => {
                let (x, y) = point(*x, *y);
                Self::RightClick { x, y }
            }
            Self::DoubleClick { x, y } => {
                let (x, y) = point(*x, *y);
                Self::DoubleClick { x, y }
            }
            Self::TripleClick { x, y } => {
                let (x, y) = point(*x, *y);
                Self::TripleClick { x, y }
            }
            Self::MouseMove { x, y } => {
                let (x, y) = point(*x, *y);
                Self::MouseMove { x, y }
            }
            Self::LeftClickDrag {
                start_x,
                start_y,
                end_x,
                end_y,
            } => {
                let (start_x, start_y) = point(*start_x, *start_y);
                let (end_x, end_y) = point(*end_x, *end_y);
                Self::LeftClickDrag {
                    start_x,
                    start_y,
                    end_x,
                    end_y,
                }
            }
            Self::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                let (x, y) = point(*x, *y);
                Self::Scroll {
                    x,
                    y,
                    delta_x: *delta_x,
                    delta_y: *delta_y,
                }
            }
            _ => self.clone(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Screenshot => "screenshot",
            Self::LeftClick { .. } => "left_click",
            Self::RightClick { .. } => "right_click",
            Self::DoubleClick { .. } => "double_click",
            Self::TripleClick { .. } => "triple_click",
            Self::MouseMove { .. } => "mouse_move",
            Self::LeftClickDrag { .. } => "left_click_drag",
            Self::Type { .. } => "type",
            Self::Keypress { .. } => "keypress",
            Self::Scroll { .. } => "scroll",
            Self::Wait { .. } => "wait",
            Self::VisitUrl { .. } => "visit_url",
            Self::WebSearch { .. } => "web_search",
            Self::HistoryBack => "history_back",
            Self::LaunchApp { .. } => "launch_app",
            Self::Memorize { .. } => "memorize",
            Self::AskUser { .. } => "ask_user",
            Self::Terminate { .. } => "terminate",
        }
    }

    pub fn requires_approval(&self, mode: ComputerPermissionMode) -> bool {
        match mode {
            ComputerPermissionMode::AllowAll => false,
            ComputerPermissionMode::SkipPermissions => matches!(
                self,
                Self::AskUser { .. }
                    | Self::Type { .. }
                    | Self::Keypress { .. }
                    | Self::VisitUrl { .. }
                    // Coordinates do not convey intent. A click can submit a
                    // purchase, consent, delete data, or send a message, so it
                    // is never safe to auto-approve based on its primitive.
                    | Self::LeftClick { .. }
                    | Self::RightClick { .. }
                    | Self::DoubleClick { .. }
                    | Self::TripleClick { .. }
                    | Self::LeftClickDrag { .. }
                    // A search sends its words to another site. Scrolling,
                    // moving the pointer and going back submit nothing.
                    | Self::WebSearch { .. }
                    | Self::LaunchApp { .. }
            ),
            ComputerPermissionMode::BrowserOnly | ComputerPermissionMode::Ask => !matches!(
                self,
                Self::Screenshot
                    | Self::Wait { .. }
                    | Self::Memorize { .. }
                    | Self::Terminate { .. }
            ),
        }
    }

    /// [`Self::requires_approval`] for a known target. In the separate browser
    /// the keys that scroll a page are treated as scrolling. On the desktop a
    /// key goes to whichever app is in front, so every key still asks.
    pub fn requires_approval_on(
        &self,
        target: ComputerTarget,
        mode: ComputerPermissionMode,
    ) -> bool {
        self.requires_approval(mode)
            && !(target == ComputerTarget::Browser
                && mode == ComputerPermissionMode::SkipPermissions
                && self.only_presses_scroll_keys())
    }

    /// Whether this is Page Up, Page Down, Home or End with nothing held down.
    /// With a modifier the same keys select text or switch tabs.
    fn only_presses_scroll_keys(&self) -> bool {
        const SCROLL_KEYS: [&str; 8] = [
            "PAGEUP",
            "PAGE_UP",
            "PGUP",
            "PAGEDOWN",
            "PAGE_DOWN",
            "PGDN",
            "HOME",
            "END",
        ];
        matches!(self, Self::Keypress { keys } if !keys.is_empty()
        && keys.iter().all(|key| {
            SCROLL_KEYS.contains(&key.trim().to_ascii_uppercase().as_str())
        }))
    }

    /// Desktops never accept browser-only actions; web search is browser-only;
    /// launching apps is supported on the isolated desktop and mobile simulators/devices.
    pub fn allowed_on(&self, target: ComputerTarget) -> bool {
        !matches!(
            (target, self),
            (
                ComputerTarget::Desktop | ComputerTarget::Isolated,
                Self::VisitUrl { .. } | Self::WebSearch { .. } | Self::HistoryBack
            ) | (
                ComputerTarget::Android | ComputerTarget::IosSimulator,
                Self::WebSearch { .. }
            ) | (
                ComputerTarget::Browser | ComputerTarget::Desktop,
                Self::LaunchApp { .. }
            )
        )
    }
}

/// Result of executing one normalized action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerActionResult {
    pub status: ComputerActionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<ComputerViewport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub needs_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    /// Exact daemon host that produced this result or is awaiting approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_location: Option<ExecutionLocation>,
    /// Paired-client id, or the `owner` sentinel for a bootstrap owner key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by_client_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerActionStatus {
    Ok,
    NeedsApproval,
    Refused,
    Error,
    Finished,
    WaitingForUser,
}

/// OS permission probe status for desktop computer use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsPermissionState {
    Granted,
    /// Integration is present but the OS has not granted consent yet.
    Denied,
    Missing,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsPermissionStatus {
    pub platform: String,
    pub display_server: String,
    pub screen_capture: OsPermissionState,
    pub input_injection: OsPermissionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_hint: Option<String>,
}

/// In-memory / API-facing computer-use session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerSession {
    pub id: String,
    /// Server-side authorization principal, persisted with the session so its
    /// ownership cannot change across a daemon restart.
    #[serde(default = "default_computer_session_owner")]
    pub owner_client_id: String,
    pub title: String,
    pub target: ComputerTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub model_id: Option<String>,
    pub permission_mode: ComputerPermissionMode,
    pub viewport: ComputerViewport,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_page: Option<String>,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub memories: Vec<String>,
}

fn default_computer_session_owner() -> String {
    "owner".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerStep {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ComputerAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ComputerActionResult>,
    pub created_at: String,
}

fn default_zots_enabled() -> bool {
    true
}

/// Which workspace modes appear in the top bar.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceModesPreference {
    pub chat: bool,
    #[serde(default = "default_zots_enabled")]
    pub zots: bool,
    pub agent: bool,
    pub generate: bool,
    pub voice: bool,
    pub computer: bool,
}

impl Default for WorkspaceModesPreference {
    fn default() -> Self {
        Self {
            chat: true,
            zots: true,
            agent: true,
            generate: true,
            voice: true,
            computer: false,
        }
    }
}

impl WorkspaceModesPreference {
    pub fn normalize(mut self) -> Self {
        if !self.chat
            && !self.zots
            && !self.agent
            && !self.generate
            && !self.voice
            && !self.computer
        {
            self.chat = true;
        }
        self
    }

    pub fn enabled_modes(&self) -> Vec<&'static str> {
        let mut modes = Vec::new();
        if self.chat {
            modes.push("chat");
        }
        if self.zots {
            modes.push("zots");
        }
        if self.agent {
            modes.push("agent");
        }
        if self.generate {
            modes.push("generate");
        }
        if self.voice {
            modes.push("voice");
        }
        if self.computer {
            modes.push("computer");
        }
        modes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_modes_require_at_least_one() {
        let normalized = WorkspaceModesPreference {
            chat: false,
            zots: false,
            agent: false,
            generate: false,
            voice: false,
            computer: false,
        }
        .normalize();
        assert!(normalized.chat);
    }

    #[test]
    fn browser_only_actions_rejected_on_desktop() {
        let action = ComputerAction::VisitUrl {
            url: "https://example.com".into(),
        };
        assert!(!action.allowed_on(ComputerTarget::Desktop));
        assert!(action.allowed_on(ComputerTarget::Browser));
        assert!(action.allowed_on(ComputerTarget::Android));
        assert!(action.allowed_on(ComputerTarget::IosSimulator));
        assert!(
            ComputerAction::LaunchApp {
                command: "com.android.settings".into()
            }
            .allowed_on(ComputerTarget::Android)
        );
        assert!(
            ComputerAction::LaunchApp {
                command: "com.apple.mobilesafari".into()
            }
            .allowed_on(ComputerTarget::IosSimulator)
        );
        assert!(
            !ComputerAction::WebSearch {
                query: "weather".into()
            }
            .allowed_on(ComputerTarget::Android)
        );
    }

    #[test]
    fn scroll_keys_skip_approval_only_alone_and_in_the_browser() {
        use ComputerPermissionMode::{Ask, BrowserOnly, SkipPermissions};
        let press = |keys: &[&str]| ComputerAction::Keypress {
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
        };
        for key in ["PageUp", "page_down", "Home", "End"] {
            let action = press(&[key]);
            assert!(!action.requires_approval_on(ComputerTarget::Browser, SkipPermissions));
            assert!(action.requires_approval_on(ComputerTarget::Desktop, SkipPermissions));
            for mode in [Ask, BrowserOnly] {
                assert!(action.requires_approval_on(ComputerTarget::Browser, mode));
            }
        }
        for keys in [
            &["Shift", "End"][..],
            &["Ctrl", "PageDown"],
            &["Enter"],
            &["End", "Enter"],
            &["ArrowDown"],
            &["Space"],
            &[],
        ] {
            assert!(
                press(keys).requires_approval_on(ComputerTarget::Browser, SkipPermissions),
                "{keys:?}"
            );
        }
    }
}
