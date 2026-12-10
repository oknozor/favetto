//! Shared drag-to-resize state for the reading panes.
//!
//! The task-detail column and Catalog source preview are right-docked: grab an
//! invisible hit area on the pane's left border and drag. The Agent session
//! panel is left-docked, so it grabs its right border and grows to the right.
//! The pointer math lives here so the panes cannot drift apart; each view still
//! owns its width, its clamp and whether the handle is rendered.

use gpui::{div, prelude::*, px, Context, IntoElement, Render, Window};

/// Pointer and pane width captured when a resize drag starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResizeStart {
    pointer_x: f32,
    width: f32,
}

impl ResizeStart {
    /// Capture a right-docked pane drag (detail column, Catalog preview).
    pub fn new(pointer_x: f32, width: f32) -> Self {
        Self { pointer_x, width }
    }

    /// Capture a left-docked pane drag (the Agent session panel).
    pub fn new_left_docked(pointer_x: f32, width: f32) -> Self {
        Self { pointer_x, width }
    }

    /// The width requested by moving the pointer to `pointer_x`.
    ///
    /// A right-hand pane grows when the pointer moves left, so the delta is
    /// inverted relative to the pane's left border.
    pub fn requested_width(&self, pointer_x: f32) -> f32 {
        self.width + (self.pointer_x - pointer_x)
    }

    /// The width requested by moving the pointer to `pointer_x` for a pane
    /// docked on the left: moving right grows the pane from its right border.
    pub fn requested_width_left_docked(&self, pointer_x: f32) -> f32 {
        self.width + (pointer_x - self.pointer_x)
    }
}

/// Marker payload for a pane-resize drag; no data is needed because the start
/// state lives in [`ResizeStart`].
#[derive(Clone, Copy, Debug)]
pub struct ResizeDrag;

/// Zero-sized drag preview. `on_drag` requires a view to render while dragging;
/// a resize has no ghost, so this renders nothing.
pub struct ResizePreview;

impl Render for ResizePreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(0.0)).h(px(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_left_grows_the_pane_and_right_shrinks_it() {
        let start = ResizeStart::new(1_000.0, 350.0);

        assert_eq!(start.requested_width(1_000.0), 350.0);
        assert_eq!(start.requested_width(900.0), 450.0);
        assert_eq!(start.requested_width(1_100.0), 250.0);
    }

    #[test]
    fn dragging_right_grows_a_left_docked_panel() {
        let start = ResizeStart::new_left_docked(300.0, 300.0);

        assert_eq!(start.requested_width_left_docked(300.0), 300.0);
        assert_eq!(start.requested_width_left_docked(380.0), 380.0);
        assert_eq!(start.requested_width_left_docked(260.0), 260.0);
    }
}
