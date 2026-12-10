//! The Agent panel's persistent session-history model.
//!
//! The panel is a pure merge of the live/retained `agents.list` sessions and the
//! on-demand `agents.history` records. It never starts, closes or replaces a
//! session: choosing a row only asks the caller to attach (`agents.attach`) or
//! load (`agents.load`) the explicitly selected Favetto-local id.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use favetto_wire::model::{
    AgentLoadState, AgentSessionHistoryEntry, AgentSessionInfo, AgentSessionState, Task,
};
use favetto_wire::Timestamp;

/// The lifecycle label shown for one menu row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuState {
    /// A live process is available to attach to.
    Active,
    /// A restore/launch is still in flight.
    Loading,
    /// The session ended and may be loaded.
    Ended,
    /// The launch, load or agent failed.
    Failed,
    /// The record cannot be opened (missing ACP id or unavailable agent).
    Unsupported,
}

/// What choosing one row does. Never `agents.start` or `agents.close`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuAction {
    /// Reattach the live/retained in-process session.
    Attach,
    /// Restore an ended, loadable session by its Favetto-local id.
    Load,
    /// The row is informational; it cannot be opened.
    None,
}

/// Which heading a row belongs under in the session panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuSection {
    /// A live or retained `agents.list` session.
    Live,
    /// A durable `agents.history` record.
    History,
}

impl SessionMenuSection {
    /// The heading shown above this section's rows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::History => "History",
        }
    }
}

/// One row in the Agent panel's session history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMenuRow {
    /// Favetto-local routing key, never the provider's ACP id.
    pub id: String,
    /// Configured agent that owns the session.
    pub agent: String,
    /// Agent-reported title, when it reported one.
    pub title: Option<String>,
    /// Working directory, when known.
    pub cwd: Option<PathBuf>,
    /// Human-readable linked task name/id, when task-backed.
    pub task: Option<String>,
    /// Lifecycle label.
    pub state: SessionMenuState,
    /// What choosing the row does.
    pub action: SessionMenuAction,
    /// Why the row cannot be opened, when it cannot.
    pub detail: Option<String>,
    /// Whether the session is waiting for the user.
    pub awaiting_input: bool,
    /// Whether this is the conversation currently on screen.
    pub current: bool,
    /// Whether the row came from the live roster or durable history.
    pub section: SessionMenuSection,
    /// The durable record's last update, when this row has one.
    pub updated_at: Option<Timestamp>,
}

/// One rendered section of the session panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMenuGroup<'a> {
    /// The heading for this group.
    pub section: SessionMenuSection,
    /// The row's position in the merged list plus the row itself.
    pub rows: Vec<(usize, &'a SessionMenuRow)>,
}

impl SessionMenuGroup<'_> {
    /// How many rows the heading count shows.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.rows.len()
    }
}

impl SessionMenuRow {
    /// Whether the row can become the displayed conversation.
    pub fn selectable(&self) -> bool {
        !self.current && self.action != SessionMenuAction::None
    }

    /// The short lifecycle label.
    pub fn state_label(&self) -> &'static str {
        if self.current {
            return "current";
        }
        if self.awaiting_input {
            return "awaiting input";
        }
        match self.state {
            SessionMenuState::Active => "running",
            SessionMenuState::Loading => "loading",
            SessionMenuState::Ended => "ended",
            SessionMenuState::Failed => "failed",
            SessionMenuState::Unsupported => "cannot load",
        }
    }

    /// The primary label. It never exposes the raw Favetto-local session id.
    pub fn display_title(&self) -> String {
        if let Some(title) = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            return title.to_string();
        }
        match self.cwd.as_deref().and_then(repo_label) {
            Some(repo) => format!("{} · {repo}", self.agent),
            None => self.agent.clone(),
        }
    }

    /// The secondary metadata line.
    pub fn location_label(&self) -> Option<String> {
        self.cwd
            .as_deref()
            .map(|cwd| cwd.display().to_string())
            .filter(|cwd| !cwd.is_empty())
    }

    /// When the durable record was last updated, using the shared formatter.
    pub fn updated_label(&self) -> Option<String> {
        self.updated_at
            .map(|updated| format!("updated {}", crate::schedules::short_datetime(updated)))
    }

    /// Why Enter/click cannot open this row.
    pub fn blocked_reason(&self) -> Option<String> {
        if self.current {
            return Some("This session is already open.".to_string());
        }
        match self.action {
            SessionMenuAction::None => {
                Some(self.detail.clone().unwrap_or_else(|| match self.state {
                    SessionMenuState::Loading => {
                        "This session is still loading; wait for it to finish.".to_string()
                    }
                    SessionMenuState::Failed => {
                        "This session failed and cannot be loaded.".to_string()
                    }
                    SessionMenuState::Unsupported => "This session cannot be restored.".to_string(),
                    SessionMenuState::Active | SessionMenuState::Ended => {
                        "This session cannot be opened.".to_string()
                    }
                }))
            }
            SessionMenuAction::Attach | SessionMenuAction::Load => None,
        }
    }
}

fn repo_label(cwd: &Path) -> Option<String> {
    cwd.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let text = cwd.display().to_string();
            (!text.is_empty()).then_some(text)
        })
}

fn task_label(task_id: &str, tasks: &HashMap<String, &Task>) -> String {
    tasks
        .get(task_id)
        .map(|task| task.name.clone())
        .unwrap_or_else(|| format!("task {task_id}"))
}

fn row_from_live(
    session: &AgentSessionInfo,
    title: Option<String>,
    cwd: Option<PathBuf>,
    updated_at: Option<Timestamp>,
    tasks: &HashMap<String, &Task>,
    current: Option<&str>,
) -> SessionMenuRow {
    let (state, action, detail) = if session.load_state == AgentLoadState::Failed {
        (
            SessionMenuState::Failed,
            SessionMenuAction::None,
            session.load_error.clone(),
        )
    } else if session.load_state == AgentLoadState::Loading {
        (SessionMenuState::Loading, SessionMenuAction::None, None)
    } else if session.running {
        (SessionMenuState::Active, SessionMenuAction::Attach, None)
    } else {
        (SessionMenuState::Ended, SessionMenuAction::Attach, None)
    };
    SessionMenuRow {
        id: session.id.clone(),
        agent: session.agent.clone(),
        title,
        cwd,
        task: session
            .task_id
            .as_deref()
            .map(|task_id| task_label(task_id, tasks)),
        state,
        action,
        detail,
        awaiting_input: session.awaiting_input.is_some(),
        current: current == Some(session.id.as_str()),
        section: SessionMenuSection::Live,
        updated_at,
    }
}

fn row_from_history(
    entry: &AgentSessionHistoryEntry,
    tasks: &HashMap<String, &Task>,
    current: Option<&str>,
) -> SessionMenuRow {
    let (state, action, detail) = match entry.state {
        AgentSessionState::Active => (SessionMenuState::Active, SessionMenuAction::Attach, None),
        AgentSessionState::Loading => (SessionMenuState::Loading, SessionMenuAction::None, None),
        AgentSessionState::Ended if entry.loadable => {
            (SessionMenuState::Ended, SessionMenuAction::Load, None)
        }
        AgentSessionState::Ended => (
            SessionMenuState::Unsupported,
            SessionMenuAction::None,
            entry.load_error.clone(),
        ),
        AgentSessionState::Failed => (
            SessionMenuState::Failed,
            SessionMenuAction::None,
            entry.load_error.clone(),
        ),
    };
    SessionMenuRow {
        id: entry.id.clone(),
        agent: entry.agent.clone(),
        title: entry.title.clone(),
        cwd: Some(entry.cwd.clone()),
        task: entry
            .task_id
            .as_deref()
            .map(|task_id| task_label(task_id, tasks)),
        state,
        action,
        detail,
        awaiting_input: false,
        current: current == Some(entry.id.as_str()),
        section: SessionMenuSection::History,
        updated_at: Some(entry.updated_at),
    }
}

/// Merge live/retained sessions first, then durable history newest first.
///
/// A history row already present in `agents.list` is not duplicated. The
/// daemon's history order is preserved.
pub fn merge_rows(
    live: &[AgentSessionInfo],
    history: &[AgentSessionHistoryEntry],
    tasks: &[Task],
    current: Option<&str>,
) -> Vec<SessionMenuRow> {
    let task_names: HashMap<String, &Task> = tasks
        .iter()
        .map(|task| (task.id.to_string(), task))
        .collect();
    let titles: HashMap<&str, &str> = history
        .iter()
        .filter_map(|entry| {
            entry
                .title
                .as_deref()
                .map(|title| (entry.id.as_str(), title))
        })
        .collect();
    let cwds: HashMap<&str, &PathBuf> = history
        .iter()
        .map(|entry| (entry.id.as_str(), &entry.cwd))
        .collect();
    let updated: HashMap<&str, Timestamp> = history
        .iter()
        .map(|entry| (entry.id.as_str(), entry.updated_at))
        .collect();
    let live_ids: HashSet<&str> = live.iter().map(|session| session.id.as_str()).collect();

    let mut rows: Vec<SessionMenuRow> = live
        .iter()
        .map(|session| {
            row_from_live(
                session,
                titles
                    .get(session.id.as_str())
                    .map(|title| title.to_string()),
                cwds.get(session.id.as_str()).map(|cwd| (*cwd).clone()),
                updated.get(session.id.as_str()).copied(),
                &task_names,
                current,
            )
        })
        .collect();
    rows.extend(
        history
            .iter()
            .filter(|entry| !live_ids.contains(entry.id.as_str()))
            .map(|entry| row_from_history(entry, &task_names, current)),
    );
    rows
}

/// Split the merged rows into the **Live** and **History** headings.
///
/// The merged list stays the single ordering source; grouping only partitions
/// it, so the highlighted index and the attach/load target never diverge.
pub fn groups(rows: &[SessionMenuRow]) -> Vec<SessionMenuGroup<'_>> {
    [SessionMenuSection::Live, SessionMenuSection::History]
        .into_iter()
        .filter_map(|section| {
            let rows: Vec<(usize, &SessionMenuRow)> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.section == section)
                .collect();
            (!rows.is_empty()).then_some(SessionMenuGroup { section, rows })
        })
        .collect()
}

/// The session panel's visibility, highlight and history cache.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMenu {
    /// Whether the panel is visible.
    open: bool,
    /// Whether the first layout has chosen the wide/narrow default yet.
    initialized: bool,
    /// The highlighted row index.
    highlighted: usize,
    /// The last `agents.history` result. Kept while a refresh is in flight.
    pub history: Vec<AgentSessionHistoryEntry>,
    /// Whether an `agents.history` read is in flight.
    pub history_loading: bool,
    /// The last history failure, shown inline.
    pub history_error: Option<String>,
}

impl SessionMenu {
    /// Whether the panel is visible.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The highlighted row index.
    pub fn highlighted(&self) -> usize {
        self.highlighted
    }

    /// Apply the first layout's default: visible on wide windows, closed as a
    /// narrow drawer. Returns whether this call opened the panel, so the caller
    /// can fetch history. The user's later toggle wins for the client session.
    pub fn apply_layout_default(&mut self, wide: bool) -> bool {
        if self.initialized {
            return false;
        }
        self.initialized = true;
        if !wide {
            return false;
        }
        self.open = true;
        true
    }

    /// Open the panel and request a fresh history read from the caller.
    pub fn open(&mut self) {
        self.initialized = true;
        self.open = true;
        self.begin_history_load();
    }

    /// Close the panel without changing the conversation.
    pub fn close(&mut self) {
        self.initialized = true;
        self.open = false;
    }

    /// Begin a history read while keeping any previous rows visible.
    pub fn begin_history_load(&mut self) {
        self.history_loading = true;
        self.history_error = None;
    }

    /// Fold a history result in.
    pub fn set_history(&mut self, history: Vec<AgentSessionHistoryEntry>) {
        self.history = history;
        self.history_loading = false;
        self.history_error = None;
    }

    /// Record a history failure. Existing rows stay usable.
    pub fn fail_history(&mut self, message: String) {
        self.history_loading = false;
        self.history_error = Some(message);
    }

    /// Clamp or move the highlight onto the first selectable row.
    pub fn ensure_highlight(&mut self, rows: &[SessionMenuRow]) {
        if rows
            .get(self.highlighted)
            .is_some_and(|row| row.selectable())
        {
            return;
        }
        if let Some(index) = rows.iter().position(SessionMenuRow::selectable) {
            self.highlighted = index;
        } else {
            self.highlighted = self.highlighted.min(rows.len().saturating_sub(1));
        }
    }

    /// Move to the next/previous selectable row, wrapping at the ends.
    pub fn move_selection(&mut self, delta: isize, rows: &[SessionMenuRow]) {
        let selectable: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.selectable().then_some(index))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let current = selectable
            .iter()
            .position(|index| *index == self.highlighted)
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(selectable.len() as isize) as usize;
        self.highlighted = selectable[next];
    }

    /// Move to the first or last selectable row.
    pub fn select_edge(&mut self, rows: &[SessionMenuRow], end: bool) {
        let selectable: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.selectable().then_some(index))
            .collect();
        let target = if end {
            selectable.last().copied()
        } else {
            selectable.first().copied()
        };
        if let Some(target) = target {
            self.highlighted = target;
        }
    }

    /// Move the highlight to a row (used when a row receives focus).
    pub fn highlight(&mut self, index: usize) {
        self.highlighted = index;
    }

    /// The highlighted row, when it is selectable.
    pub fn highlighted_row<'a>(&self, rows: &'a [SessionMenuRow]) -> Option<&'a SessionMenuRow> {
        rows.get(self.highlighted).filter(|row| row.selectable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::model::{
        AgentBackend, AgentLoadState, AwaitingInputKind, AwaitingInputReason,
    };
    use favetto_wire::Timestamp;
    use uuid::Uuid;

    fn session(id: &str, running: bool, task_id: Option<&str>) -> AgentSessionInfo {
        AgentSessionInfo {
            id: id.to_string(),
            agent: "opencode".to_string(),
            backend: AgentBackend::Acp,
            task_id: task_id.map(str::to_string),
            running,
            headless: false,
            session_id: None,
            awaiting_input: None,
            activity: None,
            usage: None,
            load_state: AgentLoadState::Ready,
            load_error: None,
            config_options: Vec::new(),
            modes: None,
            auth: None,
            mcp: None,
        }
    }

    fn history(
        id: &str,
        state: AgentSessionState,
        loadable: bool,
        title: Option<&str>,
        task_id: Option<&str>,
    ) -> AgentSessionHistoryEntry {
        AgentSessionHistoryEntry {
            id: id.to_string(),
            agent: "opencode".to_string(),
            title: title.map(str::to_string),
            cwd: PathBuf::from(format!("/code/{id}")),
            task_id: task_id.map(str::to_string),
            state,
            loadable,
            load_error: (!loadable).then(|| "no ACP session id was recorded".to_string()),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn task(name: &str) -> Task {
        Task {
            id: Uuid::from_u128(42),
            name: name.to_string(),
            status: favetto_wire::model::TaskStatus::Running,
            attempt: 0,
            input: serde_json::Value::Null,
            output: None,
            dedupe_key: None,
            created_at: Timestamp::now(),
            started_at: None,
            finished_at: None,
            error: None,
            failure: None,
            session_id: None,
            session_title: None,
            parent_id: None,
            root_id: None,
            interactive: false,
            agent: None,
            provider: None,
            model: None,
            latest_usage: None,
        }
    }

    #[test]
    fn live_rows_come_first_and_history_is_deduplicated_newest_first() {
        let task = task("open_github_issue");
        let live = vec![session("live-a", true, Some(&task.id.to_string()))];
        let history = vec![
            history(
                "live-a",
                AgentSessionState::Active,
                true,
                Some("Live title"),
                None,
            ),
            history(
                "past-b",
                AgentSessionState::Ended,
                true,
                Some("Past title"),
                Some(&task.id.to_string()),
            ),
            history("past-c", AgentSessionState::Ended, true, None, None),
        ];

        let rows = merge_rows(&live, &history, std::slice::from_ref(&task), Some("live-a"));
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, "live-a");
        assert_eq!(rows[0].title.as_deref(), Some("Live title"));
        assert!(rows[0].current);
        assert_eq!(rows[0].state_label(), "current");
        assert_eq!(rows[1].id, "past-b");
        assert_eq!(rows[1].task.as_deref(), Some("open_github_issue"));
        assert_eq!(rows[1].action, SessionMenuAction::Load);
        assert_eq!(rows[2].id, "past-c");
        assert_eq!(rows[2].display_title(), "opencode · past-c");
    }

    #[test]
    fn rows_are_grouped_live_then_history_with_their_merged_indices() {
        let live = vec![session("live-a", true, None)];
        let history = vec![
            history("live-a", AgentSessionState::Active, true, None, None),
            history("past-b", AgentSessionState::Ended, true, None, None),
            history("past-c", AgentSessionState::Ended, true, None, None),
        ];
        let rows = merge_rows(&live, &history, &[], None);
        let groups = groups(&rows);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].section, SessionMenuSection::Live);
        assert_eq!(groups[0].len(), 1);
        assert_eq!(groups[0].rows[0].0, 0);
        assert_eq!(groups[1].section, SessionMenuSection::History);
        assert_eq!(groups[1].len(), 2);
        assert_eq!(groups[1].rows[0].0, 1);
        assert_eq!(groups[1].rows[1].0, 2);
        assert_eq!(groups[1].rows[1].1.title.as_deref(), None);
    }

    #[test]
    fn history_rows_carry_an_updated_hint_and_live_rows_reuse_it() {
        let live = vec![session("live-a", true, None)];
        let history = vec![
            history("live-a", AgentSessionState::Active, true, None, None),
            history("past-b", AgentSessionState::Ended, true, None, None),
        ];
        let rows = merge_rows(&live, &history, &[], None);
        assert!(rows[0]
            .updated_label()
            .is_some_and(|label| label.starts_with("updated ")));
        assert_eq!(rows[1].section, SessionMenuSection::History);
        assert!(rows[1]
            .updated_label()
            .is_some_and(|label| label.starts_with("updated ")));
    }

    #[test]
    fn the_first_layout_opens_the_panel_only_on_wide_windows() {
        let mut wide = SessionMenu::default();
        assert!(wide.apply_layout_default(true));
        assert!(wide.is_open());
        assert!(
            !wide.apply_layout_default(false),
            "the choice is remembered"
        );

        let mut narrow = SessionMenu::default();
        assert!(!narrow.apply_layout_default(false));
        assert!(!narrow.is_open());

        // An explicit toggle wins over the layout default.
        narrow.open();
        assert!(!narrow.apply_layout_default(true));
        assert!(narrow.is_open());
        narrow.close();
        assert!(!narrow.apply_layout_default(true));
        assert!(!narrow.is_open());
    }

    #[test]
    fn edge_selection_skips_disabled_rows() {
        let history = vec![
            history("failed", AgentSessionState::Failed, false, None, None),
            history("past", AgentSessionState::Ended, true, None, None),
            history("current", AgentSessionState::Active, true, None, None),
        ];
        let rows = merge_rows(&[], &history, &[], Some("current"));
        let mut menu = SessionMenu::default();
        menu.select_edge(&rows, false);
        assert_eq!(menu.highlighted(), 1);
        menu.select_edge(&rows, true);
        assert_eq!(menu.highlighted(), 1, "the only selectable row is 'past'");
    }

    #[test]
    fn failed_and_unsupported_history_rows_explain_why_they_cannot_open() {
        let history = vec![
            history("failed", AgentSessionState::Failed, false, None, None),
            history("unloadable", AgentSessionState::Ended, false, None, None),
            history("loading", AgentSessionState::Loading, false, None, None),
        ];
        let rows = merge_rows(&[], &history, &[], None);
        assert_eq!(rows[0].state_label(), "failed");
        assert!(!rows[0].selectable());
        assert!(rows[0]
            .blocked_reason()
            .unwrap()
            .contains("no ACP session id"));
        assert_eq!(rows[1].state_label(), "cannot load");
        assert!(!rows[1].selectable());
        assert_eq!(rows[2].state_label(), "loading");
        assert!(rows[2].blocked_reason().unwrap().contains("still loading"));
    }

    #[test]
    fn a_retained_live_session_attaches_and_awaiting_input_is_visible() {
        let mut waiting = session("waiting", true, None);
        waiting.awaiting_input = Some(AwaitingInputReason {
            kind: AwaitingInputKind::Permission,
            message: "Allow?".to_string(),
            request_id: Some("perm".to_string()),
            options: Vec::new(),
            allow_always: false,
            form: None,
        });
        let ended = session("retained", false, None);
        let rows = merge_rows(&[waiting, ended], &[], &[], None);
        assert_eq!(rows[0].state_label(), "awaiting input");
        assert_eq!(rows[0].action, SessionMenuAction::Attach);
        assert_eq!(rows[1].state_label(), "ended");
        assert_eq!(rows[1].action, SessionMenuAction::Attach);
    }

    #[test]
    fn navigation_skips_the_current_and_disabled_rows() {
        let history = vec![
            history("current", AgentSessionState::Active, true, None, None),
            history("failed", AgentSessionState::Failed, false, None, None),
            history("past", AgentSessionState::Ended, true, None, None),
        ];
        let rows = merge_rows(&[], &history, &[], Some("current"));
        let mut menu = SessionMenu::default();
        menu.ensure_highlight(&rows);
        assert_eq!(menu.highlighted(), 2);
        menu.move_selection(1, &rows);
        assert_eq!(menu.highlighted(), 2, "one selectable row wraps to itself");
        menu.move_selection(-1, &rows);
        assert_eq!(menu.highlighted(), 2);
    }

    #[test]
    fn a_current_history_row_is_not_selectable_even_when_loadable() {
        let history = vec![history("ended", AgentSessionState::Ended, true, None, None)];
        let rows = merge_rows(&[], &history, &[], Some("ended"));
        assert!(rows[0].current);
        assert!(!rows[0].selectable());
        assert_eq!(rows[0].action, SessionMenuAction::Load);
    }
}
