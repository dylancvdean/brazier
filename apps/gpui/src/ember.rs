//! Shared workspace chrome.
use super::*;
use gpui_kit::component::FocusTrapElement;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::ButtonCustomVariant;
use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use std::rc::Rc;

use crate::follow_focus::Followed;
pub use crate::foundation::*;
pub use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};

pub mod type_scale {
    pub const CAPTION: f32 = 11.;
    pub const LABEL: f32 = 12.5;
    pub const BODY: f32 = 13.;
    pub const MESSAGE: f32 = 14.;
    pub const HEADING: f32 = 15.;
    pub const TITLE: f32 = 21.;
}

pub mod space {
    pub const HAIR: f32 = 2.;
    pub const COMPACT: f32 = 6.;
    pub const XS: f32 = 4.;
    pub const SM: f32 = 8.;
    pub const MD: f32 = 12.;
    pub const LG: f32 = 16.;
}

pub mod radius {
    pub const CONTROL: f32 = 7.;
    pub const GROUP: f32 = 9.;
    pub const CARD: f32 = 14.;
}

pub mod size {
    pub const COMPACT_HEIGHT: f32 = 25.;
    pub const CONTROL_HEIGHT: f32 = 28.;
    pub const ROW: f32 = 30.;
    pub const TOOLBAR: f32 = 48.;
    pub const HOST_ROW: f32 = 43.;
    pub const STATUS_DOT: f32 = 7.;
    pub const ICON_TARGET: f32 = 24.;
    pub const LIST_ROW: f32 = 32.;
    pub const HISTORY_ROW: f32 = 46.;
}

/// Width breakpoints used by the shell. Compact hides optional toolbar text,
/// narrow turns the sidebar into an overlay so the workspace keeps its width.
pub mod breakpoint {
    pub const COMPACT: f32 = 860.;
    pub const MIN_WORKSPACE: f32 = 560.;
    pub const SHORT: f32 = 600.;
}

pub const CONTROL_HEIGHT: f32 = size::CONTROL_HEIGHT;

pub mod motion {
    use super::*;
    use std::time::Duration;

    pub const CHROME_ENTER: Duration = Duration::from_millis(180);

    pub fn reveal(id: &'static str, surface: Div, cx: &App) -> AnyElement {
        if cx.reduce_motion() {
            surface.into_any_element()
        } else {
            surface
                .with_animation(id, Animation::new(CHROME_ENTER), |d, progress| {
                    d.opacity(progress)
                })
                .into_any_element()
        }
    }
}

pub fn backdrop(cx: &App) -> AnyElement {
    let tint = cx
        .theme()
        .primary
        .opacity(if cx.theme().is_dark() { 0.055 } else { 0.035 });
    motion::reveal(
        "workspace-backdrop",
        div().absolute().inset_0().bg(linear_gradient(
            155.,
            linear_color_stop(tint, 0.),
            linear_color_stop(transparent_black(), 0.42),
        )),
        cx,
    )
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Palette<'a> {
    pub overlay: &'a str,
    bg: &'a str,
    panel: &'a str,
    raised: &'a str,
    line: &'a str,
    muted: &'a str,
    soft: &'a str,
    text: &'a str,
    pub accent: &'a str,
    pub accent_soft: &'a str,
    pub on_accent: &'a str,
    danger: &'a str,
}

#[derive(serde::Deserialize)]
pub(crate) struct Palettes<'a> {
    #[serde(borrow)]
    pub dark: Palette<'a>,
    #[serde(borrow)]
    pub light: Palette<'a>,
}

pub(crate) static PALETTES: std::sync::LazyLock<Palettes<'static>> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../packages/theme/palette.json"))
            .expect("shared theme")
    });

pub(crate) fn hex(value: &str) -> u32 {
    u32::from_str_radix(value.strip_prefix('#').expect("CSS color"), 16).expect("hex color")
}

pub fn sync(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    let (accent, light, ink, fill) =
        settings::appearance::colors(&settings::appearance::load()["accent"]);
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let p = if dark {
            &PALETTES.dark
        } else {
            &PALETTES.light
        };
        let color = |night, day| rgb(if dark { night } else { day }).into();
        theme.background = rgb(hex(p.bg)).into();
        theme.sidebar = color(0x060606, 0xf6f6f7);
        theme.group_box = rgb(hex(p.panel)).into();
        theme.muted = rgb(hex(p.raised)).into();
        theme.secondary = color(0x19191c, 0xe6e6e9);
        theme.border = rgb(hex(p.line)).into();
        theme.input = color(0x2a2a2e, 0xd4d4d8);
        theme.foreground = rgb(hex(p.text)).into();
        theme.secondary_foreground = rgb(hex(p.soft)).into();
        theme.muted_foreground = rgb(hex(p.muted)).into();
        theme.primary = color(accent, light);
        theme.primary_foreground = color(ink, hex(PALETTES.light.on_accent));
        theme.primary_hover = theme.primary.opacity(0.9);
        theme.primary_active = theme.primary.opacity(0.8);
        theme.accent = if dark {
            rgb(fill).into()
        } else {
            // Apply the shared light tint opacity to the selected accent.
            let alpha = hex(p.accent_soft) & 0xff;
            theme.primary.opacity(alpha as f32 / 255.)
        };
        theme.accent_foreground = theme.foreground;
        theme.ring = theme.primary.opacity(0.8);
        theme.caret = theme.primary;
        // Quiet surfaces with a hairline border, matching the composer and sidebar host row.
        theme.button = color(0x0f0f11, 0xffffff);
        theme.button_hover = color(0x1f1f24, 0xe4e4e8);
        theme.button_active = color(0x29292f, 0xd8d8de);
        theme.button_foreground = theme.secondary_foreground;
        theme.button_primary = theme.primary;
        theme.button_primary_hover = theme.primary_hover;
        theme.button_primary_active = theme.primary_active;
        theme.button_primary_foreground = theme.primary_foreground;
        theme.button_secondary = theme.button;
        theme.button_secondary_foreground = theme.button_foreground;
        theme.button_secondary_hover = theme.button_hover;
        theme.button_secondary_active = theme.button_active;
        // Destructive actions use a red tint (like the accent tint) rather than a solid block.
        let danger: Hsla = color(0xf28480, 0xa62934);
        theme.button_danger = danger.opacity(0.14);
        theme.button_danger_foreground = danger;
        theme.button_danger_hover = danger.opacity(0.24);
        theme.button_danger_active = danger.opacity(0.32);
        theme.success = color(0x62c879, 0x1f7a3d);
        theme.success_foreground = color(0x092414, 0xffffff);
        theme.warning = color(0xd7b25c, 0x966400);
        theme.warning_foreground = color(0x261b05, 0xffffff);
        theme.danger = rgb(hex(p.danger)).into();
        theme.danger_foreground = color(0x280908, 0xffffff);
        theme.info = color(0x60a5fa, 0x1d64c4);
        theme.info_foreground = color(0x081a33, 0xffffff);
        theme.link = theme.primary;
        theme.link_hover = theme.primary_hover;
        theme.link_active = theme.primary_active;
        theme.overlay = gpui_kit::rgba(hex(p.overlay)).into();
        theme.group_box_foreground = theme.foreground;
        theme.popover = color(0x080809, 0xffffff);
        theme.popover_foreground = theme.foreground;
        theme.list_hover = theme.button_hover;
        theme.list_active = theme.accent;
        theme.list_active_border = theme.ring;
        theme.list_highlight_foreground = theme.primary;
        theme.selection = theme.primary.opacity(0.28);
        theme.switch = color(0x424248, 0xbcbcc4);
        theme.switch_thumb = color(0xededef, 0xffffff);
        theme.slider_bar = theme.primary;
        theme.slider_thumb = theme.switch_thumb;
        theme.skeleton = theme.muted;
        theme.drag_border = theme.ring;
        theme.scrollbar_thumb = theme.muted_foreground.opacity(0.45);
        theme.scrollbar_thumb_hover = theme.muted_foreground;
        theme.radius = px(radius::CONTROL);
        theme.radius_lg = px(radius::CARD);
        theme.shadow = false;
    });
}

pub fn field(state: &Entity<InputState>, cx: &App) -> Followed<Input> {
    // Same height as `control`, so a field and its button line up in a row.
    // `Input` has its own `h`, which only applies to multi-line text.
    let input = Followed::new(("field", state.entity_id()), Input::new(state));
    Styled::h(input, px(CONTROL_HEIGHT))
        .bg(cx.theme().group_box)
        .px(px(space::MD))
        .rounded(px(radius::CONTROL))
        .text_size(px(type_scale::BODY))
}

pub fn text_area(state: &Entity<TextareaState>, cx: &App) -> Followed<Textarea> {
    Followed::new(("text-area", state.entity_id()), Textarea::new(state))
        // The component insets multi-line text itself; more padding here would
        // push it past the text of single-line fields.
        .bg(cx.theme().group_box)
        .rounded(px(radius::CONTROL))
        .text_size(px(type_scale::BODY))
        .line_height(relative(1.5))
}

pub fn spinner(cx: &App) -> Spinner {
    Spinner::new().small().color(cx.theme().muted_foreground)
}

pub fn toggle(id: impl Into<ElementId>) -> Followed<Switch> {
    let id = id.into();
    Followed::new(id.clone(), Switch::new(id))
        .small()
        .text_size(px(type_scale::BODY))
}

pub fn slider(state: &Entity<SliderState>) -> Followed<Slider> {
    Followed::new(("slider", state.entity_id()), Slider::new(state)).rounded(px(radius::CONTROL))
}

pub fn button(id: impl Into<ElementId>) -> Button {
    // The default variant draws a hairline `input` border over the quiet
    // `button` surface, like the chat composer; ghost/primary/danger override it.
    Button::new(id)
        .h(px(CONTROL_HEIGHT))
        .px(px(space::MD))
        .rounded(px(radius::CONTROL))
        .child(crate::follow_focus::marker())
}

pub fn card(cx: &App, radius: f32) -> Div {
    div()
        .rounded(px(radius))
        .bg(cx.theme().group_box)
        .border_1()
        .border_color(cx.theme().border)
}

pub fn group(cx: &App) -> Div {
    row()
        .p(px(space::HAIR))
        .gap(px(space::HAIR))
        .rounded(px(radius::GROUP))
        .bg(cx.theme().muted)
}

pub fn segment(id: impl Into<ElementId>, label: &'static str, active: bool, cx: &App) -> Button {
    choice_button(id, label, active, cx).accessibility_label(label)
}

pub fn icon_button(id: impl Into<ElementId>, name: Glyph, hint: impl Into<SharedString>) -> Button {
    let hint: SharedString = hint.into();
    button(id)
        .ghost()
        .small()
        .size(px(size::CONTROL_HEIGHT.max(size::ICON_TARGET)))
        .px_0()
        .rounded(px(radius::CONTROL))
        .icon(name)
        .accessibility_label(hint.clone())
        .tooltip(hint)
        .cursor_pointer()
}

/// Shared accessible-role helpers for interactive `div`s. Prefer a real
/// `Button` for clickable controls; when a custom interactive row is needed,
/// give it an id, role and accessible label.
#[allow(dead_code)]
pub fn role_button(el: Stateful<Div>, label: impl Into<SharedString>) -> Stateful<Div> {
    el.role(Role::Button).aria_label(label)
}

/// Make an interactive element keyboard-focusable with a caller-owned handle.
#[allow(dead_code)]
pub fn focusable(el: Stateful<Div>, focus: &FocusHandle) -> Stateful<Div> {
    el.track_focus(focus).tab_index(0)
}

/// End-ellipsis with a hover tooltip and accessible full-text label.
/// GPUI tooltips are hover/long-press triggered; the `aria_label` carries the
/// complete value to keyboard focus and assistive technology as well.
pub fn ellipsis(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    _cx: &App,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    let tip = text.clone();
    div()
        .id(id)
        .min_w_0()
        .truncate()
        .aria_label(text.clone())
        .child(text)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Middle-ellipsis for paths, hashes and identifiers. Preserves both ends and
/// exposes the complete value in a tooltip and accessible label.
pub fn middle_ellipsis(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    _cx: &App,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    let tip = text.clone();
    div()
        .id(id)
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .aria_label(text.clone())
        .child(text)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Clamp text to a fixed number of lines while preserving the full value in a
/// tooltip and accessible label. Useful for notice/status summaries.
#[allow(dead_code)]
pub fn clamped_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    lines: usize,
    _cx: &App,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    let tip = text.clone();
    div()
        .id(id)
        .min_w_0()
        .line_clamp(lines.max(1))
        .aria_label(text.clone())
        .child(text)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Shared loading pattern: spinner plus skeleton rows that preserve the page
/// layout instead of flashing an empty pane.
pub fn loading(label: impl Into<SharedString>, cx: &App) -> Div {
    column()
        .gap(px(space::MD))
        .w_full()
        .child(
            row().gap(px(space::SM)).child(spinner(cx)).child(
                div()
                    .text_size(px(type_scale::BODY))
                    .text_color(cx.theme().secondary_foreground)
                    .child(label.into()),
            ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::SM))
                .w_full()
                .child(Skeleton::new().h(px(13.)).w(relative(0.72)))
                .child(Skeleton::new().h(px(13.)).w(relative(0.9)))
                .child(Skeleton::new().h(px(13.)).w(relative(0.58))),
        )
}

/// Copy feedback button. `key` identifies the copy action in
/// [`Desktop::copy_feedback`] so multiple copy buttons can show "Copied" at
/// the same time. `copied` should be
/// `cx.read(...)`/`Desktop::copy_feedback` state checked with the same key.
pub fn copy_button(
    id: impl Into<ElementId>,
    key: impl Into<String>,
    label: impl Into<SharedString>,
    value: String,
    copied: bool,
    cx: &Context<Desktop>,
) -> Button {
    let key: String = key.into();
    let label: SharedString = label.into();
    let shown: SharedString = if copied {
        "Copied".into()
    } else {
        label.clone()
    };
    control(id, shown, false, cx)
        .icon(if copied { Glyph::Check } else { Glyph::Copy })
        .accessibility_label(if copied { "Copied".into() } else { label })
        .on_click(cx.listener(move |view, _, _, cx| {
            view.copy_to_clipboard(key.clone(), value.clone(), cx);
        }))
}

/// Entity-backed copy control for render contexts that only have `&mut App`
/// (for example Markdown code-block actions) rather than the desktop view.
pub struct CopyControl {
    id: ElementId,
    label: SharedString,
    value: String,
    copied: bool,
    token: u64,
    focus: FocusHandle,
}

impl CopyControl {
    pub fn new(
        id: ElementId,
        label: impl Into<SharedString>,
        value: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id,
            label: label.into(),
            value: value.into(),
            copied: false,
            token: 0,
            focus: cx.focus_handle(),
        }
    }

    pub fn update_value(&mut self, label: impl Into<SharedString>, value: impl Into<String>) {
        self.label = label.into();
        self.value = value.into();
    }

    #[allow(dead_code)]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
}

impl Render for CopyControl {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label: SharedString = if self.copied {
            "Copied".into()
        } else {
            self.label.clone()
        };
        control(self.id.clone(), label.clone(), false, cx)
            .ghost()
            .track_focus(&self.focus)
            .icon(if self.copied {
                Glyph::Check
            } else {
                Glyph::Copy
            })
            .accessibility_label(label)
            .on_click(cx.listener(|this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(this.value.clone()));
                this.copied = true;
                this.token = this.token.wrapping_add(1);
                let token = this.token;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(CopyFeedback::DURATION).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.token == token {
                            this.copied = false;
                            cx.notify();
                        }
                    });
                })
                .detach();
                cx.notify();
            }))
    }
}

/// Focus handles for a reusable confirmation dialog. Call [`Self::open`]
/// before rendering the dialog and [`Self::close`] from the cancel/confirm
/// callback so focus returns to the control that opened it.
#[derive(Clone)]
pub struct ConfirmFocus {
    pub dialog: FocusHandle,
    pub cancel: FocusHandle,
    pub confirm: FocusHandle,
    return_focus: Option<FocusHandle>,
}

impl ConfirmFocus {
    pub fn new(cx: &mut App) -> Self {
        Self {
            dialog: cx.focus_handle(),
            cancel: cx.focus_handle(),
            confirm: cx.focus_handle(),
            return_focus: None,
        }
    }

    /// Record the previously focused control and focus Cancel for destructive
    /// confirmations (or the confirm action for non-destructive ones).
    pub fn open(&mut self, destructive: bool, window: &mut Window, cx: &mut App) {
        self.return_focus = window.focused(cx);
        self.focus_default(destructive, window, cx);
    }

    pub fn focus_default(&self, destructive: bool, window: &mut Window, cx: &mut App) {
        if destructive {
            self.cancel.focus(window, cx);
        } else {
            self.confirm.focus(window, cx);
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.return_focus.take() {
            focus.focus(window, cx);
        }
    }
}

/// Reusable confirmation/destructive-action modal.
///
/// Provides a modal backdrop, `AlertDialog` role and labels, focus trapping,
/// Escape cancel, Enter confirm for non-destructive dialogs, and focused
/// buttons with pressed/disabled states. For destructive dialogs default
/// focus goes to Cancel and Enter is not intercepted globally, so holding
/// Enter cannot confirm a destructive action; the user must explicitly reach
/// or click the confirm button.
#[allow(clippy::too_many_arguments)]
pub fn confirm_dialog(
    id: &'static str,
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    confirm_label: impl Into<SharedString>,
    destructive: bool,
    confirm_disabled: bool,
    focus: &ConfirmFocus,
    on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let title: SharedString = title.into();
    let message: SharedString = message.into();
    let confirm_label: SharedString = confirm_label.into();
    type DialogCallback = Rc<dyn Fn(&mut Window, &mut App)>;
    let cancel: DialogCallback = Rc::new(on_cancel);
    let confirm: DialogCallback = Rc::new(on_confirm);
    let cancel_click = cancel.clone();
    let cancel_key = cancel.clone();
    let confirm_key = confirm.clone();
    let cancel_backdrop = cancel.clone();

    let backdrop = div()
        .id(format!("{id}-backdrop"))
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .bg(cx.theme().overlay)
        .on_click(move |_, window, cx| cancel_backdrop(window, cx));

    let cancel_button = control(format!("{id}-cancel"), "Cancel", false, cx)
        .track_focus(&focus.cancel)
        .on_click(move |_, window, cx| cancel_click(window, cx));
    let confirm_button = control(format!("{id}-confirm"), confirm_label, true, cx)
        .track_focus(&focus.confirm)
        .when(destructive, |button| button.danger())
        .disabled(confirm_disabled)
        .on_click(move |_, window, cx| confirm(window, cx));

    let dialog = column()
        .id(format!("{id}-dialog"))
        .role(Role::AlertDialog)
        .aria_label(title.clone())
        .aria_description(message.clone())
        .track_focus(&focus.dialog)
        .focus_trap(format!("{id}-focus-trap"), &focus.dialog)
        .w(px(420.))
        .max_w(relative(0.92))
        .p(px(space::LG + space::XS))
        .gap(px(space::MD))
        .rounded(px(radius::CARD))
        .bg(cx.theme().popover)
        .text_color(cx.theme().popover_foreground)
        .border_1()
        .border_color(cx.theme().border)
        .shadow_xl()
        .occlude()
        .capture_key_down(move |event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "escape" {
                window.prevent_default();
                cx.stop_propagation();
                cancel_key(window, cx);
            } else if key.key == "enter" && !destructive && !confirm_disabled && !event.is_held {
                window.prevent_default();
                cx.stop_propagation();
                confirm_key(window, cx);
            }
        })
        .child(
            div()
                .text_size(px(type_scale::HEADING))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .text_size(px(type_scale::BODY))
                .line_height(relative(1.45))
                .text_color(cx.theme().secondary_foreground)
                .child(message),
        )
        .child(
            row()
                .justify_end()
                .gap(px(space::SM))
                .child(cancel_button)
                .child(confirm_button),
        );

    backdrop.child(dialog).into_any_element()
}

pub fn list_button(id: impl Into<ElementId>, title: String, active: bool, cx: &App) -> Button {
    list_button_content(id, title.clone(), active, cx).tooltip(title)
}

/// Resting color for accent-filled buttons. `gpui-component` draws a custom
/// variant's `color` at 20% strength, so it needs the full accent: passing the
/// already soft `theme.accent` leaves the fill invisible.
fn accent_fill(cx: &App) -> Hsla {
    let theme = cx.theme();
    theme
        .primary
        .opacity(if theme.is_dark() { 1. } else { 0.7 })
}

/// A solid match for a sidebar row's own background, for hover actions that sit
/// on top of its title. The row tints are translucent in light mode, so they are
/// flattened onto the sidebar first.
pub fn sidebar_row_shade(active: bool, cx: &App) -> Hsla {
    let theme = cx.theme();
    theme.sidebar.blend(if active {
        theme.accent
    } else {
        theme.foreground.opacity(0.08)
    })
}

/// Neutral hover for inactive ghost buttons and stable accent styling for
/// selected rows/toggles, avoiding `gpui-component`'s default `Ghost`
/// accent-on-hover and `.toggled()` hover-inversion.
pub fn ghost_variant(active: bool, cx: &App) -> ButtonCustomVariant {
    let theme = cx.theme();
    if active {
        ButtonCustomVariant::new(cx)
            .color(accent_fill(cx))
            .foreground(theme.primary)
            .hover(theme.accent)
            .active(theme.accent)
    } else {
        ButtonCustomVariant::new(cx)
            .color(theme.transparent)
            .foreground(theme.foreground)
            .hover(theme.foreground.opacity(0.08))
            .active(theme.foreground.opacity(0.14))
    }
}

pub fn list_button_content(
    id: impl Into<ElementId>,
    title: String,
    active: bool,
    cx: &App,
) -> Button {
    button(id)
        .custom(ghost_variant(active, cx))
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .h(px(30.))
        .px(px(10.))
        .toggled(active)
        .accessibility_label(title.clone())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(type_scale::BODY))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .child(title),
        )
}

pub fn caption(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(type_scale::CAPTION))
        .text_color(cx.theme().muted_foreground)
        .font_weight(FontWeight::NORMAL)
        .line_height(relative(1.4))
        .child(label.into())
}

pub fn hint(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .text_color(cx.theme().muted_foreground)
        .font_weight(FontWeight::NORMAL)
        .line_height(relative(1.45))
        .child(label.into())
}

pub fn field_label(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.5))
        .text_color(cx.theme().secondary_foreground)
        .font_weight(FontWeight::NORMAL)
        .child(label.into())
}

/// Every workspace sidebar opens the same way: a button that starts something
/// new, a search field, then a labelled list. These helpers keep them aligned.
pub fn sidebar_head() -> Div {
    column()
        .p(px(space::SM + space::HAIR))
        .gap(px(space::SM + space::HAIR))
}

pub fn sidebar_new(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let label: SharedString = label.into();
    button(id)
        .h(px(size::ROW))
        .flex_1()
        .min_w_0()
        .cursor_pointer()
        .border_color(cx.theme().border)
        .accessibility_label(label.clone())
        .child(
            Icon::new(Glyph::Plus)
                .with_size(px(14.))
                .text_color(cx.theme().primary),
        )
        .child(
            div()
                .flex_1()
                .text_left()
                .text_size(px(type_scale::LABEL))
                .text_color(cx.theme().foreground)
                .font_weight(FontWeight::MEDIUM)
                .child(label),
        )
}

pub fn sidebar_search(
    state: &Entity<InputState>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Followed<Input> {
    field(state, cx)
        .small()
        .aria_label(label)
        .text_size(px(type_scale::LABEL))
        .min_h(px(27.))
        .prefix(
            Icon::new(Glyph::Search)
                .with_size(px(13.))
                .text_color(cx.theme().muted_foreground),
        )
        .cleanable(true)
}

pub fn sidebar_label(label: impl Into<SharedString>, cx: &App) -> Div {
    row()
        .flex_shrink_0()
        .h(px(size::ICON_TARGET))
        .pl(px(14.))
        .pr(px(space::XS))
        .justify_between()
        .child(section_label(label, cx))
}

pub fn sidebar_empty(
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let detail: SharedString = detail.into();
    column()
        .px(px(space::SM))
        .py(px(space::MD))
        .gap(px(space::XS))
        .child(hint(title, cx))
        .when(!detail.is_empty(), |d| d.child(caption(detail, cx)))
}

pub fn section_label(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(10.5))
        .text_color(cx.theme().muted_foreground)
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

#[derive(Clone, Copy)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Info,
}

impl Tone {
    pub fn from_status(status: &str) -> Self {
        match status.to_lowercase().as_str() {
            "active" | "enabled" | "ok" | "success" | "completed" | "ready" | "connected" => {
                Self::Success
            }
            "paused" | "needs_input" | "warning" | "waiting" | "starting" => Self::Warning,
            "stopped" | "failed" | "error" | "cancelled" | "canceled" | "offline" | "denied" => {
                Self::Danger
            }
            "running" | "in_progress" | "loading" | "checking" | "queued" | "pending"
            | "sending" => Self::Info,
            _ => Self::Neutral,
        }
    }
}

pub fn tone_color(tone: Tone, cx: &App) -> Hsla {
    let theme = cx.theme();
    match tone {
        Tone::Neutral => theme.muted_foreground,
        Tone::Accent => theme.primary,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Danger => theme.danger,
        Tone::Info => theme.info,
    }
}

pub fn badge(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let color = tone_color(tone, cx);
    div()
        .flex()
        .items_center()
        .gap_1()
        .px(px(7.))
        .py(px(2.))
        .rounded_full()
        .bg(color.opacity(0.14))
        .border_1()
        .border_color(color.opacity(0.28))
        .text_color(color)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .line_height(relative(1.2))
        .child(label.into())
}

pub fn empty_state(
    icon: Glyph,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    cx: &App,
) -> Div {
    column_center()
        .gap_2()
        .w_full()
        .py(px(36.))
        .px(px(20.))
        .rounded(px(radius::GROUP))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
        .child(
            Icon::new(icon)
                .with_size(px(24.))
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .text_size(px(type_scale::BODY))
                .font_weight(FontWeight::MEDIUM)
                .child(title.into()),
        )
        .child(hint(detail, cx).max_w(px(340.)).text_center())
}

fn column_center() -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .text_center()
}

pub fn tile(private: bool, cx: &App) -> Div {
    let accent = cx.theme().primary;
    row()
        .justify_center()
        .size(px(58.))
        .rounded(px(14.))
        .border_1()
        .border_color(accent.opacity(0.3))
        .bg(cx.theme().accent)
        .shadow(vec![BoxShadow {
            inset: false,
            color: accent.opacity(0.18),
            offset: point(px(0.), px(0.)),
            blur_radius: px(44.),
            spread_radius: px(0.),
        }])
        .child(
            Icon::new(if private { Glyph::EyeOff } else { Glyph::Flame })
                .with_size(px(28.))
                .text_color(accent),
        )
}

pub fn avatar(user: bool, cx: &App) -> Div {
    card(cx, 8.)
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.))
        .flex_shrink_0()
        .when_else(
            user,
            |d| {
                d.border_color(cx.theme().input).child(
                    Icon::new(Glyph::User)
                        .with_size(px(14.))
                        .text_color(cx.theme().secondary_foreground),
                )
            },
            |d| {
                d.bg(cx.theme().accent)
                    .border_color(cx.theme().primary.opacity(0.3))
                    .child(
                        Icon::new(Glyph::Flame)
                            .with_size(px(14.))
                            .text_color(cx.theme().primary),
                    )
            },
        )
}

pub fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    let button = button(id)
        .small()
        .text_size(px(type_scale::LABEL))
        .font_weight(FontWeight::MEDIUM)
        .label(label)
        .self_start()
        .min_w_0()
        .max_w_full()
        .cursor_pointer();
    if active {
        accent_tint(button, cx)
    } else {
        button
    }
}

/// Sidebar-style selection: soft accent fill with accent text, no solid block.
pub fn accent_tint(button: Button, cx: &App) -> Button {
    let theme = cx.theme();
    button.custom(
        ButtonCustomVariant::new(cx)
            .color(accent_fill(cx))
            .foreground(theme.primary)
            .hover(theme.primary.opacity(0.3))
            .active(theme.primary.opacity(0.38)),
    )
}

pub fn choice_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> Button {
    let theme = cx.theme();
    let accent = theme.primary;
    control(id, label, false, cx)
        .rounded(px(CONTROL_HEIGHT / 2.))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .custom(if selected {
            ButtonCustomVariant::new(cx)
                .color(accent_fill(cx))
                .foreground(accent)
                .hover(accent.opacity(0.3))
                .active(accent.opacity(0.38))
        } else {
            ButtonCustomVariant::new(cx)
                .color(theme.transparent)
                .foreground(theme.secondary_foreground)
                .hover(theme.foreground.opacity(0.08))
                .active(theme.foreground.opacity(0.14))
        })
        .toggled(selected)
}

pub fn select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<Glyph>,
    cx: &App,
) -> Button {
    let label = label.into();
    button(id)
        .small()
        .min_w_0()
        .cursor_pointer()
        .accessibility_label(label.clone())
        .when_some(icon, |b, icon| {
            b.child(
                Icon::new(icon)
                    .with_size(px(15.))
                    .text_color(cx.theme().primary),
            )
        })
        .child(
            div()
                .truncate()
                .text_size(px(type_scale::LABEL))
                .font_weight(FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(
            Icon::new(Glyph::ChevronsUpDown)
                .with_size(px(11.))
                .text_color(cx.theme().muted_foreground),
        )
}

pub fn section_card(cx: &App) -> Div {
    card(cx, radius::CARD)
        .flex()
        .flex_col()
        .gap_3()
        .p(px(space::LG))
        .flex_shrink_0()
}

pub fn panel_title(icon: Glyph, title: &'static str, cx: &App) -> Div {
    row()
        .gap_3()
        .child(
            row()
                .justify_center()
                .size(px(36.))
                .rounded(px(10.))
                .bg(cx.theme().accent)
                .child(
                    Icon::new(icon)
                        .with_size(px(19.))
                        .text_color(cx.theme().primary),
                ),
        )
        .child(page_title(title))
}

/// Bounded preview for an image of unknown size. The frame has a fixed height
/// because an `img` keeps its aspect ratio past its own `max_h` and would paint
/// over whatever follows it.
pub fn image_preview(source: impl Into<gpui::ImageSource>) -> Div {
    div().w_full().h(px(320.)).overflow_hidden().child(
        img(source)
            .size_full()
            .rounded(px(radius::CONTROL))
            .object_fit(ObjectFit::ScaleDown),
    )
}

pub fn page_title(title: &'static str) -> Div {
    div()
        .text_size(px(type_scale::TITLE))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

/// Mirror the Swift picker title while retaining the original ID for selection.
pub fn model_name(id: &str) -> String {
    let mut name = id.rsplit('/').next().unwrap_or(id);
    if let Some((prefix, rest)) = name.split_once(':') {
        if matches!(
            prefix,
            "gguf"
                | "mlx"
                | "mlx-vlm"
                | "sdcpp-image"
                | "sdcpp-video"
                | "whisper"
                | "streaming-asr"
                | "vllm-omni"
                | "fish-mlx"
        ) {
            name = rest;
        } else if matches!(
            prefix.strip_suffix("-ext"),
            Some("gguf" | "mlx" | "mlx-vlm")
        ) && let Some((index, rest)) = rest.split_once(':')
            && digits(index)
        {
            name = rest;
        }
    }
    if let Some((base, ext)) = name.rsplit_once('.')
        && ext.eq_ignore_ascii_case("gguf")
    {
        name = base;
        if let Some((prefix, total)) = base.rsplit_once("-of-")
            && let Some((base, index)) = prefix.rsplit_once('-')
            && digits(index)
            && digits(total)
        {
            name = base;
        }
    }
    name.to_owned()
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
}

pub fn notice_kind(text: impl Into<SharedString>, kind: NoticeKind, cx: &App) -> Div {
    let text: SharedString = text.into();
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        hasher.finish()
    };
    let region = LiveRegion::new(ElementId::NamedInteger("notice-live".into(), hash), text);
    let region = if matches!(kind, NoticeKind::Error) {
        region.assertive()
    } else {
        region
    };
    notice_body(
        div()
            .flex_1()
            .min_w_0()
            .text_size(px(12.))
            .line_height(relative(1.45))
            .child(region),
        kind,
        cx,
    )
}

pub(crate) fn notice_body(body: impl IntoElement, kind: NoticeKind, cx: &App) -> Div {
    let theme = cx.theme();
    let (tint, icon) = match kind {
        NoticeKind::Info => (theme.primary, Glyph::Info),
        NoticeKind::Success => (theme.success, Glyph::CircleCheck),
        NoticeKind::Warning => (theme.warning, Glyph::TriangleAlert),
        NoticeKind::Error => (theme.danger, Glyph::CircleAlert),
    };
    row()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(px(radius::GROUP))
        .bg(tint.opacity(0.10))
        .border_1()
        .border_color(tint.opacity(0.32))
        .child(Icon::new(icon).small().text_color(tint))
        .child(body)
}

impl Desktop {
    pub(crate) fn copy_feedback_is_copied(&self, key: &str) -> bool {
        self.copy_feedback.is_copied(key)
    }

    pub(crate) fn copy_to_clipboard(
        &mut self,
        key: impl Into<String>,
        value: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(value.into()));
        let key = key.into();
        let token = self.copy_feedback.mark(key.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CopyFeedback::DURATION).await;
            let _ = this.update(cx, |view, cx| {
                if view.copy_feedback.expire(&key, token) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}

pub fn notice(text: &str, cx: &App) -> Div {
    notice_kind(text.to_owned(), notice_kind_for_text(text), cx)
}

pub(crate) fn notice_kind_for_text(text: &str) -> NoticeKind {
    let lower = text.to_lowercase();
    if [
        "error",
        "failed",
        "could not",
        "cannot ",
        "unable",
        "invalid",
        "denied",
        "unauthorized",
        "not found",
        "timed out",
        "disconnected",
        "interrupted",
        "no microphone",
        "no speech",
        "rejected",
        "took too long",
        "internal problem",
        "could not find",
        "could not connect",
        "could not reach",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        NoticeKind::Error
    } else if [
        "paused",
        "stopped",
        "warning",
        "unsandboxed",
        "blocked",
        "limit",
        "needs input",
        "requires",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        NoticeKind::Warning
    } else if lower.contains("saved") || lower.contains("completed") || lower.contains("copied") {
        NoticeKind::Success
    } else {
        NoticeKind::Info
    }
}

#[cfg(test)]
mod tests {
    use super::model_name;

    #[test]
    fn model_titles_preserve_identity_but_hide_storage_details() {
        assert_eq!(
            model_name("gguf-ext:0:org/repo/model-Q4-00001-of-00005.gguf"),
            "model-Q4"
        );
        assert_eq!(model_name("gguf-ext:3:model.GGUF"), "model");
        assert_eq!(model_name("mlx:model"), "model");
        assert_eq!(model_name("remote:org-alpha-of-2"), "remote:org-alpha-of-2");
        assert_eq!(
            model_name("org/mixture-of-experts.gguf"),
            "mixture-of-experts"
        );
    }
}
