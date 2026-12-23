//! Scroll a page to the control that the keyboard moves to.
//!
//! GPUI moves focus on Tab but leaves the page where it was, so a control below
//! the fold gets focus out of sight. [`Followed`] and [`marker`] let a control
//! ask to be seen when that happens, and [`follow_focus`] scrolls to it.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::component::{
    Disableable, Sizable, Size,
    input::{Input, Textarea},
    slider::Slider,
    switch::Switch,
};
use gpui_kit::*;

/// Space left between the control and the edge of the page.
const MARGIN: Pixels = px(24.);

/// A control that asks to be seen when the keyboard moves to it. Builder
/// methods apply to the control itself.
#[derive(IntoElement)]
pub struct Followed<E: IntoElement + 'static> {
    id: ElementId,
    control: E,
}

impl<E: IntoElement + 'static> Followed<E> {
    pub fn new(id: impl Into<ElementId>, control: E) -> Self {
        Self {
            id: id.into(),
            control,
        }
    }

    fn change(mut self, change: impl FnOnce(E) -> E) -> Self {
        self.control = change(self.control);
        self
    }
}

impl<E: IntoElement + 'static> RenderOnce for Followed<E> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        Watch {
            focus: Focus::keyed(self.id, window, cx),
            child: self.control.into_any_element(),
        }
    }
}

impl<E: IntoElement + Styled + 'static> Styled for Followed<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.control.style()
    }
}

impl<E: IntoElement + Sizable + 'static> Sizable for Followed<E> {
    fn with_size(self, size: impl Into<Size>) -> Self {
        self.change(|control| control.with_size(size))
    }
}

impl Disableable for Followed<Switch> {
    fn disabled(self, disabled: bool) -> Self {
        self.change(|control| control.disabled(disabled))
    }
}

impl Followed<Switch> {
    pub fn checked(self, checked: bool) -> Self {
        self.change(|control| control.checked(checked))
    }

    pub fn label(self, label: impl Into<SharedString>) -> Self {
        let label: SharedString = label.into();
        self.change(|control| control.label(label))
    }

    pub fn accessibility_label(self, label: impl Into<SharedString>) -> Self {
        self.change(|control| control.accessibility_label(label))
    }

    pub fn tooltip(self, tooltip: impl Into<SharedString>) -> Self {
        self.change(|control| control.tooltip(tooltip))
    }

    pub fn on_change(self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.change(|control| control.on_change(handler))
    }
}

impl Followed<Input> {
    pub fn disabled(self, disabled: bool) -> Self {
        self.change(|control| control.disabled(disabled))
    }

    pub fn aria_label(self, label: impl Into<SharedString>) -> Self {
        self.change(|control| control.aria_label(label))
    }

    pub fn prefix(self, prefix: impl IntoElement) -> Self {
        self.change(|control| control.prefix(prefix))
    }

    pub fn cleanable(self, cleanable: bool) -> Self {
        self.change(|control| control.cleanable(cleanable))
    }
}

impl Followed<Textarea> {
    pub fn disabled(self, disabled: bool) -> Self {
        self.change(|control| control.disabled(disabled))
    }

    pub fn h(self, height: Pixels) -> Self {
        self.change(|control| control.h(height))
    }
}

impl Followed<Slider> {
    pub fn disabled(self, disabled: bool) -> Self {
        self.change(|control| control.disabled(disabled))
    }

    pub fn accessibility_label(self, label: impl Into<SharedString>) -> Self {
        self.change(|control| control.accessibility_label(label))
    }
}

/// The same for a control that takes children: add this as one of them.
pub fn marker() -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .child(Followed::new("follow-focus", div().size_full()))
}

/// Scroll `body` to a control inside it when the keyboard moves there. Without
/// a `handle`, the position is remembered while `body` stays on screen.
pub fn follow_focus(
    id: impl Into<ElementId>,
    body: Stateful<Div>,
    handle: Option<ScrollHandle>,
) -> impl IntoElement {
    Follower {
        id: id.into(),
        body,
        handle,
    }
}

#[derive(IntoElement)]
struct Follower {
    id: ElementId,
    body: Stateful<Div>,
    handle: Option<ScrollHandle>,
}

impl RenderOnce for Follower {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = ElementId::NamedChild(Arc::new(self.id), "scroll".into());
        let handle = self.handle.unwrap_or_else(|| {
            window
                .use_keyed_state(id, cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone()
        });
        Scroller {
            child: self.body.track_scroll(&handle).into_any_element(),
            handle,
        }
    }
}

/// How far to move the content so that `target` is inside `view`.
fn shift(view: Bounds<Pixels>, target: Bounds<Pixels>) -> Pixels {
    let above = view.top() + MARGIN - target.top();
    let below = target.bottom() + MARGIN - view.bottom();
    if above > px(0.) {
        above
    } else if below > px(0.) {
        // Something taller than the page starts at its top.
        -below.min(-above)
    } else {
        px(0.)
    }
}

#[derive(Clone)]
struct Focus {
    /// Marks this place in the tree, to compare with where focus is.
    place: FocusHandle,
    had: Rc<Cell<bool>>,
}

impl Focus {
    fn keyed(id: ElementId, window: &mut Window, cx: &mut App) -> Self {
        let id = ElementId::NamedChild(Arc::new(id), "follow-focus".into());
        window
            .use_keyed_state(id, cx, |_, cx| Self {
                place: cx.focus_handle(),
                had: Rc::default(),
            })
            .read(cx)
            .clone()
    }

    /// Whether the keyboard has just moved focus here.
    fn arrived(&self, window: &mut Window, cx: &mut App) -> bool {
        let has = self.place.contains_focused(window, cx) || self.place.within_focused(window, cx);
        window.set_focus_handle(&self.place, cx);
        !self.had.replace(has) && has && window.last_input_was_keyboard()
    }
}

/// Lays out exactly as its child does.
struct Watch {
    focus: Focus,
    child: AnyElement,
}

struct Scroller {
    handle: ScrollHandle,
    child: AnyElement,
}

impl Element for Watch {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.focus.arrived(window, cx) {
            window.request_autoscroll(bounds);
        }
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

impl Element for Scroller {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // One from outside this page, such as the sidebar, is not ours.
        window.take_autoscroll();
        self.child.prepaint(window, cx);
        let Some(target) = window.take_autoscroll() else {
            return;
        };
        let offset = self.handle.offset();
        let limit = -self.handle.max_offset().y;
        let y = (offset.y + shift(bounds, target)).clamp(limit, px(0.));
        if y != offset.y {
            self.handle.set_offset(point(offset.x, y));
            window.request_animation_frame();
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::shift;
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn a_page_moves_only_as_far_as_it_must() {
        let at =
            |top: f32, height: f32| Bounds::new(point(px(0.), px(top)), size(px(100.), px(height)));
        let view = at(100., 400.);
        assert_eq!(shift(view, at(200., 30.)), px(0.));
        assert_eq!(shift(view, at(600., 30.)), px(-154.));
        assert_eq!(shift(view, at(-50., 30.)), px(174.));
        // Its start is what matters when it cannot all be shown.
        assert_eq!(shift(view, at(300., 900.)), px(-176.));
    }
}
