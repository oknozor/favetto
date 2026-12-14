//! The run-list model: every run, one status filter and a fuzzy search.
//!
//! [`ClientState`](crate::state::ClientState) stores the raw `tasks.list` rows
//! and the flattened `agents.list` sessions; this module turns them into the
//! full run history below the Inbox urgency queue. It is deliberately free of
//! GPUI types so the filter counts, the fuzzy match and the selection math are
//! unit-tested without a window (docs/design/gpui-client.md §4, "Tests").
//!
//! One dimension, no filter maze (docs §2, Hick's Law): five segments over the
//! daemon's typed [`TaskStatus`]. Counts are computed over the *search-matched*
//! rows, so a segment's badge is always the number of rows selecting it shows.

use std::collections::HashMap;
use std::time::Duration;

use favetto_wire::model::{AgentCost, AgentSessionInfo, Task, TaskStatus};
use favetto_wire::Timestamp;
use uuid::Uuid;

use crate::inbox::{self, StatusKind};
use crate::repos::repo_visible;
use crate::search::{self, SearchField, SearchQuery};

/// A task command that needs explicit confirmation before the RPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskAction {
    /// `tasks.cancel` on a live (non-terminal) task.
    Cancel,
    /// `tasks.retry` on a terminal task.
    Retry,
}

/// A command offered by the confirmation dialog. Deletion is kept separate from
/// [`TaskAction`] because its RPC returns no task row: it removes the row
/// locally instead of applying a `Task`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskCommand {
    /// `tasks.cancel` on a live (non-terminal) task.
    Cancel,
    /// `tasks.retry` on a terminal task.
    Retry,
    /// `tasks.delete` on a terminal task.
    Delete,
}

impl TaskCommand {
    /// The cancel/retry RPC this command maps to, if it is not a delete.
    pub fn action(self) -> Option<TaskAction> {
        match self {
            Self::Cancel => Some(TaskAction::Cancel),
            Self::Retry => Some(TaskAction::Retry),
            Self::Delete => None,
        }
    }

    /// Whether the daemon accepts this command for `status`.
    pub fn can_apply(self, status: TaskStatus) -> bool {
        match self {
            Self::Cancel => can_cancel(status),
            Self::Retry => can_retry(status),
            Self::Delete => can_delete(status),
        }
    }
}

/// The status of a row, as the list renders it. The typed [`TaskStatus`] cannot
/// carry an unknown value, so this never hides a row or panics (docs §2,
/// Postel's Law for the agent string, which is arbitrary text).
pub fn status_kind(status: TaskStatus) -> StatusKind {
    StatusKind::from_task_status(status)
}

/// Whether a status is finished, so `tasks.retry` (not `tasks.cancel`) applies.
pub fn is_terminal(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Succeeded | TaskStatus::Failed | TaskStatus::Cancelled
    )
}

/// `tasks.cancel` is accepted while the run can still make progress.
pub fn can_cancel(status: TaskStatus) -> bool {
    !is_terminal(status)
}

/// `tasks.retry` is accepted for a terminal run, matching the daemon's check.
pub fn can_retry(status: TaskStatus) -> bool {
    is_terminal(status)
}

/// `tasks.delete` is accepted only for a terminal run. "Not running" is not
/// enough: a pending run may be queued and an awaiting-input run still has a
/// live executor writing to it.
pub fn can_delete(status: TaskStatus) -> bool {
    is_terminal(status)
}

/// The single segmented status control on the merged Inbox surface.
///
/// Pending and cancelled rows deliberately have no segment of their own: the
/// daemon's six states would turn one dimension into a filter maze (docs §2,
/// Hick's Law). They stay visible under **All** and keep their row label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TaskFilter {
    /// Every run.
    #[default]
    All,
    /// `TaskStatus::Running`.
    Running,
    /// `TaskStatus::AwaitingInput`.
    Awaiting,
    /// `TaskStatus::Failed`.
    Failed,
    /// `TaskStatus::Succeeded`.
    Succeeded,
}

impl TaskFilter {
    /// The segments in display order.
    pub const ALL: [TaskFilter; 5] = [
        TaskFilter::All,
        TaskFilter::Running,
        TaskFilter::Awaiting,
        TaskFilter::Failed,
        TaskFilter::Succeeded,
    ];

    /// The number of segments (also the length of [`TaskList::counts`]).
    pub const COUNT: usize = Self::ALL.len();

    /// The segment label.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::Awaiting => "Awaiting input",
            Self::Failed => "Failed",
            Self::Succeeded => "Succeeded",
        }
    }

    /// Whether a task with `status` belongs to this segment.
    pub fn matches(self, status: TaskStatus) -> bool {
        match self {
            Self::All => true,
            Self::Running => status == TaskStatus::Running,
            Self::Awaiting => status == TaskStatus::AwaitingInput,
            Self::Failed => status == TaskStatus::Failed,
            Self::Succeeded => status == TaskStatus::Succeeded,
        }
    }

    /// Position in [`TaskFilter::ALL`] (the counts array).
    pub fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Running => 1,
            Self::Awaiting => 2,
            Self::Failed => 3,
            Self::Succeeded => 4,
        }
    }

    /// Step through the segments, wrapping at both ends.
    pub fn cycle(self, delta: isize) -> Self {
        let index = (self.index() as isize + delta).rem_euclid(Self::COUNT as isize);
        Self::ALL[index as usize]
    }
}

/// One row of the run history: the task plus the live-session metadata the wire
/// only exposes through `agents.list`.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskRow {
    /// The task id (the stable selection key).
    pub id: Uuid,
    /// The display status (icon + label always accompany the color).
    pub status: TaskStatus,
    /// The task name with only a well-formed repo prefix stripped. The fuzzy
    /// search scores this title and nothing else.
    pub name: String,
    /// The agent's generated session title, when it reported one. Display-only
    /// metadata: it is deliberately not part of the search haystack.
    pub session_title: Option<String>,
    /// The repo namespace of a repo-local task.
    pub repo: Option<String>,
    /// The agent that owns a session for this task, when there is one.
    pub agent: Option<String>,
    /// How many execution attempts the task has had.
    pub attempt: u32,
    /// Live elapsed for a running task, total for a finished one.
    pub duration: Option<Duration>,
    /// Usage cost summed from the task's live sessions, when reported. Sums
    /// only same-unit amounts and keeps the reported currency.
    pub cost: Option<AgentCost>,
    /// Creation time, the tie-break for the newest-first order.
    pub created_at: Timestamp,
}

impl TaskRow {
    /// The display status kind, for the icon + label + semantic color.
    pub fn status_kind(&self) -> StatusKind {
        status_kind(self.status)
    }
}

/// The query-filtered, status-filtered rows plus the counts for every segment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskList {
    /// Rows for the active filter (query-relevant first, then newest first).
    pub rows: Vec<TaskRow>,
    /// Per-segment counts over the query-matched set, indexed like
    /// [`TaskFilter::ALL`]. Selecting a segment shows exactly this many rows.
    pub counts: [usize; TaskFilter::COUNT],
    /// Every task in the snapshot, ignoring the query and the filter.
    pub total: usize,
    /// Tasks matching the query, ignoring the status filter.
    pub matched: usize,
}

impl TaskList {
    /// Nothing has run: the calm empty state, not a "no matches" message.
    pub fn is_truly_empty(&self) -> bool {
        self.total == 0
    }

    /// There are runs, but none survive the query and the active segment.
    pub fn is_filtered_empty(&self) -> bool {
        self.total > 0 && self.rows.is_empty()
    }

    /// The position of a task id in the current rows.
    #[allow(dead_code)] // Pure selection helper exercised by the model tests.
    pub fn position(&self, id: Uuid) -> Option<usize> {
        self.rows.iter().position(|row| row.id == id)
    }

    /// Resolve the highlighted row: keep the id when it is still visible (so a
    /// live update never moves the highlight), otherwise fall back to the last
    /// known index, clamped to the new list.
    #[allow(dead_code)] // Pure selection helper exercised by the model tests.
    pub fn resolve_index(&self, selected: Option<Uuid>, fallback: usize) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        if let Some(index) = selected.and_then(|id| self.position(id)) {
            return Some(index);
        }
        Some(fallback.min(self.rows.len() - 1))
    }

    /// The highlighted task id, resolved through [`TaskList::resolve_index`].
    #[allow(dead_code)] // Pure selection helper exercised by the model tests.
    pub fn selected_id(&self, selected: Option<Uuid>, fallback: usize) -> Option<Uuid> {
        self.resolve_index(selected, fallback)
            .map(|index| self.rows[index].id)
    }
}

/// Build the run-history rows from a snapshot.
///
/// `query` matches fuzzily over the task display name only; every
/// whitespace-separated term must match the title. The repo, agent and
/// fully-qualified name stay visible metadata, never search haystacks. An empty
/// query keeps the daemon's newest-first order. The filter is
/// applied after matching, so the counts stay search-scoped and always agree
/// with the rows a segment shows. `active_repo` applies the TUI's visibility
/// rule first, so the totals describe the rows in scope.
pub fn build(
    tasks: &[Task],
    sessions: &[AgentSessionInfo],
    query: &str,
    filter: TaskFilter,
    active_repo: Option<&str>,
    now: Timestamp,
) -> TaskList {
    let mut agents: HashMap<&str, &str> = HashMap::new();
    let mut costs: HashMap<&str, AgentCost> = HashMap::new();
    let mut titles: HashMap<&str, String> = HashMap::new();
    for session in sessions {
        let Some(task_id) = session.task_id.as_deref() else {
            continue;
        };
        agents.entry(task_id).or_insert(session.agent.as_str());
        if let Some(title) = session.title.as_deref().and_then(inbox::normalized_title) {
            titles.entry(task_id).or_insert(title);
        }
        if let Some(cost) = session
            .usage
            .as_ref()
            .and_then(|usage| usage.reported_cost())
            .filter(|cost| cost.amount.is_finite())
        {
            match costs.entry(task_id) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().merge(&cost);
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(cost);
                }
            }
        }
    }

    let query = SearchQuery::new(query);
    let matcher = search::matcher();

    let mut counts = [0usize; TaskFilter::COUNT];
    let mut matched = 0usize;
    let mut total = 0usize;
    let mut scored: Vec<(i64, TaskRow)> = Vec::new();

    for task in tasks {
        if !repo_visible(active_repo, inbox::task_repo(&task.name)) {
            continue;
        }
        total += 1;
        let key = task.id.to_string();
        let repo = inbox::task_repo(&task.name).map(str::to_string);
        let name = inbox::task_display_name(&task.name).to_string();
        let agent = agents.get(key.as_str()).map(|agent| (*agent).to_string());

        let score = match score_row(&matcher, &query, &name) {
            Some(score) => score,
            None => continue,
        };

        matched += 1;
        counts[TaskFilter::All.index()] += 1;
        for filter in TaskFilter::ALL {
            if filter != TaskFilter::All && filter.matches(task.status) {
                counts[filter.index()] += 1;
            }
        }

        scored.push((
            score,
            TaskRow {
                id: task.id,
                status: task.status,
                name,
                session_title: titles
                    .get(key.as_str())
                    .map(String::as_str)
                    .or(task.session_title.as_deref())
                    .and_then(inbox::normalized_title),
                repo,
                agent,
                attempt: task.attempt,
                duration: inbox::task_duration(task, now),
                // A live session wins; a finished run falls back to the usage
                // persisted on its latest attempt so the row keeps its cost.
                cost: costs.get(key.as_str()).cloned().or_else(|| {
                    task.latest_usage
                        .as_ref()
                        .and_then(|usage| usage.reported_cost())
                        .filter(|cost| cost.amount.is_finite())
                }),
                created_at: task.created_at,
            },
        ));
    }

    let query_is_empty = query.is_empty();
    scored.sort_by(|(left_score, left), (right_score, right)| {
        // With no query, newest first; with one, relevance first and recency
        // as the tie-break.
        let ordering = if query_is_empty {
            right.created_at.cmp(&left.created_at)
        } else {
            right_score
                .cmp(left_score)
                .then_with(|| right.created_at.cmp(&left.created_at))
        };
        ordering.then_with(|| right.id.cmp(&left.id))
    });

    let rows = scored
        .into_iter()
        .map(|(_, row)| row)
        .filter(|row| filter.matches(row.status))
        .collect();

    TaskList {
        rows,
        counts,
        total,
        matched,
    }
}

/// Score one task title against every whitespace term with the shared matcher.
/// Only the display name is searchable; metadata is never a fallback haystack.
fn score_row(
    matcher: &fuzzy_matcher::skim::SkimMatcherV2,
    query: &SearchQuery<'_>,
    name: &str,
) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let fields = [SearchField::new(name, search::weight::LABEL)];
    query.score(matcher, &fields).map(|matched| matched.score)
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::model::{AgentSessionInfo, AgentUsage};

    fn at(offset_minutes: i64) -> Timestamp {
        Timestamp::from_unix_timestamp(1_700_000_000).expect("timestamp")
            + time::Duration::minutes(offset_minutes)
    }

    fn task(id: u128, name: &str, status: TaskStatus, created: Timestamp) -> Task {
        Task {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            status,
            attempt: 1,
            input: serde_json::Value::Null,
            output: None,
            dedupe_key: None,
            created_at: created,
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

    fn session(id: &str, task_id: Option<Uuid>, agent: &str) -> AgentSessionInfo {
        AgentSessionInfo {
            id: id.to_string(),
            agent: agent.to_string(),
            backend: Default::default(),
            task_id: task_id.map(|id| id.to_string()),
            running: true,
            headless: true,
            session_id: None,
            title: None,
            awaiting_input: None,
            activity: None,
            usage: None,
            load_state: Default::default(),
            load_error: None,
            config_options: Vec::new(),
            modes: None,
            auth: None,
            mcp: None,
        }
    }

    fn fixture() -> Vec<Task> {
        vec![
            task(1, "repo:favetto/triage", TaskStatus::Succeeded, at(-60)),
            task(2, "repo:favetto/build", TaskStatus::Succeeded, at(-50)),
            task(3, "repo:favetto/deploy", TaskStatus::Running, at(-40)),
            task(4, "repo:web/check", TaskStatus::AwaitingInput, at(-30)),
            task(5, "repo:web/release", TaskStatus::Failed, at(-20)),
            task(6, "nightly", TaskStatus::Cancelled, at(-10)),
        ]
    }

    #[test]
    fn filter_counts_match_the_rows_each_segment_shows() {
        let tasks = fixture();
        let now = at(0);
        let all = build(&tasks, &[], "", TaskFilter::All, None, now);
        assert_eq!(all.total, 6);
        assert_eq!(all.matched, 6);
        assert_eq!(all.counts, [6, 1, 1, 1, 2]);
        assert_eq!(all.rows.len(), 6);

        for filter in TaskFilter::ALL {
            let list = build(&tasks, &[], "", filter, None, now);
            let expected = list.counts[filter.index()];
            assert_eq!(
                list.rows.len(),
                expected,
                "{} has a stale count",
                filter.label()
            );
            assert!(list.rows.iter().all(|row| filter.matches(row.status)));
        }
    }

    #[test]
    fn the_active_repo_scopes_rows_and_totals() {
        let tasks = fixture();
        let scoped = build(&tasks, &[], "", TaskFilter::All, Some("web"), at(0));
        assert_eq!(scoped.total, 2, "only the active repo's rows count");
        assert_eq!(scoped.counts, [2, 0, 1, 1, 0]);
        assert!(scoped
            .rows
            .iter()
            .all(|row| row.repo.as_deref() == Some("web")));

        let global = build(&tasks, &[], "", TaskFilter::All, Some("missing"), at(0));
        assert_eq!(global.total, 0);
        assert!(global.is_truly_empty());

        let all = build(&tasks, &[], "", TaskFilter::All, None, at(0));
        assert_eq!(all.total, tasks.len());
    }

    #[test]
    fn search_matches_only_the_task_title() {
        let tasks = fixture();
        let mut first = session("s1", Some(Uuid::from_u128(1)), "opencode");
        first.title = Some("Free-standing title".to_string());
        let mut second = session("s2", Some(Uuid::from_u128(4)), "claude");
        second.title = Some("Another session title".to_string());
        let sessions = vec![first, second];
        let now = at(0);
        let query = |query: &str| build(&tasks, &sessions, query, TaskFilter::All, None, now).rows;

        let triage = query("triage");
        assert_eq!(triage.len(), 1);
        assert_eq!(triage[0].id, Uuid::from_u128(1));

        assert!(
            query("claude").is_empty(),
            "the agent is metadata, not a title"
        );
        assert!(
            query("Free-standing title").is_empty(),
            "the session title is display metadata, not a search haystack"
        );
        assert!(query("web").is_empty(), "the repo is metadata, not a title");
        assert!(
            query("web release").is_empty(),
            "every term must match the title"
        );

        let release = query("release");
        assert_eq!(release.len(), 1);
        assert_eq!(release[0].name, "release");

        assert!(query("zzz-not-a-run").is_empty());
    }

    #[test]
    fn searching_preserves_the_filter_and_scopes_the_counts() {
        let tasks = vec![
            task(1, "repo:favetto/alpha", TaskStatus::Failed, at(-10)),
            task(2, "repo:favetto/alpha-two", TaskStatus::Succeeded, at(-5)),
        ];
        let list = build(&tasks, &[], "alpha", TaskFilter::Failed, None, at(0));
        assert_eq!(list.matched, 2);
        assert_eq!(list.counts, [2, 0, 0, 1, 1]);
        assert_eq!(list.rows.len(), 1);
        assert_eq!(list.rows[0].id, Uuid::from_u128(1));
        assert_eq!(list.rows[0].name, "alpha");

        // The All segment keeps both, so the filter is genuinely preserved.
        let all = build(&tasks, &[], "alpha", TaskFilter::All, None, at(0));
        assert_eq!(all.rows.len(), 2);
    }

    #[test]
    fn filtered_empty_is_distinct_from_truly_empty() {
        let empty = build(&[], &[], "", TaskFilter::All, None, at(0));
        assert!(empty.is_truly_empty());
        assert!(!empty.is_filtered_empty());

        let tasks = fixture();
        let unmatched = build(&tasks, &[], "zzz-not-a-run", TaskFilter::All, None, at(0));
        assert!(!unmatched.is_truly_empty());
        assert!(unmatched.is_filtered_empty());
        assert_eq!(unmatched.matched, 0);
        assert_eq!(unmatched.counts, [0; TaskFilter::COUNT]);
    }

    #[test]
    fn rows_are_newest_first_without_a_query() {
        let list = build(&fixture(), &[], "", TaskFilter::All, None, at(0));
        let ids: Vec<_> = list.rows.iter().map(|row| row.id).collect();
        assert_eq!(ids.first(), Some(&Uuid::from_u128(6)));
        assert_eq!(ids.last(), Some(&Uuid::from_u128(1)));
        assert!(list
            .rows
            .windows(2)
            .all(|pair| pair[0].created_at >= pair[1].created_at));
    }

    #[test]
    fn selection_survives_updates_until_the_id_disappears() {
        let now = at(0);
        let tasks = vec![
            task(1, "one", TaskStatus::Succeeded, at(-30)),
            task(2, "two", TaskStatus::Succeeded, at(-20)),
            task(3, "three", TaskStatus::Succeeded, at(-10)),
        ];
        let list = build(&tasks, &[], "", TaskFilter::All, None, now);
        let two = Uuid::from_u128(2);
        assert_eq!(list.selected_id(Some(two), 0), Some(two));
        assert_eq!(list.resolve_index(Some(two), 0), Some(1));

        let without_two: Vec<_> = tasks.into_iter().filter(|task| task.id != two).collect();
        let list = build(&without_two, &[], "", TaskFilter::All, None, now);
        // The id is gone: keep the index, clamped to the new list.
        assert_eq!(list.resolve_index(Some(two), 1), Some(1));
        assert_eq!(list.resolve_index(Some(two), 999), Some(1));
        assert_eq!(list.resolve_index(None, 999), Some(1));

        let empty = build(&[], &[], "", TaskFilter::All, None, now);
        assert_eq!(empty.selected_id(Some(two), 1), None);
    }

    #[test]
    fn terminal_rows_are_retryable_and_live_rows_cancellable() {
        for status in [
            TaskStatus::Pending,
            TaskStatus::Running,
            TaskStatus::AwaitingInput,
        ] {
            assert!(can_cancel(status));
            assert!(!can_retry(status));
            assert!(!can_delete(status));
            assert!(!is_terminal(status));
        }
        for status in [
            TaskStatus::Succeeded,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
        ] {
            assert!(!can_cancel(status));
            assert!(can_retry(status));
            assert!(can_delete(status));
            assert!(is_terminal(status));
        }
    }

    #[test]
    fn task_commands_map_to_their_rpc_and_status_guard() {
        assert_eq!(TaskCommand::Cancel.action(), Some(TaskAction::Cancel));
        assert_eq!(TaskCommand::Retry.action(), Some(TaskAction::Retry));
        assert_eq!(TaskCommand::Delete.action(), None);

        assert!(TaskCommand::Delete.can_apply(TaskStatus::Succeeded));
        assert!(TaskCommand::Delete.can_apply(TaskStatus::Failed));
        assert!(TaskCommand::Delete.can_apply(TaskStatus::Cancelled));
        for status in [
            TaskStatus::Pending,
            TaskStatus::Running,
            TaskStatus::AwaitingInput,
        ] {
            assert!(!TaskCommand::Delete.can_apply(status), "{status:?}");
        }
    }

    #[test]
    fn rows_never_panic_on_unusual_agent_strings_and_are_sorted() {
        let tasks = vec![
            task(1, "first", TaskStatus::Running, at(-20)),
            task(2, "second", TaskStatus::Running, at(-10)),
        ];
        let sessions = vec![
            session("s1", Some(Uuid::from_u128(1)), ""),
            session("s2", Some(Uuid::from_u128(2)), "agent/with spaces ⚙"),
        ];
        let list = build(&tasks, &sessions, "second", TaskFilter::All, None, at(0));
        assert_eq!(list.rows.len(), 1);
        assert_eq!(list.rows[0].agent.as_deref(), Some("agent/with spaces ⚙"));
        assert_eq!(list.rows[0].status_kind(), StatusKind::Running);
    }

    #[test]
    fn usage_cost_is_summed_from_the_matching_sessions() {
        let now = at(0);
        let mut running = task(7, "repo:favetto/costly", TaskStatus::Running, at(-10));
        running.started_at = Some(at(-10));
        let mut first = session("s7", Some(running.id), "opencode");
        first.usage = Some(AgentUsage {
            cost_usd: Some(0.0123),
            ..AgentUsage::default()
        });
        let mut second = session("s8", Some(running.id), "opencode");
        second.usage = Some(AgentUsage {
            cost_usd: Some(0.0077),
            ..AgentUsage::default()
        });

        let list = build(&[running], &[first, second], "", TaskFilter::All, None, now);
        let row = list.rows.first().expect("row");
        assert_eq!(row.cost, Some(AgentCost::usd(0.02)));
        assert_eq!(
            inbox::format_cost(row.cost.as_ref()).as_deref(),
            Some("$0.0200")
        );
        assert_eq!(row.duration, Some(Duration::from_secs(10 * 60)));
    }

    #[test]
    fn finished_run_cost_falls_back_to_the_task_usage() {
        let now = at(0);
        let mut done = task(9, "repo:favetto/done", TaskStatus::Succeeded, at(-10));
        done.latest_usage = Some(AgentUsage {
            input_tokens: 10,
            output_tokens: 2,
            cost_usd: Some(0.04),
            ..AgentUsage::default()
        });

        let list = build(&[done], &[], "", TaskFilter::All, None, now);
        let row = list.rows.first().expect("row");
        assert_eq!(row.cost, Some(AgentCost::usd(0.04)));
        assert_eq!(
            inbox::format_cost(row.cost.as_ref()).as_deref(),
            Some("$0.0400")
        );
    }

    #[test]
    fn rows_prefer_the_live_session_title_and_trim_it() {
        let now = at(0);
        let mut running = task(1, "repo:favetto/live", TaskStatus::Running, at(-10));
        running.started_at = Some(at(-10));
        running.session_title = Some("Old persisted title".to_string());
        let mut live = session("s1", Some(running.id), "opencode");
        live.title = Some("  Live title  ".to_string());

        let list = build(&[running], &[live], "", TaskFilter::All, None, now);
        let row = list.rows.first().expect("row");
        assert_eq!(row.session_title.as_deref(), Some("Live title"));
    }

    #[test]
    fn finished_rows_fall_back_to_the_persisted_task_title() {
        let now = at(0);
        let mut done = task(1, "repo:favetto/done", TaskStatus::Succeeded, at(-10));
        done.session_title = Some("Persisted title".to_string());

        let list = build(&[done], &[], "", TaskFilter::All, None, now);
        let row = list.rows.first().expect("row");
        assert_eq!(row.session_title.as_deref(), Some("Persisted title"));
    }

    #[test]
    fn empty_and_whitespace_only_titles_are_ignored() {
        let now = at(0);
        let mut done = task(1, "done", TaskStatus::Succeeded, at(-10));
        done.session_title = Some("   ".to_string());
        let mut running = task(2, "live", TaskStatus::Running, at(-5));
        running.started_at = Some(at(-5));
        let mut live = session("s2", Some(running.id), "opencode");
        live.title = Some("".to_string());

        let list = build(&[done, running], &[live], "", TaskFilter::All, None, now);
        assert!(list.rows.iter().all(|row| row.session_title.is_none()));
    }

    #[test]
    fn a_row_without_a_title_keeps_a_none_title() {
        let list = build(&fixture(), &[], "", TaskFilter::All, None, at(0));
        assert!(list.rows.iter().all(|row| row.session_title.is_none()));
    }

    #[test]
    fn non_usd_usage_cost_keeps_its_unit() {
        let now = at(0);
        let mut running = task(7, "repo:favetto/credits", TaskStatus::Running, at(-10));
        running.started_at = Some(at(-10));
        let mut session = session("s7", Some(running.id), "opencode");
        session.usage = Some(AgentUsage {
            cost: Some(AgentCost::new(2.5, "credits")),
            ..AgentUsage::default()
        });

        let list = build(&[running], &[session], "", TaskFilter::All, None, now);
        let row = list.rows.first().expect("row");
        assert_eq!(row.cost, Some(AgentCost::new(2.5, "credits")));
        assert_eq!(
            inbox::format_cost(row.cost.as_ref()).as_deref(),
            Some("2.5000 credits")
        );
    }

    #[test]
    fn filter_cycling_wraps() {
        assert_eq!(TaskFilter::All.cycle(-1), TaskFilter::Succeeded);
        assert_eq!(TaskFilter::Succeeded.cycle(1), TaskFilter::All);
        assert_eq!(TaskFilter::All.cycle(2), TaskFilter::Awaiting);
        assert_eq!(TaskFilter::All.label(), "All");
        assert_eq!(TaskFilter::Awaiting.label(), "Awaiting input");
    }
}
