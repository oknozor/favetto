//! Route views. Each surface is its own GPUI entity so later steps can add
//! local state (filters, tabs, scroll position) without touching the shell.
//!
//! Step 03 ships the navigation frame and intentional empty states; rows,
//! live feeds and forms arrive in the surfaces' own steps (docs §5).

pub mod agent;
pub mod catalog;
pub mod conversation;
pub mod detail;
pub mod diff;
// The read-only document view serves a future Files preview too; not every
// constructor and selection accessor is consumed yet.
#[allow(dead_code)]
pub mod document;
pub mod file_viewer;
pub mod files;
pub mod inbox;
pub(crate) mod markdown;
pub mod schedules;
pub mod settings;
pub(crate) mod split_diff;
pub mod terminal;
pub mod workflows;

pub use agent::AgentView;
pub use catalog::CatalogView;
pub use detail::DetailView;
pub use diff::DiffView;
#[allow(unused_imports)] // Consumed by the Changes surface (#633).
pub use document::DocumentView;
pub use file_viewer::FileViewerView;
pub use files::FilesView;
pub use inbox::InboxView;
pub use schedules::SchedulesView;
pub use settings::SettingsView;
pub use terminal::TerminalView;
pub use workflows::WorkflowsView;
