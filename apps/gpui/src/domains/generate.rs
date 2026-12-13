mod draft;
pub(super) mod requests;
mod state;
mod ui;
mod video;

pub(crate) use draft::References;
pub(crate) use state::State;

use crate::Desktop;
use gpui_kit::{Context, Div, ParentElement, Window};

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    if let Some(image) = view.fullscreen_generation(cx) {
        pane.child(image)
    } else {
        pane.child(view.workspace_panel(cx, |body| view.generate_panel(body, cx)))
    }
}
