//! The local terminal model: open state, sizing, tabs and their cwd rule.
//!
//! This slice has no shell UI (that is C2). It intentionally keeps the model
//! independent of the active-repo resolver: a new tab accepts an already
//! resolved checkout path and either uses exactly that local directory or
//! fails with a typed error. There is no daemon/process/`$HOME` fallback.
#![allow(dead_code)] // Consumed by the terminal panel in C2; headlessly tested here.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::TermMode;

use crate::terminal_runtime::{TerminalRuntimeError, TerminalSession, TerminalSize, TerminalTerm};

/// Default height of the bottom dock, matching the workspace token in the
/// design note. C2 owns the final geometry clamp.
pub const TERMINAL_PANEL_DEFAULT_HEIGHT: f32 = 280.0;
pub const TERMINAL_PANEL_MIN_HEIGHT: f32 = 120.0;

/// A stable, monotonic tab id. Labels are derived from it, so closing a tab
/// never lets a later tab reuse the same number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TerminalId(u64);

impl TerminalId {
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TerminalId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Terminal {}", self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalStatus {
    Starting,
    Running,
    Exited(i32),
    Failed(String),
}

impl TerminalStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Exited(_) | Self::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TerminalError {
    #[error("no active checkout")]
    NoActiveCheckout,
    #[error("checkout path is not a local directory: {}", .0.display())]
    CwdNotLocal(PathBuf),
    #[error("failed to start the shell: {0}")]
    Spawn(String),
}

/// Validate the checkout a new tab would use.
///
/// `None` is a deliberate "no active checkout" state, not an invitation to use
/// the process directory. A path that is not a directory (missing, a file, or a
/// daemon-host path that is not local) is rejected before any process exists.
pub fn resolve_cwd(checkout: Option<&Path>) -> Result<PathBuf, TerminalError> {
    let path = checkout.ok_or(TerminalError::NoActiveCheckout)?;
    if !path.is_dir() {
        return Err(TerminalError::CwdNotLocal(path.to_path_buf()));
    }
    Ok(path.to_path_buf())
}

/// One terminal tab. Its cwd is frozen when the tab is created; a later active
/// repo change only affects tabs opened after it.
pub struct TerminalTab {
    id: TerminalId,
    cwd: PathBuf,
    status: TerminalStatus,
    title: Option<String>,
    session: Option<TerminalSession>,
}

impl TerminalTab {
    fn pending(id: TerminalId, cwd: PathBuf) -> Self {
        Self {
            id,
            cwd,
            status: TerminalStatus::Starting,
            title: None,
            session: None,
        }
    }

    fn spawn(id: TerminalId, cwd: PathBuf, size: TerminalSize) -> Result<Self, TerminalError> {
        let session = TerminalSession::spawn(&cwd, size).map_err(|error| match error {
            TerminalRuntimeError::CwdNotLocal(path) => TerminalError::CwdNotLocal(path),
            error => TerminalError::Spawn(error.to_string()),
        })?;
        Ok(Self {
            id,
            cwd,
            status: TerminalStatus::Running,
            title: None,
            session: Some(session),
        })
    }

    pub fn id(&self) -> TerminalId {
        self.id
    }

    pub fn label(&self) -> String {
        self.id.to_string()
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn status(&self) -> &TerminalStatus {
        &self.status
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn session(&self) -> Option<&TerminalSession> {
        self.session.as_ref()
    }

    pub(crate) fn term(&self) -> Option<&Arc<FairMutex<TerminalTerm>>> {
        self.session.as_ref().map(TerminalSession::term)
    }

    pub fn mode(&self) -> TermMode {
        self.session
            .as_ref()
            .map(TerminalSession::mode)
            .unwrap_or_default()
    }

    /// Send shell input. Returns `false` once the shell is gone.
    pub fn write(&self, bytes: Vec<u8>) -> bool {
        match self.session.as_ref().filter(|_| self.status.is_running()) {
            Some(session) => {
                session.write(bytes);
                true
            }
            None => false,
        }
    }

    pub fn write_str(&self, text: &str) -> bool {
        self.write(text.as_bytes().to_vec())
    }

    pub fn resize(&self, size: TerminalSize) -> bool {
        match self.session.as_ref().filter(|_| self.status.is_running()) {
            Some(session) => session.resize(size),
            None => false,
        }
    }

    /// Drain emulator events into the tab. Returns whether anything visible
    /// changed, including coalesced output that only needs a repaint.
    pub fn poll_events(&mut self) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let events = session.drain_events();
        let mut changed = session.take_wakeup();

        for event in events {
            match event {
                crate::terminal_runtime::TerminalEvent::Title(title) => {
                    self.title = Some(title);
                    changed = true;
                }
                crate::terminal_runtime::TerminalEvent::ResetTitle => {
                    if self.title.take().is_some() {
                        changed = true;
                    }
                }
                crate::terminal_runtime::TerminalEvent::Exited(code) => {
                    self.status = TerminalStatus::Exited(code);
                    changed = true;
                }
                crate::terminal_runtime::TerminalEvent::Exit => {
                    if !self.status.is_finished() {
                        self.status = TerminalStatus::Exited(0);
                        changed = true;
                    }
                }
                crate::terminal_runtime::TerminalEvent::Bell => {}
            }
        }

        changed
    }

    /// Kill and reap this tab's process group, then mark it finished.
    pub fn shutdown(&mut self) {
        if let Some(mut session) = self.session.take() {
            session.shutdown();
        }
        if !self.status.is_finished() {
            self.status = TerminalStatus::Exited(-1);
        }
    }
}

/// The bottom panel's session-scoped model.
pub struct TerminalPanel {
    open: bool,
    height: f32,
    tabs: Vec<TerminalTab>,
    active: Option<TerminalId>,
    next_id: u64,
}

impl Default for TerminalPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalPanel {
    pub fn new() -> Self {
        Self {
            open: false,
            height: TERMINAL_PANEL_DEFAULT_HEIGHT,
            tabs: Vec::new(),
            active: None,
            next_id: 1,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    pub fn set_height(&mut self, height: f32) {
        self.height = if height.is_finite() {
            height.max(TERMINAL_PANEL_MIN_HEIGHT)
        } else {
            TERMINAL_PANEL_MIN_HEIGHT
        };
    }

    pub fn show(&mut self) {
        self.open = true;
    }

    /// Hiding only changes visibility; tabs and their shells stay alive.
    pub fn hide(&mut self) {
        self.open = false;
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub fn tabs(&self) -> &[TerminalTab] {
        &self.tabs
    }

    pub fn active_id(&self) -> Option<TerminalId> {
        self.active
    }

    pub fn active_tab(&self) -> Option<&TerminalTab> {
        self.active
            .and_then(|id| self.tabs.iter().find(|tab| tab.id() == id))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TerminalTab> {
        let id = self.active?;
        self.tabs.iter_mut().find(|tab| tab.id() == id)
    }

    pub fn select(&mut self, id: TerminalId) -> bool {
        if self.tabs.iter().any(|tab| tab.id() == id) {
            self.active = Some(id);
            true
        } else {
            false
        }
    }

    /// Move the selection one tab to the right, wrapping at the end.
    pub fn select_next(&mut self) -> bool {
        self.select_by_delta(1)
    }

    /// Move the selection one tab to the left, wrapping at the start.
    pub fn select_prev(&mut self) -> bool {
        self.select_by_delta(-1)
    }

    fn select_by_delta(&mut self, delta: isize) -> bool {
        if self.tabs.len() < 2 {
            return false;
        }
        let Some(active) = self
            .active
            .and_then(|id| self.tabs.iter().position(|tab| tab.id() == id))
        else {
            return false;
        };
        let len = self.tabs.len() as isize;
        let next = (active as isize + delta).rem_euclid(len) as usize;
        self.active = Some(self.tabs[next].id());
        true
    }

    /// The zero-based position of the active tab.
    pub fn active_index(&self) -> Option<usize> {
        let active = self.active?;
        self.tabs.iter().position(|tab| tab.id() == active)
    }

    /// Open a tab in `checkout`. Nothing is spawned and no tab is added unless
    /// the checkout is a local directory.
    pub fn open_tab(&mut self, checkout: Option<&Path>) -> Result<TerminalId, TerminalError> {
        self.open_tab_with_size(checkout, TerminalSize::default())
    }

    pub fn open_tab_with_size(
        &mut self,
        checkout: Option<&Path>,
        size: TerminalSize,
    ) -> Result<TerminalId, TerminalError> {
        let cwd = resolve_cwd(checkout)?;
        let id = TerminalId(self.next_id);
        let tab = TerminalTab::spawn(id, cwd, size)?;
        self.next_id = self.next_id.saturating_add(1);
        self.tabs.push(tab);
        self.active = Some(id);
        self.open = true;
        Ok(id)
    }

    /// Close `id`, killing and reaping its process group. Closing the last tab
    /// hides the panel. The active selection moves to the tab now at the same
    /// position (the next one), or the last tab when the closed tab was last.
    pub fn close_tab(&mut self, id: TerminalId) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.id() == id) else {
            return false;
        };

        let mut tab = self.tabs.remove(index);
        tab.shutdown();

        if self.tabs.is_empty() {
            self.active = None;
            self.open = false;
            return true;
        }

        if self.active == Some(id) || self.active.is_none() {
            let next_index = index.min(self.tabs.len() - 1);
            self.active = Some(self.tabs[next_index].id());
        }

        true
    }

    pub fn close_active(&mut self) -> bool {
        self.active.map(|id| self.close_tab(id)).unwrap_or(false)
    }

    /// Quit the panel's runtimes without leaving shells or zombies behind.
    pub fn shutdown(&mut self) {
        for tab in &mut self.tabs {
            tab.shutdown();
        }
        self.tabs.clear();
        self.active = None;
        self.open = false;
    }

    /// Drain every tab's emulator events. Returns whether a repaint is needed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for tab in &mut self.tabs {
            changed = tab.poll_events() || changed;
        }
        changed
    }

    #[cfg(test)]
    fn open_detached(&mut self, cwd: PathBuf) -> TerminalId {
        let id = TerminalId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.tabs.push(TerminalTab::pending(id, cwd));
        self.active = Some(id);
        self.open = true;
        id
    }
}

impl Drop for TerminalPanel {
    fn drop(&mut self) {
        for tab in &mut self.tabs {
            tab.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detached_panel() -> TerminalPanel {
        TerminalPanel::new()
    }

    #[test]
    fn labels_are_monotonic_and_never_reused() {
        let mut panel = detached_panel();
        let first = panel.open_detached(PathBuf::from("/checkout/one"));
        let second = panel.open_detached(PathBuf::from("/checkout/two"));
        assert_eq!(panel.tabs()[0].label(), "Terminal 1");
        assert_eq!(panel.tabs()[1].label(), "Terminal 2");

        assert!(panel.close_tab(first));
        let third = panel.open_detached(PathBuf::from("/checkout/three"));
        assert_eq!(third.get(), 3);
        assert_eq!(panel.tabs()[1].label(), "Terminal 3");
        assert_ne!(second, third);
    }

    #[test]
    fn closing_the_active_tab_selects_the_next_then_the_last() {
        let mut panel = detached_panel();
        let first = panel.open_detached(PathBuf::from("/checkout/one"));
        let second = panel.open_detached(PathBuf::from("/checkout/two"));
        let third = panel.open_detached(PathBuf::from("/checkout/three"));

        assert!(panel.select(second));
        assert!(panel.close_tab(second));
        assert_eq!(panel.active_id(), Some(third));

        assert!(panel.close_tab(third));
        assert_eq!(panel.active_id(), Some(first));
    }

    #[test]
    fn tab_selection_wraps_in_both_directions() {
        let mut panel = detached_panel();
        let first = panel.open_detached(PathBuf::from("/checkout/one"));
        let second = panel.open_detached(PathBuf::from("/checkout/two"));
        let third = panel.open_detached(PathBuf::from("/checkout/three"));

        assert_eq!(panel.active_id(), Some(third));
        assert!(panel.select_next());
        assert_eq!(panel.active_id(), Some(first));
        assert!(panel.select_prev());
        assert_eq!(panel.active_id(), Some(third));
        assert!(panel.select(first));
        assert_eq!(panel.active_index(), Some(0));
        assert!(panel.select_next());
        assert_eq!(panel.active_id(), Some(second));
    }

    #[test]
    fn a_single_tab_has_nowhere_to_switch() {
        let mut panel = detached_panel();
        panel.open_detached(PathBuf::from("/checkout/one"));
        assert!(!panel.select_next());
        assert!(!panel.select_prev());
    }

    #[test]
    fn closing_an_inactive_tab_keeps_the_selection() {
        let mut panel = detached_panel();
        let first = panel.open_detached(PathBuf::from("/checkout/one"));
        let second = panel.open_detached(PathBuf::from("/checkout/two"));
        assert_eq!(panel.active_id(), Some(second));

        assert!(panel.close_tab(first));
        assert_eq!(panel.active_id(), Some(second));
        assert_eq!(panel.tabs().len(), 1);
    }

    #[test]
    fn closing_the_last_tab_hides_the_panel_without_hiding_killing() {
        let mut panel = detached_panel();
        let only = panel.open_detached(PathBuf::from("/checkout/one"));
        assert!(panel.is_open());

        panel.hide();
        assert!(!panel.is_open());
        assert_eq!(panel.tabs().len(), 1);

        panel.show();
        assert!(panel.close_tab(only));
        assert!(!panel.is_open());
        assert!(panel.tabs().is_empty());
        assert_eq!(panel.active_id(), None);
    }

    #[test]
    fn new_tabs_require_a_local_checkout() {
        let mut panel = detached_panel();
        assert_eq!(panel.open_tab(None), Err(TerminalError::NoActiveCheckout));
        assert!(panel.tabs().is_empty());

        let missing = std::env::temp_dir().join("favetto-terminal-no-checkout");
        let _ = std::fs::remove_dir_all(&missing);
        assert_eq!(
            panel.open_tab(Some(&missing)),
            Err(TerminalError::CwdNotLocal(missing))
        );
        assert!(panel.tabs().is_empty());
        assert!(!panel.is_open());

        let file = std::env::temp_dir().join("favetto-terminal-not-a-directory");
        std::fs::write(&file, b"not a directory").expect("write temp file");
        let expected = file.clone();
        assert_eq!(
            panel.open_tab(Some(&file)),
            Err(TerminalError::CwdNotLocal(expected))
        );
        let _ = std::fs::remove_file(&file);
        assert!(panel.tabs().is_empty());
    }

    #[test]
    fn existing_tabs_keep_their_cwd_when_another_checkout_is_opened() {
        let mut panel = detached_panel();
        let first = panel.open_detached(PathBuf::from("/checkout/one"));
        let second = panel.open_detached(PathBuf::from("/checkout/two"));

        let first_tab = panel.tabs().iter().find(|tab| tab.id() == first).unwrap();
        let second_tab = panel.tabs().iter().find(|tab| tab.id() == second).unwrap();
        assert_eq!(first_tab.cwd(), Path::new("/checkout/one"));
        assert_eq!(second_tab.cwd(), Path::new("/checkout/two"));
    }

    #[test]
    fn resolve_cwd_accepts_a_local_directory_and_returns_it_unchanged() {
        let dir = std::env::temp_dir();
        assert_eq!(resolve_cwd(Some(&dir)).expect("temp dir is local"), dir);
    }

    #[test]
    fn height_is_clamped_and_never_non_finite() {
        let mut panel = TerminalPanel::new();
        assert_eq!(panel.height(), TERMINAL_PANEL_DEFAULT_HEIGHT);
        panel.set_height(1.0);
        assert_eq!(panel.height(), TERMINAL_PANEL_MIN_HEIGHT);
        panel.set_height(f32::NAN);
        assert_eq!(panel.height(), TERMINAL_PANEL_MIN_HEIGHT);
        panel.set_height(420.0);
        assert_eq!(panel.height(), 420.0);
    }
}
