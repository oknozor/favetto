//! The shared select-list model used by the conversation session strip and the
//! Agent panel's pre-start model control.
//!
//! A [`Select`] is a flattened list of exact values plus the control they apply
//! to. The owning view keeps the open/highlight state in a [`SelectState`] and
//! renders the anchored popover through [`crate::views::select`].

use favetto_wire::model::{
    SessionConfigChoices, SessionConfigKind, SessionConfigOption, SessionModes,
};

/// Which control an open select list edits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SelectTarget {
    /// The session's `SessionModes` snapshot (`agents.set_mode`).
    Modes,
    /// One `SessionConfigKind::Select` option (`agents.set_option`).
    Option(String),
    /// The Agent panel's pre-start model override (`agents.start`).
    AgentModel,
}

/// One advertised value in an open select list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectRow {
    /// The exact value id (or mode id) sent by the set RPC.
    pub value: String,
    /// Human-readable label.
    pub name: String,
    /// Optional agent-provided description.
    pub description: Option<String>,
    /// Group heading rendered before this row, when the agent grouped choices.
    pub group: Option<String>,
    /// Whether this is the value the surface currently reports.
    pub selected: bool,
}

/// A selector flattened into the list of values it advertises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Select {
    /// The control the chosen row is applied to.
    pub target: SelectTarget,
    /// The selector label (`mode`, `model`, `thought_level`, …).
    pub label: String,
    /// The raw current value id.
    pub current_value: String,
    /// The current value's advertised name, or its raw id when it is missing.
    pub current_name: String,
    /// Every advertised value, in the agent's order.
    pub rows: Vec<SelectRow>,
}

impl Select {
    /// Build a selector from its already-flattened rows.
    pub fn new(
        target: SelectTarget,
        label: impl Into<String>,
        current_value: impl Into<String>,
        current_name: impl Into<String>,
        rows: Vec<SelectRow>,
    ) -> Self {
        Self {
            target,
            label: label.into(),
            current_value: current_value.into(),
            current_name: current_name.into(),
            rows,
        }
    }

    /// Flatten `modes`, or `None` when there is nothing to choose.
    pub fn modes(modes: &SessionModes) -> Option<Self> {
        if modes.available_modes.len() < 2 {
            return None;
        }
        let current_value = modes.current_mode_id.clone();
        let rows: Vec<SelectRow> = modes
            .available_modes
            .iter()
            .map(|mode| SelectRow {
                value: mode.id.clone(),
                name: mode.name.clone(),
                description: mode.description.clone(),
                group: None,
                selected: mode.id == current_value,
            })
            .collect();
        let current_name = rows
            .iter()
            .find(|row| row.value == current_value)
            .map(|row| row.name.clone())
            .unwrap_or_else(|| current_value.clone());
        Some(Self::new(
            SelectTarget::Modes,
            "mode",
            current_value,
            current_name,
            rows,
        ))
    }

    /// Flatten a `Select` option, or `None` for booleans, unsupported options
    /// and single-choice lists (those stay read-only pills).
    pub fn option(option: &SessionConfigOption) -> Option<Self> {
        let SessionConfigKind::Select {
            current_value,
            choices,
        } = &option.kind
        else {
            return None;
        };
        if choices.all().len() < 2 {
            return None;
        }
        let rows = select_rows(choices, current_value);
        let current_name = rows
            .iter()
            .find(|row| row.value == *current_value)
            .map(|row| row.name.clone())
            .unwrap_or_else(|| current_value.clone());
        Some(Self::new(
            SelectTarget::Option(option.id.clone()),
            option
                .category
                .clone()
                .unwrap_or_else(|| option.name.clone()),
            current_value.clone(),
            current_name,
            rows,
        ))
    }

    /// Whether the surface still advertises the current value. A stale id stays
    /// visible as its raw value but is never marked as a list row.
    pub fn current_is_advertised(&self) -> bool {
        self.rows.iter().any(|row| row.value == self.current_value)
    }
}

fn select_rows(choices: &SessionConfigChoices, current: &str) -> Vec<SelectRow> {
    let mut rows = Vec::new();
    match choices {
        SessionConfigChoices::Ungrouped { options } => {
            for choice in options {
                rows.push(SelectRow {
                    value: choice.value.clone(),
                    name: choice.name.clone(),
                    description: choice.description.clone(),
                    group: None,
                    selected: choice.value == current,
                });
            }
        }
        SessionConfigChoices::Grouped { groups } => {
            for group in groups {
                for choice in &group.options {
                    rows.push(SelectRow {
                        value: choice.value.clone(),
                        name: choice.name.clone(),
                        description: choice.description.clone(),
                        group: (!group.name.is_empty()).then(|| group.name.clone()),
                        selected: choice.value == current,
                    });
                }
            }
        }
    }
    rows
}

/// One open select list and its keyboard highlight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSelect {
    /// The flattened values and the control they apply to.
    pub select: Select,
    /// Index into [`Select::rows`].
    pub highlighted: usize,
}

/// The open/closed and keyboard state for one select list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectState {
    open: Option<OpenSelect>,
}

impl SelectState {
    /// Whether any select list is open.
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Whether the open list edits `target`.
    pub fn is_open_for(&self, target: &SelectTarget) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| &open.select.target == target)
    }

    /// The open list, if any.
    pub fn select(&self) -> Option<&Select> {
        self.open.as_ref().map(|open| &open.select)
    }

    /// The target of the open list, if any.
    pub fn target(&self) -> Option<&SelectTarget> {
        self.open.as_ref().map(|open| &open.select.target)
    }

    /// Open `select`, highlighting its current row.
    pub fn open(&mut self, select: Select) {
        let highlighted = select.rows.iter().position(|row| row.selected).unwrap_or(0);
        self.open = Some(OpenSelect {
            select,
            highlighted,
        });
    }

    /// Close the list without changing anything.
    pub fn close(&mut self) {
        self.open = None;
    }

    /// Replace the open list's rows with a fresh snapshot of the same target,
    /// keeping the highlight on the same value when it is still advertised.
    pub fn refresh(&mut self, select: Select) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.select.target != select.target {
            return;
        }
        let highlighted_value = open
            .select
            .rows
            .get(open.highlighted)
            .map(|row| row.value.clone());
        open.select = select;
        open.highlighted = highlighted_value
            .and_then(|value| open.select.rows.iter().position(|row| row.value == value))
            .unwrap_or(0)
            .min(open.select.rows.len().saturating_sub(1));
    }

    /// The highlighted row index.
    pub fn highlighted(&self) -> Option<usize> {
        self.open.as_ref().map(|open| open.highlighted)
    }

    /// The highlighted row.
    pub fn highlighted_row(&self) -> Option<&SelectRow> {
        let open = self.open.as_ref()?;
        open.select.rows.get(open.highlighted)
    }

    /// Move the highlight by `delta`, clamped to the advertised rows.
    pub fn move_highlight(&mut self, delta: isize) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        let count = open.select.rows.len();
        if count == 0 {
            return false;
        }
        let next = (open.highlighted as isize + delta).clamp(0, count as isize - 1);
        let next = next as usize;
        if next == open.highlighted {
            return false;
        }
        open.highlighted = next;
        true
    }

    /// Highlight the first advertised row.
    pub fn highlight_first(&mut self) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        if open.highlighted == 0 || open.select.rows.is_empty() {
            return false;
        }
        open.highlighted = 0;
        true
    }

    /// Highlight the last advertised row.
    pub fn highlight_last(&mut self) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        let last = open.select.rows.len().saturating_sub(1);
        if open.select.rows.is_empty() || open.highlighted == last {
            return false;
        }
        open.highlighted = last;
        true
    }

    /// The target and exact value of the highlighted row, ready to send.
    pub fn confirm(&self) -> Option<(SelectTarget, String)> {
        let row = self.highlighted_row()?;
        Some((self.target()?.clone(), row.value.clone()))
    }
}
