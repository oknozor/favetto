//! The local PTY/VTE runtime behind a terminal tab.
//!
//! Each tab owns one [`TerminalSession`]: an `alacritty_terminal` emulator, a
//! pseudoterminal and the event-loop thread that feeds one into the other.
//! The session is local to this process on purpose; there is no daemon path or
//! remote shell fallback here.
#![allow(dead_code)] // Consumed by the terminal panel in C2; headlessly tested here.

use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg, State};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode, MIN_COLUMNS, MIN_SCREEN_LINES};
use alacritty_terminal::tty::{self, Options, Pty, Shell};

/// Initial and resize dimensions for a terminal tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: usize,
    pub screen_lines: usize,
}

impl TerminalSize {
    pub const DEFAULT_COLUMNS: usize = 80;
    pub const DEFAULT_SCREEN_LINES: usize = 24;

    pub fn new(columns: usize, screen_lines: usize) -> Self {
        Self {
            columns: columns.max(MIN_COLUMNS),
            screen_lines: screen_lines.max(MIN_SCREEN_LINES),
        }
    }

    fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.screen_lines.min(u16::MAX as usize) as u16,
            num_cols: self.columns.min(u16::MAX as usize) as u16,
            cell_width: 8,
            cell_height: 16,
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::new(Self::DEFAULT_COLUMNS, Self::DEFAULT_SCREEN_LINES)
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Events a tab consumes from the emulator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    Title(String),
    ResetTitle,
    Exited(i32),
    Exit,
    Bell,
}

#[derive(Debug, thiserror::Error)]
pub enum TerminalRuntimeError {
    #[error("terminal working directory is not a local directory: {}", .0.display())]
    CwdNotLocal(PathBuf),
    #[error("failed to start the shell: {0}")]
    Spawn(#[source] io::Error),
}

/// Routes emulator events to the tab and replies the VTE requires back to the
/// PTY (for example a device-attributes response).
#[derive(Clone)]
pub(crate) struct EventProxy {
    events: Sender<TerminalEvent>,
    writer: Arc<Mutex<Option<EventLoopSender>>>,
    wakeup: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => {
                let _ = self.events.send(TerminalEvent::Title(title));
            }
            Event::ResetTitle => {
                let _ = self.events.send(TerminalEvent::ResetTitle);
            }
            Event::ChildExit(status) => {
                self.exited.store(true, Ordering::Release);
                let _ = self
                    .events
                    .send(TerminalEvent::Exited(status.code().unwrap_or(-1)));
            }
            Event::Exit => {
                let _ = self.events.send(TerminalEvent::Exit);
            }
            Event::Bell => {
                let _ = self.events.send(TerminalEvent::Bell);
            }
            Event::Wakeup => {
                self.wakeup.store(true, Ordering::Release);
            }
            Event::PtyWrite(text) => {
                if let Some(writer) = self.writer.lock().ok().as_deref().and_then(Option::as_ref) {
                    let _ = writer.send(Msg::Input(Cow::Owned(text.into_bytes())));
                }
            }
            // OSC 52 is disabled, so clipboard and colour replies never need a
            // visible surface in this slice.
            Event::ClipboardStore(..)
            | Event::ClipboardLoad(..)
            | Event::ColorRequest(..)
            | Event::TextAreaSizeRequest(..)
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange => {}
        }
    }
}

pub(crate) type TerminalTerm = Term<EventProxy>;
type EventLoopHandle = JoinHandle<(EventLoop<Pty, EventProxy>, State)>;

/// One spawned shell, its emulator and its event loop.
pub struct TerminalSession {
    term: Arc<FairMutex<TerminalTerm>>,
    writer: EventLoopSender,
    events: Receiver<TerminalEvent>,
    wakeup: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    handle: Option<EventLoopHandle>,
    #[cfg(unix)]
    child_pid: u32,
}

impl TerminalSession {
    /// Spawn the user's shell in `cwd`.
    ///
    /// `cwd` was already resolved by the panel, but it is checked again here so
    /// a checkout that vanished between the model check and the spawn cannot
    /// let the child start in the process directory.
    pub fn spawn(cwd: &Path, size: TerminalSize) -> Result<Self, TerminalRuntimeError> {
        Self::spawn_inner(cwd, size, shell())
    }

    fn spawn_inner(
        cwd: &Path,
        size: TerminalSize,
        shell: Option<Shell>,
    ) -> Result<Self, TerminalRuntimeError> {
        if !cwd.is_dir() {
            return Err(TerminalRuntimeError::CwdNotLocal(cwd.to_path_buf()));
        }

        let (event_tx, event_rx) = mpsc::channel();
        let wakeup = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let writer_slot = Arc::new(Mutex::new(None));
        let proxy = EventProxy {
            events: event_tx,
            writer: writer_slot.clone(),
            wakeup: wakeup.clone(),
            exited: exited.clone(),
        };

        let term = Arc::new(FairMutex::new(Term::new(
            term_config(),
            &size,
            proxy.clone(),
        )));

        let mut env = std::collections::HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        env.insert("TERM_PROGRAM".to_string(), "favetto".to_string());

        let options = Options {
            shell,
            working_directory: Some(cwd.to_path_buf()),
            drain_on_exit: true,
            env,
            #[cfg(target_os = "windows")]
            escape_args: false,
        };

        let pty = tty::new(&options, size.window_size(), 0).map_err(TerminalRuntimeError::Spawn)?;

        #[cfg(unix)]
        let child_pid = pty.child().id();

        let event_loop = EventLoop::new(term.clone(), proxy, pty, true, false)
            .map_err(TerminalRuntimeError::Spawn)?;
        let writer = event_loop.channel();
        if let Ok(mut slot) = writer_slot.lock() {
            *slot = Some(writer.clone());
        }
        let handle = event_loop.spawn();

        Ok(Self {
            term,
            writer,
            events: event_rx,
            wakeup,
            exited,
            handle: Some(handle),
            #[cfg(unix)]
            child_pid,
        })
    }

    /// The emulator grid, locked by the caller for rendering or inspection.
    pub(crate) fn term(&self) -> &Arc<FairMutex<TerminalTerm>> {
        &self.term
    }

    /// Current input modes (application cursor, bracketed paste, …).
    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let _ = self.writer.send(Msg::Input(bytes.into()));
    }

    pub fn write_str(&self, text: &str) {
        self.write(Cow::Owned(text.as_bytes().to_vec()));
    }

    /// Resize both the grid and the PTY.
    pub fn resize(&self, size: TerminalSize) -> bool {
        self.term.lock().resize(size);
        self.writer.send(Msg::Resize(size.window_size())).is_ok()
    }

    /// Whether the UI should repaint. Coalesces all output since the last call.
    pub fn take_wakeup(&self) -> bool {
        self.wakeup.swap(false, Ordering::AcqRel)
    }

    pub fn try_next_event(&self) -> Option<TerminalEvent> {
        self.events.try_recv().ok()
    }

    pub fn drain_events(&self) -> Vec<TerminalEvent> {
        self.events.try_iter().collect()
    }

    pub fn child_pid(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            Some(self.child_pid)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Terminate the shell's process group, stop the event loop and reap the
    /// child. Safe to call more than once; [`Drop`] calls it as a fallback.
    pub fn shutdown(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };

        #[cfg(unix)]
        if !self.exited.load(Ordering::Acquire) {
            // The child is a session/process-group leader (alacritty calls
            // `setsid` before exec), so a negative pid reaches its descendants.
            // Skip this once it has exited: its pid may already be reused.
            let _ = unsafe { libc::kill(-(self.child_pid as i32), libc::SIGHUP) };
        }

        let _ = self.writer.send(Msg::Shutdown);
        // The returned event loop owns the Pty; dropping it sends the final
        // hangup and `Child::wait()` reaps the direct child.
        let _ = handle.join();
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn term_config() -> Config {
    Config {
        scrolling_history: 10_000,
        osc52: Osc52::Disabled,
        kitty_keyboard: false,
        ..Config::default()
    }
}

/// `$SHELL` is a path, never a shell-split command line. When it is unset or
/// not valid UTF-8, alacritty's platform default (the passwd shell on Unix) is
/// used instead.
fn shell() -> Option<Shell> {
    std::env::var_os("SHELL")
        .and_then(|value| value.to_str().map(str::to_owned))
        .filter(|value| !value.trim().is_empty())
        .map(|program| Shell::new(program, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_has_a_usable_minimum() {
        let size = TerminalSize::new(0, 0);
        assert_eq!(size.columns, MIN_COLUMNS);
        assert_eq!(size.screen_lines, MIN_SCREEN_LINES);
    }

    #[test]
    fn emulator_config_matches_the_terminal_contract() {
        let config = term_config();
        assert_eq!(config.scrolling_history, 10_000);
        assert_eq!(config.osc52, Osc52::Disabled);
        assert!(!config.kitty_keyboard);
    }

    #[test]
    fn missing_directory_is_rejected_before_spawn() {
        let missing = std::env::temp_dir().join("favetto-terminal-missing-directory");
        let _ = std::fs::remove_dir_all(&missing);
        let error = match TerminalSession::spawn(&missing, TerminalSize::default()) {
            Ok(_) => panic!("spawning in a missing directory must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, TerminalRuntimeError::CwdNotLocal(_)));
    }

    #[cfg(unix)]
    #[test]
    fn pty_runs_in_cwd_and_reports_exit() {
        let dir = std::env::temp_dir().join(format!(
            "favetto-terminal-cwd-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp directory");
        let expected = dir.canonicalize().expect("canonical temp directory");

        let mut session = TerminalSession::spawn_inner(
            &dir,
            TerminalSize::new(80, 24),
            Some(Shell::new(
                "sh".to_string(),
                vec!["-c".to_string(), "pwd; exit 7".to_string()],
            )),
        )
        .expect("spawn sh in temp directory");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut events = Vec::new();
        while std::time::Instant::now() < deadline {
            events.extend(session.drain_events());
            if events
                .iter()
                .any(|event| matches!(event, TerminalEvent::Exited(7)))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            events
                .iter()
                .any(|event| matches!(event, TerminalEvent::Exited(7))),
            "missing exit event: {events:?}"
        );

        let screen = screen_text(&session);
        assert!(
            screen.contains(&*expected.to_string_lossy()),
            "screen was {screen:?}"
        );

        session.shutdown();
        #[cfg(unix)]
        assert!(!process_is_alive(
            session.child_pid().expect("unix child pid")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_terminates_and_reaps_the_process_group() {
        let mut session = TerminalSession::spawn_inner(
            &std::env::temp_dir(),
            TerminalSize::default(),
            Some(Shell::new(
                "sh".to_string(),
                vec!["-c".to_string(), "sleep 30".to_string()],
            )),
        )
        .expect("spawn sleep");
        let pid = session.child_pid().expect("unix child pid");
        assert!(process_is_alive(pid));

        session.shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while process_is_alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!process_is_alive(pid), "child process {pid} was not reaped");
    }

    #[cfg(unix)]
    fn process_is_alive(pid: u32) -> bool {
        // A reaped process no longer exists, so `kill(pid, 0)` fails with ESRCH.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[cfg(unix)]
    fn screen_text(session: &TerminalSession) -> String {
        let term = session.term.lock();
        let content = term.renderable_content();
        let mut text = String::new();
        let mut line = None;
        for indexed in content.display_iter {
            if line != Some(indexed.point.line) {
                if line.is_some() {
                    text.push('\n');
                }
                line = Some(indexed.point.line);
            }
            text.push(indexed.cell.c);
        }
        text.trim_end().to_string()
    }
}
