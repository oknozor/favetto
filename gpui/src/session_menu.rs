//! The Agent panel's session history side panel model.
//!
//! The panel is a pure merge of the live/retained `agents.list` sessions and the
//! on-demand `agents.history` records. It never starts, closes or replaces a
//! session: choosing a row only asks the caller to attach (`agents.attach`) or
//! load (`agents.load`) the explicitly selected Favetto-local id.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use favetto_wire::model::{
    AgentActivity, AgentLoadState, AgentSessionHistoryEntry, AgentSessionInfo, AgentSessionState,
    Task,
};
use favetto_wire::Timestamp;

use crate::inbox::{elapsed_since, StatusKind};
use crate::text_input::TextInput;

/// The lifecycle state shown for one menu row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuState {
    /// A live session whose turn is in flight.
    Running,
    /// A live session that is alive and waiting for the next turn.
    Idle,
    /// A live session blocked on the user.
    AwaitingInput,
    /// A durable history record whose process is still alive, but whose turn
    /// state is not reported. It is *not* proof that a turn is running.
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

impl SessionMenuState {
    /// Derive the display state from the live roster row.
    ///
    /// Turn activity is authoritative: an interactive session stays alive
    /// between prompts, so process liveness alone cannot distinguish a working
    /// agent from an idle one. Older daemons omit `activity`, in which case the
    /// process flag remains the best available fallback.
    pub fn from_live(session: &AgentSessionInfo) -> Self {
        if session.load_state == AgentLoadState::Failed {
            return Self::Failed;
        }
        if session.load_state == AgentLoadState::Loading {
            return Self::Loading;
        }
        if session.awaiting_input.is_some()
            || matches!(session.activity, Some(AgentActivity::Waiting { .. }))
        {
            return Self::AwaitingInput;
        }
        match session.activity {
            Some(
                AgentActivity::Starting
                | AgentActivity::Thinking
                | AgentActivity::Responding
                | AgentActivity::Tool { .. },
            ) => Self::Running,
            Some(AgentActivity::Idle) => Self::Idle,
            Some(AgentActivity::Exited { .. }) => Self::Ended,
            Some(AgentActivity::Waiting { .. }) => Self::AwaitingInput,
            None if session.running => Self::Running,
            None => Self::Ended,
        }
    }

    /// The short lifecycle label, used by tests and accessible fallback text.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => StatusKind::Running.label(),
            Self::Idle => "idle",
            Self::AwaitingInput => StatusKind::AwaitingInput.label(),
            Self::Active => "active",
            Self::Loading => "loading",
            Self::Ended => "ended",
            Self::Failed => StatusKind::Failed.label(),
            Self::Unsupported => "cannot load",
        }
    }

    /// The glyph that carries the state independently of color.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Running => StatusKind::Running.icon(),
            Self::Idle => "○",
            Self::AwaitingInput => StatusKind::AwaitingInput.icon(),
            Self::Active => "◉",
            Self::Loading => StatusKind::Pending.icon(),
            Self::Ended => StatusKind::Cancelled.icon(),
            Self::Failed => StatusKind::Failed.icon(),
            Self::Unsupported => StatusKind::Neutral.icon(),
        }
    }

    /// Whether this state is an in-flight turn whose glyph should spin.
    pub fn is_running(self) -> bool {
        self == Self::Running
    }
}

/// The section a row belongs to in the side panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuGroup {
    /// A live or retained in-process session from `agents.list`.
    Live,
    /// A durable `agents.history` record that is not in `agents.list`.
    History,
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

/// One row in the Agent panel's session history side panel.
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
    /// Which section the row is rendered under.
    pub group: SessionMenuGroup,
    /// The durable history record's last update, when this row has one.
    pub updated_at: Option<Timestamp>,
}

impl SessionMenuRow {
    /// Whether the row can become the displayed conversation.
    pub fn selectable(&self) -> bool {
        !self.current && self.action != SessionMenuAction::None
    }

    /// The short lifecycle label, kept as the accessible fallback text.
    #[allow(dead_code)]
    pub fn state_label(&self) -> &'static str {
        if self.current {
            return "current";
        }
        if self.awaiting_input {
            return "awaiting input";
        }
        self.state.label()
    }

    /// The glyph that marks the displayed conversation, when this is its row.
    pub fn current_marker(&self) -> Option<&'static str> {
        self.current.then_some("▸")
    }

    /// The lifecycle glyph. Running rows animate through
    /// [`components::animated_icon`](crate::components::animated_icon).
    pub fn status_icon(&self) -> &'static str {
        self.state.icon()
    }

    /// Whether the lifecycle glyph should animate.
    pub fn status_animates(&self) -> bool {
        self.state.is_running()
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

    /// A compact relative hint for the durable row's last update.
    ///
    /// It deliberately reuses the Inbox's elapsed formatter so the panel does
    /// not grow a second relative-time vocabulary.
    pub fn updated_label(&self, now: Timestamp) -> Option<String> {
        self.updated_at
            .map(|updated| format!("updated {} ago", elapsed_since(updated, now)))
    }

    /// Why Enter/click cannot open this row.
    ///
    /// Loading is expected progress rather than a blocked action, so it has no
    /// reason: the row keeps its neutral `loading` label and a spinner cue.
    pub fn blocked_reason(&self) -> Option<String> {
        if self.current {
            return Some("This session is already open.".to_string());
        }
        if self.state == SessionMenuState::Loading || self.action != SessionMenuAction::None {
            return None;
        }
        Some(self.detail.clone().unwrap_or_else(|| match self.state {
            SessionMenuState::Failed => "This session failed and cannot be loaded.".to_string(),
            SessionMenuState::Unsupported => "This session cannot be restored.".to_string(),
            SessionMenuState::Running
            | SessionMenuState::Idle
            | SessionMenuState::AwaitingInput
            | SessionMenuState::Active
            | SessionMenuState::Ended
            | SessionMenuState::Loading => "This session cannot be opened.".to_string(),
        }))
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
    let state = SessionMenuState::from_live(session);
    let (action, detail) = match state {
        SessionMenuState::Failed => (SessionMenuAction::None, session.load_error.clone()),
        SessionMenuState::Loading => (SessionMenuAction::None, None),
        _ => (SessionMenuAction::Attach, None),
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
        awaiting_input: session.awaiting_input.is_some()
            || matches!(session.activity, Some(AgentActivity::Waiting { .. })),
        current: current == Some(session.id.as_str()),
        group: SessionMenuGroup::Live,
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
        group: SessionMenuGroup::History,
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

/// Narrow the merged rows to a literal, case-insensitive title substring.
///
/// The match runs against [`SessionMenuRow::display_title`], so a row with no
/// agent-reported title stays searchable by the same fallback it renders.
/// Whitespace-only queries keep every row, and the input order/grouping is
/// preserved exactly.
pub fn filter_rows(rows: Vec<SessionMenuRow>, query: &str) -> Vec<SessionMenuRow> {
    let query = query.trim();
    if query.is_empty() {
        return rows;
    }
    let needle = query.to_lowercase();
    rows.into_iter()
        .filter(|row| row.display_title().to_lowercase().contains(&needle))
        .collect()
}

/// The persistent Agent session history panel state.
///
/// `open` is the user's remembered choice for this client session. The view
/// docks the panel on wide layouts and renders it as a drawer otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionMenu {
    /// Whether the panel is visible.
    open: bool,
    /// The highlighted row index.
    highlighted: usize,
    /// The last `agents.history` result. Kept while a refresh is in flight.
    pub history: Vec<AgentSessionHistoryEntry>,
    /// Whether an `agents.history` read is in flight.
    pub history_loading: bool,
    /// The last history failure, shown inline.
    pub history_error: Option<String>,
    /// The literal title filter.
    search: TextInput,
    /// Whether typed characters currently go to the search field.
    search_active: bool,
}

impl Default for SessionMenu {
    fn default() -> Self {
        Self {
            // Wide layouts open the panel by default; the Agent view closes it
            // on first paint when the window starts narrow, and a later
            // resize keeps whatever choice the user made.
            open: true,
            highlighted: 0,
            history: Vec::new(),
            history_loading: false,
            history_error: None,
            search: TextInput::default(),
            search_active: false,
        }
    }
}

impl SessionMenu {
    /// Whether the panel is visible.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Set the user's remembered visibility without touching the live session.
    ///
    /// Closing also clears the filter, so reopening never starts on a stale
    /// query.
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if !open {
            self.clear_search();
        }
    }

    /// The current title filter.
    pub fn search_query(&self) -> &str {
        self.search.value()
    }

    /// The filter's shared text buffer.
    pub fn search_input(&self) -> &TextInput {
        &self.search
    }

    /// Mutable access for the shared text element.
    pub fn search_input_mut(&mut self) -> &mut TextInput {
        &mut self.search
    }

    /// Whether typed characters go to the search field.
    pub fn is_search_active(&self) -> bool {
        self.search_active
    }

    /// Route typed characters to the filter without clearing it.
    pub fn activate_search(&mut self) {
        self.search_active = true;
    }

    /// Leave search mode but keep the query and its visible filter.
    pub fn deactivate_search(&mut self) {
        self.search_active = false;
    }

    /// Clear the query and leave search mode. Returns whether anything changed,
    /// so `Esc` only falls through when the field is already empty.
    pub fn clear_search(&mut self) -> bool {
        let changed = self.search_active || !self.search.is_empty();
        self.search_active = false;
        self.search.set_value(String::new());
        changed
    }

    /// After an edit, put the highlight on the first selectable visible row.
    pub fn after_search_edit(&mut self, rows: &[SessionMenuRow]) {
        self.highlighted = rows
            .iter()
            .position(SessionMenuRow::selectable)
            .unwrap_or(0);
    }

    /// The highlighted row index.
    pub fn highlighted(&self) -> usize {
        self.highlighted
    }

    /// Open the panel and request a fresh history read from the caller.
    pub fn open(&mut self) {
        self.open = true;
        self.begin_history_load();
    }

    /// Close the panel without changing the conversation.
    pub fn close(&mut self) {
        self.set_open(false);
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
        let selectable = selectable_indices(rows);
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

    /// Move to the first or last selectable row (`Home`/`End`).
    pub fn select_edge(&mut self, last: bool, rows: &[SessionMenuRow]) {
        let selectable = selectable_indices(rows);
        if let Some(index) = if last {
            selectable.last()
        } else {
            selectable.first()
        } {
            self.highlighted = *index;
        }
    }

    /// Move the highlight by roughly one visible page.
    pub fn move_selection_page(&mut self, delta: isize, rows: &[SessionMenuRow], page: usize) {
        let selectable = selectable_indices(rows);
        if selectable.is_empty() {
            return;
        }
        let current = selectable
            .iter()
            .position(|index| *index == self.highlighted)
            .unwrap_or(0);
        let next = (current as isize + delta * page.max(1) as isize)
            .clamp(0, selectable.len() as isize - 1) as usize;
        self.highlighted = selectable[next];
    }

    /// The highlighted row, when it is selectable.
    pub fn highlighted_row<'a>(&self, rows: &'a [SessionMenuRow]) -> Option<&'a SessionMenuRow> {
        rows.get(self.highlighted).filter(|row| row.selectable())
    }
}

fn selectable_indices(rows: &[SessionMenuRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| row.selectable().then_some(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::model::{
        AgentActivity, AgentBackend, AgentLoadState, AwaitingInputKind, AwaitingInputReason,
        InputRequest,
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
            title: None,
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
        assert_eq!(rows[0].group, SessionMenuGroup::Live);
        assert_eq!(rows[1].id, "past-b");
        assert_eq!(rows[1].task.as_deref(), Some("open_github_issue"));
        assert_eq!(rows[1].action, SessionMenuAction::Load);
        assert_eq!(rows[1].group, SessionMenuGroup::History);
        assert_eq!(rows[2].id, "past-c");
        assert_eq!(rows[2].display_title(), "opencode · past-c");
        assert_eq!(rows[2].group, SessionMenuGroup::History);
    }

    #[test]
    fn rows_expose_a_relative_updated_hint_reusing_the_inbox_formatter() {
        let updated = Timestamp::from_unix_timestamp(1_700_000_000).expect("timestamp");
        let now = Timestamp::from_unix_timestamp(1_700_000_000 + 3_725).expect("timestamp");
        let rows = merge_rows(
            &[],
            &[AgentSessionHistoryEntry {
                updated_at: updated,
                ..history("past", AgentSessionState::Ended, true, None, None)
            }],
            &[],
            None,
        );
        assert_eq!(
            rows[0].updated_label(now).as_deref(),
            Some("updated 1h 02m ago")
        );

        let live = vec![session("live", true, None)];
        let rows = merge_rows(
            &live,
            &[AgentSessionHistoryEntry {
                updated_at: updated,
                ..history("live", AgentSessionState::Active, true, None, None)
            }],
            &[],
            None,
        );
        assert_eq!(
            rows[0].updated_label(now).as_deref(),
            Some("updated 1h 02m ago")
        );
        assert_eq!(rows[0].group, SessionMenuGroup::Live);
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
        assert!(rows[1]
            .blocked_reason()
            .unwrap()
            .contains("no ACP session id"));
        assert_eq!(rows[2].state_label(), "loading");
        assert!(!rows[2].selectable());
        assert_eq!(
            rows[2].blocked_reason(),
            None,
            "loading is progress, not a blocking failure"
        );
    }

    #[test]
    fn live_loading_sessions_have_no_blocked_reason() {
        let mut loading = session("loading", false, None);
        loading.load_state = AgentLoadState::Loading;
        let rows = merge_rows(&[loading], &[], &[], None);
        assert_eq!(rows[0].state_label(), "loading");
        assert_eq!(rows[0].action, SessionMenuAction::None);
        assert!(!rows[0].selectable());
        assert_eq!(rows[0].blocked_reason(), None);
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
    fn live_turn_activity_distinguishes_running_idle_and_ended() {
        let mut thinking = session("thinking", true, None);
        thinking.activity = Some(AgentActivity::Thinking);
        let mut responding = session("responding", true, None);
        responding.activity = Some(AgentActivity::Responding);
        let mut tool = session("tool", true, None);
        tool.activity = Some(AgentActivity::Tool {
            name: "bash".to_string(),
            description: None,
        });
        let mut idle = session("idle", true, None);
        idle.activity = Some(AgentActivity::Idle);
        let mut exited = session("exited", true, None);
        exited.activity = Some(AgentActivity::Exited { code: Some(0) });
        let stopped = session("stopped", false, None);

        let rows = merge_rows(
            &[thinking, responding, tool, idle, exited, stopped],
            &[],
            &[],
            None,
        );
        for row in &rows[..3] {
            assert_eq!(row.state, SessionMenuState::Running);
            assert_eq!(row.state_label(), "running");
            assert!(row.status_animates());
            assert_eq!(row.action, SessionMenuAction::Attach);
        }
        assert_eq!(rows[3].state, SessionMenuState::Idle);
        assert_eq!(rows[3].state_label(), "idle");
        assert!(!rows[3].status_animates());
        assert_eq!(rows[4].state, SessionMenuState::Ended);
        assert_eq!(rows[4].state_label(), "ended");
        assert_eq!(rows[5].state, SessionMenuState::Ended);
    }

    #[test]
    fn waiting_activity_is_awaiting_input_without_an_awaiting_reason() {
        let mut waiting = session("waiting", true, None);
        waiting.activity = Some(AgentActivity::Waiting {
            request: InputRequest {
                id: "perm".to_string(),
                kind: AwaitingInputKind::Permission,
                message: "Allow?".to_string(),
                options: Vec::new(),
                allow_always: false,
                form: None,
            },
        });
        let rows = merge_rows(&[waiting], &[], &[], None);
        assert_eq!(rows[0].state, SessionMenuState::AwaitingInput);
        assert_eq!(rows[0].state_label(), "awaiting input");
        assert!(rows[0].awaiting_input);
        assert!(!rows[0].status_animates());
    }

    #[test]
    fn missing_activity_falls_back_to_process_liveness() {
        let live = merge_rows(&[session("live", true, None)], &[], &[], None);
        assert_eq!(live[0].state, SessionMenuState::Running);
        assert_eq!(live[0].state_label(), "running");

        let stopped = merge_rows(&[session("stopped", false, None)], &[], &[], None);
        assert_eq!(stopped[0].state, SessionMenuState::Ended);
        assert_eq!(stopped[0].state_label(), "ended");
    }

    #[test]
    fn a_history_only_active_row_is_active_not_running() {
        let history = vec![history(
            "active",
            AgentSessionState::Active,
            true,
            None,
            None,
        )];
        let rows = merge_rows(&[], &history, &[], None);
        assert_eq!(rows[0].state, SessionMenuState::Active);
        assert_eq!(rows[0].state_label(), "active");
        assert_eq!(rows[0].action, SessionMenuAction::Attach);
    }

    #[test]
    fn every_state_has_a_distinct_glyph_and_the_current_marker_is_separate() {
        let states = [
            SessionMenuState::Running,
            SessionMenuState::Idle,
            SessionMenuState::AwaitingInput,
            SessionMenuState::Active,
            SessionMenuState::Loading,
            SessionMenuState::Ended,
            SessionMenuState::Failed,
            SessionMenuState::Unsupported,
        ];
        let icons: Vec<_> = states.iter().map(|state| state.icon()).collect();
        let unique: std::collections::HashSet<_> = icons.iter().collect();
        assert_eq!(unique.len(), icons.len(), "each state has its own glyph");
        assert!(icons.iter().all(|icon| !icon.is_empty()));

        let rows = merge_rows(&[session("current", true, None)], &[], &[], Some("current"));
        assert_eq!(rows[0].state_label(), "current");
        assert_eq!(rows[0].current_marker(), Some("▸"));
        assert!(!icons.contains(&"▸"), "current has its own marker");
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
    fn home_end_and_page_jumps_skip_disabled_rows() {
        let history = (0..12)
            .map(|index| {
                history(
                    &format!("past-{index}"),
                    AgentSessionState::Ended,
                    index != 5,
                    None,
                    None,
                )
            })
            .collect::<Vec<_>>();
        let rows = merge_rows(&[], &history, &[], None);
        let mut panel = SessionMenu::default();

        panel.select_edge(true, &rows);
        assert_eq!(panel.highlighted(), 11);
        panel.select_edge(false, &rows);
        assert_eq!(panel.highlighted(), 0);

        panel.move_selection_page(1, &rows, 4);
        assert_eq!(panel.highlighted(), 4);
        panel.move_selection_page(1, &rows, 4);
        assert_eq!(panel.highlighted(), 9, "the disabled row 5 is skipped");
        panel.move_selection_page(1, &rows, 4);
        assert_eq!(panel.highlighted(), 11, "the page clamps at the last row");
        panel.move_selection_page(-1, &rows, 4);
        assert_eq!(panel.highlighted(), 7);
    }

    #[test]
    fn the_panel_remembers_its_visibility_without_touching_the_session() {
        let mut panel = SessionMenu::default();
        assert!(panel.is_open(), "the wide-layout default is open");
        panel.close();
        assert!(!panel.is_open());
        panel.open();
        assert!(panel.is_open());
        assert!(panel.history_loading);
    }

    #[test]
    fn a_current_history_row_is_not_selectable_even_when_loadable() {
        let history = vec![history("ended", AgentSessionState::Ended, true, None, None)];
        let rows = merge_rows(&[], &history, &[], Some("ended"));
        assert!(rows[0].current);
        assert!(!rows[0].selectable());
        assert_eq!(rows[0].action, SessionMenuAction::Load);
    }

    fn titled_history(id: &str, title: Option<&str>) -> AgentSessionHistoryEntry {
        history(id, AgentSessionState::Ended, true, title, None)
    }

    fn titles(rows: &[SessionMenuRow]) -> Vec<&str> {
        rows.iter().map(|row| row.id.as_str()).collect()
    }

    #[test]
    fn filtering_is_a_case_insensitive_literal_title_substring() {
        let live = vec![session("live-a", true, None)];
        let history = vec![
            titled_history("live-a", Some("Refactor the Agent panel")),
            titled_history("past-b", Some("Release notes")),
            titled_history("past-c", Some("agent cleanup")),
        ];
        let rows = merge_rows(&live, &history, &[], None);

        let matches = filter_rows(rows.clone(), "AGENT");
        assert_eq!(titles(&matches), ["live-a", "past-c"]);
        assert_eq!(matches[0].group, SessionMenuGroup::Live);
        assert_eq!(matches[1].group, SessionMenuGroup::History);
        assert_eq!(
            titles(&filter_rows(rows.clone(), "elease no")),
            ["past-b"],
            "matching runs anywhere inside the title"
        );
        assert!(
            filter_rows(rows, "ep").is_empty(),
            "a non-contiguous subsequence is not a literal match"
        );
    }

    #[test]
    fn filtering_matches_the_fallback_title_but_not_ids_or_paths() {
        let history = vec![titled_history("past-c", None)];
        let rows = merge_rows(&[], &history, &[], None);
        assert_eq!(rows[0].display_title(), "opencode · past-c");

        assert_eq!(
            titles(&filter_rows(rows.clone(), "PAST-C")),
            ["past-c"],
            "the rendered fallback stays searchable"
        );
        assert!(
            filter_rows(rows.clone(), "/code/past-c").is_empty(),
            "the cwd is not a search field"
        );
        assert!(
            filter_rows(rows, "opencode · past-c").len() == 1,
            "the fallback is matched as one literal string"
        );
    }

    #[test]
    fn empty_and_whitespace_queries_keep_every_row_in_order() {
        let live = vec![session("live-a", true, None)];
        let history = vec![
            titled_history("past-b", Some("Second")),
            titled_history("past-c", Some("Third")),
        ];
        let rows = merge_rows(&live, &history, &[], None);
        assert_eq!(
            titles(&filter_rows(rows.clone(), "")),
            ["live-a", "past-b", "past-c"]
        );
        assert_eq!(
            titles(&filter_rows(rows, "  \t ")),
            ["live-a", "past-b", "past-c"]
        );
    }

    #[test]
    fn a_query_with_no_matches_yields_an_empty_list() {
        let history = vec![titled_history("past-b", Some("Release notes"))];
        let rows = merge_rows(&[], &history, &[], None);
        assert!(filter_rows(rows, "nothing here").is_empty());
    }

    #[test]
    fn the_query_survives_a_history_refresh_and_clears_when_reopened() {
        let mut menu = SessionMenu::default();
        menu.open();
        menu.activate_search();
        menu.search_input_mut().set_value("release".to_string());

        menu.set_history(vec![titled_history("past-b", Some("Release notes"))]);
        assert_eq!(menu.search_query(), "release");
        assert!(menu.is_search_active());
        assert!(!menu.history_loading);

        assert!(menu.clear_search(), "a query was present");
        assert_eq!(menu.search_query(), "");
        assert!(!menu.is_search_active());
        assert!(!menu.clear_search(), "a second clear changes nothing");

        menu.search_input_mut().set_value("release".to_string());
        menu.close();
        assert_eq!(menu.search_query(), "", "closing clears the filter");
        menu.open();
        assert_eq!(menu.search_query(), "", "reopening never starts filtered");
    }

    #[test]
    fn after_an_edit_the_highlight_moves_to_the_first_selectable_visible_row() {
        let history = vec![
            history(
                "current",
                AgentSessionState::Ended,
                true,
                Some("Alpha current"),
                None,
            ),
            history(
                "failed",
                AgentSessionState::Failed,
                false,
                Some("Alpha failed"),
                None,
            ),
            history(
                "past",
                AgentSessionState::Ended,
                true,
                Some("Alpha past"),
                None,
            ),
        ];
        let rows = merge_rows(&[], &history, &[], Some("current"));
        let mut menu = SessionMenu::default();
        menu.after_search_edit(&rows);
        assert_eq!(menu.highlighted(), 2);
    }
}
