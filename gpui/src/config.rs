//! Connection settings: endpoint and bearer token.
//!
//! The desktop client reads `~/.config/favetto/gpui.toml` (optional) and falls
//! back to the daemon's default local endpoint and the token file the TUI
//! already uses (`~/.local/share/favetto/token`).
//!
//! Endpoint input follows **Postel's Law** (docs/design/gpui-client.md §2): the
//! user may type `127.0.0.1:7878`, `http://127.0.0.1:7878/`, or paste the full
//! `/rpc` URL from the API reference. [`normalize_endpoint`] accepts all of them
//! and yields one canonical base URL, so [`ClientConfig::rpc_url`] and
//! [`ClientConfig::events_url`] can never disagree about where the daemon lives.

#![allow(dead_code)] // The test-only helpers (`save_to`, `rpc_url`, …) keep the file format and its callers together.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The daemon a fresh install talks to.
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:7878";

/// Well-known daemon paths, appended to the normalized endpoint.
pub const RPC_PATH: &str = "/rpc";
/// The authenticated SSE push channel.
pub const EVENTS_PATH: &str = "/events";

/// The appearance preference stored in `gpui.toml`.
///
/// `System` follows the operating system and is the default, so a fresh
/// install keeps matching the desktop environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    /// Follow the operating system's light/dark appearance.
    #[default]
    System,
    /// Always use the dark palette.
    Dark,
    /// Always use the light palette.
    Light,
}

impl ThemeChoice {
    /// The label shown by the Appearance controls.
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    /// Cycle System → Dark → Light → System (the keyboard activate action).
    pub fn cycle(self) -> Self {
        match self {
            Self::System => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::System,
        }
    }
}

/// The row density preference stored in `gpui.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    /// 32 px rows and the full spacing scale.
    #[default]
    Comfortable,
    /// Tighter spacing for short windows and dense lists.
    Compact,
}

impl Density {
    /// The label shown by the Appearance controls.
    pub fn label(self) -> &'static str {
        match self {
            Self::Comfortable => "Comfortable",
            Self::Compact => "Compact",
        }
    }

    /// Toggle between the two densities.
    pub fn toggled(self) -> Self {
        match self {
            Self::Comfortable => Self::Compact,
            Self::Compact => Self::Comfortable,
        }
    }
}

/// The default presentation of agent reasoning rows, stored in `gpui.toml`.
///
/// A reasoning run always starts expanded while it streams so progress stays
/// visible; this setting applies once the run finishes, and an explicit per-row
/// toggle always wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    /// Show the reasoning body unless the user folds that row.
    #[default]
    Expanded,
    /// Fold finished reasoning rows unless the user expands that row.
    Collapsed,
}

impl Thinking {
    /// The label shown by the Settings controls.
    pub fn label(self) -> &'static str {
        match self {
            Self::Expanded => "Expanded",
            Self::Collapsed => "Collapsed",
        }
    }

    /// Whether a finished reasoning row is expanded by default.
    pub fn is_expanded(self) -> bool {
        matches!(self, Self::Expanded)
    }

    /// Toggle between the two presentation choices.
    pub fn toggled(self) -> Self {
        match self {
            Self::Expanded => Self::Collapsed,
            Self::Collapsed => Self::Expanded,
        }
    }
}

/// Default terminal settings stored in `gpui.toml`.
pub const DEFAULT_TERMINAL_FONT_FAMILY: &str = "monospace";
/// The terminal font size in pixels when none is configured.
pub const DEFAULT_TERMINAL_FONT_SIZE: f32 = 13.0;
/// The smallest font size Settings accepts, in pixels.
pub const MIN_TERMINAL_FONT_SIZE: f32 = 8.0;
/// The largest font size Settings accepts, in pixels.
pub const MAX_TERMINAL_FONT_SIZE: f32 = 32.0;
/// Line height as a fraction of the font size. 13 px stays at 18 px.
const TERMINAL_LINE_HEIGHT_FACTOR: f32 = 1.4;
/// Concrete monospace families tried when the configured/generic family is
/// unavailable. The default `monospace` is a generic name GPUI does not resolve
/// directly on every platform, so picking a real installed face keeps cells
/// aligned.
const TERMINAL_FONT_FALLBACKS: &[&str] = &[
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Ubuntu Mono",
    "JetBrains Mono",
    "Fira Code",
    "Lilex",
    "Cascadia Mono",
    "SF Mono",
    "Menlo",
    "Consolas",
    "Courier New",
];

/// Local terminal preferences stored under `[terminal]` in `gpui.toml`.
///
/// All fields are optional on disk. The shell path is validated before every
/// spawn; when it is unset the PTY falls back to `$SHELL` and then alacritty's
/// platform default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    /// Font family used to shape rows and measure cell width.
    pub font_family: String,
    /// Font size in pixels; line height and PTY cell dimensions follow it.
    pub font_size: f32,
    /// Optional shell override. `None` falls back to `$SHELL`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Optional arguments passed to the configured shell.
    #[serde(alias = "shell_args", skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            font_family: DEFAULT_TERMINAL_FONT_FAMILY.to_string(),
            font_size: DEFAULT_TERMINAL_FONT_SIZE,
            shell: None,
            args: Vec::new(),
        }
    }
}

/// Why a font size cannot be used by the terminal or Settings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalFontSizeError {
    /// The input was blank or not a number.
    #[error("Enter a terminal font size in pixels, for example 13.")]
    NotANumber,
    /// The number was outside the safe range (or not finite).
    #[error("Terminal font size must be between 8 and 32 px (got {0}).")]
    OutOfRange(String),
}

/// Validate a numeric font size (finite, within the safe range).
pub fn validate_terminal_font_size(size: f32) -> Result<f32, TerminalFontSizeError> {
    if !size.is_finite() || !(MIN_TERMINAL_FONT_SIZE..=MAX_TERMINAL_FONT_SIZE).contains(&size) {
        Err(TerminalFontSizeError::OutOfRange(size.to_string()))
    } else {
        Ok(size)
    }
}

/// Parse the Settings text field into a validated pixel size.
pub fn parse_terminal_font_size(input: &str) -> Result<f32, TerminalFontSizeError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(TerminalFontSizeError::NotANumber);
    }
    let value: f32 = trimmed
        .parse()
        .map_err(|_| TerminalFontSizeError::NotANumber)?;
    validate_terminal_font_size(value)
        .map_err(|_| TerminalFontSizeError::OutOfRange(trimmed.to_string()))
}

/// Format a font size for the Settings text field, dropping a trailing `.0`.
pub fn format_terminal_font_size(size: f32) -> String {
    if size.fract().abs() < f32::EPSILON {
        format!("{}", size as i64)
    } else {
        format!("{size}")
    }
}

/// Line height in pixels derived from the configured font size.
pub fn terminal_line_height(font_size: f32) -> f32 {
    let size = validate_terminal_font_size(font_size).unwrap_or(DEFAULT_TERMINAL_FONT_SIZE);
    (size * TERMINAL_LINE_HEIGHT_FACTOR).round().max(size + 2.0)
}

fn installed_terminal_font(family: &str, available: &[String]) -> Option<String> {
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    available
        .iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(family))
        .cloned()
}

/// Whether an explicitly configured family is installed.
pub fn terminal_font_family_installed(family: &str, available: &[String]) -> bool {
    installed_terminal_font(family, available).is_some()
}

/// Resolve the configured family to a usable installed face, with a monospace
/// fallback when it is missing (or when the config keeps the generic default).
pub fn resolve_terminal_font_family(configured: &str, available: &[String]) -> String {
    let configured = configured.trim();
    let generic = configured.is_empty() || configured.eq_ignore_ascii_case("monospace");
    if !generic {
        if let Some(installed) = installed_terminal_font(configured, available) {
            return installed;
        }
    }
    if let Some(fallback) = TERMINAL_FONT_FALLBACKS
        .iter()
        .find_map(|candidate| installed_terminal_font(candidate, available))
    {
        return fallback;
    }
    if !generic && available.is_empty() {
        // Headless/test text systems expose no font list; keep the request so a
        // caller can still shape with GPUI's fallback stack.
        return configured.to_string();
    }
    DEFAULT_TERMINAL_FONT_FAMILY.to_string()
}

/// Default editor/document font settings stored in `gpui.toml`.
pub const DEFAULT_EDITOR_FONT_FAMILY: &str = "monospace";
/// The editor/document font size in pixels when none is configured.
pub const DEFAULT_EDITOR_FONT_SIZE: f32 = 13.0;
/// The smallest editor/document font size Settings accepts, in pixels.
pub const MIN_EDITOR_FONT_SIZE: f32 = 8.0;
/// The largest editor/document font size Settings accepts, in pixels.
pub const MAX_EDITOR_FONT_SIZE: f32 = 32.0;
/// Line height as a fraction of the font size. 13 px stays at 18 px.
const EDITOR_LINE_HEIGHT_FACTOR: f32 = 1.4;
/// Estimated advance as a fraction of the font size for horizontal bounds.
const EDITOR_CHAR_WIDTH_FACTOR: f32 = 0.6;

/// Editor/document typography stored under `[editor]` in `gpui.toml`.
///
/// The shared read-only document view uses this for both the file viewer and
/// the Changes git diff. Defaults match the historical 13 px `monospace` rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorConfig {
    /// Monospace family used to shape document rows.
    pub font_family: String,
    /// Font size in pixels; line height, gutter and scroll metrics follow it.
    pub font_size: f32,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            font_family: DEFAULT_EDITOR_FONT_FAMILY.to_string(),
            font_size: DEFAULT_EDITOR_FONT_SIZE,
        }
    }
}

/// Why a font size cannot be used by the editor/document view or Settings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditorFontSizeError {
    /// The input was blank or not a number.
    #[error("Enter an editor font size in pixels, for example 13.")]
    NotANumber,
    /// The number was outside the safe range (or not finite).
    #[error("Editor font size must be between 8 and 32 px (got {0}).")]
    OutOfRange(String),
}

/// Validate a numeric editor/document font size (finite, within the safe range).
pub fn validate_editor_font_size(size: f32) -> Result<f32, EditorFontSizeError> {
    if !size.is_finite() || !(MIN_EDITOR_FONT_SIZE..=MAX_EDITOR_FONT_SIZE).contains(&size) {
        Err(EditorFontSizeError::OutOfRange(size.to_string()))
    } else {
        Ok(size)
    }
}

/// Parse the Settings text field into a validated editor/document pixel size.
pub fn parse_editor_font_size(input: &str) -> Result<f32, EditorFontSizeError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(EditorFontSizeError::NotANumber);
    }
    let value: f32 = trimmed
        .parse()
        .map_err(|_| EditorFontSizeError::NotANumber)?;
    validate_editor_font_size(value)
        .map_err(|_| EditorFontSizeError::OutOfRange(trimmed.to_string()))
}

/// Format an editor/document font size for the Settings text field.
pub fn format_editor_font_size(size: f32) -> String {
    if size.fract().abs() < f32::EPSILON {
        format!("{}", size as i64)
    } else {
        format!("{size}")
    }
}

/// Line height in pixels derived from the configured document font size.
pub fn editor_line_height(font_size: f32) -> f32 {
    let size = validate_editor_font_size(font_size).unwrap_or(DEFAULT_EDITOR_FONT_SIZE);
    (size * EDITOR_LINE_HEIGHT_FACTOR).round().max(size + 2.0)
}

/// Estimated monospace character advance for document horizontal geometry.
pub fn editor_char_width(font_size: f32) -> f32 {
    let size = validate_editor_font_size(font_size).unwrap_or(DEFAULT_EDITOR_FONT_SIZE);
    size * EDITOR_CHAR_WIDTH_FACTOR
}

fn normalize_editor(
    mut editor: EditorConfig,
    config_path: &Path,
    warnings: &mut Vec<String>,
) -> EditorConfig {
    let family = editor.font_family.trim();
    if family.is_empty() {
        warnings.push(format!(
            "{}: editor.font_family is empty; using {DEFAULT_EDITOR_FONT_FAMILY:?}",
            config_path.display()
        ));
        editor.font_family = DEFAULT_EDITOR_FONT_FAMILY.to_string();
    } else {
        editor.font_family = family.to_string();
    }
    if let Err(error) = validate_editor_font_size(editor.font_size) {
        warnings.push(format!(
            "{}: editor.font_size: {error}; using {DEFAULT_EDITOR_FONT_SIZE}",
            config_path.display()
        ));
        editor.font_size = DEFAULT_EDITOR_FONT_SIZE;
    }
    editor
}

/// Why a configured shell cannot be launched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShellError {
    /// No executable with that path/name exists.
    #[error("shell program {0:?} was not found")]
    NotFound(String),
    /// The path exists but is not an executable file.
    #[error("shell program {} is not an executable file", .0.display())]
    NotExecutable(PathBuf),
}

fn shell_candidate(path: PathBuf) -> Result<PathBuf, ShellError> {
    match fs::metadata(&path) {
        Ok(metadata) => {
            if metadata.is_file() && is_executable(&metadata) {
                Ok(path)
            } else {
                Err(ShellError::NotExecutable(path))
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            Err(ShellError::NotFound(path.display().to_string()))
        }
        Err(_) => Err(ShellError::NotExecutable(path)),
    }
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(metadata: &fs::Metadata) -> bool {
    metadata.is_file()
}

/// Resolve a configured shell path or command name (searched on `path_env`)
/// and verify it is an executable file before any process is spawned.
pub fn resolve_shell_program(program: &str, path_env: Option<&str>) -> Result<PathBuf, ShellError> {
    let program = program.trim();
    if program.is_empty() {
        return Err(ShellError::NotFound(String::new()));
    }
    let has_separator = program.contains('/') || (cfg!(windows) && program.contains('\\'));
    if has_separator {
        return shell_candidate(PathBuf::from(program));
    }
    let mut non_executable = None;
    if let Some(path_env) = path_env {
        for directory in std::env::split_paths(path_env) {
            match shell_candidate(directory.join(program)) {
                Ok(found) => return Ok(found),
                Err(ShellError::NotExecutable(path)) => {
                    if non_executable.is_none() {
                        non_executable = Some(path);
                    }
                }
                Err(ShellError::NotFound(_)) => {}
            }
        }
    }
    Err(non_executable
        .map(ShellError::NotExecutable)
        .unwrap_or_else(|| ShellError::NotFound(program.to_string())))
}

/// The shell program and arguments the runtime will launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedShell {
    pub program: String,
    pub args: Vec<String>,
}

/// Pick the configured shell, otherwise `$SHELL`, otherwise `None` so the PTY
/// uses alacritty's platform default. A configured program is validated first;
/// the environment fallback keeps its historical best-effort behaviour.
pub fn resolve_shell(
    config: &TerminalConfig,
    env_shell: Option<&str>,
    path_env: Option<&str>,
) -> Result<Option<ResolvedShell>, ShellError> {
    if let Some(program) = config
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let resolved = resolve_shell_program(program, path_env)?;
        return Ok(Some(ResolvedShell {
            program: resolved.to_string_lossy().into_owned(),
            args: config.args.clone(),
        }));
    }
    Ok(env_shell
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|program| ResolvedShell {
            program: program.to_string(),
            args: Vec::new(),
        }))
}

/// Why the shell-arguments text field could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShellArgsError {
    /// A quote was left open.
    #[error("Unterminated {0} quote in shell arguments.")]
    UnterminatedQuote(char),
    /// A trailing backslash escaped nothing.
    #[error("Trailing escape in shell arguments.")]
    TrailingEscape,
}

/// Split the Settings arguments field the way a POSIX shell tokenizes simple
/// whitespace/quoted arguments. `parse_shell_args(&format_shell_args(args))`
/// round-trips every argument, including spaces and quotes.
pub fn parse_shell_args(input: &str) -> Result<Vec<String>, ShellArgsError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars();
    while let Some(character) = chars.next() {
        if let Some(active) = quote {
            if character == active {
                quote = None;
            } else if character == '\\' && active == '"' {
                match chars.next() {
                    Some(next) => current.push(next),
                    None => return Err(ShellArgsError::TrailingEscape),
                }
            } else {
                current.push(character);
            }
        } else {
            match character {
                '\'' | '"' => {
                    quote = Some(character);
                    in_arg = true;
                }
                '\\' => match chars.next() {
                    Some(next) => {
                        current.push(next);
                        in_arg = true;
                    }
                    None => return Err(ShellArgsError::TrailingEscape),
                },
                value if value.is_whitespace() => {
                    if in_arg {
                        args.push(std::mem::take(&mut current));
                        in_arg = false;
                    }
                }
                value => {
                    current.push(value);
                    in_arg = true;
                }
            }
        }
    }
    if let Some(active) = quote {
        return Err(ShellArgsError::UnterminatedQuote(active));
    }
    if in_arg {
        args.push(current);
    }
    Ok(args)
}

/// Render arguments for the Settings text field.
pub fn format_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            let plain = !arg.is_empty()
                && arg.chars().all(|character| {
                    !character.is_whitespace() && !matches!(character, '\'' | '"' | '\\')
                });
            if plain {
                arg.clone()
            } else {
                let mut quoted = String::from("\"");
                for character in arg.chars() {
                    if matches!(character, '"' | '\\') {
                        quoted.push('\\');
                    }
                    quoted.push(character);
                }
                quoted.push('"');
                quoted
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_terminal(
    mut terminal: TerminalConfig,
    config_path: &Path,
    warnings: &mut Vec<String>,
) -> TerminalConfig {
    let family = terminal.font_family.trim();
    if family.is_empty() {
        warnings.push(format!(
            "{}: terminal.font_family is empty; using {DEFAULT_TERMINAL_FONT_FAMILY:?}",
            config_path.display()
        ));
        terminal.font_family = DEFAULT_TERMINAL_FONT_FAMILY.to_string();
    } else {
        terminal.font_family = family.to_string();
    }
    if let Err(error) = validate_terminal_font_size(terminal.font_size) {
        warnings.push(format!(
            "{}: terminal.font_size: {error}; using {DEFAULT_TERMINAL_FONT_SIZE}",
            config_path.display()
        ));
        terminal.font_size = DEFAULT_TERMINAL_FONT_SIZE;
    }
    terminal.shell = terminal
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if terminal.shell.is_none() && !terminal.args.is_empty() {
        warnings.push(format!(
            "{}: terminal.args is ignored without terminal.shell",
            config_path.display()
        ));
        terminal.args.clear();
    }
    terminal
}

/// Where the bearer token came from, so an `Unauthorized` state can point the
/// user at the file to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// `token = "…"` in `gpui.toml`.
    ConfigFile(PathBuf),
    /// The daemon's token file (`~/.local/share/favetto/token`).
    TokenFile(PathBuf),
    /// No token was configured; the path is where one would be read from.
    Missing(PathBuf),
}

impl TokenSource {
    /// A human-readable path for the connection banner / settings screen.
    pub fn label(&self) -> String {
        match self {
            Self::ConfigFile(path) => format!("{} (token = …)", path.display()),
            Self::TokenFile(path) => path.display().to_string(),
            Self::Missing(path) => format!("{} (file not found)", path.display()),
        }
    }

    /// The path the token was (or would be) read from.
    pub fn path(&self) -> &Path {
        match self {
            Self::ConfigFile(path) | Self::TokenFile(path) | Self::Missing(path) => path,
        }
    }
}

/// The effective connection settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientConfig {
    /// A normalized base URL (no trailing slash, no `/rpc` suffix).
    pub endpoint: String,
    /// The trimmed bearer token, if one was found.
    pub token: Option<String>,
    /// Where `token` came from, or where it was looked for.
    pub token_source: TokenSource,
    /// The `gpui.toml` path that was consulted (used when saving in Settings).
    pub config_path: PathBuf,
    /// The theme preference saved in `gpui.toml`.
    pub theme: ThemeChoice,
    /// The density preference saved in `gpui.toml`.
    pub density: Density,
    /// The reasoning-row presentation saved in `gpui.toml`.
    pub thinking: Thinking,
    /// The local terminal preferences saved in `gpui.toml`.
    pub terminal: TerminalConfig,
    /// The editor/document typography saved in `gpui.toml`.
    pub editor: EditorConfig,
    /// Non-fatal problems found while loading (a malformed config or token
    /// file). The connection still starts with defaults.
    pub warnings: Vec<String>,
}

impl ClientConfig {
    /// `POST` target: `{endpoint}/rpc`.
    pub fn rpc_url(&self) -> String {
        join_url(&self.endpoint, RPC_PATH)
    }

    /// `GET` target: `{endpoint}/events`.
    pub fn events_url(&self) -> String {
        join_url(&self.endpoint, EVENTS_PATH)
    }

    /// The token that belongs in `gpui.toml`, if any. A token read from the
    /// shared token file is deliberately not copied into the settings file:
    /// leaving it out keeps the file tiny and keeps the token in one place.
    pub fn token_override(&self) -> Option<&str> {
        match self.token_source {
            TokenSource::ConfigFile(_) => self.token.as_deref(),
            TokenSource::TokenFile(_) | TokenSource::Missing(_) => None,
        }
    }
}

/// The on-disk shape of `~/.config/favetto/gpui.toml`.
///
/// Every field is optional: a missing file, or an empty one, means "use the
/// defaults" (the local endpoint, the shared token file and system appearance).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct FileConfig {
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    theme: ThemeChoice,
    #[serde(default)]
    density: Density,
    #[serde(default)]
    thinking: Thinking,
    #[serde(default)]
    terminal: TerminalConfig,
    #[serde(default, alias = "document")]
    editor: EditorConfig,
}

/// `~/.config/favetto/gpui.toml` (respecting `XDG_CONFIG_HOME` via `dirs`).
pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("favetto")
        .join("gpui.toml")
}

/// `~/.local/share/favetto/token` (respecting `XDG_DATA_HOME` via `dirs`).
pub fn default_token_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("favetto")
        .join("token")
}

/// Load the default config and token files.
pub fn load() -> ClientConfig {
    load_from(&default_config_path(), &default_token_path())
}

/// Load from explicit paths (separated so tests never touch the user's home).
pub fn load_from(config_path: &Path, token_path: &Path) -> ClientConfig {
    let mut warnings = Vec::new();

    let file = match fs::read_to_string(config_path) {
        Ok(text) => match toml::from_str::<FileConfig>(&text) {
            Ok(file) => file,
            Err(err) => {
                warnings.push(format!("{}: {err}", config_path.display()));
                FileConfig::default()
            }
        },
        Err(err) if err.kind() == ErrorKind::NotFound => FileConfig::default(),
        Err(err) => {
            warnings.push(format!("{}: {err}", config_path.display()));
            FileConfig::default()
        }
    };

    let endpoint_input = file.endpoint.as_deref().unwrap_or_default();
    let endpoint = match validate_endpoint(endpoint_input) {
        Ok(endpoint) => endpoint,
        Err(err) => {
            if !endpoint_input.trim().is_empty() {
                warnings.push(format!(
                    "{}: endpoint {:?}: {err}",
                    config_path.display(),
                    endpoint_input
                ));
            }
            DEFAULT_ENDPOINT.to_string()
        }
    };

    // A token in `gpui.toml` wins; otherwise fall back to the shared token file.
    let config_token = file
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let (token, token_source) = match config_token {
        Some(token) => (
            Some(token.to_string()),
            TokenSource::ConfigFile(config_path.to_path_buf()),
        ),
        None => match fs::read_to_string(token_path) {
            Ok(raw) => {
                let token = raw.trim();
                if token.is_empty() {
                    (None, TokenSource::Missing(token_path.to_path_buf()))
                } else {
                    (
                        Some(token.to_string()),
                        TokenSource::TokenFile(token_path.to_path_buf()),
                    )
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                (None, TokenSource::Missing(token_path.to_path_buf()))
            }
            Err(err) => {
                warnings.push(format!("{}: {err}", token_path.display()));
                (None, TokenSource::Missing(token_path.to_path_buf()))
            }
        },
    };

    let terminal = normalize_terminal(file.terminal.clone(), config_path, &mut warnings);
    let editor = normalize_editor(file.editor.clone(), config_path, &mut warnings);

    ClientConfig {
        endpoint,
        token,
        token_source,
        config_path: config_path.to_path_buf(),
        theme: file.theme,
        density: file.density,
        thinking: file.thinking,
        terminal,
        editor,
        warnings,
    }
}

/// Persist `endpoint` and (optionally) `token` to `gpui.toml`, keeping the
/// default appearance.
///
/// Used by tests and by callers that only change the connection; Settings uses
/// [`save_settings_to`] so the appearance survives a connection edit.
pub fn save_to(config_path: &Path, endpoint: &str, token: Option<&str>) -> std::io::Result<()> {
    save_settings_to(
        config_path,
        endpoint,
        token,
        ThemeChoice::default(),
        Density::default(),
        Thinking::default(),
        &TerminalConfig::default(),
    )
}

/// Persist the complete settings file: connection plus appearance.
///
/// Keeps the historical signature (editor typography resets to its default);
/// Settings uses [`save_settings_with_editor_to`] so both font groups survive
/// every save.
pub fn save_settings_to(
    config_path: &Path,
    endpoint: &str,
    token: Option<&str>,
    theme: ThemeChoice,
    density: Density,
    thinking: Thinking,
    terminal: &TerminalConfig,
) -> std::io::Result<()> {
    save_settings_with_editor_to(
        config_path,
        endpoint,
        token,
        theme,
        density,
        thinking,
        terminal,
        &EditorConfig::default(),
    )
}

/// Persist the complete settings file including editor/document typography.
#[allow(clippy::too_many_arguments)]
pub fn save_settings_with_editor_to(
    config_path: &Path,
    endpoint: &str,
    token: Option<&str>,
    theme: ThemeChoice,
    density: Density,
    thinking: Thinking,
    terminal: &TerminalConfig,
    editor: &EditorConfig,
) -> std::io::Result<()> {
    let file = FileConfig {
        endpoint: Some(normalize_endpoint(endpoint)),
        token: token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string),
        theme,
        density,
        thinking,
        terminal: terminal.clone(),
        editor: editor.clone(),
    };
    let text = toml::to_string(&file).unwrap_or_default();
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(config_path, text)
}

/// A precise reason an endpoint cannot be used, so Settings can say what to fix
/// instead of silently falling back to the default daemon (Postel's Law still
/// accepts every common shape; it just refuses impossible ones).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EndpointError {
    /// The field was left blank.
    #[error("Enter a daemon address such as 127.0.0.1:7878.")]
    Empty,
    /// Whitespace in the middle of an address.
    #[error("The daemon address must not contain spaces.")]
    Whitespace,
    /// A scheme other than `http`/`https`.
    #[error("Only http:// and https:// are supported, not {0}://.")]
    UnsupportedScheme(String),
    /// Nothing that names a host.
    #[error("Enter a host name or IP address after the scheme, such as 127.0.0.1:7878.")]
    MissingHost,
    /// The address includes credentials, which this client does not support.
    #[error("Remove the username/password from the address; the token is configured separately.")]
    Credentials,
    /// A query string or fragment does not belong on a daemon base URL.
    #[error("A daemon address cannot include a query string or fragment.")]
    Query,
    /// The URL parser could not make sense of the address.
    #[error("{input:?} is not a valid daemon address: {reason}")]
    Invalid {
        /// What the user typed.
        input: String,
        /// The parser's explanation.
        reason: String,
    },
}

/// Validate and normalize a user-entered endpoint into a canonical base URL.
///
/// Accepts `host:port`, `http(s)://host[:port][/path]`, a full `/rpc` or
/// `/events` URL, surrounding whitespace, and trailing slashes. Unlike
/// [`normalize_endpoint`], an unusable address is reported precisely instead of
/// silently falling back to the default daemon.
pub fn validate_endpoint(input: &str) -> Result<String, EndpointError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(EndpointError::Empty);
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(EndpointError::Whitespace);
    }

    let (scheme, rest) = match trimmed.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(EndpointError::UnsupportedScheme(scheme));
            }
            (scheme, rest.to_string())
        }
        None => ("http".to_string(), trimmed.to_string()),
    };

    // `host:port/rpc/` → `host:port/rpc` → `host:port`.
    let mut rest = rest.trim_matches('/').to_string();
    for path in [RPC_PATH, EVENTS_PATH] {
        if let Some(base) = rest.strip_suffix(path) {
            rest = base.trim_end_matches('/').to_string();
        }
    }
    if rest.is_empty() {
        return Err(EndpointError::MissingHost);
    }

    let candidate = format!("{scheme}://{rest}");
    let url = reqwest::Url::parse(&candidate).map_err(|err| EndpointError::Invalid {
        input: trimmed.to_string(),
        reason: err.to_string(),
    })?;
    if url.host_str().is_none_or(str::is_empty) {
        return Err(EndpointError::MissingHost);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EndpointError::Credentials);
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(EndpointError::Query);
    }

    Ok(format!("{scheme}://{rest}"))
}

/// Normalize a user-entered endpoint into a canonical base URL.
///
/// Accepts the same forms as [`validate_endpoint`]. Anything unusable falls
/// back to [`DEFAULT_ENDPOINT`] so a malformed config file still connects to
/// the local daemon; Settings uses [`validate_endpoint`] to show the fix first.
pub fn normalize_endpoint(input: &str) -> String {
    validate_endpoint(input).unwrap_or_else(|_| DEFAULT_ENDPOINT.to_string())
}

/// `POST` target for an endpoint in any accepted form.
pub fn rpc_url_for(endpoint: &str) -> String {
    join_url(&normalize_endpoint(endpoint), RPC_PATH)
}

/// `GET` target for an endpoint in any accepted form.
pub fn events_url_for(endpoint: &str) -> String {
    join_url(&normalize_endpoint(endpoint), EVENTS_PATH)
}

/// Join a normalized base to a daemon path.
fn join_url(base: &str, path: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "favetto-gpui-config-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn endpoint_accepts_host_port_and_schemes() {
        assert_eq!(
            normalize_endpoint("127.0.0.1:7878"),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            normalize_endpoint("  localhost:7878  "),
            "http://localhost:7878"
        );
        assert_eq!(
            normalize_endpoint("http://127.0.0.1:7878/"),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            normalize_endpoint("HTTPS://favetto.example.com"),
            "https://favetto.example.com"
        );
    }

    #[test]
    fn endpoint_strips_daemon_paths_and_trailing_slashes() {
        assert_eq!(
            normalize_endpoint("http://127.0.0.1:7878/rpc"),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            normalize_endpoint("http://127.0.0.1:7878/rpc/"),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            normalize_endpoint("https://example.com/events"),
            "https://example.com"
        );
        // A path prefix is preserved: only the well-known suffix is removed.
        assert_eq!(
            normalize_endpoint("https://example.com/favetto/rpc"),
            "https://example.com/favetto"
        );
    }

    #[test]
    fn endpoint_falls_back_for_unusable_input() {
        for input in ["", "   ", "http://", "https://", "ftp://example.com", "a b"] {
            assert_eq!(
                normalize_endpoint(input),
                DEFAULT_ENDPOINT,
                "input {input:?}"
            );
        }
    }

    #[test]
    fn urls_are_joined_without_double_slashes() {
        let config = ClientConfig {
            endpoint: "http://host:7878".to_string(),
            token: None,
            token_source: TokenSource::Missing(PathBuf::from("/token")),
            config_path: PathBuf::from("/gpui.toml"),
            theme: ThemeChoice::System,
            density: Density::Comfortable,
            thinking: Thinking::Expanded,
            terminal: TerminalConfig::default(),
            editor: EditorConfig::default(),
            warnings: Vec::new(),
        };
        assert_eq!(config.rpc_url(), "http://host:7878/rpc");
        assert_eq!(config.events_url(), "http://host:7878/events");
    }

    #[test]
    fn endpoint_validation_explains_each_rejection() {
        assert_eq!(validate_endpoint("  "), Err(EndpointError::Empty));
        assert_eq!(
            validate_endpoint("localhost:7878 please"),
            Err(EndpointError::Whitespace)
        );
        assert_eq!(
            validate_endpoint("ftp://example.com"),
            Err(EndpointError::UnsupportedScheme("ftp".to_string()))
        );
        assert!(matches!(
            validate_endpoint("http://"),
            Err(EndpointError::MissingHost)
        ));
        assert!(matches!(
            validate_endpoint("user:pass@example.com:7878"),
            Err(EndpointError::Credentials)
        ));
        assert!(matches!(
            validate_endpoint("http://127.0.0.1:7878?token=x"),
            Err(EndpointError::Query)
        ));
        assert!(matches!(
            validate_endpoint("127.0.0.1:notaport"),
            Err(EndpointError::Invalid { .. })
        ));

        // Every accepted form normalizes to one base URL.
        assert_eq!(
            validate_endpoint("127.0.0.1:7878"),
            Ok("http://127.0.0.1:7878".to_string())
        );
        assert_eq!(
            validate_endpoint("https://example.com/favetto/rpc/"),
            Ok("https://example.com/favetto".to_string())
        );
    }

    #[test]
    fn theme_and_density_round_trip_through_the_config_file() {
        let dir = temp_dir("appearance");
        let config_path = dir.join("gpui.toml");
        save_settings_to(
            &config_path,
            "127.0.0.1:7878",
            None,
            ThemeChoice::Dark,
            Density::Compact,
            Thinking::Collapsed,
            &TerminalConfig::default(),
        )
        .expect("save");

        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(config.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(config.theme, ThemeChoice::Dark);
        assert_eq!(config.density, Density::Compact);
        assert_eq!(config.thinking, Thinking::Collapsed);
        assert!(config.token.is_none());
        assert!(config.token_override().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_token_from_the_shared_file_is_not_copied_into_the_settings_file() {
        let dir = temp_dir("token-source");
        let token_path = dir.join("token");
        fs::write(&token_path, "shared").expect("write token");

        let from_file = load_from(&dir.join("gpui.toml"), &token_path);
        assert_eq!(from_file.token.as_deref(), Some("shared"));
        assert_eq!(from_file.token_override(), None);

        let config_path = dir.join("gpui.toml");
        fs::write(&config_path, "token = \"override\"\n").expect("write config");
        let from_config = load_from(&config_path, &token_path);
        assert_eq!(from_config.token_override(), Some("override"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_files_yield_the_default_endpoint_and_no_token() {
        let dir = temp_dir("missing");
        let config = load_from(&dir.join("gpui.toml"), &dir.join("token"));
        assert_eq!(config.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(config.token, None);
        assert!(matches!(config.token_source, TokenSource::Missing(_)));
        assert!(config.warnings.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn token_file_is_trimmed_and_used_as_a_fallback() {
        let dir = temp_dir("token");
        let token_path = dir.join("token");
        fs::write(&token_path, "  secret-token\n").expect("write token");

        let config = load_from(&dir.join("gpui.toml"), &token_path);
        assert_eq!(config.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(config.token.as_deref(), Some("secret-token"));
        assert!(matches!(config.token_source, TokenSource::TokenFile(_)));
        assert!(config.token_source.label().ends_with("token"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn config_file_endpoint_and_token_take_precedence() {
        let dir = temp_dir("config");
        let config_path = dir.join("gpui.toml");
        let token_path = dir.join("token");
        fs::write(&token_path, "file-token").expect("write token");
        fs::write(
            &config_path,
            "endpoint = \"192.168.1.10:9000/rpc\"\ntoken = \" config-token \"\n",
        )
        .expect("write config");

        let config = load_from(&config_path, &token_path);
        assert_eq!(config.endpoint, "http://192.168.1.10:9000");
        assert_eq!(config.token.as_deref(), Some("config-token"));
        assert!(matches!(config.token_source, TokenSource::ConfigFile(_)));
        assert!(config.warnings.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_config_warns_and_falls_back() {
        let dir = temp_dir("bad");
        let config_path = dir.join("gpui.toml");
        fs::write(&config_path, "endpoint = [not toml").expect("write config");

        let config = load_from(&config_path, &dir.join("token"));
        assert_eq!(config.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(config.warnings.len(), 1);
        assert!(config.warnings[0].contains("gpui.toml"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_settings_round_trip_through_the_config_file() {
        let dir = temp_dir("terminal-roundtrip");
        let config_path = dir.join("gpui.toml");
        let terminal = TerminalConfig {
            font_family: "DejaVu Sans Mono".to_string(),
            font_size: 16.0,
            shell: Some("/bin/sh".to_string()),
            args: vec!["-l".to_string(), "two words".to_string()],
        };
        save_settings_to(
            &config_path,
            "127.0.0.1:7878",
            None,
            ThemeChoice::Dark,
            Density::Compact,
            Thinking::Collapsed,
            &terminal,
        )
        .expect("save");

        let text = fs::read_to_string(&config_path).expect("read config");
        assert!(text.contains("[terminal]"));
        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(config.terminal, terminal);
        assert_eq!(config.theme, ThemeChoice::Dark);
        assert!(!config.warnings.iter().any(|w| w.contains("terminal")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_settings_accept_shell_args_alias_and_warn_on_invalid_values() {
        let dir = temp_dir("terminal-invalid");
        let config_path = dir.join("gpui.toml");
        fs::write(
            &config_path,
            "[terminal]\nfont_family = \"  \"\nfont_size = 999\nshell_args = [\"-l\"]\n",
        )
        .expect("write config");
        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(
            config.terminal.font_family,
            DEFAULT_TERMINAL_FONT_FAMILY.to_string()
        );
        assert_eq!(config.terminal.font_size, DEFAULT_TERMINAL_FONT_SIZE);
        assert!(config.terminal.args.is_empty());
        assert_eq!(config.warnings.len(), 3);
        assert!(config.warnings.iter().any(|w| w.contains("font_family")));
        assert!(config.warnings.iter().any(|w| w.contains("font_size")));
        assert!(config.warnings.iter().any(|w| w.contains("args")));

        // The `shell_args` alias is accepted when a shell is present.
        fs::write(
            &config_path,
            "[terminal]\nshell = \"/bin/sh\"\nshell_args = [\"-l\"]\n",
        )
        .expect("write config");
        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(config.terminal.args, vec!["-l".to_string()]);
        assert!(config.warnings.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_font_size_validation_and_line_height_scale() {
        assert_eq!(parse_terminal_font_size(" 13 "), Ok(13.0));
        assert_eq!(parse_terminal_font_size("16.5"), Ok(16.5));
        assert_eq!(
            parse_terminal_font_size(""),
            Err(TerminalFontSizeError::NotANumber)
        );
        assert_eq!(
            parse_terminal_font_size("large"),
            Err(TerminalFontSizeError::NotANumber)
        );
        assert!(matches!(
            parse_terminal_font_size("7"),
            Err(TerminalFontSizeError::OutOfRange(_))
        ));
        assert!(matches!(
            parse_terminal_font_size("33"),
            Err(TerminalFontSizeError::OutOfRange(_))
        ));
        assert!(matches!(
            parse_terminal_font_size("NaN"),
            Err(TerminalFontSizeError::OutOfRange(_))
        ));
        assert_eq!(format_terminal_font_size(13.0), "13");
        assert_eq!(format_terminal_font_size(13.5), "13.5");
        assert_eq!(terminal_line_height(13.0), 18.0);
        assert_eq!(terminal_line_height(20.0), 28.0);
    }

    #[test]
    fn terminal_font_family_resolves_to_a_monospace_fallback() {
        let available = vec![
            "Arial".to_string(),
            "DejaVu Sans Mono".to_string(),
            "Liberation Mono".to_string(),
        ];
        assert_eq!(
            resolve_terminal_font_family("monospace", &available),
            "DejaVu Sans Mono"
        );
        assert_eq!(
            resolve_terminal_font_family("Missing Mono", &available),
            "DejaVu Sans Mono"
        );
        assert_eq!(resolve_terminal_font_family("Arial", &available), "Arial");
        assert_eq!(resolve_terminal_font_family("missing", &[]), "missing");
        assert!(terminal_font_family_installed("arial", &available));
        assert!(!terminal_font_family_installed("Missing Mono", &available));
    }

    #[test]
    fn shell_args_text_round_trips() {
        let args = vec![
            "-l".to_string(),
            "two words".to_string(),
            "quote\"inside".to_string(),
            "single'quote".to_string(),
            "back\\slash".to_string(),
            String::new(),
        ];
        let text = format_shell_args(&args);
        assert_eq!(parse_shell_args(&text), Ok(args));
        assert_eq!(
            parse_shell_args("  -l  --login "),
            Ok(vec!["-l".to_string(), "--login".to_string()])
        );
        assert_eq!(
            parse_shell_args("'a b' \"c d\""),
            Ok(vec!["a b".to_string(), "c d".to_string()])
        );
        assert_eq!(
            parse_shell_args("\"unterminated"),
            Err(ShellArgsError::UnterminatedQuote('"'))
        );
        assert_eq!(
            parse_shell_args("foo\\"),
            Err(ShellArgsError::TrailingEscape)
        );
    }

    #[cfg(unix)]
    #[test]
    fn shell_resolution_validates_configured_program_and_falls_back() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("shell-resolution");
        let executable = dir.join("custom-shell");
        fs::write(&executable, b"#!/bin/sh\n").expect("write shell");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("chmod");
        let not_executable = dir.join("not-executable");
        fs::write(&not_executable, b"#!/bin/sh\n").expect("write file");
        fs::set_permissions(&not_executable, fs::Permissions::from_mode(0o644)).expect("chmod");
        let missing = dir.join("missing-shell");
        let path_env = dir.to_string_lossy().to_string();

        assert_eq!(
            resolve_shell_program(&executable.to_string_lossy(), None),
            Ok(executable.clone())
        );
        assert_eq!(
            resolve_shell_program("custom-shell", Some(&path_env)),
            Ok(executable.clone())
        );
        assert!(matches!(
            resolve_shell_program(&not_executable.to_string_lossy(), None),
            Err(ShellError::NotExecutable(_))
        ));
        assert!(matches!(
            resolve_shell_program(&missing.to_string_lossy(), None),
            Err(ShellError::NotFound(_))
        ));
        assert!(matches!(
            resolve_shell_program("definitely-not-on-path", Some(&path_env)),
            Err(ShellError::NotFound(_))
        ));

        let configured = TerminalConfig {
            font_family: DEFAULT_TERMINAL_FONT_FAMILY.to_string(),
            font_size: DEFAULT_TERMINAL_FONT_SIZE,
            shell: Some(executable.to_string_lossy().into_owned()),
            args: vec!["-l".to_string()],
        };
        let resolved = resolve_shell(&configured, Some("/bin/fallback"), None)
            .expect("configured shell resolves")
            .expect("configured shell is used");
        assert_eq!(resolved.program, executable.to_string_lossy());
        assert_eq!(resolved.args, vec!["-l".to_string()]);

        let unset = TerminalConfig::default();
        let fallback = resolve_shell(&unset, Some("/bin/fallback"), None)
            .expect("env fallback has no validation")
            .expect("env shell is used");
        assert_eq!(fallback.program, "/bin/fallback");
        assert!(fallback.args.is_empty());
        assert_eq!(resolve_shell(&unset, None, None), Ok(None));

        let bad = TerminalConfig {
            shell: Some(missing.to_string_lossy().into_owned()),
            ..TerminalConfig::default()
        };
        assert!(matches!(
            resolve_shell(&bad, Some("/bin/fallback"), None),
            Err(ShellError::NotFound(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn editor_settings_round_trip_through_the_config_file() {
        let dir = temp_dir("editor-roundtrip");
        let config_path = dir.join("gpui.toml");
        let editor = EditorConfig {
            font_family: "Liberation Mono".to_string(),
            font_size: 17.0,
        };
        save_settings_with_editor_to(
            &config_path,
            "127.0.0.1:7878",
            None,
            ThemeChoice::System,
            Density::Comfortable,
            Thinking::Expanded,
            &TerminalConfig::default(),
            &editor,
        )
        .expect("save");

        let text = fs::read_to_string(&config_path).expect("read config");
        assert!(text.contains("[editor]"));
        assert!(text.contains("[terminal]"));
        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(config.editor, editor);
        assert!(!config.warnings.iter().any(|w| w.contains("editor")));

        // `[document]` is accepted as an alias for the same table.
        let mut config = config;
        config.editor = EditorConfig {
            font_family: "DejaVu Sans Mono".to_string(),
            font_size: 15.0,
        };
        save_settings_with_editor_to(
            &config_path,
            "127.0.0.1:7878",
            None,
            config.theme,
            config.density,
            config.thinking,
            &config.terminal,
            &config.editor,
        )
        .expect("save");
        let aliased = fs::read_to_string(&config_path)
            .expect("read config")
            .replace("[editor]", "[document]");
        fs::write(&config_path, aliased).expect("write alias");
        let loaded = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(loaded.editor.font_family, "DejaVu Sans Mono");
        assert_eq!(loaded.editor.font_size, 15.0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn editor_settings_warn_and_fall_back_on_invalid_values() {
        let dir = temp_dir("editor-invalid");
        let config_path = dir.join("gpui.toml");
        fs::write(
            &config_path,
            "[editor]\nfont_family = \"  \"\nfont_size = 999\n",
        )
        .expect("write config");
        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(
            config.editor.font_family,
            DEFAULT_EDITOR_FONT_FAMILY.to_string()
        );
        assert_eq!(config.editor.font_size, DEFAULT_EDITOR_FONT_SIZE);
        assert_eq!(config.warnings.len(), 2);
        assert!(config
            .warnings
            .iter()
            .any(|w| w.contains("editor.font_family")));
        assert!(config
            .warnings
            .iter()
            .any(|w| w.contains("editor.font_size")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn editor_font_size_validation_and_metrics_scale() {
        assert_eq!(parse_editor_font_size(" 13 "), Ok(13.0));
        assert_eq!(parse_editor_font_size("16.5"), Ok(16.5));
        assert_eq!(
            parse_editor_font_size(""),
            Err(EditorFontSizeError::NotANumber)
        );
        assert_eq!(
            parse_editor_font_size("large"),
            Err(EditorFontSizeError::NotANumber)
        );
        assert!(matches!(
            parse_editor_font_size("7"),
            Err(EditorFontSizeError::OutOfRange(_))
        ));
        assert!(matches!(
            parse_editor_font_size("33"),
            Err(EditorFontSizeError::OutOfRange(_))
        ));
        assert_eq!(format_editor_font_size(13.0), "13");
        assert_eq!(format_editor_font_size(13.5), "13.5");
        assert_eq!(editor_line_height(13.0), 18.0);
        assert_eq!(editor_line_height(20.0), 28.0);
        assert_eq!(editor_char_width(13.0), 7.8);
        assert_eq!(editor_char_width(20.0), 12.0);
    }

    #[test]
    fn save_round_trips_through_load() {
        let dir = temp_dir("save");
        let config_path = dir.join("gpui.toml");
        save_to(&config_path, "https://example.com/rpc", Some(" tok ")).expect("save");

        let config = load_from(&config_path, &dir.join("missing-token"));
        assert_eq!(config.endpoint, "https://example.com");
        assert_eq!(config.token.as_deref(), Some("tok"));
        let _ = fs::remove_dir_all(dir);
    }
}
