//! Shared drag-to-resize state for the reading panes.
//!
//! The task-detail column and Catalog source preview are right-docked: grab an
//! invisible hit area on the pane's left border and drag. The Agent session
//! panel is left-docked, so it grabs its right border and grows to the right.
//! The terminal is bottom-docked and grabs its top border, growing upward.
//! The pointer math lives here so the panes cannot drift apart; each view still
//! owns its size, its clamp and whether the handle is rendered.

use gpui::{div, prelude::*, px, Context, IntoElement, Render, Window};

/// Which border a resize drag is moving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeAxis {
    /// A right-docked pane's left border.
    RightDockedX,
    /// A left-docked pane's right border.
    LeftDockedX,
    /// A top-docked pane's top border.
    #[allow(dead_code)] // The terminal dock is wired in a later slice.
    TopDockedY,
}

/// Pointer position and pane size captured when a resize drag starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResizeStart {
    pointer: f32,
    size: f32,
    axis: ResizeAxis,
}

impl ResizeStart {
    /// Capture a right-docked pane drag (detail column, Catalog preview).
    pub fn new(pointer_x: f32, width: f32) -> Self {
        Self {
            pointer: pointer_x,
            size: width,
            axis: ResizeAxis::RightDockedX,
        }
    }

    /// Capture a left-docked pane drag (the Agent session panel).
    pub fn new_left_docked(pointer_x: f32, width: f32) -> Self {
        Self {
            pointer: pointer_x,
            size: width,
            axis: ResizeAxis::LeftDockedX,
        }
    }

    /// Capture a top-docked pane drag (the terminal).
    #[allow(dead_code)] // The terminal dock is wired in a later slice.
    pub fn new_top_docked(pointer_y: f32, height: f32) -> Self {
        Self {
            pointer: pointer_y,
            size: height,
            axis: ResizeAxis::TopDockedY,
        }
    }

    /// The width requested by moving the pointer to `pointer_x`.
    ///
    /// A right-hand pane grows when the pointer moves left, so the delta is
    /// inverted relative to the pane's left border.
    pub fn requested_width(&self, pointer_x: f32) -> f32 {
        match self.axis {
            ResizeAxis::RightDockedX => self.size + (self.pointer - pointer_x),
            ResizeAxis::LeftDockedX => self.size + (pointer_x - self.pointer),
            ResizeAxis::TopDockedY => self.size,
        }
    }

    /// The width requested by moving the pointer to `pointer_x` for a pane
    /// docked on the left: moving right grows the pane from its right border.
    pub fn requested_width_left_docked(&self, pointer_x: f32) -> f32 {
        self.size + (pointer_x - self.pointer)
    }

    /// The height requested by moving the pointer to `pointer_y`.
    ///
    /// A top-docked pane grows when the pointer moves up, away from the route
    /// content below it.
    #[allow(dead_code)] // The terminal dock is wired in a later slice.
    pub fn requested_height_top_docked(&self, pointer_y: f32) -> f32 {
        self.size + (self.pointer - pointer_y)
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

    #[test]
    fn dragging_up_grows_a_top_docked_terminal() {
        let start = ResizeStart::new_top_docked(700.0, 280.0);

        assert_eq!(start.requested_height_top_docked(700.0), 280.0);
        assert_eq!(start.requested_height_top_docked(620.0), 360.0);
        assert_eq!(start.requested_height_top_docked(760.0), 220.0);

        // Moving the pointer in the other axis cannot change the height.
        assert_eq!(start.requested_width(0.0), 280.0);
    }
}
