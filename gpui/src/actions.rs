//! The shell's action vocabulary.
//!
//! Every command is declared as a GPUI action and bound in [`bindings`] against
//! a `key_context`; no view compares raw key strings for shortcuts. The keyboard
//! model is therefore discoverable (`?`), rebindable in one place, and testable
//! independently of the keymap.
//!
//! The root view renders its key context from the live state (`Root`, plus
//! `Inbox`, `Search` or `Confirm` as appropriate), so typed search text never
//! triggers the `g`-jumps, `r` or `?` bindings. The more specific bindings are
//! registered last: GPUI resolves equal-depth matches by binding order.

use gpui::{actions, Action, KeyBinding};

use crate::file_ref::{OpenFileRequest, RevealFileRequest};
use crate::routes::Route;

actions!(
    favetto,
    [
        /// Open or close the command palette (`⌘K` / `Ctrl+K`).
        TogglePalette,
        /// Open or close the Ctrl+P quick-launch picker.
        QuickLaunchTask,
        /// Move the quick-launch picker selection up.
        QuickTaskUp,
        /// Move the quick-launch picker selection down.
        QuickTaskDown,
        /// Open the launcher for the highlighted quick-launch task.
        QuickTaskConfirm,
        /// Move keyboard focus to the next tab stop (Tab).
        FocusNext,
        /// Move keyboard focus to the previous tab stop (Shift+Tab).
        FocusPrev,
        /// Close the topmost overlay, or step back from a pushed detail.
        CloseOverlay,
        /// Open or close the shortcut sheet (`?`).
        ToggleShortcuts,
        /// Open or close the bottom terminal panel (`Ctrl+backtick` or `Ctrl+²`).
        ToggleTerminal,
        /// Open a new terminal tab in the active repository (`Ctrl+~` or `Ctrl+³`).
        TerminalNewTab,
        /// Close the focused terminal tab (`Ctrl+Shift+W`).
        TerminalCloseTab,
        /// Switch to the next terminal tab (`Ctrl+PageDown`).
        TerminalNextTab,
        /// Switch to the previous terminal tab (`Ctrl+PageUp`).
        TerminalPrevTab,
        /// Open the repository picker from the terminal's empty state.
        TerminalChooseRepo,
        /// Open or close the left-docked Files panel (`Mod+Shift+E`).
        ToggleFilesPanel,
        /// Open the searchable repository switcher (the top-bar button or palette).
        SwitchRepository,
        /// Move the Files tree selection up.
        FilesUp,
        /// Move the Files tree selection down.
        FilesDown,
        /// Jump to the first Files tree row.
        FilesHome,
        /// Jump to the last Files tree row.
        FilesEnd,
        /// Move the Files tree selection one page up.
        FilesPageUp,
        /// Move the Files tree selection one page down.
        FilesPageDown,
        /// Expand a directory or move into its first child (→).
        FilesExpand,
        /// Collapse a directory or move to its parent (←).
        FilesCollapse,
        /// Expand every directory (Mod+→).
        FilesExpandAll,
        /// Collapse every directory (Mod+←).
        FilesCollapseAll,
        /// Toggle a directory or activate a file (Enter/Space).
        FilesActivate,
        /// Copy the highlighted repo-relative path (c).
        FilesCopyPath,
        /// Refresh the repository file snapshot (r).
        FilesRefresh,
        /// Focus the Files panel filter (/).
        FilesSearch,
        /// Close the read-only file viewer and restore focus.
        FileViewerClose,
        /// Reload the file currently open in the viewer (r).
        FileViewerReload,
        /// Copy the viewer's repo-relative path (c).
        FileViewerCopyPath,
        /// Copy the loaded file text into the clipboard.
        FileViewerCopyFile,
        /// Copy the active selection inside the viewer document.
        FileViewerCopySelection,
        /// Jump to the Inbox.
        GoInbox,
        /// Legacy `g t` alias for the merged Inbox surface.
        GoTasks,
        /// Jump to the Changes diff review surface.
        GoChanges,
        /// Show the previous file in the Changes file list (`[`).
        DiffPrevFile,
        /// Show the next file in the Changes file list (`]`).
        DiffNextFile,
        /// Scroll the diff body up one row.
        DiffScrollUp,
        /// Scroll the diff body down one row.
        DiffScrollDown,
        /// Scroll the diff body up one page.
        DiffScrollPageUp,
        /// Scroll the diff body down one page.
        DiffScrollPageDown,
        /// Refresh the Changes target list and diff (`r`).
        DiffRefresh,
        /// Copy the selected file's unified patch (`c`).
        DiffCopyPatch,
        /// Focus the Changes file filter (`f`).
        DiffFilter,
        /// Move the target picker highlight up.
        DiffTargetUp,
        /// Move the target picker highlight down.
        DiffTargetDown,
        /// Choose the highlighted target.
        DiffTargetConfirm,
        /// Close the target picker without choosing.
        DiffTargetCancel,
        /// Jump to the free-standing Agent panel.
        GoAgent,
        /// Start a fresh standalone agent session (`n` on the Agent surface).
        AgentNewSession,
        /// Open or close the Agent panel's live + history session switcher (`s`).
        AgentSessions,
        /// Focus the Agent panel's session title filter (`/`).
        AgentSessionSearch,
        /// Interrupt the standalone agent's current turn (`i`).
        AgentInterrupt,
        /// Close the standalone agent session (`x`).
        AgentClose,
        /// Jump to the Catalog.
        GoCatalog,
        /// Jump to Workflows.
        GoWorkflows,
        /// Jump to Schedules.
        GoSchedules,
        /// Jump to Settings.
        GoSettings,
        /// Step back from a pushed detail page.
        NavBack,
        /// Run the selected palette command.
        PaletteConfirm,
        /// Move the palette selection up.
        PaletteUp,
        /// Move the palette selection down.
        PaletteDown,
        /// Move the repository picker selection up.
        RepoPickerUp,
        /// Move the repository picker selection down.
        RepoPickerDown,
        /// Activate the highlighted repository (or the global row).
        RepoPickerConfirm,
        /// Activate the focused sidebar entry.
        ActivateNav,
        /// Move the active list highlight up.
        ListUp,
        /// Move the active list highlight down.
        ListDown,
        /// Open the highlighted list row's detail.
        ListOpen,
        /// Move the active list highlight to the first row.
        ListHome,
        /// Move the active list highlight to the last row.
        ListEnd,
        /// Move the active list highlight one page up.
        ListPageUp,
        /// Move the active list highlight one page down.
        ListPageDown,
        /// Focus the Inbox search field (`/`).
        TaskSearch,
        /// Open the cancel confirmation for the highlighted run (`c`).
        TaskCancel,
        /// Open the retry confirmation for the highlighted finished run (`r`).
        TaskRetry,
        /// Select the previous status segment (`[`).
        TaskFilterPrev,
        /// Select the next status segment (`]`).
        TaskFilterNext,
        /// Dismiss the spawn-failure banner for the failures currently shown (`d`).
        TaskDismissLaunch,
        /// Confirm the pending cancel/retry (`↵`).
        TaskConfirmAccept,
        /// Dismiss the pending cancel/retry (`n`).
        TaskConfirmReject,
        /// Focus the Catalog search field (`/`).
        CatalogSearch,
        /// Open the one-shot session sheet (`secondary-n`).
        CatalogNewOneshot,
        /// Validate and launch from the open Catalog sheet (`secondary-↵`).
        CatalogLaunchSubmit,
        /// Move to the next Catalog form field (Tab).
        CatalogFieldNext,
        /// Move to the previous Catalog form field (Shift+Tab).
        CatalogFieldPrev,
        /// Cycle the focused launch field to its previous fixed choice (←).
        CatalogChoicePrev,
        /// Cycle the focused launch field to its next fixed choice (→).
        CatalogChoiceNext,
        /// Open the root-cancel confirmation on Workflows (`c`).
        WorkflowCancelRoot,
        /// Retry the highlighted failed workflow instance (`r`).
        WorkflowRetryInstance,
        /// Open the highlighted graph node in the Inbox route (`secondary-↵`).
        WorkflowOpenInInbox,
        /// Move the root highlight up ([).
        WorkflowRootPrev,
        /// Move the root highlight down (]).
        WorkflowRootNext,
        /// Collapse/expand the highlighted catalog folder (`h`).
        CatalogToggleFolder,
        /// Open the Schedules create sheet (`n`).
        ScheduleNew,
        /// Open the Schedules edit sheet for the highlighted row (`↵`).
        ScheduleEdit,
        /// Open the delete confirmation for the highlighted schedule (`d`).
        ScheduleDelete,
        /// Toggle the enabled flag in the schedule sheet (Space).
        ScheduleToggleEnabled,
        /// Move to the next schedule field (Tab).
        ScheduleFieldNext,
        /// Move to the previous schedule field (Shift+Tab).
        ScheduleFieldPrev,
        /// Validate and save the schedule sheet (`⌘↵` / `Ctrl+↵`).
        ScheduleSubmit,
        /// Move to the next Settings control (Tab).
        SettingsFieldNext,
        /// Move to the previous Settings control (Shift+Tab).
        SettingsFieldPrev,
        /// Activate the focused Settings control (Enter).
        SettingsActivate,
        /// Save the connection draft (`⌘↵` / `Ctrl+↵`).
        SettingsSave,
        /// Test the draft connection (`⌘T` / `Ctrl+T`).
        SettingsTest,
        /// Move to the next Settings sub-section (`Ctrl+Tab`).
        SettingsSectionNext,
        /// Move to the previous Settings sub-section (`Ctrl+Shift+Tab`).
        SettingsSectionPrev,
        /// Send the follow-up prompt (`↵` inside the composer).
        DetailPromptSend,
        /// Accept the highlighted slash-command completion (Tab).
        DetailPromptComplete,
        /// Move the command completion down (↓).
        DetailPromptNext,
        /// Move the command completion up (↑).
        DetailPromptPrev,
        /// Move to the next ACP form field (Tab / ↓).
        ElicitationNext,
        /// Move to the previous ACP form field (Shift+Tab / ↑).
        ElicitationPrev,
        /// Move an enum/boolean control backwards (←).
        ElicitationLeft,
        /// Move an enum/boolean control forwards (→).
        ElicitationRight,
        /// Toggle a boolean or cycle an enum (Space).
        ElicitationToggle,
        /// Validate, review, or submit the ACP form (Enter).
        ElicitationConfirm,
        /// Decline the ACP form (d).
        ElicitationDecline,
        /// Return from review to editing (e).
        ElicitationEdit,
        /// Cancel the ACP form (Esc).
        ElicitationCancel,
        /// Open the focused session selector.
        SessionSelectOpen,
        /// Move the open session select list up.
        SessionSelectUp,
        /// Move the open session select list down.
        SessionSelectDown,
        /// Jump to the first value in the open session select list.
        SessionSelectHome,
        /// Jump to the last value in the open session select list.
        SessionSelectEnd,
        /// Apply the highlighted session select value.
        SessionSelectConfirm,
        /// Close the session select list without changing the session.
        SessionSelectCancel,
        /// Refresh the connection and the current surface.
        Refresh,
        /// Restart the transport.
        Reconnect,
        /// Move the caret one grapheme left.
        TextMoveLeft,
        /// Move the caret one grapheme right.
        TextMoveRight,
        /// Move the caret one word left.
        TextMoveWordLeft,
        /// Move the caret one word right.
        TextMoveWordRight,
        /// Move the caret to the start of the current line.
        TextMoveHome,
        /// Move the caret to the end of the current line.
        TextMoveEnd,
        /// Move the caret one line up (multiline fields only).
        TextMoveUp,
        /// Move the caret one line down (multiline fields only).
        TextMoveDown,
        /// Extend the selection one grapheme left.
        TextSelectLeft,
        /// Extend the selection one grapheme right.
        TextSelectRight,
        /// Extend the selection one word left.
        TextSelectWordLeft,
        /// Extend the selection one word right.
        TextSelectWordRight,
        /// Extend the selection to the start of the line.
        TextSelectHome,
        /// Extend the selection to the end of the line.
        TextSelectEnd,
        /// Extend the selection one line up.
        TextSelectUp,
        /// Extend the selection one line down.
        TextSelectDown,
        /// Select the whole buffer.
        TextSelectAll,
        /// Delete the grapheme before the caret.
        TextBackspace,
        /// Delete the grapheme at the caret.
        TextDelete,
        /// Delete the word before the caret.
        TextDeleteWordBackward,
        /// Delete the word after the caret.
        TextDeleteWordForward,
        /// Copy the selection to the platform clipboard.
        TextCopy,
        /// Cut the selection to the platform clipboard.
        TextCut,
        /// Paste the platform clipboard at the caret.
        TextPaste,
        /// Insert a newline in a multiline field.
        TextNewline,
    ]
);

/// Activate a repo-qualified file in the default surface.
///
/// The payload is a [`OpenFileRequest`] rather than a bare path so the repo
/// name survives routing. The action is registered without JSON because the
/// client does not load it from a keymap file; panels raise it in code.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = favetto, no_json)]
pub struct OpenFile {
    /// The file to open or fall back to copying.
    pub request: OpenFileRequest,
}

/// Show a repo-qualified file in the Files panel.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = favetto, no_json)]
pub struct RevealFile {
    /// The file to reveal or fall back to copying.
    pub request: RevealFileRequest,
}

/// The shell keymap. `secondary` is Command on macOS and Control elsewhere, so
/// `⌘K`/`Ctrl+K` and `⌘,`/`Ctrl+,` are one binding each (Jakob's Law, docs §2).
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("secondary-k", TogglePalette, Some("Root && !Terminal")),
        // While the terminal owns the keyboard Ctrl+K/Ctrl+P belong to the
        // shell (readline), so the palette keeps a shifted alias one chord away.
        KeyBinding::new(
            "secondary-shift-p",
            TogglePalette,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Launch && !Oneshot && !Sheet && !Elicitation",
            ),
        ),
        // The terminal panel is route-independent. It is unavailable while a
        // modal owns the keyboard, matching the quick-launch guard below.
        KeyBinding::new(
            "ctrl-`",
            ToggleTerminal,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Elicitation && !Launch && !Oneshot && !Sheet",
            ),
        ),
        // AZERTY (and other layouts) put `²` on the top-left physical key
        // where QWERTY has the backtick. Bind the produced character too so
        // the panel opens when `Ctrl+backtick` is not reachable (issue #670).
        KeyBinding::new(
            "ctrl-²",
            ToggleTerminal,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Elicitation && !Launch && !Oneshot && !Sheet",
            ),
        ),
        KeyBinding::new(
            "ctrl-shift-`",
            TerminalNewTab,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Elicitation && !Launch && !Oneshot && !Sheet",
            ),
        ),
        // Some layouts deliver the shifted backtick as `~` directly.
        KeyBinding::new(
            "ctrl-~",
            TerminalNewTab,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Elicitation && !Launch && !Oneshot && !Sheet",
            ),
        ),
        // AZERTY top-left shifted symbols: some layouts produce `³`, others
        // keep `²` with an explicit shift; accept both spellings.
        KeyBinding::new(
            "ctrl-shift-²",
            TerminalNewTab,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Elicitation && !Launch && !Oneshot && !Sheet",
            ),
        ),
        KeyBinding::new(
            "ctrl-³",
            TerminalNewTab,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !QuickTaskPicker && !Elicitation && !Launch && !Oneshot && !Sheet",
            ),
        ),
        KeyBinding::new("ctrl-pagedown", TerminalNextTab, Some("Root && Terminal")),
        KeyBinding::new("ctrl-pageup", TerminalPrevTab, Some("Root && Terminal")),
        KeyBinding::new("ctrl-shift-w", TerminalCloseTab, Some("Root && Terminal")),
        // Copy/paste use the shifted chords so Ctrl+C/Ctrl+V stay with the
        // shell; macOS keeps its platform chords while the terminal is focused.
        KeyBinding::new("ctrl-shift-c", TextCopy, Some("Root && Terminal")),
        KeyBinding::new("ctrl-shift-v", TextPaste, Some("Root && Terminal")),
        KeyBinding::new("cmd-c", TextCopy, Some("Root && Terminal")),
        KeyBinding::new("cmd-v", TextPaste, Some("Root && Terminal")),
        KeyBinding::new(
            "secondary-p",
            QuickLaunchTask,
            Some(
                "Root && !Terminal && !Palette && !Shortcuts && !Confirm && !RepoPicker && !Launch && !Oneshot && !Sheet && !Elicitation",
            ),
        ),
        // GPUI does not traverse tab stops by itself. This is the shell-wide
        // binding; the palette/sheet/settings bindings are registered later and
        // therefore win inside their modal scope.
        KeyBinding::new("tab", FocusNext, Some("Root && !Terminal")),
        KeyBinding::new("shift-tab", FocusPrev, Some("Root && !Terminal")),
        KeyBinding::new("escape", CloseOverlay, Some("Root && !Terminal")),
        KeyBinding::new(
            "shift-/",
            ToggleShortcuts,
            Some("Root && !Terminal && !Palette && !Search && !Confirm"),
        ),
        // Some layouts deliver `?` as its own key rather than shift-/.
        KeyBinding::new(
            "?",
            ToggleShortcuts,
            Some("Root && !Terminal && !Palette && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "g i",
            GoInbox,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "g t",
            GoTasks,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "g d",
            GoChanges,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "g a",
            GoAgent,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "n",
            AgentNewSession,
            Some(
                "Agent && !Terminal && !Sessions && !Palette && !Shortcuts && !Search && !Confirm && !TextField",
            ),
        ),
        KeyBinding::new(
            "s",
            AgentSessions,
            Some("Agent && !Terminal && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        // Scoped to the panel element's own `Sessions` context, so the Agent
        // composer keeps its `/` slash-command behaviour.
        KeyBinding::new(
            "/",
            AgentSessionSearch,
            Some("Sessions && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "i",
            AgentInterrupt,
            Some(
                "Agent && !Terminal && !Sessions && !Palette && !Shortcuts && !Search && !Confirm && !TextField",
            ),
        ),
        KeyBinding::new(
            "x",
            AgentClose,
            Some(
                "Agent && !Terminal && !Sessions && !Palette && !Shortcuts && !Search && !Confirm && !TextField",
            ),
        ),
        KeyBinding::new(
            "g c",
            GoCatalog,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "g w",
            GoWorkflows,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "g s",
            GoSchedules,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "secondary-,",
            GoSettings,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        // List navigation (docs §1: every list is operable with ↑/↓/Enter).
        KeyBinding::new(
            "up",
            ListUp,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "down",
            ListDown,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "home",
            ListHome,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "end",
            ListEnd,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "pageup",
            ListPageUp,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "pagedown",
            ListPageDown,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "enter",
            ListOpen,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Confirm && !Sheet && !Launch && !Oneshot"),
        ),
        KeyBinding::new(
            "r",
            Refresh,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        // The Inbox shadows `r` with retry, so refresh keeps a conventional
        // function-key chord that works on every surface.
        KeyBinding::new(
            "f5",
            Refresh,
            Some("Root && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        // The Files panel is a global dock. Its chord is available from any
        // route but never steals a modal's keyboard.
        KeyBinding::new(
            "secondary-shift-e",
            ToggleFilesPanel,
            Some(
                "Root && !Palette && !Shortcuts && !Confirm && !RepoPicker && !Launch && !Oneshot && !Sheet && !Elicitation && !QuickTaskPicker",
            ),
        ),
        // The Files tree owns these keys while it is focused. They are
        // registered after the generic list/route bindings so a same-depth
        // match resolves to the tree, and `!TextField` keeps typed filter text
        // from firing them.
        KeyBinding::new(
            "up",
            FilesUp,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "down",
            FilesDown,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "home",
            FilesHome,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "end",
            FilesEnd,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "pageup",
            FilesPageUp,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "pagedown",
            FilesPageDown,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "right",
            FilesExpand,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "left",
            FilesCollapse,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "secondary-right",
            FilesExpandAll,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "secondary-left",
            FilesCollapseAll,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "enter",
            FilesActivate,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "space",
            FilesActivate,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "c",
            FilesCopyPath,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "secondary-shift-c",
            FilesCopyPath,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "r",
            FilesRefresh,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "/",
            FilesSearch,
            Some("Files && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        // The read-only file viewer owns these keys while its header/document
        // is focused. `!TextField` keeps an unrelated editable field intact,
        // and the viewer never exposes an editable buffer.
        KeyBinding::new(
            "r",
            FileViewerReload,
            Some("FileViewer && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new(
            "c",
            FileViewerCopyPath,
            Some("FileViewer && !Palette && !Shortcuts && !Search && !Confirm && !TextField"),
        ),
        KeyBinding::new("up", PaletteUp, Some("Palette")),
        KeyBinding::new("down", PaletteDown, Some("Palette")),
        // Tab cycles the palette selection instead of leaving the modal, so the
        // overlay keeps keyboard focus while it is open.
        KeyBinding::new("tab", PaletteDown, Some("Palette")),
        KeyBinding::new("shift-tab", PaletteUp, Some("Palette")),
        KeyBinding::new("enter", PaletteConfirm, Some("Palette")),
        // Inbox-specific bindings are registered after the generic ones so a
        // same-depth match resolves to them (GPUI prefers the later binding).
        KeyBinding::new(
            "c",
            TaskCancel,
            Some("Inbox && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "r",
            TaskRetry,
            Some("Inbox && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "/",
            TaskSearch,
            Some("Inbox && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "[",
            TaskFilterPrev,
            Some("Inbox && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "]",
            TaskFilterNext,
            Some("Inbox && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        // `d` is free on Inbox (it only declines an ACP form), so it dismisses
        // the visible spawn-failure banner without a confirmation.
        KeyBinding::new(
            "d",
            TaskDismissLaunch,
            Some("Inbox && !Terminal && !Palette && !Shortcuts && !Search && !Confirm"),
        ),
        KeyBinding::new(
            "enter",
            TaskConfirmAccept,
            Some("Inbox && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "y",
            TaskConfirmAccept,
            Some("Inbox && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "n",
            TaskConfirmReject,
            Some("Inbox && Confirm && !Palette && !Shortcuts"),
        ),
        // Catalog: search, the secondary one-shot sheet, and the modal form's
        // submit/focus chords. The submit chord is registered last so it wins
        // over any generic Enter binding inside the sheet.
        KeyBinding::new(
            "/",
            CatalogSearch,
            Some("Catalog && !Terminal && !Palette && !Shortcuts && !Search && !Launch && !Oneshot && !Confirm"),
        ),
        // `h` collapses/expands the folder containing the highlighted
        // definition; collapsed headers stay visible, so this is recoverable
        // even if every folder is closed. A letter avoids the Space/Enter
        // activation that a focused button already owns.
        KeyBinding::new(
            "h",
            CatalogToggleFolder,
            Some("Catalog && !Terminal && !Palette && !Shortcuts && !Search && !Launch && !Oneshot && !Confirm"),
        ),
        KeyBinding::new(
            "secondary-n",
            CatalogNewOneshot,
            Some("Catalog && !Terminal && !Palette && !Shortcuts && !Search && !Launch && !Oneshot && !Confirm"),
        ),
        KeyBinding::new("tab", CatalogFieldNext, Some("Catalog && Launch")),
        KeyBinding::new("shift-tab", CatalogFieldPrev, Some("Catalog && Launch")),
        KeyBinding::new(
            "left",
            CatalogChoicePrev,
            Some("Catalog && Launch && !TextField"),
        ),
        KeyBinding::new(
            "right",
            CatalogChoiceNext,
            Some("Catalog && Launch && !TextField"),
        ),
        KeyBinding::new("tab", CatalogFieldNext, Some("Catalog && Oneshot")),
        KeyBinding::new("shift-tab", CatalogFieldPrev, Some("Catalog && Oneshot")),
        KeyBinding::new(
            "secondary-enter",
            CatalogLaunchSubmit,
            Some("Catalog && Launch"),
        ),
        KeyBinding::new(
            "secondary-enter",
            CatalogLaunchSubmit,
            Some("Catalog && Oneshot"),
        ),
        // Workflows: the root cancel and failed-instance retry are registered
        // after the generic `r` refresh so they win on this surface only.
        KeyBinding::new(
            "c",
            WorkflowCancelRoot,
            Some("Workflows && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "r",
            WorkflowRetryInstance,
            Some("Workflows && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        // Enter opens the node detail in place; this chord keeps the explicit
        // jump to the Inbox for the highlighted node.
        KeyBinding::new(
            "secondary-enter",
            WorkflowOpenInInbox,
            Some("Workflows && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "[",
            WorkflowRootPrev,
            Some("Workflows && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "]",
            WorkflowRootNext,
            Some("Workflows && !Terminal && !Palette && !Shortcuts && !Confirm"),
        ),
        KeyBinding::new(
            "enter",
            TaskConfirmAccept,
            Some("Workflows && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "y",
            TaskConfirmAccept,
            Some("Workflows && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "n",
            TaskConfirmReject,
            Some("Workflows && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "n",
            ScheduleNew,
            Some("Schedules && !Terminal && !Palette && !Shortcuts && !Sheet && !Confirm"),
        ),
        KeyBinding::new(
            "d",
            ScheduleDelete,
            Some("Schedules && !Terminal && !Palette && !Shortcuts && !Sheet && !Confirm"),
        ),
        // Registered after the generic ListOpen so Enter opens the schedule
        // sheet on this surface, while the other lists keep their own handler.
        KeyBinding::new(
            "enter",
            ScheduleEdit,
            Some("Schedules && !Terminal && !Palette && !Shortcuts && !Sheet && !Confirm"),
        ),
        KeyBinding::new("tab", ScheduleFieldNext, Some("Schedules && Sheet")),
        KeyBinding::new("shift-tab", ScheduleFieldPrev, Some("Schedules && Sheet")),
        KeyBinding::new(
            "secondary-enter",
            ScheduleSubmit,
            Some("Schedules && Sheet"),
        ),
        // A plain Space/letter must stay available for the cron expression, so
        // the enabled toggle uses a modifier chord (and the sheet's row click).
        KeyBinding::new(
            "secondary-e",
            ScheduleToggleEnabled,
            Some("Schedules && Sheet"),
        ),
        KeyBinding::new(
            "enter",
            TaskConfirmAccept,
            Some("Schedules && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "y",
            TaskConfirmAccept,
            Some("Schedules && Confirm && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "n",
            TaskConfirmReject,
            Some("Schedules && Confirm && !Palette && !Shortcuts"),
        ),
        // Settings: Tab walks the logical controls, Enter activates the focused
        // one, and the secondary chords save/test without leaving the surface.
        KeyBinding::new(
            "tab",
            SettingsFieldNext,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "shift-tab",
            SettingsFieldPrev,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "enter",
            SettingsActivate,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        // Space toggles a boolean or cycles an enum, matching the elicitation
        // form. Text fields keep space as input (`!TextField`).
        KeyBinding::new(
            "space",
            SettingsActivate,
            Some("Settings && !Terminal && !Palette && !Shortcuts && !TextField"),
        ),
        KeyBinding::new(
            "secondary-enter",
            SettingsSave,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "secondary-t",
            SettingsTest,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        // Section switching keeps the Settings surface one chord away without
        // stealing Tab, Enter, Ctrl+Enter or Ctrl+T from the active controls.
        KeyBinding::new(
            "secondary-tab",
            SettingsSectionNext,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "secondary-shift-tab",
            SettingsSectionPrev,
            Some("Settings && !Terminal && !Palette && !Shortcuts"),
        ),
        // The repository picker owns the keyboard while it is open. These are
        // registered last so they win over the generic list bindings; the
        // `Search` context keeps typed text from reaching `g`/`r`/`?`.
        KeyBinding::new("up", RepoPickerUp, Some("RepoPicker")),
        KeyBinding::new("down", RepoPickerDown, Some("RepoPicker")),
        KeyBinding::new("tab", RepoPickerDown, Some("RepoPicker")),
        KeyBinding::new("shift-tab", RepoPickerUp, Some("RepoPicker")),
        KeyBinding::new("enter", RepoPickerConfirm, Some("RepoPicker")),
        // Changes owns `[`/`]`, the scrolling keys, `r`, `c` and `f` on its
        // own surface. Registered after the shell bindings so it wins there;
        // `Search` and `TargetPicker` keep typed text and picker navigation
        // from triggering them.
        KeyBinding::new(
            "[",
            DiffPrevFile,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "]",
            DiffNextFile,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "up",
            DiffScrollUp,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "down",
            DiffScrollDown,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "pageup",
            DiffScrollPageUp,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "pagedown",
            DiffScrollPageDown,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "r",
            DiffRefresh,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "c",
            DiffCopyPatch,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "f",
            DiffFilter,
            Some("Root && Changes && !Terminal && !Search && !TargetPicker && !Palette && !Shortcuts"),
        ),
        // The target picker is a modal list inside Changes.
        KeyBinding::new("up", DiffTargetUp, Some("Changes && TargetPicker && !Terminal")),
        KeyBinding::new("down", DiffTargetDown, Some("Changes && TargetPicker && !Terminal")),
        KeyBinding::new("tab", DiffTargetDown, Some("Changes && TargetPicker && !Terminal")),
        KeyBinding::new("shift-tab", DiffTargetUp, Some("Changes && TargetPicker && !Terminal")),
        KeyBinding::new(
            "enter",
            DiffTargetConfirm,
            Some("Changes && TargetPicker && !Terminal"),
        ),
        KeyBinding::new(
            "escape",
            DiffTargetCancel,
            Some("Changes && TargetPicker && !Terminal"),
        ),
        // The Ctrl+P quick-launch picker owns the keyboard while it is open.
        // These are registered after the generic list bindings so Enter and
        // the arrows win inside the overlay; the second `secondary-p` binding
        // makes the chord toggle the picker shut.
        KeyBinding::new("up", QuickTaskUp, Some("QuickTaskPicker")),
        KeyBinding::new("down", QuickTaskDown, Some("QuickTaskPicker")),
        KeyBinding::new("tab", QuickTaskDown, Some("QuickTaskPicker")),
        KeyBinding::new("shift-tab", QuickTaskUp, Some("QuickTaskPicker")),
        KeyBinding::new("enter", QuickTaskConfirm, Some("QuickTaskPicker")),
        KeyBinding::new("secondary-p", QuickLaunchTask, Some("QuickTaskPicker")),
        // Detail follow-up composer. The composer is always visible; the
        // prompt-scoped bindings are registered last so they win over list
        // navigation and generic Enter while it owns the keyboard.
        KeyBinding::new(
            "enter",
            DetailPromptSend,
            Some("Root && DetailPrompt && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "tab",
            DetailPromptComplete,
            Some("Root && DetailPrompt && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "up",
            DetailPromptPrev,
            Some("Root && DetailPrompt && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "down",
            DetailPromptNext,
            Some("Root && DetailPrompt && !Palette && !Shortcuts"),
        ),
        KeyBinding::new(
            "escape",
            CloseOverlay,
            Some("Root && DetailPrompt && !Palette && !Shortcuts"),
        ),
        // ACP form modal. Registered last so its keys win over the generic
        // shell bindings while the form owns the keyboard.
        KeyBinding::new("tab", ElicitationNext, Some("Root && Elicitation")),
        KeyBinding::new("down", ElicitationNext, Some("Root && Elicitation")),
        KeyBinding::new("shift-tab", ElicitationPrev, Some("Root && Elicitation")),
        KeyBinding::new("up", ElicitationPrev, Some("Root && Elicitation")),
        KeyBinding::new(
            "left",
            ElicitationLeft,
            Some("Root && Elicitation && !TextField"),
        ),
        KeyBinding::new(
            "right",
            ElicitationRight,
            Some("Root && Elicitation && !TextField"),
        ),
        KeyBinding::new("space", ElicitationToggle, Some("Root && Elicitation")),
        KeyBinding::new("enter", ElicitationConfirm, Some("Root && Elicitation")),
        KeyBinding::new("d", ElicitationDecline, Some("Root && Elicitation")),
        KeyBinding::new("e", ElicitationEdit, Some("Root && Elicitation")),
        KeyBinding::new("escape", ElicitationCancel, Some("Root && Elicitation")),
        // The session select list is a popover owned by its focused pill. These
        // bindings are registered after the shell/list bindings so they win
        // while the list is open, and its `Search` context suppresses the
        // single-key route jumps.
        KeyBinding::new("enter", SessionSelectOpen, Some("SessionPill")),
        KeyBinding::new("space", SessionSelectOpen, Some("SessionPill")),
        KeyBinding::new("up", SessionSelectUp, Some("SessionSelect")),
        KeyBinding::new("down", SessionSelectDown, Some("SessionSelect")),
        KeyBinding::new("home", SessionSelectHome, Some("SessionSelect")),
        KeyBinding::new("end", SessionSelectEnd, Some("SessionSelect")),
        KeyBinding::new("enter", SessionSelectConfirm, Some("SessionSelect")),
        KeyBinding::new("escape", SessionSelectCancel, Some("SessionSelect")),
        // Read-only output selection. `Cmd/Ctrl+C` copies the last-clicked
        // selectable region and `Cmd/Ctrl+A` selects all of it, even when no
        // text field is focused. The `Root && TextField` bindings below are more
        // specific, so a focused field still wins.
        KeyBinding::new("secondary-c", TextCopy, Some("Root && !Terminal")),
        KeyBinding::new("secondary-a", TextSelectAll, Some("Root && !Terminal")),
        // Text editing. These are registered last so a focused field wins over
        // the shell/list/arrow bindings at equal predicate depth. `TextField`
        // and `Multiline` are appended to the root key context only while an
        // editable field owns the keyboard (see `RootView::render`).
        KeyBinding::new("left", TextMoveLeft, Some("Root && TextField")),
        KeyBinding::new("right", TextMoveRight, Some("Root && TextField")),
        KeyBinding::new("alt-left", TextMoveWordLeft, Some("Root && TextField")),
        KeyBinding::new("ctrl-left", TextMoveWordLeft, Some("Root && TextField")),
        KeyBinding::new(
            "secondary-left",
            TextMoveWordLeft,
            Some("Root && TextField"),
        ),
        KeyBinding::new("alt-right", TextMoveWordRight, Some("Root && TextField")),
        KeyBinding::new("ctrl-right", TextMoveWordRight, Some("Root && TextField")),
        KeyBinding::new(
            "secondary-right",
            TextMoveWordRight,
            Some("Root && TextField"),
        ),
        KeyBinding::new("home", TextMoveHome, Some("Root && TextField")),
        KeyBinding::new("end", TextMoveEnd, Some("Root && TextField")),
        KeyBinding::new("up", TextMoveUp, Some("Root && TextField && Multiline")),
        KeyBinding::new("down", TextMoveDown, Some("Root && TextField && Multiline")),
        KeyBinding::new("shift-left", TextSelectLeft, Some("Root && TextField")),
        KeyBinding::new("shift-right", TextSelectRight, Some("Root && TextField")),
        KeyBinding::new(
            "shift-alt-left",
            TextSelectWordLeft,
            Some("Root && TextField"),
        ),
        KeyBinding::new(
            "shift-alt-right",
            TextSelectWordRight,
            Some("Root && TextField"),
        ),
        KeyBinding::new("shift-home", TextSelectHome, Some("Root && TextField")),
        KeyBinding::new("shift-end", TextSelectEnd, Some("Root && TextField")),
        KeyBinding::new(
            "shift-up",
            TextSelectUp,
            Some("Root && TextField && Multiline"),
        ),
        KeyBinding::new(
            "shift-down",
            TextSelectDown,
            Some("Root && TextField && Multiline"),
        ),
        KeyBinding::new("secondary-a", TextSelectAll, Some("Root && TextField")),
        KeyBinding::new("backspace", TextBackspace, Some("Root && TextField")),
        KeyBinding::new("delete", TextDelete, Some("Root && TextField")),
        KeyBinding::new(
            "alt-backspace",
            TextDeleteWordBackward,
            Some("Root && TextField"),
        ),
        KeyBinding::new(
            "ctrl-backspace",
            TextDeleteWordBackward,
            Some("Root && TextField"),
        ),
        KeyBinding::new(
            "secondary-backspace",
            TextDeleteWordBackward,
            Some("Root && TextField"),
        ),
        KeyBinding::new(
            "alt-delete",
            TextDeleteWordForward,
            Some("Root && TextField"),
        ),
        KeyBinding::new(
            "secondary-delete",
            TextDeleteWordForward,
            Some("Root && TextField"),
        ),
        KeyBinding::new("secondary-c", TextCopy, Some("Root && TextField")),
        KeyBinding::new("secondary-x", TextCut, Some("Root && TextField")),
        KeyBinding::new("secondary-v", TextPaste, Some("Root && TextField")),
        KeyBinding::new("shift-enter", TextNewline, Some("Root && TextField")),
        KeyBinding::new("alt-enter", TextNewline, Some("Root && TextField")),
    ]
}

/// Map a `g`-jump action back to its route. Kept as one function so tests can
/// assert that every bound jump reaches the intended surface.
pub fn route_for_action(action: &dyn Action) -> Option<Route> {
    if action.partial_eq(&GoInbox) {
        Some(Route::Inbox)
    } else if action.partial_eq(&GoTasks) {
        // `g t` predates the merge; keep the muscle memory, land on Inbox.
        Some(Route::Inbox)
    } else if action.partial_eq(&GoChanges) {
        Some(Route::Changes)
    } else if action.partial_eq(&GoAgent) {
        Some(Route::Agent)
    } else if action.partial_eq(&GoCatalog) {
        Some(Route::Catalog)
    } else if action.partial_eq(&GoWorkflows) {
        Some(Route::Workflows)
    } else if action.partial_eq(&GoSchedules) {
        Some(Route::Schedules)
    } else if action.partial_eq(&GoSettings) {
        Some(Route::Settings)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contexts() -> Vec<(String, Option<String>)> {
        bindings()
            .iter()
            .map(|binding| {
                (
                    binding
                        .action()
                        .name()
                        .rsplit("::")
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    binding.predicate().map(|predicate| predicate.to_string()),
                )
            })
            .collect()
    }

    #[test]
    fn every_jump_action_maps_to_its_route() {
        assert_eq!(route_for_action(&GoInbox), Some(Route::Inbox));
        // The legacy `g t` action lands on the merged Inbox surface.
        assert_eq!(route_for_action(&GoTasks), Some(Route::Inbox));
        assert_eq!(route_for_action(&GoChanges), Some(Route::Changes));
        assert_eq!(route_for_action(&GoAgent), Some(Route::Agent));
        assert_eq!(route_for_action(&GoCatalog), Some(Route::Catalog));
        assert_eq!(route_for_action(&GoWorkflows), Some(Route::Workflows));
        assert_eq!(route_for_action(&GoSchedules), Some(Route::Schedules));
        assert_eq!(route_for_action(&GoSettings), Some(Route::Settings));
        assert_eq!(route_for_action(&TogglePalette), None);
    }

    #[test]
    fn the_keymap_binds_actions_in_the_right_contexts() {
        let contexts = contexts();
        assert!(contexts.iter().any(|(action, context)| {
            action == "TogglePalette"
                && context
                    .as_deref()
                    .is_some_and(|context| context.contains("!Terminal"))
        }));
        assert!(contexts.iter().any(|(action, context)| {
            action == "FocusNext" && context.as_deref().is_some_and(|c| c.contains("!Terminal"))
        }));
        assert!(contexts.iter().any(|(action, context)| {
            action == "FocusPrev" && context.as_deref().is_some_and(|c| c.contains("!Terminal"))
        }));
        // The terminal panel is globally available and keeps its own chords.
        for action in [
            "ToggleTerminal",
            "TerminalNewTab",
            "TerminalNextTab",
            "TerminalPrevTab",
        ] {
            assert!(
                contexts.iter().any(|(name, _)| name == action),
                "missing {action} binding"
            );
        }
        assert!(contexts.iter().any(|(action, context)| {
            action == "TerminalCloseTab"
                && context
                    .as_deref()
                    .is_some_and(|context| context.contains("Terminal"))
        }));
        // The shell's plain single-key bindings stay out of a focused terminal.
        assert!(contexts.iter().any(|(action, context)| {
            action == "GoInbox"
                && context
                    .as_deref()
                    .is_some_and(|context| context.contains("!Terminal"))
        }));
        assert!(contexts.iter().any(|(action, context)| {
            action == "GoInbox" && context.as_deref().is_some_and(|c| c.contains("!Palette"))
        }));
        // The legacy `g t` binding remains an alias for the merged Inbox.
        assert!(bindings().iter().any(|binding| {
            binding.action().name().ends_with("GoTasks")
                && binding
                    .keystrokes()
                    .iter()
                    .any(|stroke| stroke.key() == "t")
        }));
        // Refresh has a function-key binding that does not collide with retry.
        assert!(bindings().iter().any(|binding| {
            binding.action().name().ends_with("Refresh")
                && binding
                    .keystrokes()
                    .iter()
                    .any(|stroke| stroke.key() == "f5")
        }));
        assert!(contexts.iter().any(|(action, context)| {
            action == "PaletteConfirm" && context.as_deref() == Some("Palette")
        }));
        for action in ["ListUp", "ListDown", "ListOpen", "Refresh"] {
            assert!(
                contexts.iter().any(|(bound, context)| bound == action
                    && context
                        .as_deref()
                        .is_some_and(|context| context.contains("!Palette"))),
                "{action} must be reachable outside the palette"
            );
        }
    }

    #[test]
    fn terminal_shortcuts_include_azerty_alternatives_and_keep_modal_guards() {
        let bindings = bindings();
        let keys_for = |action: &str| -> Vec<String> {
            bindings
                .iter()
                .filter(|binding| {
                    binding
                        .action()
                        .name()
                        .rsplit("::")
                        .next()
                        .is_some_and(|name| name == action)
                })
                .flat_map(|binding| {
                    binding
                        .keystrokes()
                        .iter()
                        .map(|stroke| stroke.key().to_string())
                })
                .collect()
        };
        let toggle = keys_for("ToggleTerminal");
        assert!(toggle.iter().any(|key| key == "`"), "{toggle:?}");
        assert!(toggle.iter().any(|key| key == "²"), "{toggle:?}");
        let new_tab = keys_for("TerminalNewTab");
        assert!(new_tab.iter().any(|key| key == "~"), "{new_tab:?}");
        assert!(new_tab.iter().any(|key| key == "²"), "{new_tab:?}");
        assert!(new_tab.iter().any(|key| key == "³"), "{new_tab:?}");
        for action in ["ToggleTerminal", "TerminalNewTab"] {
            for binding in bindings.iter().filter(|binding| {
                binding
                    .action()
                    .name()
                    .rsplit("::")
                    .next()
                    .is_some_and(|name| name == action)
            }) {
                let context = binding
                    .predicate()
                    .map(|predicate| predicate.to_string())
                    .unwrap_or_default();
                for guard in ["!Palette", "!Shortcuts", "!Confirm", "!Sheet"] {
                    assert!(context.contains(guard), "{action}: {context}");
                }
                assert!(
                    !context.contains("!Terminal"),
                    "{action} must stay reachable while the terminal is focused"
                );
            }
        }
    }

    #[test]
    fn quick_task_shortcuts_are_scoped_to_the_picker() {
        for (action, key) in [
            ("QuickTaskUp", "up"),
            ("QuickTaskDown", "down"),
            ("QuickTaskConfirm", "enter"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have one binding");
            assert!(
                matches[0]
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("QuickTaskPicker")),
                "{action} must only fire while the quick picker is open"
            );
        }

        // `secondary-p` opens the picker from any surface but not on top of a
        // modal, and a second binding toggles it shut while it owns the
        // keyboard.
        let opens: Vec<_> = bindings()
            .into_iter()
            .filter(|binding| {
                binding.action().name().ends_with("QuickLaunchTask")
                    && binding
                        .keystrokes()
                        .iter()
                        .any(|stroke| stroke.key() == "p")
            })
            .collect();
        assert_eq!(opens.len(), 2, "open and toggle bindings");
        let root = opens
            .iter()
            .find(|binding| {
                binding
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("Root"))
            })
            .expect("the root binding");
        let predicate = root.predicate().expect("root predicate").to_string();
        for context in [
            "!Palette",
            "!Shortcuts",
            "!Confirm",
            "!RepoPicker",
            "!Launch",
            "!Oneshot",
            "!Sheet",
            "!Elicitation",
        ] {
            assert!(
                predicate.contains(context),
                "the root quick-launch binding must exclude {context}"
            );
        }
        assert!(opens.iter().any(|binding| binding
            .predicate()
            .is_some_and(|predicate| predicate.to_string().contains("QuickTaskPicker"))));

        // Registered after the generic list bindings so Enter and the arrows
        // win inside the picker.
        let order: Vec<_> = bindings()
            .iter()
            .filter(|binding| binding.keystrokes().iter().any(|key| key.key() == "enter"))
            .map(|binding| {
                binding
                    .action()
                    .name()
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        let list_open = order.iter().position(|name| name == "ListOpen");
        let confirm = order.iter().position(|name| name == "QuickTaskConfirm");
        assert!(list_open.is_some() && confirm.is_some());
        assert!(confirm > list_open);
    }

    #[test]
    fn task_shortcuts_are_scoped_to_the_inbox_surface() {
        let contexts = contexts();
        for (action, keys) in [
            ("TaskCancel", "c"),
            ("TaskRetry", "r"),
            ("TaskSearch", "/"),
            ("TaskFilterPrev", "["),
            ("TaskFilterNext", "]"),
            ("TaskDismissLaunch", "d"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding.keystrokes().iter().any(|key| key.key() == keys)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have exactly one binding");
            assert!(
                matches[0]
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("Inbox")),
                "{action} must only fire on the Inbox surface"
            );
            assert!(
                contexts.iter().any(|(bound, _)| bound == action),
                "{action} missing from the keymap"
            );
        }
        // The confirmation dialog owns Enter (registered after ListOpen).
        let order: Vec<_> = bindings()
            .iter()
            .filter(|binding| binding.keystrokes().iter().any(|key| key.key() == "enter"))
            .map(|binding| {
                binding
                    .action()
                    .name()
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        let list_open = order.iter().position(|name| name == "ListOpen");
        let accept = order.iter().position(|name| name == "TaskConfirmAccept");
        assert!(list_open.is_some() && accept.is_some());
        assert!(accept > list_open);
    }

    #[test]
    fn workflow_shortcuts_are_scoped_to_the_workflows_surface() {
        for (action, key) in [
            ("WorkflowCancelRoot", "c"),
            ("WorkflowRetryInstance", "r"),
            ("WorkflowOpenInInbox", "enter"),
            ("WorkflowRootPrev", "["),
            ("WorkflowRootNext", "]"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have exactly one binding");
            assert!(
                matches[0]
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("Workflows")),
                "{action} must only fire on the Workflows surface"
            );
        }
    }

    #[test]
    fn catalog_shortcuts_are_scoped_to_the_catalog_and_its_sheets() {
        for (action, key) in [
            ("CatalogSearch", "/"),
            ("CatalogNewOneshot", "n"),
            ("CatalogLaunchSubmit", "enter"),
            ("CatalogFieldNext", "tab"),
            ("CatalogFieldPrev", "tab"),
            ("CatalogToggleFolder", "h"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert!(!matches.is_empty(), "{action} has no binding");
            assert!(
                matches.iter().all(|binding| binding
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("Catalog"))),
                "{action} must only fire on the Catalog surface"
            );
        }
    }

    #[test]
    fn schedule_shortcuts_are_scoped_to_the_schedules_surface_and_sheet() {
        for (action, key, needs_sheet) in [
            ("ScheduleNew", "n", false),
            ("ScheduleDelete", "d", false),
            ("ScheduleEdit", "enter", false),
            ("ScheduleSubmit", "enter", true),
            ("ScheduleFieldNext", "tab", true),
            ("ScheduleToggleEnabled", "e", true),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have one binding");
            let predicate = matches[0].predicate().expect("context").to_string();
            assert!(
                predicate.contains("Schedules"),
                "{action} must be scoped to Schedules"
            );
            let mentions_sheet = predicate.contains("Sheet") && !predicate.contains("!Sheet");
            assert_eq!(mentions_sheet, needs_sheet, "{action} sheet scoping");
        }
    }

    #[test]
    fn changes_and_global_shortcuts_stay_out_of_a_focused_terminal() {
        let contexts = contexts();
        for action in [
            "GoChanges",
            "DiffPrevFile",
            "DiffNextFile",
            "DiffScrollUp",
            "DiffScrollDown",
            "DiffScrollPageUp",
            "DiffScrollPageDown",
            "DiffRefresh",
            "DiffCopyPatch",
            "DiffFilter",
            "DiffTargetUp",
            "DiffTargetDown",
            "DiffTargetConfirm",
            "DiffTargetCancel",
        ] {
            let matching: Vec<_> = contexts.iter().filter(|(name, _)| name == action).collect();
            assert!(!matching.is_empty(), "{action} has no binding");
            assert!(
                matching.iter().all(|(_, context)| context
                    .as_deref()
                    .is_some_and(|context| context.contains("!Terminal"))),
                "{action} must not fire while the terminal owns the keyboard"
            );
        }
        for action in [
            "GoInbox",
            "GoChanges",
            "GoAgent",
            "GoCatalog",
            "GoWorkflows",
            "GoSchedules",
            "GoSettings",
            "ListUp",
            "ListDown",
            "ListHome",
            "ListEnd",
            "ListPageUp",
            "ListPageDown",
            "ListOpen",
            "Refresh",
            "ToggleShortcuts",
            "FocusNext",
            "FocusPrev",
            "CloseOverlay",
        ] {
            let matching: Vec<_> = contexts.iter().filter(|(name, _)| name == action).collect();
            assert!(!matching.is_empty(), "{action} has no binding");
            assert!(
                matching.iter().any(|(_, context)| context
                    .as_deref()
                    .is_some_and(|context| context.contains("!Terminal"))),
                "{action} must exclude a focused terminal"
            );
        }
        // The shifted palette alias is the one palette chord that may fire
        // from the terminal, but it still yields to every modal overlay.
        let alias = bindings()
            .into_iter()
            .find(|binding| {
                binding.action().name().ends_with("TogglePalette")
                    && binding
                        .keystrokes()
                        .iter()
                        .any(|stroke| stroke.key() == "p")
            })
            .expect("terminal palette alias");
        let predicate = alias.predicate().expect("predicate").to_string();
        assert!(!predicate.contains("!Terminal"));
        for modal in [
            "!Palette",
            "!Shortcuts",
            "!Confirm",
            "!RepoPicker",
            "!QuickTaskPicker",
            "!Launch",
            "!Oneshot",
            "!Sheet",
            "!Elicitation",
        ] {
            assert!(predicate.contains(modal), "palette alias misses {modal}");
        }
    }

    #[test]
    fn files_shortcuts_are_scoped_to_the_files_panel() {
        for (action, key) in [
            ("FilesUp", "up"),
            ("FilesDown", "down"),
            ("FilesHome", "home"),
            ("FilesEnd", "end"),
            ("FilesPageUp", "pageup"),
            ("FilesPageDown", "pagedown"),
            ("FilesExpand", "right"),
            ("FilesCollapse", "left"),
            ("FilesExpandAll", "right"),
            ("FilesCollapseAll", "left"),
            ("FilesActivate", "enter"),
            ("FilesCopyPath", "c"),
            ("FilesRefresh", "r"),
            ("FilesSearch", "/"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert!(!matches.is_empty(), "{action} has no binding");
            assert!(
                matches.iter().all(|binding| {
                    let predicate = binding.predicate().expect("context").to_string();
                    predicate.contains("Files") && predicate.contains("!TextField")
                }),
                "{action} must only fire while the Files tree owns the keyboard"
            );
        }

        let toggle = bindings()
            .into_iter()
            .find(|binding| binding.action().name().ends_with("ToggleFilesPanel"))
            .expect("the Files toggle binding");
        let predicate = toggle.predicate().expect("context").to_string();
        for context in ["!Palette", "!Shortcuts", "!Confirm", "!RepoPicker"] {
            assert!(
                predicate.contains(context),
                "the Files toggle must exclude {context}"
            );
        }
    }

    #[test]
    fn repo_picker_shortcuts_are_scoped_to_the_picker() {
        for (action, key) in [
            ("RepoPickerUp", "up"),
            ("RepoPickerDown", "down"),
            ("RepoPickerConfirm", "enter"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have one binding");
            assert!(
                matches[0]
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("RepoPicker")),
                "{action} must only fire in the repository picker"
            );
        }
        // Registered after the generic list bindings so it wins inside the modal.
        let order: Vec<_> = bindings()
            .iter()
            .filter(|binding| binding.keystrokes().iter().any(|key| key.key() == "enter"))
            .map(|binding| {
                binding
                    .action()
                    .name()
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        let list_open = order.iter().position(|name| name == "ListOpen");
        let repo_confirm = order.iter().position(|name| name == "RepoPickerConfirm");
        assert!(list_open.is_some() && repo_confirm.is_some());
        assert!(repo_confirm > list_open);
    }

    #[test]
    fn session_select_keys_are_scoped_to_the_open_list() {
        for (action, key) in [
            ("SessionSelectUp", "up"),
            ("SessionSelectDown", "down"),
            ("SessionSelectHome", "home"),
            ("SessionSelectEnd", "end"),
            ("SessionSelectConfirm", "enter"),
            ("SessionSelectCancel", "escape"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have one binding");
            assert!(
                matches[0]
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("SessionSelect")),
                "{action} must only fire while a session select list is open"
            );
        }

        // A focused pill opens its list with Enter or Space; these are scoped
        // to the pill, not to the open list.
        let opens: Vec<_> = bindings()
            .into_iter()
            .filter(|binding| binding.action().name().ends_with("SessionSelectOpen"))
            .collect();
        assert_eq!(opens.len(), 2, "Enter and Space both open the selector");
        assert!(opens.iter().all(|binding| binding
            .predicate()
            .is_some_and(|predicate| predicate.to_string().contains("SessionPill"))));
    }

    #[test]
    fn the_detail_composer_has_no_open_shortcut() {
        // `m` used to focus the composer; the box is always visible now, so
        // neither the binding nor the action may survive.
        let all = bindings();
        assert!(
            !all.iter()
                .any(|binding| binding.action().name().ends_with("DetailReply")),
            "DetailReply must be removed"
        );
        assert!(
            !all.iter().any(|binding| binding
                .keystrokes()
                .iter()
                .any(|stroke| stroke.key() == "m")),
            "no key may open the composer"
        );

        // The composer's own keys remain scoped to its focused context.
        for action in [
            "DetailPromptSend",
            "DetailPromptComplete",
            "DetailPromptNext",
            "DetailPromptPrev",
        ] {
            let binding = all
                .iter()
                .find(|binding| binding.action().name().ends_with(action))
                .unwrap_or_else(|| panic!("{action} has no binding"));
            assert!(
                binding
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("DetailPrompt")),
                "{action} must be scoped to the focused composer"
            );
        }
    }

    #[test]
    fn text_editing_bindings_win_inside_a_focused_field() {
        let bindings = bindings();
        let names: Vec<String> = bindings
            .iter()
            .map(|binding| {
                binding
                    .action()
                    .name()
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        for action in [
            "TextMoveLeft",
            "TextMoveRight",
            "TextMoveWordLeft",
            "TextMoveWordRight",
            "TextMoveHome",
            "TextMoveEnd",
            "TextMoveUp",
            "TextMoveDown",
            "TextSelectLeft",
            "TextSelectRight",
            "TextSelectAll",
            "TextBackspace",
            "TextDelete",
            "TextDeleteWordBackward",
            "TextDeleteWordForward",
            "TextCopy",
            "TextCut",
            "TextPaste",
            "TextNewline",
        ] {
            let binding = bindings
                .iter()
                .find(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .predicate()
                            .is_some_and(|predicate| predicate.to_string().contains("TextField"))
                })
                .unwrap_or_else(|| panic!("{action} has no TextField binding"));
            let predicate = binding.predicate().expect("context").to_string();
            assert!(
                predicate.contains("TextField"),
                "{action} must be scoped to a focused field: {predicate}"
            );
        }

        // The catalog's arrow-key choice cycle must yield to an editable field.
        let choice = bindings
            .iter()
            .find(|binding| binding.action().name().ends_with("CatalogChoicePrev"))
            .expect("catalog choice binding");
        assert!(choice
            .predicate()
            .is_some_and(|predicate| predicate.to_string().contains("!TextField")));
        let elicitation = bindings
            .iter()
            .find(|binding| binding.action().name().ends_with("ElicitationLeft"))
            .expect("elicitation binding");
        assert!(elicitation
            .predicate()
            .is_some_and(|predicate| predicate.to_string().contains("!TextField")));

        // Up/Down stay on the list in single-line fields and move lines only in
        // a multiline one.
        let line_up = bindings
            .iter()
            .find(|binding| binding.action().name().ends_with("TextMoveUp"))
            .expect("line up binding");
        assert!(line_up
            .predicate()
            .is_some_and(|predicate| predicate.to_string().contains("Multiline")));

        // A plain Enter inside a catalog sheet must not fall through to the
        // list's Enter action (the sheets submit with secondary-enter).
        let list_open = bindings
            .iter()
            .find(|binding| binding.action().name().ends_with("ListOpen"))
            .expect("list open binding");
        let predicate = list_open.predicate().expect("context").to_string();
        assert!(predicate.contains("!Launch") && predicate.contains("!Oneshot"));

        // Text bindings are registered after the shell bindings at equal depth.
        let first_text = names.iter().position(|name| name == "TextMoveLeft");
        let last_shell = names
            .iter()
            .rposition(|name| matches!(name.as_str(), "ElicitationCancel" | "DetailPromptPrev"));
        assert!(first_text > last_shell);
    }

    #[test]
    fn agent_shortcuts_are_scoped_to_the_agent_surface() {
        for (action, key) in [
            ("AgentNewSession", "n"),
            ("AgentSessions", "s"),
            ("AgentInterrupt", "i"),
            ("AgentClose", "x"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have one binding");
            let predicate = matches[0]
                .predicate()
                .expect("agent shortcut has a context")
                .to_string();
            assert!(
                predicate.contains("Agent"),
                "{action} must be scoped to Agent"
            );
            if action != "AgentSessions" {
                assert!(
                    predicate.contains("!Sessions"),
                    "{action} must not fire while the session switcher is open"
                );
            }
        }
    }

    #[test]
    fn the_agent_session_search_is_scoped_to_the_sessions_panel() {
        let matches: Vec<_> = bindings()
            .into_iter()
            .filter(|binding| {
                binding.action().name().ends_with("AgentSessionSearch")
                    && binding
                        .keystrokes()
                        .iter()
                        .any(|stroke| stroke.key() == "/")
            })
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "the session filter needs exactly one `/` binding"
        );
        let predicate = matches[0]
            .predicate()
            .expect("the session search binding has a context")
            .to_string();
        assert!(predicate.contains("Sessions"), "scoped to the panel");
        for excluded in ["!Search", "!TextField", "!Palette", "!Confirm"] {
            assert!(
                predicate.contains(excluded),
                "the session filter must exclude {excluded}"
            );
        }
    }

    #[test]
    fn settings_shortcuts_are_scoped_to_the_settings_surface() {
        for (action, key) in [
            ("SettingsFieldNext", "tab"),
            ("SettingsActivate", "enter"),
            ("SettingsSave", "enter"),
            ("SettingsTest", "t"),
            ("SettingsSectionNext", "tab"),
            ("SettingsSectionPrev", "tab"),
        ] {
            let matches: Vec<_> = bindings()
                .into_iter()
                .filter(|binding| {
                    binding.action().name().ends_with(action)
                        && binding
                            .keystrokes()
                            .iter()
                            .any(|stroke| stroke.key() == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "{action} must have one binding");
            assert!(
                matches[0]
                    .predicate()
                    .is_some_and(|predicate| predicate.to_string().contains("Settings")),
                "{action} must be scoped to Settings"
            );
        }
    }
}
