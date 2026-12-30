pub(crate) mod chat_hook;
pub(crate) mod input_guard;
pub(super) mod requests;
pub(crate) mod sidebar;

use crate::panels::{entries, form};
use crate::workspace::{
    Action as A,
    browser::{self, Adapter},
};
use crate::*;
use brazier_protocol::computer_types::ComputerPermissionMode as Mode;
use serde_json::json;
use std::{cell::Cell, rc::Rc, time::{Duration, Instant}};

pub(crate) struct Controls {
    pub(crate) model: String,
    target: String,
    device_id: Option<String>,
    mode: Mode,
    confirmation: Option<(String, Page, Mode)>,
    pub(crate) adapter: Adapter,
    address: Entity<InputState>,
    pub(crate) memory_input: Entity<InputState>,
    viewport_focus: FocusHandle,
    pending_desktop: Option<String>,
    pub(crate) fullscreen: Option<(String, bool)>,
    pub(crate) agent_without_asking: bool,
    pub(crate) agent_config: chat_hook::AgentComputerConfig,
    agent_config_dir: std::path::PathBuf,
    pub(crate) auto_approved: std::collections::HashSet<String>,
    pub(crate) auto_loop: bool,
    // Captured when the user submits. A late acknowledgement after navigating
    // away, even to the same task again, must never resume automation.
    pub(crate) pending_task_auto: Option<bool>,
    pub(crate) auto_session: Option<String>,
    pub(crate) auto_armed: bool,
    last_scroll: Option<(String, Instant)>,
    drag_start: Option<(String, f64, f64)>,
    delete_confirm: Option<String>,
    delete_focus: crate::ember::ConfirmFocus,
    pub(crate) show_thoughts: std::collections::HashSet<String>,
    pub(crate) live_thought: Option<(String, String)>,
    pub(crate) live: sidebar::LiveSidebar,
}

impl Controls {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let agent_config = if cfg!(test) {
            chat_hook::AgentComputerConfig::default()
        } else {
            chat_hook::AgentComputerConfig::load(&brazier_protocol::desktop::default_data_dir())
                .unwrap_or_default()
        };
        let agent_without_asking = agent_config.without_asking;
        Self {
            model: String::new(),
            target: "browser".into(),
            device_id: None,
            mode: Mode::Ask,
            confirmation: None,
            adapter: Adapter::Auto,
            fullscreen: None,
            agent_without_asking,
            agent_config,
            agent_config_dir: brazier_protocol::desktop::default_data_dir(),
            auto_approved: Default::default(),
            auto_loop: true,
            pending_task_auto: None,
            auto_session: None,
            auto_armed: false,
            last_scroll: None,
            drag_start: None,
            delete_confirm: None,
            delete_focus: crate::ember::ConfirmFocus::new(cx),
            show_thoughts: Default::default(),
            live_thought: None,
            address: cx.new(|cx| InputState::new(window, cx).placeholder("https://")),
            memory_input: cx.new(|cx| InputState::new(window, cx).placeholder("Add a fact for the model to remember…")),
            viewport_focus: cx.focus_handle(),
            pending_desktop: None,
            live: sidebar::LiveSidebar::new(window, cx),
        }
    }

    pub(crate) fn leave_task(&mut self) {
        self.pending_task_auto = None;
        self.auto_session = None;
        self.auto_armed = false;
    }

    fn set_auto_loop(&mut self, on: bool) {
        self.auto_loop = on;
        if !on {
            if let Some(auto) = &mut self.pending_task_auto {
                *auto = false;
            }
            self.auto_session = None;
            self.auto_armed = false;
        }
    }

    pub(crate) fn open_delete_confirm(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.delete_confirm = Some(id);
        self.delete_focus.open(true, window, cx);
        cx.notify();
    }

    pub(crate) fn delete_modal(&self, cx: &Context<Desktop>) -> Option<gpui_kit::AnyElement> {
        let id = self.delete_confirm.clone()?;
        let weak_cancel = cx.weak_entity();
        let weak_confirm = cx.weak_entity();
        let on_cancel = move |window: &mut Window, cx: &mut gpui_kit::App| {
            let _ = weak_cancel.update(cx, |view, cx| {
                view.computer.delete_confirm = None;
                view.computer.delete_focus.close(window, cx);
                cx.notify();
            });
        };
        let confirm_id = id;
        let on_confirm = move |window: &mut Window, cx: &mut gpui_kit::App| {
            let id = confirm_id.clone();
            let _ = weak_confirm.update(cx, |view, cx| {
                view.computer.delete_confirm = None;
                view.computer.delete_focus.close(window, cx);
                if !view.busy {
                    view.start(Job::Work(A::DeleteComputer(id)));
                }
                cx.notify();
            });
        };
        let title = "Delete computer session?";
        let message = "Delete this computer session and its recorded steps? This cannot be undone.";
        Some(crate::ember::confirm_dialog(
            "computer-delete",
            title,
            message,
            "Delete session",
            true,
            false,
            &self.delete_focus,
            on_cancel,
            on_confirm,
            cx,
        ))
    }

    pub(crate) fn reset_permissions(&mut self) {
        self.mode = Mode::Ask;
        self.confirmation = None;
        self.pending_desktop = None;
        self.auto_approved.clear();
        self.agent_without_asking = false;
        self.agent_config = Default::default();
        self.device_id = None;
        self.live.reset_for_host();
    }

    /// A local opt-in must never silently allow actions on another machine or account.
    pub(crate) fn load_agent_host(&mut self, scope: &str) {
        let base = brazier_protocol::desktop::default_data_dir();
        self.agent_config_dir = if scope == "local" { base } else { base.join(format!("gpui-agent-{scope}")) };
        self.agent_config = if cfg!(test) {
            Default::default()
        } else {
            chat_hook::AgentComputerConfig::load(&self.agent_config_dir).unwrap_or_default()
        };
        self.agent_without_asking = self.agent_config.without_asking;
        self.auto_approved.clear();
    }

    pub(crate) fn set_agent_without_asking(
        &mut self,
        on: bool,
    ) -> anyhow::Result<()> {
        let mut config = self.agent_config.clone();
        config.without_asking = on;
        self.set_agent_config(config)
    }

    pub(crate) fn set_agent_config(
        &mut self,
        config: chat_hook::AgentComputerConfig,
    ) -> anyhow::Result<()> {
        if !cfg!(test) {
            config.save(&self.agent_config_dir)?;
        }
        self.agent_without_asking = config.without_asking;
        self.agent_config = config;
        Ok(())
    }
}

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    if let Page::Steps(id) = &view.page
        && view.computer.fullscreen.as_ref().is_some_and(|(session, _)| session == id)
    {
        return pane.child(
            row()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .gap_3()
                .p_3()
                .child(view.browser_viewport(id, true, cx).flex_1().min_w_0())
                .child(
                    card(cx, radius::CARD)
                        .id("computer-fullscreen-steps")
                        .w(relative(0.36))
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(space::MD))
                        .child(view.steps_panel(
                            column().gap_3().id("computer-workspace"),
                            id,
                            true,
                            cx,
                        )),
                ),
        );
    }
    let body = column().gap(px(space::LG)).id("computer-workspace");
    let body = match &view.page {
        Page::Control => view.control_panel(body, cx),
        Page::Computer => view.computer_panel(body, cx),
        Page::Steps(id) => view.steps_panel(body, id, false, cx),
        _ => unreachable!(),
    };
    pane.child(
        view.workspace_scroll(|scroll| {
            scroll.child(
                column()
                    .w_full()
                    .max_w(px(868.))
                    .p(px(space::LG + space::SM))
                    .flex_shrink_0()
                    .child(body),
            )
        }),
    )
}

fn toolbar() -> Div {
    row().flex_wrap().gap(px(space::SM))
}

fn section_title(title: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(type_scale::HEADING))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}

fn pill(label: impl Into<SharedString>, highlighted: bool, cx: &App) -> Div {
    caption(label, cx)
        .rounded(px(radius::CONTROL))
        .px(px(space::SM))
        .py(px(space::XS))
        .bg(if highlighted {
            cx.theme().accent
        } else {
            cx.theme().muted
        })
        .when(highlighted, |d| d.text_color(cx.theme().primary))
}

/// What stops desktop control on this computer. The safety helper listens for
/// it, and makes the same choice.
pub(crate) fn stop_key() -> &'static str {
    if cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "Ctrl+Shift+Esc"
    } else {
        "Esc"
    }
}

fn target_label(target: &Value) -> (&'static str, Glyph) {
    match target.as_str() {
        Some("desktop") => ("This Computer", Glyph::Monitor),
        Some("isolated") => ("Isolated Desktop", Glyph::Monitor),
        Some("android") => ("Android", Glyph::Monitor),
        Some("ios_simulator") => ("iOS Simulator", Glyph::Monitor),
        _ => ("Browser", Glyph::Globe),
    }
}

fn is_interactive_target(target: &Value) -> bool {
    matches!(
        target.as_str(),
        Some("browser" | "android" | "ios_simulator" | "isolated")
    )
}

/// Action steps executed in the current browser/device task/run. A new user task
/// (including a follow-up "Set new task") starts a fresh budget. Direct manual
/// clicks/typing (`role == "user_input"`) never consume the model's step budget.
pub(crate) fn browser_task_steps_used(steps: &[Value]) -> usize {
    let start = steps
        .iter()
        .rposition(|step| step["role"] == "user")
        .map(|index| index + 1)
        .unwrap_or(0);
    steps[start..]
        .iter()
        .filter(|step| {
            step["action"].is_object()
                && step["role"] != "user_input"
                && step["result"]["status"] != "needs_approval"
        })
        .count()
}

fn approval_location_verified(pending: &Value) -> bool {
    pending["legacy_missing_location"] != true
        && pending["execution_location"]["kind"]
            .as_str()
            .is_some_and(|kind| !kind.trim().is_empty())
}

fn open_mac_settings_button(
    id: &'static str,
    label: &'static str,
    url: &'static str,
    cx: &Context<Desktop>,
) -> Button {
    control(id, label, false, cx).on_click(cx.listener(move |_, _, _, cx| {
        cx.open_url(url);
    }))
}

pub(crate) fn mac_settings_links(cx: &Context<Desktop>) -> Div {
    toolbar()
        .child(open_mac_settings_button(
            "open-screen-recording-settings",
            "Open Screen Recording settings",
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            cx,
        ))
        .child(open_mac_settings_button(
            "open-accessibility-settings",
            "Open Accessibility settings",
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            cx,
        ))
}

fn selectable_text(
    id: impl Into<ElementId>,
    value: impl Into<SharedString>,
) -> gpui_kit::component::text::TextView {
    let value: SharedString = value.into();
    let escaped = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    gpui_kit::component::text::TextView::html(id, format!("<pre>{escaped}</pre>"))
        .selectable(true)
        .text_size(px(12.))
}

pub(crate) fn execution_location(location: &Value, host: &str, cx: &App) -> Div {
    let label = location["daemon_display_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(host);
    caption(format!("Runs on {label}"), cx)
}

/// The page as the model sees it, with a dot where a click would land.
fn marked_preview(image: std::sync::Arc<Image>, viewport: &Value, action: &Value, cx: &App) -> Div {
    let ratio = viewport_ratio(viewport);
    let point = action["x"]
        .as_f64()
        .zip(action["y"].as_f64())
        .filter(|_| marks_a_point(action));
    const DOT: f32 = 18.;
    div()
        .relative()
        .w_full()
        .aspect_ratio(ratio)
        .overflow_hidden()
        .rounded(px(radius::GROUP))
        .border_1()
        .border_color(cx.theme().border)
        .child(img(image).size_full().object_fit(ObjectFit::Fill))
        .when_some(point, |d, (x, y)| {
            d.child(
                div()
                    .absolute()
                    .left(relative((x / 1000.).clamp(0., 1.) as f32))
                    .top(relative((y / 1000.).clamp(0., 1.) as f32))
                    .ml(px(-DOT / 2.))
                    .mt(px(-DOT / 2.))
                    .size(px(DOT))
                    .rounded_full()
                    .border_2()
                    .border_color(gpui_kit::white())
                    .bg(cx.theme().primary.opacity(0.75)),
            )
        })
}

fn marks_a_point(action: &Value) -> bool {
    matches!(
        action["type"].as_str(),
        Some("left_click" | "right_click" | "double_click" | "triple_click")
    )
}

fn viewport_ratio(viewport: &Value) -> f32 {
    match (viewport["width"].as_f64(), viewport["height"].as_f64()) {
        (Some(width), Some(height)) if width > 0. && height > 0. => (width / height) as f32,
        _ => 1.6,
    }
}

/// The answer a finished task ended with, until the next task starts.
fn finished_answer(steps: &[Value]) -> Option<String> {
    let last = steps.last()?;
    if last["action"]["type"] != "terminate" {
        return None;
    }
    let answer = text(&last["action"]["response"]);
    Some(if answer.trim().is_empty() {
        "The task finished without a written answer.".to_owned()
    } else {
        answer
    })
}

/// Why a task stopped without an answer.
fn stopped_note(steps: &[Value]) -> Option<String> {
    let result = &steps.last()?["result"];
    match result["status"].as_str()? {
        "refused" | "denied" => Some(
            "The last step was not allowed, so the task stopped. Say what to do instead, or let the model suggest another step."
                .to_owned(),
        ),
        "error" | "failed" => Some(format!(
            "The last step failed, so the task stopped. {}",
            text(&result["message"])
        )),
        _ => None,
    }
}

/// Why the model wants the step it is asking about.
fn latest_reasoning(steps: &[Value]) -> Option<String> {
    steps
        .iter()
        .rev()
        .take_while(|step| step["role"] != "user")
        .find_map(|step| step["thought"].as_str().map(str::trim).filter(|t| !t.is_empty()))
        .map(str::to_owned)
}

fn image_preview(image: std::sync::Arc<Image>) -> Div {
    div()
        .relative()
        .w_full()
        .h(px(320.))
        .flex_shrink_0()
        .child(contained_image(image))
}

/// Fills its parent without cropping. A plain full-width image grows to its
/// own height and loses its lower part to the parent's edge.
fn contained_image(image: std::sync::Arc<Image>) -> Img {
    img(image)
        .absolute()
        .inset_0()
        .size_full()
        .object_fit(ObjectFit::Contain)
}

fn permission_labels(mode: Mode) -> (&'static str, &'static str) {
    match mode {
        Mode::Ask => ("Ask first", "Approve each click, keystroke, and page load."),
        Mode::BrowserOnly => ("Browser only", "No desktop control. Browser actions still ask."),
        Mode::SkipPermissions => ("Skip low-risk", "Scrolling, moving the pointer, and going back run freely. In the browser, so do Page Up, Page Down, Home, and End. Clicks, typing, other keys, searches, and opening pages still ask."),
        Mode::AllowAll => ("Allow all", "Nothing asks first."),
    }
}

fn desktop_permissions_ready(permissions: &Value) -> bool {
    permissions["screen_capture"] == "granted" && permissions["input_injection"] == "granted"
}

fn has_missing_os_permissions(permissions: &Value) -> bool {
    ["screen_capture", "input_injection"].iter().any(|key| {
        matches!(permissions[*key].as_str(), Some("denied" | "missing"))
    })
}

pub(crate) fn pending_user_question(steps: &Value) -> Option<String> {
    for step in entries(steps).iter().rev() {
        if step["role"] == "user" {
            return None;
        }
        let result = &step["result"];
        if result["status"] == "waiting_for_user" {
            let message = text(&result["message"]);
            let question = text(&step["action"]["question"]);
            let prompt = if !message.trim().is_empty() {
                message
            } else if !question.trim().is_empty() {
                question
            } else {
                "The model asked for input.".to_owned()
            };
            return Some(prompt);
        }
    }
    None
}

fn pending_desktop_approval(steps: &Value) -> Option<String> {
    let last = entries(steps).last()?;
    if last["result"]["status"] != "needs_approval" {
        return None;
    }
    let message = text(&last["result"]["message"]);
    if message.trim().is_empty() {
        Some("A desktop action is still waiting for approval.".to_owned())
    } else {
        Some(message)
    }
}

fn desktop_resume_blocker(
    local_control: bool,
    permissions: &Value,
    running: bool,
    mode: Option<Mode>,
    model: &str,
) -> Option<&'static str> {
    if running {
        return Some("Stop this running desktop session before continuing it.");
    }
    if !local_control {
        return Some(
            "Desktop sessions can only be continued on the computer they run on.",
        );
    }
    if !desktop_permissions_ready(permissions) {
        return Some(
            "Grant screen capture and input injection permissions before continuing desktop control.",
        );
    }
    let Some(mode) = mode else {
        return Some("This session has an unrecognized permission mode.");
    };
    if mode == Mode::BrowserOnly {
        return Some("Desktop control is disabled in Browser only mode. Choose another mode first.");
    }
    if model.trim().is_empty() {
        return Some("This session has no vision model. Select a model before continuing.");
    }
    None
}

fn desktop_start_blocker(
    local_control: bool,
    permissions: &Value,
    selected_desktop: bool,
    mode: Mode,
) -> Option<&'static str> {
    if !selected_desktop {
        return None;
    }
    if mode == Mode::BrowserOnly {
        return Some("Desktop control is disabled in Browser only mode.");
    }
    if !local_control {
        return Some(
            "Desktop control must be allowed on the computer itself. Over a remote connection you can use browser sessions.",
        );
    }
    if !desktop_permissions_ready(permissions) {
        return Some(
            "Grant screen capture and input injection permissions before starting desktop control.",
        );
    }
    None
}

impl Desktop {
    pub(crate) fn advance_computer_auto(&mut self, cx: &mut Context<Self>) {
        if !self.computer.auto_loop || self.desktop_busy() || !self.computer.auto_armed {
            return;
        }
        let Page::Steps(id) = self.page.clone() else {
            self.computer.auto_session = None;
            self.computer.auto_armed = false;
            return;
        };
        if self.computer.auto_session.as_deref() != Some(id.as_str())
            || self.panel["session"]["id"].as_str() != Some(id.as_str())
            || !is_interactive_target(&self.panel["session"]["target"])
            || self.opening_chat.is_some()
            || self.loading_page.is_some()
        {
            self.computer.auto_session = None;
            self.computer.auto_armed = false;
            return;
        }
        let session_status = text(&self.panel["session"]["status"]);
        if matches!(session_status.as_str(), "stopped" | "failed" | "cancelled") {
            self.computer.auto_session = None;
            self.computer.auto_armed = false;
            return;
        }
        let steps = entries(&self.panel["steps"]);
        if stopped_note(steps).is_some() {
            self.computer.auto_session = None;
            self.computer.auto_armed = false;
            return;
        }
        let last = steps.last();
        let action_steps = browser_task_steps_used(steps);
        if let Some(last) = last {
            let action_kind = text(&last["action"]["type"]);
            let status = text(&last["result"]["status"]);
            if action_kind == "terminate"
                || matches!(
                    status.as_str(),
                    "refused" | "denied" | "failed" | "error" | "waiting_for_user"
                )
            {
                self.computer.auto_session = None;
                self.computer.auto_armed = false;
                return;
            }
        }
        if action_steps >= browser::MAX_BROWSER_STEPS as usize {
            self.computer.auto_session = None;
            self.computer.auto_armed = false;
            self.notice = format!(
                "Computer Use stopped at the {}-step limit for this task. Set a new task to continue with a fresh budget.",
                browser::MAX_BROWSER_STEPS
            );
            return;
        }
        if !self.panel["pending"].is_null() {
            self.computer.auto_armed = false;
            return;
        }
        self.computer.auto_armed = false;
        if self.panel["proposal"].is_object() {
            self.start(Job::Work(A::Submit(
                id,
                self.panel["proposal"].clone(),
            )));
        } else {
            self.start(Job::Work(A::Suggest(id, self.computer.adapter)));
        }
        cx.notify();
    }

    pub(crate) fn exit_computer_fullscreen(&mut self, window: &mut Window) {
        if let Some((_, true)) = self.computer.fullscreen.take()
            && window.is_fullscreen()
        {
            window.toggle_fullscreen();
        }
    }

    pub(crate) fn computer_models(&self) -> Vec<&Value> {
        let mut models: Vec<_> = self.models.iter().filter(|model| {
            crate::panels::chat_model(model) && (
                model["capabilities"]["computer_use"] == true
                    || entries(&model["capabilities"]["input_modalities"]).iter().any(|m| m == "image")
            )
        }).collect();
        models.sort_by_cached_key(|model| (
            model["capabilities"]["computer_use"] != true,
            model_name(model["id"].as_str().unwrap_or_default()).to_lowercase(),
        ));
        models
    }

    pub(crate) fn computer_model(&self) -> &str {
        let models = self.computer_models();
        models.iter().find(|model| model["id"] == self.computer.model)
            .or_else(|| models.first())
            .and_then(|model| model["id"].as_str())
            .unwrap_or_default()
    }

    /// Whether no installed model was made for Computer Use. A model that only
    /// sees images can still try, but it guesses where to click.
    pub(crate) fn needs_computer_model(&self) -> bool {
        !self
            .computer_models()
            .iter()
            .any(|model| model["capabilities"]["computer_use"] == true)
    }

    fn staged_permission(&self) -> Option<Mode> {
        self.computer.confirmation.as_ref()
            .filter(|(host, page, _)| *host == self.host && *page == self.page)
            .map(|(_, _, mode)| *mode)
    }

    fn apply_permission(&mut self, mode: Mode) {
        self.computer.confirmation = None;
        if let Page::Steps(id) = &self.page {
            self.start(Job::Work(A::SetComputerPermission(id.clone(), mode, self.browser_proposal())));
        } else {
            self.computer.mode = mode;
            if mode == Mode::BrowserOnly {
                self.computer.target = "browser".into();
            }
        }
    }

    fn browser_proposal(&self) -> Option<Value> {
        self.panel["proposal"]
            .is_object()
            .then(|| self.panel["proposal"].clone())
    }

    fn permission_picker(&self, mode: Mode, desktop_session: bool, cx: &Context<Self>) -> Div {
        let local = self.panel["local_control"] == true;
        let locked = self.busy || !self.panel["pending"].is_null();
        let mut options = toolbar();
        for option in [Mode::Ask, Mode::BrowserOnly, Mode::SkipPermissions, Mode::AllowAll] {
            let (label, _) = permission_labels(option);
            let elevated = browser::mode_is_elevated(option);
            options = options.child(choice_button(option.as_str(), label, option == mode, cx)
                .disabled(locked || (desktop_session && option == Mode::BrowserOnly) || (elevated && !local))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if option == mode {
                        v.computer.confirmation = None;
                    } else if elevated {
                        v.computer.confirmation = Some((v.host.clone(), v.page.clone(), option));
                    } else {
                        v.apply_permission(option);
                    }
                    cx.notify();
                })));
        }
        let mut picker = column().gap(px(space::XS))
            .child(caption("Permission mode", cx))
            .child(options)
            .child(caption(permission_labels(mode).1, cx))
            .when(!local, |d| d.child(caption("Unattended modes require the local desktop owner.", cx)));
        if let Some(option) = self.staged_permission().filter(|_| local) {
            let (label, detail) = permission_labels(option);
            let warning = format!(
                "{detail} Only use this mode with a trusted task. The orange safety indicator and {} emergency stop remain active.",
                stop_key()
            );
            picker = picker
                .child(notice(&warning, cx).mx_0())
                .child(toolbar()
                    .child(control("confirm-permission", format!("Confirm {label}"), true, cx)
                        .disabled(locked)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.staged_permission() == Some(option) && v.panel["local_control"] == true {
                                v.apply_permission(option);
                                cx.notify();
                            }
                        })))
                    .child(control("cancel-permission", "Cancel", false, cx)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.computer.confirmation = None;
                            cx.notify();
                        }))));
        }
        picker
    }

    /// How the model's replies are read. Auto is right for every model Brazier
    /// installs, so the choice stays out of the way until it is changed.
    fn adapter_selector(&self, cx: &Context<Self>) -> Div {
        let (open, toggle) = self.disclosure("computer:adapter".into(), "Advanced", cx);
        if !open && self.computer.adapter == Adapter::Auto {
            return row().child(toggle);
        }
        let mut choices = toolbar();
        for (adapter, label) in [
            (Adapter::Auto, "Auto"),
            (Adapter::PromptedJson, "Prompted JSON"),
            (Adapter::Fara, "Fara"),
            (Adapter::OpenAiTools, "OpenAI Tools"),
            (Adapter::UiTars, "UI-TARS"),
        ] {
            choices = choices.child(
                choice_button(label, label, self.computer.adapter == adapter, cx).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.computer.adapter = adapter;
                        cx.notify();
                    }),
                ),
            );
        }
        column()
            .gap(px(space::XS))
            .child(row().child(toggle))
            .child(caption("Model reply format", cx))
            .child(choices)
            .child(hint("Auto picks the format from the model’s name. Change it only if a model you added replies in a different one.", cx))
    }

    /// Everything a first session needs from the model side: one button for the
    /// recommended model, its progress, and a way to bring another.
    fn computer_model_setup(&self, recommended: &Value, cx: &Context<Self>) -> Div {
        let setup = self
            .manage
            .setups
            .iter()
            .rev()
            .find(|setup| entries(&setup["categories"]).iter().any(|c| c == "computer_use"));
        let card = column().gap(px(space::SM));
        if !recommended.is_object() && !self.computer_model().is_empty() {
            return card;
        }
        if let Some(setup) = setup.filter(|setup| setup["can_cancel"] == true) {
            return card
                .child(self.setup_row(setup, false, cx))
                .child(hint("You can start a session here as soon as this finishes.", cx));
        }
        let failed = setup.is_some_and(|setup| setup["status"] == "failed");
        let mut actions = toolbar().flex_wrap();
        if recommended.is_object() {
            let label = text(&recommended["label"]);
            let mut label = if label.is_empty() {
                "Install Recommended Model".to_owned()
            } else {
                format!("Install {label}")
            };
            if let Some(bytes) = recommended["bytes"].as_u64().filter(|bytes| *bytes > 0) {
                label = format!("{label} · {}", crate::domains::models::downloads::format_bytes(bytes));
            }
            actions = actions.child(
                task(
                    "computer-install-recommended",
                    label,
                    A::ComputerSetupInstall(recommended.clone(), Page::Computer),
                    cx,
                )
                .map(|b| crate::ember::accent_tint(b, cx))
                .disabled(self.busy),
            );
        }
        card.child(
            crate::ember::notice_kind(
                match (failed, recommended.is_object()) {
                    (false, true) if !self.computer_model().is_empty() => {
                        "None of your models was made for Computer Use, so they may click in the wrong place. This one was, and it fits this computer."
                    }
                    (true, _) => "The model did not finish installing. Try again, or open the options to see why.",
                    (_, true) => "Computer Use needs a model that can see the screen. This one is made for it and fits this computer.",
                    _ => "Computer Use needs a model that can see the screen.",
                },
                crate::ember::NoticeKind::Warning,
                cx,
            )
            .mx_0(),
        )
        .child(actions.child(task(
            "computer-setup-model",
            "Other Options",
            A::Visit(Page::Preferences(crate::settings::Section::Computer)),
            cx,
        )))
    }

    fn desktop_task_form(&self, cx: &Context<Self>) -> Div {
        let input = self.fields.desktop.clone();
        let submit = move |view: &mut Desktop, cx: &mut Context<Desktop>| {
            let value = input.read(cx).value().trim().to_owned();
            if !view.busy && !value.is_empty() {
                view.computer.pending_desktop = Some(value);
                cx.notify();
            }
        };
        let keyboard = Rc::new(submit);
        let click = keyboard.clone();
        let state = self.fields.desktop.clone();
        let empty = self.fields.desktop.clone();
        row()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                        let key = &event.keystroke;
                        if key.key == "enter"
                            && !key.modifiers.shift
                            && !key.modifiers.alt
                            && !state.read(cx).is_composing()
                            && v.picker.is_none()
                            && v.after_discard.is_none()
                        {
                            w.prevent_default();
                            cx.stop_propagation();
                            keyboard(v, cx);
                        }
                    }))
                    .child(crate::ember::field(&self.fields.desktop, cx)),
            )
            .child(
                control("Start desktop task", "Start desktop task", true, cx)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        crate::panels::focus_if_empty(&empty, w, cx);
                        click(v, cx)
                    })),
            )
    }

    fn desktop_consent_card(&self, goal: &str, mode: Mode, cx: &Context<Self>) -> Div {
        let (_, mode_detail) = permission_labels(mode);
        let task: String = goal.chars().take(140).collect();
        section_card(cx)
            .child(section_title("Allow this session to control this computer?"))
            .child(caption(
                format!("The model can see your display and request mouse and keyboard actions. The orange safety indicator stays visible until control is released. Press {} anywhere to stop.", stop_key()),
                cx,
            ))
            .child(caption(format!("Task: {task}"), cx))
            .child(caption(format!("Permission mode: {mode_detail}"), cx))
            .when(browser::mode_is_elevated(mode), |d| {
                d.child(crate::ember::notice_kind(
                    format!("Unattended mode: the model can act without asking first. Only continue with a trusted task; the safety indicator and {} emergency stop remain active.", stop_key()),
                    crate::ember::NoticeKind::Warning,
                    cx,
                ).mx_0())
            })
            .child(
                toolbar()
                    .child(
                        control("allow-desktop-control", "Allow Desktop Control", true, cx)
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if v.busy {
                                    return;
                                }
                                let Some(goal) = v.computer.pending_desktop.take() else {
                                    return;
                                };
                                let mode = if v.panel["local_control"] != true
                                    && browser::mode_is_elevated(v.computer.mode)
                                {
                                    Mode::Ask
                                } else {
                                    v.computer.mode
                                };
                                let local_control = v.panel["local_control"] == true;
                                let permissions = v.panel["permissions"].clone();
                                if let Some(blocker) = desktop_start_blocker(
                                    local_control,
                                    &permissions,
                                    true,
                                    mode,
                                ) {
                                    v.computer.pending_desktop = Some(goal);
                                    v.notice = blocker.to_owned();
                                    cx.notify();
                                    return;
                                }
                                v.computer.target = "desktop".into();
                                v.start(Job::Work(A::Desktop(
                                    goal,
                                    v.computer_model().to_owned(),
                                    v.computer.adapter,
                                    mode,
                                )));
                                cx.notify();
                            })),
                    )
                    .child(control("cancel-desktop-control", "Cancel", false, cx).on_click(
                        cx.listener(|v, _, _, cx| {
                            v.computer.pending_desktop = None;
                            cx.notify();
                        }),
                    )),
            )
    }

    fn desktop_permissions_card(
        &self,
        permissions: &Value,
        check: A,
        cx: &Context<Self>,
    ) -> Div {
        let screen_ok = permissions["screen_capture"] == "granted";
        let input_ok = permissions["input_injection"] == "granted";
        let settings_hint = text(&permissions["settings_hint"]);
        let detail = text(&permissions["detail"]);
        let mut card = section_card(cx)
            .child(section_title("Desktop permissions required"))
            .child(caption(
                "Desktop control requires both screen capture and input injection permission before a task can run.",
                cx,
            ))
            .child(toolbar()
                .child(pill(
                    format!("Screen capture · {}", text(&permissions["screen_capture"])),
                    screen_ok,
                    cx,
                ))
                .child(pill(
                    format!("Input injection · {}", text(&permissions["input_injection"])),
                    input_ok,
                    cx,
                )));
        if !detail.is_empty() {
            card = card.child(caption(detail, cx));
        }
        if !settings_hint.is_empty() {
            card = card.child(hint(settings_hint, cx));
        }
        card = card.child(
            crate::ember::notice_kind(
                "Grant screen capture and input injection permissions before driving the desktop.",
                crate::ember::NoticeKind::Warning,
                cx,
            )
            .mx_0(),
        )
        .when(permissions["platform"] == "macos", |d| {
            d.child(mac_settings_links(cx))
        })
        .child(
            toolbar()
                .child(
                    task(
                        "request-desktop-permissions",
                        "Request OS permissions",
                        A::Permissions,
                        cx,
                    )
                    .disabled(self.busy),
                )
                .child(
                    task("check-desktop-permissions", "Check again", check, cx)
                        .disabled(self.busy),
                )
                .child(
                    task(
                        "configure-desktop-permissions",
                        "Configure desktop permissions",
                        A::Visit(Page::Preferences(crate::settings::Section::Computer)),
                        cx,
                    )
                    .disabled(self.busy),
                ),
        );
        card
    }

    fn control_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let session_id = self.panel["session"]["id"].as_str().map(str::to_owned);
        let mut body = body.child(
            toolbar()
                .justify_between()
                .child(panel_title(Glyph::Monitor, "Desktop Control Review", cx))
                .child(
                    control("end-control", "Stop desktop control", true, cx)
                        .disabled(self.foreground_controls.is_none())
                        .on_click(cx.listener(
                        |v, _, _, cx| {
                            v.decision = None;
                            v.cancel_desktop_control();
                            cx.notify();
                        },
                    )),
                ),
        );
        if let Some(step) = self.panel["step"].as_u64() {
            let limit = self
                .panel["run_limit"]
                .as_u64()
                .unwrap_or(crate::workspace::control::MAX_DESKTOP_STEPS);
            let remaining = limit.saturating_sub(step);
            let mut status_row = toolbar().child(pill(
                format!("Step {step} of {limit} · {remaining} remaining"),
                true,
                cx,
            ));
            if self.panel["location"].is_object() {
                status_row = status_row.child(execution_location(
                    &self.panel["location"],
                    self.host_name(),
                    cx,
                ));
            }
            body = body.child(status_row);
        } else {
            body = body.child(pill(
                format!("Execution host · {}", self.host_name()),
                true,
                cx,
            ));
        }
        body = body.child(
            notice(
                &format!("The orange safety indicator stays visible while desktop control is active. Press {} anywhere to stop and revoke control.", stop_key()),
                cx,
            )
            .mx_0(),
        );
        if let Some((_, image)) = self.preview.as_ref().filter(|(key, _)| {
            key == "desktop" || session_id.as_deref() == Some(key.as_str())
        }) {
            body = body.child(
                card(cx, radius::GROUP)
                    .overflow_hidden()
                    .child(image_preview(image.clone())),
            );
        }
        let live = self
            .computer
            .live_thought
            .as_ref()
            .filter(|(key, _)| session_id.as_deref() == Some(key.as_str()))
            .map(|(_, text)| text.clone());
        let has_live = live.is_some();
        let thinking = live.or_else(|| {
            self.panel["thinking"]
                .as_str()
                .filter(|thinking| !thinking.trim().is_empty())
                .map(str::to_owned)
        });
        if let Some(thinking) = thinking {
            body = body.child(
                section_card(cx)
                    .child(
                        toolbar()
                            .gap_2()
                            .child(caption("Live progress", cx))
                            .when(has_live, |t| {
                                t.child(
                                    row()
                                        .gap_1()
                                        .child(crate::ember::spinner(cx))
                                        .child(caption("Streaming model output", cx)),
                                )
                            }),
                    )
                    .child(selectable_text(
                        "computer-live-control-thought",
                        thinking,
                    )),
            );
        }
        if let Some(question) = pending_user_question(&self.panel["steps"]) {
            body = body.child(
                section_card(cx)
                    .bg(cx.theme().warning.opacity(0.08))
                    .child(section_title("Information needed"))
                    .child(caption(question, cx)),
            );
        }
        if self.decision.is_none() {
            let status = if self.status.trim().is_empty() {
                "Desktop control is active…".to_owned()
            } else {
                self.status.clone()
            };
            return body
                .child(caption(status, cx))
                .child(self.history_card(&self.panel["steps"], cx));
        }
        let location_verified = self.panel["location"]["kind"]
            .as_str()
            .is_some_and(|kind| !kind.trim().is_empty());
        let review = section_card(cx)
            .child(section_title(text(&self.panel["goal"])))
            .child(execution_location(
                &self.panel["location"],
                self.host_name(),
                cx,
            ))
            .child(format_computer_action(&self.panel["action"], cx));
        let review = if location_verified {
            review.child(
                notice(
                    "After approving, switch to the intended window within four seconds. The action uses the current screen and focus.",
                    cx,
                )
                .mx_0(),
            )
        } else {
            review.child(
                crate::ember::notice_kind(
                    "This approval has no verified execution location. Approving is disabled; deny and stop, then start a new desktop task.",
                    crate::ember::NoticeKind::Error,
                    cx,
                )
                .mx_0(),
            )
        };
        let mut decisions = toolbar();
        for (label, allow) in [("Deny and stop", false), ("Approve once", true)] {
            decisions = decisions.child(
                control(label, label, allow, cx)
                    .disabled(allow && !location_verified)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if allow && !location_verified {
                            return;
                        }
                        if let Some(sender) = v.decision.take() {
                            let _ = sender.send(allow);
                        }
                        cx.notify();
                    })),
            );
        }
        body.child(review.child(decisions))
            .child(self.history_card(&self.panel["steps"], cx))
    }

    fn computer_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let permissions = &data["permissions"];
        let local_control = data["local_control"] == true;
        let local = permissions.is_object();
        let mode = if data["local_control"] != true && browser::mode_is_elevated(self.computer.mode) {
            Mode::Ask
        } else {
            self.computer.mode
        };
        let setup = &data["setup"];
        let supported = |target: &str| target == "desktop" || setup["supported_targets"].as_array()
            .is_none_or(|host| host.iter().any(|name| name == target));
        let selected_target = if mode == Mode::BrowserOnly {
            "browser"
        } else if !supported(&self.computer.target)
            || (self.computer.target == "desktop" && !local)
        {
            if supported("browser") { "browser" } else { "android" }
        } else {
            self.computer.target.as_str()
        };
        let desktop = selected_target == "desktop";
        let desktop_blocked = desktop && local && !desktop_permissions_ready(permissions);
        let browser_available = setup["browser"]["available"].as_bool();
        let android_setup = &setup["android"];
        let android_devices = entries(&android_setup["devices"]);
        let android_online: Vec<&Value> = android_devices
            .iter()
            .filter(|d| d["online"] == true)
            .collect();
        let android_avds = sidebar::stopped_avds(android_setup);
        let ios_setup = &setup["ios_simulator"];
        let ios_devices = entries(&ios_setup["devices"]);
        let ios_booted: Vec<&Value> = ios_devices
            .iter()
            .filter(|d| d["booted"] == true)
            .collect();
        let isolated_available = setup["isolated"]["available"].as_bool();
        let recommended = &setup["recommended"];
        let mut target = toolbar();
        let target_choices: Vec<(&'static str, &'static str, bool)> = vec![
            ("browser", "Browser", false),
            ("android", "Android", mode == Mode::BrowserOnly),
            ("ios_simulator", "iOS Simulator", mode == Mode::BrowserOnly),
            (
                "isolated",
                "Isolated Desktop",
                !local_control || !cfg!(target_os = "linux") || mode == Mode::BrowserOnly,
            ),
            ("desktop", "This Computer", !local || mode == Mode::BrowserOnly),
        ];
        for (target_id, label, disabled) in target_choices {
            if (target_id == "isolated" && !cfg!(target_os = "linux"))
                || (!supported(target_id) && selected_target != target_id) {
                continue;
            }
            target = target.child(
                choice_button(label, label, selected_target == target_id, cx)
                    .disabled(disabled)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.computer.target = target_id.to_owned();
                        v.computer.device_id = None;
                        if target_id != "desktop" {
                            v.computer.pending_desktop = None;
                        }
                        cx.notify();
                    })),
            );
        }
        let active_device_id = sidebar::selected_device(setup, selected_target, self.computer.device_id.as_deref());
        let target_ready = match selected_target {
            "desktop" => !desktop_blocked,
            "browser" => browser_available != Some(false),
            "android" | "ios_simulator" => active_device_id.is_some() && self.computer.live.booting.is_none(),
            "isolated" => isolated_available == Some(true) && local_control,
            _ => true,
        };
        let mut body = body
            .child(toolbar().justify_between()
                .child(panel_title(Glyph::Monitor, "Computer Use", cx))
                .child(toolbar()
                    .child(pill(format!("Runs on {}", self.host_name()), true, cx))
                    .child(icon_button("refresh-computer", Glyph::RefreshCw, "Refresh Computer Use")
                        .disabled(self.busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.start(Job::Work(A::Visit(Page::Computer)));
                            cx.notify();
                        })))))
            .child(section_card(cx)
                .child(section_title("New session"))
                .child(toolbar().gap(px(space::LG))
                    .child(column().gap(px(space::XS)).child(caption("Works in", cx)).child(target)))
                .when(!local, |d| d.child(caption(
                    if local_control {
                        "Desktop control requires the local macOS or Linux host."
                    } else {
                        "Browsers and devices run on the selected host. Start desktop control from the host itself."
                    },
                    cx,
                )))
                .child(toolbar().child(caption("Vision model", cx)).child(div().flex_1().min_w_0().child(self.model_button(cx))))
                // The picker shows only a loaded model, so name the one that
                // a session would load.
                .when(
                    self.loaded_picker_model().is_empty() && !self.computer_model().is_empty(),
                    |d| {
                        d.child(caption(
                            format!(
                                "No model is loaded. A session will load {}.",
                                model_name(self.computer_model())
                            ),
                            cx,
                        ))
                    },
                )
                .child(self.permission_picker(mode, false, cx))
                .child(
                    crate::ember::toggle("computer-auto")
                        .label("Run automatically")
                        .checked(self.computer.auto_loop)
                        .on_change(cx.listener(|v, on, _, cx| {
                            v.computer.set_auto_loop(*on);
                            cx.notify();
                        })),
                )
                .child(caption(
                    format!(
                        "New tasks run for up to {} steps and pause when permission is required.",
                        browser::MAX_BROWSER_STEPS
                    ),
                    cx,
                ))
                .child(self.adapter_selector(cx))
                .when(self.needs_computer_model(), |d| {
                    d.child(self.computer_model_setup(recommended, cx))
                })
                .when(browser_available == Some(false) && selected_target == "browser", |d| {
                    d.child(
                        crate::ember::notice_kind(
                            setup["browser"]["requirement"]
                                .as_str()
                                .filter(|text| !text.is_empty())
                                .unwrap_or("Browser sessions require a Chromium-family browser (Chromium or Google Chrome)."),
                            crate::ember::NoticeKind::Warning,
                            cx,
                        )
                        .mx_0(),
                    )
                    .child(
                        toolbar()
                            .flex_wrap()
                            .child(
                                control("computer-browser-setup", "Get Google Chrome", false, cx)
                                    .on_click(|_, _, cx| cx.open_url("https://www.google.com/chrome/")),
                            )
                            .child(icon_button(
                                "computer-browser-check",
                                Glyph::RefreshCw,
                                "Check browser again",
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.start(Job::Work(A::Visit(Page::Computer)));
                                cx.notify();
                            }))),
                    )
                })
                .when(selected_target == "android", |d| {
                    let mut section = column().gap(px(space::XS));
                    if android_setup["available"] == false {
                        section = section.child(
                            crate::ember::notice_kind(
                                android_setup["requirement"]
                                    .as_str()
                                    .unwrap_or("Install Android Platform Tools (`adb`) to control Android devices or emulators."),
                                crate::ember::NoticeKind::Warning,
                                cx,
                            )
                            .mx_0(),
                        );
                    } else {
                        if !android_online.is_empty() {
                            let mut row_devs = toolbar();
                            for (i, dev) in android_online.iter().enumerate() {
                                let serial = text(&dev["serial"]);
                                let label = sidebar::android_label(dev);
                                let chosen = active_device_id.as_deref() == Some(serial.as_str());
                                let pick = serial.clone();
                                row_devs = row_devs.child(
                                    choice_button(("computer-android-dev", i), label, chosen, cx)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.computer.device_id = Some(pick.clone());
                                            cx.notify();
                                        })),
                                );
                            }
                            section = section
                                .child(caption(if active_device_id.is_some() { "Android device" } else { "Choose an Android device" }, cx))
                                .child(row_devs);
                        } else {
                            section = section.child(
                                crate::ember::notice_kind(
                                    "No online Android device or emulator detected. Connect a device with USB debugging or boot an AVD below.",
                                    crate::ember::NoticeKind::Info,
                                    cx,
                                )
                                .mx_0(),
                            );
                        }
                        if let Some(message) = android_setup["emulator_hint"].as_str() {
                            section = section.child(hint(message.to_owned(), cx));
                        }
                        if !android_avds.is_empty() {
                            let mut avds_bar = toolbar();
                            for (i, avd) in android_avds.iter().enumerate() {
                                let name = text(avd);
                                let booting = self.computer.live.booting.as_deref() == Some(name.as_str());
                                let boot_name = name.clone();
                                avds_bar = avds_bar.child(
                                    control(
                                        ("computer-boot-avd", i),
                                        if booting {
                                            format!("Booting {name}…")
                                        } else {
                                            format!("Boot AVD · {name}")
                                        },
                                        false,
                                        cx,
                                    )
                                    .disabled(self.computer.live.booting.is_some())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.boot_live_device("android", boot_name.clone(), cx);
                                    })),
                                );
                            }
                            section = section.child(avds_bar);
                        }
                    }
                    d.child(section)
                })
                .when(selected_target == "ios_simulator", |d| {
                    let mut section = column().gap(px(space::XS));
                    if ios_setup["available"] == false {
                        section = section.child(
                            crate::ember::notice_kind(
                                ios_setup["requirement"]
                                    .as_str()
                                    .unwrap_or("Xcode iOS Simulators require a macOS host (or connect to a remote Mac host)."),
                                crate::ember::NoticeKind::Info,
                                cx,
                            )
                            .mx_0(),
                        );
                    } else {
                        if let Some(hint_text) = ios_setup["input_hint"].as_str().filter(|s| !s.is_empty()) {
                            section = section.child(hint(hint_text.to_owned(), cx));
                        }
                        if !ios_booted.is_empty() {
                            let mut row_sims = toolbar();
                            for (i, sim) in ios_booted.iter().enumerate() {
                                let udid = text(&sim["udid"]);
                                let label = sidebar::simulator_label(sim, ios_devices);
                                let chosen = active_device_id.as_deref() == Some(udid.as_str());
                                let pick = udid.clone();
                                row_sims = row_sims.child(
                                    choice_button(("computer-ios-sim", i), label, chosen, cx)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.computer.device_id = Some(pick.clone());
                                            cx.notify();
                                        })),
                                );
                            }
                            section = section
                                .child(caption(if active_device_id.is_some() { "Booted iOS Simulator" } else { "Choose an iOS Simulator" }, cx))
                                .child(row_sims);
                        } else {
                            section = section.child(
                                crate::ember::notice_kind(
                                    "No booted iOS Simulator found. Boot one below or from Xcode.",
                                    crate::ember::NoticeKind::Info,
                                    cx,
                                )
                                .mx_0(),
                            );
                        }
                        let shutdown_sims: Vec<&Value> = ios_devices
                            .iter()
                            .filter(|d| d["booted"] != true)
                            .collect();
                        if !shutdown_sims.is_empty() {
                            let mut boot_bar = toolbar();
                            for (i, sim) in shutdown_sims.iter().enumerate() {
                                let udid = text(&sim["udid"]);
                                let name = sidebar::simulator_label(sim, ios_devices);
                                let booting = self.computer.live.booting.as_deref() == Some(udid.as_str());
                                let boot_udid = udid.clone();
                                boot_bar = boot_bar.child(
                                    control(
                                        ("computer-boot-ios", i),
                                        if booting {
                                            format!("Booting {name}…")
                                        } else {
                                            format!("Boot {name}")
                                        },
                                        false,
                                        cx,
                                    )
                                    .disabled(self.computer.live.booting.is_some())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.boot_live_device("ios_simulator", boot_udid.clone(), cx);
                                    })),
                                );
                            }
                            section = section.child(boot_bar);
                        }
                    }
                    d.child(section)
                })
                .when(selected_target == "isolated" && isolated_available == Some(false), |d| {
                    d.child(
                        crate::ember::notice_kind(
                            setup["isolated"]["requirement"]
                                .as_str()
                                .unwrap_or("Isolated Desktop is unavailable on this computer."),
                            crate::ember::NoticeKind::Warning,
                            cx,
                        )
                        .mx_0(),
                    )
                })
                .when(
                    self.staged_permission().is_none()
                        && !self.computer_model().is_empty()
                        && target_ready,
                    |d| {
                        if desktop {
                            if let Some(goal) = self.computer.pending_desktop.clone() {
                                d.child(self.desktop_consent_card(&goal, mode, cx))
                            } else {
                                d.child(self.desktop_task_form(cx))
                            }
                        } else if selected_target == "browser" {
                            d.child(form(
                                &self.fields.browser,
                                "Start session",
                                move |v, goal, _| {
                                    A::StartBrowser(goal, v.computer_model().to_owned(), mode)
                                },
                                cx,
                            ))
                        } else {
                            let chosen_target = selected_target.to_owned();
                            let chosen_device = active_device_id.clone();
                            d.child(form(
                                &self.fields.browser,
                                "Start session",
                                move |v, goal, _| A::StartComputerTarget {
                                    goal,
                                    model: v.computer_model().to_owned(),
                                    target: chosen_target.clone(),
                                    mode,
                                    device_id: chosen_device.clone(),
                                },
                                cx,
                            ))
                        }
                    },
                ));
        if desktop_blocked {
            let message = if has_missing_os_permissions(permissions) {
                "Screen capture or input injection permission is missing. Grant permissions in Computer Use settings before running a desktop task."
            } else {
                "Desktop permissions are required before a desktop task can run. Configure them in Computer Use settings."
            };
            body = body.child(
                section_card(cx)
                    .child(
                        crate::ember::notice_kind(
                            message,
                            crate::ember::NoticeKind::Warning,
                            cx,
                        )
                        .mx_0(),
                    )
                    .child(
                        toolbar().flex_wrap().child(
                            task(
                                "open-computer-permissions-settings",
                                "Open Computer Use settings",
                                A::Visit(Page::Preferences(crate::settings::Section::Computer)),
                                cx,
                            )
                            .disabled(self.busy),
                        ),
                    ),
            );
        }
        const RECENT_LIMIT: usize = 5;
        let session_items = entries(&data["sessions"]);
        let mut sessions = section_card(cx).child(
            toolbar().justify_between()
                .child(section_title("Recent sessions"))
                .when(session_items.len() > RECENT_LIMIT, |header| {
                    header.child(
                        control("all-computer-sessions", format!("Search all {} sessions", session_items.len()), false, cx)
                            .icon(Glyph::Search)
                            .on_click(cx.listener(|v, _, window, cx| v.execute(&crate::shell::Entry::Search, window, cx))),
                    )
                }),
        );
        for (i, item) in session_items.iter().take(RECENT_LIMIT).enumerate() {
            let id = text(&item["id"]);
            let (label, icon) = target_label(&item["target"]);
            let resume_id = id.clone();
            let running = item["status"] == "running" || item["running"] == true;
            let desktop_session = item["target"] == "desktop";
            let title = if text(&item["title"]).is_empty() {
                "Untitled session".to_owned()
            } else {
                text(&item["title"])
            };
            let updated = crate::ember::humanize_timestamp(&text(&item["updated_at"]));
            let mut detail = vec![label.to_owned()];
            if !text(&item["model_id"]).is_empty() {
                detail.push(model_name(&text(&item["model_id"])));
            }
            if running {
                detail.push("Running".to_owned());
            } else if !text(&item["status"]).is_empty() {
                detail.push(text(&item["status"]));
            }
            if !updated.is_empty() {
                detail.push(updated);
            }
            let resume_blocker = desktop_session.then(|| {
                desktop_resume_blocker(
                    local_control,
                    permissions,
                    running,
                    browser::permission_mode(&item["permission_mode"]).ok(),
                    &text(&item["model_id"]),
                )
            }).flatten();
            sessions = sessions.child(
                card(cx, radius::GROUP).p(px(space::MD)).child(
                    toolbar()
                        .justify_between()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            row()
                                .gap(px(space::SM))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    row()
                                        .gap(px(space::XS))
                                        .items_center()
                                        .child(Icon::new(icon).text_color(cx.theme().primary))
                                        .when(running, |d| {
                                            d.child(
                                                div()
                                                    .id(("saved-running", i))
                                                    .size(px(7.))
                                                    .rounded_full()
                                                    .bg(cx.theme().info)
                                                    .aria_label("Running"),
                                            )
                                        }),
                                )
                                .child(
                                    column()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            crate::ember::ellipsis(
                                                ("computer-session-title", i),
                                                title,
                                                cx,
                                            )
                                            .text_size(px(type_scale::HEADING))
                                            .font_weight(FontWeight::SEMIBOLD),
                                        )
                                        .child(
                                            crate::ember::ellipsis(
                                                ("computer-session-detail", i),
                                                detail.join(" · "),
                                                cx,
                                            )
                                            .text_size(px(type_scale::CAPTION))
                                            .text_color(cx.theme().muted_foreground),
                                        )
                                        .when_some(resume_blocker, |d, blocker| {
                                            d.child(caption(blocker, cx))
                                        }),
                                ),
                        )
                        .child(
                            toolbar()
                                .child(
                                    control(("open", i), "Open", false, cx)
                                        .disabled(self.busy)
                                        .on_click(cx.listener({
                                            let id = id.clone();
                                            move |v, _, window, cx| v.open_computer_history(id.clone(), window, cx)
                                        })),
                                )
                                .when(desktop_session, |t| t.child(
                                    control(("resume", i), "Continue", false, cx)
                                        .disabled(self.busy || resume_blocker.is_some())
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if v.busy {
                                                return;
                                            }
                                            v.start(Job::Work(A::ResumeDesktop(
                                                resume_id.clone(),
                                                v.computer.adapter,
                                                None,
                                            )));
                                            cx.notify();
                                        }))
                                ))
                                .when(running, |t| t.child(
                                    task(("stop", i), "Stop", A::StopComputer(id.clone()), cx)
                                        .disabled(self.busy)
                                ))
                                .child(
                                    icon_button(("delete", i), Glyph::Trash, "Delete session")
                                        .danger()
                                        .disabled(self.busy)
                                        .on_click(cx.listener({
                                            let delete_id = id.clone();
                                            move |v, _, window, cx| {
                                                v.open_delete_computer_confirm(
                                                    delete_id.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        })),
                                ),
                        ),
                ),
            );
        }
        body.child(sessions.when(session_items.is_empty(), |d| {
            d.child(crate::ember::empty_state(
                Glyph::Monitor,
                "No saved sessions on this host",
                "Start a browser or desktop task above. Sessions appear here and in the sidebar with their model, status and last update time.",
                cx,
            ))
        }))
    }

    pub(crate) fn open_delete_computer_confirm(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.computer.open_delete_confirm(id, window, cx);
    }

    fn steps_panel(&self, mut body: Stateful<Div>, id: &str, split: bool, cx: &Context<Self>) -> Stateful<Div> {
        let data = &self.panel;
        let session = &data["session"];
        let (target, _) = target_label(&session["target"]);
        let steps = entries(&data["steps"]);
        let memories = entries(&data["memories"]);
        let title = if text(&session["title"]).is_empty() {
            "Untitled session".to_owned()
        } else {
            text(&session["title"])
        };
        let title_too_long = title.chars().count() > 80;
        body = body
            .child(
                toolbar()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(task(
                        "sessions",
                        "All sessions",
                        A::Visit(Page::Computer),
                        cx,
                    ))
                    .child(
                        toolbar()
                            .flex_wrap()
                            .child(task(
                                "stop-session",
                                "Stop session",
                                A::StopComputer(id.to_owned()),
                                cx,
                            )
                            .disabled(self.busy))
                            .child(
                                control("delete-session", "Delete session", false, cx)
                                    .danger()
                                    .disabled(self.busy)
                                    .on_click(cx.listener({
                                        let id = id.to_owned();
                                        move |v, _, window, cx| {
                                            v.open_delete_computer_confirm(id.clone(), window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .child(
                column()
                    .gap(px(space::XS))
                    .when(title_too_long, |d| {
                        d.child(
                            crate::ember::ellipsis(format!("computer-steps-title-{id}"), title.clone(), cx)
                                .text_size(px(type_scale::TITLE))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                    })
                    .when(!title_too_long, |d| {
                        d.child(
                            div()
                                .text_size(px(type_scale::TITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.clone()),
                        )
                    })
                    .child(
                        toolbar()
                            .flex_wrap()
                            .child(pill(target, false, cx))
                            .child(pill(model_name(&text(&session["model_id"])), false, cx))
                            .child(pill(self.host_name().to_owned(), false, cx))
                            .when(is_interactive_target(&session["target"]), |r| {
                                let used = browser_task_steps_used(steps);
                                r.child(pill(
                                    format!("{used} of {} steps", browser::MAX_BROWSER_STEPS),
                                    false,
                                    cx,
                                ))
                            })
                            .when_some(session["device_name"].as_str().filter(|s| !s.is_empty()), |r, dev| {
                                r.child(pill(dev.to_owned(), false, cx))
                            })
                            .when(session["target"] == "desktop", |r| {
                                r.child(pill(
                                    format!(
                                        "Run limit · {} steps / 10 min",
                                        crate::workspace::control::MAX_DESKTOP_STEPS
                                    ),
                                    false,
                                    cx,
                                ))
                            })
                            .when(
                                self.computer.auto_session.as_deref() == Some(id),
                                |r| {
                                    r.child(
                                        row()
                                            .gap_1()
                                            .child(crate::ember::spinner(cx))
                                            .child(caption(
                                                if data["pending"].is_null() {
                                                    "Running"
                                                } else {
                                                    "Waiting for you"
                                                },
                                                cx,
                                            )),
                                    )
                                },
                            ),
                    )
            );
        let mode = browser::permission_mode(&session["permission_mode"]).ok();
        if let Some(answer) = finished_answer(steps) {
            body = body.child(
                section_card(cx)
                    .child(
                        toolbar()
                            .justify_between()
                            .child(section_title("Result"))
                            .child(crate::ember::copy_button(
                                "copy-computer-result",
                                format!("computer-result-{id}"),
                                "Copy",
                                answer.clone(),
                                self.copy_feedback_is_copied(&format!("computer-result-{id}")),
                                cx,
                            )),
                    )
                    .child(crate::domains::chat::rich_text::markdown(
                        SharedString::from(format!("computer-result-{id}")),
                        &answer,
                    )),
            );
        }
        if is_interactive_target(&session["target"])
            && data["pending"].is_null()
            && let Some(note) = stopped_note(steps)
        {
            body = body.child(notice(&note, cx).mx_0());
        }
        if session["target"] == "browser" && data["setup"]["browser"]["available"] == false {
            body = body.child(
                section_card(cx)
                    .child(section_title("Chromium browser required"))
                    .child(caption(
                        data["setup"]["browser"]["requirement"]
                            .as_str()
                            .filter(|text| !text.is_empty())
                            .unwrap_or("Install Chromium or Google Chrome to run browser Computer Use sessions."),
                        cx,
                    ))
                    .child(
                        toolbar()
                            .child(task(
                                "steps-open-browser-setup",
                                "Open Computer Use setup",
                                A::Visit(Page::Preferences(crate::settings::Section::Computer)),
                                cx,
                            )),
                    ),
            );
        }
        let desktop_session = session["target"] == "desktop";
        if desktop_session {
            if data["local_control"] != true {
                body = body.child(
                    notice(
                        "Desktop control must be allowed on the computer itself. Over a remote connection you can use browser sessions.",
                        cx,
                    )
                    .mx_0(),
                );
            }
            if let Some((_, image)) = self
                .preview
                .as_ref()
                .filter(|(key, _)| key == id || key == "desktop")
            {
                body = body.child(
                    card(cx, radius::GROUP)
                        .overflow_hidden()
                        .child(image_preview(image.clone())),
                );
            }
            if data["permissions"].is_object() && !desktop_permissions_ready(&data["permissions"]) {
                body = body.child(self.desktop_permissions_card(
                    &data["permissions"],
                    A::Visit(Page::Steps(id.to_owned())),
                    cx,
                ));
            }
            let pending_question = pending_user_question(&data["steps"]);
            let pending_approval = pending_desktop_approval(&data["steps"]);
            let running = session["running"] == true;
            let resume_blocker = desktop_resume_blocker(
                data["local_control"] == true,
                &data["permissions"],
                running,
                mode,
                &text(&session["model_id"]),
            )
            .or_else(|| {
                pending_approval
                    .as_ref()
                    .map(|_| "Resolve or cancel the pending approval before continuing.")
            });
            let mut resume = section_card(cx)
                .child(section_title("Continue desktop session"))
                .child(caption(
                    format!("Each Continued run gets a fresh safety indicator, {} stop, and a hard limit of 12 steps or 10 minutes.", stop_key()),
                    cx,
                ))
                .child(self.adapter_selector(cx));
            if let Some(question) = &pending_question {
                resume = resume.child(caption(
                    format!("Answer the pending question before continuing: {question}"),
                    cx,
                ));
            }
            if let Some(blocker) = resume_blocker {
                resume = resume.child(caption(blocker, cx));
            } else {
                let resume_id = id.to_owned();
                let requires_answer = pending_question.is_some();
                let adapter = self.computer.adapter;
                resume = resume
                    .child(crate::ember::field(&self.fields.desktop, cx))
                    .child(
                        control(
                            "resume-desktop",
                            if requires_answer {
                                "Answer and continue"
                            } else {
                                "Continue desktop session"
                            },
                            true,
                            cx,
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            if v.busy {
                                return;
                            }
                            let answer = v.fields.desktop.read(cx).value().trim().to_owned();
                            if requires_answer && answer.is_empty() {
                                v.notice =
                                    "Answer the pending question before continuing desktop control."
                                        .into();
                                cx.notify();
                                return;
                            }
                            v.fields.desktop
                                .update(cx, |field, cx| field.set_value("", window, cx));
                            v.start(Job::Work(A::ResumeDesktop(
                                resume_id.clone(),
                                adapter,
                                (!answer.is_empty()).then_some(answer),
                            )));
                            cx.notify();
                        })),
                    );
            }
            body = body.child(resume);
        }
        let interactive_session = is_interactive_target(&session["target"]);
        let running = interactive_session
            && self.computer.auto_session.as_deref() == Some(id);
        let live = self
            .computer
            .live_thought
            .as_ref()
            .filter(|(live_session, _)| live_session == id)
            .map(|(_, thought)| thought.trim().to_owned());
        // While a browser task runs, this takes the place of the task form, so
        // the page above it stays put.
        let thinking = (running || live.is_some()).then(|| {
            section_card(cx)
                .child(section_title("Working on it"))
                .child(
                    div()
                        .text_size(px(type_scale::BODY))
                        .text_color(cx.theme().secondary_foreground)
                        .child(match &live {
                            Some(thought) if !thought.is_empty() => thought.clone(),
                            _ => "Looking at the page…".to_owned(),
                        }),
                )
        });
        let pending = &data["pending"];
        let proposal = &data["proposal"];
        if !pending.is_null() {
            let location_verified = approval_location_verified(pending);
            let on_a_page = data["url"]
                .as_str()
                .or_else(|| session["url"].as_str())
                .is_some_and(|url| !url.is_empty() && url != "about:blank");
            let deny = A::Review(id.to_owned(), pending.clone(), false);
            let approve = A::Review(id.to_owned(), pending.clone(), true);
            let approve_button = approve.clone();
            body = body.child(
                card(cx, radius::CARD)
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .bg(cx.theme().warning.opacity(0.08))
                    .border_color(cx.theme().warning.opacity(0.42))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                Icon::new(Glyph::TriangleAlert)
                                    .small()
                                    .text_color(cx.theme().warning),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Approval needed"),
                            ),
                    )
                    .when(!location_verified, |d| {
                        d.child(
                            crate::ember::notice_kind(
                                "This legacy approval has no verified execution location. Approving is disabled so the action cannot run against an unverified host; deny it, then start a new task.",
                                crate::ember::NoticeKind::Error,
                                cx,
                            )
                            .mx_0(),
                        )
                    })
                    .child(format_computer_action(proposal, cx))
                    .child(
                        toolbar()
                            .flex_wrap()
                            .child(
                                control("deny", "Deny", false, cx)
                                    .danger()
                                    .disabled(self.desktop_busy())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if v.desktop_busy() {
                                            return;
                                        }
                                        v.start(Job::Work(deny.clone()));
                                        cx.notify();
                                    })),
                            )
                            .when(location_verified, |t| {
                                t.child(
                                    control("approve", "Approve once", true, cx)
                                        .disabled(self.desktop_busy())
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if v.desktop_busy() {
                                                return;
                                            }
                                            v.start(Job::Work(approve_button.clone()));
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when_some(latest_reasoning(steps), |d, why| {
                        d.child(caption(why, cx))
                    })
                    .when(location_verified, |d| {
                        d.child(execution_location(
                            &pending["execution_location"],
                            self.host_name(),
                            cx,
                        ))
                    })
                    .when_some(
                        self.preview
                            .as_ref()
                            .filter(|(key, _)| !split && key == id && on_a_page),
                        |d, (_, image)| {
                            let viewport = if data["viewport"].is_object() {
                                &data["viewport"]
                            } else {
                                &session["viewport"]
                            };
                            d.child(marked_preview(image.clone(), viewport, proposal, cx)).when(
                                marks_a_point(proposal),
                                |d| d.child(caption("The dot shows where it will click.", cx)),
                            )
                        },
                    ),
            );
        } else {
            if let Some(question) = pending_user_question(&data["steps"]) {
                body = body.child(
                    section_card(cx)
                        .bg(cx.theme().warning.opacity(0.08))
                        .child(section_title("Information needed"))
                        .child(caption(question, cx)),
                );
            }
            if interactive_session && mode.is_some() {
                // Once there is an answer, the next task goes right under it.
                let finished = finished_answer(steps).is_some() || stopped_note(steps).is_some();
                if !split && !finished {
                    body = body.child(self.browser_viewport(id, false, cx));
                }
                if let Some(thinking) = thinking {
                    body = body.child(thinking);
                }
                let mut next = section_card(cx).child(section_title(if proposal.is_null() {
                    "Next task"
                } else {
                    "Proposed step"
                }));
                if !proposal.is_null() {
                    next = next
                        .child(format_computer_action(proposal, cx))
                        .child(task(
                            "submit",
                            "Run this step",
                            A::Submit(id.to_owned(), proposal.clone()),
                            cx,
                        ));
                }
                let session_id = id.to_owned();
                body = body.when(!running, |body| body.child(
                    next.child(form(
                            &self.fields.browser,
                            "Start task",
                            move |_, goal, _| A::BrowserTask(session_id.clone(), goal),
                            cx,
                        ))
                        .child(
                            toolbar()
                                .when(finished_answer(steps).is_none(), |t| {
                                    t.child(task(
                                        "suggest",
                                        "Suggest next step",
                                        A::Suggest(id.to_owned(), self.computer.adapter),
                                        cx,
                                    ))
                                })
                                .child(
                                    crate::ember::toggle("steps-computer-auto")
                                        .label("Run automatically")
                                        .checked(self.computer.auto_loop)
                                        .on_change(cx.listener(|v, on, _, cx| {
                                            v.computer.set_auto_loop(*on);
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(self.adapter_selector(cx)),
                ));
                if !split && finished {
                    body = body.child(self.browser_viewport(id, false, cx));
                }
            } else if let Some(thinking) = thinking {
                body = body.child(thinking);
            }
        }
        {
            let mem_session = id.to_owned();
            let mut mem_card = section_card(cx)
                .child(
                    toolbar()
                        .justify_between()
                        .child(section_title("Notes"))
                        .when(!memories.is_empty(), |t| {
                            t.child(
                                task(
                                    "clear-computer-memories",
                                    "Clear notes",
                                    A::ClearComputerMemories(id.to_owned()),
                                    cx,
                                )
                                .ghost()
                                .disabled(self.busy),
                            )
                        }),
                )
                .child(caption(
                    "Facts saved for this session across steps.",
                    cx,
                ));
            for (i, memory) in memories.iter().enumerate() {
                mem_card = mem_card.child(
                    row()
                        .items_start()
                        .gap_2()
                        .child(caption("•", cx))
                        .child(
                            crate::ember::clamped_text(
                                ("computer-memory", i),
                                text(memory),
                                3,
                                cx,
                            )
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .text_color(cx.theme().secondary_foreground),
                        ),
                );
            }
            mem_card = mem_card.child(form(
                &self.computer.memory_input,
                "Save note",
                move |_, fact, _| A::SaveComputerMemory(mem_session.clone(), fact),
                cx,
            ));
            body = body.child(mem_card);
        }
        if let Some(mode) = mode {
            body = body.child(section_card(cx)
                .child(self.permission_picker(mode, session["target"] == "desktop", cx)));
        }
        body.child(self.history_card(&data["steps"], cx))
    }

    fn history_card(&self, steps: &Value, cx: &Context<Self>) -> Div {
        let all_steps = entries(steps);
        let mut history = section_card(cx).child(section_title("Steps"));
        let mut carried: Option<(String, String)> = None;
        for (index, step) in all_steps.iter().enumerate() {
            let key = |step: &Value| {
                if text(&step["id"]).is_empty() {
                    format!("step-{index}")
                } else {
                    text(&step["id"])
                }
            };
            let status = text(&step["result"]["status"]);
            // The outcome of an answered request is its own entry.
            let answered = status == "needs_approval"
                && all_steps[index + 1..].iter().any(|later| {
                    step["result"]["approval_id"].is_string()
                        && later["result"]["approval_id"] == step["result"]["approval_id"]
                });
            if answered {
                continue;
            }
            let content = text(&step["content"]);
            let has_action = step["action"].is_object();
            let own_thought = text(&step["thought"]).trim().to_owned();
            // Reasoning is stored just before the action it led to; show them
            // together.
            if !has_action
                && content.trim().is_empty()
                && !own_thought.is_empty()
                && all_steps[index + 1..]
                    .first()
                    .map_or(!self.panel["pending"].is_null(), |next| next["action"].is_object())
            {
                carried = Some((key(step), own_thought));
                continue;
            }
            let (thought_key, thought) = if own_thought.is_empty() {
                carried.take().unwrap_or_default()
            } else {
                (key(step), own_thought)
            };
            let (label, tone) = match status.as_str() {
                "needs_approval" => ("Waiting for approval", crate::ember::Tone::Warning),
                "waiting_for_user" => ("Waiting for you", crate::ember::Tone::Warning),
                "refused" | "denied" => ("Not allowed", crate::ember::Tone::from_status("denied")),
                "" | "ok" | "finished" => ("", crate::ember::Tone::from_status("ok")),
                other => (
                    if other == "error" { "Failed" } else { other },
                    crate::ember::Tone::from_status(other),
                ),
            };
            let result_message = text(&step["result"]["message"]);
            let explain = !label.is_empty() && status != "needs_approval" && !result_message.is_empty();
            let thought_open = self.computer.show_thoughts.contains(&thought_key);
            let toggle_key = thought_key.clone();
            let mut step_card = card(cx, radius::GROUP)
                .flex()
                .flex_col()
                .gap(px(space::SM))
                .p(px(space::MD))
                .child(
                    toolbar()
                        .justify_between()
                        .child(if has_action {
                            format_computer_action(&step["action"], cx).flex_1().min_w_0()
                        } else {
                            caption(if step["role"] == "user" { "You" } else { "Model" }, cx).flex_1()
                        })
                        .when(!label.is_empty(), |d| {
                            d.child(crate::ember::badge(label.to_owned(), tone, cx))
                        })
                        .when(!thought.is_empty(), |d| {
                            d.child(
                                control(
                                    ("thought-toggle", index),
                                    if thought_open { "Hide reasoning" } else { "Show reasoning" },
                                    false,
                                    cx,
                                )
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if !v.computer.show_thoughts.remove(&toggle_key) {
                                        v.computer.show_thoughts.insert(toggle_key.clone());
                                    }
                                    cx.notify();
                                })),
                            )
                        }),
                );
            if !has_action && !content.is_empty() {
                step_card = step_card.child(crate::domains::chat::rich_text::markdown(
                    ("computer-step-content", index),
                    &content,
                ));
            }
            if has_action && explain {
                step_card = step_card.child(caption(result_message, cx));
            }
            if thought_open && !thought.is_empty() {
                step_card = step_card
                    .child(
                        div()
                            .pl_2()
                            .border_l_2()
                            .border_color(cx.theme().border)
                            .child(selectable_text(
                                format!("computer-thought-{thought_key}"),
                                thought.clone(),
                            )),
                    )
                    .when(has_action, |d| {
                        d.child(toolbar().child(crate::ember::copy_button(
                            ("copy-step-action", index),
                            format!("step-action-{index}"),
                            "Copy action JSON",
                            step["action"].to_string(),
                            self.copy_feedback_is_copied(&format!("step-action-{index}")),
                            cx,
                        )))
                    });
            }
            history = history.child(step_card);
        }
        history.when(all_steps.is_empty(), |d| {
            d.child(caption("No recorded steps yet.", cx))
        })
    }

    fn browser_viewport(&self, id: &str, split: bool, cx: &Context<Self>) -> Div {
        let pending = !self.panel["pending"].is_null();
        let session_target = self.panel["session"]["target"]
            .as_str()
            .unwrap_or("browser")
            .to_owned();
        let is_browser = session_target == "browser";
        let (viewport_title, viewport_icon) = target_label(&self.panel["session"]["target"]);
        let refresh = A::RefreshPreview(id.to_owned(), self.browser_proposal());
        let current = self.panel["url"]
            .as_str()
            .or_else(|| self.panel["session"]["url"].as_str())
            .unwrap_or("");
        let nav_id = id.to_owned();
        let nav_target = session_target.clone();
        let fullscreen_id = id.to_owned();
        let mut viewport = card(cx, radius::CARD)
            .flex()
            .flex_col()
            .gap(px(space::SM))
            .p(px(space::MD))
            .child(
                toolbar()
                    .justify_between()
                    .child(section_title(viewport_title))
                    .child(control("computer-fullscreen", if split { "Exit fullscreen" } else { "Fullscreen" }, split, cx)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if v.computer.fullscreen.is_some() {
                                v.exit_computer_fullscreen(w);
                            } else {
                                let owned = !w.is_fullscreen();
                                if owned {
                                    w.toggle_fullscreen();
                                }
                                v.computer.fullscreen = Some((fullscreen_id.clone(), owned));
                            }
                            cx.notify();
                        })))
                    .child(
                        icon_button("refresh-preview", Glyph::RefreshCw, "Refresh preview")
                            .disabled(pending)
                            .on_click(cx.listener({
                                let refresh = refresh.clone();
                                move |v, _, _, cx| {
                                    v.sync_computer_stream(cx);
                                    v.start(Job::Work(refresh.clone()));
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when_some(self.computer.live.stream_error.clone(), |d, err| {
                d.child(ember::notice_kind(err, ember::NoticeKind::Warning, cx).mx_0())
            })
            .when(!pending, |d| {
                let button_label = match session_target.as_str() {
                    "browser" => "Navigate",
                    "isolated" => "Launch",
                    _ => "Open app / URL",
                };
                d.child(form(
                    &self.computer.address,
                    button_label,
                    move |_, value, _| {
                        let action = sidebar::build_address_action(&nav_target, &value)
                            .unwrap_or_else(|| json!({"type":"visit_url","url":value}));
                        A::DirectInput(nav_id.clone(), action)
                    },
                    cx,
                ))
            })
            .when(is_browser && !current.is_empty() && current != "about:blank", |d| {
                d.child(
                    toolbar()
                        .gap_2()
                        .min_w_0()
                        .child(
                            crate::ember::ellipsis(
                                "computer-current-url",
                                current.to_owned(),
                                cx,
                            )
                            .flex_1()
                            .text_size(px(type_scale::CAPTION))
                            .text_color(cx.theme().muted_foreground),
                        )
                        .child(crate::ember::copy_button(
                            "copy-browser-url",
                            format!("browser-url-{id}"),
                            "Copy URL",
                            current.to_owned(),
                            self.copy_feedback_is_copied(&format!("browser-url-{id}")),
                            cx,
                        )),
                )
            });
        let hide_blank = is_browser && current == "about:blank";
        if let Some((_, image)) = self
            .preview
            .as_ref()
            .filter(|(key, _)| key == id && !hide_blank)
        {
            let viewport_size = if self.panel["viewport"].is_object() {
                &self.panel["viewport"]
            } else {
                &self.panel["session"]["viewport"]
            };
            let image_width = viewport_size["width"].as_f64().unwrap_or(0.) as f32;
            let image_height = viewport_size["height"].as_f64().unwrap_or(0.) as f32;
            let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
            let prepaint_bounds = bounds.clone();
            let down_id = id.to_owned();
            let up_id = id.to_owned();
            let right_id = id.to_owned();
            let scroll_id = id.to_owned();
            let key_id = id.to_owned();
            let focus = self.computer.viewport_focus.clone();
            let down_focus = focus.clone();
            let up_focus = focus.clone();
            let right_focus = focus.clone();
            let scroll_focus = focus.clone();
            let key_focus = focus.clone();
            let coords = move |position: Point<Pixels>| {
                let bounds = bounds.get()?;
                let point = position - bounds.origin;
                browser::map_viewport_click(point.x.as_f32(), point.y.as_f32(),
                    bounds.size.width.as_f32(), bounds.size.height.as_f32(), image_width, image_height)
            };
            let up_coords = coords.clone();
            let right_coords = coords.clone();
            let scroll_coords = coords.clone();
            let interactive =
                !pending && !self.desktop_busy() && image_width > 0. && image_height > 0.;
            viewport = viewport.child(
                div()
                    .when(split, |d| d.relative().flex_1().min_h_0())
                    .overflow_hidden()
                    .rounded(px(radius::GROUP))
                    .track_focus(&focus)
                    .on_children_prepainted(move |children, _, _| {
                        prepaint_bounds.set(children.first().copied())
                    })
                    .child(if split {
                        contained_image(image.clone()).into_any_element()
                    } else {
                        let ratio = viewport_ratio(viewport_size);
                        let mut frame = div().relative().w_full();
                        if ratio < 0.8 {
                            frame = frame.h(px(540.));
                        } else {
                            frame = frame.aspect_ratio(ratio);
                        }
                        frame.child(contained_image(image.clone())).into_any_element()
                    })
                    .id("browser-preview")
                    .when(interactive, |d| {
                        d.cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, event: &MouseDownEvent, w, cx| {
                                    if let Some((x, y)) = coords(event.position) {
                                        down_focus.focus(w, cx);
                                        v.computer.drag_start = Some((down_id.clone(), x, y));
                                    }
                                }),
                            )
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |v, event: &MouseUpEvent, w, cx| {
                                    let start = v.computer.drag_start.take();
                                    if let Some((ex, ey)) = up_coords(event.position) {
                                        up_focus.focus(w, cx);
                                        let action = match start {
                                            Some((sid, sx, sy))
                                                if sid == up_id && (ex - sx).hypot(ey - sy) >= 12.0 =>
                                            {
                                                json!({
                                                    "type": "left_click_drag",
                                                    "start_x": sx,
                                                    "start_y": sy,
                                                    "end_x": ex,
                                                    "end_y": ey,
                                                })
                                            }
                                            _ => json!({"type":"left_click","x":ex,"y":ey}),
                                        };
                                        v.start(Job::Work(A::DirectInput(up_id.clone(), action)));
                                        cx.notify();
                                    }
                                }),
                            )
                            .on_mouse_up(MouseButton::Right, cx.listener(move |v, event: &MouseUpEvent, w, cx| {
                                if let Some((x, y)) = right_coords(event.position) {
                                    right_focus.focus(w, cx);
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    v.start(Job::Work(A::DirectInput(
                                        right_id.clone(),
                                        json!({"type":"right_click","x":x,"y":y}),
                                    )));
                                    cx.notify();
                                }
                            }))
                            .on_scroll(cx.listener(move |v, event: &ScrollEvent, w, cx| {
                                if let Some((x, y)) = scroll_coords(event.position) {
                                    scroll_focus.focus(w, cx);
                                    cx.stop_propagation();
                                    let now = Instant::now();
                                    if v.computer.last_scroll.as_ref().is_some_and(|(id, last)| id == &scroll_id && now.duration_since(*last) < Duration::from_millis(150)) {
                                        return;
                                    }
                                    v.computer.last_scroll = Some((scroll_id.clone(), now));
                                    let delta = event.delta.pixel_delta(px(40.));
                                    v.start(Job::Work(A::DirectInput(
                                        scroll_id.clone(),
                                        json!({"type":"scroll","x":x,"y":y,
                                            "delta_x":-delta.x.as_f32(),"delta_y":-delta.y.as_f32()}),
                                    )));
                                    cx.notify();
                                }
                            }))
                            .on_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                                let keystroke = &event.keystroke;
                                if keystroke.key.eq_ignore_ascii_case("escape")
                                    && v.computer.fullscreen.is_some()
                                {
                                    return;
                                }
                                let Some(action) = browser::viewport_key_action(
                                    &keystroke.key,
                                    keystroke.key_char.as_deref(),
                                    keystroke.modifiers,
                                ) else {
                                    return;
                                };
                                key_focus.focus(w, cx);
                                w.prevent_default();
                                cx.stop_propagation();
                                v.start(Job::Work(A::DirectInput(key_id.clone(), action)));
                                cx.notify();
                            }))
                    }),
            );
        } else {
            viewport = viewport.child(
                column()
                    .items_center()
                    .justify_center()
                    .when(!split, |d| d.h(px(155.)))
                    .when(split, |d| d.flex_1().min_h_0().overflow_hidden())
                    .gap(px(space::SM))
                    .rounded(px(radius::GROUP))
                    .bg(cx.theme().muted)
                    .child(Icon::new(viewport_icon).text_color(cx.theme().primary))
                    .child(section_title(format!(
                        "{viewport_title} on {}",
                        self.host_name()
                    )))
                    .child(caption(
                        if is_browser && self.panel["setup"]["browser"]["available"] == false {
                            "Install Chromium or Google Chrome, then capture a preview or navigate to an HTTPS address."
                        } else if is_browser {
                            "Enter an address, or capture a preview of the current page."
                        } else {
                            "Capture a preview to view and interact with the live screen."
                        },
                        cx,
                    ))
                    .when(is_browser && self.panel["setup"]["browser"]["available"] == false, |d| {
                        d.child(task(
                            "viewport-browser-setup",
                            "Open Computer Use setup",
                            A::Visit(Page::Preferences(crate::settings::Section::Computer)),
                            cx,
                        ))
                    }),
            );
        }
        if !pending
            && !self.desktop_busy()
            && !hide_blank
            && self.preview.as_ref().is_some_and(|(key, _)| key == id)
        {
            viewport = viewport.child(hint(
                format!("Click, drag, scroll, or type to drive {viewport_title}"),
                cx,
            ));
        }
        if !pending && self.desktop_busy() {
            viewport = viewport.child(
                row()
                    .gap_1()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Working…", cx)),
            );
        }
        if !pending {
            let previous = previous_url(&self.panel["steps"], current);
            let reload = is_https(current);
            let scroll = |delta_y| {
                A::DirectInput(
                    id.to_owned(),
                    json!({"type":"scroll","x":500.0,"y":500.0,"delta_x":0.0,"delta_y":delta_y}),
                )
            };
            let mut bar = toolbar();
            match session_target.as_str() {
                "browser" => {
                    bar = bar
                        .child(
                            task(
                                "browser-back",
                                "Back",
                                A::DirectInput(id.to_owned(), json!({"type":"history_back"})),
                                cx,
                            )
                            .disabled(previous.is_none() && !reload),
                        )
                        .child(
                            task(
                                "browser-reload",
                                "Reload",
                                A::DirectInput(
                                    id.to_owned(),
                                    json!({"type":"visit_url","url":current}),
                                ),
                                cx,
                            )
                            .disabled(!reload),
                        )
                        .child(task("scroll-up", "Scroll Up", scroll(-480.), cx))
                        .child(task("scroll-down", "Scroll Down", scroll(480.), cx));
                }
                "android" => {
                    bar = bar
                        .child(task(
                            "android-back",
                            "Back",
                            A::DirectInput(
                                id.to_owned(),
                                json!({"type":"keypress","keys":["Back"]}),
                            ),
                            cx,
                        ))
                        .child(task(
                            "android-home",
                            "Home",
                            A::DirectInput(
                                id.to_owned(),
                                json!({"type":"keypress","keys":["Home"]}),
                            ),
                            cx,
                        ))
                        .child(task(
                            "android-recents",
                            "Recents",
                            A::DirectInput(
                                id.to_owned(),
                                json!({"type":"keypress","keys":["Recents"]}),
                            ),
                            cx,
                        ));
                }
                "ios_simulator" => {
                    bar = bar
                        .child(task(
                            "ios-home",
                            "Home",
                            A::DirectInput(
                                id.to_owned(),
                                json!({"type":"keypress","keys":["Home"]}),
                            ),
                            cx,
                        ))
                        .child(task(
                            "ios-back",
                            "Back",
                            A::DirectInput(id.to_owned(), json!({"type":"history_back"})),
                            cx,
                        ));
                }
                _ => {
                    bar = bar
                        .child(task("scroll-up", "Scroll Up", scroll(-480.), cx))
                        .child(task("scroll-down", "Scroll Down", scroll(480.), cx));
                }
            }
            viewport = viewport.child(bar.child(task(
                "capture-preview",
                "Capture preview",
                refresh,
                cx,
            )));
        }
        viewport
    }
}

#[allow(dead_code)]
fn navigate(id: &str, url: &str) -> A {
    A::Submit(id.to_owned(), json!({"type":"visit_url","url":url}))
}

fn is_https(url: &str) -> bool {
    browser::parse(&json!({"type":"visit_url","url":url}).to_string()).is_ok()
}

fn previous_url<'a>(steps: &'a Value, current: &str) -> Option<&'a str> {
    let mut stack = Vec::new();
    for url in entries(steps)
        .iter()
        .filter(|step| step["result"]["status"] == "ok")
        .filter_map(|step| step["result"]["url"].as_str())
        .filter(|url| is_https(url))
    {
        match stack.as_slice() {
            [.., last] if *last == url => {}
            [.., previous, _] if *previous == url => {
                stack.pop();
            }
            _ => stack.push(url),
        }
    }
    let (last, earlier) = stack.split_last()?;
    if *last == current {
        earlier.last().copied()
    } else {
        Some(*last)
    }
}

pub(crate) fn format_computer_action(action: &Value, cx: &App) -> Div {
    let kind = action["type"]
        .as_str()
        .or_else(|| action["action"].as_str())
        .unwrap_or("action");
    let truncate = |value: &str, limit: usize| -> String {
        if value.chars().count() > limit {
            let text: String = value.chars().take(limit).collect();
            format!("{text}…")
        } else {
            value.to_owned()
        }
    };
    let summary = match kind {
        "left_click" => "Click".into(),
        "right_click" => "Right-click".into(),
        "double_click" => "Double-click".into(),
        "triple_click" => "Triple-click".into(),
        "mouse_move" => "Move the pointer".into(),
        "left_click_drag" => match (
            action["start_x"].as_f64()
                .or_else(|| action["start_coordinate"].as_array().and_then(|a| a.first()).and_then(Value::as_f64))
                .or_else(|| action["x"].as_f64()),
            action["start_y"].as_f64()
                .or_else(|| action["start_coordinate"].as_array().and_then(|a| a.get(1)).and_then(Value::as_f64))
                .or_else(|| action["y"].as_f64()),
            action["end_x"].as_f64()
                .or_else(|| action["coordinate"].as_array().and_then(|a| a.first()).and_then(Value::as_f64))
                .or_else(|| action["end_coordinate"].as_array().and_then(|a| a.first()).and_then(Value::as_f64)),
            action["end_y"].as_f64()
                .or_else(|| action["coordinate"].as_array().and_then(|a| a.get(1)).and_then(Value::as_f64))
                .or_else(|| action["end_coordinate"].as_array().and_then(|a| a.get(1)).and_then(Value::as_f64)),
        ) {
            (Some(sx), Some(sy), Some(ex), Some(ey)) => {
                format!("Drag ({sx:.0}, {sy:.0}) → ({ex:.0}, {ey:.0})")
            }
            _ => "Drag".into(),
        },
        "type" => format!("Type: {}", truncate(&text(&action["text"]), 120)),
        "keypress" => format!(
            "Press {}",
            action["keys"]
                .as_array()
                .map(|keys| {
                    keys.iter()
                        .filter_map(|key| {
                            key.as_str().map(str::to_owned).or_else(|| {
                                key.as_object().map(|fields| {
                                    fields
                                        .values()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join("+")
                                })
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(" + ")
                })
                .unwrap_or_default()
        ),
        "scroll" => {
            let (across, down) = (
                action["delta_x"].as_f64().unwrap_or(0.),
                action["delta_y"].as_f64().unwrap_or(0.),
            );
            if across.abs() > down.abs() {
                if across > 0. { "Scroll right" } else { "Scroll left" }
            } else if down < 0. {
                "Scroll up"
            } else {
                "Scroll down"
            }
            .into()
        }
        "visit_url" => format!("Open {}", truncate(&text(&action["url"]), 160)),
        "web_search" => format!("Search the web for {}", truncate(&text(&action["query"]), 120)),
        "history_back" => "Go back one page".into(),
        // In full, since this is what the person allows to run.
        "launch_app" => format!("Run {}", text(&action["command"])),
        "screenshot" => "Look at the page".into(),
        "wait" => format!(
            "Wait {:.1} s",
            action["milliseconds"]
                .as_u64()
                .or_else(|| action["duration"].as_u64())
                .unwrap_or(1000) as f64
                / 1000.
        ),
        "memorize" => {
            let fact = if action["fact"].is_string() {
                text(&action["fact"])
            } else {
                text(&action["content"])
            };
            format!("Remember: {}", truncate(&fact, 120))
        }
        "ask_user" => format!("Ask you: {}", truncate(&text(&action["question"]), 120)),
        "terminate" => match action["response"].as_str() {
            Some(response) if !response.is_empty() => {
                format!("Finish: {}", truncate(response, 160))
            }
            _ => "Finish".into(),
        },
        other => other.replace('_', " "),
    };
    let detail = if action["thought"].as_str().is_some_and(|t| !t.is_empty()) {
        truncate(&text(&action["thought"]), 500)
    } else if action["reason"].as_str().is_some_and(|r| !r.is_empty()) {
        truncate(&text(&action["reason"]), 500)
    } else {
        String::new()
    };
    column()
        .gap(px(space::XS))
        .child(
            div()
                .text_size(px(type_scale::BODY))
                .font_weight(FontWeight::MEDIUM)
                .child(summary),
        )
        .when(!detail.is_empty(), |d| d.child(hint(detail, cx)))
}

#[cfg(test)]
mod tests {
    use super::{
        approval_location_verified, browser_task_steps_used,
        desktop_permissions_ready, desktop_resume_blocker, desktop_start_blocker,
        has_missing_os_permissions, pending_desktop_approval, pending_user_question, previous_url,
    };
    use brazier_protocol::computer_types::ComputerPermissionMode as Mode;
    use serde_json::json;

    #[test]
    fn pending_question_restores_until_a_new_user_answer() {
        let waiting = json!([
            {"role":"user","content":"Do it"},
            {"role":"tool","action":{"type":"left_click","x":1,"y":2},"result":{"status":"ok"}},
            {"role":"tool","action":{"type":"ask_user","question":"Which plan?"},"result":{"status":"waiting_for_user","message":"Which plan?"}}
        ]);
        assert_eq!(
            pending_user_question(&waiting).as_deref(),
            Some("Which plan?")
        );
        let answered = json!([
            {"role":"user","content":"Do it"},
            {"role":"tool","action":{"type":"ask_user","question":"Which plan?"},"result":{"status":"waiting_for_user","message":"Which plan?"}},
            {"role":"user","content":"The pro plan"}
        ]);
        assert_eq!(pending_user_question(&answered), None);
        let only_action = json!([
            {"role":"tool","action":{"type":"ask_user","question":"Creds?"},"result":{"status":"waiting_for_user"}}
        ]);
        assert_eq!(pending_user_question(&only_action).as_deref(), Some("Creds?"));
    }

    #[test]
    fn desktop_permissions_and_remote_restrictions_gate_start() {
        let ready = json!({"screen_capture":"granted","input_injection":"granted"});
        assert!(desktop_permissions_ready(&ready));
        assert!(!has_missing_os_permissions(&ready));
        let missing = json!({"screen_capture":"denied","input_injection":"granted"});
        assert!(!desktop_permissions_ready(&missing));
        assert!(has_missing_os_permissions(&missing));
        assert!(desktop_start_blocker(false, &ready, true, Mode::Ask).is_some());
        assert!(desktop_start_blocker(true, &missing, true, Mode::Ask).is_some());
        assert!(desktop_start_blocker(true, &ready, true, Mode::BrowserOnly).is_some());
        assert!(desktop_start_blocker(true, &ready, true, Mode::Ask).is_none());
        assert!(desktop_start_blocker(true, &ready, true, Mode::AllowAll).is_none());
        assert!(desktop_start_blocker(true, &ready, false, Mode::Ask).is_none());
    }

    #[test]
    fn a_finished_task_shows_its_answer_until_the_next_one_starts() {
        let mut steps = vec![
            json!({"role":"user","content":"Find the price"}),
            json!({"role":"assistant","content":"","thought":"It is in the footer."}),
        ];
        assert_eq!(super::finished_answer(&steps), None);
        assert_eq!(super::latest_reasoning(&steps).as_deref(), Some("It is in the footer."));
        steps.push(json!({
            "role":"tool","action":{"type":"terminate","response":"£5"},"result":{"status":"finished"}
        }));
        assert_eq!(super::finished_answer(&steps).as_deref(), Some("£5"));
        steps.push(json!({"role":"user","content":"And the title?"}));
        assert_eq!(super::finished_answer(&steps), None);
        assert_eq!(super::latest_reasoning(&steps), None);
    }

    #[test]
    fn a_denied_or_failed_step_says_why_the_task_stopped() {
        let step = |status: &str| {
            vec![json!({"role":"tool","action":{"type":"visit_url"},
                "result":{"status":status,"message":"No such page."}})]
        };
        assert!(super::stopped_note(&step("refused")).unwrap().contains("not allowed"));
        assert!(super::stopped_note(&step("error")).unwrap().contains("No such page."));
        assert_eq!(super::stopped_note(&step("ok")), None);
        assert_eq!(super::stopped_note(&[]), None);
    }

    #[test]
    fn permission_labels_cover_all_modes() {
        for mode in [
            Mode::Ask,
            Mode::BrowserOnly,
            Mode::SkipPermissions,
            Mode::AllowAll,
        ] {
            let (label, detail) = super::permission_labels(mode);
            assert!(!label.is_empty() && !detail.is_empty());
        }
        assert!(crate::workspace::browser::mode_is_elevated(Mode::AllowAll));
        assert!(!crate::workspace::browser::mode_is_elevated(Mode::Ask));
    }

    #[test]
    fn desktop_resume_requires_ready_permissions_mode_and_stopped_session() {
        let ready = json!({"screen_capture":"granted","input_injection":"granted"});
        let missing = json!({"screen_capture":"denied","input_injection":"granted"});
        assert!(desktop_resume_blocker(true, &ready, false, Some(Mode::Ask), "vision").is_none());
        for mode in [Mode::SkipPermissions, Mode::AllowAll] {
            assert!(
                desktop_resume_blocker(true, &ready, false, Some(mode), "vision").is_none(),
                "{mode:?}"
            );
        }
        assert!(desktop_resume_blocker(true, &ready, true, Some(Mode::Ask), "vision").is_some());
        assert!(desktop_resume_blocker(false, &ready, false, Some(Mode::Ask), "vision").is_some());
        assert!(desktop_resume_blocker(true, &missing, false, Some(Mode::Ask), "vision").is_some());
        assert!(
            desktop_resume_blocker(true, &ready, false, Some(Mode::BrowserOnly), "vision")
                .unwrap()
                .contains("Browser only")
        );
        assert!(desktop_resume_blocker(true, &ready, false, None, "vision").is_some());
        assert!(desktop_resume_blocker(true, &ready, false, Some(Mode::Ask), "  ").is_some());
    }

    #[test]
    fn pending_desktop_approval_only_applies_to_the_latest_step() {
        let pending = json!([
            {"role":"user","content":"Do it"},
            {"role":"tool","action":{"type":"left_click","x":1,"y":2},"result":{"status":"needs_approval","message":"Approval required"}}
        ]);
        assert_eq!(
            pending_desktop_approval(&pending).as_deref(),
            Some("Approval required")
        );
        let resolved = json!([
            {"role":"user","content":"Do it"},
            {"role":"tool","action":{"type":"left_click","x":1,"y":2},"result":{"status":"needs_approval"}},
            {"role":"tool","action":{"type":"left_click","x":1,"y":2},"result":{"status":"ok"}}
        ]);
        assert!(pending_desktop_approval(&resolved).is_none());
        assert!(pending_desktop_approval(&json!([])).is_none());
    }

    #[test]
    fn browser_step_budget_counts_actions_per_user_task_and_resets_on_follow_up() {
        let mut steps = vec![json!({"role":"user","content":"Open the page"})];
        steps.push(json!({"role":"assistant","content":"","thought":"Plan the click"}));
        for index in 0..24 {
            steps.push(json!({
                "role":"tool",
                "action":{"type":"left_click","x":index,"y":index},
                "result":{"status":"ok"}
            }));
        }
        assert_eq!(browser_task_steps_used(&steps), 24);
        steps.push(json!({
            "role":"tool","action":{"type":"left_click"},"result":{"status":"needs_approval"}
        }));
        assert_eq!(browser_task_steps_used(&steps), 24, "asking is not a step of its own");
        steps.push(json!({
            "role":"user_input","action":{"type":"left_click","x":10,"y":20},"result":{"status":"ok"}
        }));
        assert_eq!(
            browser_task_steps_used(&steps),
            24,
            "direct manual viewport input does not consume model step budget"
        );
        steps.push(json!({"role":"user","content":"Now check the footer"}));
        assert_eq!(browser_task_steps_used(&steps), 0);
        steps.push(json!({"role":"tool","action":{"type":"scroll"},"result":{"status":"ok"}}));
        assert_eq!(browser_task_steps_used(&steps), 1);
    }

    #[test]
    fn legacy_approvals_without_execution_location_are_not_verified() {
        assert!(approval_location_verified(&json!({
            "execution_location":{"kind":"daemon","daemon_display_name":"Host"}
        })));
        assert!(!approval_location_verified(&json!({
            "execution_location":{"kind":"daemon"},
            "legacy_missing_location":true
        })));
        assert!(!approval_location_verified(&json!({"execution_location":null})));
        assert!(!approval_location_verified(&json!({
            "execution_location":{"kind":"  "}
        })));
    }

    #[test]
    fn back_moves_through_recorded_pages_without_alternating() {
        let [a, b, c] = [
            "https://a.example",
            "https://b.example",
            "https://c.example",
        ];
        let mut steps = json!([]);
        assert_eq!(previous_url(&steps, a), None);
        for (url, expected) in [
            (a, None),
            (b, Some(a)),
            (c, Some(b)),
            (b, Some(a)),
            (a, None),
        ] {
            let entries = steps.as_array_mut().unwrap();
            entries.push(json!({"result":{"status":"ok","url":url}}));
            entries.push(json!({"result":{"status":"ok","url":url}}));
            entries.push(json!({"result":{"status":"refused","url":"https://denied.example"}}));
            entries.push(json!({"result":{"status":"ok","url":"http://insecure.example"}}));
            assert_eq!(previous_url(&steps, url), expected);
        }
    }
}
