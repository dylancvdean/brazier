mod draft;
pub(super) mod requests;
mod state;
mod ui;
mod video;

pub(crate) use draft::References;
pub(crate) use state::State;

use crate::Desktop;
use gpui_kit::{Context, Div, ParentElement, Styled, Window};

pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
    let mut pane = if let Some(image) = view.fullscreen_generation(window, cx) {
        pane.child(image)
    } else {
        pane.child(view.workspace_panel(cx, |body| view.generate_panel(body, cx)))
    };
    if let Some(modal) = view.generation_delete_modal(cx) {
        pane = pane.relative().child(modal);
    }
    pane
}
