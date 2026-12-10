//! Rendering for the shared anchored select popover.
//!
//! Both the conversation session strip and the Agent panel's pre-start model
//! control use [`crate::select::Select`]; keeping the popover here means the
//! anchoring, scrolling, grouping and keyboard hints cannot drift apart.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnyElement, Bounds, Context, Div, Hsla, Pixels, Point, Stateful, Window,
};

use crate::components;
use crate::select::Select;
use crate::theme::Theme;

/// The width of the anchored select list. Wide enough for a model id plus its
/// description, narrow enough to sit inside the detail column.
pub const SELECT_WIDTH: f32 = 280.0;

/// How many rows the select list shows before it scrolls. Shorter menus grow
/// to fit their rows; longer menus are capped here and overflow with a
/// scrollbar.
pub(crate) const SELECT_MAX_VISIBLE_ROWS: usize = 8;

/// Line-height factor used to estimate text height before layout (gpui
/// resolves an unset line height from the font metrics at shape time).
const ESTIMATED_LINE_HEIGHT: f32 = 1.3;

/// The callback a popover row runs with its zero-based row index.
type PickFn<T> = Rc<dyn Fn(&mut T, usize, &mut Window, &mut Context<T>)>;

/// Estimated pixel height of the select popup when it shows at most
/// [`SELECT_MAX_VISIBLE_ROWS`] rows: header, the visible rows with their group
/// headings, and the footer. The popup auto-sizes to its content below this
/// cap, so short menus stay short; longer menus scroll under it.
pub fn content_height(theme: &Theme, select: &Select) -> f32 {
    let label_line = theme.font.xs * ESTIMATED_LINE_HEIGHT;
    let row_line = theme.font.sm * ESTIMATED_LINE_HEIGHT;
    let description_line = theme.font.xs * ESTIMATED_LINE_HEIGHT;
    // A row is at least `controls.min` tall plus its vertical padding; a
    // description adds a second line under the name.
    let row_height = (theme.controls.min + 2.0 * theme.spacing.s1)
        .max(row_line + 1.0 + description_line + 2.0 * theme.spacing.s1);
    let group_heading = theme.spacing.s1 + label_line;
    // Header block: top padding + "SELECT …" label + bottom padding, plus the
    // optional "Current: … (not advertised)" note.
    let mut height = theme.spacing.s2 + label_line + theme.spacing.s1;
    if !select.current_is_advertised() {
        height += label_line;
    }
    let mut previous_group: Option<&str> = None;
    for row in select.rows.iter().take(SELECT_MAX_VISIBLE_ROWS) {
        if row.group.as_deref() != previous_group {
            if row.group.is_some() {
                height += group_heading + 1.0; // rows gap
            }
            previous_group = row.group.as_deref();
        }
        height += row_height + 1.0; // rows gap
    }
    // Footer: border + vertical padding + hint line, plus the popup's border.
    height + 1.0 + 2.0 * theme.spacing.s1 + label_line + 2.0
}

/// Wrap an openable pill so prepaint records its window-space bottom-left for
/// the anchored overlay. The wrapper is zero-impact on the strip's layout.
pub fn anchored_pill(pill: AnyElement, anchor: Rc<Cell<Option<Point<Pixels>>>>) -> AnyElement {
    div()
        .relative()
        .key_context("SessionPill")
        .on_children_prepainted(move |bounds, _window, _cx| {
            if let Some(first) = bounds.first() {
                anchor.set(Some(first.bottom_left()));
            }
        })
        .child(pill)
        .into_any_element()
}

/// The anchored popover listing every value of `select`. It is a child of the
/// owning surface (not the trigger's row) so it paints above other content and
/// never reflows it.
pub fn select_overlay<T: 'static>(
    theme: &Theme,
    select: &Select,
    highlighted: usize,
    surface: Option<Bounds<Pixels>>,
    anchor: Option<Point<Pixels>>,
    cx: &mut Context<T>,
    on_pick: impl Fn(&mut T, usize, &mut Window, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    // The list grows with its row count up to the visible-row cap; longer
    // menus scroll under it. The cap also clamps to the space left in the
    // surface so a long catalogue never spills past it.
    let content_height = content_height(theme, select);
    let (left, top, max_height) = match (surface, anchor) {
        (Some(surface), Some(anchor)) => {
            let max_left =
                (f32::from(surface.size.width) - SELECT_WIDTH - theme.spacing.s2).max(0.0);
            let left = (f32::from(anchor.x - surface.origin.x)).clamp(0.0, max_left);
            let top = (f32::from(anchor.y - surface.origin.y) + theme.spacing.s1).max(0.0);
            let available = f32::from(surface.size.height) - top - theme.spacing.s2;
            let floor = theme.controls.min * 3.0;
            let max_height = available.clamp(floor, content_height.max(floor));
            (left, top, max_height)
        }
        _ => (theme.spacing.s3, 44.0, content_height),
    };
    let on_pick: PickFn<T> = Rc::new(on_pick);
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut previous_group: Option<&str> = None;
    for (index, row) in select.rows.iter().enumerate() {
        if row.group.as_deref() != previous_group {
            if let Some(group) = row.group.as_deref() {
                rows.push(
                    div()
                        .px(px(theme.spacing.s2))
                        .pt(px(theme.spacing.s1))
                        .child(components::section_label(theme, &group.to_uppercase()))
                        .into_any_element(),
                );
            }
            previous_group = row.group.as_deref();
        }
        let selected = row.selected;
        let is_highlighted = index == highlighted;
        let on_pick = on_pick.clone();
        rows.push(
            div()
                .id(("select-row", index))
                .flex()
                .items_start()
                .gap(px(theme.spacing.s1))
                .min_h(px(theme.controls.min))
                .px(px(theme.spacing.s2))
                .py(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .when(is_highlighted, |row| {
                    row.bg(Hsla::from(theme.colors.accent).opacity(0.12))
                        .border_1()
                        .border_color(Hsla::from(theme.colors.accent).opacity(0.55))
                })
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.bg))
                .child(
                    div()
                        .w(px(12.0))
                        .flex_shrink_0()
                        .text_color(theme.colors.accent)
                        .child(if selected { "✓" } else { "" }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(1.0))
                        .child(
                            div()
                                .truncate()
                                .text_color(if selected {
                                    theme.colors.accent
                                } else {
                                    theme.colors.text
                                })
                                .child(row.name.clone()),
                        )
                        .when_some(row.description.clone(), |body, description| {
                            body.child(
                                div()
                                    .text_size(px(theme.font.xs))
                                    .text_color(theme.colors.muted)
                                    .child(description),
                            )
                        }),
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    on_pick(this, index, window, cx);
                }))
                .into_any_element(),
        );
    }

    let current_note = (!select.current_is_advertised())
        .then(|| format!("Current: {} (not advertised)", select.current_name.as_str()));

    div()
        .id("select-menu")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(SELECT_WIDTH))
        .max_h(px(max_height))
        .overflow_y_scroll()
        .occlude()
        .rounded(px(theme.radii.r8))
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.surface)
        .text_size(px(theme.font.sm))
        .text_color(theme.colors.text)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .px(px(theme.spacing.s2))
                .pt(px(theme.spacing.s2))
                .pb(px(theme.spacing.s1))
                .child(components::section_label(
                    theme,
                    &format!("SELECT {}", select.label.to_uppercase()),
                ))
                .when_some(current_note, |header, note| {
                    header.child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(note),
                    )
                }),
        )
        .children(rows)
        .child(
            div()
                .border_t_1()
                .border_color(theme.colors.border)
                .px(px(theme.spacing.s2))
                .py(px(theme.spacing.s1))
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child("↑↓ move · ↵ apply · esc close"),
        )
}
