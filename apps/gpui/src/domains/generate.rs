mod draft;
mod previews;
pub(super) mod requests;
mod state;
mod ui;
mod video;

pub(crate) use draft::References;
pub(crate) use state::State;

use crate::Desktop;
use gpui_kit::{Context, Div, ParentElement, Styled, Window};

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    let mut pane = pane.child(view.workspace_panel(cx, |body| view.generate_panel(body, cx)));
    if let Some(modal) = view.generation_delete_modal(cx) {
        pane = pane.relative().child(modal);
    }
    pane
}
