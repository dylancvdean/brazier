//! Shared workspace chrome, matching BrazierMac/App/Theme.swift.
use super::*;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::ButtonCustomVariant;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;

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

const CONTROL_HEIGHT: f32 = 28.;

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

pub fn sync(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    let (accent, light, ink, fill) =
        settings::appearance::colors(&settings::appearance::load()["accent"]);
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let color = |night, day| rgb(if dark { night } else { day }).into();
        theme.background = color(0x000000, 0xffffff);
        theme.sidebar = color(0x060606, 0xf6f6f7);
        theme.group_box = color(0x0b0b0c, 0xfafafb);
        theme.muted = color(0x131315, 0xededf0);
        theme.secondary = color(0x19191c, 0xe6e6e9);
        theme.border = color(0x1e1e20, 0xdfdfe3);
        theme.input = color(0x2a2a2e, 0xd4d4d8);
        theme.foreground = color(0xededef, 0x17171a);
        theme.secondary_foreground = color(0xc8c8cd, 0x36363c);
        theme.muted_foreground = color(0x7c7c82, 0x68686e);
        theme.primary = color(accent, light);
        theme.primary_foreground = color(ink, 0xffffff);
        theme.primary_hover = theme.primary.opacity(0.9);
        theme.primary_active = theme.primary.opacity(0.8);
        theme.accent = if dark {
            rgb(fill).into()
        } else {
            theme.primary.opacity(0.12)
        };
        theme.accent_foreground = theme.foreground;
        theme.ring = theme.primary.opacity(0.8);
        theme.caret = theme.primary;
        theme.button = color(0x17171a, 0xefeff1);
        theme.button_hover = color(0x222226, 0xe4e4e8);
        theme.button_active = color(0x2b2b30, 0xd9d9de);
        theme.button_foreground = theme.secondary_foreground;
        theme.button_primary = theme.primary;
        theme.button_primary_hover = theme.primary_hover;
        theme.button_primary_active = theme.primary_active;
        theme.button_primary_foreground = theme.primary_foreground;
        theme.button_secondary = theme.button;
        theme.button_secondary_foreground = theme.button_foreground;
        theme.button_secondary_hover = theme.button_hover;
        theme.button_secondary_active = theme.button_active;
        theme.button_danger = color(0xf28480, 0xa62934);
        theme.button_danger_foreground = color(0x280908, 0xffffff);
        theme.button_danger_hover = theme.button_danger.opacity(0.9);
        theme.button_danger_active = theme.button_danger.opacity(0.8);
        theme.success = color(0x62c879, 0x1f7a3d);
        theme.success_foreground = color(0x092414, 0xffffff);
        theme.warning = color(0xd7b25c, 0x966400);
        theme.warning_foreground = color(0x261b05, 0xffffff);
        theme.danger = color(0xd56068, 0xa62934);
        theme.danger_foreground = color(0x280908, 0xffffff);
        theme.info = color(0x60a5fa, 0x1d64c4);
        theme.info_foreground = color(0x081a33, 0xffffff);
        theme.link = theme.primary;
        theme.link_hover = theme.primary_hover;
        theme.overlay = color(0x000000, 0x000000).opacity(if dark { 0.58 } else { 0.32 });
        theme.group_box_foreground = theme.foreground;
        theme.popover = color(0x080809, 0xffffff);
        theme.popover_foreground = theme.foreground;
        theme.list_hover = theme.muted;
        theme.list_active = theme.accent;
        theme.list_active_border = theme.ring;
        theme.list_highlight_foreground = theme.primary;
        theme.selection = theme.primary.opacity(0.28);
        // Switches read the component tokens directly, including after an accent change.
        theme.tokens.primary = theme.primary.into();
        theme.tokens.switch = color(0x424248, 0xbcbcc4).into();
        theme.tokens.switch_thumb = color(0xededef, 0xffffff).into();
        theme.tokens.slider_bar = theme.primary.into();
        theme.tokens.slider_thumb = theme.primary.into();
        theme.tokens.button = theme.button.into();
        theme.tokens.button_hover = theme.button_hover.into();
        theme.tokens.button_active = theme.button_active.into();
        theme.tokens.button_primary = theme.button_primary.into();
        theme.tokens.button_primary_hover = theme.button_primary_hover.into();
        theme.tokens.button_primary_active = theme.button_primary_active.into();
        theme.tokens.button_secondary = theme.button_secondary.into();
        theme.tokens.button_secondary_hover = theme.button_secondary_hover.into();
        theme.tokens.button_secondary_active = theme.button_secondary_active.into();
        theme.tokens.button_danger = theme.button_danger.into();
        theme.tokens.button_danger_hover = theme.button_danger_hover.into();
        theme.tokens.button_danger_active = theme.button_danger_active.into();
        // Ghost hover should stay neutral rather than washing rows in accent.
        theme.tokens.accent = color(0x19191c, 0xededf0).into();
        theme.radius = px(radius::CONTROL);
        theme.radius_lg = px(radius::CARD);
        theme.shadow = false;
    });
}

pub fn field(state: &Entity<InputState>, cx: &App) -> Input {
    Input::new(state)
        .bg(field_surface(cx))
        .h(px(CONTROL_HEIGHT + 4.))
        .px(px(space::MD))
        .rounded(px(radius::CONTROL))
        .text_size(px(type_scale::BODY))
}

pub fn text_area(state: &Entity<TextareaState>, cx: &App) -> Textarea {
    Textarea::new(state)
        .bg(field_surface(cx))
        .px(px(space::MD))
        .py(px(space::SM))
        .rounded(px(radius::CONTROL))
        .text_size(px(type_scale::BODY))
        .line_height(relative(1.5))
}

fn field_surface(cx: &App) -> Hsla {
    rgb(if cx.theme().is_dark() {
        0x0a0a0b
    } else {
        0xf7f7f8
    })
    .into()
}

pub fn spinner(cx: &App) -> Spinner {
    Spinner::new().small().color(cx.theme().muted_foreground)
}

pub fn toggle(id: impl Into<ElementId>) -> Switch {
    Switch::new(id).small().text_size(px(type_scale::BODY))
}

pub fn slider(state: &Entity<SliderState>) -> Slider {
    Slider::new(state).rounded(px(radius::CONTROL))
}

pub fn button(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .secondary()
        .h(px(CONTROL_HEIGHT))
        .px(px(space::MD))
        .rounded(px(radius::CONTROL))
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

pub fn icon_button(id: impl Into<ElementId>, name: Glyph, hint: &'static str) -> Button {
    button(id)
        .ghost()
        .small()
        .size(px(CONTROL_HEIGHT))
        .px_0()
        .rounded(px(radius::CONTROL))
        .icon(name)
        .accessibility_label(hint)
        .tooltip(hint)
        .cursor_pointer()
}

pub fn list_button(id: impl Into<ElementId>, title: String, active: bool, cx: &App) -> Button {
    button(id)
        .ghost()
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .h(px(30.))
        .px(px(10.))
        .toggled(active)
        .accessibility_label(title.clone())
        .when(active, |b| {
            b.bg(cx.theme().accent).text_color(cx.theme().primary)
        })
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
            "paused" | "needs_input" | "warning" | "waiting" | "pending" | "starting" => {
                Self::Warning
            }
            "stopped" | "failed" | "error" | "cancelled" | "canceled" | "offline" | "denied" => {
                Self::Danger
            }
            "running" | "in_progress" | "loading" | "checking" => Self::Info,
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
                d.border_color(cx.theme().input)
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("You")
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
    _cx: &App,
) -> Button {
    let button = button(id)
        .small()
        .label(label)
        .self_start()
        .min_w_0()
        .max_w_full()
        .cursor_pointer();
    if active { button.primary() } else { button }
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
                .color(accent.opacity(0.9))
                .foreground(accent)
                .hover(accent.opacity(0.24))
                .active(accent.opacity(0.3))
                .shadow(true)
        } else {
            ButtonCustomVariant::new(cx)
                .color(theme.transparent)
                .foreground(theme.secondary_foreground)
                .hover(theme.muted)
                .active(theme.secondary)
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
        .p(px(18.))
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
        if matches!(prefix, "gguf" | "mlx" | "mlx-vlm") {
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
    notice_body(
        div()
            .flex_1()
            .min_w_0()
            .text_size(px(12.))
            .line_height(relative(1.45))
            .child(text.into()),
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
        .mx_5()
        .my_1()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(px(9.))
        .bg(tint.opacity(0.10))
        .border_1()
        .border_color(tint.opacity(0.32))
        .child(Icon::new(icon).small().text_color(tint))
        .child(body)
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
