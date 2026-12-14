//! Responsive layout decisions for the shell.
//!
//! The design plan asks for `container_query` (docs/design/gpui-client.md §1).
//! The pinned `gpui 0.2.2` build exposes no container-query primitive, so the
//! root container's width is read from the window viewport — which is identical
//! for the full-window shell — behind one named function. `gpui/README.md`
//! records the deviation.

use gpui::{px, Pixels};

use crate::theme::{
    CATALOG_PREVIEW_MIN_WIDTH, CONVERSATION_MIN_WIDTH, DETAIL_MIN_WIDTH, FILES_PANEL_MIN_WIDTH,
    FILES_PANEL_WIDTH, NARROW_BREAKPOINT, SESSION_PANEL_MIN_WIDTH, SESSION_PANEL_WIDTH,
    WORKING_AREA_MIN_WIDTH,
};
use crate::workspace::{
    clamp_horizontal_panel, clamp_left_docked_panel, DockSide, PanelSizing, Size, WorkspaceGeometry,
};

/// The content width left after the fixed navigation rail.
///
/// The layout wrappers keep accepting a viewport width so existing call sites
/// and tests read naturally; the subtraction itself lives in workspace.rs.
fn content_width(viewport_width: f32) -> f32 {
    WorkspaceGeometry::new(Size::new(viewport_width, 0.0))
        .content_rect()
        .width
}

/// Which layout the current width calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutMode {
    /// Sidebar + working list + detail column.
    Wide,
    /// Sidebar + working list; detail is pushed as a page.
    Narrow,
}

/// The shell's container query: compare the available width with the narrow
/// breakpoint. Kept pure so the thresholds are unit-tested.
pub fn container_query(width: Pixels) -> LayoutMode {
    if width < px(NARROW_BREAKPOINT) {
        LayoutMode::Narrow
    } else {
        LayoutMode::Wide
    }
}

/// Clamp a requested detail-column width to the viewport.
///
/// The detail column is the rightmost region, so its cap is
/// `viewport - sidebar - pane gap`: expanding it collapses the working list to
/// the grab gap rather than preserving a fixed list floor. The gap keeps the
/// invisible resize handle (centred on the pane's left border) fully clear of
/// the navigation rail. The lower bound wins if a (narrow) viewport leaves less
/// than `DETAIL_MIN_WIDTH`; the wide layout never reaches that case, but the
/// helper stays total and testable.
#[allow(dead_code)] // Kept for existing call sites and tests; views pass content widths.
pub fn clamp_detail_width(desired: f32, viewport_width: f32) -> f32 {
    clamp_detail_width_for_content(desired, content_width(viewport_width))
}

fn clamp_detail_width_for_content(desired: f32, content_width: f32) -> f32 {
    clamp_horizontal_panel(desired, content_width, DETAIL_MIN_WIDTH)
}

/// The detail column's opening width on a wide window: half of the content
/// region left after the navigation rail, through the same clamp as a drag.
///
/// At the 1120 px breakpoint this is 450 px, at 1280 px it is 530 px and at
/// 1920 px it is 850 px. A narrower window still gets [`DETAIL_MIN_WIDTH`].
pub fn default_detail_width(viewport_width: f32) -> f32 {
    default_detail_width_for_content(content_width(viewport_width))
}

fn default_detail_width_for_content(content_width: f32) -> f32 {
    clamp_detail_width_for_content(content_width / 2.0, content_width)
}

/// The detail column's width and whether the user has chosen it.
///
/// The opening default follows the viewport until the divider is dragged. A
/// drag pins the chosen width for the rest of the session, so normal state
/// updates, route switches and resizes cannot replace it with the default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailWidth {
    width: f32,
    user_set: bool,
}

impl DetailWidth {
    /// Start at half the content region for the initial viewport.
    pub fn new(viewport_width: f32) -> Self {
        Self {
            width: default_detail_width(viewport_width),
            user_set: false,
        }
    }

    /// The width to render.
    pub fn width(self) -> f32 {
        self.width
    }

    /// Fit the stored width to the current viewport.
    ///
    /// Before the first drag this re-derives the half-content default, so the
    /// column grows and shrinks with the window. Afterwards it only clamps the
    /// user's choice to the same min/max bounds, never replaces it.
    #[allow(dead_code)] // Viewport wrapper for callers that do not hold a content rect.
    pub fn fit(self, viewport_width: f32) -> Self {
        self.fit_content(content_width(viewport_width))
    }

    /// Fit the stored width to the shell's current content rectangle.
    pub fn fit_content(self, content_width: f32) -> Self {
        let width = if self.user_set {
            clamp_detail_width_for_content(self.width, content_width)
        } else {
            default_detail_width_for_content(content_width)
        };
        Self { width, ..self }
    }

    /// Apply a divider drag and remember that the width is user-chosen.
    #[allow(dead_code)] // Viewport wrapper for callers that do not hold a content rect.
    pub fn dragged(self, desired: f32, viewport_width: f32) -> Self {
        self.dragged_content(desired, content_width(viewport_width))
    }

    /// Apply a divider drag inside the shell's content rectangle.
    pub fn dragged_content(self, desired: f32, content_width: f32) -> Self {
        Self {
            width: clamp_detail_width_for_content(desired, content_width),
            user_set: true,
        }
    }
}

/// Clamp a requested Catalog source-preview width to the space available.
///
/// `available_width` is the Catalog's content region: the window viewport minus
/// the sidebar. Unlike the detail column there is no third region to its right,
/// so the preview may grow until only [`PANE_MIN_GAP`] is left for the
/// definition list — the same grab gap that keeps its resize handle clear.
pub fn clamp_catalog_preview_width(desired: f32, available_width: f32) -> f32 {
    clamp_horizontal_panel(desired, available_width, CATALOG_PREVIEW_MIN_WIDTH)
}

/// The Catalog source preview's opening width: half of the content region left
/// after the navigation rail, through the same clamp as a drag.
///
/// At the 1120 px breakpoint this is 450 px, at 1280 px it is 530 px and at
/// 1920 px it is 850 px. A narrower window still gets
/// [`CATALOG_PREVIEW_MIN_WIDTH`].
pub fn default_catalog_preview_width(viewport_width: f32) -> f32 {
    default_catalog_preview_width_for_content(content_width(viewport_width))
}

fn default_catalog_preview_width_for_content(content_width: f32) -> f32 {
    clamp_catalog_preview_width(content_width / 2.0, content_width)
}

/// The Catalog source preview's width and whether the user has chosen it.
///
/// The opening default follows the viewport until the divider is dragged. A
/// drag pins the chosen width for the rest of the session, so normal state
/// updates, catalog refreshes and definition selection cannot replace it with
/// the default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CatalogPreviewWidth {
    width: f32,
    user_set: bool,
}

impl CatalogPreviewWidth {
    /// Start at half the content region for the initial viewport.
    pub fn new(viewport_width: f32) -> Self {
        Self {
            width: default_catalog_preview_width(viewport_width),
            user_set: false,
        }
    }

    /// The width to render.
    pub fn width(self) -> f32 {
        self.width
    }

    /// Fit the stored width to the current viewport.
    ///
    /// Before the first drag this re-derives the half-content default, so the
    /// preview grows and shrinks with the window. Afterwards it only clamps the
    /// user's choice to the same min/max bounds, never replaces it.
    #[allow(dead_code)] // Viewport wrapper for callers that do not hold a content rect.
    pub fn fit(self, viewport_width: f32) -> Self {
        self.fit_content(content_width(viewport_width))
    }

    /// Fit the stored width to the shell's current content rectangle.
    pub fn fit_content(self, content_width: f32) -> Self {
        let width = if self.user_set {
            clamp_catalog_preview_width(self.width, content_width)
        } else {
            default_catalog_preview_width_for_content(content_width)
        };
        Self { width, ..self }
    }

    /// Apply a divider drag and remember that the width is user-chosen.
    #[allow(dead_code)] // Viewport wrapper for callers that do not hold a content rect.
    pub fn dragged(self, desired: f32, viewport_width: f32) -> Self {
        self.dragged_content(desired, content_width(viewport_width))
    }

    /// Apply a divider drag inside the shell's content rectangle.
    pub fn dragged_content(self, desired: f32, content_width: f32) -> Self {
        Self {
            width: clamp_catalog_preview_width(desired, content_width),
            user_set: true,
        }
    }
}

/// Clamp a requested left-docked Files panel width.
///
/// `available_width` is the workspace content region beside the navigation
/// rail. The panel grows from the left edge, so its cap leaves
/// [`WORKING_AREA_MIN_WIDTH`] for the route plus [`PANE_MIN_GAP`] for the
/// invisible divider handle.
pub fn clamp_files_panel_width(desired: f32, available_width: f32) -> f32 {
    clamp_left_docked_panel(
        desired,
        available_width,
        FILES_PANEL_MIN_WIDTH,
        WORKING_AREA_MIN_WIDTH,
    )
}

/// Whether the Files panel can be docked beside a usable working area.
///
/// Below the narrow breakpoint, or when the leftover content would be narrower
/// than [`WORKING_AREA_MIN_WIDTH`], the shell renders the panel as an overlay
/// drawer instead.
#[allow(dead_code)] // Kept as the pure predicate next to the other dock helpers.
pub fn files_panel_docked(viewport_width: f32) -> bool {
    let geometry = WorkspaceGeometry::new(Size::new(viewport_width, 0.0)).with_left(
        PanelSizing::new(FILES_PANEL_WIDTH, FILES_PANEL_MIN_WIDTH, f32::MAX),
    );
    geometry
        .dock_or_drawer(DockSide::Left, FILES_PANEL_WIDTH)
        .is_docked()
}

/// The Files panel's width and whether the user has chosen it.
///
/// Unlike the reading panes, the Files panel opens at a fixed comfortable width
/// rather than half the content region; a resize only clamps it. A drag pins
/// the chosen width for the session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilesPanelWidth {
    width: f32,
    user_set: bool,
}

impl Default for FilesPanelWidth {
    fn default() -> Self {
        Self::new(FILES_PANEL_WIDTH)
    }
}

impl FilesPanelWidth {
    /// Start at the default width (or a caller-supplied minimum).
    pub fn new(width: f32) -> Self {
        Self {
            width: if width.is_finite() {
                width.max(FILES_PANEL_MIN_WIDTH)
            } else {
                FILES_PANEL_WIDTH
            },
            user_set: false,
        }
    }

    /// The width to render.
    pub fn width(self) -> f32 {
        self.width
    }

    /// Whether the width came from a divider drag.
    #[allow(dead_code)] // Exercised by the pure model tests.
    pub fn user_set(self) -> bool {
        self.user_set
    }

    /// Fit the stored width to the current content region.
    pub fn fit_content(self, available_width: f32) -> Self {
        Self {
            width: clamp_files_panel_width(self.width, available_width),
            ..self
        }
    }

    /// Apply a divider drag and remember that the width is user-chosen.
    pub fn dragged_content(self, desired: f32, available_width: f32) -> Self {
        Self {
            width: clamp_files_panel_width(desired, available_width),
            user_set: true,
        }
    }
}

/// Clamp a requested left-docked session panel width.
///
/// `available_width` is the Agent body's content region (the viewport minus the
/// navigation rail). The panel grows from the left edge, so its cap leaves
/// [`CONVERSATION_MIN_WIDTH`] for the conversation plus [`PANE_MIN_GAP`] for the
/// invisible divider handle. A viewport too small to honour both floors keeps
/// the panel at its own minimum; it is rendered as a drawer at that size.
pub fn clamp_session_panel_width(desired: f32, available_width: f32) -> f32 {
    clamp_left_docked_panel(
        desired,
        available_width,
        SESSION_PANEL_MIN_WIDTH,
        CONVERSATION_MIN_WIDTH,
    )
}

/// Whether the session panel can be docked beside a usable conversation.
///
/// Below the narrow breakpoint, or when the leftover conversation column would
/// be narrower than [`CONVERSATION_MIN_WIDTH`], the view renders the panel as an
/// overlay drawer instead.
#[allow(dead_code)] // Kept for the existing viewport-based callers and tests.
pub fn session_panel_docked(viewport_width: f32) -> bool {
    let geometry = WorkspaceGeometry::new(Size::new(viewport_width, 0.0)).with_left(
        PanelSizing::new(SESSION_PANEL_WIDTH, SESSION_PANEL_MIN_WIDTH, f32::MAX),
    );
    geometry
        .dock_or_drawer(DockSide::Left, SESSION_PANEL_WIDTH)
        .is_docked()
}

/// The widest the shortcut sheet grows on a large window.
pub const SHORTCUT_SHEET_MAX_WIDTH: f32 = 640.0;

/// Breathing room between the shortcut sheet and the window edge.
pub const SHORTCUT_SHEET_GUTTER: f32 = 24.0;

/// Below this sheet width the shortcut groups stack into one column.
///
/// This is the panel width, not the viewport: a window narrower than
/// [`SHORTCUT_SHEET_MAX_WIDTH`] plus two gutters already produces a narrower
/// sheet even before the window drops below the breakpoint itself.
pub const SHORTCUT_SHEET_SINGLE_COLUMN_WIDTH: f32 = 560.0;

/// The size and column count of the shortcut sheet for a viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShortcutSheetLayout {
    /// The panel width, capped by the viewport minus a gutter on each side.
    pub width: f32,
    /// The panel height ceiling, leaving a gutter above and below.
    pub max_height: f32,
    /// `2` side by side, or `1` when the panel is too narrow.
    pub columns: usize,
}

/// Bound the shortcut sheet to the viewport.
///
/// The sheet never grows wider than [`SHORTCUT_SHEET_MAX_WIDTH`] or taller than
/// the space left after a [`SHORTCUT_SHEET_GUTTER`] on every side. The panel
/// width also decides the column count so a narrow window reflows instead of
/// crushing labels against their keycaps.
pub fn shortcut_sheet_layout(viewport_width: f32, viewport_height: f32) -> ShortcutSheetLayout {
    let gutter = 2.0 * SHORTCUT_SHEET_GUTTER;
    let width = (viewport_width - gutter).clamp(0.0, SHORTCUT_SHEET_MAX_WIDTH);
    let max_height = (viewport_height - gutter).max(0.0);
    let columns = if width < SHORTCUT_SHEET_SINGLE_COLUMN_WIDTH {
        1
    } else {
        2
    };

    ShortcutSheetLayout {
        width,
        max_height,
        columns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{PANE_MIN_GAP, SIDEBAR_WIDTH};

    #[test]
    fn the_detail_column_breaks_below_the_narrow_threshold() {
        assert_eq!(
            container_query(px(NARROW_BREAKPOINT - 1.0)),
            LayoutMode::Narrow
        );
        assert_eq!(container_query(px(900.0)), LayoutMode::Narrow);
        assert_eq!(container_query(px(NARROW_BREAKPOINT)), LayoutMode::Wide);
        assert_eq!(container_query(px(1280.0)), LayoutMode::Wide);
    }

    #[test]
    fn the_detail_column_opens_at_half_the_content_width() {
        // The examples from the issue: a wide window no longer opens at a fixed
        // 360 px, and the default is exactly half of the content region.
        assert_eq!(default_detail_width(NARROW_BREAKPOINT), 450.0);
        assert_eq!(default_detail_width(1280.0), 530.0);
        assert_eq!(default_detail_width(1440.0), 610.0);
        assert_eq!(default_detail_width(1920.0), 850.0);

        // A window too small for half the content still gets a readable pane.
        assert_eq!(default_detail_width(400.0), DETAIL_MIN_WIDTH);
    }

    #[test]
    fn detail_width_clamps_to_the_viewport_and_the_grab_gap() {
        use crate::theme::RESIZE_HANDLE;

        // A normal requested width survives on a wide window.
        assert_eq!(clamp_detail_width(530.0, 1280.0), 530.0);

        // The lower token bound wins for a too-small request.
        assert_eq!(clamp_detail_width(1.0, 1280.0), DETAIL_MIN_WIDTH);

        // There is no fixed ceiling: a wide viewport lets the detail column
        // grow until only the grab gap is left beside the sidebar.
        assert_eq!(
            clamp_detail_width(10_000.0, 1920.0),
            1920.0 - SIDEBAR_WIDTH - PANE_MIN_GAP
        );

        // A narrower viewport caps the detail the same way.
        assert_eq!(
            clamp_detail_width(10_000.0, 1280.0),
            1280.0 - SIDEBAR_WIDTH - PANE_MIN_GAP
        );

        // The gap never drops below the handle's width, so the divider stays
        // grabbable against the navigation rail.
        let expanded = clamp_detail_width(10_000.0, 1920.0);
        let gap = 1920.0 - SIDEBAR_WIDTH - expanded;
        assert_eq!(gap, PANE_MIN_GAP);
        assert!(gap >= RESIZE_HANDLE);

        // A tiny viewport still leaves the detail readable.
        assert_eq!(clamp_detail_width(10_000.0, 400.0), DETAIL_MIN_WIDTH);

        // At the breakpoint the whole content region is available to the pane.
        assert_eq!(
            clamp_detail_width(10_000.0, NARROW_BREAKPOINT),
            NARROW_BREAKPOINT - SIDEBAR_WIDTH - PANE_MIN_GAP
        );
    }

    #[test]
    fn the_detail_default_follows_the_viewport_until_the_user_drags() {
        let initial = DetailWidth::new(1280.0);
        assert_eq!(initial.width(), 530.0);

        // No drag yet: a resize re-derives the default.
        let wider = initial.fit(1920.0);
        assert_eq!(wider.width(), 850.0);
        assert_eq!(wider.fit(NARROW_BREAKPOINT).width(), 450.0);

        // A drag pins the chosen width across later resizes.
        let dragged = wider.dragged(700.0, 1920.0);
        assert_eq!(dragged.width(), 700.0);
        assert_eq!(dragged.fit(1280.0).width(), 700.0);

        // A resize a drag cannot fit clamps it, but keeps it user-chosen.
        let narrowed = dragged.fit(900.0);
        assert_eq!(narrowed.width(), 900.0 - SIDEBAR_WIDTH - PANE_MIN_GAP);
        assert_eq!(narrowed.fit(1920.0).width(), narrowed.width());

        // Dragging to the floor still counts as a user choice.
        let pinned = DetailWidth::new(1280.0).dragged(1.0, 1280.0);
        assert_eq!(pinned.width(), DETAIL_MIN_WIDTH);
        assert_eq!(pinned.fit(1920.0).width(), DETAIL_MIN_WIDTH);
    }

    #[test]
    fn the_catalog_preview_opens_at_half_the_content_width() {
        // The examples from the issue: the preview no longer opens at a fixed
        // 350 px, and the default is exactly half of the content region.
        assert_eq!(default_catalog_preview_width(NARROW_BREAKPOINT), 450.0);
        assert_eq!(default_catalog_preview_width(1280.0), 530.0);
        assert_eq!(default_catalog_preview_width(1440.0), 610.0);
        assert_eq!(default_catalog_preview_width(1920.0), 850.0);

        // A window too small for half the content still gets a readable pane.
        assert_eq!(
            default_catalog_preview_width(400.0),
            CATALOG_PREVIEW_MIN_WIDTH
        );
    }

    #[test]
    fn catalog_preview_width_clamps_to_the_available_width_and_the_grab_gap() {
        use crate::theme::RESIZE_HANDLE;

        // A normal requested width survives on a wide content region.
        assert_eq!(
            clamp_catalog_preview_width(530.0, 1280.0 - SIDEBAR_WIDTH),
            530.0
        );

        // The lower token bound wins for a too-small request.
        assert_eq!(
            clamp_catalog_preview_width(1.0, 1280.0 - SIDEBAR_WIDTH),
            CATALOG_PREVIEW_MIN_WIDTH
        );

        // There is no fixed ceiling: the preview grows until only the grab gap
        // is left for the definition list.
        assert_eq!(
            clamp_catalog_preview_width(10_000.0, 1920.0 - SIDEBAR_WIDTH),
            1920.0 - SIDEBAR_WIDTH - PANE_MIN_GAP
        );

        // A narrower content region caps the preview the same way.
        let available = 1280.0 - SIDEBAR_WIDTH;
        assert_eq!(
            clamp_catalog_preview_width(10_000.0, available),
            available - PANE_MIN_GAP
        );

        // The gap never drops below the handle's width.
        let expanded = clamp_catalog_preview_width(10_000.0, 1920.0 - SIDEBAR_WIDTH);
        let gap = 1920.0 - SIDEBAR_WIDTH - expanded;
        assert_eq!(gap, PANE_MIN_GAP);
        assert!(gap >= RESIZE_HANDLE);

        // A tiny viewport still leaves the preview readable.
        assert_eq!(
            clamp_catalog_preview_width(10_000.0, 400.0 - SIDEBAR_WIDTH),
            CATALOG_PREVIEW_MIN_WIDTH
        );
    }

    #[test]
    fn the_catalog_preview_default_follows_the_viewport_until_the_user_drags() {
        let initial = CatalogPreviewWidth::new(1280.0);
        assert_eq!(initial.width(), 530.0);

        // No drag yet: a resize re-derives the default.
        let wider = initial.fit(1920.0);
        assert_eq!(wider.width(), 850.0);
        assert_eq!(wider.fit(NARROW_BREAKPOINT).width(), 450.0);

        // A drag pins the chosen width across later resizes.
        let dragged = wider.dragged(700.0, 1920.0);
        assert_eq!(dragged.width(), 700.0);
        assert_eq!(dragged.fit(1280.0).width(), 700.0);

        // A resize a drag cannot fit clamps it, but keeps it user-chosen.
        let narrowed = dragged.fit(900.0);
        assert_eq!(narrowed.width(), 900.0 - SIDEBAR_WIDTH - PANE_MIN_GAP);
        assert_eq!(narrowed.fit(1920.0).width(), narrowed.width());

        // Dragging to the floor still counts as a user choice.
        let pinned = CatalogPreviewWidth::new(1280.0).dragged(1.0, 1280.0);
        assert_eq!(pinned.width(), CATALOG_PREVIEW_MIN_WIDTH);
        assert_eq!(pinned.fit(1920.0).width(), CATALOG_PREVIEW_MIN_WIDTH);
    }

    #[test]
    fn session_panel_width_clamps_at_the_minimum_and_narrow_breakpoint() {
        use crate::theme::SESSION_PANEL_WIDTH;

        // The default survives on a normal wide window.
        assert_eq!(
            clamp_session_panel_width(SESSION_PANEL_WIDTH, 1280.0 - SIDEBAR_WIDTH),
            SESSION_PANEL_WIDTH
        );

        // A too-small request keeps the panel readable.
        assert_eq!(
            clamp_session_panel_width(1.0, 1280.0 - SIDEBAR_WIDTH),
            SESSION_PANEL_MIN_WIDTH
        );

        // The widest panel leaves the conversation minimum and the grab gap.
        assert_eq!(
            clamp_session_panel_width(10_000.0, 1280.0 - SIDEBAR_WIDTH),
            1280.0 - SIDEBAR_WIDTH - PANE_MIN_GAP - CONVERSATION_MIN_WIDTH
        );

        // At the wide breakpoint the default still fits beside the conversation.
        assert_eq!(
            clamp_session_panel_width(SESSION_PANEL_WIDTH, NARROW_BREAKPOINT - SIDEBAR_WIDTH),
            SESSION_PANEL_WIDTH
        );
        assert_eq!(
            clamp_session_panel_width(10_000.0, NARROW_BREAKPOINT - SIDEBAR_WIDTH),
            NARROW_BREAKPOINT - SIDEBAR_WIDTH - PANE_MIN_GAP - CONVERSATION_MIN_WIDTH
        );

        // A tiny viewport clamps to the panel minimum; the view drawer fallback
        // keeps it from squeezing the conversation.
        assert_eq!(
            clamp_session_panel_width(10_000.0, 400.0 - SIDEBAR_WIDTH),
            SESSION_PANEL_MIN_WIDTH
        );
    }

    #[test]
    fn the_session_panel_docks_only_when_the_conversation_stays_usable() {
        assert!(session_panel_docked(1280.0));
        assert!(session_panel_docked(NARROW_BREAKPOINT));
        assert!(!session_panel_docked(NARROW_BREAKPOINT - 1.0));
        assert!(!session_panel_docked(400.0));
    }

    #[test]
    fn files_panel_width_clamps_and_keeps_a_dragged_choice() {
        // The default is the documented 280 px on a normal window.
        let default = FilesPanelWidth::default();
        assert_eq!(default.width(), FILES_PANEL_WIDTH);
        assert!(!default.user_set());

        // The panel never squeezes the working area below its minimum.
        assert_eq!(
            clamp_files_panel_width(10_000.0, 1280.0 - SIDEBAR_WIDTH),
            1280.0 - SIDEBAR_WIDTH - PANE_MIN_GAP - WORKING_AREA_MIN_WIDTH
        );
        // A tiny request stays readable.
        assert_eq!(
            clamp_files_panel_width(1.0, 1280.0 - SIDEBAR_WIDTH),
            FILES_PANEL_MIN_WIDTH
        );

        let dragged = default.dragged_content(320.0, 1280.0 - SIDEBAR_WIDTH);
        assert_eq!(dragged.width(), 320.0);
        assert!(dragged.user_set());
        // A resize only clamps the user's choice; it never replaces it with
        // the default.
        assert_eq!(dragged.fit_content(600.0).width(), FILES_PANEL_MIN_WIDTH);
        assert_eq!(dragged.fit_content(1920.0).width(), 320.0);
    }

    #[test]
    fn the_files_panel_docks_only_beside_a_usable_working_area() {
        assert!(files_panel_docked(1280.0));
        assert!(files_panel_docked(NARROW_BREAKPOINT));
        assert!(!files_panel_docked(NARROW_BREAKPOINT - 1.0));
        assert!(!files_panel_docked(900.0));
    }

    #[test]
    fn the_shortcut_sheet_stays_inside_a_large_and_a_minimum_window() {
        // The documented default remains the previous 640 px two-column panel,
        // and an 800 px-tall window has room to spare below the 24 px gutters.
        let large = shortcut_sheet_layout(1280.0, 800.0);
        assert_eq!(large.width, SHORTCUT_SHEET_MAX_WIDTH);
        assert_eq!(large.max_height, 800.0 - 2.0 * SHORTCUT_SHEET_GUTTER);
        assert_eq!(large.columns, 2);

        // At the supported 900x600 minimum the sheet still fits with a gutter
        // on each edge instead of being centered past both of them.
        let minimum = shortcut_sheet_layout(900.0, 600.0);
        assert_eq!(minimum.width, SHORTCUT_SHEET_MAX_WIDTH);
        assert_eq!(minimum.max_height, 600.0 - 2.0 * SHORTCUT_SHEET_GUTTER);
        assert!(minimum.width < 900.0 - SHORTCUT_SHEET_GUTTER);
        assert!(minimum.max_height < 600.0);

        // A capped panel still leaves at least the gutter free on both sides,
        // and the height ceiling leaves exactly one gutter above and below.
        assert!(large.width + 2.0 * SHORTCUT_SHEET_GUTTER <= 1280.0);
        assert_eq!(large.max_height + 2.0 * SHORTCUT_SHEET_GUTTER, 800.0);
    }

    #[test]
    fn the_shortcut_sheet_shrinks_and_reflows_below_the_column_breakpoint() {
        // A forced/tiled window narrower than the sheet: the panel follows the
        // available width and the paired groups become one column.
        let narrow = shortcut_sheet_layout(500.0, 600.0);
        assert_eq!(narrow.width, 500.0 - 2.0 * SHORTCUT_SHEET_GUTTER);
        assert_eq!(narrow.columns, 1);

        // The transition is measured on the panel width: 559 px is still one
        // column, 560 px has room for two.
        let one_column = shortcut_sheet_layout(
            SHORTCUT_SHEET_SINGLE_COLUMN_WIDTH + 2.0 * SHORTCUT_SHEET_GUTTER - 1.0,
            600.0,
        );
        assert_eq!(one_column.width, SHORTCUT_SHEET_SINGLE_COLUMN_WIDTH - 1.0);
        assert_eq!(one_column.columns, 1);

        let two_columns = shortcut_sheet_layout(
            SHORTCUT_SHEET_SINGLE_COLUMN_WIDTH + 2.0 * SHORTCUT_SHEET_GUTTER,
            600.0,
        );
        assert_eq!(two_columns.width, SHORTCUT_SHEET_SINGLE_COLUMN_WIDTH);
        assert_eq!(two_columns.columns, 2);

        // A viewport smaller than the gutter itself never yields a negative
        // size, so layout maths cannot overflow the window in either axis.
        let tiny = shortcut_sheet_layout(10.0, 10.0);
        assert_eq!(tiny.width, 0.0);
        assert_eq!(tiny.max_height, 0.0);
        assert_eq!(tiny.columns, 1);
    }
}
