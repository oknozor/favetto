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

use crate::config::{resolve_shell, ShellError, TerminalConfig};

/// Initial and resize dimensions for a terminal tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: usize,
    pub screen_lines: usize,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl TerminalSize {
    pub const DEFAULT_COLUMNS: usize = 80;
    pub const DEFAULT_SCREEN_LINES: usize = 24;
    pub const DEFAULT_CELL_WIDTH: u16 = 8;
    pub const DEFAULT_CELL_HEIGHT: u16 = 16;

    pub fn new(columns: usize, screen_lines: usize) -> Self {
        Self {
            columns: columns.max(MIN_COLUMNS),
            screen_lines: screen_lines.max(MIN_SCREEN_LINES),
            cell_width: Self::DEFAULT_CELL_WIDTH,
            cell_height: Self::DEFAULT_CELL_HEIGHT,
        }
    }

    /// Attach the measured cell dimensions so PTY resizes follow the font size.
    pub fn with_cell_size(mut self, cell_width: f32, cell_height: f32) -> Self {
        self.cell_width = cell_size_px(cell_width, Self::DEFAULT_CELL_WIDTH);
        self.cell_height = cell_size_px(cell_height, Self::DEFAULT_CELL_HEIGHT);
        self
    }

    fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.screen_lines.min(u16::MAX as usize) as u16,
            num_cols: self.columns.min(u16::MAX as usize) as u16,
            cell_width: self.cell_width.max(1),
            cell_height: self.cell_height.max(1),
        }
    }
}

fn cell_size_px(value: f32, fallback: u16) -> u16 {
    if value.is_finite() && value > 0.0 {
        value.round().clamp(1.0, u16::MAX as f32) as u16
    } else {
        fallback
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

/// A best-effort snapshot of the live shell state used for tab titles.
///
/// `cwd` follows the shell's current directory (or the foreground command's
/// directory while one runs); `foreground_command` names the running job when
/// it belongs to a foreground process group. Both are `None` where the
/// platform cannot report them, leaving the caller to keep its last value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalRuntimeState {
    pub cwd: Option<PathBuf>,
    pub foreground_command: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum TerminalRuntimeError {
    #[error("terminal working directory is not a local directory: {}", .0.display())]
    CwdNotLocal(PathBuf),
    #[error("configured shell cannot be launched: {0}")]
    Shell(#[from] ShellError),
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
    shell_name: String,
    #[cfg(unix)]
    child_pid: u32,
}

impl TerminalSession {
    /// Spawn the user's shell in `cwd` using the default terminal config
    /// (`$SHELL`, then alacritty's platform default).
    pub fn spawn(cwd: &Path, size: TerminalSize) -> Result<Self, TerminalRuntimeError> {
        Self::spawn_with_config(cwd, size, &TerminalConfig::default())
    }

    /// Spawn the shell selected by `config` in `cwd`.
    ///
    /// `cwd` was already resolved by the panel, but it is checked again here so
    /// a checkout that vanished between the model check and the spawn cannot
    /// let the child start in the process directory. A configured shell is
    /// validated first; an invalid path returns a clear error instead of
    /// silently falling back to `$SHELL`.
    pub fn spawn_with_config(
        cwd: &Path,
        size: TerminalSize,
        config: &TerminalConfig,
    ) -> Result<Self, TerminalRuntimeError> {
        if !cwd.is_dir() {
            return Err(TerminalRuntimeError::CwdNotLocal(cwd.to_path_buf()));
        }
        let (shell, shell_name) = shell_from_config(config)?;
        Self::spawn_inner(cwd, size, shell, shell_name)
    }

    fn spawn_inner(
        cwd: &Path,
        size: TerminalSize,
        shell: Option<Shell>,
        shell_name: String,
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
            shell_name,
            #[cfg(unix)]
            child_pid,
        })
    }

    /// The short name of the shell process this session spawned (for example
    /// `bash`, `zsh` or `fish`), used when no foreground command is running.
    pub fn shell_name(&self) -> &str {
        &self.shell_name
    }

    /// Read the live working directory and foreground command for the tab
    /// title. On Unix this reads `/proc`; other platforms return an empty
    /// snapshot and the tab keeps its spawn-time state.
    pub fn runtime_state(&self) -> TerminalRuntimeState {
        #[cfg(unix)]
        {
            runtime_state_for_pid(self.child_pid)
        }
        #[cfg(not(unix))]
        {
            TerminalRuntimeState::default()
        }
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

/// Resolve the spawn-time shell from `[terminal]` and the process environment.
///
/// A configured shell path is validated and used with its configured args.
/// When it is unset, `$SHELL` is used as a path; when that is also unset or not
/// valid UTF-8, alacritty's platform default (the passwd shell on Unix) is used.
/// The returned short name matches the resolved program's basename for tab
/// titles, falling back to `shell` when the platform default is used.
fn shell_from_config(
    config: &TerminalConfig,
) -> Result<(Option<Shell>, String), TerminalRuntimeError> {
    let env_shell = std::env::var_os("SHELL").and_then(|value| value.to_str().map(str::to_owned));
    let path_env = std::env::var_os("PATH").and_then(|value| value.to_str().map(str::to_owned));
    match resolve_shell(config, env_shell.as_deref(), path_env.as_deref())? {
        Some(shell) => {
            let name = shell_name_from_program(&shell.program);
            Ok((Some(Shell::new(shell.program, shell.args)), name))
        }
        None => Ok((None, "shell".to_string())),
    }
}

/// The short shell name shown in the tab title: the program's basename.
fn shell_name_from_program(program: &str) -> String {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.trim().trim_start_matches('-'))
        .filter(|name| !name.is_empty())
        .unwrap_or("shell")
        .to_string()
}

#[cfg(unix)]
fn runtime_state_for_pid(shell_pid: u32) -> TerminalRuntimeState {
    let (shell_group, terminal_group) = process_groups(shell_pid).unwrap_or((0, 0));
    let foreground_pid = if terminal_group > 0 && terminal_group != shell_group {
        process_in_group(terminal_group as u32, shell_pid)
    } else {
        None
    };
    let cwd = foreground_pid
        .and_then(process_cwd)
        .or_else(|| process_cwd(shell_pid));
    let foreground_command = foreground_pid.and_then(process_command_name);
    TerminalRuntimeState {
        cwd,
        foreground_command,
    }
}

/// Read `(pgrp, tpgid)` from `/proc/<pid>/stat`. The `comm` field can contain
/// spaces and parentheses, so split after the last `)`.
#[cfg(unix)]
fn process_groups(pid: u32) -> Option<(i32, i32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_process_groups(&stat)
}

#[cfg(unix)]
fn parse_process_groups(stat: &str) -> Option<(i32, i32)> {
    let tail = stat.rsplit_once(')')?.1;
    let mut fields = tail.split_whitespace();
    let _state = fields.next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse().ok()?;
    let _session = fields.next()?;
    let _tty_nr = fields.next()?;
    let tpgid = fields.next()?.parse().ok()?;
    Some((pgrp, tpgid))
}

#[cfg(unix)]
fn process_in_group(group: u32, shell_pid: u32) -> Option<u32> {
    if group != shell_pid && process_groups(group).is_some_and(|(pgrp, _)| pgrp == group as i32) {
        return Some(group);
    }
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == shell_pid {
            continue;
        }
        if process_groups(pid).is_some_and(|(pgrp, _)| pgrp == group as i32) {
            return Some(pid);
        }
    }
    None
}

#[cfg(unix)]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(unix)]
fn process_command_name(pid: u32) -> Option<String> {
    if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        if let Some(name) = command_name_from_cmdline(&cmdline) {
            return Some(name);
        }
    }
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|comm| comm.trim().trim_start_matches('-').to_string())
        .filter(|comm| !comm.is_empty())
}

#[cfg(unix)]
fn command_name_from_cmdline(cmdline: &[u8]) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let first = cmdline.split(|byte| *byte == 0).next()?;
    if first.is_empty() {
        return None;
    }
    let path = Path::new(OsStr::from_bytes(first));
    let name = path
        .file_name()
        .unwrap_or_else(|| OsStr::from_bytes(first))
        .to_string_lossy();
    let name = name.trim().trim_start_matches('-');
    (!name.is_empty()).then(|| name.to_string())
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
    fn size_carries_measured_cell_dimensions_to_the_pty() {
        let size = TerminalSize::new(80, 24).with_cell_size(10.4, 18.6);
        assert_eq!(size.cell_width, 10);
        assert_eq!(size.cell_height, 19);
        let window = size.window_size();
        assert_eq!(window.cell_width, 10);
        assert_eq!(window.cell_height, 19);
        let bad = TerminalSize::new(80, 24).with_cell_size(f32::NAN, -1.0);
        assert_eq!(bad.cell_width, TerminalSize::DEFAULT_CELL_WIDTH);
        assert_eq!(bad.cell_height, TerminalSize::DEFAULT_CELL_HEIGHT);
    }

    #[test]
    fn invalid_configured_shell_is_rejected_before_spawn() {
        let config = TerminalConfig {
            shell: Some("/definitely/missing/favetto-shell".to_string()),
            ..TerminalConfig::default()
        };
        let error = match TerminalSession::spawn_with_config(
            &std::env::temp_dir(),
            TerminalSize::default(),
            &config,
        ) {
            Ok(_) => panic!("missing configured shell must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, TerminalRuntimeError::Shell(_)));
        assert!(error.to_string().contains("configured shell"));
        assert!(error.to_string().contains("was not found"));
    }

    #[cfg(unix)]
    #[test]
    fn configured_shell_and_args_are_used() {
        let config = TerminalConfig {
            shell: Some("sh".to_string()),
            args: vec![
                "-c".to_string(),
                "printf configured-shell; exit 9".to_string(),
            ],
            ..TerminalConfig::default()
        };
        let mut session = TerminalSession::spawn_with_config(
            &std::env::temp_dir(),
            TerminalSize::default(),
            &config,
        )
        .expect("spawn configured shell");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut events = Vec::new();
        while std::time::Instant::now() < deadline {
            events.extend(session.drain_events());
            if events
                .iter()
                .any(|event| matches!(event, TerminalEvent::Exited(9)))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            events
                .iter()
                .any(|event| matches!(event, TerminalEvent::Exited(9))),
            "missing exit event: {events:?}"
        );
        assert!(screen_text(&session).contains("configured-shell"));
        session.shutdown();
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
            "sh".to_string(),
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
            "sh".to_string(),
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

    #[test]
    fn shell_names_use_the_program_basename() {
        assert_eq!(shell_name_from_program("/bin/zsh"), "zsh");
        assert_eq!(shell_name_from_program("/usr/bin/fish"), "fish");
        assert_eq!(shell_name_from_program("bash"), "bash");
        assert_eq!(shell_name_from_program("/bin/-login"), "login");
        assert_eq!(shell_name_from_program("/"), "shell");
    }

    #[cfg(unix)]
    #[test]
    fn process_groups_parse_after_a_parenthesized_command_name() {
        let stat = "123 (my ) shell) S 1 123 123 0 456 4194304 100 0 0 0";
        assert_eq!(parse_process_groups(stat), Some((123, 456)));
        assert_eq!(parse_process_groups("not a stat line"), None);
    }

    #[cfg(unix)]
    #[test]
    fn command_names_use_the_executable_basename_and_survive_non_utf8() {
        assert_eq!(
            command_name_from_cmdline(b"/usr/bin/sleep\0-s\0"),
            Some("sleep".to_string())
        );
        assert_eq!(
            command_name_from_cmdline(b"-bash\0"),
            Some("bash".to_string())
        );
        let non_utf8 = command_name_from_cmdline(b"/tmp/\xff\xfe\0").expect("lossy name");
        assert!(!non_utf8.is_empty());
        assert!(non_utf8.contains('\u{fffd}'));
        assert_eq!(command_name_from_cmdline(b"\0--flag\0"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_runtime_reports_the_live_shell_cwd() {
        let dir = std::env::temp_dir().join(format!(
            "favetto-terminal-runtime-cwd-{}-{}",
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
            TerminalSize::default(),
            Some(Shell::new(
                "sh".to_string(),
                vec!["-c".to_string(), "sleep 1".to_string()],
            )),
            "sh".to_string(),
        )
        .expect("spawn sh");
        assert_eq!(session.shell_name(), "sh");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut cwd = None;
        while std::time::Instant::now() < deadline {
            cwd = session.runtime_state().cwd;
            if cwd.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(cwd.as_deref(), Some(expected.as_path()));
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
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
