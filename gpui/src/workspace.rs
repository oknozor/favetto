//! Shared workspace geometry for the shell's negotiable panels.
//!
//! The top bar, navigation rail and status bar are fixed chrome. Everything to
//! the right of the rail and between the two bars is the **workspace**: the
//! Files dock, the route content, the Detail column and the terminal dock all
//! negotiate inside it (docs/design/workspace-ui.md §2).
//!
//! This module is the one owner of that rectangle. Feature views ask
//! [`WorkspaceGeometry::content_rect`] instead of subtracting `SIDEBAR_WIDTH`
//! themselves. It also owns the dock/drawer decision and the shared panel
//! sizing model, so two panels cannot disagree about which one has to give way.

use gpui::px;

use crate::layout::{container_query, LayoutMode};
use crate::theme::{
    PANE_MIN_GAP, SIDEBAR_WIDTH, STATUS_BAR_HEIGHT, TOP_BAR_HEIGHT, WORKING_AREA_MIN_HEIGHT,
    WORKING_AREA_MIN_WIDTH,
};

/// A viewport or panel size in logical pixels.
///
/// The shell works in the same `f32` pixels GPUI exposes, so the geometry can
/// be reasoned about (and tested) without a live window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    /// Horizontal extent.
    pub width: f32,
    /// Vertical extent.
    pub height: f32,
}

impl Size {
    /// Build a size from its two extents.
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

impl From<gpui::Size<gpui::Pixels>> for Size {
    fn from(size: gpui::Size<gpui::Pixels>) -> Self {
        Self {
            width: f32::from(size.width),
            height: f32::from(size.height),
        }
    }
}

/// A rectangle in window coordinates, in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width, never negative.
    pub width: f32,
    /// Height, never negative.
    pub height: f32,
}

impl Rect {
    /// Build a rectangle from its origin and extents.
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The right edge.
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    /// The bottom edge.
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }
}

/// Which edge a panel docks against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockSide {
    /// Left of the working area (Files, Agent Sessions).
    Left,
    /// Right of the working area (the Detail column).
    Right,
    /// Below the working area (the terminal).
    Bottom,
}

/// The resolved dock/drawer choice for a panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DockDecision {
    /// The panel takes space from the content rectangle.
    Docked(f32),
    /// The panel floats over the working area and takes no space.
    Drawer(f32),
}

impl DockDecision {
    /// Whether the panel is docked.
    pub fn is_docked(self) -> bool {
        matches!(self, Self::Docked(_))
    }

    /// The size the panel should render at.
    pub fn size(self) -> f32 {
        match self {
            Self::Docked(size) | Self::Drawer(size) => size,
        }
    }
}

/// The default/min/max/dragged model used by every resizable panel.
///
/// A panel starts at its viewport-derived default and follows the viewport
/// until the divider is dragged. After that [`Self::user_set`] pins the chosen
/// size; resizes only clamp it. A drag to the floor still counts as a user
/// choice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelSizing {
    /// Current requested size.
    pub size: f32,
    /// Smallest readable size.
    pub min: f32,
    /// Largest size allowed before viewport negotiation.
    pub max: f32,
    /// Whether the size came from a divider drag rather than the default.
    pub user_set: bool,
}

impl PanelSizing {
    /// A panel that still follows its viewport-derived default.
    pub fn new(size: f32, min: f32, max: f32) -> Self {
        Self {
            size,
            min,
            max,
            user_set: false,
        }
    }

    /// A panel whose size was chosen by a divider drag.
    pub fn dragged(size: f32, min: f32, max: f32) -> Self {
        Self {
            size,
            min,
            max,
            user_set: true,
        }
    }

    /// The size this panel would occupy, clamped to its own bounds.
    pub fn clamped_size(self) -> f32 {
        let (min, max) = self.bounds();
        clamp_size(self.size, min, max)
    }

    fn bounds(self) -> (f32, f32) {
        let min = finite_non_negative(self.min);
        let max = finite_non_negative(self.max).max(min);
        (min, max)
    }
}

/// The shell's resolved content rectangle and the panels that shape it.
///
/// `content` is cached so callers can read the same rectangle the geometry was
/// built from. `with_*` builders recompute it; a drawer is represented by not
/// adding the panel, because an overlay takes no space from the working area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkspaceGeometry {
    /// The window viewport, including the fixed chrome.
    pub viewport: Size,
    /// The rectangle available to route content and docks.
    pub content: Rect,
    /// Docked left panel, if any.
    pub left: Option<PanelSizing>,
    /// Docked right panel, if any.
    pub right: Option<PanelSizing>,
    /// Docked bottom panel, if any.
    pub bottom: Option<PanelSizing>,
}

impl WorkspaceGeometry {
    /// Start from a bare viewport: no docks, full workspace content.
    pub fn new(viewport: Size) -> Self {
        let mut geometry = Self {
            viewport,
            content: Rect::default(),
            left: None,
            right: None,
            bottom: None,
        };
        geometry.recompute_content();
        geometry
    }

    /// Add (or replace) the left dock.
    pub fn with_left(mut self, panel: PanelSizing) -> Self {
        self.left = Some(panel);
        self.recompute_content();
        self
    }

    /// Add (or replace) the right dock.
    pub fn with_right(mut self, panel: PanelSizing) -> Self {
        self.right = Some(panel);
        self.recompute_content();
        self
    }

    /// Add (or replace) the bottom dock.
    pub fn with_bottom(mut self, panel: PanelSizing) -> Self {
        self.bottom = Some(panel);
        self.recompute_content();
        self
    }

    /// The content rectangle left after the fixed chrome and every dock.
    pub fn content_rect(&self) -> Rect {
        self.content
    }

    /// The workspace width beside the navigation rail.
    pub fn workspace_width(&self) -> f32 {
        (self.viewport.width - SIDEBAR_WIDTH).max(0.0)
    }

    /// The workspace height between the top and status bars.
    pub fn workspace_height(&self) -> f32 {
        (self.viewport.height - TOP_BAR_HEIGHT - STATUS_BAR_HEIGHT).max(0.0)
    }

    /// Decide whether a panel can dock at `desired` or must become a drawer.
    ///
    /// Horizontal docks must leave [`WORKING_AREA_MIN_WIDTH`] beside their
    /// minimum and their resize gap. Below
    /// [`crate::theme::NARROW_BREAKPOINT`] a horizontal dock is always a drawer. The bottom dock keeps the workspace width but
    /// must leave [`WORKING_AREA_MIN_HEIGHT`]. A drawer keeps the requested
    /// size (clamped to its bounds) because it overlays the content.
    pub fn dock_or_drawer(&self, side: DockSide, desired: f32) -> DockDecision {
        let panel = self
            .panel(side)
            .unwrap_or(PanelSizing::new(desired, 0.0, f32::MAX));
        let (min, max) = panel.bounds();

        match side {
            DockSide::Left | DockSide::Right => {
                if container_query(px(self.viewport.width)) == LayoutMode::Narrow {
                    let available = self.horizontal_axis(side);
                    return DockDecision::Drawer(drawer_size(desired, min, max, available));
                }

                let available = self.horizontal_axis(side);
                let fit_max = (available - PANE_MIN_GAP - WORKING_AREA_MIN_WIDTH).max(min);
                let fitted = clamp_size(desired, min, max.min(fit_max).max(min));
                if available - fitted - PANE_MIN_GAP >= WORKING_AREA_MIN_WIDTH {
                    DockDecision::Docked(fitted)
                } else {
                    DockDecision::Drawer(drawer_size(desired, min, max, available))
                }
            }
            DockSide::Bottom => {
                let available = self.workspace_height();
                let fit_max = (available - WORKING_AREA_MIN_HEIGHT).max(min);
                let fitted = clamp_size(desired, min, max.min(fit_max).max(min));
                if available - fitted >= WORKING_AREA_MIN_HEIGHT {
                    DockDecision::Docked(fitted)
                } else {
                    DockDecision::Drawer(drawer_size(desired, min, max, available))
                }
            }
        }
    }

    fn panel(&self, side: DockSide) -> Option<PanelSizing> {
        match side {
            DockSide::Left => self.left,
            DockSide::Right => self.right,
            DockSide::Bottom => self.bottom,
        }
    }

    fn recompute_content(&mut self) {
        self.content = computed_content(
            self.workspace_width(),
            self.workspace_height(),
            self.left,
            self.right,
            self.bottom,
        );
    }

    /// The width available to a horizontal dock after the opposite dock.
    fn horizontal_axis(&self, side: DockSide) -> f32 {
        let opposite = match side {
            DockSide::Left => self.right,
            DockSide::Right => self.left,
            DockSide::Bottom => None,
        };
        let opposite_size = opposite.map(PanelSizing::clamped_size).unwrap_or(0.0);
        let opposite_gap = if opposite.is_some() {
            PANE_MIN_GAP
        } else {
            0.0
        };
        (self.workspace_width() - opposite_size - opposite_gap).max(0.0)
    }
}

fn computed_content(
    workspace_width: f32,
    workspace_height: f32,
    left: Option<PanelSizing>,
    right: Option<PanelSizing>,
    bottom: Option<PanelSizing>,
) -> Rect {
    let left = left.map(PanelSizing::clamped_size).unwrap_or(0.0);
    let right = right.map(PanelSizing::clamped_size).unwrap_or(0.0);
    let bottom = bottom.map(PanelSizing::clamped_size).unwrap_or(0.0);

    Rect::new(
        SIDEBAR_WIDTH + left,
        TOP_BAR_HEIGHT,
        (workspace_width - left - right).max(0.0),
        (workspace_height - bottom).max(0.0),
    )
}

/// Clamp a horizontal panel that may grow until only the resize gap is left.
///
/// This is the shared maths behind the existing Detail column and Catalog
/// preview clamps. `available_width` is the content rectangle, not the
/// viewport, so callers never subtract the rail a second time.
pub fn clamp_horizontal_panel(desired: f32, available_width: f32, min: f32) -> f32 {
    let min = finite_non_negative(min);
    let max = (finite_non_negative(available_width) - PANE_MIN_GAP).max(min);
    clamp_size(desired, min, max)
}

/// Clamp a left-docked panel that must leave a working-area minimum beside it.
///
/// The Agent Sessions panel uses this so it can never squeeze the conversation
/// below its readable width.
pub fn clamp_left_docked_panel(
    desired: f32,
    available_width: f32,
    min: f32,
    working_min: f32,
) -> f32 {
    let min = finite_non_negative(min);
    let max =
        (finite_non_negative(available_width) - PANE_MIN_GAP - finite_non_negative(working_min))
            .max(min);
    clamp_size(desired, min, max)
}

/// Clamp a bottom-docked panel so the route keeps its working height.
pub fn clamp_vertical_panel(
    desired: f32,
    available_height: f32,
    min: f32,
    working_min: f32,
) -> f32 {
    let min = finite_non_negative(min);
    let max = (finite_non_negative(available_height) - finite_non_negative(working_min)).max(min);
    clamp_size(desired, min, max)
}

/// Decide a panel's dock/drawer state through the geometry it belongs to.
///
/// The free function keeps the contract from the design note readable at call
/// sites that do not need the rest of the struct.
pub fn dock_or_drawer(side: DockSide, desired: f32, geometry: &WorkspaceGeometry) -> DockDecision {
    geometry.dock_or_drawer(side, desired)
}

fn drawer_size(desired: f32, min: f32, max: f32, axis: f32) -> f32 {
    let max = max.min(finite_non_negative(axis)).max(min);
    clamp_size(desired, min, max)
}

fn clamp_size(desired: f32, min: f32, max: f32) -> f32 {
    if desired.is_nan() {
        min
    } else {
        desired.clamp(min, max)
    }
}

fn finite_non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{
        CONVERSATION_MIN_WIDTH, DETAIL_MIN_WIDTH, FILES_PANEL_MIN_WIDTH, FILES_PANEL_WIDTH,
        NARROW_BREAKPOINT, SESSION_PANEL_MIN_WIDTH, SESSION_PANEL_WIDTH, TERMINAL_PANEL_HEIGHT,
        TERMINAL_PANEL_MIN_HEIGHT,
    };

    fn viewport(width: f32, height: f32) -> Size {
        Size::new(width, height)
    }

    fn files_panel() -> PanelSizing {
        PanelSizing::new(FILES_PANEL_WIDTH, FILES_PANEL_MIN_WIDTH, f32::MAX)
    }

    fn detail_panel(size: f32) -> PanelSizing {
        PanelSizing::new(size, DETAIL_MIN_WIDTH, f32::MAX)
    }

    fn sessions_panel() -> PanelSizing {
        PanelSizing::new(SESSION_PANEL_WIDTH, SESSION_PANEL_MIN_WIDTH, f32::MAX)
    }

    fn terminal_panel() -> PanelSizing {
        PanelSizing::new(TERMINAL_PANEL_HEIGHT, TERMINAL_PANEL_MIN_HEIGHT, f32::MAX)
    }

    /// Treat the content left by an outer geometry as the workspace for an
    /// inner, route-local dock (a second left panel such as Agent Sessions).
    fn nested(geometry: &WorkspaceGeometry) -> WorkspaceGeometry {
        let content = geometry.content_rect();
        WorkspaceGeometry::new(Size::new(
            content.width + SIDEBAR_WIDTH,
            content.height + TOP_BAR_HEIGHT + STATUS_BAR_HEIGHT,
        ))
    }

    #[test]
    fn the_content_rect_excludes_the_fixed_shell_chrome() {
        let geometry = WorkspaceGeometry::new(viewport(1280.0, 800.0));
        let content = geometry.content_rect();

        assert_eq!(content.x, SIDEBAR_WIDTH);
        assert_eq!(content.y, TOP_BAR_HEIGHT);
        assert_eq!(content.width, 1280.0 - SIDEBAR_WIDTH);
        assert_eq!(content.height, 800.0 - TOP_BAR_HEIGHT - STATUS_BAR_HEIGHT);
        assert_eq!(geometry.content, content);
        assert_eq!(geometry.workspace_width(), content.width);
        assert_eq!(geometry.workspace_height(), content.height);
    }

    #[test]
    fn the_content_rect_never_goes_negative_in_a_tiny_window() {
        let geometry = WorkspaceGeometry::new(viewport(100.0, 40.0));
        let content = geometry.content_rect();

        assert_eq!(content.width, 0.0);
        assert_eq!(content.height, 0.0);
        assert_eq!(content.right(), SIDEBAR_WIDTH);
        assert_eq!(content.bottom(), TOP_BAR_HEIGHT);
    }

    #[test]
    fn horizontal_and_vertical_docks_shrink_only_their_axis() {
        let base = WorkspaceGeometry::new(viewport(1280.0, 800.0));
        let base_content = base.content_rect();

        let left = base.with_left(files_panel()).content_rect();
        assert_eq!(left.x, base_content.x + FILES_PANEL_WIDTH);
        assert_eq!(left.width, base_content.width - FILES_PANEL_WIDTH);
        assert_eq!(left.height, base_content.height);

        let right = base.with_right(detail_panel(530.0)).content_rect();
        assert_eq!(right.width, base_content.width - 530.0);
        assert_eq!(right.height, base_content.height);

        let bottom = base.with_bottom(terminal_panel()).content_rect();
        assert_eq!(bottom.width, base_content.width);
        assert_eq!(bottom.height, base_content.height - TERMINAL_PANEL_HEIGHT);
        assert_eq!(bottom.x, base_content.x);
        assert_eq!(bottom.y, base_content.y);
    }

    #[test]
    fn the_horizontal_clamps_hold_at_small_narrow_normal_and_wide_viewports() {
        for width in [400.0, NARROW_BREAKPOINT, 1280.0, 1920.0, 10_000.0] {
            let geometry = WorkspaceGeometry::new(viewport(width, 800.0));
            let available = geometry.content_rect().width;

            // The Detail and Catalog preview grow to the grab gap, never past.
            assert_eq!(
                clamp_horizontal_panel(10_000.0, available, DETAIL_MIN_WIDTH),
                (available - PANE_MIN_GAP).max(DETAIL_MIN_WIDTH)
            );
            // A tiny request still keeps the pane readable.
            assert_eq!(
                clamp_horizontal_panel(1.0, available, DETAIL_MIN_WIDTH),
                DETAIL_MIN_WIDTH
            );
        }
    }

    #[test]
    fn a_left_dock_leaves_the_conversation_minimum_beside_it() {
        for width in [400.0, NARROW_BREAKPOINT, 1280.0, 1920.0] {
            let available = WorkspaceGeometry::new(viewport(width, 800.0))
                .content_rect()
                .width;
            assert_eq!(
                clamp_left_docked_panel(
                    10_000.0,
                    available,
                    SESSION_PANEL_MIN_WIDTH,
                    CONVERSATION_MIN_WIDTH,
                ),
                (available - PANE_MIN_GAP - CONVERSATION_MIN_WIDTH).max(SESSION_PANEL_MIN_WIDTH)
            );
        }
    }

    #[test]
    fn the_bottom_clamp_holds_at_small_and_tall_viewports() {
        for height in [200.0, 600.0, 800.0, 1600.0] {
            let available = WorkspaceGeometry::new(viewport(1280.0, height))
                .content_rect()
                .height;
            assert_eq!(
                clamp_vertical_panel(
                    10_000.0,
                    available,
                    TERMINAL_PANEL_MIN_HEIGHT,
                    WORKING_AREA_MIN_HEIGHT,
                ),
                (available - WORKING_AREA_MIN_HEIGHT).max(TERMINAL_PANEL_MIN_HEIGHT)
            );
        }
    }

    #[test]
    fn dock_decisions_respect_the_narrow_breakpoint() {
        let geometry = WorkspaceGeometry::new(viewport(NARROW_BREAKPOINT - 1.0, 800.0))
            .with_left(files_panel())
            .with_right(detail_panel(DETAIL_MIN_WIDTH));

        assert_eq!(
            geometry.dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH),
            DockDecision::Drawer(FILES_PANEL_WIDTH)
        );
        assert_eq!(
            geometry.dock_or_drawer(DockSide::Right, DETAIL_MIN_WIDTH),
            DockDecision::Drawer(DETAIL_MIN_WIDTH)
        );

        // The terminal keeps the workspace width below the breakpoint.
        let terminal = geometry.with_bottom(terminal_panel());
        assert_eq!(
            terminal.dock_or_drawer(DockSide::Bottom, TERMINAL_PANEL_HEIGHT),
            DockDecision::Docked(TERMINAL_PANEL_HEIGHT)
        );
    }

    #[test]
    fn files_and_detail_both_dock_only_while_the_working_area_survives() {
        // On a wide window the Files dock, the Detail column and a useful
        // working area all fit.
        let wide = WorkspaceGeometry::new(viewport(1920.0, 800.0))
            .with_left(files_panel())
            .with_right(detail_panel(850.0));
        assert!(wide
            .dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH)
            .is_docked());
        assert!(wide.content_rect().width >= WORKING_AREA_MIN_WIDTH);
        assert_eq!(
            wide.content_rect().width,
            1920.0 - SIDEBAR_WIDTH - FILES_PANEL_WIDTH - 850.0
        );

        // At a normal width a wide Detail column leaves no room for Files, so
        // Files becomes the drawer instead of squeezing the route.
        let normal = WorkspaceGeometry::new(viewport(1280.0, 800.0))
            .with_left(files_panel())
            .with_right(detail_panel(530.0));
        assert_eq!(
            normal.dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH),
            DockDecision::Drawer(FILES_PANEL_WIDTH)
        );

        // With a narrower Detail column both docks still fit.
        let both = WorkspaceGeometry::new(viewport(1280.0, 800.0))
            .with_left(files_panel())
            .with_right(detail_panel(DETAIL_MIN_WIDTH));
        assert!(both
            .dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH)
            .is_docked());
        assert!(both.content_rect().width >= WORKING_AREA_MIN_WIDTH);
    }

    #[test]
    fn files_and_agent_sessions_never_overflow_the_left_side() {
        // Files docks first, then the Agent session panel negotiates the
        // remaining content. At a wide width both fit beside the conversation.
        let outer = WorkspaceGeometry::new(viewport(1440.0, 800.0)).with_left(files_panel());
        let inner = nested(&outer).with_left(sessions_panel());

        assert!(inner
            .dock_or_drawer(DockSide::Left, SESSION_PANEL_WIDTH)
            .is_docked());
        assert_eq!(
            outer.content_rect().width - SESSION_PANEL_WIDTH,
            inner.content_rect().width
        );
        assert!(inner.content_rect().width >= CONVERSATION_MIN_WIDTH);

        // Once Files has taken a share, a normal width cannot keep both the
        // session panel and the conversation minimum.
        let outer =
            WorkspaceGeometry::new(viewport(NARROW_BREAKPOINT, 800.0)).with_left(files_panel());
        let inner = nested(&outer).with_left(sessions_panel());
        assert_eq!(
            inner.dock_or_drawer(DockSide::Left, SESSION_PANEL_WIDTH),
            DockDecision::Drawer(SESSION_PANEL_WIDTH)
        );
    }

    #[test]
    fn detail_and_terminal_shrink_independent_axes() {
        let geometry = WorkspaceGeometry::new(viewport(1280.0, 800.0))
            .with_right(detail_panel(530.0))
            .with_bottom(terminal_panel());

        assert_eq!(
            geometry.dock_or_drawer(DockSide::Bottom, TERMINAL_PANEL_HEIGHT),
            DockDecision::Docked(TERMINAL_PANEL_HEIGHT)
        );
        assert_eq!(
            geometry.content_rect().width,
            1280.0 - SIDEBAR_WIDTH - 530.0
        );
        assert_eq!(
            geometry.content_rect().height,
            800.0 - TOP_BAR_HEIGHT - STATUS_BAR_HEIGHT - TERMINAL_PANEL_HEIGHT
        );
    }

    #[test]
    fn the_bottom_dock_becomes_a_drawer_when_the_route_would_vanish() {
        // A 300 px window leaves only 220 px between the bars: below the
        // terminal minimum plus the working-area minimum, so it floats.
        let geometry =
            WorkspaceGeometry::new(viewport(1280.0, 300.0)).with_bottom(terminal_panel());
        assert_eq!(
            geometry.dock_or_drawer(DockSide::Bottom, TERMINAL_PANEL_HEIGHT),
            DockDecision::Drawer(220.0)
        );
    }

    #[test]
    fn dock_decisions_never_return_a_negative_or_non_finite_size() {
        let geometry = WorkspaceGeometry::new(viewport(1280.0, 800.0)).with_left(PanelSizing::new(
            f32::NAN,
            -10.0,
            f32::INFINITY,
        ));

        for side in [DockSide::Left, DockSide::Right, DockSide::Bottom] {
            let size = geometry.dock_or_drawer(side, f32::NEG_INFINITY).size();
            assert!(size.is_finite());
            assert!(size >= 0.0);
        }
        let size = geometry.dock_or_drawer(DockSide::Left, f32::NAN).size();
        assert!(size.is_finite());
        assert!(size >= 0.0);
    }

    #[test]
    fn the_three_surfaces_fit_together_at_wide_narrow_and_minimum_windows() {
        let sizes = [
            (1920.0, 1080.0),
            (1440.0, 900.0),
            (1280.0, 800.0),
            (NARROW_BREAKPOINT, 800.0),
            (NARROW_BREAKPOINT - 1.0, 600.0),
            (900.0, 600.0),
        ];

        for (width, height) in sizes {
            let base = WorkspaceGeometry::new(viewport(width, height));

            // Files + Terminal + Changes (no right dock): the Files dock and
            // the bottom terminal must leave a working rectangle at or above
            // both floors.
            let files_decision = base
                .with_left(files_panel())
                .dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH);
            if width < NARROW_BREAKPOINT {
                assert!(
                    !files_decision.is_docked(),
                    "{width}x{height}: Files must be a drawer below the breakpoint"
                );
                assert_eq!(files_decision.size(), FILES_PANEL_WIDTH);
            }
            let mut all = base;
            if files_decision.is_docked() {
                assert!(files_decision.size() >= FILES_PANEL_MIN_WIDTH);
                all = all.with_left(PanelSizing::new(
                    files_decision.size(),
                    FILES_PANEL_MIN_WIDTH,
                    f32::MAX,
                ));
            }
            let terminal_decision = all
                .with_bottom(terminal_panel())
                .dock_or_drawer(DockSide::Bottom, TERMINAL_PANEL_HEIGHT);
            assert!(
                terminal_decision.is_docked(),
                "{width}x{height}: the terminal must dock at the minimum window"
            );
            assert!(terminal_decision.size() >= TERMINAL_PANEL_MIN_HEIGHT);
            all = all.with_bottom(PanelSizing::new(
                terminal_decision.size(),
                TERMINAL_PANEL_MIN_HEIGHT,
                f32::MAX,
            ));
            let content = all.content_rect();
            assert!(
                content.width >= WORKING_AREA_MIN_WIDTH,
                "{width}x{height}: working width {}",
                content.width
            );
            assert!(
                content.height >= WORKING_AREA_MIN_HEIGHT,
                "{width}x{height}: working height {}",
                content.height
            );

            // Files + Detail on wide windows: Detail never drops below its
            // minimum and Files falls back to a drawer when both cannot fit.
            let wide = width >= NARROW_BREAKPOINT;
            let detail = detail_panel(DETAIL_MIN_WIDTH);
            let mut probe = base.with_left(files_panel());
            if wide {
                probe = probe.with_right(detail);
            }
            let detail_files = probe.dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH);
            let mut layout = base;
            if wide {
                layout = layout.with_right(detail);
            }
            if detail_files.is_docked() {
                assert!(detail_files.size() >= FILES_PANEL_MIN_WIDTH);
                layout = layout.with_left(PanelSizing::new(
                    detail_files.size(),
                    FILES_PANEL_MIN_WIDTH,
                    f32::MAX,
                ));
            }
            let content = layout.content_rect();
            if wide {
                assert!(
                    content.width >= WORKING_AREA_MIN_WIDTH,
                    "{width}x{height}: Files + Detail left {} px",
                    content.width
                );
                assert!(layout.right.unwrap().clamped_size() >= DETAIL_MIN_WIDTH);
            } else {
                assert!(!detail_files.is_docked());
                assert_eq!(detail_files.size(), FILES_PANEL_WIDTH);
                assert!(content.width >= WORKING_AREA_MIN_WIDTH);
            }

            // Files + Agent Sessions: a second left dock never overflows the
            // conversation minimum.
            let mut outer = base;
            if files_decision.is_docked() {
                outer = outer.with_left(PanelSizing::new(
                    files_decision.size(),
                    FILES_PANEL_MIN_WIDTH,
                    f32::MAX,
                ));
            }
            let inner = nested(&outer);
            let session_decision = inner
                .with_left(sessions_panel())
                .dock_or_drawer(DockSide::Left, SESSION_PANEL_WIDTH);
            if session_decision.is_docked() {
                let mut agent = inner.with_left(PanelSizing::new(
                    session_decision.size(),
                    SESSION_PANEL_MIN_WIDTH,
                    f32::MAX,
                ));
                assert!(session_decision.size() >= SESSION_PANEL_MIN_WIDTH);
                assert!(
                    agent.content_rect().width >= CONVERSATION_MIN_WIDTH,
                    "{width}x{height}: conversation {} px",
                    agent.content_rect().width
                );
                agent = agent.with_bottom(PanelSizing::new(
                    terminal_decision.size(),
                    TERMINAL_PANEL_MIN_HEIGHT,
                    f32::MAX,
                ));
                assert!(agent.content_rect().height >= WORKING_AREA_MIN_HEIGHT);
            } else {
                assert_eq!(session_decision.size(), SESSION_PANEL_WIDTH);
                assert!(inner.content_rect().width >= CONVERSATION_MIN_WIDTH);
            }
        }
    }

    #[test]
    fn the_panel_sizing_model_keeps_a_dragged_choice() {
        let default = files_panel();
        assert!(!default.user_set);
        assert_eq!(default.clamped_size(), FILES_PANEL_WIDTH);

        let dragged = PanelSizing::dragged(1.0, FILES_PANEL_MIN_WIDTH, f32::MAX);
        assert!(dragged.user_set);
        assert_eq!(dragged.clamped_size(), FILES_PANEL_MIN_WIDTH);
    }
}
