//! The Settings model: the connection draft, its test result and the logical
//! focus used by the keyboard.
//!
//! The endpoint normalization itself lives in [`crate::config`] beside the file
//! format, so the preview shown before saving and the value written to
//! `gpui.toml` can never disagree. This module is GPUI-free and unit-tested
//! without a window.

use crate::config::{self, EditorConfig, EndpointError, TerminalConfig, DEFAULT_ENDPOINT};
use crate::text_input::TextInput;

/// The documentation link shown in the About section.
pub const DOCS_URL: &str =
    "https://github.com/oknozor/favetto/blob/main/docs/design/gpui-client.md";

/// One sub-section of the Settings panel.
///
/// The Settings surface shows exactly one section at a time. The order is the
/// sub-navigation order (Serial Position: the connection people fix first,
/// the rarely-touched About last).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    /// Endpoint, token, connection test and the saved connection state.
    Connection,
    /// The schema-backed daemon `config.toml` form and raw repair editor.
    Daemon,
    /// The daemon's agent roster and session auth status.
    Agents,
    /// Theme, density and the default reasoning-row presentation.
    Appearance,
    /// Client/daemon versions, paths and the design-notes link.
    About,
}

impl SettingsSection {
    /// Every section in sub-navigation order.
    pub const ALL: [Self; 5] = [
        Self::Connection,
        Self::Daemon,
        Self::Agents,
        Self::Appearance,
        Self::About,
    ];

    /// The nav label. The panel header and the active section both use it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Connection => "Connection",
            Self::Daemon => "Daemon config",
            Self::Agents => "Agents",
            Self::Appearance => "Appearance",
            Self::About => "About",
        }
    }

    /// The next section, wrapping from About back to Connection.
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|section| *section == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    /// The previous section, wrapping from Connection back to About.
    pub fn previous(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|section| *section == self)
            .unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// One logical focus target inside Settings. The root owns the actual keyboard
/// focus, so this value only routes typed characters and draws the caret/ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsFocus {
    /// A sub-navigation item.
    Section(SettingsSection),
    /// The daemon address field.
    Endpoint,
    /// The bearer token field (blank means "use the token file").
    Token,
    /// The theme choices.
    Theme,
    /// The density choices.
    Density,
    /// The default reasoning-row presentation.
    Thinking,
    /// The editor/document font family field.
    EditorFontFamily,
    /// The editor/document font size field.
    EditorFontSize,
    /// Save the editor/document preferences.
    EditorSave,
    /// The terminal font family field.
    TerminalFontFamily,
    /// The terminal font size field.
    TerminalFontSize,
    /// The custom terminal shell path field.
    TerminalShell,
    /// The custom terminal shell arguments field.
    TerminalShellArgs,
    /// Save the terminal preferences.
    TerminalSave,
    /// Test the draft connection.
    Test,
    /// Save the draft connection.
    Save,
    /// Reset the draft to the default endpoint and token file.
    Defaults,
    /// Show or hide the advanced raw TOML repair editor.
    DaemonAdvanced,
    /// A generated form control in the daemon `config.toml` form.
    DaemonControl(usize),
    /// The raw TOML repair editor.
    DaemonRaw,
    /// Save the daemon config draft.
    DaemonSave,
    /// Discard daemon config edits and reload the on-disk file.
    DaemonReload,
    /// Retry loading the agent roster after a failure.
    AgentsRetry,
    /// Open the client design notes.
    Docs,
}

impl SettingsFocus {
    /// Every static control in canonical order, grouped by section.
    ///
    /// The sub-navigation items are always reachable and are prepended by
    /// [`SettingsState::focus_order`]. The daemon form's generated controls and
    /// raw editor are inserted dynamically because their count changes with
    /// the loaded config.
    pub const ORDER: [Self; 21] = [
        Self::Endpoint,
        Self::Token,
        Self::Test,
        Self::Save,
        Self::Defaults,
        Self::DaemonAdvanced,
        Self::DaemonSave,
        Self::DaemonReload,
        Self::AgentsRetry,
        Self::Theme,
        Self::Density,
        Self::Thinking,
        Self::EditorFontFamily,
        Self::EditorFontSize,
        Self::EditorSave,
        Self::TerminalFontFamily,
        Self::TerminalFontSize,
        Self::TerminalShell,
        Self::TerminalShellArgs,
        Self::TerminalSave,
        Self::Docs,
    ];

    /// The section that owns this target. Navigation items own themselves.
    pub fn section(self) -> Option<SettingsSection> {
        match self {
            Self::Section(section) => Some(section),
            Self::Endpoint | Self::Token | Self::Test | Self::Save | Self::Defaults => {
                Some(SettingsSection::Connection)
            }
            Self::DaemonAdvanced
            | Self::DaemonControl(_)
            | Self::DaemonRaw
            | Self::DaemonSave
            | Self::DaemonReload => Some(SettingsSection::Daemon),
            Self::AgentsRetry => Some(SettingsSection::Agents),
            Self::Theme
            | Self::Density
            | Self::Thinking
            | Self::EditorFontFamily
            | Self::EditorFontSize
            | Self::EditorSave
            | Self::TerminalFontFamily
            | Self::TerminalFontSize
            | Self::TerminalShell
            | Self::TerminalShellArgs
            | Self::TerminalSave => Some(SettingsSection::Appearance),
            Self::Docs => Some(SettingsSection::About),
        }
    }

    /// The first visible control in a section, if it has one.
    pub fn first_in(section: SettingsSection) -> Option<Self> {
        match section {
            SettingsSection::Connection => Some(Self::Endpoint),
            SettingsSection::Daemon => Some(Self::DaemonAdvanced),
            SettingsSection::Agents => None,
            SettingsSection::Appearance => Some(Self::Theme),
            SettingsSection::About => Some(Self::Docs),
        }
    }

    /// Whether typed characters belong to this target. Toggle controls also
    /// report `true`; their `TextTarget` is simply absent.
    pub fn is_text(self) -> bool {
        matches!(
            self,
            Self::Endpoint
                | Self::Token
                | Self::EditorFontFamily
                | Self::EditorFontSize
                | Self::TerminalFontFamily
                | Self::TerminalFontSize
                | Self::TerminalShell
                | Self::TerminalShellArgs
                | Self::DaemonControl(_)
                | Self::DaemonRaw
        )
    }
}

/// What Enter does on the focused control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsActivate {
    /// Cycle the theme preference.
    Theme,
    /// Toggle the density preference.
    Density,
    /// Toggle the default reasoning-row presentation.
    Thinking,
    /// Save the editor/document preferences.
    EditorSave,
    /// Save the terminal preferences.
    TerminalSave,
    /// Run the connection test.
    Test,
    /// Save the draft connection.
    Save,
    /// Reset the draft to the default endpoint/token file.
    Defaults,
    /// Insert a newline in the raw repair editor.
    DaemonNewline,
    /// Toggle or activate one generated form control.
    DaemonControl,
    /// Show or hide the advanced raw TOML repair editor.
    DaemonAdvanced,
    /// Save the daemon config draft.
    DaemonSave,
    /// Reload the daemon config from disk.
    DaemonReload,
    /// Switch to the section owned by the focused nav item.
    Section,
    /// Retry loading the agent roster.
    AgentsRetry,
    /// Open the client design notes.
    Docs,
    /// Move to the next focus target (a text field cannot be "activated").
    Next,
}

/// One editable field in the editor/document settings rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorField {
    FontFamily,
    FontSize,
}

/// One editable field in the Terminal settings rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalField {
    FontFamily,
    FontSize,
    Shell,
    Args,
}

/// The result of the last "Test connection".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionTest {
    /// No test has run for the current draft.
    Idle,
    /// A `system.ping` round trip is in flight.
    Running {
        /// The normalized endpoint being tested.
        endpoint: String,
    },
    /// The round trip succeeded.
    Ok {
        /// The normalized endpoint that answered.
        endpoint: String,
        /// Round-trip latency in milliseconds.
        latency_ms: u128,
        /// The daemon's working directory, from `system.ping`.
        cwd: String,
    },
    /// The round trip failed with the transport's exact error.
    Failed {
        /// The normalized endpoint that was tested.
        endpoint: String,
        /// The exact `ClientError` message.
        message: String,
    },
}

/// The editable Settings state.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsState {
    draft_endpoint: TextInput,
    draft_token: TextInput,
    draft_editor_font_family: TextInput,
    draft_editor_font_size: TextInput,
    draft_terminal_font_family: TextInput,
    draft_terminal_font_size: TextInput,
    draft_terminal_shell: TextInput,
    draft_terminal_shell_args: TextInput,
    focus: Option<SettingsFocus>,
    test: ConnectionTest,
    save_error: Option<String>,
    editor_error: Option<String>,
    terminal_error: Option<String>,
    /// The active sub-section. The Settings view is persistent, so this value
    /// lasts for the session and drafts survive every switch.
    section: SettingsSection,
    /// Number of generated daemon-form controls, refreshed by ClientState.
    daemon_controls: usize,
    /// Whether the advanced raw editor is the active daemon-config surface.
    daemon_advanced: bool,
    /// Whether the Agents section currently renders its Retry button.
    agents_retry_available: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self::new(DEFAULT_ENDPOINT, None)
    }
}

impl SettingsState {
    /// Seed the form from the loaded settings. Only a token that lives in
    /// `gpui.toml` is prefilled; a shared token-file value is never copied into
    /// the form (the source is shown under the field instead).
    pub fn new(endpoint: &str, token_override: Option<&str>) -> Self {
        let editor = EditorConfig::default();
        let terminal = TerminalConfig::default();
        Self {
            draft_endpoint: TextInput::new(endpoint.to_string()),
            draft_token: TextInput::new(token_override.unwrap_or_default().to_string()),
            draft_editor_font_family: TextInput::new(editor.font_family),
            draft_editor_font_size: TextInput::new(config::format_editor_font_size(
                editor.font_size,
            )),
            draft_terminal_font_family: TextInput::new(terminal.font_family),
            draft_terminal_font_size: TextInput::new(config::format_terminal_font_size(
                terminal.font_size,
            )),
            draft_terminal_shell: TextInput::new(terminal.shell.unwrap_or_default()),
            draft_terminal_shell_args: TextInput::new(config::format_shell_args(&terminal.args)),
            focus: None,
            test: ConnectionTest::Idle,
            save_error: None,
            editor_error: None,
            terminal_error: None,
            section: SettingsSection::Connection,
            daemon_controls: 0,
            daemon_advanced: false,
            agents_retry_available: false,
        }
    }

    /// The active Settings sub-section.
    pub fn section(&self) -> SettingsSection {
        self.section
    }

    /// Switch sections, preserving every draft/dirty flag. Focus moves to the
    /// first visible control in the new section so Tab never lands on a hidden
    /// control. Returns whether the section actually changed.
    pub fn set_section(&mut self, section: SettingsSection) -> bool {
        if self.section == section {
            return false;
        }
        self.section = section;
        self.focus = SettingsFocus::first_in(section);
        true
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab: step through the sub-navigation.
    pub fn cycle_section(&mut self, delta: isize) -> bool {
        let next = if delta < 0 {
            self.section.previous()
        } else {
            self.section.next()
        };
        self.set_section(next)
    }

    /// The Tab order for the active section: every nav item (so keyboard users
    /// can switch) followed by only the active section's controls.
    fn focus_order(&self) -> Vec<SettingsFocus> {
        let mut order: Vec<SettingsFocus> = SettingsSection::ALL
            .into_iter()
            .map(SettingsFocus::Section)
            .collect();
        for focus in SettingsFocus::ORDER {
            if focus == SettingsFocus::AgentsRetry && !self.agents_retry_available {
                continue;
            }
            if focus.section() != Some(self.section) {
                continue;
            }
            match focus {
                SettingsFocus::DaemonAdvanced => {
                    order.push(focus);
                    if self.daemon_advanced {
                        order.push(SettingsFocus::DaemonRaw);
                    } else {
                        order.extend((0..self.daemon_controls).map(SettingsFocus::DaemonControl));
                    }
                }
                _ => order.push(focus),
            }
        }
        order
    }

    #[allow(dead_code)] // Read by the model's tests; the view paints the buffer.
    pub fn draft_endpoint(&self) -> &str {
        self.draft_endpoint.value()
    }

    pub fn draft_token(&self) -> &str {
        self.draft_token.value()
    }

    /// The endpoint (`true`) or token (`false`) buffer, regardless of which
    /// one currently has focus. Formatted/rendered fields keep their value when
    /// the other field is focused; `is_editing_text` gates editing.
    pub fn text_input(&self, endpoint: bool) -> Option<&TextInput> {
        Some(if endpoint {
            &self.draft_endpoint
        } else {
            &self.draft_token
        })
    }

    pub fn text_input_mut(&mut self, endpoint: bool) -> Option<&mut TextInput> {
        Some(if endpoint {
            &mut self.draft_endpoint
        } else {
            &mut self.draft_token
        })
    }

    /// Seed the editor/document drafts from the saved preferences.
    pub fn set_editor(&mut self, editor: &EditorConfig) {
        self.draft_editor_font_family = TextInput::new(editor.font_family.clone());
        self.draft_editor_font_size =
            TextInput::new(config::format_editor_font_size(editor.font_size));
        self.editor_error = None;
    }

    /// One editor/document settings text buffer.
    pub fn editor_text_input(&self, field: EditorField) -> &TextInput {
        match field {
            EditorField::FontFamily => &self.draft_editor_font_family,
            EditorField::FontSize => &self.draft_editor_font_size,
        }
    }

    /// Mutable editor/document settings text buffer.
    pub fn editor_text_input_mut(&mut self, field: EditorField) -> &mut TextInput {
        match field {
            EditorField::FontFamily => &mut self.draft_editor_font_family,
            EditorField::FontSize => &mut self.draft_editor_font_size,
        }
    }

    /// Validate the editor/document drafts, returning the normalized config.
    pub fn validated_editor(&self) -> Result<EditorConfig, String> {
        let font_family = self.draft_editor_font_family.value().trim();
        if font_family.is_empty() {
            return Err("Enter an editor font family, for example monospace.".to_string());
        }
        let font_size = config::parse_editor_font_size(self.draft_editor_font_size.value())
            .map_err(|error| error.to_string())?;
        Ok(EditorConfig {
            font_family: font_family.to_string(),
            font_size,
        })
    }

    /// Clear the editor validation error after an in-place edit.
    pub fn after_editor_edit(&mut self) {
        self.editor_error = None;
    }

    pub fn editor_error(&self) -> Option<&str> {
        self.editor_error.as_deref()
    }

    pub fn set_editor_error(&mut self, message: Option<String>) {
        self.editor_error = message;
    }

    /// Seed the terminal drafts from the saved preferences.
    pub fn set_terminal(&mut self, terminal: &TerminalConfig) {
        self.draft_terminal_font_family = TextInput::new(terminal.font_family.clone());
        self.draft_terminal_font_size =
            TextInput::new(config::format_terminal_font_size(terminal.font_size));
        self.draft_terminal_shell = TextInput::new(terminal.shell.clone().unwrap_or_default());
        self.draft_terminal_shell_args = TextInput::new(config::format_shell_args(&terminal.args));
        self.terminal_error = None;
    }

    /// One terminal settings text buffer.
    pub fn terminal_text_input(&self, field: TerminalField) -> &TextInput {
        match field {
            TerminalField::FontFamily => &self.draft_terminal_font_family,
            TerminalField::FontSize => &self.draft_terminal_font_size,
            TerminalField::Shell => &self.draft_terminal_shell,
            TerminalField::Args => &self.draft_terminal_shell_args,
        }
    }

    /// Mutable terminal settings text buffer.
    pub fn terminal_text_input_mut(&mut self, field: TerminalField) -> &mut TextInput {
        match field {
            TerminalField::FontFamily => &mut self.draft_terminal_font_family,
            TerminalField::FontSize => &mut self.draft_terminal_font_size,
            TerminalField::Shell => &mut self.draft_terminal_shell,
            TerminalField::Args => &mut self.draft_terminal_shell_args,
        }
    }

    /// Validate the terminal drafts, returning the normalized config to save.
    pub fn validated_terminal(&self) -> Result<TerminalConfig, String> {
        let font_family = self.draft_terminal_font_family.value().trim();
        if font_family.is_empty() {
            return Err("Enter a terminal font family, for example monospace.".to_string());
        }
        let font_size = config::parse_terminal_font_size(self.draft_terminal_font_size.value())
            .map_err(|error| error.to_string())?;
        let shell = self.draft_terminal_shell.value().trim();
        let shell = (!shell.is_empty()).then(|| shell.to_string());
        let args = config::parse_shell_args(self.draft_terminal_shell_args.value())
            .map_err(|error| error.to_string())?;
        if shell.is_none() && !args.is_empty() {
            return Err("Set a shell path before adding shell arguments.".to_string());
        }
        if let Some(shell) = &shell {
            let path_env = std::env::var("PATH").ok();
            config::resolve_shell_program(shell, path_env.as_deref())
                .map_err(|error| error.to_string())?;
        }
        Ok(TerminalConfig {
            font_family: font_family.to_string(),
            font_size,
            shell,
            args,
        })
    }

    /// Clear the terminal validation error after an in-place edit.
    pub fn after_terminal_edit(&mut self) {
        self.terminal_error = None;
    }

    pub fn terminal_error(&self) -> Option<&str> {
        self.terminal_error.as_deref()
    }

    pub fn set_terminal_error(&mut self, message: Option<String>) {
        self.terminal_error = message;
    }

    /// Clear the test result and save error after an in-place edit.
    pub fn after_edit(&mut self) {
        self.test = ConnectionTest::Idle;
        self.save_error = None;
    }

    pub fn focus(&self) -> Option<SettingsFocus> {
        self.focus
    }

    pub fn is_editing_text(&self) -> bool {
        self.focus.is_some_and(SettingsFocus::is_text)
    }

    pub fn set_focus(&mut self, focus: Option<SettingsFocus>) {
        self.focus = focus;
    }

    pub fn blur(&mut self) {
        self.focus = None;
    }

    /// Tab / Shift+Tab. From "nothing focused" Tab starts at the first nav item
    /// and Shift+Tab starts at the last control in the active section.
    pub fn set_daemon_controls(&mut self, controls: usize) {
        self.daemon_controls = controls;
    }

    pub fn set_daemon_advanced(&mut self, advanced: bool) {
        self.daemon_advanced = advanced;
    }

    pub fn set_agents_retry_available(&mut self, available: bool) {
        self.agents_retry_available = available;
    }

    pub fn cycle_focus(&mut self, delta: isize) {
        let order = self.focus_order();
        let index = self
            .focus
            .and_then(|focus| order.iter().position(|candidate| *candidate == focus));
        self.focus = Some(match index {
            Some(index) => {
                let next = index as isize + delta;
                order[next.rem_euclid(order.len() as isize) as usize]
            }
            None if delta > 0 => order[0],
            None => *order
                .last()
                .unwrap_or(&SettingsFocus::Section(SettingsSection::Connection)),
        });
    }

    /// Append a typed character to the focused text field.
    #[allow(dead_code)] // Exercised by the model's tests.
    pub fn push_char(&mut self, character: char) {
        if character.is_control() {
            return;
        }
        match self.focus {
            Some(SettingsFocus::Endpoint) => {
                self.draft_endpoint.push_char(character);
                self.after_edit();
            }
            Some(SettingsFocus::Token) => {
                self.draft_token.push_char(character);
                self.after_edit();
            }
            Some(SettingsFocus::EditorFontFamily) => {
                self.draft_editor_font_family.push_char(character);
                self.after_editor_edit();
            }
            Some(SettingsFocus::EditorFontSize) => {
                self.draft_editor_font_size.push_char(character);
                self.after_editor_edit();
            }
            Some(SettingsFocus::TerminalFontFamily) => {
                self.draft_terminal_font_family.push_char(character);
                self.after_terminal_edit();
            }
            Some(SettingsFocus::TerminalFontSize) => {
                self.draft_terminal_font_size.push_char(character);
                self.after_terminal_edit();
            }
            Some(SettingsFocus::TerminalShell) => {
                self.draft_terminal_shell.push_char(character);
                self.after_terminal_edit();
            }
            Some(SettingsFocus::TerminalShellArgs) => {
                self.draft_terminal_shell_args.push_char(character);
                self.after_terminal_edit();
            }
            _ => {}
        }
    }

    /// Remove the last character of the focused text field.
    #[allow(dead_code)] // Exercised by the model's tests.
    pub fn backspace(&mut self) {
        match self.focus {
            Some(SettingsFocus::Endpoint) => {
                self.draft_endpoint.backspace();
                self.after_edit();
            }
            Some(SettingsFocus::Token) => {
                self.draft_token.backspace();
                self.after_edit();
            }
            Some(SettingsFocus::EditorFontFamily) => {
                self.draft_editor_font_family.backspace();
                self.after_editor_edit();
            }
            Some(SettingsFocus::EditorFontSize) => {
                self.draft_editor_font_size.backspace();
                self.after_editor_edit();
            }
            Some(SettingsFocus::TerminalFontFamily) => {
                self.draft_terminal_font_family.backspace();
                self.after_terminal_edit();
            }
            Some(SettingsFocus::TerminalFontSize) => {
                self.draft_terminal_font_size.backspace();
                self.after_terminal_edit();
            }
            Some(SettingsFocus::TerminalShell) => {
                self.draft_terminal_shell.backspace();
                self.after_terminal_edit();
            }
            Some(SettingsFocus::TerminalShellArgs) => {
                self.draft_terminal_shell_args.backspace();
                self.after_terminal_edit();
            }
            _ => {}
        }
    }

    /// The normalized endpoint the draft would save, or the precise reason it
    /// cannot be saved.
    pub fn normalized(&self) -> Result<String, EndpointError> {
        config::validate_endpoint(self.draft_endpoint.value())
    }

    /// The token to send for a test/save: the typed one, otherwise the caller's
    /// fallback (the token currently in effect).
    pub fn token_or(&self, fallback: Option<&str>) -> Option<String> {
        let typed = self.draft_token.value().trim();
        if typed.is_empty() {
            fallback.map(str::to_string)
        } else {
            Some(typed.to_string())
        }
    }

    /// What Enter does for the current focus.
    pub fn activate(&self) -> SettingsActivate {
        match self.focus {
            Some(SettingsFocus::Section(_)) => SettingsActivate::Section,
            Some(SettingsFocus::Theme) => SettingsActivate::Theme,
            Some(SettingsFocus::Density) => SettingsActivate::Density,
            Some(SettingsFocus::Thinking) => SettingsActivate::Thinking,
            Some(SettingsFocus::EditorSave) => SettingsActivate::EditorSave,
            Some(SettingsFocus::TerminalSave) => SettingsActivate::TerminalSave,
            Some(SettingsFocus::Test) => SettingsActivate::Test,
            Some(SettingsFocus::Save) => SettingsActivate::Save,
            Some(SettingsFocus::Defaults) => SettingsActivate::Defaults,
            Some(SettingsFocus::DaemonAdvanced) => SettingsActivate::DaemonAdvanced,
            Some(SettingsFocus::DaemonControl(_)) => SettingsActivate::DaemonControl,
            Some(SettingsFocus::DaemonRaw) => SettingsActivate::DaemonNewline,
            Some(SettingsFocus::DaemonSave) => SettingsActivate::DaemonSave,
            Some(SettingsFocus::DaemonReload) => SettingsActivate::DaemonReload,
            Some(SettingsFocus::AgentsRetry) => SettingsActivate::AgentsRetry,
            Some(SettingsFocus::Docs) => SettingsActivate::Docs,
            Some(
                SettingsFocus::Endpoint
                | SettingsFocus::Token
                | SettingsFocus::EditorFontFamily
                | SettingsFocus::EditorFontSize
                | SettingsFocus::TerminalFontFamily
                | SettingsFocus::TerminalFontSize
                | SettingsFocus::TerminalShell
                | SettingsFocus::TerminalShellArgs,
            )
            | None => SettingsActivate::Next,
        }
    }

    pub fn set_draft(&mut self, endpoint: &str, token: Option<&str>) {
        self.draft_endpoint = TextInput::new(endpoint.to_string());
        self.draft_token = TextInput::new(token.unwrap_or_default().to_string());
        self.test = ConnectionTest::Idle;
        self.save_error = None;
    }

    /// "Use defaults": the local endpoint plus the shared token file.
    pub fn reset_to_defaults(&mut self) {
        self.set_draft(DEFAULT_ENDPOINT, None);
        self.focus = Some(SettingsFocus::Endpoint);
    }

    pub fn test(&self) -> &ConnectionTest {
        &self.test
    }

    pub fn begin_test(&mut self, endpoint: String) {
        self.save_error = None;
        self.test = ConnectionTest::Running { endpoint };
    }

    pub fn finish_test_ok(&mut self, endpoint: String, latency_ms: u128, cwd: String) {
        if self.testing() == Some(endpoint.as_str()) {
            self.test = ConnectionTest::Ok {
                endpoint,
                latency_ms,
                cwd,
            };
        }
    }

    pub fn finish_test_failed(&mut self, endpoint: String, message: String) {
        if self.testing() == Some(endpoint.as_str()) {
            self.test = ConnectionTest::Failed { endpoint, message };
        }
    }

    fn testing(&self) -> Option<&str> {
        match &self.test {
            ConnectionTest::Running { endpoint } => Some(endpoint),
            _ => None,
        }
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    pub fn set_save_error(&mut self, message: Option<String>) {
        self.save_error = message;
    }
}

/// `3 ms`, `1.2 s` — the connection-test latency in the form the user reads.
pub fn latency_label(latency_ms: u128) -> String {
    if latency_ms < 1_000 {
        format!("{latency_ms} ms")
    } else {
        format!("{:.1} s", latency_ms as f64 / 1_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_edits_only_the_focused_text_field() {
        let mut settings = SettingsState::new("127.0.0.1:7878", None);
        settings.push_char('x');
        assert_eq!(settings.draft_endpoint(), "127.0.0.1:7878");

        settings.set_focus(Some(SettingsFocus::Endpoint));
        for character in "/rpc".chars() {
            settings.push_char(character);
        }
        assert_eq!(settings.draft_endpoint(), "127.0.0.1:7878/rpc");
        settings.backspace();
        settings.backspace();
        settings.backspace();
        settings.backspace();
        assert_eq!(settings.draft_endpoint(), "127.0.0.1:7878");

        settings.set_focus(Some(SettingsFocus::Token));
        settings.push_char('t');
        assert_eq!(settings.draft_token(), "t");
    }

    #[test]
    fn settings_defaults_to_connection_and_lists_every_section_in_order() {
        let settings = SettingsState::default();
        assert_eq!(settings.section(), SettingsSection::Connection);
        assert_eq!(
            SettingsSection::ALL.map(SettingsSection::label),
            [
                "Connection",
                "Daemon config",
                "Agents",
                "Appearance",
                "About"
            ]
        );
        assert_eq!(
            SettingsSection::Connection.previous(),
            SettingsSection::About
        );
        assert_eq!(SettingsSection::About.next(), SettingsSection::Connection);
    }

    #[test]
    fn switching_sections_moves_focus_and_preserves_drafts() {
        let mut settings = SettingsState::new("127.0.0.1:7878", None);
        settings.set_focus(Some(SettingsFocus::Endpoint));
        settings.push_char('9');
        settings.set_focus(Some(SettingsFocus::Token));
        settings.push_char('t');

        assert!(settings.set_section(SettingsSection::Daemon));
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonAdvanced));
        assert!(settings.set_section(SettingsSection::Agents));
        assert_eq!(settings.focus(), None);
        assert!(settings.set_section(SettingsSection::Appearance));
        assert_eq!(settings.focus(), Some(SettingsFocus::Theme));
        assert!(settings.set_section(SettingsSection::About));
        assert_eq!(settings.focus(), Some(SettingsFocus::Docs));

        // Drafts and the test result are untouched by visibility changes.
        assert_eq!(settings.draft_endpoint(), "127.0.0.1:78789");
        assert_eq!(settings.draft_token(), "t");
        assert!(!settings.set_section(SettingsSection::About));
    }

    #[test]
    fn section_shortcuts_step_and_wrap() {
        let mut settings = SettingsState::default();
        assert!(settings.cycle_section(1));
        assert_eq!(settings.section(), SettingsSection::Daemon);
        settings.cycle_section(1);
        settings.cycle_section(1);
        settings.cycle_section(1);
        assert_eq!(settings.section(), SettingsSection::About);
        assert!(settings.cycle_section(1));
        assert_eq!(settings.section(), SettingsSection::Connection);
        settings.cycle_section(-1);
        assert_eq!(settings.section(), SettingsSection::About);
    }

    #[test]
    fn tab_cycles_the_nav_and_only_the_active_section_and_wraps() {
        let mut settings = SettingsState::default();
        settings.cycle_focus(1);
        assert_eq!(
            settings.focus(),
            Some(SettingsFocus::Section(SettingsSection::Connection))
        );
        settings.set_focus(Some(SettingsFocus::Endpoint));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::Token));
        settings.set_focus(Some(SettingsFocus::Defaults));
        settings.cycle_focus(1);
        assert_eq!(
            settings.focus(),
            Some(SettingsFocus::Section(SettingsSection::Connection))
        );
        settings.cycle_focus(-1);
        assert_eq!(settings.focus(), Some(SettingsFocus::Defaults));

        // Hidden daemon/appearance controls are skipped in Connection.
        settings.set_focus(Some(SettingsFocus::Defaults));
        for _ in 0..10 {
            settings.cycle_focus(1);
            assert!(settings
                .focus()
                .and_then(SettingsFocus::section)
                .is_some_and(|section| {
                    section == SettingsSection::Connection
                        || matches!(settings.focus(), Some(SettingsFocus::Section(_)))
                }));
        }

        settings.set_section(SettingsSection::Appearance);
        settings.set_focus(Some(SettingsFocus::Theme));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::Density));
    }

    #[test]
    fn a_blank_token_falls_back_to_the_current_token() {
        let mut settings = SettingsState::new("127.0.0.1:7878", None);
        assert_eq!(
            settings.token_or(Some("file-token")),
            Some("file-token".into())
        );
        settings.set_focus(Some(SettingsFocus::Token));
        settings.push_char('o');
        settings.push_char('v');
        assert_eq!(settings.token_or(Some("file-token")), Some("ov".into()));
        settings.set_draft("127.0.0.1:7878", None);
        assert_eq!(settings.token_or(None), None);
    }

    #[test]
    fn the_preview_uses_the_precise_endpoint_error() {
        let mut settings = SettingsState::default();
        settings.set_draft("ftp://example.com", None);
        assert!(matches!(
            settings.normalized(),
            Err(EndpointError::UnsupportedScheme(_))
        ));
        settings.set_draft("127.0.0.1:7878/rpc", None);
        assert_eq!(
            settings.normalized(),
            Ok("http://127.0.0.1:7878".to_string())
        );
    }

    #[test]
    fn the_agents_retry_is_only_in_the_tab_order_when_visible() {
        let mut settings = SettingsState::default();
        settings.set_section(SettingsSection::Agents);
        settings.cycle_focus(-1);
        assert_eq!(
            settings.focus(),
            Some(SettingsFocus::Section(SettingsSection::About))
        );

        settings.set_agents_retry_available(true);
        settings.set_focus(None);
        settings.cycle_focus(-1);
        assert_eq!(settings.focus(), Some(SettingsFocus::AgentsRetry));
        settings.cycle_focus(1);
        assert_eq!(
            settings.focus(),
            Some(SettingsFocus::Section(SettingsSection::Connection))
        );
    }

    #[test]
    fn tab_enters_the_daemon_form_and_walks_each_control() {
        let mut settings = SettingsState::default();
        settings.set_section(SettingsSection::Daemon);
        settings.set_daemon_controls(3);
        settings.set_focus(Some(SettingsFocus::DaemonAdvanced));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonControl(0)));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonControl(1)));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonControl(2)));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonSave));
        settings.cycle_focus(-1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonControl(2)));
        // Backing out of the first control returns to the advanced toggle.
        settings.set_focus(Some(SettingsFocus::DaemonControl(0)));
        settings.cycle_focus(-1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonAdvanced));
        // The raw editor replaces the generated controls in the same slot.
        settings.set_daemon_advanced(true);
        settings.set_focus(Some(SettingsFocus::DaemonAdvanced));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonRaw));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::DaemonSave));
    }

    #[test]
    fn editor_drafts_are_seeded_validated_and_editable() {
        let mut settings = SettingsState::default();
        assert_eq!(settings.validated_editor(), Ok(EditorConfig::default()));

        let custom = EditorConfig {
            font_family: "DejaVu Sans Mono".to_string(),
            font_size: 16.0,
        };
        settings.set_editor(&custom);
        assert_eq!(settings.validated_editor(), Ok(custom));

        settings.set_focus(Some(SettingsFocus::EditorFontSize));
        settings
            .editor_text_input_mut(EditorField::FontSize)
            .set_value("not-a-size".to_string());
        assert!(settings
            .validated_editor()
            .unwrap_err()
            .contains("font size"));
        settings.set_editor_error(Some("old".to_string()));
        settings.set_focus(Some(SettingsFocus::EditorFontFamily));
        settings.push_char('x');
        assert!(settings.editor_error().is_none());

        settings.set_editor(&EditorConfig::default());
        settings
            .editor_text_input_mut(EditorField::FontFamily)
            .set_value("   ".to_string());
        assert!(settings
            .validated_editor()
            .unwrap_err()
            .contains("font family"));
        settings.set_editor(&EditorConfig::default());
        settings
            .editor_text_input_mut(EditorField::FontSize)
            .set_value("99".to_string());
        assert!(settings
            .validated_editor()
            .unwrap_err()
            .contains("between 8 and 32"));
    }

    #[test]
    fn terminal_drafts_are_seeded_validated_and_editable() {
        let mut settings = SettingsState::default();
        assert_eq!(settings.validated_terminal(), Ok(TerminalConfig::default()));

        let executable = std::env::current_exe()
            .expect("test executable path")
            .to_string_lossy()
            .into_owned();
        let custom = TerminalConfig {
            font_family: "DejaVu Sans Mono".to_string(),
            font_size: 16.0,
            shell: Some(executable),
            args: vec!["-l".to_string(), "two words".to_string()],
        };
        settings.set_terminal(&custom);
        assert_eq!(settings.validated_terminal(), Ok(custom));

        settings.set_focus(Some(SettingsFocus::TerminalFontSize));
        let font_size = settings.terminal_text_input_mut(TerminalField::FontSize);
        font_size.set_value("not-a-size".to_string());
        assert!(settings
            .validated_terminal()
            .unwrap_err()
            .contains("font size"));
        settings.set_terminal_error(Some("old".to_string()));
        settings.set_focus(Some(SettingsFocus::TerminalFontFamily));
        settings.push_char('x');
        assert!(settings.terminal_error().is_none());

        settings.set_terminal(&TerminalConfig {
            shell: Some("/definitely/missing/favetto-shell".to_string()),
            ..TerminalConfig::default()
        });
        assert!(settings
            .validated_terminal()
            .unwrap_err()
            .contains("was not found"));

        settings.set_terminal(&TerminalConfig {
            args: vec!["-l".to_string()],
            ..TerminalConfig::default()
        });
        assert!(settings
            .validated_terminal()
            .unwrap_err()
            .contains("shell path"));

        settings.set_terminal(&TerminalConfig::default());
        settings
            .terminal_text_input_mut(TerminalField::FontFamily)
            .set_value("   ".to_string());
        assert!(settings
            .validated_terminal()
            .unwrap_err()
            .contains("font family"));
        settings.set_terminal(&TerminalConfig::default());
        settings
            .terminal_text_input_mut(TerminalField::FontSize)
            .set_value("99".to_string());
        assert!(settings
            .validated_terminal()
            .unwrap_err()
            .contains("between 8 and 32"));
    }

    #[test]
    fn terminal_controls_are_in_appearance_tab_order_and_activate() {
        let mut settings = SettingsState::default();
        settings.set_section(SettingsSection::Appearance);
        settings.set_focus(Some(SettingsFocus::Thinking));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::EditorFontFamily));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::EditorFontSize));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::EditorSave));
        assert_eq!(settings.activate(), SettingsActivate::EditorSave);
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::TerminalFontFamily));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::TerminalFontSize));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::TerminalShell));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::TerminalShellArgs));
        settings.cycle_focus(1);
        assert_eq!(settings.focus(), Some(SettingsFocus::TerminalSave));
        assert_eq!(settings.activate(), SettingsActivate::TerminalSave);
        assert!(SettingsFocus::TerminalFontFamily.is_text());
        assert!(SettingsFocus::TerminalFontSize.is_text());
        assert!(SettingsFocus::TerminalShell.is_text());
        assert!(SettingsFocus::TerminalShellArgs.is_text());
        assert_eq!(
            SettingsFocus::TerminalSave.section(),
            Some(SettingsSection::Appearance)
        );
    }

    #[test]
    fn terminal_text_fields_edit_only_when_focused() {
        let mut settings = SettingsState::default();
        settings.set_focus(Some(SettingsFocus::TerminalShell));
        settings.push_char('z');
        settings.push_char('s');
        settings.push_char('h');
        assert_eq!(
            settings.terminal_text_input(TerminalField::Shell).value(),
            "zsh"
        );
        assert_eq!(
            settings
                .terminal_text_input(TerminalField::FontFamily)
                .value(),
            TerminalConfig::default().font_family
        );
        settings.backspace();
        assert_eq!(
            settings.terminal_text_input(TerminalField::Shell).value(),
            "zs"
        );
    }

    #[test]
    fn a_stale_test_result_is_ignored() {
        let mut settings = SettingsState::default();
        settings.begin_test("http://old".to_string());
        settings.finish_test_ok("http://new".to_string(), 4, "/tmp".to_string());
        assert_eq!(
            settings.test(),
            &ConnectionTest::Running {
                endpoint: "http://old".to_string()
            }
        );
        settings.finish_test_failed("http://old".to_string(), "network: refused".to_string());
        assert!(matches!(
            settings.test(),
            ConnectionTest::Failed { message, .. } if message.contains("refused")
        ));
    }
}
