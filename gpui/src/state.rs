//! The client's GPUI entity: connection state, routing, settings and the last
//! ping.
//!
//! Only one [`ClientState`] exists (created by the root view). It owns the
//! [`Runtime`] and a foreground task that drains runtime updates; every UI
//! observation is a read of this entity, so there are no global statics
//! (docs/design/gpui-client.md §4).
//!
//! Step 03 adds the active route and the pushed-detail flag that drive the
//! shell. Steps 04–05 add the shared task/session snapshot and list models;
//! step 06 adds the opened run's output, structured feed, attempt table and
//! permission reply.

#![allow(dead_code)] // Accessors and `ping()` are consumed by the views in steps 03+.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use favetto_wire::elicitation::ElicitationReply;
use favetto_wire::model::{
    AgentActivity, AgentAuthState, AgentAuthStatus, AgentCatalogEntry, AgentCommand,
    AgentLoadState, AgentPlanEntry, AgentSessionInfo, AgentUsage, EventKind, InputReply, RepoInfo,
    SessionConfigOption, SessionConfigValue, SessionModes, Task, TaskStatus,
};
use favetto_wire::Timestamp;
use gpui::{ClipboardItem, Context, FocusHandle, Task as GpuiTask, WindowAppearance};

#[cfg(test)]
use crate::agent::AgentModelSelection;
use crate::agent::{AgentProviderCatalog, StandaloneAgent};
use crate::catalog::{AgentChoice, CatalogState, OneShotFocus};
use crate::config::{
    self, ClientConfig, Density, EditorConfig, TerminalConfig, ThemeChoice, Thinking,
};
use crate::conversation::{Conversation, ConversationTarget};
use crate::daemon_config::{DaemonConfigState, DaemonConfigStatus};
use crate::detail::{DetailTab, PendingElicitation, PendingRequest, TaskDetail};
use crate::diff::{DiffSide, DiffState};
use crate::file_ref::{OpenFileRequest, RepoPath, RevealFileRequest};
use crate::file_view::{AcceptOutcome, FileViewState};
use crate::files::{RepoFiles, RepoFilesSnapshot};
use crate::inbox::{self, InboxKey, InboxRows};
use crate::launch::{self, LaunchFailure};
use crate::layout::FilesPanelWidth;
use crate::load::Loadable;
use crate::quick_tasks::{QuickTaskPicker, QuickTaskRow};
use crate::repos::{self, repo_checkout, RepoCheckout, RepoPicker};
use crate::routes::Route;
use crate::runtime::{PingSnapshot, Runtime, Update};
use crate::schedules::{
    self, ScheduleDeleteConfirm, ScheduleEditor, ScheduleField, SchedulesState,
};
use crate::selectable_text::SelectableTextLayout;
use crate::selection::{SelectionStore, TextSelection};
use crate::session_menu::{self, SessionMenu, SessionMenuAction, SessionMenuRow};
use crate::settings::{
    EditorField, SettingsActivate, SettingsFocus, SettingsSection, SettingsState, TerminalField,
};
use crate::sse::Push;
use crate::tasks::{self, TaskAction, TaskCommand, TaskFilter, TaskList, TaskRow};
use crate::text_element::{TextEditState, TextHost};
use crate::text_input::{TextInput, TextTarget};
use crate::theme::Theme;
use crate::transport::ClientError;
use crate::workflow::{self, WorkflowCancelConfirm, WorkflowDetail, WorkflowRow};

/// How long a toast stays on screen before dismissing itself.
const TOAST_LINGER: Duration = Duration::from_secs(6);

/// The one success message every clipboard write shows.
pub const COPIED_TOAST: &str = "Copied to clipboard.";

/// Rows moved by PageUp/PageDown on the Inbox history.
const LIST_PAGE_ROWS: usize = 10;

/// Rows moved by PageUp/PageDown in the Agent session panel.
const SESSION_PANEL_PAGE: usize = 8;

/// What the status line renders, derived from the transport.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionState {
    /// The first connection attempt has not finished yet.
    #[default]
    Connecting,
    /// The SSE stream is open and RPC calls are expected to succeed.
    Connected,
    /// The stream dropped and the reader is backing off before retrying.
    Reconnecting { attempt: u32, delay_ms: u64 },
    /// The daemon rejected the bearer token. `token_path` is the file to fix.
    Unauthorized { token_path: String },
    /// The runtime could not start, or the transport was not configured.
    Disconnected { message: String },
}

impl ConnectionState {
    /// A status-bar label. Status is never color-only: this string accompanies
    /// the colored dot (docs §3 accessibility note).
    pub fn label(&self) -> String {
        match self {
            Self::Connecting => "Connecting…".to_string(),
            Self::Connected => "Connected".to_string(),
            Self::Reconnecting { attempt, delay_ms } => {
                format!(
                    "Reconnecting (attempt {attempt}, retry in {:.0}s)",
                    *delay_ms as f64 / 1_000.0
                )
            }
            Self::Unauthorized { token_path } => {
                format!("Unauthorized — check the token in {token_path}")
            }
            Self::Disconnected { message } => format!("Disconnected — {message}"),
        }
    }

    /// True only when the stream is live.
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }
}

/// The compact status of the last `system.ping` round trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PingStatus {
    /// No ping has completed yet.
    Waiting,
    /// The last ping succeeded.
    Ok,
    /// The last ping failed.
    Failed,
}

impl PingStatus {
    /// An accessible label describing the ping status without relying on color.
    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Ping waiting",
            Self::Ok => "Ping succeeded",
            Self::Failed => "Ping failed",
        }
    }
}

/// The first-fetch state of the shared task snapshot. The merged Inbox reads
/// `tasks.list` + `agents.list`, so its urgency queue and history share one
/// skeleton / error state (and one refresh, never two competing round trips).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SnapshotStatus {
    /// The first (`or a retried`) fetch is in flight and there are no rows yet.
    #[default]
    Loading,
    /// A snapshot has been folded in.
    Loaded,
    /// The last fetch failed; rows are kept when an older snapshot exists.
    Failed { message: String },
}

/// The semantic tone of a toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    /// Neutral information (an action did not apply).
    Info,
    /// The action succeeded.
    Success,
    /// The action failed and was rolled back.
    Error,
}

/// A short, self-dismissing message above the status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    /// The tone.
    pub kind: ToastKind,
    /// The message. It names the task and the consequence, not just the RPC.
    pub message: String,
    /// Monotonic id so a stale timer cannot dismiss a newer toast.
    id: u64,
}

/// A cancel/retry/delete awaiting explicit confirmation (docs §2, Hick's Law:
/// the destructive action is separated from the row and names the task).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskConfirm {
    /// Which RPC will run.
    pub action: TaskCommand,
    /// The task the action applies to.
    pub task_id: uuid::Uuid,
    /// The display name shown in the dialog.
    pub task_name: String,
}

impl TaskConfirm {
    /// The dialog title.
    pub fn title(&self) -> &'static str {
        match self.action {
            TaskCommand::Cancel => "Cancel task",
            TaskCommand::Retry => "Retry task",
            TaskCommand::Delete => "Delete run",
        }
    }

    /// The confirm button label.
    pub fn confirm_label(&self) -> &'static str {
        match self.action {
            TaskCommand::Cancel => "Cancel task",
            TaskCommand::Retry => "Retry task",
            TaskCommand::Delete => "Delete run",
        }
    }

    /// Whether the confirm button uses the destructive style. Cancel and delete
    /// are mutually exclusive by status, so at most one visible control is
    /// danger-colored (docs §2, Von Restorff).
    pub fn danger(&self) -> bool {
        matches!(self.action, TaskCommand::Cancel | TaskCommand::Delete)
    }

    /// The consequence, with the task name in quotes.
    pub fn body(&self) -> String {
        match self.action {
            TaskCommand::Cancel => format!(
                "Cancel '{}'? Any in-flight agent process is stopped.",
                self.task_name
            ),
            TaskCommand::Retry => format!(
                "Retry '{}'? Its prior run history is preserved.",
                self.task_name
            ),
            TaskCommand::Delete => format!(
                "Delete '{}'? This permanently removes the run and all of its recorded \
                 attempts from Favetto history. Their token and cost usage disappears from \
                 usage stats, any worktree and branch is cleaned up, and workflow members \
                 lose this dependency edge. The agent provider's own transcript is not \
                 deleted. This cannot be undone.",
                self.task_name
            ),
        }
    }
}

/// The row and detail snapshot an optimistic `tasks.delete` removed. Kept only
/// until the RPC replies, so a failure can restore the exact prior surface.
#[derive(Debug)]
struct DeletedTaskSnapshot {
    /// The removed task row, re-inserted at `index` on rollback.
    task: Task,
    /// The row's position in the snapshot at removal time.
    index: usize,
    /// The detail that was open for this task, if any.
    detail: Option<TaskDetail>,
    /// Whether the narrow layout was showing that detail page.
    detail_open: bool,
}

/// Cached derivations of the task/session snapshot.
///
/// A view renders on every clock tick and every live push. Rebuilding the
/// filtered run list, its de-duplicated history and the Inbox urgency grouping
/// on each frame would clone the whole snapshot repeatedly, so all three are
/// memoized by the snapshot revision plus the search query/filter. The cached
/// values are shared with `Rc`, so a view receives a cheap handle rather than a
/// clone.
#[derive(Debug, Default)]
struct DerivedSnapshot {
    revision: u64,
    inbox: Option<Rc<InboxRows>>,
    task_revision: u64,
    task_query: String,
    task_filter: TaskFilter,
    tasks: Option<Rc<TaskList>>,
    inbox_history: Option<Rc<Vec<TaskRow>>>,
    launch: Option<Rc<Vec<LaunchFailure>>>,
}

/// The single client entity.
pub struct ClientState {
    connection: ConnectionState,
    config: ClientConfig,
    last_ping: Option<PingSnapshot>,
    last_error: Option<String>,
    /// The active top-level surface (owned here so views and the palette agree).
    active_route: Route,
    /// On narrow windows the detail region is a pushed page; this is the flag
    /// the root view uses instead of rendering a third column.
    detail_open: bool,
    /// The latest `tasks.list` snapshot.
    tasks: Vec<Task>,
    /// The flattened live sessions from `agents.list`.
    sessions: Vec<AgentSessionInfo>,
    /// Bumped whenever `tasks` or `sessions` change; keys the derived cache.
    snapshot_revision: u64,
    /// Memoized Inbox derivations (see [`DerivedSnapshot`]).
    derived: RefCell<DerivedSnapshot>,
    /// The configured agent roster (the one-shot picker).
    agents: Vec<AgentCatalogEntry>,
    /// The Catalog surface: entries, filter, preview and the launch sheets.
    catalog: CatalogState,
    /// First-fetch skeleton / error state for the shared task snapshot.
    snapshot_status: SnapshotStatus,
    /// The one highlighted row over the merged visual order (Needs you first,
    /// then history), preserved by identity across refreshes.
    inbox_selected: Option<InboxKey>,
    /// The merged Inbox status filter (five segments, one dimension).
    tasks_filter: TaskFilter,
    /// The fuzzy-search query. It survives filter changes.
    tasks_query: TextInput,
    /// True while typed characters go to the Inbox search field (`/`).
    tasks_search_active: bool,
    /// True while the toolbar's Needs you lens isolates the urgency queue.
    needs_lens: bool,
    /// Launch failures the user dismissed in this client process, keyed by
    /// `(task id, attempt)` so a fresh attempt warns again.
    dismissed_launch_failures: HashSet<launch::LaunchKey>,
    /// The cancel/retry/delete awaiting confirmation.
    task_confirm: Option<TaskConfirm>,
    /// The snapshot an in-flight optimistic delete removed, for a guarded
    /// rollback if the RPC fails.
    deleted_task: Option<DeletedTaskSnapshot>,
    /// The current toast and its monotonic id.
    toast: Option<Toast>,
    toast_id: u64,
    /// The run opened from a list (step 06 renders its detail).
    selected_task: Option<uuid::Uuid>,
    /// The open detail's output, structured feed and attempt table.
    detail: Option<TaskDetail>,
    /// The free-standing Agent panel, kept alive across route switches.
    standalone: StandaloneAgent,
    /// The selected workflow root in the Workflows list.
    workflow_root: Option<uuid::Uuid>,
    /// The selected root's runtime inspect joined with cached dependencies.
    workflow_detail: Option<WorkflowDetail>,
    /// The last raw `workflow.inspect`, kept so a fresh task snapshot can
    /// re-join dependency labels without another RPC.
    workflow_inspect: Option<favetto_wire::workflow::WorkflowInspect>,
    /// True while a `workflow.inspect` read is in flight.
    workflow_loading: bool,
    /// A `task.updated` arrived while the inspect read was in flight; reload
    /// once it lands (coalesced, never one RPC per push).
    workflow_dirty: bool,
    /// The root cancel awaiting confirmation.
    workflow_confirm: Option<WorkflowCancelConfirm>,
    /// The detail before an optimistic root cancel, for a guarded rollback.
    workflow_cancel_previous: Option<WorkflowDetail>,
    /// The prior row for each retry in flight, for a guarded rollback.
    workflow_retry_previous: HashMap<uuid::Uuid, WorkflowRow>,
    /// The Schedules surface: rows, the edit sheet and the delete dialog.
    schedules: SchedulesState,
    /// The Settings draft, test result and logical focus.
    settings: SettingsState,
    /// The daemon's raw global `config.toml` draft and save/validation state.
    daemon_config: DaemonConfigState,
    /// The known-repos registry from `repos.list`.
    repos: Vec<RepoInfo>,
    /// The daemon-wide active repo name; `None` is the global view.
    active_repo: Option<String>,
    /// Whether `repos.list` has answered at least once, so the label can say
    /// `global` rather than `—`.
    repos_loaded: bool,
    /// The searchable switcher's transient state.
    repo_picker: RepoPicker,
    /// The Changes surface: target list, selected endpoints, file list and the
    /// lazily loaded unified hunks.
    diff: DiffState,
    /// The Files panel's pure tree, snapshot, expansion and selection.
    repo_files: RepoFiles,
    /// The `repos.files` request state, with stale-reply protection.
    repo_files_load: Loadable<RepoFilesSnapshot>,
    /// Whether the left-docked Files panel is open (session-scoped).
    files_panel_open: bool,
    /// The Files panel's stored width (session-scoped).
    files_panel_width: FilesPanelWidth,
    /// Whether typed characters go to the Files filter.
    files_filter_active: bool,
    /// The Files filter text (session-scoped).
    files_filter: TextInput,
    /// The read-only Files file viewer state (one file at a time).
    file_view: FileViewState,
    /// The docked left width the shell reserved for Files on the last frame.
    workspace_left_dock: f32,
    /// The Ctrl+P quick-launch picker, independent of the Catalog surface.
    quick_tasks: QuickTaskPicker,
    /// The focus handle the shell keeps while a route-level text field is
    /// active. Platform IME/paste is registered against it.
    shell_focus: Option<FocusHandle>,
    /// Shaped-line caches used by click-to-place-caret and drag selection.
    text_edit: TextEditState,
    /// Read-only selections and the shaped layouts mouse hit-testing needs.
    read_only_selection: SelectionStore,
    selectable_layouts: HashMap<u64, SelectableTextLayout>,
    /// The foreground task that drains [`Runtime`] updates. Declared before the
    /// runtime so dropping the entity cancels the drain first.
    drain: Option<GpuiTask<()>>,
    runtime: Option<Runtime>,
}

impl ClientState {
    /// Load the settings, start the runtime, and begin draining updates.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let config = config::load();
        let mut last_error = config.warnings.first().cloned();
        let mut snapshot_status = SnapshotStatus::Loading;
        let mut settings = SettingsState::new(&config.endpoint, config.token_override());
        settings.set_editor(&config.editor);
        settings.set_terminal(&config.terminal);

        let (runtime, connection, drain) = match Runtime::spawn(config.clone()) {
            Ok(runtime) => {
                let updates = runtime.updates();
                let drain = cx.spawn(async move |weak, cx| {
                    while let Ok(update) = updates.recv().await {
                        let alive = weak
                            .update(cx, |this: &mut Self, cx| {
                                this.apply(update, cx);
                                cx.notify();
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                });
                (Some(runtime), ConnectionState::Connecting, Some(drain))
            }
            Err(message) => {
                if last_error.is_none() {
                    last_error = Some(message.clone());
                }
                snapshot_status = SnapshotStatus::Failed {
                    message: message.clone(),
                };
                (None, ConnectionState::Disconnected { message }, None)
            }
        };

        let mut state = Self {
            connection,
            config,
            last_ping: None,
            last_error,
            active_route: Route::default(),
            detail_open: false,
            tasks: Vec::new(),
            sessions: Vec::new(),
            snapshot_revision: 0,
            derived: RefCell::new(DerivedSnapshot::default()),
            agents: Vec::new(),
            catalog: CatalogState::default(),
            snapshot_status: snapshot_status.clone(),
            inbox_selected: None,
            tasks_filter: TaskFilter::default(),
            tasks_query: TextInput::default(),
            tasks_search_active: false,
            needs_lens: false,
            dismissed_launch_failures: HashSet::new(),
            task_confirm: None,
            deleted_task: None,
            toast: None,
            toast_id: 0,
            selected_task: None,
            detail: None,
            standalone: StandaloneAgent::default(),
            workflow_root: None,
            workflow_detail: None,
            workflow_inspect: None,
            workflow_loading: false,
            workflow_dirty: false,
            workflow_confirm: None,
            workflow_cancel_previous: None,
            workflow_retry_previous: HashMap::new(),
            schedules: SchedulesState::default(),
            settings,
            daemon_config: DaemonConfigState::default(),
            repos: Vec::new(),
            active_repo: None,
            repos_loaded: false,
            repo_picker: RepoPicker::default(),
            diff: DiffState::default(),
            repo_files: RepoFiles::default(),
            repo_files_load: Loadable::default(),
            files_panel_open: false,
            files_panel_width: FilesPanelWidth::default(),
            files_filter_active: false,
            files_filter: TextInput::default(),
            file_view: FileViewState::default(),
            workspace_left_dock: 0.0,
            quick_tasks: QuickTaskPicker::default(),
            shell_focus: None,
            text_edit: TextEditState::default(),
            read_only_selection: SelectionStore::default(),
            selectable_layouts: HashMap::new(),
            runtime,
            drain,
        };
        if let SnapshotStatus::Failed { message } = snapshot_status {
            state.catalog.fail(message);
        }
        state
    }

    /// Fold one runtime update into the entity.
    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Connection(connection) => {
                let became_connected = connection.is_connected() && !self.connection.is_connected();
                self.connection = connection;
                // Re-validate the RPC path and load the Inbox whenever the
                // stream (re)connects, so a recovered daemon also fills the
                // landing surface (docs §2, Doherty: no manual refresh).
                if became_connected {
                    self.ping();
                    self.refresh_snapshot();
                    self.refresh_catalog();
                    self.refresh_schedules();
                    self.refresh_repos();
                    // The Files panel refreshes on reconnect only while it is
                    // open; opening it later fetches on demand.
                    if self.files_panel_open {
                        self.refresh_repo_files();
                    }
                    self.refresh_daemon_config();
                    if self.active_route == Route::Changes {
                        self.refresh_diff();
                    }
                } else if !self.connection.is_connected()
                    && !self.has_snapshot_data()
                    && matches!(
                        &self.connection,
                        ConnectionState::Unauthorized { .. } | ConnectionState::Disconnected { .. }
                    )
                {
                    // There may never be a Connected transition to fill the
                    // first fetch; show the fix and a Retry instead of a
                    // skeleton that never resolves.
                    self.snapshot_status = SnapshotStatus::Failed {
                        message: self.connection.label(),
                    };
                    if !self.catalog.has_entries() {
                        self.catalog.fail(self.connection.label());
                    }
                }
            }
            Update::Ping(snapshot) => {
                // A rejected token is a connection-level fact, whichever
                // transport noticed it first.
                if snapshot
                    .result
                    .as_ref()
                    .err()
                    .is_some_and(ClientError::is_unauthorized)
                {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                self.last_ping = Some(snapshot);
            }
            Update::Push(push) => {
                match push.as_ref() {
                    // Fold the row immediately (Doherty: a local change within
                    // 100 ms), then reload to pick up the session/request text.
                    Push::TaskUpdated(task) => {
                        // The open workflow view gets the row immediately, then
                        // one coalesced inspect reload (Doherty Threshold).
                        let workflow_root = self
                            .workflow_detail
                            .as_ref()
                            .filter(|detail| {
                                detail.root_id == task.root_or_self() || detail.root_id == task.id
                            })
                            .map(|detail| detail.root_id);
                        if let Some(root_id) = workflow_root {
                            if let Some(detail) = &mut self.workflow_detail {
                                detail.apply_task(task);
                            }
                            if self.active_route == Route::Workflows {
                                self.load_workflow_inspect(root_id);
                            }
                        }
                        let open =
                            self.detail.as_ref().map(|detail| detail.task_id) == Some(task.id);
                        let was_terminal = self
                            .detail
                            .as_ref()
                            .and_then(TaskDetail::status)
                            .is_some_and(tasks::is_terminal);
                        let attempt_changed = self
                            .detail
                            .as_ref()
                            .and_then(|detail| detail.task.as_ref())
                            .is_some_and(|existing| existing.attempt != task.attempt);
                        self.upsert_task(task.as_ref().clone());
                        if open {
                            if let Some(detail) = &mut self.detail {
                                detail.update_summary(task.as_ref().clone());
                            }
                            // A finished run persists its output and final
                            // attempt row, and a retry starts a fresh feed;
                            // both need the detail reads again.
                            if attempt_changed || (!was_terminal && tasks::is_terminal(task.status))
                            {
                                self.load_detail(task.id);
                            }
                            if attempt_changed {
                                // A retry owns a fresh agent conversation; resolve
                                // it again instead of showing the previous one.
                                self.start_session_restore(task.id);
                            }
                        }
                        self.refresh_snapshot();
                    }
                    // A run was permanently deleted. Remove it from every
                    // client surface instead of upserting a row that no longer
                    // exists; an open detail is closed.
                    Push::TaskDeleted(push) => {
                        let id = push.id;
                        let workflow_root = self.workflow_detail.as_ref().and_then(|detail| {
                            (detail.root_id == id || detail.rows.iter().any(|row| row.id == id))
                                .then_some(detail.root_id)
                        });
                        let _ = self.remove_task_for_delete(id);
                        if self.active_route == Route::Workflows {
                            if let Some(root_id) = workflow_root {
                                self.load_workflow_inspect(root_id);
                            }
                        }
                        self.refresh_snapshot();
                    }
                    // Fold one structured event into each open conversation it
                    // belongs to, then reconcile the session roster (the
                    // permission banner's authoritative source).
                    Push::AgentEvent(event) => {
                        let sessions = self.sessions.clone();
                        let task_match = self
                            .detail
                            .as_ref()
                            .is_some_and(|detail| detail.accepts_event(event, &sessions));
                        if task_match {
                            if let Some(detail) = &mut self.detail {
                                detail.push_event(event.clone());
                                detail.sync_elicitation(&sessions);
                            }
                        }
                        let standalone_match = self.standalone.fold_event(event, &sessions);
                        if standalone_match {
                            self.standalone.conversation.sync_elicitation(&sessions);
                        }
                        // The cancelled turn's Idle event is the final feedback
                        // for an interrupt: re-enable the control and confirm
                        // that the agent stopped without cancelling the task.
                        if matches!(
                            event.event,
                            favetto_wire::model::AgentStateEvent::Idle { .. }
                        ) {
                            let task_pending = self.detail.as_ref().is_some_and(|detail| {
                                detail.turn_cancel_pending.as_deref()
                                    == Some(event.session_id.as_str())
                            });
                            let agent_pending =
                                self.standalone.conversation.turn_cancel_pending.as_deref()
                                    == Some(event.session_id.as_str());
                            if task_pending {
                                if let Some(detail) = self.detail.as_mut() {
                                    detail.turn_cancel_pending = None;
                                }
                            }
                            if agent_pending {
                                self.standalone.conversation.turn_cancel_pending = None;
                            }
                            if task_pending || agent_pending {
                                self.show_toast(
                                    ToastKind::Success,
                                    "The agent's current turn stopped.".to_string(),
                                    cx,
                                );
                            }
                        }
                        self.refresh_snapshot();
                    }
                    // A blocked or resolved prompt changes the agent roster,
                    // which only `agents.list` can reconcile. Apply the activity
                    // locally first so the spinner is immediate, then refresh.
                    Push::AgentState(state) => {
                        let sessions = self.sessions.clone();
                        if let Some(detail) = self.detail.as_mut() {
                            if detail
                                .conversation
                                .owns_session(&state.session_id, &sessions)
                            {
                                detail.conversation.apply_activity(state.activity.clone());
                            }
                        }
                        self.standalone.fold_activity(
                            &state.session_id,
                            state.activity.clone(),
                            &sessions,
                        );
                        self.refresh_snapshot();
                    }
                    // The active repository changed on disk (editor save, add,
                    // delete, stage, commit, branch switch). Refresh every open
                    // checkout surface for that repo; pushes for another repo
                    // or the global view are ignored.
                    Push::RepoChanged { repo } => {
                        if self.active_repo.as_deref() == Some(repo.as_str()) {
                            if self.files_panel_open {
                                self.refresh_repo_files();
                            }
                            if self.active_route == Route::Changes {
                                self.refresh_diff();
                            }
                            if self
                                .file_view
                                .target()
                                .is_some_and(|target| target.repo == *repo)
                            {
                                self.refresh_file_viewer_live(cx);
                            }
                        }
                    }
                    // The definition files changed on disk: reload the list and
                    // drop the cached source so the preview shows the new text.
                    Push::CatalogUpdated => {
                        self.catalog.invalidate_preview();
                        self.refresh_catalog();
                        // `repos.add`/`remove`/`activate` all publish this push,
                        // so another client's switch reaches the bar and scope.
                        self.refresh_repos();
                    }
                    // A cron tick recomputes the fired schedule's next run; one
                    // list read keeps the table's countdown honest.
                    Push::Event(event) => {
                        if event.kind == EventKind::CronTick
                            && self.active_route == Route::Schedules
                        {
                            self.refresh_schedules();
                        }
                    }
                    Push::AgentExit(exit) => {
                        let stopped = self.standalone.record_exit(exit.clone());
                        if stopped {
                            self.standalone.conversation.activity = None;
                            self.standalone.conversation.turn_pending = false;
                        }
                        self.refresh_snapshot();
                        self.refresh_agent_session_history();
                    }
                    Push::UnsupportedAgentEvent { .. } => {}
                    Push::Unknown(_) => {}
                }
            }
            Update::Cursor(_) => {}
            Update::Malformed(message) => self.last_error = Some(message),
            Update::SnapshotLoaded {
                tasks,
                sessions,
                agents,
            } => {
                self.tasks = tasks;
                self.sessions = sessions;
                self.agents = agents;
                self.touch_snapshot();
                self.snapshot_status = SnapshotStatus::Loaded;
                // A cancelled turn that has already stopped may never deliver
                // its Idle push before the roster refresh. Re-enable the control
                // here as a second, roster-based signal.
                let interrupted = self
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.turn_cancel_pending.clone());
                if let Some(session_id) = interrupted {
                    let stopped = self
                        .sessions
                        .iter()
                        .find(|session| session.id == session_id)
                        .is_none_or(|session| {
                            !session.running
                                || session.activity
                                    == Some(favetto_wire::model::AgentActivity::Idle)
                        });
                    if stopped {
                        if let Some(detail) = self.detail.as_mut() {
                            detail.turn_cancel_pending = None;
                        }
                        self.show_toast(
                            ToastKind::Success,
                            "The agent's current turn stopped.".to_string(),
                            cx,
                        );
                    }
                }
                let sessions = self.sessions.clone();
                if let Some(detail) = self.detail.as_mut() {
                    detail.sync_elicitation(&sessions);
                    detail.conversation.sync_activity(&sessions);
                }
                self.sync_standalone_default_agent();
                let standalone_session = self.active_agent_session().cloned();
                self.standalone.sync_status(standalone_session.as_ref());
                self.standalone.conversation.sync_elicitation(&sessions);
                self.standalone.conversation.sync_activity(&sessions);
                // The Workflows root list is derived from this same snapshot,
                // so a recovered daemon fills it without another RPC. The open
                // root re-joins its dependency labels against the new rows.
                self.rejoin_workflow_detail();
                self.ensure_workflow_root();
            }
            Update::SnapshotFailed { error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                self.snapshot_status = SnapshotStatus::Failed {
                    message: error.to_string(),
                };
            }
            Update::CatalogLoaded { entries } => {
                if let Some(name) = self.catalog.set_entries(entries) {
                    self.load_catalog_preview(&name);
                }
            }
            Update::CatalogFailed { error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                self.catalog.fail(error.to_string());
            }
            Update::CatalogPreviewLoaded { name, markdown } => {
                self.catalog.set_preview(&name, markdown);
            }
            Update::CatalogPreviewFailed { name, error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                self.catalog.fail_preview(&name, error.to_string());
            }
            Update::CatalogLaunchFinished { name, result } => {
                match result {
                    Ok(task) => {
                        let task = *task;
                        if self
                            .catalog
                            .launch()
                            .is_some_and(|form| form.entry.name == name)
                        {
                            self.catalog.close_launch();
                        }
                        let display = inbox::task_display_name(&task.name).to_string();
                        self.upsert_task(task.clone());
                        // The new run is the best possible confirmation: land
                        // on its detail instead of leaving the user in a list
                        // where the row may not have arrived yet.
                        self.navigate(Route::Inbox);
                        self.open_task(task.id);
                        self.show_toast(ToastKind::Success, format!("Started '{display}'."), cx);
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if let Some(form) = self.catalog.launch_mut() {
                            if form.entry.name == name {
                                form.submitting = false;
                                form.server_error =
                                    Some(format!("The daemon rejected the launch: {error}."));
                            }
                        }
                    }
                }
            }
            Update::OneshotFinished { result } => match result {
                Ok(result) => {
                    let result = *result;
                    self.catalog.close_oneshot();
                    self.upsert_task(result.task.clone());
                    // The session is already live; fold it in so the detail
                    // header shows its agent and id without waiting for the
                    // next roster poll.
                    self.sessions.push(result.session);
                    self.touch_snapshot();
                    self.navigate(Route::Inbox);
                    self.open_task(result.task.id);
                    self.show_toast(
                        ToastKind::Success,
                        "Opened a new one-shot session.".to_string(),
                        cx,
                    );
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    if let Some(form) = self.catalog.oneshot_mut() {
                        form.submitting = false;
                        form.server_error =
                            Some(format!("The daemon could not open the session: {error}."));
                    }
                }
            },
            Update::AgentHistoryLoaded { result } => match result {
                Ok(history) => self.standalone.session_menu.set_history(history),
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.standalone
                        .session_menu
                        .fail_history(format!("Could not read session history: {error}."));
                }
            },
            Update::AgentEventsLoaded { session_id, result } => {
                // A reply for a session the panel has switched away from is
                // stale: the active conversation belongs to a different id.
                if self.standalone.session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                match result {
                    Ok(page) => self.standalone.conversation.merge_events(
                        page.session_id.clone().or(Some(session_id)),
                        page.events,
                        page.next_cursor,
                        page.plan,
                        page.commands,
                        0,
                    ),
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.standalone
                            .conversation
                            .fail_events(format!("Could not load the conversation: {error}."));
                    }
                }
                cx.notify();
            }
            Update::AgentProvidersLoaded { agent, result } => match result {
                Ok(catalog) => self.standalone.catalog_loaded(&agent, catalog.providers),
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.standalone
                        .catalog_failed(&agent, format!("Could not load models: {error}."));
                }
            },
            Update::AgentStartFinished { result } => match result {
                Ok(attached) => {
                    let previous = self.standalone.adopt(*attached);
                    if let Some(previous) = previous {
                        self.standalone.forget(&previous);
                        if let Some(runtime) = &self.runtime {
                            runtime.close_agent(previous);
                        }
                    }
                    if let Some(session_id) = self.standalone.session_id.clone() {
                        self.begin_standalone_events(session_id, cx);
                    }
                    let session = self.active_agent_session().cloned();
                    self.standalone.sync_status(session.as_ref());
                    self.refresh_snapshot();
                    self.refresh_agent_session_history();
                    self.show_toast(
                        ToastKind::Success,
                        "Started a free-standing agent session.".to_string(),
                        cx,
                    );
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.standalone.starting = false;
                    self.standalone.start_error =
                        Some(format!("The daemon could not start the session: {error}."));
                }
            },
            Update::AgentAttached { session_id, result } => {
                self.finish_agent_session_switch(session_id, result, cx);
            }
            Update::AgentClosed { session_id, result } => {
                let current = self.standalone.session_id.as_deref() == Some(session_id.as_str());
                match result {
                    Ok(_) => {
                        if current {
                            self.standalone.clear();
                        }
                        self.show_toast(
                            ToastKind::Success,
                            "Closed the agent session.".to_string(),
                            cx,
                        );
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if current {
                            self.standalone.closing = false;
                            self.standalone.close_error =
                                Some(format!("Could not close the session: {error}."));
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not close the agent session: {error}."),
                            cx,
                        );
                    }
                }
                self.refresh_snapshot();
                self.refresh_agent_session_history();
            }
            Update::ContextFilesLoaded { session_id, result } => {
                if let Err(error) = &result {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                }
                let result = result.map_err(|error| error.to_string());
                let mut matched = false;
                if let Some(detail) = self.detail.as_mut() {
                    matched = detail
                        .conversation
                        .context
                        .apply_files(&session_id, result.clone());
                    if matched {
                        let count = detail.conversation.picker_rows().len();
                        detail.conversation.picker.clamp(count);
                    }
                }
                if !matched {
                    let conversation = &mut self.standalone.conversation;
                    if conversation.context.apply_files(&session_id, result) {
                        let count = conversation.picker_rows().len();
                        conversation.picker.clamp(count);
                    }
                }
            }
            Update::ContextSkillsLoaded { session_id, result } => {
                if let Err(error) = &result {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                }
                let result = result.map_err(|error| error.to_string());
                let mut matched = false;
                if let Some(detail) = self.detail.as_mut() {
                    matched = detail
                        .conversation
                        .context
                        .apply_skills(&session_id, result.clone());
                    if matched {
                        let count = detail.conversation.picker_rows().len();
                        detail.conversation.picker.clamp(count);
                    }
                }
                if !matched {
                    let conversation = &mut self.standalone.conversation;
                    if conversation.context.apply_skills(&session_id, result) {
                        let count = conversation.picker_rows().len();
                        conversation.picker.clamp(count);
                    }
                }
            }
            Update::TaskLoaded { task } => {
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task.id {
                        detail.set_task(*task);
                    }
                }
            }
            Update::TaskLoadFailed { task_id, error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id {
                        detail.fail_task(error.to_string());
                    }
                }
            }
            Update::EventsLoaded { task_id, result } => {
                let sessions = self.sessions.clone();
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id {
                        let result = *result;
                        detail.merge_events(
                            result.session_id,
                            result.events,
                            result.next_cursor,
                            result.plan,
                            result.commands,
                            result.ignored,
                        );
                        detail.sync_elicitation(&sessions);
                    }
                }
            }
            Update::EventsFailed { task_id, error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id {
                        detail.fail_events(error.to_string());
                    }
                }
            }
            Update::RunsLoaded { task_id, runs } => {
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id {
                        detail.set_runs(runs);
                    }
                }
            }
            Update::RunsFailed { task_id, error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id {
                        detail.fail_runs(error.to_string());
                    }
                }
            }
            Update::TaskSessionLoaded {
                task_id,
                request_id,
                result,
            } => {
                // Drop replies for a closed run or a superseded attempt.
                let current = self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.accepts_restore_reply(task_id, request_id));
                if !current {
                    return;
                }
                match result {
                    Ok(result) => match result.session {
                        None => {
                            if let Some(detail) = self.detail.as_mut() {
                                detail.mark_restore_unavailable(
                                    "No agent conversation is associated with this task."
                                        .to_string(),
                                );
                            }
                        }
                        Some(entry) => {
                            let restorable = matches!(
                                entry.state,
                                favetto_wire::model::AgentSessionState::Active
                                    | favetto_wire::model::AgentSessionState::Loading
                            ) || (entry.state
                                == favetto_wire::model::AgentSessionState::Ended
                                && entry.loadable);
                            if restorable {
                                let session_id = entry.id.clone();
                                if let Some(detail) = self.detail.as_mut() {
                                    detail.attach_restore(&entry);
                                }
                                match &self.runtime {
                                    Some(runtime) => runtime.load_agent_session(session_id),
                                    None => {
                                        if let Some(detail) = self.detail.as_mut() {
                                            detail.fail_restore(
                                                "the transport is not running".to_string(),
                                            );
                                        }
                                    }
                                }
                            } else {
                                let reason = entry.load_error.clone().unwrap_or_else(|| {
                                    "This conversation cannot be restored.".to_string()
                                });
                                if let Some(detail) = self.detail.as_mut() {
                                    if entry.state == favetto_wire::model::AgentSessionState::Failed
                                    {
                                        detail.fail_restore(reason);
                                    } else {
                                        detail.mark_restore_unavailable(reason);
                                    }
                                }
                            }
                        }
                    },
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if let Some(detail) = self.detail.as_mut() {
                            detail.fail_restore(error.to_string());
                        }
                    }
                }
            }
            Update::ReplyFinished {
                session_id,
                request_id,
                reply,
                result,
            } => {
                let task_open = self.detail.as_ref().is_some_and(|detail| {
                    detail.reply_pending.as_deref() == Some(request_id.as_str())
                });
                let agent_open = self.standalone.conversation.is_session(&session_id)
                    && self.standalone.conversation.reply_pending.as_deref()
                        == Some(request_id.as_str());
                if task_open {
                    if let Some(detail) = self.detail.as_mut() {
                        detail.reply_pending = None;
                    }
                }
                if agent_open {
                    self.standalone.conversation.reply_pending = None;
                }
                match result {
                    Ok(result) if result.replied => {
                        if task_open {
                            if let Some(detail) = self.detail.as_mut() {
                                detail.answered_request = Some(request_id.clone());
                            }
                        }
                        if agent_open {
                            self.standalone.conversation.answered_request =
                                Some(request_id.clone());
                        }
                        self.show_toast(ToastKind::Success, reply_done_message(&reply), cx);
                    }
                    Ok(_) => self.show_toast(
                        ToastKind::Error,
                        "The daemon did not accept the reply. The prompt is still open."
                            .to_string(),
                        cx,
                    ),
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not answer the agent: {error}."),
                            cx,
                        );
                    }
                }
                // The daemon also pushes `agent.state`; one reconciling load
                // keeps the banner's request text in step.
                self.refresh_snapshot();
            }
            Update::ElicitationReplyFinished {
                session_id,
                request_id,
                reply,
                result,
            } => {
                let task_open = self.detail.as_ref().is_some_and(|detail| {
                    detail.elicitation_pending.as_deref() == Some(request_id.as_str())
                });
                let agent_open = self.standalone.conversation.is_session(&session_id)
                    && self.standalone.conversation.elicitation_pending.as_deref()
                        == Some(request_id.as_str());
                if task_open {
                    if let Some(detail) = self.detail.as_mut() {
                        detail.elicitation_pending = None;
                    }
                }
                if agent_open {
                    self.standalone.conversation.elicitation_pending = None;
                }
                match result {
                    Ok(result) if result.replied => {
                        if task_open {
                            if let Some(detail) = self.detail.as_mut() {
                                if detail
                                    .elicitation
                                    .as_ref()
                                    .map(|form| form.request.id.as_str())
                                    == Some(request_id.as_str())
                                {
                                    detail.elicitation = None;
                                }
                                detail.answered_elicitation = Some(request_id.clone());
                            }
                        }
                        if agent_open {
                            self.standalone.conversation.elicitation_done(&request_id);
                        }
                        self.show_toast(ToastKind::Success, elicitation_done_message(&reply), cx);
                    }
                    Ok(_) => self.show_toast(
                        ToastKind::Error,
                        "The daemon did not accept the form. It is still open.".to_string(),
                        cx,
                    ),
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not answer the form: {error}."),
                            cx,
                        );
                    }
                }
                self.refresh_snapshot();
            }
            Update::TurnCancelFinished { session_id, result } => match result {
                Ok(result) if result.cancelled => {
                    // Keep the control disabled until the turn actually reports
                    // Idle (or the roster shows it stopped).
                    self.show_toast(
                        ToastKind::Info,
                        "Interrupting the agent's current turn…".to_string(),
                        cx,
                    );
                    self.refresh_snapshot();
                }
                Ok(_) => {
                    if let Some(detail) = self.detail.as_mut() {
                        if detail.turn_cancel_pending.as_deref() == Some(session_id.as_str()) {
                            detail.turn_cancel_pending = None;
                        }
                    }
                    if self.standalone.conversation.turn_cancel_pending.as_deref()
                        == Some(session_id.as_str())
                    {
                        self.standalone.conversation.turn_cancel_pending = None;
                    }
                    self.show_toast(
                        ToastKind::Error,
                        "The daemon did not request a turn interrupt.".to_string(),
                        cx,
                    );
                }
                Err(error) => {
                    if let Some(detail) = self.detail.as_mut() {
                        if detail.turn_cancel_pending.as_deref() == Some(session_id.as_str()) {
                            detail.turn_cancel_pending = None;
                        }
                    }
                    if self.standalone.conversation.turn_cancel_pending.as_deref()
                        == Some(session_id.as_str())
                    {
                        self.standalone.conversation.turn_cancel_pending = None;
                    }
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.show_toast(
                        ToastKind::Error,
                        format!("Could not interrupt the agent's turn: {error}."),
                        cx,
                    );
                }
            },
            Update::PromptFinished {
                session_id,
                prompt,
                result,
            } => {
                let sessions = self.sessions.clone();
                let task_owned = self.detail.as_ref().is_some_and(|detail| {
                    detail
                        .conversation
                        .owns_prompt_reply(&session_id, &sessions)
                });
                let agent_owned = self
                    .standalone
                    .conversation
                    .owns_prompt_reply(&session_id, &sessions);
                match result {
                    Ok(result) if result.accepted => {
                        if task_owned {
                            if let Some(detail) = self.detail.as_mut() {
                                detail.conversation.accept_prompt();
                            }
                        }
                        if agent_owned {
                            self.standalone.conversation.accept_prompt();
                        }
                        // Pull the first plan/command snapshot for the new turn.
                        if task_owned {
                            if let (Some(runtime), Some(task_id), Some(after)) = (
                                &self.runtime,
                                self.detail.as_ref().map(|detail| detail.task_id),
                                self.detail.as_ref().map(|detail| detail.events_cursor),
                            ) {
                                runtime.load_task_events(task_id, after);
                            }
                        }
                    }
                    Ok(_) => {
                        if task_owned {
                            if let Some(detail) = self.detail.as_mut() {
                                detail.conversation.fail_prompt();
                                detail.prompt_error =
                                    Some("The daemon did not accept the prompt.".to_string());
                            }
                        }
                        if agent_owned {
                            self.standalone.conversation.fail_prompt();
                            self.standalone.conversation.prompt_error =
                                Some("The daemon did not accept the prompt.".to_string());
                        }
                        self.show_toast(
                            ToastKind::Error,
                            "The agent did not accept the prompt.".to_string(),
                            cx,
                        );
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if task_owned {
                            if let Some(detail) = self.detail.as_mut() {
                                detail.conversation.fail_prompt();
                                detail.prompt_error = Some(error.to_string());
                            }
                        }
                        if agent_owned {
                            self.standalone.conversation.fail_prompt();
                            self.standalone.conversation.prompt_error = Some(error.to_string());
                        }
                        let _ = prompt;
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not send the prompt: {error}."),
                            cx,
                        );
                    }
                }
            }
            Update::AgentSessionLoaded { session_id, result } => {
                if self.standalone.pending_switch.as_deref() == Some(session_id.as_str()) {
                    self.finish_agent_session_switch(session_id, result, cx);
                    return;
                }
                // Only the open detail's own attach may change restore state; a
                // reply for a closed run or a superseded attempt is dropped.
                let task_id = self
                    .detail
                    .as_ref()
                    .filter(|detail| detail.restore_session.as_deref() == Some(session_id.as_str()))
                    .map(|detail| detail.task_id);
                let Some(task_id) = task_id else {
                    return;
                };
                if let Err(error) = &result {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                }
                let result = result
                    .map(|attached| *attached)
                    .map_err(|error| error.to_string());
                let reload_after = self
                    .detail
                    .as_mut()
                    .and_then(|detail| detail.finish_restore(result));
                if let Some(after) = reload_after {
                    // The replayed conversation belongs to a different session
                    // than the previous feed; rebuild its structured history
                    // from zero so the shared feed renders the restored rows.
                    if let Some(runtime) = &self.runtime {
                        runtime.load_task_events(task_id, after);
                    }
                }
                // The load changed the live roster (`agents.list`).
                self.refresh_snapshot();
            }
            Update::AgentOptionsChanged { session_id, result } => {
                self.finish_session_option_change(&session_id);
                match result {
                    Ok(snapshot) => {
                        if let Some(session) = self
                            .sessions
                            .iter_mut()
                            .find(|session| session.id == snapshot.session_id)
                        {
                            session.config_options = snapshot.config_options;
                            session.modes = snapshot.modes;
                        } else if let Some(session) = self
                            .sessions
                            .iter_mut()
                            .find(|session| session.id == session_id)
                        {
                            session.config_options = snapshot.config_options;
                            session.modes = snapshot.modes;
                        }
                        self.touch_snapshot();
                        self.show_toast(
                            ToastKind::Success,
                            "Session options updated.".to_string(),
                            cx,
                        );
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not change session options: {error}."),
                            cx,
                        );
                    }
                }
            }
            Update::AuthFinished {
                session_id,
                method_id,
                result,
            } => {
                match result {
                    Ok(result) if result.authenticated => {
                        let status = match result.auth.status {
                            AgentAuthStatus::Required => "The agent still requires authentication.",
                            AgentAuthStatus::Failed => "The agent rejected the sign-in method.",
                            _ => "Signed in; retrying the session setup.",
                        };
                        self.show_toast(ToastKind::Success, status.to_string(), cx);
                    }
                    Ok(_) => self.show_toast(
                        ToastKind::Error,
                        "The daemon did not complete the agent sign-in.".to_string(),
                        cx,
                    ),
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not sign in with '{method_id}': {error}."),
                            cx,
                        );
                    }
                }
                let _ = session_id;
                self.refresh_snapshot();
            }
            Update::LogoutFinished { session_id, result } => {
                match result {
                    Ok(result) if result.logged_out => self.show_toast(
                        ToastKind::Success,
                        "Signed out of the agent session.".to_string(),
                        cx,
                    ),
                    Ok(_) => self.show_toast(
                        ToastKind::Error,
                        "The daemon did not sign the session out.".to_string(),
                        cx,
                    ),
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not sign out session '{session_id}': {error}."),
                            cx,
                        );
                    }
                }
                self.refresh_snapshot();
            }
            Update::TaskActionFinished {
                action,
                previous,
                optimistic,
                result,
            } => {
                let previous = *previous;
                let optimistic = *optimistic;
                let name = inbox::task_display_name(&previous.name).to_string();
                match result {
                    Ok(task) => {
                        let name = inbox::task_display_name(&task.name).to_string();
                        self.upsert_task(*task);
                        let verb = match action {
                            TaskAction::Cancel => "Cancelled",
                            TaskAction::Retry => "Retried",
                        };
                        self.show_toast(ToastKind::Success, format!("{verb} '{name}'."), cx);
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.rollback_task(&previous, &optimistic);
                        let verb = match action {
                            TaskAction::Cancel => "cancel",
                            TaskAction::Retry => "retry",
                        };
                        self.show_toast(
                            ToastKind::Error,
                            format!(
                                "Could not {verb} '{name}': {error}. The change was rolled back."
                            ),
                            cx,
                        );
                    }
                }
                // The daemon also pushes `task.updated`; one reconciling load
                // keeps session-derived fields (agent, cost) in step.
                if self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.task_id == previous.id)
                {
                    self.load_detail(previous.id);
                }
                self.refresh_snapshot();
            }
            Update::TaskDeleteFinished { task_id, result } => {
                let name = self
                    .deleted_task
                    .as_ref()
                    .map(|snapshot| inbox::task_display_name(&snapshot.task.name).to_string())
                    .unwrap_or_else(|| task_id.to_string());
                match result {
                    Ok(result) => {
                        self.deleted_task = None;
                        if result.deleted {
                            self.show_toast(ToastKind::Success, format!("Deleted '{name}'."), cx);
                        } else {
                            // Another client (or retention) already removed it;
                            // the optimistic removal is still correct.
                            self.show_toast(
                                ToastKind::Info,
                                format!("'{name}' was already removed."),
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if let Some(snapshot) = self.deleted_task.take() {
                            self.restore_deleted_task(snapshot);
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not delete '{name}': {error}. The run was restored."),
                            cx,
                        );
                    }
                }
                self.refresh_snapshot();
            }
            Update::WorkflowInspectLoaded { root_id, view } => {
                if self
                    .workflow_detail
                    .as_ref()
                    .is_none_or(|detail| detail.root_id != root_id)
                {
                    // A stale response for a root the user already left.
                    return;
                }
                self.workflow_inspect = Some((*view).clone());
                self.workflow_loading = false;
                self.rejoin_workflow_detail();
                if self.workflow_dirty {
                    self.workflow_dirty = false;
                    if self.active_route == Route::Workflows {
                        if let Some(root_id) = self.workflow_root {
                            self.load_workflow_inspect(root_id);
                        }
                    }
                }
            }
            Update::WorkflowInspectFailed { root_id, error } => {
                if self
                    .workflow_detail
                    .as_ref()
                    .is_none_or(|detail| detail.root_id != root_id)
                {
                    // A stale failure for a root the user already left.
                    return;
                }
                self.workflow_loading = false;
                self.workflow_dirty = false;
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                if let Some(detail) = self.workflow_detail.as_mut() {
                    detail.loading = false;
                    detail.error = Some(error.to_string());
                }
            }
            Update::WorkflowCancelFinished { root_id, result } => {
                match result {
                    Ok(result) => {
                        let cancelled: Vec<uuid::Uuid> = result.cancelled;
                        if let Some(detail) = self.workflow_detail.as_mut() {
                            if detail.root_id == root_id {
                                detail.finish_cancel(&cancelled);
                            }
                        }
                        // Keep the shared snapshot in step until its own push
                        // and reconciling load land.
                        let now = Timestamp::now();
                        let mut changed = false;
                        for task in &mut self.tasks {
                            if cancelled.contains(&task.id) {
                                task.status = TaskStatus::Cancelled;
                                task.finished_at = Some(now);
                                changed = true;
                            }
                        }
                        if changed {
                            self.touch_snapshot();
                        }
                        self.workflow_cancel_previous = None;
                        let count = cancelled.len();
                        let label = if count == 1 {
                            "1 instance".to_string()
                        } else {
                            format!("{count} instances")
                        };
                        self.show_toast(
                            ToastKind::Success,
                            format!("Cancelled {label} in the workflow."),
                            cx,
                        );
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if let Some(previous) = self.workflow_cancel_previous.take() {
                            if let Some(detail) = self.workflow_detail.as_mut() {
                                if detail.root_id == root_id {
                                    *detail = previous;
                                }
                            }
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not cancel the workflow: {error}. The change was rolled back."),
                            cx,
                        );
                    }
                }
                if self.workflow_root == Some(root_id)
                    || self
                        .workflow_detail
                        .as_ref()
                        .is_some_and(|detail| detail.root_id == root_id)
                {
                    self.load_workflow_inspect(root_id);
                }
                self.refresh_snapshot();
            }
            Update::WorkflowRetryFinished { task_id, result } => {
                match result {
                    Ok(task) => {
                        self.workflow_retry_previous.remove(&task_id);
                        let task = *task;
                        let name = inbox::task_display_name(&task.name).to_string();
                        let attempt = task.attempt;
                        if let Some(detail) = self.workflow_detail.as_mut() {
                            detail.finish_retry(&task);
                        }
                        self.upsert_task(task);
                        self.show_toast(
                            ToastKind::Success,
                            format!("Retried '{name}' (attempt {attempt})."),
                            cx,
                        );
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if let Some(previous) = self.workflow_retry_previous.remove(&task_id) {
                            if let Some(detail) = self.workflow_detail.as_mut() {
                                detail.rollback_retry(previous);
                            }
                        }
                        self.show_toast(
                            ToastKind::Error,
                            format!("Could not retry the instance: {error}. The change was rolled back."),
                            cx,
                        );
                    }
                }
                if let Some(root_id) = self.workflow_root {
                    self.load_workflow_inspect(root_id);
                }
                self.refresh_snapshot();
            }
            Update::SchedulesLoaded { schedules } => {
                self.schedules.set_entries(schedules);
            }
            Update::SchedulesFailed { error } => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                self.schedules.fail(error.to_string());
            }
            Update::ScheduleSaved { result } => {
                match result {
                    Ok(schedule) => {
                        let schedule = *schedule;
                        let label = schedule.task.clone();
                        let next = schedule
                            .next_run
                            .map(schedules::short_datetime)
                            .unwrap_or_else(|| {
                                if schedule.enabled {
                                    "no future run".to_string()
                                } else {
                                    "disabled".to_string()
                                }
                            });
                        self.schedules.upsert(schedule);
                        self.schedules.close_editor();
                        self.show_toast(
                            ToastKind::Success,
                            format!("Saved schedule '{label}' — next run {next}."),
                            cx,
                        );
                    }
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        if let Some(editor) = self.schedules.editor_mut() {
                            editor.submitting = false;
                            editor.server_error =
                                Some(format!("The daemon rejected the schedule: {error}."));
                        }
                    }
                }
                // `next_run` is daemon-computed; one list read reconciles the
                // whole table with the response and any concurrent edit.
                self.refresh_schedules();
            }
            Update::ScheduleDeleted { id, result } => match result {
                Ok(_) => {
                    self.schedules.remove(&id);
                    self.schedules.close_confirm();
                    self.show_toast(ToastKind::Success, "Deleted the schedule.".to_string(), cx);
                    self.refresh_schedules();
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    if let Some(confirm) = self.schedules.confirm_mut() {
                        confirm.deleting = false;
                        confirm.error = Some(format!("The daemon rejected the delete: {error}."));
                    }
                }
            },
            Update::ReposLoaded { result } => match result {
                Ok(result) => self.set_repos(result.repos, result.active),
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    } else {
                        self.last_error = Some(format!("Could not load repositories: {error}."));
                    }
                }
            },
            Update::RepoActivated { result } => match result {
                Ok(result) => self.set_repos(result.repos, result.active),
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.repo_picker
                        .fail(format!("The daemon rejected the switch: {error}."));
                }
            },
            Update::DiffTargetsLoaded { request, result } => match result {
                Ok(result) => {
                    if self.diff.accept_targets(&request, result) {
                        self.start_diff_summary();
                    }
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.diff.fail_targets(
                        &request,
                        format!("Could not read the repository's diff targets: {error}."),
                    );
                }
            },
            Update::DiffSummaryLoaded { request, result } => match result {
                Ok(result) => {
                    if self.diff.accept_summary(&request, *result) {
                        self.start_diff_file();
                    }
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.diff.fail_summary(
                        &request,
                        format!("Could not compare the selected targets: {error}."),
                    );
                }
            },
            Update::DiffFileLoaded { request, result } => match result {
                Ok(result) => {
                    self.diff.accept_file(&request, result);
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.diff.fail_file(
                        &request,
                        format!("Could not load {}: {error}.", request.path),
                    );
                }
            },
            Update::RepoFilesLoaded {
                repo,
                request_id,
                result,
            } => {
                // A switch mid-flight must never paint another checkout's
                // files. The request id additionally drops an older refresh.
                if self.active_repo.as_deref() != Some(repo.as_str()) {
                    return;
                }
                match result {
                    Ok(result) if result.repo == repo => {
                        let snapshot = RepoFilesSnapshot::from_result(result);
                        let repo_name = snapshot.repo.clone();
                        let files = snapshot.files.clone();
                        if self.repo_files_load.accept(request_id, snapshot.clone()) {
                            self.file_view.reconcile_files_snapshot(&repo_name, &files);
                            self.repo_files.apply(snapshot);
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.repo_files_load.fail(
                            request_id,
                            format!("Could not load repository files: {error}."),
                        );
                    }
                }
            }
            Update::RepoFileLoaded { request, result } => {
                // `repos.read_file` is repo-scoped by name, and the viewer's
                // request identity plus `invalidate_repo` on a switch drop
                // stale replies; a named OpenFile request can still resolve
                // its own repo while another repo is active.
                match result {
                    Ok(result) => match self.file_view.accept(&request, *result) {
                        AcceptOutcome::Applied(Some(job)) => self.start_file_highlight(job, cx),
                        AcceptOutcome::Applied(None) | AcceptOutcome::Rejected => {}
                    },
                    Err(error) => {
                        if error.is_unauthorized() {
                            self.connection = ConnectionState::Unauthorized {
                                token_path: self.config.token_source.label(),
                            };
                        }
                        self.file_view.fail(
                            &request,
                            format!("Could not load {}: {error}.", request.path),
                        );
                    }
                }
            }
            Update::ConnectionTestFinished {
                endpoint,
                result,
                round_trip,
            } => match result {
                Ok(ping) => {
                    self.settings
                        .finish_test_ok(endpoint, round_trip.as_millis(), ping.cwd)
                }
                Err(error) => self
                    .settings
                    .finish_test_failed(endpoint, error.to_string()),
            },
            Update::DaemonConfigLoaded { result } => match result {
                Ok(result) => self.daemon_config.apply_get(&result),
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.daemon_config.fail_load(error.to_string());
                }
            },
            Update::DaemonConfigSaved { result } => match result {
                Ok(result) => {
                    let saved = result.saved;
                    let revision = result.revision.clone();
                    self.daemon_config.apply_set(&result);
                    if saved {
                        // The effective config changed (but not the daemon's
                        // in-memory copy); reload the read-only roster so the
                        // client does not imply a restart already happened.
                        self.show_toast(
                            ToastKind::Success,
                            format!("Saved the daemon config (revision {revision})."),
                            cx,
                        );
                    }
                }
                Err(error) => {
                    if error.is_unauthorized() {
                        self.connection = ConnectionState::Unauthorized {
                            token_path: self.config.token_source.label(),
                        };
                    }
                    self.daemon_config.fail_save(error.to_string());
                }
            },
        }
    }

    /// Restart the transport (the status bar's Reconnect action).
    pub fn reconnect(&mut self) {
        match &self.runtime {
            Some(runtime) => {
                self.connection = ConnectionState::Connecting;
                self.last_error = None;
                runtime.reconnect();
            }
            None => {
                self.last_error = Some("the transport is not running".to_string());
            }
        }
    }

    /// Ask the runtime for a fresh ping.
    pub fn ping(&mut self) {
        if let Some(runtime) = &self.runtime {
            runtime.ping();
        }
    }

    /// Ask for a fresh task snapshot (the surfaces' Retry action and pushes).
    ///
    /// Without rows the surfaces show their first-fetch skeleton; with rows the
    /// old snapshot stays visible until the new one lands, so a refresh never
    /// flickers the list away. The runtime coalesces overlapping requests into
    /// one RPC round trip.
    pub fn refresh_snapshot(&mut self) {
        match &self.runtime {
            Some(runtime) => {
                // Keep an already-loaded (possibly empty) list visible. Only a
                // first fetch, or a retry after a data-less failure, shows the
                // skeleton.
                let show_skeleton = !self.has_snapshot_data()
                    && !matches!(self.snapshot_status, SnapshotStatus::Loaded);
                if show_skeleton {
                    self.snapshot_status = SnapshotStatus::Loading;
                }
                runtime.refresh_snapshot();
            }
            None => {
                self.snapshot_status = SnapshotStatus::Failed {
                    message: "the transport is not running".to_string(),
                };
            }
        }
    }

    /// Ask the runtime for a fresh `workflow.inspect` for the selected root.
    ///
    /// Overlapping requests coalesce: a burst of `task.updated` pushes marks the
    /// view dirty and a single follow-up read lands after the current one.
    fn load_workflow_inspect(&mut self, root_id: uuid::Uuid) {
        let same_root = self
            .workflow_detail
            .as_ref()
            .is_some_and(|detail| detail.root_id == root_id);
        if self.workflow_loading && same_root {
            self.workflow_dirty = true;
            return;
        }

        let name = self.workflow_root_name(root_id);
        if same_root {
            if let Some(detail) = &mut self.workflow_detail {
                detail.loading = true;
                detail.error = None;
            }
        } else {
            // A new root starts from a loading placeholder, never the previous
            // root's rows.
            self.workflow_detail = Some(WorkflowDetail::loading(root_id, name));
            self.workflow_inspect = None;
            self.workflow_dirty = false;
        }
        self.workflow_loading = true;
        match &self.runtime {
            Some(runtime) => runtime.load_workflow_inspect(root_id),
            None => {
                self.workflow_loading = false;
                if let Some(detail) = self.workflow_detail.as_mut() {
                    if detail.root_id == root_id {
                        detail.loading = false;
                        detail.error = Some("the transport is not running".to_string());
                    }
                }
            }
        }
    }

    /// Rebuild the open root's rows from the cached inspect payload and the
    /// current task snapshot. This refreshes dependency labels (which only live
    /// on the full task rows) without another `workflow.inspect` RPC, while
    /// preserving the highlight and any optimistic action.
    fn rejoin_workflow_detail(&mut self) {
        let Some(inspect) = self.workflow_inspect.clone() else {
            return;
        };
        let Some(old) = self.workflow_detail.as_ref() else {
            return;
        };
        if old.root_id != inspect.root_id {
            return;
        }
        let selected = old.selected_id();
        let pending_cancel = old.pending_cancel;
        let pending_retries: Vec<uuid::Uuid> = old
            .rows
            .iter()
            .filter(|row| row.retry_pending)
            .map(|row| row.id)
            .collect();
        let mut fresh = WorkflowDetail::from_inspect(&inspect, &self.tasks, selected);
        if pending_cancel {
            // Keep the optimistic cancellation while the RPC is still in
            // flight; the response reconciles it.
            fresh.begin_cancel();
            fresh.pending_cancel = true;
        }
        for id in pending_retries {
            fresh.begin_retry(id);
        }
        self.workflow_detail = Some(fresh);
    }

    /// Keep the selected root valid as the shared task snapshot changes. Picks
    /// the newest root when nothing is selected and drops a root that vanished.
    fn ensure_workflow_root(&mut self) {
        if self.active_route != Route::Workflows {
            return;
        }
        let roots = self.workflow_roots();
        if roots.is_empty() {
            self.workflow_root = None;
            self.workflow_detail = None;
            self.workflow_inspect = None;
            self.workflow_loading = false;
            self.workflow_dirty = false;
            self.detail_open = false;
            return;
        }
        let selected = self
            .workflow_root
            .filter(|id| roots.iter().any(|root| root.root_id == *id))
            .unwrap_or_else(|| roots[0].root_id);
        let changed = self.workflow_root != Some(selected);
        if changed {
            // A vanished root falls back to the newest one; the node detail
            // belonged to the old root.
            self.detail_open = false;
        }
        self.workflow_root = Some(selected);
        let detail_matches = self
            .workflow_detail
            .as_ref()
            .is_some_and(|detail| detail.root_id == selected);
        if !detail_matches {
            self.load_workflow_inspect(selected);
        } else if changed {
            // The previous selection came back into the list; refresh it.
            self.load_workflow_inspect(selected);
        }
    }

    fn workflow_root_name(&self, root_id: uuid::Uuid) -> String {
        self.tasks
            .iter()
            .find(|task| task.id == root_id)
            .or_else(|| {
                self.tasks
                    .iter()
                    .find(|task| task.root_or_self() == root_id)
            })
            .map(|task| inbox::task_display_name(&task.name).to_string())
            .unwrap_or_else(|| format!("workflow {}", short_id(root_id)))
    }

    /// The roots visible in the shared task snapshot, newest first.
    pub fn workflow_roots(&self) -> Vec<workflow::WorkflowRoot> {
        workflow::roots(&self.tasks, &self.undismissed_launch_failures())
    }

    /// Whether `task_id` belongs to a root the Workflows surface lists, i.e. a
    /// root with more than one visible task instance.
    pub fn task_has_workflow(&self, task_id: uuid::Uuid) -> bool {
        let Some(root_id) = self
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(Task::root_or_self)
        else {
            return false;
        };
        self.workflow_roots()
            .iter()
            .any(|root| root.root_id == root_id)
    }

    /// The selected root, falling back to the newest one so the surface is
    /// useful immediately.
    pub fn selected_workflow_root(&self) -> Option<uuid::Uuid> {
        let roots = self.workflow_roots();
        self.workflow_root
            .filter(|id| roots.iter().any(|root| root.root_id == *id))
            .or_else(|| roots.first().map(|root| root.root_id))
    }

    /// The selected root's joined runtime view.
    pub fn workflow_detail(&self) -> Option<&WorkflowDetail> {
        self.workflow_detail.as_ref()
    }

    /// Select a root in the Workflows list (a row click).
    pub fn select_workflow_root(&mut self, root_id: uuid::Uuid) {
        // A node detail belongs to one root; switching roots must not leave the
        // previous root's task under the new graph.
        self.detail_open = false;
        if self.workflow_root == Some(root_id)
            && self
                .workflow_detail
                .as_ref()
                .is_some_and(|detail| detail.root_id == root_id)
        {
            return;
        }
        self.workflow_root = Some(root_id);
        if self
            .workflow_detail
            .as_ref()
            .is_none_or(|detail| detail.root_id != root_id)
        {
            self.load_workflow_inspect(root_id);
        }
    }

    /// Move the root highlight with `[`/`]` (or a click + arrows on the roots
    /// list). Clamped like every other list; the detail reloads for the new root.
    pub fn move_workflow_root(&mut self, delta: isize) {
        let roots = self.workflow_roots();
        if roots.is_empty() {
            self.workflow_root = None;
            return;
        }
        let current = self
            .selected_workflow_root()
            .and_then(|id| roots.iter().position(|root| root.root_id == id))
            .unwrap_or(0);
        let last = roots.len() as isize - 1;
        let next = (current as isize + delta).clamp(0, last) as usize;
        let root_id = roots[next].root_id;
        if self.workflow_root != Some(root_id)
            || self
                .workflow_detail
                .as_ref()
                .is_none_or(|detail| detail.root_id != root_id)
        {
            self.detail_open = false;
            self.workflow_root = Some(root_id);
            self.load_workflow_inspect(root_id);
        }
    }

    /// Open the Workflows surface for one root (the task detail's button).
    pub fn open_workflow_root(&mut self, root_id: uuid::Uuid) {
        self.workflow_root = Some(root_id);
        self.navigate(Route::Workflows);
        // `navigate` may have fallen back to another root if the requested one
        // was not in the snapshot yet; the explicit request wins.
        self.workflow_root = Some(root_id);
        if self
            .workflow_detail
            .as_ref()
            .is_none_or(|detail| detail.root_id != root_id)
        {
            self.load_workflow_inspect(root_id);
        }
    }

    /// The "View workflow" action on a task: open its root only when that root
    /// is a multi-instance workflow. A lone direct run is not a workflow, so it
    /// is refused with an explanation instead of revealing a hidden one-node
    /// root.
    ///
    /// On the Workflows surface the graph is already mounted, so this selects
    /// the root in place and closes any node detail instead of reloading the
    /// route (the embedded detail's own action must not navigate away from it).
    pub fn open_workflow_for_task(&mut self, task_id: uuid::Uuid, cx: &mut Context<Self>) {
        let task = self
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .or_else(|| self.selected_task());
        let Some(task) = task else {
            self.show_toast(
                ToastKind::Info,
                "That run is no longer in the list, so its workflow cannot be opened.".to_string(),
                cx,
            );
            return;
        };
        let task_id = task.id;
        let root_id = task.root_or_self();
        if !self.task_has_workflow(task_id) {
            self.show_toast(
                ToastKind::Info,
                "That run has no other tasks in its workflow yet, so there is no workflow to open."
                    .to_string(),
                cx,
            );
            return;
        }
        if self.active_route == Route::Workflows {
            self.select_workflow_root(root_id);
        } else {
            self.open_workflow_root(root_id);
        }
    }

    /// Ask for a fresh inspect read (the surface's Refresh).
    pub fn refresh_workflow(&mut self) {
        self.refresh_snapshot();
        if let Some(root_id) = self.selected_workflow_root() {
            self.load_workflow_inspect(root_id);
        }
    }

    /// Move the highlighted instance within the selected root.
    pub fn move_workflow_selection(&mut self, delta: isize) {
        if let Some(detail) = self.workflow_detail.as_mut() {
            detail.move_selection(delta);
        }
    }

    /// Home/End on the Workflows instance list.
    pub fn workflow_selection_edge(&mut self, last: bool) {
        if let Some(detail) = self.workflow_detail.as_mut() {
            detail.select_edge(last);
        }
    }

    /// PageUp/PageDown on the Workflows instance list.
    pub fn workflow_selection_page(&mut self, direction: isize) {
        if let Some(detail) = self.workflow_detail.as_mut() {
            detail.move_selection(direction * LIST_PAGE_ROWS as isize);
        }
    }

    /// Highlight one workflow instance (a graph node click without opening it).
    pub fn select_workflow_instance(&mut self, task_id: uuid::Uuid) {
        if let Some(detail) = self.workflow_detail.as_mut() {
            detail.select(task_id);
        }
    }

    /// Open one instance's task detail in place on the Workflows surface.
    ///
    /// The graph stays mounted: wide windows gain the detail column, narrow
    /// windows push the detail page and Esc/Back returns to the graph. Progress
    /// and live events keep folding because this is the same `DetailView` used
    /// by Inbox.
    pub fn open_workflow_instance(&mut self, task_id: uuid::Uuid) {
        let Some(detail) = self.workflow_detail.as_mut() else {
            return;
        };
        if !detail.select(task_id) {
            return;
        }
        self.open_task(task_id);
    }

    /// Enter on the Workflows graph: reveal the selected node's detail in place.
    pub fn open_workflow_selected_in_place(&mut self) -> Option<uuid::Uuid> {
        let task_id = self.workflow_detail.as_ref()?.selected_id()?;
        self.open_workflow_instance(task_id);
        Some(task_id)
    }

    /// Open the highlighted workflow instance in the task detail.
    pub fn open_workflow_selected(&mut self) -> Option<uuid::Uuid> {
        let task_id = self.workflow_detail.as_ref()?.selected_id()?;
        self.navigate(Route::Inbox);
        self.select_inbox_row(InboxKey::Task(task_id));
        self.open_task(task_id);
        Some(task_id)
    }

    /// Open the root-cancel confirmation, naming the number of instances.
    pub fn request_workflow_cancel(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.workflow_detail.as_ref() else {
            self.show_toast(
                ToastKind::Info,
                "Select a workflow root first.".to_string(),
                cx,
            );
            return;
        };
        let cancellable = detail.cancellable();
        if cancellable == 0 {
            self.show_toast(
                ToastKind::Info,
                format!(
                    "Every instance in '{}' has already finished.",
                    detail.root_name
                ),
                cx,
            );
            return;
        }
        self.workflow_confirm = Some(WorkflowCancelConfirm {
            root_id: detail.root_id,
            root_name: detail.root_name.clone(),
            cancellable,
        });
    }

    /// The root-cancel dialog, when one is open.
    pub fn workflow_confirm(&self) -> Option<&WorkflowCancelConfirm> {
        self.workflow_confirm.as_ref()
    }

    /// Dismiss the root-cancel dialog.
    pub fn cancel_workflow_confirm(&mut self) {
        self.workflow_confirm = None;
    }

    /// Confirm the root cancel: mark every non-terminal row locally, send the
    /// RPC, and reconcile (or roll back) when the response lands.
    pub fn accept_workflow_confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(confirm) = self.workflow_confirm.take() else {
            return false;
        };
        let Some(detail) = self.workflow_detail.as_mut() else {
            return true;
        };
        if detail.root_id != confirm.root_id {
            return true;
        }
        let previous = detail.clone();
        if detail.begin_cancel() == 0 {
            return true;
        }
        self.workflow_cancel_previous = Some(previous.clone());
        match &self.runtime {
            Some(runtime) => runtime.cancel_workflow(confirm.root_id),
            None => {
                if let Some(detail) = self.workflow_detail.as_mut() {
                    if detail.root_id == confirm.root_id {
                        *detail = previous;
                    }
                }
                self.workflow_cancel_previous = None;
                self.show_toast(
                    ToastKind::Error,
                    "The transport is not running. The workflow was not cancelled.".to_string(),
                    cx,
                );
            }
        }
        true
    }

    /// Retry one failed instance (`workflow.retry`).
    ///
    /// The row moves to Ready with its optimistic marker immediately; the
    /// response and the next `task.updated` carry the real attempt.
    pub fn retry_workflow_instance(&mut self, task_id: uuid::Uuid, cx: &mut Context<Self>) {
        let Some(detail) = self.workflow_detail.as_mut() else {
            return;
        };
        let Some(previous) = detail.begin_retry(task_id) else {
            let message = detail
                .rows
                .iter()
                .find(|row| row.id == task_id)
                .map(|row| {
                    format!(
                        "Only a failed instance can be retried; '{}' is {}.",
                        row.name,
                        row.status_kind().label()
                    )
                })
                .unwrap_or_else(|| "Select a failed instance first.".to_string());
            self.show_toast(ToastKind::Info, message, cx);
            return;
        };
        self.workflow_retry_previous.insert(task_id, previous);
        match &self.runtime {
            Some(runtime) => runtime.retry_workflow_task(task_id),
            None => {
                if let Some(previous) = self.workflow_retry_previous.remove(&task_id) {
                    if let Some(detail) = self.workflow_detail.as_mut() {
                        detail.rollback_retry(previous);
                    }
                }
                self.show_toast(
                    ToastKind::Error,
                    "The transport is not running. The retry was not sent.".to_string(),
                    cx,
                );
            }
        }
    }

    /// Retry the highlighted instance (the `r` shortcut).
    pub fn retry_workflow_selected(&mut self, cx: &mut Context<Self>) {
        let Some(task_id) = self
            .workflow_detail
            .as_ref()
            .and_then(WorkflowDetail::selected_id)
        else {
            self.show_toast(
                ToastKind::Info,
                "Select a failed instance first.".to_string(),
                cx,
            );
            return;
        };
        self.retry_workflow_instance(task_id, cx);
    }

    /// Ask the runtime for a fresh `schedules.list`. An older table stays
    /// visible; only a data-less surface shows the first-fetch skeleton.
    pub fn refresh_schedules(&mut self) {
        match &self.runtime {
            Some(runtime) => {
                if !self.schedules.has_entries()
                    && !matches!(self.schedules.status(), schedules::SchedulesStatus::Loaded)
                {
                    self.schedules.begin_load();
                }
                runtime.refresh_schedules();
            }
            None => self
                .schedules
                .fail("the transport is not running".to_string()),
        }
    }

    /// The Schedules surface model.
    pub fn schedules(&self) -> &SchedulesState {
        &self.schedules
    }

    /// The selected schedule id, falling back to the first row.
    pub fn schedule_selected_id(&self) -> Option<String> {
        self.schedules.selected_id()
    }

    pub fn select_schedule(&mut self, id: &str) {
        self.schedules.select(id);
    }

    pub fn move_schedule_selection(&mut self, delta: isize) {
        self.schedules.move_selection(delta);
    }

    pub fn schedule_selection_edge(&mut self, last: bool) {
        self.schedules.selection_edge(last);
    }

    /// Open the create sheet, preselecting the first catalog task.
    pub fn open_schedule_new(&mut self) {
        if !self.catalog.has_entries() {
            self.refresh_catalog();
        }
        let default = self
            .catalog
            .entries()
            .first()
            .map(|entry| entry.name.clone());
        self.schedules.open_editor(ScheduleEditor::new(default));
    }

    /// Open the edit sheet for the highlighted row.
    pub fn open_schedule_selected(&mut self, cx: &mut Context<Self>) {
        let Some(schedule) = self
            .schedules
            .schedules()
            .iter()
            .find(|schedule| Some(&schedule.id) == self.schedule_selected_id().as_ref())
            .cloned()
        else {
            self.show_toast(ToastKind::Info, "Select a schedule first.".to_string(), cx);
            return;
        };
        self.schedules
            .open_editor(ScheduleEditor::edit(&schedule, Timestamp::now()));
    }

    pub fn schedule_editor_open(&self) -> bool {
        self.schedules.editor_open()
    }

    /// The sheet's logical focus, when the sheet is open.
    pub fn schedule_focus(&self) -> Option<ScheduleField> {
        self.schedules.editor().map(|editor| editor.focus)
    }

    pub fn close_schedule_editor(&mut self) {
        self.schedules.close_editor();
    }

    pub fn cycle_schedule_focus(&mut self, delta: isize) {
        if let Some(editor) = self.schedules.editor_mut() {
            editor.cycle_focus(delta);
        }
    }

    /// Focus one schedule field from a click.
    pub fn focus_schedule_field(&mut self, focus: ScheduleField) {
        if let Some(editor) = self.schedules.editor_mut() {
            editor.set_focus(focus);
        }
    }

    pub fn toggle_schedule_enabled(&mut self) {
        if let Some(editor) = self.schedules.editor_mut() {
            editor.toggle_enabled();
        }
    }

    pub fn select_schedule_task(&mut self, task: &str) {
        if let Some(editor) = self.schedules.editor_mut() {
            editor.select_task(task);
        }
    }

    /// Move the task picker in the schedule sheet with ↑/↓ while the Task field
    /// is focused. Catalog names stay in their daemon order, so the movement is
    /// deterministic and matches the visible list.
    pub fn cycle_schedule_task(&mut self, delta: isize) {
        let names: Vec<String> = self
            .catalog
            .entries()
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        if let Some(editor) = self.schedules.editor_mut() {
            editor.cycle_task(&names, delta);
        }
    }

    /// Validate the sheet and send `schedules.upsert`. Validation stays inline;
    /// a daemon rejection stays attached to the sheet.
    pub fn submit_schedule(&mut self) {
        let now = Timestamp::now();
        let Some(editor) = self.schedules.editor_mut() else {
            return;
        };
        if editor.submitting {
            return;
        }
        let Some((cron, task, enabled)) = editor.validate(now) else {
            return;
        };
        let id = editor.id.clone();
        let input = editor.input.clone();
        editor.submitting = true;
        editor.server_error = None;
        match &self.runtime {
            Some(runtime) => runtime.upsert_schedule(id, cron, task, Some(input), enabled),
            None => {
                if let Some(editor) = self.schedules.editor_mut() {
                    editor.submitting = false;
                    editor.server_error =
                        Some("The transport is not running, so the schedule was not saved.".into());
                }
            }
        }
    }

    /// Open the delete confirmation for one schedule.
    pub fn request_schedule_delete(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(schedule) = self
            .schedules
            .schedules()
            .iter()
            .find(|schedule| schedule.id == id)
            .cloned()
        else {
            self.show_toast(
                ToastKind::Info,
                "That schedule is no longer in the list.".to_string(),
                cx,
            );
            return;
        };
        self.schedules.open_confirm(&schedule);
    }

    /// `d`: delete the highlighted schedule after confirmation.
    pub fn request_schedule_delete_selected(&mut self, cx: &mut Context<Self>) {
        match self.schedule_selected_id() {
            Some(id) => self.request_schedule_delete(&id, cx),
            None => self.show_toast(ToastKind::Info, "Select a schedule first.".to_string(), cx),
        }
    }

    pub fn schedule_confirm(&self) -> Option<&ScheduleDeleteConfirm> {
        self.schedules.confirm()
    }

    pub fn cancel_schedule_confirm(&mut self) {
        self.schedules.close_confirm();
    }

    /// Confirm the delete: the dialog disables its button and the row leaves the
    /// table when the daemon answers.
    pub fn accept_schedule_confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(confirm) = self.schedules.confirm_mut() else {
            return false;
        };
        if confirm.deleting {
            return true;
        }
        let id = confirm.id.clone();
        confirm.deleting = true;
        confirm.error = None;
        match &self.runtime {
            Some(runtime) => runtime.delete_schedule(id),
            None => {
                if let Some(confirm) = self.schedules.confirm_mut() {
                    confirm.deleting = false;
                    confirm.error =
                        Some("The transport is not running, so nothing was deleted.".to_string());
                }
                self.show_toast(
                    ToastKind::Error,
                    "The transport is not running. The schedule was not deleted.".to_string(),
                    cx,
                );
            }
        }
        true
    }

    /// The Settings draft, test result and logical focus.
    pub fn settings(&self) -> &SettingsState {
        &self.settings
    }

    /// The effective theme after the saved appearance preferences.
    pub fn theme(&self, appearance: WindowAppearance) -> &'static Theme {
        Theme::for_settings(appearance, self.config.theme, self.config.density)
    }

    pub fn theme_choice(&self) -> ThemeChoice {
        self.config.theme
    }

    pub fn density(&self) -> Density {
        self.config.density
    }

    pub fn thinking(&self) -> Thinking {
        self.config.thinking
    }

    /// The active Settings sub-section.
    pub fn settings_section(&self) -> SettingsSection {
        self.settings.section()
    }

    /// Select a Settings sub-section from the nav. The connection and daemon
    /// drafts stay in their respective models; only visibility and focus change.
    pub fn settings_select_section(&mut self, section: SettingsSection) -> bool {
        self.settings.set_section(section)
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab inside Settings.
    pub fn settings_cycle_section(&mut self, delta: isize) {
        self.settings.cycle_section(delta);
    }

    pub fn settings_cycle_focus(&mut self, delta: isize) {
        let agents_retry_available =
            matches!(self.snapshot_status(), SnapshotStatus::Failed { .. })
                && self.agent_roster().is_empty();
        self.settings
            .set_daemon_controls(self.daemon_config.control_count());
        self.settings
            .set_daemon_advanced(self.daemon_config.is_advanced());
        self.settings
            .set_agents_retry_available(agents_retry_available);
        self.settings.cycle_focus(delta);
    }

    /// Focus one Settings control from a click.
    pub fn focus_settings(&mut self, focus: Option<SettingsFocus>) {
        self.settings.set_focus(focus);
    }

    /// Leave the connection field (Escape). Returns whether focus was consumed,
    /// so Esc only falls through when Settings was not editing anything.
    pub fn settings_blur(&mut self) -> bool {
        if self.settings.focus().is_some() {
            self.settings.blur();
            true
        } else {
            false
        }
    }

    /// Run the focused control's Enter action.
    pub fn settings_activate(&mut self, cx: &mut Context<Self>) {
        match self.settings.activate() {
            SettingsActivate::Theme => {
                let next = self.config.theme.cycle();
                self.set_theme_choice(next, cx);
            }
            SettingsActivate::Density => {
                let next = self.config.density.toggled();
                self.set_density(next, cx);
            }
            SettingsActivate::Thinking => {
                let next = self.config.thinking.toggled();
                self.set_thinking(next, cx);
            }
            SettingsActivate::EditorSave => self.save_editor_settings(cx),
            SettingsActivate::TerminalSave => self.save_terminal_settings(cx),
            SettingsActivate::Test => self.test_connection(cx),
            SettingsActivate::Save => self.save_connection_settings(cx),
            SettingsActivate::Defaults => self.use_default_settings(cx),
            SettingsActivate::DaemonNewline => {
                self.daemon_config.insert_newline();
                cx.notify();
            }
            SettingsActivate::DaemonControl => {
                let Some(SettingsFocus::DaemonControl(index)) = self.settings.focus() else {
                    return;
                };
                if !self.daemon_config.toggle_control(index) {
                    self.settings
                        .set_daemon_controls(self.daemon_config.control_count());
                    self.settings.cycle_focus(1);
                }
                cx.notify();
            }
            SettingsActivate::DaemonAdvanced => {
                let advanced = !self.daemon_config.is_advanced();
                self.daemon_config.set_advanced(advanced);
                let advanced = self.daemon_config.is_advanced();
                self.settings.set_focus(Some(if advanced {
                    SettingsFocus::DaemonRaw
                } else if self.daemon_config.control_count() > 0 {
                    SettingsFocus::DaemonControl(0)
                } else {
                    SettingsFocus::DaemonAdvanced
                }));
                cx.notify();
            }
            SettingsActivate::DaemonSave => self.save_daemon_config(cx),
            SettingsActivate::DaemonReload => self.reload_daemon_config(cx),
            SettingsActivate::Section => {
                if let Some(SettingsFocus::Section(section)) = self.settings.focus() {
                    self.settings.set_section(section);
                }
                cx.notify();
            }
            SettingsActivate::AgentsRetry => {
                self.refresh_snapshot();
                cx.notify();
            }
            SettingsActivate::Docs => cx.open_url(crate::settings::DOCS_URL),
            SettingsActivate::Next => self.settings.cycle_focus(1),
        }
    }

    /// The daemon global config draft.
    pub fn daemon_config(&self) -> &DaemonConfigState {
        &self.daemon_config
    }

    pub fn daemon_config_mut(&mut self) -> &mut DaemonConfigState {
        &mut self.daemon_config
    }

    /// Ask for the daemon's `config.get` snapshot. A dirty draft is preserved.
    pub fn refresh_daemon_config(&mut self) {
        let Some(runtime) = &self.runtime else {
            self.daemon_config
                .fail_load("The client runtime is not running.".to_string());
            return;
        };
        self.daemon_config.begin_load();
        runtime.load_daemon_config();
    }

    /// Validate and write the draft. The daemon never partially applies it; the
    /// result says which sections need a restart.
    pub fn save_daemon_config(&mut self, cx: &mut Context<Self>) {
        if !self.daemon_config.has_loaded() {
            self.refresh_daemon_config();
            return;
        }
        if !self.daemon_config.can_save() {
            return;
        }
        let Some(runtime) = &self.runtime else {
            self.daemon_config
                .fail_save("The client runtime is not running.".to_string());
            cx.notify();
            return;
        };
        let raw = self.daemon_config.draft_toml();
        let expected_revision = self.daemon_config.revision().map(str::to_string);
        self.daemon_config.begin_save();
        runtime.save_daemon_config(raw, expected_revision);
        cx.notify();
    }

    /// Discard edits back to the last loaded snapshot without another RPC.
    pub fn reset_daemon_config(&mut self) {
        self.daemon_config.reset();
    }

    /// Discard edits and re-read the file from the daemon.
    pub fn reload_daemon_config(&mut self, cx: &mut Context<Self>) {
        // A user-initiated reload is explicit: drop the draft so the incoming
        // snapshot is applied even when the editor was dirty.
        self.daemon_config.reset();
        self.daemon_config.begin_load();
        match &self.runtime {
            Some(runtime) => runtime.load_daemon_config(),
            None => self
                .daemon_config
                .fail_load("The client runtime is not running.".to_string()),
        }
        cx.notify();
    }

    /// `<secondary-enter>`: save whichever Settings section is active.
    pub fn settings_save(&mut self, cx: &mut Context<Self>) {
        if self.settings.section() == SettingsSection::Daemon
            || matches!(
                self.settings.focus(),
                Some(
                    SettingsFocus::DaemonControl(_)
                        | SettingsFocus::DaemonRaw
                        | SettingsFocus::DaemonAdvanced
                        | SettingsFocus::DaemonSave
                )
            )
        {
            self.save_daemon_config(cx);
        } else if self.settings.section() == SettingsSection::Appearance {
            // Appearance has two independent save groups; keep both drafts
            // consistent with the shortcut without requiring two clicks.
            self.save_editor_settings(cx);
            self.save_terminal_settings(cx);
        } else {
            self.save_connection_settings(cx);
        }
    }

    /// The daemon config card's status label.
    pub fn daemon_config_status(&self) -> DaemonConfigStatus {
        self.daemon_config.status()
    }

    /// Persist and apply a theme preference. The palette switches live; a write
    /// failure rolls the preference back and reports the exact path.
    pub fn set_theme_choice(&mut self, choice: ThemeChoice, cx: &mut Context<Self>) {
        if self.config.theme == choice {
            return;
        }
        let previous = self.config.theme;
        self.config.theme = choice;
        if let Err(error) = self.persist_appearance() {
            self.config.theme = previous;
            let message = format!("Could not save the theme: {error}.");
            self.settings.set_save_error(Some(message.clone()));
            self.show_toast(ToastKind::Error, message, cx);
        }
    }

    /// Persist and apply a density preference.
    pub fn set_density(&mut self, density: Density, cx: &mut Context<Self>) {
        if self.config.density == density {
            return;
        }
        let previous = self.config.density;
        self.config.density = density;
        if let Err(error) = self.persist_appearance() {
            self.config.density = previous;
            let message = format!("Could not save the density: {error}.");
            self.settings.set_save_error(Some(message.clone()));
            self.show_toast(ToastKind::Error, message, cx);
        }
    }

    /// Persist and apply the default reasoning-row presentation.
    pub fn set_thinking(&mut self, thinking: Thinking, cx: &mut Context<Self>) {
        if self.config.thinking == thinking {
            return;
        }
        let previous = self.config.thinking;
        self.config.thinking = thinking;
        if let Err(error) = self.persist_appearance() {
            self.config.thinking = previous;
            let message = format!("Could not save the thinking setting: {error}.");
            self.settings.set_save_error(Some(message.clone()));
            self.show_toast(ToastKind::Error, message, cx);
        }
    }

    /// Validate, persist and apply the editor/document typography. Invalid
    /// values keep the live document views and the file untouched and report
    /// the reason in the Editor rows.
    pub fn save_editor_settings(&mut self, cx: &mut Context<Self>) {
        let editor = match self.settings.validated_editor() {
            Ok(editor) => editor,
            Err(message) => {
                self.settings.set_editor_error(Some(message));
                return;
            }
        };
        if self.config.editor == editor {
            self.settings.set_editor(&self.config.editor);
            self.settings.set_editor_error(None);
            return;
        }
        let previous = self.config.editor.clone();
        self.config.editor = editor;
        if let Err(error) = self.persist_appearance() {
            self.config.editor = previous;
            let message = format!("Could not save editor settings: {error}.");
            self.settings.set_editor_error(Some(message.clone()));
            self.show_toast(ToastKind::Error, message, cx);
            return;
        }
        self.settings.set_editor(&self.config.editor);
        self.settings.set_editor_error(None);
        self.show_toast(ToastKind::Success, "Saved editor settings.".to_string(), cx);
    }

    /// Validate, persist and apply the terminal preferences. Invalid values
    /// keep the live terminal and the file untouched and report the reason in
    /// the Terminal rows.
    pub fn save_terminal_settings(&mut self, cx: &mut Context<Self>) {
        let terminal = match self.settings.validated_terminal() {
            Ok(terminal) => terminal,
            Err(message) => {
                self.settings.set_terminal_error(Some(message));
                return;
            }
        };
        if self.config.terminal == terminal {
            self.settings.set_terminal(&self.config.terminal);
            self.settings.set_terminal_error(None);
            return;
        }
        let previous = self.config.terminal.clone();
        self.config.terminal = terminal;
        if let Err(error) = self.persist_appearance() {
            self.config.terminal = previous;
            let message = format!("Could not save terminal settings: {error}.");
            self.settings.set_terminal_error(Some(message.clone()));
            self.show_toast(ToastKind::Error, message, cx);
            return;
        }
        self.settings.set_terminal(&self.config.terminal);
        self.settings.set_terminal_error(None);
        self.show_toast(
            ToastKind::Success,
            "Saved terminal settings.".to_string(),
            cx,
        );
    }

    fn persist_appearance(&self) -> std::io::Result<()> {
        let token = self.config.token_override().map(str::to_string);
        config::save_settings_with_editor_to(
            &self.config.config_path,
            &self.config.endpoint,
            token.as_deref(),
            self.config.theme,
            self.config.density,
            self.config.thinking,
            &self.config.terminal,
            &self.config.editor,
        )
    }

    /// "Test connection": ping the draft endpoint with the draft/current token
    /// without touching the live connection. Invalid input never leaves the
    /// form.
    pub fn test_connection(&mut self, cx: &mut Context<Self>) {
        let endpoint = match self.settings.normalized() {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.settings.set_save_error(Some(error.to_string()));
                return;
            }
        };
        if self.runtime.is_none() {
            self.settings
                .set_save_error(Some("The client runtime is not running.".to_string()));
            return;
        }
        let token = self.settings.token_or(self.config.token.as_deref());
        self.settings.begin_test(endpoint.clone());
        if let Some(runtime) = &self.runtime {
            runtime.test_connection(endpoint, token);
        }
        cx.notify();
    }

    /// Save the connection draft. A validation or write failure leaves the
    /// current connection (and its runtime) untouched.
    pub fn save_connection_settings(&mut self, cx: &mut Context<Self>) {
        let endpoint = match self.settings.normalized() {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.settings.set_save_error(Some(error.to_string()));
                return;
            }
        };
        let typed = self.settings.draft_token().trim().to_string();
        let token = (!typed.is_empty()).then_some(typed);
        self.write_connection(&endpoint, token.as_deref(), cx, |endpoint| {
            format!("Saved connection settings; talking to {endpoint}.")
        });
    }

    /// "Use defaults": the local endpoint plus the shared token file.
    pub fn use_default_settings(&mut self, cx: &mut Context<Self>) {
        self.settings.reset_to_defaults();
        self.write_connection(config::DEFAULT_ENDPOINT, None, cx, |_| {
            "Using the default endpoint and the shared token file.".to_string()
        });
    }

    /// Write the settings file, reload it so the token source is recomputed,
    /// and restart the transport with the new `ClientConfig`.
    fn write_connection(
        &mut self,
        endpoint: &str,
        token: Option<&str>,
        cx: &mut Context<Self>,
        message: impl FnOnce(&str) -> String,
    ) {
        let path = self.config.config_path.clone();
        if let Err(error) = config::save_settings_with_editor_to(
            &path,
            endpoint,
            token,
            self.config.theme,
            self.config.density,
            self.config.thinking,
            &self.config.terminal,
            &self.config.editor,
        ) {
            self.settings
                .set_save_error(Some(format!("Could not write {}: {error}", path.display())));
            return;
        }

        self.config = config::load_from(&path, &config::default_token_path());
        let endpoint = self.config.endpoint.clone();
        let token = self.config.token_override().map(str::to_string);
        self.settings.set_draft(&endpoint, token.as_deref());
        self.settings.set_editor(&self.config.editor);
        self.settings.set_terminal(&self.config.terminal);
        self.settings.set_save_error(None);
        self.start_runtime(cx);
        self.show_toast(ToastKind::Success, message(&endpoint), cx);
    }

    /// Replace the runtime after a connection change. The old worker is joined
    /// (promptly: its SSE task is aborted on drop) and the new one starts from
    /// `Connecting`, so the status pill never lies about the old endpoint.
    fn start_runtime(&mut self, cx: &mut Context<Self>) {
        self.drain = None;
        self.runtime = None;
        self.last_ping = None;
        self.repos.clear();
        self.active_repo = None;
        self.repos_loaded = false;
        self.repo_picker.close();
        self.catalog.set_active_repo(None);
        self.touch_snapshot();
        self.connection = ConnectionState::Connecting;
        self.last_error = None;

        match Runtime::spawn(self.config.clone()) {
            Ok(runtime) => {
                let updates = runtime.updates();
                let drain = cx.spawn(async move |weak, cx| {
                    while let Ok(update) = updates.recv().await {
                        let alive = weak
                            .update(cx, |this: &mut Self, cx| {
                                this.apply(update, cx);
                                cx.notify();
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                });
                self.runtime = Some(runtime);
                self.drain = Some(drain);
            }
            Err(message) => {
                self.connection = ConnectionState::Disconnected {
                    message: message.clone(),
                };
                self.last_error = Some(message);
            }
        }
    }

    /// Ask the runtime for a fresh `catalog.list`. Like the task snapshot, an
    /// older list stays visible; only a data-less surface shows the skeleton.
    pub fn refresh_catalog(&mut self) {
        match &self.runtime {
            Some(runtime) => {
                if !self.catalog.has_entries()
                    && !matches!(self.catalog.status(), crate::catalog::CatalogStatus::Loaded)
                {
                    self.catalog.begin_load();
                }
                runtime.refresh_catalog();
            }
            None => self
                .catalog
                .fail("the transport is not running".to_string()),
        }
    }

    /// Fetch the selected definition's raw Markdown.
    fn load_catalog_preview(&mut self, name: &str) {
        self.catalog.begin_preview(name);
        match &self.runtime {
            Some(runtime) => runtime.load_catalog_entry(name.to_string()),
            None => self
                .catalog
                .fail_preview(name, "the transport is not running".to_string()),
        }
    }

    fn ensure_catalog_preview(&mut self) {
        if let Some(name) = self.catalog.preview_needed() {
            self.load_catalog_preview(&name);
        }
    }

    /// The Catalog model (groups, search, preview, launch sheets).
    pub fn catalog(&self) -> &CatalogState {
        &self.catalog
    }

    /// The configured agent roster, for the one-shot picker.
    pub fn agent_roster(&self) -> &[AgentCatalogEntry] {
        &self.agents
    }

    /// Complete an agent-handled ACP sign-in. Only an advertised, daemon-
    /// supported method can reach here; the method id is metadata, not a secret.
    pub fn authenticate(&mut self, session_id: String, method_id: String, cx: &mut Context<Self>) {
        if self.runtime.is_none() {
            self.show_toast(
                ToastKind::Error,
                "The transport is not running, so the agent was not signed in.".to_string(),
                cx,
            );
            return;
        }
        self.show_toast(
            ToastKind::Info,
            "Signing in through the agent…".to_string(),
            cx,
        );
        if let Some(runtime) = &self.runtime {
            runtime.authenticate(session_id, method_id);
        }
    }

    /// Sign a session out through ACP `logout`, only when advertised.
    pub fn logout(&mut self, session_id: String, cx: &mut Context<Self>) {
        if let Some(runtime) = &self.runtime {
            runtime.logout(session_id);
        } else {
            self.show_toast(
                ToastKind::Error,
                "The transport is not running, so the agent was not signed out.".to_string(),
                cx,
            );
        }
    }

    /// The conversation currently on screen: the task detail on run surfaces
    /// and the free-standing panel on the Agent route.
    pub fn active_conversation(&self) -> Option<&Conversation> {
        if self.active_route == Route::Agent {
            Some(&self.standalone.conversation)
        } else {
            self.detail.as_ref().map(|detail| &detail.conversation)
        }
    }

    /// Mutable access to the conversation currently on screen.
    pub fn active_conversation_mut(&mut self) -> Option<&mut Conversation> {
        if self.active_route == Route::Agent {
            Some(&mut self.standalone.conversation)
        } else {
            self.detail.as_mut().map(|detail| &mut detail.conversation)
        }
    }

    /// The selected run's live session authentication state, when any.
    pub fn detail_auth(&self) -> Option<(&AgentSessionInfo, &AgentAuthState)> {
        if self.active_route == Route::Agent {
            return self
                .active_agent_session()
                .and_then(|session| session.auth.as_ref().map(|auth| (session, auth)));
        }
        let task_id = self.selected_task?;
        let task_id = task_id.to_string();
        self.sessions
            .iter()
            .filter(|session| session.task_id.as_deref() == Some(task_id.as_str()))
            .find_map(|session| session.auth.as_ref().map(|auth| (session, auth)))
    }

    /// Live sessions for one configured agent, used by Settings → Agents.
    pub fn sessions_for_agent(&self, agent: &str) -> Vec<&AgentSessionInfo> {
        self.sessions
            .iter()
            .filter(|session| session.agent == agent && session.auth.is_some())
            .collect()
    }

    /// Highlight a catalog row and load its preview when it changed.
    pub fn select_catalog_entry(&mut self, name: &str) {
        self.catalog.select(name);
        self.ensure_catalog_preview();
    }

    /// Keyboard selection on the Catalog list (↑/↓).
    pub fn move_catalog_selection(&mut self, delta: isize) {
        self.catalog.move_selection(delta);
        self.ensure_catalog_preview();
    }

    /// Enter on the Catalog list opens the launch sheet for the selected
    /// definition. While a sheet is already open the key is a no-op, so typed
    /// var values can never be reset by Enter.
    pub fn open_catalog_selected(&mut self) {
        if self.catalog.any_form_open() {
            return;
        }
        self.ensure_catalog_preview();
        if let Some(name) = self.catalog.selected().map(str::to_string) {
            let agents = self.agent_choices();
            self.catalog.open_launch(&name, agents);
        }
    }

    pub fn is_catalog_search_active(&self) -> bool {
        self.catalog.is_search_active()
    }

    /// Collapse or expand one Catalog namespace/folder.
    pub fn toggle_catalog_group(&mut self, key: &str) {
        self.catalog.toggle_collapsed(key);
    }

    /// `h` on the Catalog list: collapse/expand the highlighted folder.
    pub fn toggle_catalog_selected_folder(&mut self) {
        if self.catalog.toggle_selected_folder() {
            self.ensure_catalog_preview();
        }
    }

    pub fn activate_catalog_search(&mut self) {
        self.catalog.activate_search();
    }

    pub fn deactivate_catalog_search(&mut self) {
        self.catalog.deactivate_search();
    }

    /// Tab/Shift+Tab inside the active sheet.
    pub fn cycle_catalog_form_focus(&mut self, delta: isize) {
        if self.catalog.launch().is_some() {
            self.catalog.cycle_launch_focus(delta);
        } else if self.catalog.oneshot().is_some() {
            self.catalog.cycle_oneshot_focus();
        }
    }

    /// ←/→ in the launch sheet: cycle the focused field's fixed choices.
    pub fn cycle_catalog_choice(&mut self, delta: isize) -> bool {
        self.catalog.cycle_launch_choice(delta)
    }

    /// Clear the Catalog search. Returns whether anything changed.
    pub fn clear_catalog_search(&mut self) -> bool {
        let changed = self.catalog.clear_search();
        if changed {
            self.ensure_catalog_preview();
        }
        changed
    }

    /// The topmost Catalog overlay consumed Escape.
    pub fn close_catalog_overlay(&mut self) -> bool {
        self.catalog.close_overlay()
    }

    /// Open the launch sheet for one definition.
    pub fn open_catalog_launch(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let agents = self.agent_choices();
        if self.catalog.open_launch(name, agents) {
            true
        } else {
            self.show_toast(
                ToastKind::Info,
                "That definition is no longer in the catalog. Refresh and try again.".to_string(),
                cx,
            );
            false
        }
    }

    /// The daemon's configured agents prepared for a picker.
    pub fn agent_choices(&self) -> Vec<AgentChoice> {
        self.agents
            .iter()
            .map(|agent| AgentChoice {
                name: agent.name.clone(),
                display_name: if agent.display_name.is_empty() {
                    agent.name.clone()
                } else {
                    agent.display_name.clone()
                },
                available: agent.available,
                default: agent.default,
            })
            .collect()
    }

    /// The agents the Agent panel may offer: available entries only.
    pub fn available_agent_choices(&self) -> Vec<AgentChoice> {
        self.agent_choices()
            .into_iter()
            .filter(|choice| choice.available)
            .collect()
    }

    /// Pick the daemon default (or first available) agent when none is chosen.
    fn sync_standalone_default_agent(&mut self) {
        let choices = self.available_agent_choices();
        let chosen_available = self
            .standalone
            .chosen_agent
            .as_deref()
            .is_some_and(|chosen| choices.iter().any(|choice| choice.name == chosen));
        if !chosen_available {
            let chosen = choices
                .iter()
                .find(|choice| choice.default)
                .or_else(|| choices.first())
                .map(|choice| choice.name.clone());
            if let Some(chosen) = chosen {
                let changed = self.standalone.chosen_agent.as_deref() != Some(chosen.as_str());
                if changed {
                    self.standalone.choose_agent(chosen.clone());
                }
                self.load_agent_providers(&chosen, changed);
            }
        } else if let Some(chosen) = self.standalone.chosen_agent.clone() {
            self.load_agent_providers(&chosen, false);
        }
    }

    /// The active repo's daemon-side main checkout path.
    ///
    /// The Agent panel never falls back to the daemon cwd or a task worktree.
    /// This keeps the historical `RepoInfo.available` gate on purpose: moving
    /// the Agent panel onto [`Self::active_repo_checkout`] is a separate,
    /// explicit behavior change. Files, Changes and the terminal use the new
    /// resolver.
    pub fn active_repo_path(&self) -> Option<PathBuf> {
        let name = self.active_repo.as_deref()?;
        self.repos
            .iter()
            .find(|repo| repo.name == name && repo.available)
            .map(|repo| PathBuf::from(&repo.path))
            .filter(|path| !path.as_os_str().is_empty())
    }

    /// The active repository's checkout for Files, Changes and the terminal.
    ///
    /// Unlike [`Self::active_repo_path`], this does not consult the
    /// catalog-only `RepoInfo.available` flag, so a checkout without
    /// `.favetto/tasks/` still resolves. It returns `None` for the global view
    /// and never falls back to another path.
    pub fn active_repo_checkout(&self) -> Option<RepoCheckout> {
        repo_checkout(&self.repos, self.active_repo.as_deref())
    }

    /// Perform the `OpenFile` action: open the repo-qualified file in the
    /// read-only viewer. The repo name is preserved so a stale request can
    /// never read another checkout's file.
    pub fn open_file(&mut self, request: OpenFileRequest, cx: &mut Context<Self>) {
        let path = request.repo_path();
        self.open_file_viewer(&path.repo, &path.path, cx);
    }

    /// Open (or replace) the read-only viewer for one repo-relative file.
    pub fn open_file_viewer(&mut self, repo: &str, path: &str, cx: &mut Context<Self>) {
        // The viewer owns the keyboard; a half-typed Files filter must not
        // capture paste or typed characters as an invisible editable buffer.
        self.files_filter_active = false;
        let request = self.file_view.begin_open(repo, path);
        match &self.runtime {
            Some(runtime) => runtime.load_repo_file(request),
            None => {
                self.file_view.fail(
                    &request,
                    "The transport is not running, so the file could not be loaded.",
                );
            }
        }
        cx.notify();
    }

    /// Reload the currently open file in the viewer.
    pub fn reload_file_viewer(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.file_view.begin_reload() else {
            return;
        };
        match &self.runtime {
            Some(runtime) => runtime.load_repo_file(request),
            None => {
                self.file_view.fail(
                    &request,
                    "The transport is not running, so the file could not be loaded.",
                );
            }
        }
        cx.notify();
    }

    /// Retry a failed viewer read (same target, fresh request id).
    pub fn retry_file_viewer(&mut self, cx: &mut Context<Self>) {
        self.reload_file_viewer(cx);
    }

    /// Reload the open viewer in place when its repository changes on disk.
    /// The current content stays visible while the read is in flight; the new
    /// request id still drops any older reply.
    fn refresh_file_viewer_live(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.file_view.begin_refresh() else {
            return;
        };
        match &self.runtime {
            Some(runtime) => runtime.load_repo_file(request),
            None => {
                self.file_view.fail(
                    &request,
                    "The transport is not running, so the file could not be reloaded.",
                );
            }
        }
        cx.notify();
    }

    /// Close the viewer and invalidate its in-flight request.
    pub fn close_file_viewer(&mut self, cx: &mut Context<Self>) {
        self.file_view.close();
        cx.notify();
    }

    /// Copy the viewer's repo-relative path (even while loading/error).
    pub fn copy_file_viewer_path(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.file_view.target().map(|target| target.path.clone()) {
            self.copy_to_clipboard(path, cx);
        }
    }

    /// Copy the currently loaded file text (bounded to what was loaded, never
    /// inventing text lost to truncation).
    pub fn copy_file_viewer_file(&mut self, cx: &mut Context<Self>) {
        if let Some(content) = self.file_view.content().map(str::to_string) {
            self.copy_to_clipboard(content, cx);
        }
    }

    /// Copy the active read-only selection inside the document viewer.
    pub fn copy_file_viewer_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.copy_selection(cx) {
            true
        } else {
            self.show_toast(
                ToastKind::Info,
                "Select some text in the file first.".to_string(),
                cx,
            );
            false
        }
    }

    /// Spawn the Tree-sitter highlight off the UI frame; the result is accepted
    /// only while the same repo/path/content revision is still current.
    fn start_file_highlight(
        &mut self,
        job: crate::file_view::HighlightJob,
        cx: &mut Context<Self>,
    ) {
        let key = job.key.clone();
        let language = job.language;
        let content = job.content.clone();
        let parse = cx
            .background_executor()
            .spawn(async move { crate::syntax::highlight_lines(language, &content) });
        cx.spawn(async move |weak, cx| {
            let spans = parse.await;
            let _ = weak.update(cx, |this: &mut Self, cx| {
                this.file_view.complete_highlight(&key, spans);
                cx.notify();
            });
        })
        .detach();
    }

    /// The read-only file viewer model.
    pub fn file_view(&self) -> &FileViewState {
        &self.file_view
    }

    /// Whether the file viewer surface is open.
    pub fn file_viewer_open(&self) -> bool {
        self.file_view.is_open()
    }

    /// Perform the default `RevealFile` action.
    ///
    /// Reveal prefers the Files panel: it opens the panel, expands the path's
    /// ancestors and selects the row. A path outside the active checkout still
    /// copies the repo-relative path instead of silently doing nothing. It
    /// never opens a viewer or reads the file.
    pub fn reveal_file(&mut self, request: RevealFileRequest, cx: &mut Context<Self>) {
        let path = request.repo_path();
        if self.active_repo.as_deref() == Some(path.repo.as_str()) {
            self.files_panel_open = true;
            if self.repo_files.reveal_path(&path.path) {
                self.copy_repo_path(path, cx);
            } else {
                // The snapshot may be stale or not loaded yet; fetch it and
                // still confirm the path the caller asked for.
                self.refresh_repo_files();
                self.copy_repo_path(path, cx);
            }
        } else {
            self.copy_repo_path(path, cx);
        }
    }

    fn copy_repo_path(&mut self, path: RepoPath, cx: &mut Context<Self>) {
        self.copy_to_clipboard(path.path, cx);
    }

    /// Focus one var in the launch sheet (a field click).
    pub fn focus_catalog_field(&mut self, index: usize) {
        if let Some(form) = self.catalog.launch_mut() {
            if index < form.fields.len() {
                form.focused = index;
            }
        }
    }

    /// Focus the launch sheet's agent picker.
    pub fn focus_catalog_agent(&mut self) {
        self.catalog.focus_launch_agent();
    }

    /// Focus the launch sheet's model input.
    pub fn focus_catalog_model(&mut self) {
        self.catalog.focus_launch_model();
    }

    /// Select an agent override from the launch sheet's picker.
    pub fn set_catalog_agent(&mut self, name: &str) {
        self.catalog.set_launch_agent(name);
    }

    /// Set a var value from a declared choice chip.
    pub fn set_catalog_field_value(&mut self, index: usize, value: String) {
        if let Some(form) = self.catalog.launch_mut() {
            if let Some(field) = form.fields.get_mut(index) {
                field.value = TextInput::new(value);
                field.error = None;
                form.server_error = None;
                form.focused = index;
            }
        }
    }

    /// Retry a failed preview read.
    pub fn retry_catalog_preview(&mut self) {
        self.catalog.invalidate_preview();
        self.ensure_catalog_preview();
    }

    /// Copy the selected definition's Markdown source.
    pub fn copy_catalog_source(&mut self, cx: &mut Context<Self>) {
        let Some(markdown) = self
            .catalog
            .preview()
            .and_then(|preview| preview.markdown.clone())
        else {
            self.show_toast(
                ToastKind::Info,
                "Select a definition with a loaded source first.".to_string(),
                cx,
            );
            return;
        };
        self.copy_to_clipboard(markdown, cx);
    }

    /// Validate the launch sheet and send `tasks.start`. A validation failure
    /// stays inline; a transport failure is attached to the form too.
    pub fn submit_catalog_launch(&mut self) {
        // A selected agent the daemon does not offer is caught here as well as
        // on the server: the roster is the same `agents.list` the daemon uses,
        // so the sheet can explain the typo without a round trip. The selected
        // override, not the definition's pinned agent, is what runs.
        let missing_agent = self.catalog.launch().and_then(|form| {
            form.agent.clone().filter(|agent| {
                form.show_overrides()
                    && !self.agents.is_empty()
                    && !self
                        .agents
                        .iter()
                        .any(|choice| &choice.name == agent && choice.available)
            })
        });
        if let Some(agent) = missing_agent {
            if let Some(form) = self.catalog.launch_mut() {
                form.submitting = false;
                form.server_error = Some(format!(
                    "Agent '{agent}' is not configured or not available on the daemon."
                ));
            }
            return;
        }
        let Some(form) = self.catalog.launch_mut() else {
            return;
        };
        if form.submitting {
            return;
        }
        if !form.validate() {
            return;
        }
        let Some(input) = form.input() else {
            return;
        };
        let name = form.entry.name.clone();
        let (agent, model) = form.overrides();
        form.submitting = true;
        form.server_error = None;
        match &self.runtime {
            Some(runtime) => runtime.start_catalog_task(name, input, agent, model),
            None => {
                if let Some(form) = self.catalog.launch_mut() {
                    form.submitting = false;
                    form.server_error = Some(
                        "The transport is not running, so the task was not started.".to_string(),
                    );
                }
            }
        }
    }

    pub fn close_catalog_launch(&mut self) {
        self.catalog.close_launch();
    }

    /// Open the secondary one-shot sheet with the daemon's agent roster.
    pub fn open_oneshot(&mut self) {
        let agents = self.agent_choices();
        self.catalog.open_oneshot(agents);
    }

    pub fn close_oneshot(&mut self) {
        self.catalog.close_oneshot();
    }

    /// Send `tasks.start_oneshot` with the chosen agent and cwd.
    pub fn submit_oneshot(&mut self) {
        let Some(form) = self.catalog.oneshot_mut() else {
            return;
        };
        if form.submitting {
            return;
        }
        if form.agent.is_none() {
            form.server_error = Some("Choose an agent first.".to_string());
            return;
        }
        let unavailable = form
            .agent
            .as_ref()
            .and_then(|name| form.agents.iter().find(|choice| &choice.name == name))
            .is_some_and(|choice| !choice.available);
        if unavailable {
            form.server_error =
                Some("That agent is not available on the daemon; choose another one.".to_string());
            return;
        }
        let agent = form.agent.clone();
        let cwd = form.cwd.value().trim().to_string();
        form.submitting = true;
        form.server_error = None;
        match &self.runtime {
            Some(runtime) => runtime.start_oneshot(agent, (!cwd.is_empty()).then_some(cwd)),
            None => {
                if let Some(form) = self.catalog.oneshot_mut() {
                    form.submitting = false;
                    form.server_error =
                        Some("The transport is not running, so no session was opened.".to_string());
                }
            }
        }
    }

    /// Select the agent chip in the one-shot sheet.
    pub fn select_oneshot_agent(&mut self, name: &str) {
        self.catalog.set_oneshot_agent(name);
    }

    pub fn focus_oneshot(&mut self, focus: OneShotFocus) {
        self.catalog.set_oneshot_focus(focus);
    }

    /// ↑/↓ while the one-shot agent picker has focus.
    pub fn cycle_oneshot_agent(&mut self, delta: isize) {
        self.catalog.cycle_oneshot_agent(delta);
    }

    /// The free-standing Agent panel state.
    pub fn standalone_agent(&self) -> &StandaloneAgent {
        &self.standalone
    }

    /// The Agent panel's session history panel state.
    pub fn agent_session_menu(&self) -> &SessionMenu {
        &self.standalone.session_menu
    }

    /// The merged live + durable-history rows shown by the panel, narrowed by
    /// the title filter when one is set.
    pub fn agent_session_rows(&self) -> Vec<SessionMenuRow> {
        let rows = session_menu::merge_rows(
            &self.sessions,
            &self.standalone.session_menu.history,
            &self.tasks,
            self.standalone.session_id.as_deref(),
        );
        session_menu::filter_rows(rows, self.standalone.session_menu.search_query())
    }

    /// Whether typed characters currently go to the panel's title filter.
    pub fn agent_session_search_active(&self) -> bool {
        self.standalone.session_menu.is_search_active()
    }

    /// `/` on the focused panel: take typed characters from the composer and
    /// land the highlight on the first selectable visible row.
    pub fn focus_agent_session_search(&mut self) {
        if !self.standalone.session_menu.is_open() {
            return;
        }
        self.blur_detail_prompt();
        self.standalone.session_menu.activate_search();
        let rows = self.agent_session_rows();
        self.standalone.session_menu.after_search_edit(&rows);
    }

    /// Leave the filter without clearing it, so list shortcuts work again.
    pub fn deactivate_agent_session_search(&mut self) {
        self.standalone.session_menu.deactivate_search();
    }

    /// Clear the panel's title filter. Returns whether anything changed so
    /// `Esc` only closes the drawer when the field is already empty.
    pub fn clear_agent_session_search(&mut self) -> bool {
        let changed = self.standalone.session_menu.clear_search();
        if changed {
            let rows = self.agent_session_rows();
            self.standalone.session_menu.ensure_highlight(&rows);
        }
        changed
    }

    /// Whether the conversation surface should show the session restore loader.
    ///
    /// Covers both in-flight signals: the client-side attach/load request and a
    /// daemon-reported restoring session. The previous feed is hidden meanwhile
    /// so it cannot be mistaken for the session being opened.
    pub fn agent_session_restoring(&self) -> bool {
        self.standalone.pending_switch.is_some()
            || self
                .active_agent_session()
                .is_some_and(|session| session.load_state == AgentLoadState::Loading)
    }

    /// Set the panel's remembered visibility for the current client session.
    pub fn set_agent_sessions_panel_open(&mut self, open: bool) {
        self.standalone.session_menu.set_open(open);
    }

    /// Open or close the persistent session panel and refresh its history.
    ///
    /// Toggling never moves focus: the wide layout keeps the composer's text
    /// target and the narrow drawer is dismissed explicitly by the shell.
    pub fn toggle_agent_sessions_menu(&mut self, cx: &mut Context<Self>) {
        if self.standalone.session_menu.is_open() {
            self.close_agent_sessions_menu();
            cx.notify();
            return;
        }
        if self.standalone.starting || self.standalone.closing {
            return;
        }
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.prompt_focused = false;
            conversation.close_picker();
        }
        self.standalone.model_select.close();
        self.standalone.switch_error = None;
        self.standalone.session_menu.open();
        let rows = self.agent_session_rows();
        self.standalone.session_menu.ensure_highlight(&rows);
        self.load_agent_session_history();
        cx.notify();
    }

    /// Close the session panel without changing the conversation.
    pub fn close_agent_sessions_menu(&mut self) {
        self.standalone.session_menu.close();
    }

    /// Whether the session panel is visible.
    pub fn agent_sessions_menu_open(&self) -> bool {
        self.standalone.session_menu.is_open()
    }

    /// Reload `agents.history` while keeping the current rows visible.
    fn load_agent_session_history(&mut self) {
        self.standalone.session_menu.begin_history_load();
        match &self.runtime {
            Some(runtime) => runtime.load_agent_history(),
            None => self.standalone.session_menu.fail_history(
                "The transport is not running, so history is unavailable.".to_string(),
            ),
        }
    }

    /// Refresh the panel's history when it is visible (`r`, route entry and
    /// lifecycle changes all funnel through here).
    pub fn refresh_agent_session_history(&mut self) {
        if self.standalone.session_menu.is_open() {
            self.load_agent_session_history();
        }
    }

    /// Move the panel highlight, skipping the current and disabled rows.
    pub fn move_agent_session_selection(&mut self, delta: isize) {
        let rows = self.agent_session_rows();
        self.standalone.session_menu.ensure_highlight(&rows);
        self.standalone.session_menu.move_selection(delta, &rows);
    }

    /// Home/End on the panel.
    pub fn jump_agent_session_selection(&mut self, last: bool) {
        let rows = self.agent_session_rows();
        self.standalone.session_menu.ensure_highlight(&rows);
        self.standalone.session_menu.select_edge(last, &rows);
    }

    /// PageUp/PageDown on the panel.
    pub fn page_agent_session_selection(&mut self, delta: isize) {
        let rows = self.agent_session_rows();
        self.standalone.session_menu.ensure_highlight(&rows);
        self.standalone
            .session_menu
            .move_selection_page(delta, &rows, SESSION_PANEL_PAGE);
    }

    /// Open the highlighted row (Enter on the panel).
    pub fn open_highlighted_agent_session(&mut self, cx: &mut Context<Self>) {
        let rows = self.agent_session_rows();
        self.standalone.session_menu.ensure_highlight(&rows);
        let Some(row) = self.standalone.session_menu.highlighted_row(&rows).cloned() else {
            return;
        };
        self.choose_agent_session(&row.id, cx);
    }

    /// Explicitly switch to one row's session. Only attach/load are sent; the
    /// panel never starts or closes a session here.
    pub fn choose_agent_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.standalone.pending_switch.is_some() {
            return;
        }
        let rows = self.agent_session_rows();
        let Some(row) = rows.iter().find(|row| row.id == session_id).cloned() else {
            return;
        };
        if !row.selectable() {
            if let Some(reason) = row.blocked_reason() {
                self.show_toast(ToastKind::Info, reason, cx);
            }
            return;
        }
        // Keep the visible filter but hand the keyboard back to the list, as
        // the Inbox history does after a row click/Enter.
        self.standalone.session_menu.deactivate_search();
        if self.runtime.is_none() {
            self.standalone.switch_error =
                Some("The transport is not running, so the session was not opened.".to_string());
            self.show_toast(
                ToastKind::Error,
                "Could not switch sessions: the transport is not running.".to_string(),
                cx,
            );
            return;
        }
        self.standalone.pending_switch = Some(row.id.clone());
        self.standalone.switch_error = None;
        match (row.action, &self.runtime) {
            (SessionMenuAction::Attach, Some(runtime)) => {
                runtime.attach_agent_session(row.id);
            }
            (SessionMenuAction::Load, Some(runtime)) => {
                runtime.load_agent_session(row.id);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Start the durable structured backfill for the panel's active session.
    ///
    /// The Agent route has no task to pass to `tasks.events`, so it pages
    /// `agents.events` by session id instead. A cached conversation keeps its
    /// loaded state; only a never-watched session shows the loading surface.
    fn begin_standalone_events(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.standalone.session_id.as_deref() != Some(session_id.as_str()) {
            return;
        }
        let conversation = &mut self.standalone.conversation;
        conversation.events_loading = !conversation.events_loaded;
        conversation.events_error = None;
        if let Some(runtime) = &self.runtime {
            runtime.load_agent_events(session_id, 0);
        }
        cx.notify();
    }

    /// Retry the Agent panel's structured backfill after a failure.
    pub fn retry_standalone_events(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.standalone.session_id.clone() else {
            return;
        };
        self.standalone.conversation.events_loading = true;
        self.standalone.conversation.events_error = None;
        if let Some(runtime) = &self.runtime {
            runtime.load_agent_events(session_id, 0);
        }
        cx.notify();
    }

    /// Fold one explicit attach/load reply in, dropping stale targets.
    fn finish_agent_session_switch(
        &mut self,
        session_id: String,
        result: Result<Box<favetto_wire::rpc::AgentAttachResult>, ClientError>,
        cx: &mut Context<Self>,
    ) {
        if self.standalone.pending_switch.as_deref() != Some(session_id.as_str()) {
            return;
        }
        self.standalone.pending_switch = None;
        match result {
            Ok(attached) => {
                let attached = *attached;
                if attached.session.id != session_id {
                    self.standalone.switch_error = Some(format!(
                        "The daemon returned session '{}' instead of the selected one.",
                        attached.session.id
                    ));
                    self.show_toast(
                        ToastKind::Error,
                        "The daemon opened a different session than the one selected.".to_string(),
                        cx,
                    );
                    return;
                }
                let history = self
                    .standalone
                    .session_menu
                    .history
                    .iter()
                    .find(|entry| entry.id == session_id)
                    .cloned();
                let cwd = history.map(|entry| entry.cwd);
                let repo = cwd.as_ref().and_then(|cwd| {
                    self.repos
                        .iter()
                        .find(|repo| cwd.as_path() == std::path::Path::new(&repo.path))
                        .map(|repo| repo.name.clone())
                });
                self.standalone.switch_to(attached);
                self.standalone.set_location(cwd, repo);
                if let Some(session_id) = self.standalone.session_id.clone() {
                    self.begin_standalone_events(session_id, cx);
                }
                let sessions = self.sessions.clone();
                self.standalone.conversation.sync_elicitation(&sessions);
                self.refresh_snapshot();
                self.refresh_agent_session_history();
                self.show_toast(
                    ToastKind::Success,
                    "Switched to the selected agent session.".to_string(),
                    cx,
                );
            }
            Err(error) => {
                if error.is_unauthorized() {
                    self.connection = ConnectionState::Unauthorized {
                        token_path: self.config.token_source.label(),
                    };
                }
                self.standalone.switch_error = Some(format!("Could not switch sessions: {error}."));
                self.show_toast(
                    ToastKind::Error,
                    format!("Could not switch agent sessions: {error}."),
                    cx,
                );
            }
        }
    }

    /// The active standalone session from `agents.list`, falling back to the
    /// attach result until the roster catches up.
    pub fn active_agent_session(&self) -> Option<&AgentSessionInfo> {
        let session_id = self.standalone.session_id.as_deref()?;
        self.sessions
            .iter()
            .find(|session| session.id == session_id)
            .or(self.standalone.session.as_ref())
    }

    /// Select the agent a new standalone session will use.
    pub fn select_standalone_agent(&mut self, name: &str) {
        if !self
            .available_agent_choices()
            .iter()
            .any(|choice| choice.name == name)
        {
            return;
        }
        let changed = self.standalone.chosen_agent.as_deref() != Some(name);
        if changed {
            self.standalone.choose_agent(name.to_string());
        }
        self.standalone.start_error = None;
        self.load_agent_providers(name, changed);
    }

    /// Cycle the Agent panel's agent picker (↑/↓).
    pub fn cycle_standalone_agent(&mut self, delta: isize) {
        let choices = self.available_agent_choices();
        if choices.is_empty() {
            return;
        }
        let current = self
            .standalone
            .chosen_agent
            .as_deref()
            .and_then(|name| choices.iter().position(|choice| choice.name == name))
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(choices.len() as isize) as usize;
        let name = choices[next].name.clone();
        self.select_standalone_agent(&name);
    }

    /// Request one agent's provider catalog unless it is already loaded or in
    /// flight. `force` retries a failed fetch after an explicit agent change.
    fn load_agent_providers(&mut self, agent: &str, force: bool) {
        let should_load = match self.standalone.provider_catalog(agent) {
            Some(AgentProviderCatalog::Loaded(_) | AgentProviderCatalog::Loading) => false,
            Some(AgentProviderCatalog::Failed(_)) => force,
            None => true,
        };
        if !should_load {
            return;
        }
        self.standalone.begin_catalog_load(agent);
        match &self.runtime {
            Some(runtime) => runtime.load_agent_providers(agent.to_string()),
            None => self.standalone.catalog_failed(
                agent,
                "The transport is not running, so models cannot be loaded.".to_string(),
            ),
        }
    }

    /// The chosen agent's catalog status, for the pre-start form.
    pub fn agent_model_catalog(&self) -> Option<&AgentProviderCatalog> {
        self.standalone
            .chosen_agent
            .as_deref()
            .and_then(|agent| self.standalone.provider_catalog(agent))
    }

    /// Open the pre-start model select, or close it when already open. Returns
    /// whether the list is now open.
    pub fn toggle_agent_model_select(&mut self) -> bool {
        if self.standalone.model_select.is_open() {
            self.standalone.model_select.close();
            return false;
        }
        if !self.standalone.can_open_model_select() {
            return false;
        }
        let Some(select) = self.standalone.agent_model_select() else {
            return false;
        };
        self.standalone.model_select.open(select);
        true
    }

    /// Close the pre-start model select without changing the selection.
    pub fn close_agent_model_select(&mut self) {
        self.standalone.model_select.close();
    }

    /// The open model select, for the view's overlay.
    pub fn agent_model_select(&self) -> Option<&crate::conversation::SessionSelect> {
        self.standalone.model_select.select()
    }

    /// The highlighted row index in the open model select.
    pub fn agent_model_highlighted(&self) -> Option<usize> {
        self.standalone.model_select.highlighted()
    }

    /// Whether the model select is open.
    pub fn agent_model_select_open(&self) -> bool {
        self.standalone.model_select.is_open()
    }

    /// Move the model highlight, clamped to the advertised rows.
    pub fn move_agent_model_selection(&mut self, delta: isize) -> bool {
        self.standalone.model_select.move_highlight(delta)
    }

    pub fn first_agent_model(&mut self) -> bool {
        self.standalone.model_select.highlight_first()
    }

    pub fn last_agent_model(&mut self) -> bool {
        self.standalone.model_select.highlight_last()
    }

    /// Apply the highlighted model row. `Agent default` clears the override.
    pub fn confirm_agent_model(&mut self) -> bool {
        self.standalone.confirm_model()
    }

    /// Apply one clicked model row by index.
    pub fn select_agent_model_row(&mut self, index: usize) -> bool {
        self.standalone.model_select.highlight(index);
        self.standalone.confirm_model()
    }

    /// Start a free-standing ACP session in the active repo's main checkout.
    pub fn start_standalone_agent(&mut self, cx: &mut Context<Self>) {
        if self.standalone.starting {
            return;
        }
        let Some(cwd) = self.active_repo_path() else {
            self.standalone.start_error = Some(
                "Select a repository first: the Agent panel runs in its main checkout, never the daemon cwd."
                    .to_string(),
            );
            return;
        };
        let choices = self.available_agent_choices();
        let Some(agent) = self
            .standalone
            .chosen_agent
            .clone()
            .filter(|chosen| choices.iter().any(|choice| choice.name == *chosen))
        else {
            self.standalone.start_error =
                Some("Choose an available agent before starting.".to_string());
            return;
        };
        let (provider, model) = match self.standalone.model.clone() {
            Some(selection) => (selection.provider, Some(selection.model)),
            None => (None, None),
        };
        self.standalone.pending_cwd = Some(cwd.clone());
        self.standalone.pending_repo = self.active_repo.clone();
        self.standalone.starting = true;
        self.standalone.start_error = None;
        self.standalone.close_error = None;
        self.standalone.model_select.close();
        match &self.runtime {
            Some(runtime) => runtime.start_agent(Some(agent), provider, model, Some(cwd), true),
            None => {
                self.standalone.starting = false;
                self.standalone.start_error =
                    Some("The transport is not running, so no session was started.".to_string());
                self.show_toast(
                    ToastKind::Error,
                    "Could not start the agent: the transport is not running.".to_string(),
                    cx,
                );
            }
        }
    }

    /// Close the active standalone session through `agents.close`.
    pub fn close_standalone_agent(&mut self, cx: &mut Context<Self>) {
        if self.standalone.closing {
            return;
        }
        let Some(session_id) = self.standalone.session_id.clone() else {
            self.standalone.clear();
            return;
        };
        self.standalone.closing = true;
        self.standalone.close_error = None;
        match &self.runtime {
            Some(runtime) => runtime.close_agent(session_id),
            None => {
                self.standalone.closing = false;
                self.standalone.close_error = Some(
                    "The transport is not running, so the session was not closed.".to_string(),
                );
                self.show_toast(
                    ToastKind::Error,
                    "Could not close the agent session: the transport is not running.".to_string(),
                    cx,
                );
            }
        }
    }

    /// Refresh the active surface: its run rows on Inbox, the catalog on
    /// Catalog, the schedule table on Schedules, and always the ping (so the
    /// status bar and repo label stay honest).
    pub fn refresh_active(&mut self) {
        match self.active_route {
            Route::Inbox => self.refresh_snapshot(),
            Route::Changes => self.refresh_diff(),
            Route::Agent => {
                self.refresh_snapshot();
                self.refresh_agent_session_history();
            }
            Route::Catalog => self.refresh_catalog(),
            Route::Workflows => {
                self.refresh_snapshot();
                if let Some(root_id) = self.selected_workflow_root() {
                    self.load_workflow_inspect(root_id);
                }
            }
            Route::Schedules => {
                self.refresh_schedules();
                self.refresh_catalog();
            }
            Route::Settings => {
                self.refresh_snapshot();
                self.refresh_daemon_config();
            }
        }
        self.ping();
    }

    pub fn connection(&self) -> &ConnectionState {
        &self.connection
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// The saved local terminal preferences.
    pub fn terminal_config(&self) -> &TerminalConfig {
        &self.config.terminal
    }

    /// The saved editor/document typography used by both document surfaces.
    pub fn editor_config(&self) -> &EditorConfig {
        &self.config.editor
    }

    /// The active top-level surface.
    pub fn active_route(&self) -> Route {
        self.active_route
    }

    /// Switch surfaces. Changing routes always leaves a pushed detail page and
    /// dismisses the read-only file viewer, invalidating any in-flight read, so
    /// navigating from the sidebar/palette/keyboard never leaves the viewer
    /// hiding the destination or holding the keyboard.
    pub fn navigate(&mut self, route: Route) {
        // The viewer replaces the route surface; route changes always close it
        // (including navigating to the route that was already active).
        self.file_view.close();
        if self.active_route == Route::Inbox && route != Route::Inbox {
            // Leave search mode but keep the query, filter and lens for the
            // session (docs §2, Working Memory).
            self.tasks_search_active = false;
        }
        if self.active_route == Route::Catalog && route != Route::Catalog {
            // A sheet belongs to the Catalog surface; leaving it must not leave
            // a hidden modal that still owns the keyboard.
            self.catalog.deactivate_search();
            self.catalog.close_launch();
            self.catalog.close_oneshot();
        }
        if self.active_route == Route::Schedules && route != Route::Schedules {
            // The edit sheet and the delete dialog belong to this surface.
            self.schedules.close_editor();
            self.schedules.close_confirm();
        }
        if self.active_route == Route::Settings && route != Route::Settings {
            self.settings.blur();
        }
        if self.active_route == Route::Changes && route != Route::Changes {
            self.diff.close_picker();
            self.diff.deactivate_filter();
        }
        // A confirmation is about one row on one surface; leaving the surface
        // must not leave a hidden dialog targeting it.
        self.task_confirm = None;
        self.workflow_confirm = None;
        self.active_route = route;
        self.detail_open = false;
        if route == Route::Inbox {
            // The first visit catches up even if the connect-time load was
            // missed; later visits keep the current rows until the new
            // snapshot lands.
            self.refresh_snapshot();
        } else if route == Route::Changes {
            // Re-listing targets also re-runs the comparison, so switching back
            // to the route never shows a mutation from another client as fresh.
            self.refresh_diff();
        } else if route == Route::Catalog {
            self.refresh_catalog();
        } else if route == Route::Workflows {
            // The root list is derived from the shared snapshot; a first visit
            // fetches it and then selects the newest root.
            self.refresh_snapshot();
            self.ensure_workflow_root();
        } else if route == Route::Schedules {
            self.refresh_schedules();
            // The create/edit sheet's task picker is the same catalog list.
            self.refresh_catalog();
        } else if route == Route::Settings || route == Route::Agent {
            // The Agents card and the Agent panel share the session roster.
            self.refresh_snapshot();
            if route == Route::Settings {
                self.refresh_daemon_config();
            } else {
                // The panel is a primary navigation surface: first entry loads
                // history immediately, and later visits keep the previous rows
                // visible while they refresh.
                self.refresh_agent_session_history();
            }
        }
    }

    /// Whether the narrow layout is showing the pushed detail page.
    pub fn is_detail_open(&self) -> bool {
        self.detail_open
    }

    /// Push the detail page on a narrow window.
    pub fn open_detail(&mut self) {
        self.detail_open = true;
    }

    /// Leave the pushed detail page (Escape/back).
    pub fn close_detail(&mut self) {
        self.detail_open = false;
    }

    /// Ask the runtime for a fresh `repos.list`. An older registry stays visible
    /// on failure, so the bar never falls back to the daemon cwd.
    pub fn refresh_repos(&mut self) {
        match &self.runtime {
            Some(runtime) => runtime.refresh_repos(),
            None => {
                self.last_error = Some("the transport is not running".to_string());
            }
        }
    }

    /// Ask the runtime for the active repo's `repos.files` snapshot.
    ///
    /// A new request id invalidates an in-flight reply; an existing tree stays
    /// visible (`Loadable::Refreshing`) so a refresh does not flicker. With no
    /// active repo the model is cleared and the panel renders its explicit
    /// select-a-repository state.
    pub fn refresh_repo_files(&mut self) {
        self.file_view.invalidate_pending_on_refresh();
        let Some(repo) = self.active_repo.clone() else {
            self.repo_files.reset();
            self.repo_files_load.clear();
            return;
        };
        let request_id = self.repo_files_load.begin();
        match &self.runtime {
            Some(runtime) => runtime.load_repo_files(repo, request_id),
            None => {
                self.repo_files_load
                    .fail(request_id, "the transport is not running");
            }
        }
    }

    /// Retry the failed `repos.files` read.
    pub fn retry_repo_files(&mut self) {
        self.refresh_repo_files();
    }

    /// Open or close the Files panel. Opening it fetches when no snapshot for
    /// the active repo is loaded yet.
    pub fn toggle_files_panel(&mut self) {
        let open = !self.files_panel_open;
        self.open_files_panel(open);
    }

    /// Open or close the Files panel explicitly.
    pub fn open_files_panel(&mut self, open: bool) {
        self.files_panel_open = open;
        if open {
            let current = self.repo_files.repo().map(str::to_string);
            if current.as_deref() != self.active_repo.as_deref() {
                self.refresh_repo_files();
            }
        } else {
            self.files_filter_active = false;
        }
    }

    /// Whether the Files panel is open.
    pub fn files_panel_open(&self) -> bool {
        self.files_panel_open
    }

    /// The Files panel's stored width.
    pub fn files_panel_width(&self) -> FilesPanelWidth {
        self.files_panel_width
    }

    /// Store a fitted or dragged Files panel width.
    pub fn set_files_panel_width(&mut self, width: FilesPanelWidth) {
        self.files_panel_width = width;
    }

    /// The Files tree model.
    pub fn repo_files(&self) -> &RepoFiles {
        &self.repo_files
    }

    /// The mutable Files tree model (navigation and expansion).
    pub fn repo_files_mut(&mut self) -> &mut RepoFiles {
        &mut self.repo_files
    }

    /// The `repos.files` request state.
    pub fn repo_files_load(&self) -> &Loadable<RepoFilesSnapshot> {
        &self.repo_files_load
    }

    /// Whether typed characters go to the Files filter.
    pub fn files_filter_active(&self) -> bool {
        self.files_filter_active
    }

    /// Focus the Files filter (`/`).
    pub fn activate_files_filter(&mut self) {
        if self.files_panel_open {
            self.files_filter_active = true;
        }
    }

    /// Leave the Files filter without clearing its text.
    pub fn deactivate_files_filter(&mut self) {
        self.files_filter_active = false;
    }

    /// Clear the Files filter text and the derived query.
    pub fn clear_files_filter(&mut self) {
        self.files_filter.set_value(String::new());
        self.repo_files.set_query(String::new());
    }

    /// The Files filter buffer.
    pub fn files_filter_input(&self) -> &TextInput {
        &self.files_filter
    }

    /// Whether the filter holds a query.
    pub fn files_filter_has_text(&self) -> bool {
        !self.files_filter.is_empty()
    }

    /// The width the shell currently reserves for a docked Files panel.
    ///
    /// Route views subtract this from their own content width so a docked Files
    /// column never squeezes the Agent conversation or the Catalog preview.
    pub fn workspace_left_dock(&self) -> f32 {
        self.workspace_left_dock
    }

    /// The content width left after a docked Files panel.
    pub fn workspace_content_width(&self, base_width: f32) -> f32 {
        (base_width - self.workspace_left_dock).max(0.0)
    }

    /// Record the actual docked width computed by the shell.
    pub fn set_workspace_left_dock(&mut self, width: f32) {
        self.workspace_left_dock = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
    }

    /// Activate the highlighted Files row: open files in the read-only viewer
    /// and leave directories unchanged.
    pub fn activate_repo_files_selection(&mut self, cx: &mut Context<Self>) {
        if self.repo_files.selected_is_dir() {
            return;
        }
        let Some(path) = self.repo_files.selection_path().map(str::to_string) else {
            return;
        };
        let Some(repo) = self
            .repo_files
            .repo()
            .map(str::to_string)
            .or_else(|| self.active_repo.clone())
        else {
            return;
        };
        self.open_file_viewer(&repo, &path, cx);
    }

    /// Copy the highlighted Files row's repo-relative path (`c` / Copy path).
    pub fn copy_repo_files_selection_path(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.repo_files.selection_path().map(str::to_string) {
            if !self.repo_files.selected_is_dir() {
                self.copy_to_clipboard(path, cx);
            }
        }
    }

    /// Copy the current `repos.files` error for support.
    pub fn copy_repo_files_error(&mut self, cx: &mut Context<Self>) {
        if let Some(message) = self.repo_files_load.error().map(str::to_string) {
            self.copy_to_clipboard(message, cx);
        }
    }

    /// Store a fresh registry and active repo (`repos.list` / `repos.activate`).
    ///
    /// The active repo scopes Inbox and Catalog, so a change invalidates
    /// the memoized lists, re-clamps their selections and drops a catalog
    /// preview that is no longer in scope.
    fn set_repos(&mut self, repos: Vec<RepoInfo>, active: Option<String>) {
        let active_changed = self.active_repo != active;
        self.repos = repos;
        self.active_repo = active;
        self.repos_loaded = true;
        self.catalog.set_active_repo(self.active_repo.clone());
        // A switch requested from the picker is confirmed by whichever response
        // first reports the requested repo active: the `repos.activate` reply
        // or the `catalog.updated`-driven `repos.list` (a dropped reply must
        // not leave a stale modal). Rejections go through `RepoPicker::fail`,
        // which clears the pending target and keeps the modal for its error.
        let requested_active = self
            .repo_picker
            .pending_target()
            .is_some_and(|target| target == self.active_repo.as_deref());
        if requested_active {
            self.repo_picker.close();
        }
        self.repo_picker.clamp_selection(&self.repos);
        if active_changed {
            self.touch_snapshot();
            self.clamp_list_selections();
            // The in-scope selection may have moved; fetch its preview without
            // waiting for a catalog reload.
            self.ensure_catalog_preview();
            // The Changes surface is repo-scoped: a switch invalidates every
            // target, selection, revision and hunk.
            self.diff.set_repo(self.active_repo.clone());
            if self.active_route == Route::Changes {
                self.refresh_diff();
            }
            // Files are scoped to one checkout: drop the old tree immediately
            // and fetch the new one while the panel stays open.
            self.repo_files.reset();
            self.repo_files_load.clear();
            self.file_view.invalidate_repo(self.active_repo.as_deref());
            if self.files_panel_open && self.runtime.is_some() {
                self.refresh_repo_files();
            }
        }
    }

    /// Keep a row highlight inside the active repo when a switch hides it.
    fn clamp_list_selections(&mut self) {
        let keys = self.inbox_visible_keys();
        if self
            .inbox_selected
            .as_ref()
            .is_some_and(|key| !keys.contains(key))
        {
            self.inbox_selected = None;
        }
    }

    /// The top-bar label for the daemon-wide active repo. It is derived from
    /// `repos.list`, never from the daemon cwd.
    pub fn repo_label(&self) -> String {
        repos::active_repo_label(self.active_repo.as_deref(), self.repos_loaded)
    }

    /// Whether a task/event row is in scope for the active repo.
    pub fn repo_visible(&self, repo: Option<&str>) -> bool {
        repos::repo_visible(self.active_repo.as_deref(), repo)
    }

    /// Whether a catalog entry is in scope (active repo plus globals).
    pub fn catalog_visible(&self, repo: Option<&str>) -> bool {
        repos::catalog_visible(self.active_repo.as_deref(), repo)
    }

    /// The known-repos registry, newest daemon order preserved.
    pub fn repos(&self) -> &[RepoInfo] {
        &self.repos
    }

    /// The daemon-wide active repo name, if any.
    pub fn active_repo(&self) -> Option<&str> {
        self.active_repo.as_deref()
    }

    /// The repo picker's transient state.
    pub fn repo_picker(&self) -> &RepoPicker {
        &self.repo_picker
    }

    pub fn repo_picker_open(&self) -> bool {
        self.repo_picker.is_open()
    }

    /// Open the searchable switcher, preserving the daemon registry.
    pub fn open_repo_picker(&mut self) {
        self.repo_picker.open(&self.repos);
        if self.repos.is_empty() && !self.repos_loaded {
            self.refresh_repos();
        }
    }

    pub fn close_repo_picker(&mut self) {
        self.repo_picker.close();
    }

    /// The filtered picker rows (always with the leading global row).
    pub fn repo_picker_entries(&self) -> Vec<repos::RepoOption> {
        self.repo_picker.entries(&self.repos)
    }

    pub fn move_repo_picker_selection(&mut self, delta: isize) {
        self.repo_picker.move_selection(delta, &self.repos);
    }

    pub fn select_repo_picker_row(&mut self, index: usize) {
        self.repo_picker.select(index, &self.repos);
    }

    /// Enter on the picker: activate the highlighted repo, or explain why an
    /// unavailable checkout cannot be selected instead of silently doing nothing.
    pub fn activate_repo_selected(&mut self) {
        let Some(option) = self.repo_picker.selected_option(&self.repos) else {
            return;
        };
        if !option.selectable {
            let name = option.name.unwrap_or_else(|| "global".to_string());
            self.repo_picker.fail(format!(
                "'{name}' is not available on the daemon host. It is marked (missing)."
            ));
            return;
        }
        self.activate_repo(option.name);
    }

    /// Send `repos.activate` (`None` clears the active repo). The modal stays
    /// open while the call is in flight so a rejection can be shown inline; it
    /// closes from [`Self::set_repos`] once the requested repo is active.
    pub fn activate_repo(&mut self, name: Option<String>) {
        if self.repo_picker.is_submitting() {
            return;
        }
        self.repo_picker.begin_submit(name.clone());
        match &self.runtime {
            Some(runtime) => runtime.activate_repo(name),
            None => self.repo_picker.fail(
                "The transport is not running, so the repository was not switched.".to_string(),
            ),
        }
    }

    /// The Changes surface's pure model.
    pub fn diff(&self) -> &DiffState {
        &self.diff
    }

    /// Mutable model access for the Changes view tests.
    #[cfg(test)]
    pub(crate) fn diff_mut(&mut self) -> &mut DiffState {
        &mut self.diff
    }

    /// Set the route without triggering a load, for view tests.
    #[cfg(test)]
    pub(crate) fn set_active_route_for_test(&mut self, route: Route) {
        self.active_route = route;
    }

    pub(crate) fn set_connection_for_test(&mut self, connection: ConnectionState) {
        self.connection = connection;
    }

    pub(crate) fn set_last_ping_for_test(&mut self, snapshot: Option<PingSnapshot>) {
        self.last_ping = snapshot;
    }

    /// Scope Changes to the active repo and reload its targets.
    ///
    /// A refresh keeps the previous list and hunks visible while the new
    /// targets are read; re-listing also re-runs the comparison so the surface
    /// never mixes revisions from different worktree states.
    pub fn refresh_diff(&mut self) {
        self.diff.set_repo(self.active_repo.clone());
        if self.diff.repo().is_none() {
            return;
        }
        self.start_diff_targets();
    }

    fn start_diff_targets(&mut self) {
        let Some(request) = self.diff.begin_targets() else {
            return;
        };
        match &self.runtime {
            Some(runtime) => runtime.load_diff_targets(request),
            None => {
                self.diff.fail_targets(
                    &request,
                    "The transport is not running, so the diff targets were not loaded.",
                );
            }
        }
    }

    fn start_diff_summary(&mut self) {
        let Some(request) = self.diff.begin_summary() else {
            return;
        };
        match &self.runtime {
            Some(runtime) => runtime.load_repo_diff(request),
            None => {
                self.diff.fail_summary(
                    &request,
                    "The transport is not running, so the comparison was not loaded.",
                );
            }
        }
    }

    fn start_diff_file(&mut self) {
        let Some(request) = self.diff.begin_file() else {
            return;
        };
        match &self.runtime {
            Some(runtime) => runtime.load_repo_diff_file(request),
            None => {
                self.diff.fail_file(
                    &request,
                    "The transport is not running, so the file was not loaded.",
                );
            }
        }
    }

    /// Open the target picker on one side.
    pub fn open_diff_picker(&mut self, side: DiffSide) {
        self.diff.open_picker(side);
    }

    /// Close the target picker.
    pub fn close_diff_picker(&mut self) {
        self.diff.close_picker();
    }

    /// Move the target picker highlight.
    pub fn move_diff_picker(&mut self, delta: isize) {
        self.diff.move_picker(delta);
    }

    /// Apply the highlighted target and reload the comparison.
    pub fn confirm_diff_picker(&mut self) {
        if self.diff.choose_picker_target().is_some() {
            self.start_diff_summary();
        }
    }

    /// Pick one target from a row click.
    pub fn select_diff_target(&mut self, side: DiffSide, id: favetto_wire::rpc::DiffTargetId) {
        if self.diff.set_target(side, id) {
            self.diff.close_picker();
            self.start_diff_summary();
        }
    }

    /// Swap the two endpoints and reload.
    pub fn swap_diff_targets(&mut self) {
        if self.diff.swap_targets() {
            self.start_diff_summary();
        }
    }

    /// Select one file from the list and load its hunks lazily.
    pub fn select_diff_file(&mut self, path: impl Into<String>) {
        if let Some(request) = self.diff.select_file(path) {
            match &self.runtime {
                Some(runtime) => runtime.load_repo_diff_file(request),
                None => {
                    self.diff.fail_file(
                        &request,
                        "The transport is not running, so the file was not loaded.",
                    );
                }
            }
        }
    }

    /// Move to the previous/next file in the filtered list.
    pub fn move_diff_file(&mut self, delta: isize) {
        if let Some(path) = self.diff.adjacent_file(delta) {
            self.select_diff_file(path);
        }
    }

    /// Focus the file filter (`f`).
    pub fn focus_diff_filter(&mut self) {
        self.diff.activate_filter();
    }

    /// Leave the file filter.
    pub fn blur_diff_filter(&mut self) -> bool {
        let active = self.diff.is_filter_active();
        self.diff.deactivate_filter();
        active
    }

    /// Re-clamp after the shared text element edits the filter.
    pub fn after_diff_filter_edit(&mut self) {
        self.diff.after_filter_edit();
    }

    /// Close the picker, then the filter. Returns whether a layer consumed Esc.
    pub fn close_diff_overlay(&mut self) -> bool {
        if self.diff.is_picker_open() {
            self.diff.close_picker();
            true
        } else {
            self.blur_diff_filter()
        }
    }

    /// Copy the selected file's repo-relative path.
    pub fn copy_diff_path(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.diff.selected_path().map(str::to_string) {
            self.copy_text(path, cx);
        }
    }

    /// Copy the selected file's unified patch.
    pub fn copy_diff_patch(&mut self, cx: &mut Context<Self>) {
        if let Some(patch) = self.diff.patch_text() {
            self.copy_text(patch, cx);
        }
    }

    /// The Ctrl+P quick-launch picker's transient state.
    pub fn quick_tasks(&self) -> &QuickTaskPicker {
        &self.quick_tasks
    }

    pub fn quick_tasks_open(&self) -> bool {
        self.quick_tasks.is_open()
    }

    /// The scoped, filtered quick-launch rows.
    pub fn quick_task_rows(&self) -> Vec<QuickTaskRow> {
        self.quick_tasks
            .rows(self.catalog.entries(), self.active_repo.as_deref())
    }

    /// Open the picker and refresh the catalog while keeping cached entries
    /// usable. The Catalog surface's own query and selection are untouched.
    pub fn open_quick_tasks(&mut self) {
        self.quick_tasks.open();
        self.refresh_catalog();
    }

    pub fn close_quick_tasks(&mut self) {
        self.quick_tasks.close();
    }

    pub fn move_quick_task_selection(&mut self, delta: isize) {
        self.quick_tasks
            .move_selection(delta, self.catalog.entries(), self.active_repo.as_deref());
    }

    /// Highlight a row (a click).
    pub fn select_quick_task(&mut self, index: usize) {
        self.quick_tasks
            .select(index, self.catalog.entries(), self.active_repo.as_deref());
    }

    /// Open the Catalog launch sheet for the highlighted task. The picker is a
    /// global overlay, so confirming navigates to the Catalog surface where
    /// that one `LaunchForm` is painted and submitted.
    pub fn open_highlighted_quick_task(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(name) = self
            .quick_tasks
            .selected_name(self.catalog.entries(), self.active_repo.as_deref())
        else {
            return false;
        };
        self.quick_tasks.close();
        self.navigate(Route::Catalog);
        let opened = self.open_catalog_launch(&name, cx);
        if opened {
            self.select_catalog_entry(&name);
        }
        opened
    }

    /// The current Needs you queue, derived from the latest snapshot.
    ///
    /// Memoized: the result is shared by `Rc`, so the Inbox and the sidebar
    /// badge do not re-group 500 rows on every frame.
    pub fn inbox_rows(&self) -> Rc<InboxRows> {
        let mut derived = self.derived.borrow_mut();
        if derived.revision == self.snapshot_revision {
            if let Some(rows) = &derived.inbox {
                return rows.clone();
            }
        }
        let rows = Rc::new(inbox::build(
            &self.tasks,
            &self.sessions,
            self.active_repo.as_deref(),
            Timestamp::now(),
            &launch::launch_failures(&self.tasks),
            &self.dismissed_launch_failures,
        ));
        derived.revision = self.snapshot_revision;
        derived.inbox = Some(rows.clone());
        rows
    }

    /// First-fetch skeleton / error banner state.
    pub fn snapshot_status(&self) -> &SnapshotStatus {
        &self.snapshot_status
    }

    /// Whether any snapshot has produced rows (the error banner keeps them).
    pub fn has_snapshot_data(&self) -> bool {
        !self.tasks.is_empty() || !self.sessions.is_empty()
    }

    /// Blocked/failed runs waiting for a decision (the Inbox badge).
    pub fn needs_count(&self) -> u32 {
        self.inbox_rows().needs_count()
    }

    /// Every selectable row in the surface's current visual order.
    ///
    /// The default view pins Needs you above the de-duplicated history. A
    /// Needs you lens isolates the queue, while a query or status filter turns
    /// the surface into one flat filtered list.
    pub fn inbox_visible_keys(&self) -> Vec<InboxKey> {
        if self.needs_lens {
            return self
                .inbox_rows()
                .needs
                .iter()
                .map(|row| row.key.clone())
                .collect();
        }
        if !self.tasks_query.value().trim().is_empty() || self.tasks_filter != TaskFilter::All {
            return self
                .task_list()
                .rows
                .iter()
                .map(|row| InboxKey::Task(row.id))
                .collect();
        }
        let needs = self.inbox_rows();
        let history = self.inbox_history();
        needs
            .needs
            .iter()
            .map(|row| row.key.clone())
            .chain(history.iter().map(|row| InboxKey::Task(row.id)))
            .collect()
    }

    /// The highlighted row, falling back to the first visible row so `Enter`
    /// works immediately (the primary action is one keystroke away).
    pub fn selected_inbox_key(&self) -> Option<InboxKey> {
        let keys = self.inbox_visible_keys();
        if let Some(selected) = &self.inbox_selected {
            if keys.contains(selected) {
                return Some(selected.clone());
            }
        }
        keys.into_iter().next()
    }

    fn set_inbox_selection(&mut self, next_index: impl FnOnce(&[InboxKey], usize) -> usize) {
        let keys = self.inbox_visible_keys();
        if keys.is_empty() {
            self.inbox_selected = None;
            return;
        }
        let current = self
            .inbox_selected
            .as_ref()
            .and_then(|key| keys.iter().position(|candidate| candidate == key))
            .unwrap_or(0);
        let next = next_index(&keys, current).min(keys.len() - 1);
        self.inbox_selected = Some(keys[next].clone());
    }

    /// Move the row highlight by one, clamped (lists do not wrap).
    pub fn move_inbox_selection(&mut self, delta: isize) {
        self.set_inbox_selection(|keys, current| {
            let last = keys.len() as isize - 1;
            (current as isize + delta).clamp(0, last) as usize
        });
    }

    /// Home on the merged list.
    pub fn inbox_home(&mut self) {
        self.set_inbox_selection(|_, _| 0);
    }

    /// End on the merged list.
    pub fn inbox_end(&mut self) {
        self.set_inbox_selection(|keys, _| keys.len().saturating_sub(1));
    }

    /// PageUp/PageDown on the merged list.
    pub fn inbox_page(&mut self, direction: isize) {
        self.set_inbox_selection(|keys, current| {
            let last = keys.len() as isize - 1;
            let delta = direction * LIST_PAGE_ROWS as isize;
            (current as isize + delta).clamp(0, last) as usize
        });
    }

    /// Highlight a row without opening it (a click highlights then opens).
    pub fn select_inbox_row(&mut self, key: InboxKey) {
        self.inbox_selected = Some(key);
    }

    /// Open the highlighted row's task detail (step 06 renders its content).
    /// Session-only rows have no task to open.
    pub fn open_inbox_selected(&mut self) -> Option<uuid::Uuid> {
        let task_id = self.selected_inbox_key()?.task_id()?;
        self.deactivate_tasks_search();
        self.open_task(task_id);
        Some(task_id)
    }

    /// The run-history rows for the active filter and query.
    ///
    /// Memoized on the snapshot revision and the query/filter, and shared by
    /// `Rc` so a render never clones the rows.
    pub fn task_list(&self) -> Rc<TaskList> {
        let mut derived = self.derived.borrow_mut();
        if derived.task_revision == self.snapshot_revision
            && derived.task_query == self.tasks_query.value()
            && derived.task_filter == self.tasks_filter
        {
            if let Some(list) = &derived.tasks {
                return list.clone();
            }
        }
        let list = Rc::new(tasks::build(
            &self.tasks,
            &self.sessions,
            self.tasks_query.value(),
            self.tasks_filter,
            self.active_repo.as_deref(),
            Timestamp::now(),
        ));
        // Both caches share the revision/query/filter key below, so rebuilding
        // the list must also drop the de-duplicated history derived from it.
        derived.inbox_history = None;
        derived.task_revision = self.snapshot_revision;
        derived.task_query = self.tasks_query.value().to_string();
        derived.task_filter = self.tasks_filter;
        derived.tasks = Some(list.clone());
        list
    }

    /// The de-duplicated history below the pinned Needs you queue.
    ///
    /// While a query or status filter is active the surface is one flat
    /// filtered list, so every match belongs there. In the default view the
    /// history omits every task already pinned above it, so a run is rendered
    /// exactly once.
    pub fn inbox_history(&self) -> Rc<Vec<TaskRow>> {
        let list = self.task_list();
        let excluded: HashSet<uuid::Uuid> =
            if self.tasks_query.value().trim().is_empty() && self.tasks_filter == TaskFilter::All {
                self.inbox_rows()
                    .needs
                    .iter()
                    .filter_map(|row| row.key.task_id())
                    .collect()
            } else {
                HashSet::new()
            };
        let mut derived = self.derived.borrow_mut();
        if derived.task_revision == self.snapshot_revision
            && derived.task_query == self.tasks_query.value()
            && derived.task_filter == self.tasks_filter
        {
            if let Some(rows) = &derived.inbox_history {
                return rows.clone();
            }
        }
        let rows: Rc<Vec<TaskRow>> = Rc::new(
            list.rows
                .iter()
                .filter(|row| !excluded.contains(&row.id))
                .cloned()
                .collect(),
        );
        derived.task_revision = self.snapshot_revision;
        derived.task_query = self.tasks_query.value().to_string();
        derived.task_filter = self.tasks_filter;
        derived.inbox_history = Some(rows.clone());
        rows
    }

    /// Every launch failure in the latest snapshot that has not been dismissed.
    ///
    /// Memoized with the rest of the snapshot derivations: the Inbox and
    /// Workflows banners must survive a refresh or a reconnect without relying
    /// on a transient event, and must never re-derive 500 rows per frame. A
    /// dismissal clears the cache so the next read filters immediately.
    pub fn launch_failures(&self) -> Rc<Vec<LaunchFailure>> {
        let mut derived = self.derived.borrow_mut();
        if derived.revision == self.snapshot_revision {
            if let Some(failures) = &derived.launch {
                return failures.clone();
            }
        }
        let failures = Rc::new(self.undismissed_launch_failures());
        derived.revision = self.snapshot_revision;
        derived.launch = Some(failures.clone());
        failures
    }

    /// Derive the current launch failures and drop the dismissed ones.
    ///
    /// Unmemoized on purpose: the Inbox and Workflows derivations call it while
    /// their own cache is borrowed, and the snapshot is small enough that one
    /// additional pass per read is cheaper than a second cache key.
    fn undismissed_launch_failures(&self) -> Vec<LaunchFailure> {
        launch::undismissed(
            &launch::launch_failures(&self.tasks),
            &self.dismissed_launch_failures,
        )
    }

    /// Acknowledge every launch failure currently shown on the Inbox banner.
    ///
    /// Process-local only: no RPC and no mutation of the run. The run's own
    /// detail and result popup keep showing its failure. Returns whether
    /// anything was dismissed so the caller can avoid a pointless re-render.
    pub fn dismiss_launch_failures(&mut self, failures: &[LaunchFailure]) -> bool {
        let mut changed = false;
        for failure in failures {
            changed |= self.dismissed_launch_failures.insert(failure.key());
        }
        if changed {
            let mut derived = self.derived.borrow_mut();
            derived.launch = None;
            derived.inbox = None;
            derived.inbox_history = None;
        }
        changed
    }

    /// Note that the task/session snapshot changed so the next read rebuilds
    /// the memoized derivations.
    fn touch_snapshot(&mut self) {
        self.snapshot_revision = self.snapshot_revision.wrapping_add(1);
    }

    /// The active Inbox status segment.
    pub fn tasks_filter(&self) -> TaskFilter {
        self.tasks_filter
    }

    /// Select a segment (a click or a `[`/`]` step).
    pub fn set_tasks_filter(&mut self, filter: TaskFilter) {
        self.needs_lens = false;
        self.tasks_filter = filter;
    }

    /// Step through the segmented control, wrapping at both ends.
    pub fn cycle_tasks_filter(&mut self, delta: isize) {
        self.needs_lens = false;
        self.tasks_filter = self.tasks_filter.cycle(delta);
    }

    /// Whether the toolbar isolates the Needs you queue.
    pub fn needs_lens(&self) -> bool {
        self.needs_lens
    }

    /// Show or hide the Needs you lens. Turning it on leaves search/filter mode
    /// so the queue is not silently intersected with an invisible query.
    pub fn set_needs_lens(&mut self, active: bool) {
        self.needs_lens = active;
        if active {
            self.tasks_search_active = false;
            self.tasks_filter = TaskFilter::All;
            self.set_tasks_query(String::new());
        }
        self.inbox_selected = None;
    }

    /// Toggle the Needs you lens (the toolbar control).
    pub fn toggle_needs_lens(&mut self) {
        self.set_needs_lens(!self.needs_lens);
    }

    /// Escape closes the lens before it falls through to the search field.
    pub fn close_needs_lens(&mut self) -> bool {
        if self.needs_lens {
            self.needs_lens = false;
            true
        } else {
            false
        }
    }

    /// The current fuzzy query.
    pub fn tasks_query(&self) -> &str {
        self.tasks_query.value()
    }

    pub fn tasks_query_input(&self) -> &TextInput {
        &self.tasks_query
    }

    pub fn tasks_query_input_mut(&mut self) -> &mut TextInput {
        &mut self.tasks_query
    }

    /// The focus handle the shell holds while a non-modal text field is active.
    pub fn set_shell_focus(&mut self, focus: FocusHandle) {
        self.shell_focus = Some(focus);
    }

    pub fn shell_focus(&self) -> Option<FocusHandle> {
        self.shell_focus.clone()
    }

    /// Which buffer owns the keyboard/caret right now. The order matches the
    /// old `on_key_down` routing: modals first, the follow-up composer before
    /// route search, then the surface's own field.
    pub fn active_text_target(&self) -> Option<TextTarget> {
        if self.quick_tasks.is_open() {
            return Some(TextTarget::QuickTaskPicker);
        }
        if self.repo_picker.is_open() {
            return Some(TextTarget::RepoPicker);
        }
        if let Some(detail) = &self.detail {
            if let Some(form) = &detail.elicitation {
                if form.text_input().is_some() {
                    return Some(TextTarget::Elicitation(form.current));
                }
            }
        }
        if self.detail_prompt_active() {
            return Some(TextTarget::DetailPrompt);
        }
        if self.file_viewer_open() {
            // The read-only viewer owns the keyboard; no hidden route field
            // (search, filter, diff filter) may receive typing or paste.
            return None;
        }
        let route_target = match self.active_route {
            Route::Inbox => {
                if self.tasks_search_active && self.task_confirm.is_none() {
                    Some(TextTarget::TasksSearch)
                } else {
                    None
                }
            }
            Route::Changes => {
                if self.diff.is_picker_open() {
                    Some(TextTarget::DiffTargetFilter)
                } else if self.diff.is_filter_active() {
                    Some(TextTarget::DiffFileFilter)
                } else {
                    None
                }
            }
            Route::Catalog => {
                if let Some(form) = self.catalog.launch() {
                    return form.focused_text_target();
                }
                if let Some(form) = self.catalog.oneshot() {
                    return (form.focused == OneShotFocus::Cwd)
                        .then_some(TextTarget::CatalogOneShotCwd);
                }
                self.catalog
                    .is_search_active()
                    .then_some(TextTarget::CatalogSearch)
            }
            Route::Schedules => self
                .schedules
                .editor()
                .filter(|editor| editor.focus == ScheduleField::Cron)
                .map(|_| TextTarget::ScheduleCron),
            Route::Settings => match self.settings.focus() {
                Some(SettingsFocus::Endpoint) => Some(TextTarget::SettingsEndpoint),
                Some(SettingsFocus::Token) => Some(TextTarget::SettingsToken),
                Some(SettingsFocus::EditorFontFamily) => Some(TextTarget::SettingsEditorFontFamily),
                Some(SettingsFocus::EditorFontSize) => Some(TextTarget::SettingsEditorFontSize),
                Some(SettingsFocus::TerminalFontFamily) => {
                    Some(TextTarget::SettingsTerminalFontFamily)
                }
                Some(SettingsFocus::TerminalFontSize) => Some(TextTarget::SettingsTerminalFontSize),
                Some(SettingsFocus::TerminalShell) => Some(TextTarget::SettingsTerminalShell),
                Some(SettingsFocus::TerminalShellArgs) => {
                    Some(TextTarget::SettingsTerminalShellArgs)
                }
                Some(SettingsFocus::DaemonControl(index)) => self
                    .daemon_config()
                    .form()
                    .and_then(|form| form.text_input(index))
                    .map(|_| TextTarget::SettingsDaemonControl(index)),
                Some(SettingsFocus::DaemonRaw) => Some(TextTarget::SettingsDaemonRaw),
                _ => None,
            },
            Route::Agent => (self.standalone.session_menu.is_open()
                && self.standalone.session_menu.is_search_active())
            .then_some(TextTarget::AgentSessionSearch),
            Route::Workflows => None,
        };
        if route_target.is_some() {
            route_target
        } else if self.files_filter_active && self.files_panel_open {
            Some(TextTarget::FilesFilter)
        } else {
            None
        }
    }

    /// Whether the target accepts `Shift+Enter` newlines and `Up`/`Down`
    /// movement between lines.
    pub fn text_target_is_multiline(&self, target: TextTarget) -> bool {
        match target {
            TextTarget::SettingsDaemonRaw => true,
            TextTarget::DetailPrompt => true,
            TextTarget::CatalogLaunchVar(index) => self
                .catalog
                .launch()
                .and_then(|form| form.fields.get(index))
                .is_some_and(|field| field.var.multiline),
            _ => false,
        }
    }

    pub fn text_input(&self, target: TextTarget) -> Option<&TextInput> {
        match target {
            TextTarget::Palette => None,
            TextTarget::RepoPicker => Some(self.repo_picker.input()),
            TextTarget::QuickTaskPicker => Some(self.quick_tasks.input()),
            TextTarget::FilesFilter => Some(&self.files_filter),
            TextTarget::TasksSearch => Some(&self.tasks_query),
            TextTarget::AgentSessionSearch => Some(self.standalone.session_menu.search_input()),
            TextTarget::CatalogSearch => Some(self.catalog.search_input()),
            TextTarget::CatalogLaunchVar(_) | TextTarget::CatalogLaunchModel => {
                self.catalog.launch_text_input(target)
            }
            TextTarget::CatalogOneShotCwd => self.catalog.oneshot_cwd_input(),
            TextTarget::DiffFileFilter => Some(self.diff.file_filter()),
            TextTarget::DiffTargetFilter => Some(self.diff.picker_filter()),
            TextTarget::ScheduleCron => self
                .schedules
                .editor()
                .and_then(|editor| editor.text_input()),
            TextTarget::SettingsEndpoint => self.settings.text_input(true),
            TextTarget::SettingsToken => self.settings.text_input(false),
            TextTarget::SettingsEditorFontFamily => {
                Some(self.settings.editor_text_input(EditorField::FontFamily))
            }
            TextTarget::SettingsEditorFontSize => {
                Some(self.settings.editor_text_input(EditorField::FontSize))
            }
            TextTarget::SettingsTerminalFontFamily => {
                Some(self.settings.terminal_text_input(TerminalField::FontFamily))
            }
            TextTarget::SettingsTerminalFontSize => {
                Some(self.settings.terminal_text_input(TerminalField::FontSize))
            }
            TextTarget::SettingsTerminalShell => {
                Some(self.settings.terminal_text_input(TerminalField::Shell))
            }
            TextTarget::SettingsTerminalShellArgs => {
                Some(self.settings.terminal_text_input(TerminalField::Args))
            }
            TextTarget::SettingsDaemonRaw => Some(self.daemon_config.draft()),
            TextTarget::SettingsDaemonControl(index) => self
                .daemon_config
                .form()
                .and_then(|form| form.text_input(index)),
            TextTarget::DetailPrompt => self
                .active_conversation()
                .map(|conversation| &conversation.prompt),
            TextTarget::Elicitation(index) => self
                .detail
                .as_ref()
                .and_then(|detail| detail.elicitation.as_ref())
                .and_then(|form| form.text_input_at(index)),
        }
    }

    pub fn text_input_mut(&mut self, target: TextTarget) -> Option<&mut TextInput> {
        match target {
            TextTarget::Palette => None,
            TextTarget::RepoPicker => Some(self.repo_picker.input_mut()),
            TextTarget::QuickTaskPicker => Some(self.quick_tasks.input_mut()),
            TextTarget::FilesFilter => Some(&mut self.files_filter),
            TextTarget::TasksSearch => Some(&mut self.tasks_query),
            TextTarget::AgentSessionSearch => Some(self.standalone.session_menu.search_input_mut()),
            TextTarget::CatalogSearch => Some(self.catalog.search_input_mut()),
            TextTarget::CatalogLaunchVar(_) | TextTarget::CatalogLaunchModel => {
                self.catalog.launch_text_input_mut(target)
            }
            TextTarget::CatalogOneShotCwd => self.catalog.oneshot_cwd_input_mut(),
            TextTarget::DiffFileFilter => Some(self.diff.file_filter_mut()),
            TextTarget::DiffTargetFilter => Some(self.diff.picker_filter_mut()),
            TextTarget::ScheduleCron => self
                .schedules
                .editor_mut()
                .and_then(|editor| editor.text_input_mut()),
            TextTarget::SettingsEndpoint => self.settings.text_input_mut(true),
            TextTarget::SettingsToken => self.settings.text_input_mut(false),
            TextTarget::SettingsEditorFontFamily => {
                Some(self.settings.editor_text_input_mut(EditorField::FontFamily))
            }
            TextTarget::SettingsEditorFontSize => {
                Some(self.settings.editor_text_input_mut(EditorField::FontSize))
            }
            TextTarget::SettingsTerminalFontFamily => Some(
                self.settings
                    .terminal_text_input_mut(TerminalField::FontFamily),
            ),
            TextTarget::SettingsTerminalFontSize => Some(
                self.settings
                    .terminal_text_input_mut(TerminalField::FontSize),
            ),
            TextTarget::SettingsTerminalShell => {
                Some(self.settings.terminal_text_input_mut(TerminalField::Shell))
            }
            TextTarget::SettingsTerminalShellArgs => {
                Some(self.settings.terminal_text_input_mut(TerminalField::Args))
            }
            TextTarget::SettingsDaemonRaw => Some(self.daemon_config.draft_mut()),
            TextTarget::SettingsDaemonControl(index) => self
                .daemon_config
                .form_mut()
                .and_then(|form| form.text_input_mut(index)),
            TextTarget::DetailPrompt => self
                .active_conversation_mut()
                .map(|conversation| &mut conversation.prompt),
            TextTarget::Elicitation(index) => self
                .detail
                .as_mut()
                .and_then(|detail| detail.elicitation.as_mut())
                .and_then(|form| form.text_input_at_mut(index)),
        }
    }

    /// Move the logical focus to the clicked target (before placing the caret).
    pub fn focus_text_target(&mut self, target: TextTarget) {
        // A real text field owns the clipboard shortcuts once it is focused.
        self.clear_read_only_selection();
        match target {
            TextTarget::Palette | TextTarget::RepoPicker | TextTarget::QuickTaskPicker => {}
            TextTarget::FilesFilter => self.activate_files_filter(),
            TextTarget::TasksSearch => self.activate_tasks_search(),
            TextTarget::AgentSessionSearch => self.focus_agent_session_search(),
            TextTarget::CatalogSearch => self.activate_catalog_search(),
            TextTarget::CatalogLaunchVar(index) => self.focus_catalog_field(index),
            TextTarget::CatalogLaunchModel => self.focus_catalog_model(),
            TextTarget::CatalogOneShotCwd => {
                self.catalog.set_oneshot_focus(OneShotFocus::Cwd);
            }
            TextTarget::DiffFileFilter => self.diff.activate_filter(),
            TextTarget::DiffTargetFilter => {}
            TextTarget::ScheduleCron => self.focus_schedule_field(ScheduleField::Cron),
            TextTarget::SettingsEndpoint => {
                self.settings.set_focus(Some(SettingsFocus::Endpoint));
            }
            TextTarget::SettingsToken => {
                self.settings.set_focus(Some(SettingsFocus::Token));
            }
            TextTarget::SettingsEditorFontFamily => {
                self.settings
                    .set_focus(Some(SettingsFocus::EditorFontFamily));
            }
            TextTarget::SettingsEditorFontSize => {
                self.settings.set_focus(Some(SettingsFocus::EditorFontSize));
            }
            TextTarget::SettingsTerminalFontFamily => {
                self.settings
                    .set_focus(Some(SettingsFocus::TerminalFontFamily));
            }
            TextTarget::SettingsTerminalFontSize => {
                self.settings
                    .set_focus(Some(SettingsFocus::TerminalFontSize));
            }
            TextTarget::SettingsTerminalShell => {
                self.settings.set_focus(Some(SettingsFocus::TerminalShell));
            }
            TextTarget::SettingsTerminalShellArgs => {
                self.settings
                    .set_focus(Some(SettingsFocus::TerminalShellArgs));
            }
            TextTarget::SettingsDaemonRaw => {
                self.settings.set_focus(Some(SettingsFocus::DaemonRaw));
            }
            TextTarget::SettingsDaemonControl(index) => {
                self.settings
                    .set_focus(Some(SettingsFocus::DaemonControl(index)));
            }
            TextTarget::DetailPrompt => self.focus_detail_prompt(),
            TextTarget::Elicitation(index) => {
                if let Some(form) = self
                    .detail
                    .as_mut()
                    .and_then(|detail| detail.elicitation.as_mut())
                {
                    form.set_current(index);
                }
            }
        }
    }

    /// Side effects that depend on a value: filtering, validation, stale error
    /// clearing and the slash-command selection.
    pub fn after_text_edit(&mut self, target: TextTarget) {
        self.clear_read_only_selection();
        match target {
            TextTarget::Palette | TextTarget::RepoPicker => {
                self.repo_picker.after_edit(&self.repos);
            }
            TextTarget::QuickTaskPicker => {
                self.quick_tasks
                    .after_edit(self.catalog.entries(), self.active_repo.as_deref());
            }
            TextTarget::FilesFilter => {
                let query = self.files_filter.value().to_string();
                self.repo_files.set_query(query);
            }
            TextTarget::TasksSearch => self.inbox_selected = None,
            TextTarget::AgentSessionSearch => {
                let rows = self.agent_session_rows();
                self.standalone.session_menu.after_search_edit(&rows);
            }
            TextTarget::CatalogSearch => {
                if let Some(name) = self.catalog.after_search_edit() {
                    self.load_catalog_preview(&name);
                }
            }
            TextTarget::CatalogLaunchVar(_) | TextTarget::CatalogLaunchModel => {
                if let Some(form) = self.catalog.launch_mut() {
                    form.after_text_edit();
                }
            }
            TextTarget::CatalogOneShotCwd => {
                if let Some(form) = self.catalog.oneshot_mut() {
                    form.focused = OneShotFocus::Cwd;
                    form.server_error = None;
                }
            }
            TextTarget::DiffFileFilter => self.diff.after_filter_edit(),
            TextTarget::DiffTargetFilter => self.diff.after_picker_edit(),
            TextTarget::ScheduleCron => {
                if let Some(editor) = self.schedules.editor_mut() {
                    editor.after_edit();
                }
            }
            TextTarget::SettingsEndpoint | TextTarget::SettingsToken => {
                self.settings.after_edit();
            }
            TextTarget::SettingsEditorFontFamily | TextTarget::SettingsEditorFontSize => {
                self.settings.after_editor_edit()
            }
            TextTarget::SettingsTerminalFontFamily
            | TextTarget::SettingsTerminalFontSize
            | TextTarget::SettingsTerminalShell
            | TextTarget::SettingsTerminalShellArgs => self.settings.after_terminal_edit(),
            TextTarget::SettingsDaemonRaw => self.daemon_config.after_edit(),
            TextTarget::SettingsDaemonControl(index) => {
                self.daemon_config.after_control_edit(index)
            }
            TextTarget::DetailPrompt => {
                let enabled = self.detail_prompt_enabled();
                let focused = self
                    .active_conversation()
                    .is_some_and(|conversation| conversation.prompt_focused);
                let mut load_context = false;
                if let Some(conversation) = self.active_conversation_mut() {
                    if enabled && focused {
                        conversation.sync_picker();
                        load_context = conversation.picker.is_open();
                    } else {
                        conversation.close_picker();
                    }
                }
                if load_context {
                    self.ensure_detail_context();
                }
            }
            TextTarget::Elicitation(_) => {
                if let Some(form) = self
                    .detail
                    .as_mut()
                    .and_then(|detail| detail.elicitation.as_mut())
                {
                    form.after_edit();
                }
            }
        }
    }

    /// True while typed characters go to the search field.
    pub fn is_tasks_search_active(&self) -> bool {
        self.tasks_search_active
    }

    /// `/` focuses the search field (the root keeps keyboard focus, so the
    /// list shortcuts stay live; the flag only routes typed characters).
    pub fn activate_tasks_search(&mut self) {
        self.needs_lens = false;
        self.tasks_search_active = true;
    }

    /// Leave search mode without clearing the query, so the filter and the
    /// typed text survive a row click (Working Memory).
    pub fn deactivate_tasks_search(&mut self) {
        self.tasks_search_active = false;
    }

    /// Clear the query and leave search mode. Returns whether anything changed,
    /// so `Esc` only falls through to closing the detail when the field is
    /// already empty.
    pub fn clear_tasks_search(&mut self) -> bool {
        let changed = self.tasks_search_active || !self.tasks_query.is_empty();
        self.tasks_search_active = false;
        self.set_tasks_query(String::new());
        changed
    }

    /// The filtered-empty state's "clear search and filters" action.
    pub fn reset_tasks_filters(&mut self) {
        self.tasks_search_active = false;
        self.needs_lens = false;
        self.tasks_filter = TaskFilter::All;
        self.set_tasks_query(String::new());
    }

    fn set_tasks_query(&mut self, query: String) {
        self.tasks_query.set_value(query);
        self.inbox_selected = None;
    }

    /// Open the cancel/retry/delete confirmation for the highlighted row.
    /// Actions that cannot apply are explained instead of silently doing
    /// nothing.
    pub fn request_task_action(&mut self, action: TaskCommand, cx: &mut Context<Self>) {
        let Some(task_id) = self.selected_inbox_key().and_then(|key| key.task_id()) else {
            self.show_toast(ToastKind::Info, "Select a run first.".to_string(), cx);
            return;
        };
        let Some(task) = self.tasks.iter().find(|task| task.id == task_id) else {
            return;
        };
        let name = inbox::task_display_name(&task.name).to_string();
        if !action.can_apply(task.status) {
            let message = match action {
                TaskCommand::Cancel => {
                    format!("'{name}' has already finished. Press r to retry it.")
                }
                TaskCommand::Retry => {
                    format!("'{name}' is still active. Cancel it before retrying.")
                }
                TaskCommand::Delete => {
                    format!("'{name}' is still active. Only finished runs can be deleted.")
                }
            };
            self.show_toast(ToastKind::Info, message, cx);
            return;
        }
        self.task_confirm = Some(TaskConfirm {
            action,
            task_id,
            task_name: name,
        });
    }

    /// The confirmation dialog state, when one is open.
    pub fn task_confirm(&self) -> Option<&TaskConfirm> {
        self.task_confirm.as_ref()
    }

    /// Dismiss the confirmation (Esc / the secondary button).
    pub fn cancel_task_confirm(&mut self) {
        self.task_confirm = None;
    }

    /// Confirm the pending action: apply it locally at once (Doherty
    /// Threshold), send the RPC, and let [`ClientState::apply`] reconcile or
    /// roll back when the result lands.
    pub fn accept_task_confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(confirm) = self.task_confirm.take() else {
            return false;
        };
        let Some(previous) = self
            .tasks
            .iter()
            .find(|task| task.id == confirm.task_id)
            .cloned()
        else {
            self.show_toast(
                ToastKind::Error,
                "That run is no longer in the list.".to_string(),
                cx,
            );
            return true;
        };

        let Some(action) = confirm.action.action() else {
            return self.accept_delete_confirm(confirm, cx);
        };

        let mut optimistic = previous.clone();
        match action {
            TaskAction::Cancel => {
                optimistic.status = TaskStatus::Cancelled;
                optimistic.finished_at = Some(Timestamp::now());
            }
            TaskAction::Retry => {
                optimistic.status = TaskStatus::Pending;
                optimistic.started_at = None;
                optimistic.finished_at = None;
                optimistic.error = None;
                optimistic.failure = None;
            }
        }
        let optimistic_snapshot = optimistic.clone();
        self.upsert_task(optimistic);
        if let Some(detail) = self.detail.as_mut() {
            if detail.task_id == optimistic_snapshot.id {
                detail.task = Some(optimistic_snapshot.clone());
                detail.task_loading = false;
                detail.task_error = None;
                if action == TaskAction::Retry {
                    // A retry starts a new attempt: the prior feed and attempt
                    // rows belong to the old run, so clear them until the
                    // reconciling reload lands.
                    detail.events.clear();
                    detail.events_cursor = 0;
                    detail.events_loaded = false;
                    detail.events_ignored = 0;
                    detail.events_revision = detail.events_revision.wrapping_add(1);
                    detail.new_events = 0;
                    detail.runs.clear();
                    detail.runs_loaded = false;
                    detail.answered_request = None;
                    detail.reply_pending = None;
                }
            }
        }

        if let Some(runtime) = &self.runtime {
            runtime.task_action(action, previous, optimistic_snapshot);
        } else {
            self.rollback_task(&previous, &optimistic_snapshot);
            if let Some(detail) = self.detail.as_mut() {
                if detail.task_id == previous.id {
                    detail.task = Some(previous);
                }
            }
            self.show_toast(
                ToastKind::Error,
                "The transport is not running. The change was rolled back.".to_string(),
                cx,
            );
        }
        true
    }

    /// Confirm a delete: remove the row and its detail immediately, then send
    /// `tasks.delete`. The snapshot stays in `deleted_task` so
    /// [`Update::TaskDeleteFinished`] can restore it on failure.
    fn accept_delete_confirm(&mut self, confirm: TaskConfirm, cx: &mut Context<Self>) -> bool {
        let Some(snapshot) = self.remove_task_for_delete(confirm.task_id) else {
            self.show_toast(
                ToastKind::Error,
                "That run is no longer in the list.".to_string(),
                cx,
            );
            return true;
        };
        self.deleted_task = Some(snapshot);

        if let Some(runtime) = &self.runtime {
            runtime.delete_task(confirm.task_id);
        } else if let Some(snapshot) = self.deleted_task.take() {
            self.restore_deleted_task(snapshot);
            self.show_toast(
                ToastKind::Error,
                "The transport is not running. The run was restored.".to_string(),
                cx,
            );
        }
        true
    }

    /// Remove one task row (and its open detail) without an RPC. Returns the
    /// snapshot needed for a rollback, or `None` when the row is already gone
    /// (a `task.deleted` push then still closes a matching stale detail).
    fn remove_task_for_delete(&mut self, task_id: uuid::Uuid) -> Option<DeletedTaskSnapshot> {
        let position = self.tasks.iter().position(|task| task.id == task_id);

        let detail_open = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.task_id == task_id && self.selected_task == Some(task_id));
        let detail = self
            .detail
            .as_ref()
            .filter(|detail| detail.task_id == task_id)
            .cloned();
        if detail.is_some() {
            self.detail = None;
            self.selected_task = None;
            self.detail_open = false;
        }

        let Some(index) = position else {
            self.touch_snapshot();
            return None;
        };
        let task = self.tasks.remove(index);

        // Clearing the highlight lets the merged list fall back to its first
        // visible row rather than a stale identity.
        if self.inbox_selected == Some(InboxKey::Task(task_id)) {
            self.inbox_selected = None;
        }
        self.touch_snapshot();

        Some(DeletedTaskSnapshot {
            task,
            index,
            detail,
            detail_open,
        })
    }

    /// Undo an optimistic delete after the RPC failed. A newer push or refresh
    /// that already restored the row wins, so this never duplicates it.
    fn restore_deleted_task(&mut self, snapshot: DeletedTaskSnapshot) {
        if !self.tasks.iter().any(|task| task.id == snapshot.task.id) {
            let index = snapshot.index.min(self.tasks.len());
            self.tasks.insert(index, snapshot.task);
        }
        if let Some(detail) = snapshot.detail {
            if self.detail.is_none() {
                self.selected_task = Some(detail.task_id);
                self.detail_open = snapshot.detail_open;
                self.detail = Some(detail);
            }
        }
        self.touch_snapshot();
    }

    /// The current toast, if one is visible.
    pub fn toast(&self) -> Option<&Toast> {
        self.toast.as_ref()
    }

    /// Dismiss the toast early (the × button).
    pub fn dismiss_toast(&mut self) {
        self.toast = None;
    }

    /// Show a message and schedule its self-dismissal. A newer toast cancels
    /// the older timer by id.
    fn show_toast(&mut self, kind: ToastKind, message: String, cx: &mut Context<Self>) {
        self.toast_id = self.toast_id.wrapping_add(1);
        let id = self.toast_id;
        self.toast = Some(Toast { kind, message, id });
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(TOAST_LINGER).await;
            let _ = weak.update(cx, |this: &mut Self, cx| {
                if this.toast.as_ref().is_some_and(|toast| toast.id == id) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Undo the optimistic write, but never overwrite a newer push: the row is
    /// restored only while it is still exactly the local snapshot.
    fn rollback_task(&mut self, previous: &Task, optimistic: &Task) {
        if let Some(current) = self.tasks.iter_mut().find(|task| task.id == previous.id) {
            if current == optimistic {
                *current = previous.clone();
                self.touch_snapshot();
            }
        }
    }

    /// Select and push the detail page for a specific task (a history row click).
    ///
    /// Opening the same run again refreshes it without discarding the feed; a
    /// different run starts a fresh detail so stale output can never appear
    /// under another task's header.
    pub fn open_task(&mut self, task_id: uuid::Uuid) {
        let same = self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.task_id == task_id);
        if same {
            if let Some(detail) = &mut self.detail {
                detail.reload();
            }
        } else {
            self.detail = Some(TaskDetail::new(task_id));
        }
        self.selected_task = Some(task_id);
        self.detail_open = true;
        self.load_detail(task_id);
        self.start_session_restore(task_id);
    }

    /// Resolve and restore the agent conversation associated with one task.
    ///
    /// Runs once per open or attempt: a single indexed `tasks.session` read
    /// followed by at most one `agents.load`. It never starts a session, sends a
    /// prompt, or changes the task row.
    fn start_session_restore(&mut self, task_id: uuid::Uuid) {
        let request_id = self
            .detail
            .as_mut()
            .filter(|detail| detail.task_id == task_id)
            .map(TaskDetail::begin_restore);
        let Some(request_id) = request_id else {
            return;
        };
        match &self.runtime {
            Some(runtime) => runtime.load_task_session(task_id, request_id),
            None => {
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id && detail.restore_request == request_id {
                        detail.fail_restore("the transport is not running".to_string());
                    }
                }
            }
        }
    }

    /// Fetch every part of one task's detail (initial open, terminal transition
    /// and post-action reconciliation).
    fn load_detail(&mut self, task_id: uuid::Uuid) {
        if let Some(detail) = self.detail.as_mut() {
            if detail.task_id == task_id {
                // Keep loaded rows visible; this only marks the reads in
                // flight and clears the previous errors.
                detail.reload();
            }
        }
        match &self.runtime {
            Some(runtime) => runtime.load_task_detail(task_id),
            None => {
                if let Some(detail) = self.detail.as_mut() {
                    if detail.task_id == task_id {
                        let message = "the transport is not running".to_string();
                        detail.fail_task(message.clone());
                        detail.fail_events(message.clone());
                        detail.fail_runs(message);
                    }
                }
            }
        }
    }

    /// The open detail, when a run is selected.
    pub fn detail(&self) -> Option<&TaskDetail> {
        self.detail.as_ref()
    }

    /// The active detail tab.
    pub fn detail_tab(&self) -> DetailTab {
        self.detail
            .as_ref()
            .map(|detail| detail.tab)
            .unwrap_or_default()
    }

    /// Switch tabs. Selecting the output tab while following consumes the
    /// unseen event count.
    pub fn set_detail_tab(&mut self, tab: DetailTab) {
        if let Some(detail) = self.detail.as_mut() {
            detail.tab = tab;
            if tab == DetailTab::Output && detail.follow {
                detail.new_events = 0;
            }
        }
    }

    /// Whether the conversation viewport follows new content.
    pub fn detail_follow(&self) -> bool {
        self.active_conversation()
            .map(|conversation| conversation.follow)
            .unwrap_or(true)
    }

    /// Pause or resume tailing. Resuming clears the unseen counter.
    pub fn set_detail_follow(&mut self, follow: bool) {
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.follow = follow;
            if follow {
                conversation.new_events = 0;
            }
        }
    }

    /// Events that arrived while the conversation was pinned off the tail.
    pub fn detail_new_events(&self) -> u64 {
        self.active_conversation()
            .map(|conversation| conversation.new_events)
            .unwrap_or(0)
    }

    /// The prompt the permission banner should render, when one is open.
    pub fn detail_pending_request(&self) -> Option<PendingRequest> {
        self.active_conversation()?.pending_request(&self.sessions)
    }

    /// The pending ACP form, if the open conversation has one.
    pub fn detail_pending_elicitation(&self) -> Option<PendingElicitation> {
        self.active_conversation()?
            .pending_elicitation(&self.sessions)
    }

    /// The editable form state for the open elicitation.
    pub fn detail_elicitation(&self) -> Option<&crate::elicitation::ElicitationFormState> {
        self.active_conversation()?.elicitation.as_ref()
    }

    /// Mutable access for the modal's keyboard actions.
    pub fn detail_elicitation_mut(
        &mut self,
    ) -> Option<&mut crate::elicitation::ElicitationFormState> {
        self.active_conversation_mut()?.elicitation.as_mut()
    }

    /// Move focus to the next form field.
    pub fn elicitation_next(&mut self) {
        if let Some(form) = self.detail_elicitation_mut() {
            form.move_next();
        }
    }

    /// Move focus to the previous form field.
    pub fn elicitation_prev(&mut self) {
        if let Some(form) = self.detail_elicitation_mut() {
            form.move_prev();
        }
    }

    /// Adjust an enum or boolean control.
    pub fn elicitation_adjust(&mut self, backwards: bool) {
        if let Some(form) = self.detail_elicitation_mut() {
            form.toggle_or_cycle(backwards);
        }
    }

    /// Toggle a boolean or cycle an enum.
    pub fn elicitation_toggle(&mut self) {
        if let Some(form) = self.detail_elicitation_mut() {
            form.toggle_or_cycle(false);
        }
    }

    /// Validate into review, or submit the reviewed form.
    pub fn elicitation_confirm(&mut self, cx: &mut Context<Self>) {
        let reply = {
            let Some(form) = self.detail_elicitation_mut() else {
                return;
            };
            if form.stage == crate::elicitation::ElicitationStage::Review {
                form.accept_reply()
                    .ok()
                    .map(|reply| (form.session_id.clone(), form.request.id.clone(), reply))
            } else {
                form.review();
                None
            }
        };
        if let Some((session_id, request_id, reply)) = reply {
            self.reply_to_elicitation(session_id, request_id, reply, cx);
        }
    }

    /// Decline the form without accepting any values.
    pub fn elicitation_decline(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.detail_elicitation_mut() else {
            return;
        };
        let session_id = form.session_id.clone();
        let request_id = form.request.id.clone();
        let reply = form.decline();
        self.reply_to_elicitation(session_id, request_id, reply, cx);
    }

    /// Cancel the form without accepting any values.
    pub fn elicitation_cancel(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.detail_elicitation_mut() else {
            return;
        };
        let session_id = form.session_id.clone();
        let request_id = form.request.id.clone();
        let reply = form.cancel();
        self.reply_to_elicitation(session_id, request_id, reply, cx);
    }

    /// Return from review to editing.
    pub fn elicitation_edit(&mut self) {
        if let Some(form) = self.detail_elicitation_mut() {
            form.stage = crate::elicitation::ElicitationStage::Editing;
        }
    }

    /// Send one explicit accept/decline/cancel form reply. Duplicate clicks and
    /// key presses are ignored while the first reply is in flight.
    pub fn reply_to_elicitation(
        &mut self,
        session_id: String,
        request_id: String,
        reply: ElicitationReply,
        cx: &mut Context<Self>,
    ) {
        let already_pending = self
            .active_conversation()
            .is_some_and(|conversation| conversation.elicitation_pending.is_some());
        if already_pending {
            return;
        }
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.elicitation_pending = Some(request_id.clone());
        }
        match &self.runtime {
            Some(runtime) => runtime.reply_elicitation(session_id, request_id, reply),
            None => {
                if let Some(conversation) = self.active_conversation_mut() {
                    conversation.elicitation_pending = None;
                }
                self.show_toast(
                    ToastKind::Error,
                    "The transport is not running, so the form was not sent.".to_string(),
                    cx,
                );
            }
        }
    }

    /// The agent that owns the selected run, from the live session or the most
    /// recent attempt (the task row itself carries no agent).
    pub fn detail_agent(&self) -> Option<String> {
        let task_id = self.selected_task?;
        let task_id = task_id.to_string();
        self.sessions
            .iter()
            .find(|session| session.task_id.as_deref() == Some(task_id.as_str()))
            .map(|session| session.agent.clone())
            .or_else(|| {
                self.detail
                    .as_ref()
                    .and_then(|detail| detail.runs.iter().rev().find_map(|run| run.agent.clone()))
            })
    }

    /// Token/cost usage for the selected run: the live session wins while it is
    /// running, otherwise the most recent attempt that reported usage.
    pub fn detail_usage(&self) -> Option<AgentUsage> {
        let task_id = self.selected_task?;
        let task_id = task_id.to_string();
        let live = self
            .sessions
            .iter()
            .find(|session| session.task_id.as_deref() == Some(task_id.as_str()))
            .and_then(|session| session.usage.clone())
            .filter(|usage| !usage.is_empty());
        live.or_else(|| {
            self.detail
                .as_ref()
                .and_then(|detail| detail.runs.iter().rev().find_map(|run| run.usage.clone()))
        })
    }

    /// The live activity for the selected run's agent, from the roster or the
    /// locally applied push. `None` once the run is terminal or idle.
    pub fn detail_agent_activity(&self) -> Option<AgentActivity> {
        if self.active_route == Route::Agent {
            return self
                .standalone
                .conversation
                .activity
                .clone()
                .filter(|activity| {
                    !matches!(activity, AgentActivity::Idle | AgentActivity::Exited { .. })
                });
        }
        let task_id = self.selected_task?;
        let task_id = task_id.to_string();
        let from_session = self
            .sessions
            .iter()
            .find(|session| session.task_id.as_deref() == Some(task_id.as_str()))
            .and_then(|session| session.activity.clone());
        from_session
            .or_else(|| {
                self.detail
                    .as_ref()
                    .and_then(|detail| detail.conversation.activity.clone())
            })
            .filter(|activity| {
                !matches!(activity, AgentActivity::Idle | AgentActivity::Exited { .. })
            })
    }

    /// The agent's own session id, from whichever source has it.
    pub fn detail_session_id(&self) -> Option<String> {
        let detail = self.detail.as_ref()?;
        detail
            .task
            .as_ref()
            .and_then(|task| task.session_id.clone())
            .or_else(|| {
                detail
                    .runs
                    .iter()
                    .rev()
                    .find_map(|run| run.session_id.clone())
            })
            .or_else(|| detail.events_session.clone())
            .or_else(|| {
                let task_id = detail.task_id.to_string();
                self.sessions
                    .iter()
                    .find(|session| session.task_id.as_deref() == Some(task_id.as_str()))
                    .and_then(|session| session.session_id.clone())
            })
            .or_else(|| {
                self.selected_task()
                    .and_then(|task| task.session_id.clone())
            })
    }

    /// The Favetto-local id of the live agent session behind the open
    /// conversation (a task run or the Agent panel).
    ///
    /// This is the routing key for `agents.cancel`; the provider's ACP id
    /// returned by [`detail_session_id`](Self::detail_session_id) is display
    /// metadata and must not be sent to the daemon.
    pub fn detail_live_session_id(&self) -> Option<String> {
        if self.active_route == Route::Agent {
            if self.standalone.exit.is_some() {
                return None;
            }
            let session = self.active_agent_session()?;
            return session.running.then(|| session.id.clone());
        }
        let detail = self.detail.as_ref()?;
        // A finished run can have a restored, read-only conversation attached;
        // it must never enable the live interrupt/cancel controls.
        if detail.status().is_some_and(tasks::is_terminal) {
            return None;
        }
        let task_id = detail.task_id.to_string();
        self.sessions
            .iter()
            .find(|session| session.running && session.task_id.as_deref() == Some(task_id.as_str()))
            .map(|session| session.id.clone())
    }

    /// The Favetto-local session id used for `agents.prompt`: the live session
    /// behind the open conversation, falling back to its event feed.
    pub fn detail_agent_session_id(&self) -> Option<String> {
        if self.active_route == Route::Agent {
            return self
                .standalone
                .session_id
                .clone()
                .or_else(|| self.standalone.conversation.events_session.clone());
        }
        let detail = self.detail.as_ref()?;
        let task_id = detail.task_id.to_string();
        self.sessions
            .iter()
            .filter(|session| session.task_id.as_deref() == Some(task_id.as_str()))
            .max_by_key(|session| (session.running, session.id.as_str()))
            .map(|session| session.id.clone())
            .or_else(|| detail.events_session.clone())
    }

    /// The live/retained session snapshot backing the open conversation's
    /// option bar.
    pub fn detail_session_options(
        &self,
    ) -> Option<(String, Vec<SessionConfigOption>, Option<SessionModes>)> {
        if self.active_route == Route::Agent {
            let session_id = self.standalone.session_id.clone()?;
            let session = self.active_agent_session()?;
            return Some((
                session_id,
                session.config_options.clone(),
                session.modes.clone(),
            ));
        }
        let session_id = self.detail_agent_session_id()?;
        self.sessions
            .iter()
            .find(|session| session.id == session_id)
            .map(|session| {
                (
                    session.id.clone(),
                    session.config_options.clone(),
                    session.modes.clone(),
                )
            })
    }

    /// Change one advertised option on the open conversation's session.
    pub fn set_detail_session_option(
        &mut self,
        option_id: String,
        value: SessionConfigValue,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.detail_agent_session_id() else {
            self.show_toast(
                ToastKind::Info,
                "No live agent session is attached to this conversation.".to_string(),
                cx,
            );
            return;
        };
        if self.runtime.is_none() {
            self.show_toast(
                ToastKind::Error,
                "The daemon connection is not available.".to_string(),
                cx,
            );
            return;
        }
        if let Some(conversation) = self.active_conversation_mut() {
            if !conversation.begin_session_option_change(&session_id) {
                // A second target would race the first against a stale
                // snapshot; the first response re-enables the selector.
                return;
            }
        }
        if let Some(runtime) = &self.runtime {
            runtime.set_agent_option(session_id, option_id, value);
        }
    }

    /// Switch the open conversation's session to an advertised mode.
    pub fn set_detail_session_mode(&mut self, mode_id: String, cx: &mut Context<Self>) {
        let Some(session_id) = self.detail_agent_session_id() else {
            self.show_toast(
                ToastKind::Info,
                "No live agent session is attached to this conversation.".to_string(),
                cx,
            );
            return;
        };
        if self.runtime.is_none() {
            self.show_toast(
                ToastKind::Error,
                "The daemon connection is not available.".to_string(),
                cx,
            );
            return;
        }
        if let Some(conversation) = self.active_conversation_mut() {
            if !conversation.begin_session_option_change(&session_id) {
                return;
            }
        }
        if let Some(runtime) = &self.runtime {
            runtime.set_agent_mode(session_id, mode_id);
        }
    }

    /// Release the in-flight option/mode guard once the daemon answers.
    fn finish_session_option_change(&mut self, session_id: &str) {
        if let Some(conversation) = self.active_conversation_mut() {
            if conversation.finish_session_option_change(session_id) {
                return;
            }
        }
        if self
            .standalone
            .conversation
            .finish_session_option_change(session_id)
        {
            return;
        }
        if let Some(detail) = self.detail.as_mut() {
            detail.conversation.finish_session_option_change(session_id);
        }
    }

    /// Whether an `agents.cancel` round trip is in flight (or the cancelled turn
    /// has not reported idle yet). The Interrupt button is disabled while true.
    pub fn detail_turn_cancel_pending(&self) -> bool {
        self.active_conversation()
            .is_some_and(|conversation| conversation.turn_cancel_pending.is_some())
    }

    /// Interrupt the current agent turn, leaving the task/session alive.
    /// Distinct from `tasks.cancel`, which is terminal.
    pub fn interrupt_detail_turn(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.detail_live_session_id() else {
            self.show_toast(
                ToastKind::Info,
                "No live agent turn is running here.".to_string(),
                cx,
            );
            return;
        };
        if self.detail_turn_cancel_pending() {
            return;
        }
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.turn_cancel_pending = Some(session_id.clone());
        }
        match &self.runtime {
            Some(runtime) => runtime.cancel_turn(session_id),
            None => {
                if let Some(conversation) = self.active_conversation_mut() {
                    conversation.turn_cancel_pending = None;
                }
                self.show_toast(
                    ToastKind::Error,
                    "The transport is not running, so the turn was not interrupted.".to_string(),
                    cx,
                );
            }
        }
    }

    /// The current plan for the open conversation, preferring its snapshot.
    pub fn detail_plan(&self) -> Vec<AgentPlanEntry> {
        self.active_conversation()
            .map(Conversation::plan)
            .unwrap_or_default()
    }

    /// The current advertised command list for the open conversation.
    pub fn detail_commands(&self) -> Vec<AgentCommand> {
        self.active_conversation()
            .map(Conversation::commands)
            .unwrap_or_default()
    }

    /// Whether the always-visible follow-up composer can accept a prompt right
    /// now. A finished run or a run without an attached agent session keeps the
    /// box on screen but read-only.
    pub fn detail_prompt_enabled(&self) -> bool {
        let Some(conversation) = self.active_conversation() else {
            return false;
        };
        conversation.prompt_enabled(self.detail_agent_session_id().is_some())
    }

    /// Why the follow-up composer is read-only, for its placeholder. `None`
    /// while the box can accept a prompt.
    pub fn detail_prompt_disabled_reason(&self) -> Option<&'static str> {
        let conversation = self.active_conversation()?;
        if conversation.terminal {
            Some(match conversation.target {
                ConversationTarget::Task(_) => "This run has finished; it cannot accept a prompt.",
                ConversationTarget::Session(_) => {
                    "This session has ended; start a new one to continue."
                }
            })
        } else if self.detail_agent_session_id().is_none() {
            Some("No live agent session is attached.")
        } else {
            None
        }
    }

    /// Whether typed text belongs to the follow-up composer. The composer is
    /// always visible, but it only takes the keyboard once focused (click or
    /// Tab), so list and shell shortcuts stay live while it is merely shown.
    pub fn detail_prompt_active(&self) -> bool {
        if !matches!(
            self.active_route,
            Route::Inbox | Route::Workflows | Route::Agent
        ) {
            return false;
        }
        if self.active_route != Route::Agent {
            let Some(detail) = self.detail.as_ref() else {
                return false;
            };
            if detail.tab != DetailTab::Output {
                return false;
            }
        }
        let Some(conversation) = self.active_conversation() else {
            return false;
        };
        conversation.prompt_focused && self.detail_prompt_enabled()
    }

    /// Focus the composer and clear any previous error. Used by a click and by
    /// Tab landing on the composer's focus handle; a read-only composer never
    /// takes focus.
    pub fn focus_detail_prompt(&mut self) {
        if !self.detail_prompt_enabled() {
            return;
        }
        // Only one field owns text at a time; the panel keeps its filter.
        self.deactivate_agent_session_search();
        self.clear_read_only_selection();
        if self.active_route != Route::Agent {
            if let Some(detail) = self.detail.as_mut() {
                detail.tab = DetailTab::Output;
            }
        }
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.prompt_focused = true;
            conversation.prompt_error = None;
        }
        self.ensure_detail_context();
    }

    /// Load the active session's file/skill snapshot once.
    ///
    /// Discovery runs on the daemon against the session's persisted cwd, so a
    /// remote client never reads its own filesystem. A failed context call only
    /// disables that picker, never the composer.
    pub fn ensure_detail_context(&mut self) {
        let Some(session_id) = self.detail_agent_session_id() else {
            return;
        };
        let should_load = {
            let Some(conversation) = self.active_conversation_mut() else {
                return;
            };
            conversation.context.begin(&session_id)
        };
        if !should_load {
            return;
        }
        match &self.runtime {
            Some(runtime) => runtime.load_context(session_id),
            None => {
                if let Some(conversation) = self.active_conversation_mut() {
                    conversation.context.loading_files = false;
                    conversation.context.loading_skills = false;
                    conversation.context.files_error =
                        Some("the transport is not running".to_string());
                    conversation.context.skills_error =
                        Some("the transport is not running".to_string());
                }
            }
        }
    }

    /// Release the composer, returning keyboard focus to the detail/shell
    /// without clearing the draft.
    pub fn blur_detail_prompt(&mut self) {
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.prompt_focused = false;
            conversation.close_picker();
        }
    }

    /// Close only the composer picker, keeping focus in the composer.
    pub fn close_detail_prompt_picker(&mut self) -> bool {
        let Some(conversation) = self.active_conversation_mut() else {
            return false;
        };
        if !conversation.picker.is_open() {
            return false;
        }
        conversation.close_picker();
        true
    }

    /// Move the highlighted slash-command/mention/skills completion.
    pub fn detail_prompt_move_command(&mut self, delta: isize) {
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.move_picker(delta);
        }
    }

    /// Accept the highlighted (or first) picker row.
    pub fn detail_prompt_complete_command(&mut self) -> bool {
        let accepted = self
            .active_conversation_mut()
            .is_some_and(Conversation::accept_picker);
        if accepted {
            self.ensure_detail_context();
        }
        accepted
    }

    /// Fill a clicked picker row into the draft (an explicit accept).
    pub fn detail_prompt_choose_command(&mut self, index: usize) {
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.choose_picker(index);
        }
        self.ensure_detail_context();
    }

    /// Send the raw draft through `agents.prompt`. Slash commands and unknown
    /// text are never rewritten.
    pub fn send_detail_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(conversation) = self.active_conversation() else {
            return;
        };
        if conversation.prompt_sending {
            return;
        }
        if conversation.picker.is_open() {
            // Enter accepts the highlighted row instead of sending while a
            // picker owns the keyboard.
            self.detail_prompt_complete_command();
            return;
        }
        if conversation.is_skills_command() {
            // `/skills` is a client-side command and is never sent to the
            // agent, even if the picker has no rows to accept.
            if let Some(conversation) = self.active_conversation_mut() {
                conversation.open_skills_picker();
            }
            self.ensure_detail_context();
            return;
        }
        let prompt = conversation.prompt.value().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let Some(session_id) = self.detail_agent_session_id() else {
            if let Some(conversation) = self.active_conversation_mut() {
                conversation.prompt_error = Some("No live agent session is attached.".to_string());
            }
            return;
        };
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.queue_prompt(prompt.clone(), session_id.clone());
        }
        match &self.runtime {
            Some(runtime) => runtime.prompt(session_id, prompt),
            None => {
                if let Some(conversation) = self.active_conversation_mut() {
                    conversation.fail_prompt();
                    conversation.prompt_error = Some("The transport is not running.".to_string());
                }
                self.show_toast(
                    ToastKind::Error,
                    "Could not send the prompt: the transport is not running.".to_string(),
                    cx,
                );
            }
        }
    }

    /// Retry the persisted-output fetch for the open detail.
    pub fn retry_detail_task(&mut self) {
        let Some(task_id) = self.detail.as_ref().map(|detail| detail.task_id) else {
            return;
        };
        if let Some(detail) = self.detail.as_mut() {
            detail.task_loading = true;
            detail.task_error = None;
        }
        match &self.runtime {
            Some(runtime) => runtime.load_task(task_id),
            None => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.fail_task("the transport is not running".to_string());
                }
            }
        }
    }

    /// Retry the structured-event backfill for the open detail.
    pub fn retry_detail_events(&mut self) {
        let Some((task_id, after)) = self
            .detail
            .as_ref()
            .map(|detail| (detail.task_id, detail.events_cursor))
        else {
            return;
        };
        if let Some(detail) = self.detail.as_mut() {
            detail.events_loading = true;
            detail.events_error = None;
        }
        match &self.runtime {
            Some(runtime) => runtime.load_task_events(task_id, after),
            None => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.fail_events("the transport is not running".to_string());
                }
            }
        }
    }

    /// Retry the attempt-table fetch for the open detail.
    pub fn retry_detail_runs(&mut self) {
        let Some(task_id) = self.detail.as_ref().map(|detail| detail.task_id) else {
            return;
        };
        if let Some(detail) = self.detail.as_mut() {
            detail.runs_loading = true;
            detail.runs_error = None;
        }
        match &self.runtime {
            Some(runtime) => runtime.load_task_runs(task_id),
            None => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.fail_runs("the transport is not running".to_string());
                }
            }
        }
    }

    /// Answer the open permission prompt. The request id is correlated exactly;
    /// a screen-detected prompt has none and is explained instead of guessed.
    pub fn reply_to_pending(
        &mut self,
        request: &PendingRequest,
        reply: InputReply,
        cx: &mut Context<Self>,
    ) {
        let Some(request_id) = request.request_id.clone() else {
            self.show_toast(
                ToastKind::Info,
                "This prompt was detected on the agent's screen and cannot be answered here. \
                 Answer it in the agent's terminal."
                    .to_string(),
                cx,
            );
            return;
        };
        if request.session_id.is_empty() {
            self.show_toast(
                ToastKind::Info,
                "The daemon has not reported which session owns this prompt yet.".to_string(),
                cx,
            );
            return;
        }
        let already_pending = self
            .active_conversation()
            .is_some_and(|conversation| conversation.reply_pending.is_some());
        if already_pending {
            return;
        }
        if let Some(conversation) = self.active_conversation_mut() {
            conversation.begin_reply(&request_id);
        }
        match &self.runtime {
            Some(runtime) => runtime.reply(request.session_id.clone(), request_id, reply),
            None => {
                if let Some(conversation) = self.active_conversation_mut() {
                    conversation.fail_reply();
                }
                self.show_toast(
                    ToastKind::Error,
                    "The transport is not running, so the reply was not sent.".to_string(),
                    cx,
                );
            }
        }
    }

    /// Copy an arbitrary message (an error banner or a diagnostic) to the
    /// clipboard. Every copy path funnels through here so the toast wording and
    /// kind stay identical.
    pub fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.copy_to_clipboard(text, cx);
    }

    /// The one clipboard write in the client: a non-empty value plus the
    /// standardized success toast.
    pub fn copy_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast(ToastKind::Success, COPIED_TOAST.to_string(), cx);
    }

    // -- Read-only text selection ------------------------------------------

    /// The shaped layout captured by the last paint of `key`.
    pub fn selectable_layout(&self, key: u64) -> Option<&SelectableTextLayout> {
        self.selectable_layouts.get(&key)
    }

    pub(crate) fn set_selectable_layout(&mut self, key: u64, layout: SelectableTextLayout) {
        self.selectable_layouts.insert(key, layout);
    }

    pub fn read_only_selection(&self, key: u64) -> Option<&TextSelection> {
        self.read_only_selection.selection(key)
    }

    pub fn read_only_selection_dragging(&self) -> Option<u64> {
        self.read_only_selection.dragging_key()
    }

    pub(crate) fn begin_read_only_selection(
        &mut self,
        key: u64,
        text: &str,
        offset: usize,
        click_count: usize,
        shift: bool,
    ) {
        self.read_only_selection
            .begin(key, text, offset, click_count, shift);
    }

    pub(crate) fn extend_read_only_selection(
        &mut self,
        key: u64,
        text: &str,
        offset: usize,
    ) -> bool {
        self.read_only_selection.extend(key, text, offset)
    }

    pub(crate) fn end_read_only_selection_drag(&mut self, key: u64) {
        self.read_only_selection.end_drag(key);
    }

    pub(crate) fn sync_read_only_selection_text(&mut self, key: u64, text: &str) {
        self.read_only_selection.set_text(key, text);
    }

    /// A real text field taking focus wins the next clipboard shortcut.
    pub fn clear_read_only_selection(&mut self) {
        self.read_only_selection.clear();
    }

    /// Copy the active read-only selection. Returns `false` when nothing is
    /// selected so the shell can fall back to a focused text field.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.read_only_selection.active_selected_text() else {
            return false;
        };
        self.copy_to_clipboard(text, cx);
        true
    }

    /// `Cmd/Ctrl+A` on the last-clicked output region.
    pub fn select_all_read_only(&mut self) -> bool {
        self.read_only_selection.select_all_active()
    }

    /// Copy the persisted output to the clipboard.
    pub fn copy_detail_output(&mut self, cx: &mut Context<Self>) {
        let Some(output) = self.detail.as_ref().and_then(TaskDetail::output) else {
            self.show_toast(
                ToastKind::Info,
                "This run has no persisted output yet.".to_string(),
                cx,
            );
            return;
        };
        self.copy_to_clipboard(output.text, cx);
    }

    /// Cancel/retry/delete for the open detail, with the same confirmation and
    /// validation as the list rows (docs §2, Von Restorff: one visible danger
    /// control).
    pub fn request_detail_action(&mut self, action: TaskCommand, cx: &mut Context<Self>) {
        let Some(task) = self.selected_task().cloned() else {
            self.show_toast(ToastKind::Info, "Select a run first.".to_string(), cx);
            return;
        };
        if !action.can_apply(task.status) {
            let name = inbox::task_display_name(&task.name);
            let message = match action {
                TaskCommand::Cancel => {
                    format!("'{name}' has already finished. Retry it instead.")
                }
                TaskCommand::Retry => {
                    format!("'{name}' is still active. Cancel it before retrying.")
                }
                TaskCommand::Delete => {
                    format!("'{name}' is still active. Only finished runs can be deleted.")
                }
            };
            self.show_toast(ToastKind::Info, message, cx);
            return;
        }
        self.task_confirm = Some(TaskConfirm {
            action,
            task_id: task.id,
            task_name: inbox::task_display_name(&task.name).to_string(),
        });
    }

    /// The task opened from the Inbox, when there is one.
    pub fn selected_task_id(&self) -> Option<uuid::Uuid> {
        self.selected_task
    }

    /// The selected task row, for the detail header. The full `tasks.get` copy
    /// wins over the summary in the list because it carries the output blob.
    pub fn selected_task(&self) -> Option<&Task> {
        let id = self.selected_task?;
        if let Some(detail) = &self.detail {
            if detail.task_id == id {
                if let Some(task) = &detail.task {
                    return Some(task);
                }
            }
        }
        self.tasks.iter().find(|task| task.id == id)
    }

    /// Fold a `task.updated` push into the cached list immediately, before the
    /// reconciling `tasks.list` round trip lands (Doherty Threshold).
    fn upsert_task(&mut self, task: Task) {
        if let Some(existing) = self
            .tasks
            .iter_mut()
            .find(|existing| existing.id == task.id)
        {
            *existing = task;
        } else {
            self.tasks.push(task);
        }
        self.touch_snapshot();
    }

    pub fn last_ping(&self) -> Option<&PingSnapshot> {
        self.last_ping.as_ref()
    }

    /// The compact ping status rendered as a colored dot in the footer.
    pub fn ping_status(&self) -> PingStatus {
        match &self.last_ping {
            None => PingStatus::Waiting,
            Some(snapshot) if snapshot.result.is_ok() => PingStatus::Ok,
            Some(_) => PingStatus::Failed,
        }
    }

    /// The accessible tooltip for the ping dot, carrying the last round trip's
    /// latency and daemon cwd without putting them in the footer text.
    pub fn ping_label(&self) -> String {
        let Some(snapshot) = &self.last_ping else {
            return format!("{} — waiting for the daemon", PingStatus::Waiting.label());
        };
        let latency = snapshot.round_trip.as_millis();
        match &snapshot.result {
            Ok(result) => format!("{} — {} · {latency} ms", PingStatus::Ok.label(), result.cwd),
            Err(err) => format!("{} — {err}", PingStatus::Failed.label()),
        }
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }
}

impl TextHost for ClientState {
    fn text_input(&self, target: TextTarget) -> Option<&TextInput> {
        ClientState::text_input(self, target)
    }

    fn text_input_mut(&mut self, target: TextTarget) -> Option<&mut TextInput> {
        ClientState::text_input_mut(self, target)
    }

    fn active_text_target(&self) -> Option<TextTarget> {
        ClientState::active_text_target(self)
    }

    fn focus_text_target(&mut self, target: TextTarget) {
        ClientState::focus_text_target(self, target);
    }

    fn after_text_edit(&mut self, target: TextTarget) {
        ClientState::after_text_edit(self, target);
    }

    fn text_edit_state(&self) -> &TextEditState {
        &self.text_edit
    }

    fn text_edit_state_mut(&mut self) -> &mut TextEditState {
        &mut self.text_edit
    }
}

impl gpui::EntityInputHandler for ClientState {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let target = self.active_text_target()?;
        let input = self.text_input(target)?;
        crate::text_element::text_for_range(input, range_utf16, actual_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        let target = self.active_text_target()?;
        let input = self.text_input(target)?;
        Some(crate::text_element::selected_text_range(input))
    }

    fn marked_text_range(
        &self,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let target = self.active_text_target()?;
        let input = self.text_input(target)?;
        crate::text_element::marked_text_range(input)
    }

    fn unmark_text(&mut self, _window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(target) = self.active_text_target() else {
            return;
        };
        if let Some(input) = self.text_input_mut(target) {
            input.unmark_text();
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_text_target() else {
            return;
        };
        let multiline = self.text_target_is_multiline(target);
        if let Some(input) = self.text_input_mut(target) {
            crate::text_element::replace_text_in_range(input, range_utf16, text, multiline);
        }
        self.after_text_edit(target);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_text_target() else {
            return;
        };
        let multiline = self.text_target_is_multiline(target);
        if let Some(input) = self.text_input_mut(target) {
            crate::text_element::replace_and_mark_text_in_range(
                input,
                range_utf16,
                new_text,
                new_selected_range_utf16,
                multiline,
            );
        }
        self.after_text_edit(target);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _element_bounds: gpui::Bounds<gpui::Pixels>,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let target = self.active_text_target()?;
        let input = self.text_input(target)?;
        let layout = self.text_edit.layout(target);
        crate::text_element::bounds_for_range(input, layout, range_utf16)
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let target = self.active_text_target()?;
        let input = self.text_input(target)?;
        let layout = self.text_edit.layout(target);
        crate::text_element::character_index_for_point(input, layout, point)
    }
}

/// An id suffix for the rare placeholder whose root task is outside the
/// snapshot window: short enough for a heading, unique enough to disambiguate.
fn short_id(id: uuid::Uuid) -> String {
    let value = id.to_string();
    value.chars().take(8).collect()
}

/// The success toast for one answered form, in the user's terms. It never
/// includes a submitted value.
fn elicitation_done_message(reply: &ElicitationReply) -> String {
    match reply {
        ElicitationReply::Accept { .. } => "Sent the requested form to the agent.".to_string(),
        ElicitationReply::Decline => "Declined the agent's form.".to_string(),
        ElicitationReply::Cancel => "Cancelled the agent's form.".to_string(),
    }
}

/// The success toast for one answered prompt, in the user's terms.
fn reply_done_message(reply: &InputReply) -> String {
    match reply {
        InputReply::Once => "Allowed the agent's request once.".to_string(),
        InputReply::Always => "Allowed the agent's request and remembered it.".to_string(),
        InputReply::Reject => "Rejected the agent's request.".to_string(),
        InputReply::Value { .. } => "Sent the requested value to the agent.".to_string(),
        InputReply::Confirmed { confirmed: true } => "Confirmed the agent's request.".to_string(),
        InputReply::Confirmed { confirmed: false } => "Declined the agent's request.".to_string(),
        InputReply::Cancelled => "Dismissed the agent's request.".to_string(),
    }
}

#[cfg(test)]
impl ClientState {
    /// A minimal state for view/element tests that must not start the runtime.
    pub(crate) fn test_instance() -> Self {
        ClientState {
            connection: ConnectionState::default(),
            config: ClientConfig {
                endpoint: "http://127.0.0.1:4780".to_string(),
                token: None,
                token_source: config::TokenSource::Missing(std::path::PathBuf::new()),
                config_path: std::path::PathBuf::new(),
                theme: ThemeChoice::default(),
                density: Density::default(),
                thinking: Thinking::default(),
                terminal: TerminalConfig::default(),
                editor: EditorConfig::default(),
                warnings: Vec::new(),
            },
            last_ping: None,
            last_error: None,
            active_route: Route::default(),
            detail_open: false,
            tasks: Vec::new(),
            sessions: Vec::new(),
            snapshot_revision: 0,
            derived: RefCell::new(DerivedSnapshot::default()),
            agents: Vec::new(),
            catalog: CatalogState::default(),
            snapshot_status: SnapshotStatus::default(),
            inbox_selected: None,
            tasks_filter: TaskFilter::default(),
            tasks_query: TextInput::default(),
            tasks_search_active: false,
            needs_lens: false,
            dismissed_launch_failures: HashSet::new(),
            task_confirm: None,
            toast: None,
            toast_id: 0,
            selected_task: None,
            detail: None,
            deleted_task: None,
            workflow_root: None,
            workflow_detail: None,
            workflow_inspect: None,
            workflow_loading: false,
            workflow_dirty: false,
            workflow_confirm: None,
            workflow_cancel_previous: None,
            workflow_retry_previous: HashMap::new(),
            schedules: SchedulesState::default(),
            settings: SettingsState::new("http://127.0.0.1:4780", None),
            daemon_config: DaemonConfigState::default(),
            standalone: StandaloneAgent::default(),
            repos: Vec::new(),
            active_repo: None,
            repos_loaded: false,
            repo_picker: RepoPicker::default(),
            diff: DiffState::default(),
            repo_files: RepoFiles::default(),
            repo_files_load: Loadable::default(),
            files_panel_open: false,
            files_panel_width: FilesPanelWidth::default(),
            files_filter_active: false,
            files_filter: TextInput::default(),
            file_view: FileViewState::default(),
            workspace_left_dock: 0.0,
            quick_tasks: QuickTaskPicker::default(),
            shell_focus: None,
            text_edit: TextEditState::default(),
            read_only_selection: SelectionStore::default(),
            selectable_layouts: HashMap::new(),
            drain: None,
            runtime: None,
        }
    }

    /// Install editor typography without writing `gpui.toml` in view tests.
    pub(crate) fn set_editor_config_for_test(&mut self, editor: EditorConfig) {
        self.config.editor = editor.clone();
        self.settings.set_editor(&editor);
    }

    /// Install a loaded `repos.files` snapshot without a runtime.
    pub(crate) fn set_repo_files_for_test(&mut self, snapshot: RepoFilesSnapshot) {
        self.repos = vec![favetto_wire::model::RepoInfo {
            name: snapshot.repo.clone(),
            path: snapshot.cwd.clone(),
            available: true,
            active: true,
            source: favetto_wire::model::RepoSource::Manual,
        }];
        self.active_repo = Some(snapshot.repo.clone());
        self.repos_loaded = true;
        self.files_panel_open = true;
        let request_id = self.repo_files_load.begin();
        self.repo_files_load.accept(request_id, snapshot.clone());
        self.repo_files.apply(snapshot);
    }

    /// Install a failed `repos.files` request without a runtime.
    pub(crate) fn fail_repo_files_for_test(&mut self, message: &str) {
        let request_id = self.repo_files_load.begin();
        self.repo_files_load.fail(request_id, message.to_string());
    }
    /// Install one `repos.read_file` result without a runtime; optionally
    /// complete the background highlight synchronously for view tests.
    pub(crate) fn apply_file_result_for_test(
        &mut self,
        repo: &str,
        path: &str,
        result: favetto_wire::rpc::ReposReadFileResult,
        highlight: bool,
    ) -> Option<crate::file_view::HighlightJob> {
        let request = self.file_view.begin_open(repo, path);
        match self.file_view.accept(&request, result) {
            AcceptOutcome::Applied(Some(job)) => {
                if highlight {
                    let spans = crate::file_view::highlight_job_lines(&job);
                    self.file_view.complete_highlight(&job.key, spans);
                }
                Some(job)
            }
            _ => None,
        }
    }

    /// Install a failed viewer read without a runtime.
    pub(crate) fn apply_file_error_for_test(&mut self, repo: &str, path: &str, message: &str) {
        let request = self.file_view.begin_open(repo, path);
        self.file_view.fail(&request, message.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Command;
    use gpui::{
        div, point, prelude::*, px, size, Bounds, Context, Entity, IntoElement, Render,
        VisualTestContext, Window, WindowBounds, WindowOptions,
    };

    #[test]
    fn connection_labels_name_the_state_and_the_fix() {
        assert_eq!(ConnectionState::Connecting.label(), "Connecting…");
        assert_eq!(ConnectionState::Connected.label(), "Connected");
        assert!(ConnectionState::Reconnecting {
            attempt: 3,
            delay_ms: 4_000
        }
        .label()
        .contains("attempt 3"));
        assert!(ConnectionState::Unauthorized {
            token_path: "/home/u/.local/share/favetto/token".to_string()
        }
        .label()
        .contains("/home/u/.local/share/favetto/token"));
        assert!(ConnectionState::Disconnected {
            message: "offline".to_string()
        }
        .label()
        .contains("offline"));

        assert!(ConnectionState::Connected.is_connected());
        assert!(!ConnectionState::Connecting.is_connected());
    }

    #[test]
    fn ping_status_maps_waiting_success_and_failure() {
        let mut state = ClientState::test_instance();
        assert_eq!(state.ping_status(), PingStatus::Waiting);
        assert_eq!(state.ping_status().label(), "Ping waiting");
        assert!(!state.ping_label().contains("ping ok"));

        state.last_ping = Some(PingSnapshot {
            result: Ok(favetto_wire::rpc::PingResult {
                pong: true,
                cwd: "/tmp/work".to_string(),
            }),
            round_trip: Duration::from_millis(7),
        });
        assert_eq!(state.ping_status(), PingStatus::Ok);
        assert_eq!(state.ping_status().label(), "Ping succeeded");
        let tooltip = state.ping_label();
        assert!(tooltip.contains("Ping succeeded"), "{tooltip}");
        assert!(tooltip.contains("/tmp/work"), "{tooltip}");
        assert!(tooltip.contains("7 ms"), "{tooltip}");
        assert!(!tooltip.to_lowercase().contains("ping ok"), "{tooltip}");

        state.last_ping = Some(PingSnapshot {
            result: Err(crate::transport::ClientError::Network(
                "offline".to_string(),
            )),
            round_trip: Duration::from_millis(25),
        });
        assert_eq!(state.ping_status(), PingStatus::Failed);
        assert_eq!(state.ping_status().label(), "Ping failed");
        let tooltip = state.ping_label();
        assert!(tooltip.contains("Ping failed"), "{tooltip}");
        assert!(tooltip.contains("offline"), "{tooltip}");
    }

    #[test]
    fn the_quick_task_picker_owns_its_buffer_and_leaves_the_catalog_alone() {
        fn entry(name: &str, repo: Option<&str>) -> favetto_wire::rpc::CatalogEntry {
            favetto_wire::rpc::CatalogEntry {
                name: name.to_string(),
                agent: None,
                provider: None,
                model: None,
                cwd: None,
                schedule: None,
                kind: "agent".to_string(),
                needs: None,
                mcp: None,
                vars: Vec::new(),
                prompt: String::new(),
                repo: repo.map(str::to_string),
            }
        }

        let mut state = ClientState::test_instance();
        state.active_route = Route::Catalog;
        state.active_repo = Some("favetto".to_string());
        state.catalog.set_entries(vec![
            entry("repo:favetto/triage", Some("favetto")),
            entry("repo:web/release", Some("web")),
            entry("global/hello", None),
        ]);
        state.activate_catalog_search();
        state.catalog.toggle_collapsed("repo:favetto");
        state.catalog.select("repo:favetto/triage");

        state.quick_tasks.open();
        assert_eq!(
            state.active_text_target(),
            Some(TextTarget::QuickTaskPicker)
        );
        assert_eq!(
            state.quick_task_rows().len(),
            2,
            "the active repo plus globals, never another repo"
        );

        state
            .text_input_mut(TextTarget::QuickTaskPicker)
            .expect("quick picker buffer")
            .insert("hello");
        state.after_text_edit(TextTarget::QuickTaskPicker);

        assert_eq!(state.catalog.query(), "", "the Catalog search is untouched");
        assert!(
            state.catalog.is_collapsed("repo:favetto"),
            "collapsed groups survive the picker"
        );
        assert_eq!(state.catalog.selected(), Some("repo:favetto/triage"));

        state.quick_tasks.close();
        assert_eq!(
            state.active_text_target(),
            Some(TextTarget::CatalogSearch),
            "the Catalog search regains the keyboard"
        );
    }

    #[test]
    fn the_confirmation_names_the_task_and_its_consequence() {
        let cancel = TaskConfirm {
            action: TaskCommand::Cancel,
            task_id: uuid::Uuid::from_u128(1),
            task_name: "triage".to_string(),
        };
        assert_eq!(cancel.title(), "Cancel task");
        assert_eq!(cancel.confirm_label(), "Cancel task");
        assert!(cancel.danger());
        assert!(cancel.body().contains("'triage'"));
        assert!(cancel.body().contains("agent process"));

        let retry = TaskConfirm {
            action: TaskCommand::Retry,
            task_id: uuid::Uuid::from_u128(2),
            task_name: "release".to_string(),
        };
        assert_eq!(retry.title(), "Retry task");
        assert!(!retry.danger());
        assert!(retry.body().contains("'release'"));
        assert!(retry.body().contains("prior run history"));

        let delete = TaskConfirm {
            action: TaskCommand::Delete,
            task_id: uuid::Uuid::from_u128(3),
            task_name: "noisy".to_string(),
        };
        assert_eq!(delete.title(), "Delete run");
        assert_eq!(delete.confirm_label(), "Delete run");
        assert!(delete.danger(), "delete uses the destructive style");
        let body = delete.body();
        assert!(body.contains("'noisy'"), "{body}");
        assert!(body.contains("cannot be undone"), "{body}");
        assert!(body.contains("usage stats"), "{body}");
        assert!(body.contains("worktree"), "{body}");
        assert!(body.contains("transcript is not deleted"), "{body}");
    }

    #[test]
    fn the_files_panel_keeps_its_tree_across_close_and_resets_on_a_repo_switch() {
        let mut state = test_state();
        state.set_repo_files_for_test(RepoFilesSnapshot::new(
            "favetto",
            "/code/favetto",
            vec!["src/lib.rs".into(), "README.md".into()],
            false,
        ));
        assert!(state.files_panel_open());
        state.repo_files_mut().toggle_dir("src");
        assert_eq!(
            state.repo_files().rows().len(),
            3,
            "the expanded directory and both files are visible"
        );

        state.open_files_panel(false);
        assert!(!state.files_panel_open());
        state.open_files_panel(true);
        assert!(
            state
                .repo_files()
                .rows()
                .iter()
                .any(|row| row.path == "src/lib.rs"),
            "closing the panel does not reset the session tree"
        );

        state.set_repo_files_for_test(RepoFilesSnapshot::new(
            "web",
            "/srv/web",
            vec!["app/main.ts".into(), "package.json".into()],
            false,
        ));
        assert_eq!(state.repo_files().repo(), Some("web"));
        assert_eq!(
            state.repo_files().rows().len(),
            2,
            "a switch starts with every directory collapsed again"
        );
    }

    #[test]
    fn the_files_filter_stays_inside_the_panel_and_tracks_edits() {
        let mut state = test_state();
        state.set_repo_files_for_test(RepoFilesSnapshot::new(
            "favetto",
            "/code/favetto",
            vec!["src/lib.rs".into(), "README.md".into()],
            false,
        ));
        assert!(!state.files_filter_active());
        state.activate_files_filter();
        assert!(state.files_filter_active());
        assert_eq!(state.active_text_target(), Some(TextTarget::FilesFilter));

        state
            .text_input_mut(TextTarget::FilesFilter)
            .expect("filter buffer")
            .insert("lib");
        state.after_text_edit(TextTarget::FilesFilter);
        assert_eq!(state.repo_files().query(), "lib");
        assert_eq!(
            state
                .repo_files()
                .rows()
                .last()
                .map(|row| row.path.as_str()),
            Some("src/lib.rs")
        );

        state.clear_files_filter();
        assert_eq!(state.repo_files().query(), "");
        state.deactivate_files_filter();
        assert!(!state.files_filter_active());
        assert_eq!(state.active_text_target(), None);
    }

    fn test_state() -> ClientState {
        ClientState::test_instance()
    }

    fn task_with_root(
        id: u128,
        root_id: Option<uuid::Uuid>,
        parent_id: Option<uuid::Uuid>,
    ) -> Task {
        Task {
            id: uuid::Uuid::from_u128(id),
            name: format!("repo:demo/task{id}"),
            status: TaskStatus::Succeeded,
            attempt: 1,
            input: serde_json::Value::Null,
            output: None,
            dedupe_key: None,
            created_at: Timestamp::from_unix_timestamp(1_700_000_000).expect("timestamp"),
            started_at: None,
            finished_at: None,
            error: None,
            failure: None,
            session_id: None,
            session_title: None,
            parent_id,
            root_id,
            interactive: false,
            agent: None,
            provider: None,
            model: None,
            latest_usage: None,
        }
    }

    #[test]
    fn a_task_has_a_workflow_only_when_its_root_has_another_instance() {
        let mut state = test_state();
        let root = uuid::Uuid::from_u128(1);
        let child = uuid::Uuid::from_u128(2);
        let lone = uuid::Uuid::from_u128(3);
        state.tasks = vec![
            task_with_root(1, None, None),
            task_with_root(2, Some(root), Some(root)),
            task_with_root(3, None, None),
        ];

        assert!(state.task_has_workflow(root));
        assert!(state.task_has_workflow(child));
        assert!(!state.task_has_workflow(lone));
        assert!(!state.task_has_workflow(uuid::Uuid::from_u128(99)));
    }

    fn repo(name: &str, active: bool) -> RepoInfo {
        RepoInfo {
            name: name.to_string(),
            path: format!("/code/{name}"),
            available: true,
            active,
            source: favetto_wire::model::RepoSource::Manual,
        }
    }

    #[test]
    fn set_repos_closes_the_picker_once_the_requested_repo_is_active() {
        let mut state = test_state();
        state.repos = vec![repo("favetto", true), repo("web", false)];
        state.active_repo = Some("favetto".to_string());
        state.repos_loaded = true;
        state.open_repo_picker();
        assert!(state.repo_picker_open());

        state.repo_picker.begin_submit(Some("web".to_string()));
        state.set_repos(
            vec![repo("favetto", false), repo("web", true)],
            Some("web".to_string()),
        );

        assert_eq!(state.active_repo(), Some("web"));
        assert!(!state.repo_picker_open());
        assert!(!state.repo_picker().is_submitting());
        assert_eq!(state.repo_picker().pending_target(), None);
        assert_eq!(state.repo_picker().error(), None);
    }

    #[test]
    fn set_repos_keeps_the_picker_open_until_the_requested_target_is_active() {
        let mut state = test_state();
        state.repos = vec![repo("favetto", true), repo("web", false)];
        state.active_repo = Some("favetto".to_string());
        state.repos_loaded = true;
        state.open_repo_picker();
        state.repo_picker.begin_submit(Some("web".to_string()));

        // An in-flight `repos.list` predates the switch, so it must not dismiss
        // the picker while the request is still unanswered.
        state.set_repos(
            vec![repo("favetto", true), repo("web", false)],
            Some("favetto".to_string()),
        );
        assert!(state.repo_picker_open());
        assert!(state.repo_picker().is_submitting());

        // A switch made by another client is not the picker's request either.
        state.set_repos(
            vec![
                repo("favetto", false),
                repo("web", false),
                repo("docs", true),
            ],
            Some("docs".to_string()),
        );
        assert!(state.repo_picker_open());
        assert!(state.repo_picker().is_submitting());

        state.set_repos(
            vec![
                repo("favetto", false),
                repo("web", true),
                repo("docs", false),
            ],
            Some("web".to_string()),
        );
        assert!(!state.repo_picker_open());
    }

    #[test]
    fn set_repos_closes_the_picker_when_global_is_the_requested_target() {
        let mut state = test_state();
        state.repos = vec![repo("favetto", true)];
        state.active_repo = Some("favetto".to_string());
        state.repos_loaded = true;
        state.open_repo_picker();
        state.repo_picker.begin_submit(None);

        state.set_repos(vec![repo("favetto", false)], None);

        assert_eq!(state.active_repo(), None);
        assert!(!state.repo_picker_open());
        assert_eq!(state.repo_picker().pending_target(), None);
    }

    #[test]
    fn a_rejected_switch_keeps_the_picker_open_with_its_inline_error() {
        let mut state = test_state();
        state.repos = vec![repo("favetto", true), repo("web", false)];
        state.active_repo = Some("favetto".to_string());
        state.repos_loaded = true;
        state.open_repo_picker();
        state.repo_picker.begin_submit(Some("web".to_string()));
        state
            .repo_picker
            .fail("The daemon rejected the switch: not allowed.".to_string());

        // Even a later registry that reports the repo active must not dismiss
        // the modal before the user has read the rejection.
        state.set_repos(
            vec![repo("favetto", false), repo("web", true)],
            Some("web".to_string()),
        );

        assert!(state.repo_picker_open());
        assert!(!state.repo_picker().is_submitting());
        assert_eq!(
            state.repo_picker().error(),
            Some("The daemon rejected the switch: not allowed.")
        );
    }

    #[test]
    fn the_agent_checkout_is_the_active_repo_main_path_never_the_daemon_cwd() {
        let repos = vec![
            RepoInfo {
                name: "favetto".to_string(),
                path: "/code/favetto".to_string(),
                available: true,
                active: true,
                source: Default::default(),
            },
            RepoInfo {
                name: "missing".to_string(),
                path: "/gone".to_string(),
                available: false,
                active: false,
                source: Default::default(),
            },
        ];
        let mut state = ClientState::test_instance();
        state.repos = repos;

        state.active_repo = Some("favetto".to_string());
        assert_eq!(
            state.active_repo_path(),
            Some(PathBuf::from("/code/favetto"))
        );
        state.active_repo = None;
        assert_eq!(state.active_repo_path(), None, "global has no checkout");
        state.active_repo = Some("missing".to_string());
        assert_eq!(
            state.active_repo_path(),
            None,
            "the Agent panel keeps its unavailable-repo gate"
        );
        state.active_repo = Some("unknown".to_string());
        assert_eq!(state.active_repo_path(), None);
    }

    #[test]
    fn the_shared_checkout_resolver_ignores_the_catalog_availability_flag() {
        let mut state = ClientState::test_instance();
        state.repos = vec![RepoInfo {
            name: "favetto".to_string(),
            path: "/code/favetto".to_string(),
            // A checkout without `.favetto/tasks/` is still browsable.
            available: false,
            active: true,
            source: Default::default(),
        }];

        state.active_repo = Some("favetto".to_string());
        assert_eq!(
            state.active_repo_checkout(),
            Some(RepoCheckout {
                name: "favetto".to_string(),
                path: PathBuf::from("/code/favetto"),
            })
        );
        assert_eq!(
            state.active_repo_path(),
            None,
            "the Agent panel's existing semantics stay unchanged"
        );

        state.active_repo = None;
        assert_eq!(state.active_repo_checkout(), None);
        state.active_repo = Some("unknown".to_string());
        assert_eq!(state.active_repo_checkout(), None);
    }

    #[gpui::test]
    fn the_file_viewer_highlights_loaded_content_off_the_ui_frame(cx: &mut gpui::TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        let job = state.update(cx, |state, cx| {
            let request = state.file_view.begin_open("favetto", "src/lib.rs");
            let result = favetto_wire::rpc::ReposReadFileResult {
                repo: "favetto".to_string(),
                path: "src/lib.rs".to_string(),
                available: true,
                status: favetto_wire::rpc::RepoFileStatus::Ok,
                reason: None,
                content: "fn main() {}\n".to_string(),
                truncated: false,
                bytes: 13,
            };
            let job = match state.file_view.accept(&request, result) {
                AcceptOutcome::Applied(Some(job)) => job,
                other => panic!("expected highlight job, got {other:?}"),
            };
            state.start_file_highlight(job.clone(), cx);
            job
        });
        cx.run_until_parked();
        state.read_with(cx, |state, _cx| {
            assert!(matches!(
                state.file_view().view(),
                crate::file_view::FileView::Ready { .. }
            ));
            let document = state.file_view().document().expect("highlighted document");
            assert!(document.lines[0]
                .spans
                .iter()
                .any(|span| span.class == crate::syntax::SyntaxClass::Keyword));
            assert_eq!(document.text(), "fn main() {}\n");
        });
        assert_eq!(job.language, crate::syntax::FileLanguage::Rust);
    }

    #[gpui::test]
    fn open_opens_the_viewer_while_reveal_only_copies_the_repo_path(cx: &mut gpui::TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));

        state.update(cx, |state, cx| {
            state.open_file(
                OpenFileRequest::FileRef(crate::file_ref::FileRef {
                    repo: "favetto".to_string(),
                    path: "gpui/src/state.rs".to_string(),
                    line: Some(12),
                    column: None,
                }),
                cx,
            );
        });
        assert!(state.read_with(cx, |state, _cx| state.file_viewer_open()));
        assert_eq!(
            state.read_with(cx, |state, _cx| { state.file_view().target().cloned() }),
            Some(crate::file_view::FileTarget::new(
                "favetto",
                "gpui/src/state.rs"
            ))
        );
        assert_eq!(
            cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text())),
            None,
            "OpenFile opens the viewer instead of copying the path"
        );

        state.update(cx, |state, cx| {
            state.reveal_file(
                RevealFileRequest::RepoPath(crate::file_ref::RepoPath::new(
                    "favetto",
                    "gpui/src/repos.rs",
                )),
                cx,
            );
        });
        assert_eq!(
            cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some("gpui/src/repos.rs".to_string())
        );
    }

    #[test]
    fn navigation_closes_the_file_viewer_and_drops_late_replies() {
        let mut state = ClientState::test_instance();
        let result = |path: &str, content: &str| favetto_wire::rpc::ReposReadFileResult {
            repo: "favetto".to_string(),
            path: path.to_string(),
            available: true,
            status: favetto_wire::rpc::RepoFileStatus::Ok,
            reason: None,
            content: content.to_string(),
            truncated: false,
            bytes: content.len() as u64,
        };

        // Re-selecting the active route still closes the viewer.
        let request = state.file_view.begin_open("favetto", "src/lib.rs");
        assert!(state.file_viewer_open());
        state.navigate(Route::Inbox);
        assert!(!state.file_viewer_open());
        assert!(state.file_view().request().is_none());
        assert!(matches!(
            state
                .file_view
                .accept(&request, result("src/lib.rs", "fn main() {}\n")),
            AcceptOutcome::Rejected
        ));
        assert!(!state.file_viewer_open());

        // Navigating to another route closes the viewer and invalidates its
        // in-flight read so a late reply cannot reopen or paint it.
        let request = state.file_view.begin_open("favetto", "README.md");
        state.navigate(Route::Changes);
        assert_eq!(state.active_route(), Route::Changes);
        assert!(!state.file_viewer_open());
        assert!(state.file_view().request().is_none());
        assert!(matches!(
            state
                .file_view
                .accept(&request, result("README.md", "# favetto\n")),
            AcceptOutcome::Rejected
        ));
        assert!(!state.file_viewer_open());
    }

    fn catalog_agent(name: &str, default: bool) -> favetto_wire::model::AgentCatalogEntry {
        favetto_wire::model::AgentCatalogEntry {
            name: name.to_string(),
            display_name: name.to_string(),
            command: name.to_string(),
            default,
            available: true,
            capabilities: Default::default(),
            sessions: Vec::new(),
        }
    }

    fn catalog_providers() -> Vec<favetto_wire::rpc::ProviderInfo> {
        vec![favetto_wire::rpc::ProviderInfo {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            models: vec![
                favetto_wire::rpc::ProviderModelInfo {
                    id: "deepseek-v4-flash".to_string(),
                    name: "DeepSeek V4 Flash".to_string(),
                },
                favetto_wire::rpc::ProviderModelInfo {
                    id: "deepseek-v4-pro".to_string(),
                    name: "DeepSeek V4 Pro".to_string(),
                },
            ],
        }]
    }

    #[gpui::test]
    fn starting_a_standalone_agent_sends_the_selected_provider_and_model(
        cx: &mut gpui::TestAppContext,
    ) {
        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state.repos = vec![repo("favetto", true)];
                state.active_repo = Some("favetto".to_string());
                state.agents = vec![catalog_agent("opencode", true)];
                state.standalone.chosen_agent = Some("opencode".to_string());
                state.standalone.model = Some(AgentModelSelection {
                    provider: Some("deepseek".to_string()),
                    model: "deepseek-v4-flash".to_string(),
                });
                state
            })
        });
        state.update(cx, |state, cx| state.start_standalone_agent(cx));
        assert_eq!(
            commands.try_recv(),
            Ok(Command::StartAgent {
                agent: Some("opencode".to_string()),
                provider: Some("deepseek".to_string()),
                model: Some("deepseek-v4-flash".to_string()),
                cwd: Some(PathBuf::from("/code/favetto")),
                new: true,
            })
        );
        assert!(commands.try_recv().is_err());
    }

    #[gpui::test]
    fn agent_default_sends_no_provider_or_model(cx: &mut gpui::TestAppContext) {
        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state.repos = vec![repo("favetto", true)];
                state.active_repo = Some("favetto".to_string());
                state.agents = vec![catalog_agent("opencode", true)];
                state.standalone.chosen_agent = Some("opencode".to_string());
                state
            })
        });
        state.update(cx, |state, cx| state.start_standalone_agent(cx));
        assert_eq!(
            commands.try_recv(),
            Ok(Command::StartAgent {
                agent: Some("opencode".to_string()),
                provider: None,
                model: None,
                cwd: Some(PathBuf::from("/code/favetto")),
                new: true,
            })
        );
    }

    #[gpui::test]
    fn switching_agents_clears_the_override_and_loads_the_new_catalog(
        cx: &mut gpui::TestAppContext,
    ) {
        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state.agents = vec![
                    catalog_agent("claude", false),
                    catalog_agent("opencode", true),
                ];
                state.standalone.chosen_agent = Some("opencode".to_string());
                state
                    .standalone
                    .catalog_loaded("opencode", catalog_providers());
                state.standalone.model = Some(AgentModelSelection {
                    provider: Some("deepseek".to_string()),
                    model: "deepseek-v4-flash".to_string(),
                });
                state
            })
        });
        state.update(cx, |state, cx| {
            state.select_standalone_agent("claude");
            cx.notify();
        });
        cx.update(|cx| {
            let state = state.read(cx);
            assert!(state.standalone_agent().model.is_none());
            assert!(matches!(
                state.agent_model_catalog(),
                Some(AgentProviderCatalog::Loading)
            ));
        });
        assert_eq!(
            commands.try_recv(),
            Ok(Command::LoadAgentProviders {
                agent: "claude".to_string()
            })
        );
    }

    fn menu_session(id: &str, running: bool) -> AgentSessionInfo {
        AgentSessionInfo {
            id: id.to_string(),
            agent: "opencode".to_string(),
            backend: Default::default(),
            task_id: None,
            running,
            headless: false,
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

    fn menu_history(id: &str) -> favetto_wire::model::AgentSessionHistoryEntry {
        favetto_wire::model::AgentSessionHistoryEntry {
            id: id.to_string(),
            agent: "opencode".to_string(),
            title: None,
            cwd: PathBuf::from(format!("/code/{id}")),
            task_id: None,
            state: favetto_wire::model::AgentSessionState::Ended,
            loadable: true,
            load_error: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn titled_history(
        id: &str,
        title: &str,
        state: favetto_wire::model::AgentSessionState,
        loadable: bool,
    ) -> favetto_wire::model::AgentSessionHistoryEntry {
        favetto_wire::model::AgentSessionHistoryEntry {
            title: Some(title.to_string()),
            state,
            loadable,
            ..menu_history(id)
        }
    }

    #[gpui::test]
    fn explicit_session_selection_emits_only_attach_or_load(cx: &mut gpui::TestAppContext) {
        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state
            })
        });

        state.update(cx, |state, cx| {
            state.sessions = vec![menu_session("ses_live", true)];
            state
                .standalone
                .session_menu
                .set_history(vec![menu_history("ses_past")]);
            state.standalone.session_menu.set_open(true);
            state.choose_agent_session("ses_live", cx);
            assert!(
                state.agent_sessions_menu_open(),
                "selecting a row keeps the panel visible"
            );
        });
        assert_eq!(
            commands.try_recv(),
            Ok(Command::AttachAgentSession {
                session_id: "ses_live".to_string()
            })
        );

        // Drop the simulated in-flight reply so the next selection is accepted.
        state.update(cx, |state, _cx| {
            state.standalone.pending_switch = None;
        });
        state.update(cx, |state, cx| {
            state.choose_agent_session("ses_past", cx);
        });
        assert_eq!(
            commands.try_recv(),
            Ok(Command::LoadAgentSession {
                session_id: "ses_past".to_string()
            })
        );
        assert!(
            commands.try_recv().is_err(),
            "switching must not emit agents.start or agents.close"
        );
    }

    #[test]
    fn the_conversation_loader_covers_pending_switch_and_daemon_loading() {
        let mut state = test_state();
        assert!(
            !state.agent_session_restoring(),
            "an idle panel has no loader"
        );

        state.standalone.pending_switch = Some("ses_past".to_string());
        assert!(
            state.agent_session_restoring(),
            "the client asked to load and is waiting for the reply"
        );

        state.standalone.pending_switch = None;
        state.standalone.session_id = Some("ses_live".to_string());
        let mut loading = menu_session("ses_live", false);
        loading.load_state = AgentLoadState::Loading;
        state.sessions = vec![loading];
        assert!(
            state.agent_session_restoring(),
            "the daemon reports the active session as restoring"
        );

        state.sessions[0].load_state = AgentLoadState::Ready;
        assert!(
            !state.agent_session_restoring(),
            "the loader disappears as soon as the session is ready"
        );
    }

    #[test]
    fn agent_session_rows_apply_the_title_filter_to_live_and_history() {
        let mut state = test_state();
        state.sessions = vec![menu_session("ses_live", true)];
        state.standalone.session_menu.set_history(vec![
            titled_history(
                "ses_live",
                "Release the Agent panel",
                favetto_wire::model::AgentSessionState::Active,
                true,
            ),
            titled_history(
                "ses_past",
                "Release notes cleanup",
                favetto_wire::model::AgentSessionState::Ended,
                true,
            ),
            titled_history(
                "ses_other",
                "Unrelated session",
                favetto_wire::model::AgentSessionState::Ended,
                true,
            ),
        ]);

        let all = state.agent_session_rows();
        assert_eq!(all.len(), 3);

        state
            .standalone
            .session_menu
            .search_input_mut()
            .set_value("  RELEASE ".to_string());
        let ids: Vec<_> = state
            .agent_session_rows()
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(ids, ["ses_live", "ses_past"]);
    }

    #[gpui::test]
    fn a_filtered_out_agent_session_cannot_be_opened(cx: &mut gpui::TestAppContext) {
        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state
            })
        });

        state.update(cx, |state, cx| {
            state.active_route = Route::Agent;
            state.sessions = vec![menu_session("ses_live", true)];
            state.standalone.session_menu.set_history(vec![
                titled_history(
                    "ses_live",
                    "Live reference",
                    favetto_wire::model::AgentSessionState::Active,
                    true,
                ),
                titled_history(
                    "ses_past",
                    "Past reference",
                    favetto_wire::model::AgentSessionState::Ended,
                    true,
                ),
            ]);
            state.standalone.session_menu.set_open(true);
            state.focus_agent_session_search();
            state
                .standalone
                .session_menu
                .search_input_mut()
                .set_value("live".to_string());

            state.choose_agent_session("ses_past", cx);
            assert!(
                commands.try_recv().is_err(),
                "a filtered-out id cannot be chosen by index or id"
            );

            state
                .standalone
                .session_menu
                .search_input_mut()
                .set_value("nothing matches".to_string());
            state.open_highlighted_agent_session(cx);
            assert!(
                commands.try_recv().is_err(),
                "Enter cannot open a row the filter hides"
            );
        });
    }

    #[test]
    fn the_agent_search_and_composer_take_the_keyboard_from_each_other() {
        let mut state = test_state();
        state.active_route = Route::Agent;
        state.standalone.session_menu.set_open(true);
        state.standalone.session_id = Some("ses_live".to_string());
        state.standalone.conversation = Conversation::for_session("ses_live".to_string());
        state.standalone.conversation.prompt_focused = true;
        assert!(state.detail_prompt_active());

        state.focus_agent_session_search();
        assert!(state.agent_session_search_active());
        assert!(!state.standalone.conversation.prompt_focused);
        assert_eq!(
            state.active_text_target(),
            Some(TextTarget::AgentSessionSearch)
        );

        state.focus_detail_prompt();
        assert!(!state.agent_session_search_active());
        assert!(state.standalone.conversation.prompt_focused);
        assert_eq!(state.active_text_target(), Some(TextTarget::DetailPrompt));
    }

    #[test]
    fn editing_the_agent_search_moves_the_highlight_to_the_first_selectable_visible_row() {
        let mut state = test_state();
        state.active_route = Route::Agent;
        state.standalone.session_menu.set_open(true);
        state.standalone.session_menu.activate_search();
        state.standalone.session_menu.set_history(vec![
            titled_history(
                "ses_current",
                "ses current",
                favetto_wire::model::AgentSessionState::Ended,
                true,
            ),
            titled_history(
                "ses_failed",
                "ses failed",
                favetto_wire::model::AgentSessionState::Failed,
                false,
            ),
            titled_history(
                "ses_past",
                "ses past",
                favetto_wire::model::AgentSessionState::Ended,
                true,
            ),
        ]);
        state.standalone.session_id = Some("ses_current".to_string());
        state
            .standalone
            .session_menu
            .search_input_mut()
            .set_value("ses".to_string());

        state.after_text_edit(TextTarget::AgentSessionSearch);
        assert_eq!(state.agent_session_menu().highlighted(), 2);
    }

    #[gpui::test]
    fn every_clipboard_write_uses_the_standard_success_toast(cx: &mut gpui::TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.copy_to_clipboard("copied source".to_string(), cx);
            });
        });

        let clipboard = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(clipboard.as_deref(), Some("copied source"));
        let toast = cx
            .update(|cx| state.read(cx).toast().cloned())
            .expect("a toast was shown");
        assert_eq!(toast.kind, ToastKind::Success);
        assert_eq!(toast.message, COPIED_TOAST);
    }

    #[gpui::test]
    fn an_empty_copy_is_a_no_op(cx: &mut gpui::TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        cx.update(|cx| {
            state.update(cx, |state, cx| state.copy_to_clipboard(String::new(), cx));
        });
        assert!(cx
            .update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .is_none());
        assert!(cx.update(|cx| state.read(cx).toast().is_none()));
    }
    struct AgentShellProbe {
        agent: Entity<crate::views::AgentView>,
    }

    impl Render for AgentShellProbe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(div().w(px(240.0)).h_full())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.agent.clone().into_any_element()),
                )
        }
    }

    fn agent_composer_bounds(
        state: &Entity<ClientState>,
        cx: &mut VisualTestContext,
    ) -> Bounds<gpui::Pixels> {
        cx.update(|_, cx| {
            state
                .read(cx)
                .text_edit_state()
                .layout(TextTarget::DetailPrompt)
                .map(|layout| layout.bounds())
        })
        .expect("the composer field cached its layout")
    }

    #[gpui::test]
    fn the_agent_composer_field_keeps_a_visible_width(cx: &mut gpui::TestAppContext) {
        use crate::views::AgentView;

        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.active_route = Route::Agent;
                state.standalone.session_id = Some("ses_live".to_string());
                state.standalone.session = Some(menu_session("ses_live", true));
                state.standalone.conversation = Conversation::for_session("ses_live");
                state.standalone.conversation.prompt_focused = true;
                state
            })
        });
        let view_state = state.clone();
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(1400.0), px(900.0)),
                    ))),
                    ..Default::default()
                },
                |window, cx| {
                    let agent = cx.new(|cx| AgentView::new(view_state, window, cx));
                    cx.new(|_cx| AgentShellProbe { agent })
                },
            )
            .expect("opening the agent window")
        });
        let cx = VisualTestContext::from_window(*window, cx).into_mut();
        for _ in 0..3 {
            cx.run_until_parked();
        }

        // Wide layout, docked session panel open (the default).
        let with_panel = agent_composer_bounds(&state, cx);
        assert!(
            with_panel.size.width > px(0.0),
            "the Agent composer field collapses beside the docked panel: {with_panel:?}"
        );
        assert!(with_panel.size.height > px(0.0));

        // Closing the panel gives the conversation the free width back, but
        // the field must still be measurable before and after the reflow.
        state.update(cx, |state, cx| {
            state.set_agent_sessions_panel_open(false);
            cx.notify();
        });
        cx.run_until_parked();
        let without_panel = agent_composer_bounds(&state, cx);
        assert!(
            without_panel.size.width > with_panel.size.width,
            "closing the panel widens the conversation: {with_panel:?} -> {without_panel:?}"
        );

        // A narrow window keeps a non-zero field even while the panel is an
        // overlay drawer.
        cx.simulate_resize(size(px(900.0), px(900.0)));
        state.update(cx, |state, cx| {
            state.set_agent_sessions_panel_open(true);
            cx.notify();
        });
        cx.run_until_parked();
        let narrow = agent_composer_bounds(&state, cx);
        assert!(
            narrow.size.width > px(0.0),
            "the Agent composer field collapses at a narrow width: {narrow:?}"
        );
        assert!(narrow.size.height > px(0.0));
    }

    #[gpui::test]
    fn the_exact_skills_command_opens_the_picker_without_sending(cx: &mut gpui::TestAppContext) {
        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_cx| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state
            })
        });

        state.update(cx, |state, cx| {
            state.active_route = Route::Agent;
            state.standalone.session_id = Some("ses_skills".to_string());
            state.standalone.conversation = Conversation::for_session("ses_skills");
            state.standalone.conversation.prompt_focused = true;
            state
                .standalone
                .conversation
                .prompt
                .set_value("/skills".to_string());
            state.send_detail_prompt(cx);
        });

        let mut prompted = false;
        while let Ok(command) = commands.try_recv() {
            if matches!(command, Command::Prompt { .. }) {
                prompted = true;
            }
        }
        assert!(!prompted, "/skills must never be sent to the agent");
        state.update(cx, |state, _cx| {
            assert_eq!(
                state
                    .standalone
                    .conversation
                    .picker
                    .open
                    .as_ref()
                    .map(|open| open.kind),
                Some(crate::conversation::PickerKind::Skills)
            );
        });
    }
    fn merged_task(id: u128, name: &str, status: TaskStatus, created_minutes: i64) -> Task {
        let mut task = task_with_root(id, None, None);
        task.name = name.to_string();
        task.status = status;
        task.created_at = Timestamp::now() + time::Duration::minutes(created_minutes);
        task
    }

    fn merged_permission() -> favetto_wire::model::AwaitingInputReason {
        favetto_wire::model::AwaitingInputReason {
            kind: favetto_wire::model::AwaitingInputKind::Permission,
            message: "Allow the deploy?".to_string(),
            request_id: Some("req-1".to_string()),
            options: vec!["Allow once".to_string(), "Reject".to_string()],
            allow_always: false,
            form: None,
        }
    }

    fn merged_state() -> ClientState {
        let mut state = test_state();
        let mut awaiting = merged_task(1, "repo:demo/awaiting", TaskStatus::AwaitingInput, -20);
        let base = Timestamp::now();
        awaiting.started_at = Some(base + time::Duration::minutes(-20));
        let mut failed = merged_task(2, "repo:demo/failed", TaskStatus::Failed, -15);
        failed.started_at = Some(base + time::Duration::minutes(-15));
        failed.finished_at = Some(base + time::Duration::minutes(-10));
        state.tasks = vec![
            awaiting,
            failed,
            merged_task(3, "repo:demo/older", TaskStatus::Succeeded, -8),
            merged_task(4, "repo:demo/newest", TaskStatus::Succeeded, -2),
        ];
        state.sessions = vec![AgentSessionInfo {
            id: "s1".to_string(),
            agent: "opencode".to_string(),
            backend: Default::default(),
            task_id: Some(uuid::Uuid::from_u128(1).to_string()),
            running: true,
            headless: true,
            session_id: None,
            title: Some("Live triage".to_string()),
            awaiting_input: Some(merged_permission()),
            activity: None,
            usage: None,
            load_state: Default::default(),
            load_error: None,
            config_options: Vec::new(),
            modes: None,
            auth: None,
            mcp: None,
        }];
        state.touch_snapshot();
        state
    }

    #[test]
    fn merged_inbox_pins_needs_you_first_and_renders_each_run_once() {
        let state = merged_state();
        let keys = state.inbox_visible_keys();
        assert_eq!(
            keys,
            vec![
                InboxKey::Task(uuid::Uuid::from_u128(1)),
                InboxKey::Task(uuid::Uuid::from_u128(2)),
                InboxKey::Task(uuid::Uuid::from_u128(4)),
                InboxKey::Task(uuid::Uuid::from_u128(3)),
            ]
        );
        assert_eq!(
            state.selected_inbox_key(),
            Some(InboxKey::Task(uuid::Uuid::from_u128(1)))
        );

        // The pinned rows are not repeated in the history below them.
        let history: Vec<_> = state.inbox_history().iter().map(|row| row.id).collect();
        assert_eq!(
            history,
            vec![uuid::Uuid::from_u128(4), uuid::Uuid::from_u128(3)]
        );
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "a run is rendered once");
    }

    #[test]
    fn merged_inbox_selection_crosses_from_needs_you_into_history() {
        let mut state = merged_state();
        let needs = state.inbox_rows().needs.len();
        assert_eq!(
            state.selected_inbox_key(),
            Some(InboxKey::Task(uuid::Uuid::from_u128(1)))
        );
        state.move_inbox_selection(needs as isize);
        assert_eq!(
            state.selected_inbox_key(),
            Some(InboxKey::Task(uuid::Uuid::from_u128(4)))
        );
        state.inbox_end();
        assert_eq!(
            state.selected_inbox_key(),
            Some(InboxKey::Task(uuid::Uuid::from_u128(3)))
        );
        state.inbox_home();
        assert_eq!(
            state.selected_inbox_key(),
            Some(InboxKey::Task(uuid::Uuid::from_u128(1)))
        );
    }

    #[test]
    fn a_status_filter_shows_one_flat_list_including_needs_you_rows() {
        let mut state = merged_state();
        state.set_tasks_filter(TaskFilter::Awaiting);
        assert_eq!(
            state.inbox_visible_keys(),
            vec![InboxKey::Task(uuid::Uuid::from_u128(1))]
        );
        assert_eq!(
            state
                .inbox_history()
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![uuid::Uuid::from_u128(1)],
            "a filtered list includes a row that is also in Needs you"
        );

        state.set_tasks_filter(TaskFilter::All);
        state
            .tasks_query_input_mut()
            .set_value("newest".to_string());
        assert_eq!(
            state.inbox_visible_keys(),
            vec![InboxKey::Task(uuid::Uuid::from_u128(4))]
        );
    }

    #[test]
    fn inbox_history_refreshes_after_the_initial_empty_snapshot_loads() {
        let mut state = test_state();
        // First render while the snapshot is still loading caches the empty
        // derivations at revision 0.
        assert!(state.inbox_rows().needs.is_empty());
        assert!(state.task_list().rows.is_empty());
        assert!(state.inbox_history().is_empty());

        // The snapshot arrives with succeeded runs plus every other status.
        let mut failed = merged_task(2, "repo:demo/failed", TaskStatus::Failed, -15);
        failed.finished_at = Some(Timestamp::now() + time::Duration::minutes(-10));
        state.tasks = vec![
            merged_task(1, "repo:demo/awaiting", TaskStatus::AwaitingInput, -20),
            failed,
            merged_task(3, "repo:demo/succeeded", TaskStatus::Succeeded, -8),
            merged_task(4, "repo:demo/running", TaskStatus::Running, -5),
            merged_task(5, "repo:demo/pending", TaskStatus::Pending, -3),
            merged_task(6, "repo:demo/cancelled", TaskStatus::Cancelled, -1),
        ];
        state.touch_snapshot();

        // Mirror the Inbox render order: inbox_rows, task_list, inbox_history.
        let rows = state.inbox_rows();
        let list = state.task_list();
        let history = state.inbox_history();
        let history_ids: Vec<_> = history.iter().map(|row| row.id).collect();
        assert_eq!(
            history_ids,
            vec![
                uuid::Uuid::from_u128(6),
                uuid::Uuid::from_u128(5),
                uuid::Uuid::from_u128(4),
                uuid::Uuid::from_u128(3),
            ],
            "succeeded and other non-needs runs must appear in history"
        );
        let pinned: HashSet<_> = rows
            .needs
            .iter()
            .filter_map(|row| row.key.task_id())
            .collect();
        let expected: Vec<_> = list
            .rows
            .iter()
            .map(|row| row.id)
            .filter(|id| !pinned.contains(id))
            .collect();
        assert_eq!(history_ids, expected);
        assert_eq!(history.len() + pinned.len(), list.rows.len());
    }

    #[test]
    fn inbox_history_tracks_filter_and_query_changes_after_a_cached_read() {
        let mut state = merged_state();
        let ids = |state: &ClientState| -> Vec<uuid::Uuid> {
            state.inbox_history().iter().map(|row| row.id).collect()
        };
        assert_eq!(
            ids(&state),
            vec![uuid::Uuid::from_u128(4), uuid::Uuid::from_u128(3)]
        );

        state.set_tasks_filter(TaskFilter::Awaiting);
        assert_eq!(ids(&state), vec![uuid::Uuid::from_u128(1)]);
        state.set_tasks_filter(TaskFilter::Failed);
        assert_eq!(ids(&state), vec![uuid::Uuid::from_u128(2)]);

        state.set_tasks_filter(TaskFilter::All);
        state
            .tasks_query_input_mut()
            .set_value("newest".to_string());
        assert_eq!(ids(&state), vec![uuid::Uuid::from_u128(4)]);
        assert_eq!(state.inbox_history().len(), state.task_list().rows.len());
    }

    #[test]
    fn merged_history_count_agrees_with_the_active_filter_after_dedupe() {
        let mut state = merged_state();
        let list = state.task_list();
        let rows = state.inbox_rows();
        let history = state.inbox_history();
        let pinned: HashSet<_> = rows
            .needs
            .iter()
            .filter_map(|row| row.key.task_id())
            .collect();
        assert_eq!(
            history.len(),
            list.counts[TaskFilter::All.index()] - pinned.len()
        );
        assert_eq!(history.len(), list.rows.len() - pinned.len());
        assert!(history
            .iter()
            .any(|row| row.status == TaskStatus::Succeeded));

        // A status filter flattens the list, so history matches the segment
        // count and includes rows that are also in Needs you.
        state.set_tasks_filter(TaskFilter::Awaiting);
        let list = state.task_list();
        let history = state.inbox_history();
        assert_eq!(history.len(), list.counts[TaskFilter::Awaiting.index()]);
        assert_eq!(history.len(), list.rows.len());
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn the_needs_you_lens_isolates_the_queue_and_clears_the_filter() {
        let mut state = merged_state();
        state.set_tasks_filter(TaskFilter::Failed);
        state.set_needs_lens(true);
        assert!(state.needs_lens());
        assert_eq!(state.tasks_filter(), TaskFilter::All);
        assert_eq!(
            state.inbox_visible_keys(),
            vec![
                InboxKey::Task(uuid::Uuid::from_u128(1)),
                InboxKey::Task(uuid::Uuid::from_u128(2)),
            ]
        );
        state.toggle_needs_lens();
        assert!(!state.needs_lens());
        assert_eq!(state.inbox_visible_keys().len(), 4);
    }

    fn diff_target(
        kind: favetto_wire::rpc::DiffTargetKind,
        name: &str,
        label: &str,
    ) -> favetto_wire::rpc::DiffTarget {
        let id = match kind {
            favetto_wire::rpc::DiffTargetKind::Worktree => {
                favetto_wire::rpc::DiffTargetId::Worktree {
                    path: format!("/code/{name}"),
                }
            }
            _ => favetto_wire::rpc::DiffTargetId::Ref {
                name: format!("refs/{name}"),
            },
        };
        favetto_wire::rpc::DiffTarget {
            id,
            kind,
            label: label.to_string(),
            commit: name.to_string(),
            short_commit: name.chars().take(7).collect(),
            branch: (kind == favetto_wire::rpc::DiffTargetKind::Worktree)
                .then(|| "main".to_string()),
            path: (kind == favetto_wire::rpc::DiffTargetKind::Worktree)
                .then(|| format!("/code/{name}")),
            dirty: kind == favetto_wire::rpc::DiffTargetKind::Worktree,
            unavailable: false,
            reason: None,
        }
    }

    fn diff_targets() -> favetto_wire::rpc::ReposDiffTargetsResult {
        favetto_wire::rpc::ReposDiffTargetsResult {
            repo: "favetto".to_string(),
            path: "/code/favetto".to_string(),
            available: true,
            reason: None,
            head: Some("1234567".to_string()),
            branch: Some("main".to_string()),
            targets: vec![
                diff_target(favetto_wire::rpc::DiffTargetKind::Worktree, "main", "main"),
                diff_target(
                    favetto_wire::rpc::DiffTargetKind::Branch,
                    "heads/main",
                    "main",
                ),
            ],
        }
    }

    fn diff_summary(revision: &str) -> favetto_wire::rpc::ReposDiffResult {
        favetto_wire::rpc::ReposDiffResult {
            repo: "favetto".to_string(),
            available: true,
            reason: None,
            revision: revision.to_string(),
            base: Some(diff_target(
                favetto_wire::rpc::DiffTargetKind::Branch,
                "heads/main",
                "main",
            )),
            compare: Some(diff_target(
                favetto_wire::rpc::DiffTargetKind::Worktree,
                "main",
                "main",
            )),
            files: vec![favetto_wire::rpc::DiffFileSummary {
                path: "src/main.rs".to_string(),
                old_path: None,
                status: favetto_wire::rpc::DiffStatus::Modified,
                binary: false,
                additions: 1,
                deletions: 1,
                mode_changed: false,
                non_utf8: false,
                symlink: false,
                submodule: false,
                truncated: false,
            }],
            additions: 1,
            deletions: 1,
            truncated: false,
        }
    }

    fn diff_file(
        revision: &str,
        added_lineno: u32,
        text: &str,
    ) -> favetto_wire::rpc::ReposDiffFileResult {
        favetto_wire::rpc::ReposDiffFileResult {
            repo: "favetto".to_string(),
            revision: revision.to_string(),
            path: "src/main.rs".to_string(),
            available: true,
            stale: false,
            reason: None,
            file: Some(favetto_wire::rpc::DiffFileSummary {
                path: "src/main.rs".to_string(),
                old_path: None,
                status: favetto_wire::rpc::DiffStatus::Modified,
                binary: false,
                additions: 1,
                deletions: 1,
                mode_changed: false,
                non_utf8: false,
                symlink: false,
                submodule: false,
                truncated: false,
            }),
            hunks: vec![favetto_wire::rpc::DiffHunk {
                old_start: 10,
                old_len: 2,
                new_start: 10,
                new_len: 3,
                section: None,
                lines: vec![
                    favetto_wire::rpc::DiffLine {
                        kind: favetto_wire::rpc::DiffLineKind::Context,
                        old_lineno: Some(10),
                        new_lineno: Some(10),
                        text: "fn main() {".to_string(),
                        no_newline: false,
                    },
                    favetto_wire::rpc::DiffLine {
                        kind: favetto_wire::rpc::DiffLineKind::Added,
                        old_lineno: None,
                        new_lineno: Some(added_lineno),
                        text: text.to_string(),
                        no_newline: false,
                    },
                ],
            }],
            crlf: false,
            truncated: false,
        }
    }

    #[gpui::test]
    fn repo_changed_refreshes_the_active_repos_changes_files_and_viewer(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::file_view::FileView;
        use crate::runtime::Update;
        use crate::sse::Push;

        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state.repos = vec![repo("favetto", true), repo("web", false)];
                state.active_repo = Some("favetto".to_string());
                state.navigate(Route::Changes);
                state
            })
        });
        // Initial Changes load from route entry.
        let Command::LoadDiffTargets { .. } = commands.try_recv().expect("initial targets command")
        else {
            panic!("expected the initial target discovery command");
        };

        // Load a plain-text file in the viewer so it is Ready without a
        // background highlight job.
        state.update(cx, |state, cx| {
            state.open_file_viewer("favetto", "notes.txt", cx);
        });
        let Command::LoadRepoFile { request } = commands.try_recv().expect("open viewer command")
        else {
            panic!("expected the initial repo file read");
        };
        let initial_request_id = request.request_id;
        state.update(cx, |state, cx| {
            state.apply(
                Update::RepoFileLoaded {
                    request,
                    result: Ok(Box::new(favetto_wire::rpc::ReposReadFileResult {
                        repo: "favetto".to_string(),
                        path: "notes.txt".to_string(),
                        available: true,
                        status: favetto_wire::rpc::RepoFileStatus::Ok,
                        reason: None,
                        content: "old\n".to_string(),
                        truncated: false,
                        bytes: 4,
                    })),
                },
                cx,
            );
        });
        state.read_with(cx, |state, _| {
            assert!(matches!(state.file_view().view(), FileView::Ready { .. }));
            assert_eq!(state.file_view().content(), Some("old\n"));
        });
        state.update(cx, |state, _| {
            state.files_panel_open = true;
        });
        assert!(commands.try_recv().is_err());

        // A push for another repo or the global view is ignored.
        state.update(cx, |state, cx| {
            state.apply(
                Update::Push(Box::new(Push::RepoChanged {
                    repo: "web".to_string(),
                })),
                cx,
            );
        });
        assert!(commands.try_recv().is_err());

        // A matching push coalesces into a Changes refresh, a Files refresh and
        // an in-place viewer reload.
        state.update(cx, |state, cx| {
            state.apply(
                Update::Push(Box::new(Push::RepoChanged {
                    repo: "favetto".to_string(),
                })),
                cx,
            );
        });
        let mut saw_files = false;
        let mut saw_targets = false;
        let mut viewer_request = None;
        while let Ok(command) = commands.try_recv() {
            match command {
                Command::LoadRepoFiles { repo, .. } => {
                    assert_eq!(repo, "favetto");
                    saw_files = true;
                }
                Command::LoadDiffTargets { request } => {
                    assert_eq!(request.repo, "favetto");
                    saw_targets = true;
                }
                Command::LoadRepoFile { request } => viewer_request = Some(request),
                other => panic!("unexpected command after repo.changed: {other:?}"),
            }
        }
        assert!(saw_files, "open Files panel should refresh");
        assert!(saw_targets, "Changes surface should refresh");
        let viewer_request = viewer_request.expect("open viewer should refresh");
        assert!(viewer_request.request_id > initial_request_id);

        // The previous content stays visible while the live reload is in flight.
        state.read_with(cx, |state, _| {
            assert!(matches!(state.file_view().view(), FileView::Ready { .. }));
            assert_eq!(state.file_view().content(), Some("old\n"));
        });
        state.update(cx, |state, cx| {
            state.apply(
                Update::RepoFileLoaded {
                    request: viewer_request,
                    result: Ok(Box::new(favetto_wire::rpc::ReposReadFileResult {
                        repo: "favetto".to_string(),
                        path: "notes.txt".to_string(),
                        available: true,
                        status: favetto_wire::rpc::RepoFileStatus::Ok,
                        reason: None,
                        content: "new\n".to_string(),
                        truncated: false,
                        bytes: 4,
                    })),
                },
                cx,
            );
        });
        state.read_with(cx, |state, _| {
            assert_eq!(state.file_view().content(), Some("new\n"));
        });

        // Global view ignores every repo.changed push.
        state.update(cx, |state, _| {
            state.active_repo = None;
        });
        while commands.try_recv().is_ok() {}
        state.update(cx, |state, cx| {
            state.apply(
                Update::Push(Box::new(Push::RepoChanged {
                    repo: "favetto".to_string(),
                })),
                cx,
            );
        });
        assert!(commands.try_recv().is_err());
    }

    #[gpui::test]
    fn changes_loads_targets_the_summary_and_a_file_then_refreshes_the_revision(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::runtime::Update;

        let (runtime, commands) = Runtime::test_handle();
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut state = test_state();
                state.runtime = Some(runtime);
                state.repos = vec![repo("favetto", true)];
                state.active_repo = Some("favetto".to_string());
                state.navigate(Route::Changes);
                state
            })
        });

        let Command::LoadDiffTargets { request } = commands.try_recv().expect("targets command")
        else {
            panic!("expected the target discovery command");
        };
        assert_eq!(request.repo, "favetto");
        state.update(cx, |state, cx| {
            state.apply(
                Update::DiffTargetsLoaded {
                    request,
                    result: Ok(diff_targets()),
                },
                cx,
            );
        });

        let Command::LoadRepoDiff { request, .. } = commands.try_recv().expect("summary command")
        else {
            panic!("expected the comparison command");
        };
        assert_eq!(
            request.selection.base,
            favetto_wire::rpc::DiffTargetId::Ref {
                name: "refs/heads/main".to_string()
            }
        );
        state.update(cx, |state, cx| {
            state.apply(
                Update::DiffSummaryLoaded {
                    request,
                    result: Ok(Box::new(diff_summary("r1"))),
                },
                cx,
            );
        });

        let Command::LoadRepoDiffFile { request, .. } = commands.try_recv().expect("file command")
        else {
            panic!("expected the lazy file command");
        };
        assert_eq!(request.path, "src/main.rs");
        state.update(cx, |state, cx| {
            state.apply(
                Update::DiffFileLoaded {
                    request,
                    result: Ok(diff_file("r1", 11, "    let x = 1;")),
                },
                cx,
            );
        });

        let (revision, numbers) = cx.update(|cx| {
            let state = state.read(cx);
            let document = state.diff().file_document().expect("document");
            (
                state.diff().revision().map(str::to_string),
                document
                    .lines
                    .iter()
                    .filter_map(|line| line.number)
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(revision.as_deref(), Some("r1"));
        assert_eq!(numbers, vec![10, 11]);

        // A worktree edit changes the revision; Refresh re-lists targets and
        // loads the new file instead of mixing hunks from the old state.
        state.update(cx, |state, cx| {
            state.refresh_diff();
            cx.notify();
        });
        let Command::LoadDiffTargets { request } = commands.try_recv().expect("refresh targets")
        else {
            panic!("expected a refreshed target discovery");
        };
        state.update(cx, |state, cx| {
            state.apply(
                Update::DiffTargetsLoaded {
                    request,
                    result: Ok(diff_targets()),
                },
                cx,
            );
        });
        let Command::LoadRepoDiff { request, .. } = commands.try_recv().expect("refresh summary")
        else {
            panic!("expected a refreshed comparison");
        };
        state.update(cx, |state, cx| {
            state.apply(
                Update::DiffSummaryLoaded {
                    request,
                    result: Ok(Box::new(diff_summary("r2"))),
                },
                cx,
            );
        });
        let Command::LoadRepoDiffFile { request, .. } = commands.try_recv().expect("refresh file")
        else {
            panic!("expected a refreshed file read");
        };
        state.update(cx, |state, cx| {
            state.apply(
                Update::DiffFileLoaded {
                    request,
                    result: Ok(diff_file("r2", 12, "    let x = 2;")),
                },
                cx,
            );
        });
        let (revision, numbers) = cx.update(|cx| {
            let state = state.read(cx);
            let document = state.diff().file_document().expect("document");
            (
                state.diff().revision().map(str::to_string),
                document
                    .lines
                    .iter()
                    .filter_map(|line| line.number)
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(revision.as_deref(), Some("r2"));
        assert_eq!(
            numbers,
            vec![10, 12],
            "the refreshed hunks carry the new worktree line number"
        );
    }
    #[gpui::test]
    fn editor_settings_save_to_gpui_toml_and_invalid_values_keep_the_live_config(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "favetto-gpui-editor-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let config_path = dir.join("gpui.toml");
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));

        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.config.config_path = config_path.clone();
                let editor = crate::config::EditorConfig {
                    font_family: "DejaVu Sans Mono".to_string(),
                    font_size: 16.0,
                };
                state.config.editor = editor.clone();
                state.settings.set_editor(&editor);
                state
                    .settings
                    .editor_text_input_mut(crate::settings::EditorField::FontSize)
                    .set_value("18".to_string());
                state
                    .settings
                    .editor_text_input_mut(crate::settings::EditorField::FontFamily)
                    .set_value("Liberation Mono".to_string());
                state.save_editor_settings(cx);
            });
        });
        let loaded = crate::config::load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(loaded.editor.font_family, "Liberation Mono");
        assert_eq!(loaded.editor.font_size, 18.0);

        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state
                    .settings
                    .editor_text_input_mut(crate::settings::EditorField::FontSize)
                    .set_value("999".to_string());
                state.save_editor_settings(cx);
                assert_eq!(state.editor_config().font_size, 18.0);
                assert_eq!(state.editor_config().font_family, "Liberation Mono");
                assert!(state
                    .settings()
                    .editor_error()
                    .is_some_and(|error| error.contains("between 8 and 32")));
            });
        });
        let loaded = crate::config::load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(loaded.editor.font_size, 18.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn terminal_settings_save_to_gpui_toml_and_invalid_values_keep_the_live_config(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "favetto-gpui-terminal-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let config_path = dir.join("gpui.toml");
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));

        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.config.config_path = config_path.clone();
                let terminal = crate::config::TerminalConfig {
                    font_family: "DejaVu Sans Mono".to_string(),
                    font_size: 16.0,
                    shell: None,
                    args: Vec::new(),
                };
                state.config.terminal = terminal.clone();
                state.settings.set_terminal(&terminal);
                state
                    .settings
                    .terminal_text_input_mut(crate::settings::TerminalField::FontSize)
                    .set_value("18".to_string());
                state.save_terminal_settings(cx);
            });
        });
        let loaded = crate::config::load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(loaded.terminal.font_family, "DejaVu Sans Mono");
        assert_eq!(loaded.terminal.font_size, 18.0);

        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state
                    .settings
                    .terminal_text_input_mut(crate::settings::TerminalField::FontSize)
                    .set_value("999".to_string());
                state.save_terminal_settings(cx);
                assert_eq!(state.terminal_config().font_size, 18.0);
                assert!(state
                    .settings()
                    .terminal_error()
                    .is_some_and(|error| error.contains("between 8 and 32")));
            });
        });
        let loaded = crate::config::load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(loaded.terminal.font_size, 18.0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
