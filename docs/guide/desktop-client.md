# GPUI desktop client

favetto ships two clients:

| Client | Location | Transport |
|--------|----------|-----------|
| **TUI** | `crates/favetto-tui` | Unix socket (local) or WebSocket (remote) |
| **GPUI desktop** | `gpui/` | HTTP `POST /rpc` + SSE `GET /events` |

These are the only supported clients. A native Android app is future work.

The desktop client is a native GUI built with [GPUI](https://gpui.rs/), the
GPU-accelerated Rust UI framework behind Zed. It talks to the same daemon as the
TUI and shows the same vocabulary: Inbox, Changes, Agent, Catalog, Workflows,
Schedules and Settings. The Inbox merges the urgency queue with the full
searchable run history.

## Prerequisites

- **Rust**: `rustc 1.94` or newer.
- **Linux**:
  - `libxkbcommon` (`libxkbcommon-dev` on apt, `libxkbcommon-devel` on dnf);
  - Wayland or X11 development headers (`libwayland-dev` or `libx11-dev`);
  - fontconfig (`fc-list`/`fc-match`).
- A running Wayland or X11 display server.

## Build and run

```bash
cd gpui
cargo run
```

The client opens a window titled **favetto**. Start the daemon first:

```bash
favetto daemon
```

The top bar shows the active repo and the connection status. Settings shows the
endpoint, the token source and the daemon's working directory.

## Connect to a daemon

Without configuration the client connects to `http://127.0.0.1:7878` and reads
the shared bearer token from `~/.local/share/favetto/token` (the same file the
TUI uses).

Override either value in `~/.config/favetto/gpui.toml`:

```toml
# Optional. Accepts host:port, http(s)://host, or a full /rpc URL.
endpoint = "127.0.0.1:7878"
# Optional. Overrides the shared token file.
# token = "…"
# Optional: "system" (default), "dark" or "light".
theme = "system"
# Optional: "comfortable" (default) or "compact".
density = "comfortable"
# Optional: "expanded" (default) or "collapsed".
thinking = "expanded"

[terminal]
# Optional monospace family (default "monospace"); an unavailable face falls
# back to the first installed monospace family.
font_family = "monospace"
# Optional size in px, 8–32 (default 13). Line height and PTY cell size follow.
font_size = 13
# Optional shell override, validated before spawn; unset uses $SHELL and then
# the platform default.
# shell = "/bin/zsh"
# args = ["-l"]

[editor]
# Optional monospace family shared by the read-only file viewer and the
# Changes diff (default "monospace"); unavailable faces fall back to the first
# installed monospace family.
font_family = "monospace"
# Optional size in px, 8–32 (default 13). Line height, gutter width and scroll
# metrics follow it.
font_size = 13
```

Endpoint input is normalized: trailing slashes, a pasted `/rpc` or `/events`
path, and a missing scheme are accepted. The same endpoint works through a
TLS-terminating proxy; see [Remote access](./remote-access).

The Settings surface (**⌘,** / **Ctrl+,**) is split into five sub-sections —
Connection, Daemon config, Agents, Appearance and About — with a section rail on
wide windows and wrapping tabs on narrow ones. It edits the endpoint and token
in place, can test the connection with `system.ping`, and switches theme,
density and the default thinking presentation. Appearance also carries the
**Editor / Document** rows (font family and font size) shared by the read-only
file viewer and the Changes diff, plus the **Terminal** rows for font family,
font size, shell and shell arguments. They validate input (font size 8–32 px,
an executable shell path, quoted arguments) and warn when the selected font is
missing or looks proportional. **Save editor** and **Save terminal** (or `⌘↵`
in Appearance) rewrite the `[editor]` and `[terminal]` tables in `gpui.toml`;
font changes apply to open document/diff views and the terminal renderer on the
next frame, and new/restarted terminal tabs use the saved shell while existing
tabs keep their spawn-time shell.
Switching sections keeps the connection and daemon drafts, their dirty state and
the last test result; the scroll area returns to the top and focus moves to the
new section's first control. **Save** rewrites `gpui.toml` and reconnects.
Reasoning rows in the conversation feed can also be folded per row; a row that
is still streaming starts expanded, and `thinking` chooses the finished default.

Settings also edits the **daemon's global config** (`config.toml`) through
`config.get`/`config.set` as a schema-backed form. Every documented section
(`agent`, `agents`, `daemon`, `executor`, `git`, `auth`, `repos`, `mcp`) has
labelled controls: text/path inputs, checkboxes, validated integers with units,
enum chips, repeatable list rows, key/value map rows, and add/remove cards for
agents, repository seeds and MCP servers. Defaults and field descriptions come
from the generated schema, optional values can be reset to their default, and a
missing file opens with defaults. `[tui]` is labelled client-side and lives in
the advanced view.

The **Advanced / raw TOML** disclosure keeps the repair path: comments, unknown
keys and a malformed file are edited as text without blocking Settings. Form
edits are patched into the loaded document, so comments, unknown keys and the
file mode survive. Saving validates syntax and the daemon's startup preflight
(agent registry, git signing resolution, MCP seeds) before an atomic write, and a
stale revision is rejected rather than clobbering another client's edit.

Secret values (MCP `env`/`headers`, agent `env`) never leave the daemon:
`config.get` replaces them with `__FAVETTO_REDACTED__`. The form masks them,
starts an untouched secret in an "unchanged" state, and echoes the sentinel back
on save so the daemon restores the literal value from disk; **Clear** removes the
key explicitly. Daemon preflight errors are attached to the named field when the
message starts with its dotted path and remain in the card-level summary.

Most sections are read once at startup, so a successful save reports
`restart_required`; `[tui]` is the exception and is labelled as client-side.
`FAVETTO_*` environment overrides are shown per field and in the card summary
because the effective value can differ from the saved file. Live repository and
MCP changes belong to the `repos.*`/`mcp.*` RPCs; the config sections are only
startup seeds.

## Common shortcuts

| Shortcut | Action |
|----------|--------|
| `⌘K` / `Ctrl+K` | Command palette (unavailable while the terminal owns the keyboard) |
| `⌘⇧P` / `Ctrl+Shift+P` | Command palette (available from the terminal too) |
| `⌘P` / `Ctrl+P` | Quick-launch a task (active repo + global tasks) |
| `Ctrl+\`` / `Ctrl+²` | Show or hide the terminal panel (`Ctrl+²` is the AZERTY alternative) |
| `Ctrl+~` / `Ctrl+³` | New terminal tab in the active repository (`Ctrl+³` is the AZERTY alternative) |
| `Ctrl+PgDn` / `Ctrl+PgUp` | Next / previous terminal tab |
| `Ctrl+⇧W` | Close the focused terminal tab |
| `Ctrl+⇧C` / `Ctrl+⇧V` | Copy / paste in the terminal |
| `⇧⌘E` / `Ctrl+Shift+E` | Show or hide the Files panel |
| `g i` (or legacy `g t`), `g d`, `g a`, `g c`, `g w`, `g s` | Jump to Inbox, Changes, Agent, Catalog, Workflows, Schedules |
| `⌘,` / `Ctrl+,` | Settings |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous Settings section |
| `?` | Shortcut sheet |
| `Esc` | Close the topmost overlay or step back |

Inbox, Changes, Agent, Catalog and Workflows have surface-local keys for search,
cancel, retry, start, interrupt and launch; the shortcut sheet lists them all.
On the merged Inbox, `r` retries a finished run and `F5` refreshes the surface.

### Changes

**Changes** (`g d`) is a repo-scoped, read-only diff review surface. It uses the
daemon's `repos.diff_targets`/`repos.diff`/`repos.diff_file` methods, never reads
the daemon filesystem from the client and never fetches, stages, reverts,
commits or checks anything out.

The target selectors list worktrees first, then local branches, remote-tracking
branches and tags. Each row shows its short SHA; worktrees also show their path,
branch and a dirty marker. Unavailable rows stay visible but inert with their
reason. The default base is the locally resolvable default branch (`origin/HEAD`,
then `main`, then `master`, then the main worktree's branch), and the default
compare is the main worktree, so uncommitted work is visible immediately.
Comparing two identical trees shows **No changes**.

While Changes is open, the daemon watches the active repository's checkout
and git metadata (HEAD, refs, tags, remote refs, packed-refs and linked
worktrees) and publishes a debounced `repo.changed` push naming the repo. The
surface refreshes automatically on a matching push — editing/saving, adding
or deleting files, staging, committing, switching branches or checking out
from another process updates the target SHAs, dirty marker, counts, file list
and hunks without pressing `r` or switching tabs. The previous list and
document stay visible while the refresh loads, the selected endpoints, filter
and still-existing file path are preserved (a deleted selected file moves to
the nearest surviving row), and pushes for another repo or `repo: global` are
ignored. Manual Refresh, `r`, the stale banner and route re-entry still work.

The file list shows a status glyph, the status word, the path and
`+additions/-deletions`; it is virtualized and filterable with `f`. Selecting a
file loads its hunks lazily: the previous file remains visible while the next
reply is in flight, and replies are dropped when the repository, revision or
request id no longer match. The body shows a side-by-side diff by default:
**Base (old)** on the left and **Compare (new)** on the right. Context lines
align across both columns, contiguous removed/added runs pair row-by-row with
empty filler cells on the shorter side, hunk headers span the full width, and
`\ No newline at end of file` markers keep their own aligned row. Each column
has its own line-number gutter, diff decoration (`+`/`-`/context glyph and
color) and added/removed background tone. Text never wraps; vertical scrolling
is shared and horizontal scrolling (Shift+wheel) is shared across both columns.
Drag to select and copy text from either side. Both the split and unified views
use the configured editor/document monospace font and size. The **Unified**
toggle in the file header switches to the single-column document view;
**Copy patch** always copies the standard unified patch. Binary files,
truncated files, unavailable
worktrees and stale revisions each have an explicit state. `[`/`]` move between
files, `↑`/`↓` and `PgUp`/`PgDn` scroll, `r` refreshes, `c` copies the selected
patch and `f` focuses the filter. **Copy path** and **Copy patch** are the only
file actions. Task detail stays Output/Runs; this surface reviews repositories,
not runs.

### Agent panel

**Agent** (`g a`) is a free-standing ACP conversation, not tied to a task or
run. It resolves the active repository from the top bar and starts `agents.start`
with that repository's main checkout as `cwd`; it never falls back to the daemon
cwd or a task worktree. With `repo: global` active, the panel asks you to select
a repository instead of starting somewhere unexpected.

Pick an available agent, choose a model from its provider catalog (or leave
**Agent default**), and press **Start session** (`n` also starts a fresh
session). The model control is a select menu, not a text field: it loads
`providers.list` for the chosen agent, groups choices by provider, marks the
current choice with `✓`, and caches each agent's catalog for the visit. When the
agent has no catalog, the control is disabled and explains that a model can be
chosen from the session bar after start. The header freezes the start cwd; if
you switch repositories while a session is live, the existing session keeps its
original cwd — start a new one for the new checkout. **i** interrupts the
current turn, **x** closes the session through `agents.close`, and **m** focuses
the same slash-command composer as the task detail. Model, thinking level and
build/plan mode appear in the shared session strip whenever the agent
advertises them.

The composer has two context shortcuts in addition to slash commands:

- Type `@` at the start of a token to browse the session checkout's files.
  Continue typing to filter, then use `↑`/`↓` to move and `Tab` or `Enter` to
  insert `@<relative-path>` at the caret. Only the typed `@query` token is
  replaced; paths with spaces are backslash-escaped.
- Type `/skills` to show the built-in skills command even when the connected
  agent advertises no such command. Accepting it (or typing `/skills <query>`)
  opens the skills picker; choosing a row inserts `@<skill-id>`. `/skills` is
  client-side and is never sent to the agent.

Both pickers use the daemon's `files.list`/`skills.list` discovery against the
session's frozen cwd, so the client never reads a remote checkout itself. They
respect `.gitignore`, skip `.git/`, `target/` and `node_modules/`, cap the file
snapshot at 20k paths, and keep only one picker open at a time. `Esc` closes the
picker before it leaves the composer.

The **Sessions** panel is a persistent history drawer docked beside the
conversation on wide windows and shown as an overlay drawer on narrow ones. It
opens by default on wide layouts; **Sessions** (`s`) and **Hide sessions** show
and hide it, and the choice survives route changes for the client session. The
panel lists live/retained sessions under **Live** first, then durable Favetto
history newest first under **History**, without showing the raw session id. An
always-visible title filter sits beneath the panel header: `/` focuses it while
the panel is focused (a click works too), and typed text narrows both groups by
a case-insensitive literal substring of the displayed title, including the
`agent · repo` fallback. It never matches ids, cwd, task names or transcripts,
and an empty or whitespace-only query shows every row in its existing order.
The headings count only the visible rows, an empty group disappears, and a
zero-match query names the query with a **Clear search** action. A row shows
the agent/title, lifecycle (`running`, `awaiting input`, `ended`, `loading`,
`failed` or `cannot load`), cwd, any linked task and the durable record's
updated-time hint; the current session is marked and cannot be selected. Choosing a live row sends `agents.attach`, choosing an ended loadable
row sends `agents.load`, and failed or unsupported rows explain why they are
disabled. A row that is still `loading` stays non-selectable but shows a neutral
spinner hint instead of an error, and while a restore is in flight the
conversation area shows a centered loader rather than the previous feed or an
empty state. Selecting a row never starts or closes a session and leaves the
panel open: **New session** remains the only action that replaces the
conversation. The panel keeps a bounded per-session conversation cache, so
switching away and back preserves that session's feed, activity and composer
draft. History refreshes when the panel is shown, on `r`, and after a start,
close, exit or finished load; the previous rows stay visible while the new read
is in flight, and a failed read offers **Retry** inline. Drag the panel divider
to resize it; the width is clamped so the conversation stays usable and the
navigation rail is never covered. While the panel, one of its rows, or the title
filter has focus, `↑`/`↓`, `Home`/`End`, `PageUp`/`PageDown` move the highlight
and `Enter` opens the row. Clicking a row keeps the filter visible but hands the
keyboard back to the list. The query survives a history refresh while the panel
stays open and is cleared when the panel is closed, so reopening never starts
filtered. `Esc` clears a non-empty query first; only then does it dismiss the
narrow drawer, and it never hides the docked panel. `n`, `i` and `x` keep their
usual meaning while the panel is visible but unfocused.

### Terminal panel

The bottom panel is a real local shell (PTY plus a VTE grid), not a log view.
`Ctrl+backtick` toggles it from every route, with `Ctrl+²` as the AZERTY-friendly
alternative (and the icon-only terminal button at the far right of the status bar,
with a **Toggle terminal** tooltip).
It sits above the status bar, spans the workspace to the right of the navigation
rail, shrinks the route content instead of covering it, and drags from its top
border. Hiding it never kills a running shell. Each tab owns its own process,
scrollback and status; closing the last tab hides the panel, and a finished
shell keeps its output with **Restart** and **Close**. Tab titles are one line
in the form `>_ <directory basename> - <shell or running command>`, following
live `cd` and foreground-process changes without showing the absolute path; the
active tab shares the terminal background while inactive tabs sit on a greyed
tab bar in both themes.

Every **new** tab starts in the active repository's main checkout. The client
validates that path on the machine running the desktop app. With `repo: global`
the panel asks you to choose a repository, and a checkout that exists only on a
remote daemon host is an explicit error — the terminal never falls back to the
daemon cwd, the process cwd, a task worktree or `$HOME`. Existing tabs keep the
cwd they started with when you switch repositories.

While the terminal has focus it owns printable keys, arrows, `Tab`, `Esc`,
`PageUp`/`PageDown` and `Ctrl+C`; app shortcuts such as `g i`, `r`, `g d`, `?`
and Enter do not fire. `Ctrl+K`/`Ctrl+P` reach the shell, `Ctrl+Shift+P` still
opens the command palette, and copy/paste use `Ctrl+Shift+C`/`Ctrl+Shift+V`
(`Cmd+C`/`Cmd+V` on macOS). New tabs use `Ctrl+~` (or `Ctrl+³` on AZERTY);
`Ctrl+PageDown`/`Ctrl+PageUp` switch tabs and `Ctrl+Shift+W` closes one. The
terminal is local to the desktop process: it does not use the daemon RPC, it
never logs input/output, and OSC 52 clipboard writes stay disabled. Closing the
terminal, a Files panel or a modal returns focus to the surface that owned it
before opening.

Terminal appearance and shell come from `[terminal]` in
`~/.config/favetto/gpui.toml` (editable under Settings → Appearance → Terminal).
The configured font family shapes rows and measures cell width, with a missing
or generic `monospace` face falling back to an installed monospace family; the
font size (8–32 px, default 13) derives line height, cell width and the PTY's
pixel dimensions, so resizing stays in sync. An unset shell falls back to
`$SHELL` and then the platform default; a configured shell path is checked for
existence and executability before spawning and a bad path shows a clear spawn
error with **Retry**/**Copy error** instead of silently falling back. Optional
arguments are preserved per tab, and **Restart** on an exited tab uses the
current shell setting.

A finished run's detail header also offers **Delete run**, which permanently
removes the run, its recorded attempts and its dependency edges after a
confirmation that names the run. It is only shown for `succeeded`, `failed` and
`cancelled` runs; the daemon rejects deletion of a `pending`, `running` or
`awaiting_input` run. Deleting removes that run's usage history, cleans up its
worktree and branch when one is tracked, and never deletes the agent provider's
own transcript.

### Files panel

The **Files** panel (`⇧⌘E`/`Ctrl+Shift+E`, the top-bar **Files** button or the
**Toggle filesystem panel** palette command) is a left-docked navigator for the
active repository's checkout. It survives route changes and opens on the far
left of the working area, immediately right of the navigation rail. It docks at
280 px (240 px minimum) with a 1 px divider and an 8 px grab handle; below the
narrow breakpoint, or whenever docking would squeeze the route, the Detail
column, the Catalog preview or the Agent conversation below its minimum, it
floats as a drawer dismissed with `Esc` or the toggle.

The daemon scans the registered checkout through `repos.files`; the client
never reads the checkout itself and never sends a path. Discovery is
gitignore-aware, skips `.git/`, `target/` and `node_modules/`, does not follow
symlinks and caps the snapshot at 20,000 paths; a capped snapshot says so in the
panel footer instead of pretending to be complete. Directories are derived from
the returned paths, sort before files at every level in case-insensitive
natural order, and the root starts expanded while deeper directories start
collapsed.

Keys: `↑`/`↓`, `Home`/`End` and `PgUp`/`PgDn` move the row; `→` expands a
directory or enters its first child; `←` collapses it or returns to its parent;
`⌘→`/`⌘←` expand or collapse every directory; `Enter`/`Space` toggles a
directory or opens a file in the read-only viewer (navigating to any route
closes the viewer and focuses the destination shell); `c` copies the
highlighted repo-relative path with the standard **Copied to clipboard.**
toast; `r`
refreshes; `/` focuses the inline path filter, and `Esc` clears a non-empty
filter before dismissing only a drawer. Clicks select a row, click a directory
to toggle it, and double-click a file to open it. The filter is a
case-insensitive literal substring of the full path, auto-expands matching
ancestors and restores the prior expansion when cleared. Expansion, selection
and the filter survive closing and reopening the panel for the session;
switching repositories starts a fresh tree. While open, the tree refreshes on
the active repo's debounced `repo.changed` push without resetting the filter,
expansion or selection when the paths still exist; an open file viewer reloads
its file in place on the same push without flashing a loading state. The
no-active-repo, empty,
unavailable-checkout, error, zero-match and truncated states are explicit, and
failure offers **Retry** and **Copy error**. Closing the panel returns focus to
the route content or the top-bar control that opened it; closing it while the
terminal is focused leaves the terminal focused.

## Development

Run the client's gates from its standalone workspace:

```bash
cd gpui
cargo fmt --check
cargo clippy -- -D warnings
cargo test
```

The full feature walkthrough, architecture notes and known framework limits are
in [`gpui/README.md`](https://github.com/oknozor/favetto/blob/main/gpui/README.md)
and [`docs/design/gpui-client.md`](../design/gpui-client).
