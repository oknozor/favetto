# favetto GPUI desktop client

Status: **step 10 (polish)** — the client now has an accessibility and
state-coverage pass. Every surface has loading, empty, error and unauthorized
states; errors carry an actionable message plus a **Copy error** control; Tab
traverses the real tab stops in visual order with a visible focus ring; all
targets meet the 32 px floor (40 px for primary actions); long task and event
lists are virtualized; the live event feed is capped; and the small motion
vocabulary (running spinner, live-follow pulse, retry ring) respects the OS
reduced-motion setting. The plans live in `docs/design/gpui-client.md`.

## What it is

A native desktop client for a running favetto daemon. GPUI is the GPU
accelerated Rust UI framework the Zed editor is built on. The client mirrors the
daemon's vocabulary (`Inbox → Changes → Agent → Catalog → Workflows →
Schedules → Settings`) so users can move between the TUI and this app without
relearning anything (docs/design/gpui-client.md §2).

## Visual conventions

Horizontal separators use one shared convention in `src/theme.rs` and
`src/components.rs`:

- Structural rules (top/status bars, route headers, docked panel headers,
  overlay headers/footers and list section headers) are 1 px full-bleed
  `theme.colors.border`.
- Primary headers use `PANEL_HEADER_HEIGHT` via `header_band` (routes/overlays)
  or `panel_header_band` (docked panels), so side-by-side columns line up at
  the same baseline. Secondary control/filter rows use
  `PANEL_SUBHEADER_HEIGHT` via `subheader_band` / `panel_subheader_band`;
  footers use `overlay_footer` / `panel_footer_band`.
- Overlay search pickers draw their divider on `overlay_search_header` and
  keep the input's focused accent ring inset, so focus never turns the header
  rule into a 2 px accent border.
- The terminal keeps its structural top border separate from the focused
  inset ring, and the terminal tab strip/footer use the shared band primitives.
- Markdown rules and table/code borders intentionally use the subtler
  `content_rule` / `content_rule_color` token (`CONTENT_RULE_OPACITY`).

## Prerequisites

- **Rust toolchain**: `rustc 1.94` or newer (package `rust-version`).
- **Linux**: `libxkbcommon` (`libxkbcommon-dev` on apt, `libxkbcommon-devel`
  on dnf) — the UI framework needs it for keyboard handling at runtime.
- **Wayland or X11**: the build features of `gpui` target Wayland or X11
  (`libwayland-dev` or `libx11-dev` respectively).
- **fontconfig**: `fc-list`/`fc-match` (`libfontconfig-dev`/`libfontconfig1-dev`)
  — the text system uses fontconfig on Linux.

A display server running (Wayland or X11) is needed to actually open the
window.

## Building and running

```sh
cargo run
```

The window opens titled **"favetto"** (default 1280×800, minimum 900×600). With
the daemon running locally, the top bar shows the daemon's active repo
(`repos.list`, or `repo: global` when none is active) and the connection pill
(**● Connected**), and the status bar shows the endpoint plus a compact
ping-status dot whose tooltip carries the round-trip latency and daemon cwd
(green when the last ping succeeded, warning while waiting, danger on failure).
The footer's right side holds **Shortcuts**, the vertically centered
**Reconnect** control, a small separator and an icon-only terminal toggle; the
event and cursor counts are not shown. Clicking the repo label (or running **Switch repository** in
the command palette) opens a searchable picker with a leading `global` row, the
known repos filtered by name or path, the active marker and a `(missing)` suffix
for unavailable checkouts. Selecting a row calls `repos.activate`, closes the
picker once the daemon reports the requested repo active (from the activation
reply or the `catalog.updated`-driven refresh) and updates the bar and lists
immediately; a rejection keeps the picker open with the error inline. A switch
made by another client arrives through `catalog.updated`. Inbox shows only the
active repo's rows, while Catalog also keeps global definitions visible,
matching the TUI. Stopping the daemon flips the pill to
**◌ Reconnecting (n)**; restarting recovers automatically. A rejected token
shows **● Unauthorized** together with the token file path to fix, and the
Reconnect action retries after the token/test daemon is corrected.

Keyboard: `⌘K`/`Ctrl+K` opens the command palette, `g i` (or the legacy `g t`)
jumps to Inbox, `g d` jumps to Changes, `g a`/`g c`/`g w`/`g s` jump to
Agent/Catalog/Workflows/Schedules, `⌘,`/`Ctrl+,` opens Settings, `⇧⌘E` toggles
the Files panel, `?` opens the shortcut sheet, `Esc` closes the topmost overlay
or steps back from a pushed detail. **Tab** and **Shift+Tab** move real focus
through the top bar, sidebar, Files tree, active surface, detail column (Inbox
only) and status bar in visual order; **Enter** or **Space** activates the
focused control.

The **Files** panel is a global left navigator for the active repository's
checkout. `⇧⌘E`, the top-bar **Files** button and the **Toggle filesystem
panel** palette command share one action, and the panel survives route changes.
It is served by the repo-scoped `repos.files` RPC: the client sends the rendered
repo name, the daemon resolves it through the registry, and the result is a
bounded, gitignore-aware, repo-relative snapshot with a `truncated` flag. The
client never sends a path and never reads the `cwd` it receives for display.
It docks at 280 px (240 px minimum) beside the route with an 8 px grab handle;
below the narrow breakpoint, or when docking would squeeze the route, Detail,
Catalog preview or Agent conversation, it floats as a drawer dismissed with
`Esc` or the toggle. Rows are 32 px, directories first in case-insensitive
natural order (`file2` before `file10`), and a 20,000-path snapshot stays
virtualized. Every row carries a 16 px monochrome SVG icon from the bundled
`assets/icons/file_icons/` pack, served through `AssetSource`/`with_assets` and
tinted with the active theme: distinct collapsed/expanded and named directory
icons (`node_modules`, `.git`, `.github`, `src`, `tests`), exact filename/stem
icons (`Dockerfile`, `Cargo.toml`, `Cargo.lock`, `package.json`, `.gitignore`,
`LICENSE`, `README`, `docker-compose.yml`), case-insensitive extension icons
(`.rs`, `.rs.in`, `.ts`/`.tsx`, `.js`, `.json`, `.toml`, `.yaml`/`.yml`, `.md`,
`.go`, C/C++, `.sh`, `.sql`, images, archives), a MIME-family fallback and the
generic file icon. Resolution is deterministic from the repo-relative path
alone — no file bytes, no client filesystem access and no RPC change. The repository root is expanded, deeper directories start
collapsed: `↑`/`↓`, Home/End and PgUp/PgDn move, `→` expands or enters a child,
`←` collapses or returns to the parent, `⌘→`/`⌘←` expand/collapse all, and
Enter/Space toggles a directory or opens a file in the read-only viewer.
`/` focuses an inline filter over the full path; matching ancestors
auto-expand, the match count is shown, a zero-match query offers **Clear
search**, and clearing restores the previous expansion. `c` copies the
highlighted repo-relative path (with the standard **Copied to clipboard.**
toast), `r` refreshes, and `Esc` clears the filter before dismissing only a
drawer. Clicks select a row, click a directory to toggle it, and double-click a
file to open it. Expansion, selection and the filter survive closing/reopening
for the session; a repo switch starts a fresh tree. While open, the tree
refreshes automatically on the daemon's debounced `repo.changed` push for the
active repo, keeping expansion, filter and selection when the paths still
exist. The empty, no-active-repo, unavailable-checkout, error (Retry/Copy
error), zero-match and truncated states are explicit. The panel never reads the
client filesystem, accepts no path and mutates nothing.

The **file viewer** opens from a Files activation or the shared `OpenFile`
action and loads contents through the repo-scoped, bounded, read-only
`repos.read_file` RPC (never a client path). On wide windows it is a reading
pane beside the Files tree; on narrow windows it is a pushed page closed with
`Esc`, which restores focus to the Files tree (or the shell). Navigating to any
route from the sidebar, top-bar Settings, command palette or `g`-jump also
closes the viewer, cancels its in-flight read and returns focus to the shell
destination; this includes clicking the route that was already active. The
header shows the repo-qualified path, detected language, a **Read-only**
indicator, **Copy path**, **Copy file**, **Copy selection**, **Reload** and
**Close**; `r` reloads
and `c` copies the path. Tree-sitter highlights Rust, TOML, Markdown, JSON,
TypeScript/JavaScript, Python, Go, C/C++, Java, shell, YAML and SQL using
`theme.syntax` (multi-line comments and strings included); unknown, binary and
unparseable files stay plain monospace. Parsing runs off the UI frame once per
repo/path/content revision and is cached by content hash; repaint, scroll,
selection and resize never re-parse, while Reload, a path change or a repo
switch invalidates. While open on the active repo, a `repo.changed` push
reloads the file in place without replacing the visible content with a loading
state, so the reader keeps their target and the new text lands when it arrives.
Loading, empty, binary, invalid-UTF-8, truncated,
unavailable/missing/permission-denied, stale and error-with-Retry/Copy-error
states are explicit, and stale replies from an older repo, path or request id
are dropped. Selection, **Copy file** (only the loaded text, never truncated
bytes) and **Copy path** use the shared clipboard toast. The surface has no
editable buffer: paste and editing shortcuts are no-ops. The viewer and the
Changes diff share the configured editor typography from `[editor]` in
`gpui.toml` (default `monospace` 13 px, size 8–32 px): line height, gutter,
horizontal scroll bounds, selection hit-testing and the shaped-row cache follow
the saved font, and changes apply live to open views. An unavailable face falls
back to an installed monospace family and a missing or proportional face is
warned about in Settings.

The **terminal panel** is a local interactive shell in the bottom dock. Press
`Ctrl+backtick` (or `Ctrl+²` on AZERTY) to show or hide it, or click the
icon-only solid terminal button at the far right of the status bar (with a
**Toggle terminal** tooltip); it spans the workspace
beside the navigation rail, shrinks the route content, and resizes by dragging
its top border. Hiding never kills a running shell, and a completed shell keeps
its output with **Restart**/**Close**. Every new tab (`Ctrl+~`, or `Ctrl+³` on
AZERTY) starts in the active repository's main checkout on this machine;
`repo: global`, a missing local path and a remote-only daemon checkout are
explicit states with no fallback. Each tab has its own PTY, scrollback and
status; `Ctrl+PageDown`/`Ctrl+PageUp` switch tabs and `Ctrl+Shift+W` closes one.
Tab titles read `>_ <directory basename> - <shell or running command>`, follow
live `cd` and foreground commands, and never show the absolute path; the active
tab blends into the terminal background while inactive tabs sit on the greyed
tab bar. While focused, the terminal owns shell input (`g i`, `r`, `?`, `Tab`,
`Esc` and arrows do not trigger app actions), `Ctrl+K`/`Ctrl+P` reach the shell,
`Ctrl+Shift+P` opens the palette, and `Ctrl+Shift+C`/`V` copy and paste. The
terminal never uses the daemon RPC, logs input/output or enables OSC 52.
Terminal font family, font size (8–32 px, default 13) and an optional shell +
arguments come from `[terminal]` in `gpui.toml`; the resolved family shapes rows
and measures cell width, the size derives line height and PTY cell pixels, and
an unavailable/proportional face is warned about in Settings. A missing `shell`
falls back to `$SHELL`/the platform default, while a configured path is
validated for existence/executability before spawn and a bad path shows a clear
spawn error. New and restarted tabs use the current shell; existing tabs keep
their spawn-time shell. Closing the terminal, Files panel or a modal returns
focus to the surface that owned it before opening; closing Files while the
terminal is focused leaves the terminal focused.

On the merged Inbox surface, `↑`/`↓` move over the pinned Needs you queue and
the full run history (Home/End and PageUp/PageDown jump), `Enter` opens the
highlighted run, `c` cancels a live run and `r` retries a finished one (both
confirm first, then update the row immediately), `/` focuses the search field,
`Esc` clears it, and `[`/`]` step the five status segments. A **Needs you**
lens isolates the urgency queue; `F5` refreshes the surface so `r` stays
reserved for retry.

On the Changes surface (`g d`), review the active repository without leaving
the client. Pick a base and a compare target from the grouped worktree, local
branch, remote-branch and tag lists (or press the swap button); the default
base is `origin/HEAD`, `main`, `master` or the main worktree's branch, and the
compare default is the main worktree. The header shows both short SHAs, a
`dirty` marker for worktrees and `N files, +A -D`. The file list is virtualized
and filterable (`f`; matching is a case-insensitive path substring), while
selecting a file loads its unified hunks lazily through the shared read-only
document view using the configured editor font. `[`/`]` move between files,
`↑`/`↓` and `PgUp`/`PgDn` scroll,
`r` re-lists targets and re-runs the comparison, and `c` copies the selected
patch. While Changes is open, the daemon's debounced `repo.changed` push for
the active repository automatically refreshes targets, comparison and selected
file hunks; the previous list and document stay visible while loading, the
selected endpoints, filter and still-existing file path are preserved (a
deleted selected file moves to the nearest surviving row), and pushes for
another repo or the global view are ignored. The previous file stays visible
while the next one loads, and replies
from an older repository, revision or request id are dropped. No-active-repo,
non-git/missing, unavailable-worktree, loading, error, no-changes, binary,
truncated and stale-revision states are explicit; nothing is staged, reverted,
committed or checked out.

On the Agent surface (`g a`), pick an available agent and press `Enter` or `n`
to start a free-standing `agents.start` session in the active repo's main
checkout (never the daemon cwd or a task worktree). `i` interrupts the current
turn, `x` closes the session through `agents.close`, and `m` opens the same
slash-command composer as the task detail. The **Sessions** panel is a
persistent, resizable history drawer: docked beside the conversation on wide
windows, open by default, and drawn over it on narrow ones. `s` or the
**Sessions**/**Hide sessions** button toggles it, and the choice survives route
changes. Live `agents.list` rows come first under **Live**, durable
`agents.history` rows follow newest first under **History**, counts are shown in
the headings, and the current session is marked. An always-visible title filter
under the header narrows both groups: `/` (or a click) focuses it, matching is a
case-insensitive literal substring of the displayed title (including the
agent/repo fallback), and ids, cwd, tasks and transcripts are not searched. The
headings count the visible rows, empty groups disappear, and a zero-match query
names the query with **Clear search**. A row shows its title or a fallback,
lifecycle, agent, cwd, linked task and updated-time hint; a live row attaches
with `agents.attach`; an ended loadable row restores with `agents.load`; failed
or unsupported rows are disabled with their reason. Switching never starts,
closes or replaces a session, and the panel stays open — only `n` starts a new
one — while a bounded per-session cache keeps each visited feed, activity and
composer draft. History refreshes on first show, on `r`, and after
start/close/exit; the query survives those refreshes and is cleared when the
panel closes. The divider drag is clamped so neither the conversation nor the
navigation rail is squeezed. `↑`/`↓`, `Home`/`End`, `PageUp`/`PageDown` and
`Enter` act on the panel (or its active filter) while either has focus, `Esc`
clears the query before dismissing only the narrow drawer, and `n`/`i`/`x` keep
working while the panel is visible but unfocused. With `repo: global` active the surface asks you to select a
repository first. Model, thinking level
and build/plan mode come from the agent's advertised session options rather than
a hardcoded selector. Clicking one opens a list of every advertised value
(grouped and described as the agent reports them); pick a row with the mouse or
`↑`/`↓`/`Home`/`End`, confirm with `Enter`, and dismiss with `Esc` without
changing anything. The exact chosen value is applied with `agents.set_option` or
`agents.set_mode`; a selector is disabled until that call returns, so a stale
snapshot never re-sends the same target.

On the Catalog surface, `↑`/`↓` move the definition highlight, `Enter` opens
the launch sheet, `/` focuses the search field, `h` collapses/expands the
highlighted folder, `⌘N`/`Ctrl+N` opens the one-shot session sheet, and `Esc`
closes the sheet, then clears the search. Inside a sheet, `Tab`/`Shift+Tab`
move between fields, `←`/`→` cycle a declared choice list, `⌘↵`/`Ctrl+↵`
launches (or opens the one-shot session), and `Esc` cancels.

The merged Inbox loads one `tasks.list` (limit 500) and `agents.list` snapshot
on connect and follows `task.updated`, `agent.state` and `agent.event` pushes. A blocked session shows up without a manual refresh; overlapping pushes
coalesce into one RPC round trip. A refresh keeps the previous rows visible, so
the list never flickers.

The urgency queue, the filtered run list and the de-duplicated history are
memoized on the snapshot revision plus the search/filter, and handed to the
view as `Rc` values, so a render never clones or re-sorts the 500-row snapshot.
The history is a `uniform_list`: only the visible row window is measured and
painted. The
detail's Output tab uses GPUI's variable-height `list` with the same lazy
window, and the live feed is capped at 2,000 retained frames.

Opening a run (Enter or a row click) fills the detail column. The header stays
pinned while the tab body scrolls:

- **Output** is one merged view. It backfills `tasks.events` (up to 2000
  events per page) and appends live `agent.event` pushes in `seq` order. A
  terminal run keeps replaying that durable event log, so text, reasoning and
  tool calls stay in their original chronological order after a reload or
  daemon restart; a bounded `RunSummary` persisted in `task.output` is the
  fallback when no event log is available (pruned or never produced). A run
  without structured events renders its plain persisted output as feed rows
  (prose as Markdown messages, `[tool]` marker lines as tool cards), so the
  Output tab has a single style for live, replayed, summarized and plain runs
  alike.
  Agent
  output is mouse-selectable; `Cmd/Ctrl+C` copies the last-clicked selection
  and `Cmd/Ctrl+A` selects that whole region. **Copy output** remains the
  whole-run shortcut. Every clipboard write shows the same success toast, and
  every fenced code block carries a **Copy code** button that copies the source
  without its fence or language tag.
- Live, replayed and durable rows share one model: consecutive text/reasoning
  deltas become one block, tool start/finish events merge into one card, usage
  and errors keep their own rows, and the summary fallback renders as
  session → message → reasoning → tools → usage → error → run boundary.
  Unknown event kinds are skipped and counted, never fatal. Agent messages and
  reasoning render as Markdown — headings, lists, tables and fenced code with
  language highlighting — and links open `http(s)` targets in the browser.
  Parsing is cached per feed revision, so completed blocks are not re-parsed on
  every delta.
- **Runs** is the `tasks.runs` attempt table: attempt, status, exit code,
  duration and usage.

On wide windows, the detail column opens at half the content region — the window
width less the 220 px sidebar — through the same clamp as a drag: 450 px at the
1120 px breakpoint, 530 px at 1280 px and 850 px at 1920 px. Its left edge is an
invisible 8 px resize handle with a column-resize cursor. Dragging it clamps the
width to 280 px at the minimum and, at the maximum, to the viewport less the
sidebar and an 8 px grab gap: the working list collapses to that gap so the
divider stops just short of the navigation rail and stays grabbable. Until the
divider is dragged, the default follows window resizes; after a drag, that width
lasts for the session. The narrow pushed page is unchanged.

The task detail's Output tab and the Agent surface use the same conversation
implementation (`src/conversation.rs` for the model and
`src/views/conversation.rs` for the view). The detail wraps it with its task row,
Output/Runs tabs and task-scoped restore; the Agent surface wraps it with a
task-free header, the agent picker and cached, grouped model select start form,
and a bounded per-session cache that survives route switches and explicit
session changes. There is no second copy of the feed, composer, permission
banner, elicitation modal or session-option logic. Both routes page the same
durable `agent_events` log: the task route resolves its session through
`tasks.events`, while the task-free Agent panel pages `agents.events` by session
id, so a switched-to or restored session keeps its chronological structured
history instead of falling back to a raw transcript.

A blocked run pins a warning banner with the request message and its options;
**Allow once**, **Always allow** (when the agent offers it) and **Reject** map to
`agents.reply` and are disabled while the correlated reply is in flight. A
screen-detected prompt has no `request_id`, so the banner explains that it must
be answered in the agent's terminal instead of guessing.

**Follow tail** (in the tab bar) keeps the viewport at the newest content. A
wheel/trackpad scroll toward the top pauses it; when live events arrive while
pinned off the tail, the tab count and a **new events** pill appear. Clicking
the pill (or re-enabling Follow) jumps back to live. Empty Output/Runs states
and per-tab Retry buttons are explicit; a failed read never hides an older
feed.

The Catalog loads one `catalog.list` on connect and whenever the daemon pushes
`catalog.updated`. Definitions are grouped by repo namespace (`repo:<name>`),
then by their folder, then by name; `Global` comes last. Group and folder
headers collapse, and both the collapsed set and the query survive the session.
The search field fuzzy-matches definition names only. Selecting a row
loads `catalog.get` and splits the task file at the first line whose trimmed
content is `---`: the TOML front matter is syntax-highlighted, the separator is
muted, and the Markdown prompt renders with the same headings, lists, tables,
quotes, rules and fenced-code highlighting as the Output feed. A file without a
separator is treated as all Markdown. Parsing is cached per definition/source
revision, so repainting or scrolling does not re-parse it; **Copy** still puts
the exact raw source, including the front matter, on the clipboard.

The preview opens at half the content region — the window width less the 220 px
sidebar — through the same clamp as a drag: 450 px at the 1120 px breakpoint,
530 px at 1280 px and 850 px at 1920 px. Its left edge is an invisible 8 px
resize handle with a column-resize cursor. Dragging it clamps the width to
280 px at the minimum and, at the maximum, to the viewport less the sidebar and
an 8 px grab gap beside the definition list. Until the divider is dragged, the
default follows window resizes; after a drag, that width lasts for the session
(selecting another definition or refreshing the catalog keeps it).

**Start with variables…** (or `Enter`) opens the launch sheet. It shows the
definition's agent, provider/model, `cwd`, schedule and every declared `[[vars]]`
entry. Required values are marked and validated inline; `int`/`bool` and fixed
choice lists are checked before anything is sent. Multiline values use a wrapped
text area and accept `Enter` as a newline. A launch sends `tasks.start` with
`{ name, input }`; success closes the sheet, shows a toast and opens the new
run's detail. A daemon rejection stays attached to the sheet as an inline error,
so the user can correct the input instead of losing it.

An empty catalog explains that definitions are Markdown files under the repo's
`.favetto/tasks/` directory. **New one-shot session** (toolbar or `⌘N`/`Ctrl+N`)
opens the secondary sheet: an agent picker from `agents.list` plus an optional
working directory, sent through `tasks.start_oneshot`. The resulting run is
opened in the task detail immediately.

The Workflows surface is reached with `g w`, or from a run's **View workflow**
button when that run belongs to a workflow. It groups the current `tasks.list`
snapshot by `root_or_self` and lists only roots with more than one task
instance, so ordinary single-task runs stay in the Inbox history. Each listed
workflow shows its `done / total` and a progress bar (counted from the instances
the daemon returns, never estimated). Selecting a root loads `workflow.inspect`
and draws its task instances as a left-to-right DAG: every node carries its display
name, status icon + label, `attempt n`/failure summary where applicable, a
`root` chip for the root instance and a dashed `blocked` outline for a pending
instance waiting on a `needs` predecessor. Edges follow each instance's
`parent_id` and end in a filled arrowhead at the child card, so the parent →
child direction is visible even on fan-out and multi-row edges; a parent with
several children fans out from evenly spread ports on its right edge, and the
selected node's incoming edge and its head turn accent. Columns are filled by a
preorder walk of each parent's subtree (siblings keep creation-time order), so
edges between different parents do not cross. Edges are painted in window
space with the canvas bounds origin added, so they stay on the cards while the
graph scrolls or the window resizes. Parentless and unknown-parent
instances are graph roots. A directly
started run that has spawned or unblocked another task is its own root and
carries a short explanation; a lone direct run is not listed. When the snapshot
has no multi-task roots the surface explains where workflows come from instead
of showing a blank panel.

`↑`/`↓` move the node highlight in graph order (the selected node scrolls into
view), `↵` reveals the task detail **in place** (wide windows add the detail
column, narrow windows push it; `Esc` returns to the graph), `⇧↵` still opens the
node in the Inbox route, `c` opens the root-cancel confirmation (it names the
number of non-terminal instances) and `r` retries the highlighted failed
instance. `[`/`]` move the root highlight without a mouse and close any open
node detail. The same actions are available as buttons. Running nodes spin the
status glyph; awaiting nodes get a small repeating attention pulse;
`FAVETTO_REDUCE_MOTION=1` (or the GTK setting) renders the same static icon and
label, and no frames are requested when nothing is active. **Refresh** (or the
palette's Refresh data) reloads the inspect. Cancel marks every non-terminal row
immediately and retry moves its row back to pending, then both reconcile with
the RPC response and the next `task.updated` push.

The Schedules surface (`g s`) lists `schedules.list` as a table of enabled
state, cron expression, task and the daemon-computed next run (absolute UTC plus
a relative hint). `n` opens the create sheet, `↵` edits the highlighted row and
`d` opens the delete confirmation. The sheet has a cron field with inline
validation and a plain-language hint (five-field expressions get a zero-seconds
field; the hint names the cadence and the next fire), a task picker from
`catalog.list`, and an enabled toggle (`⌘E`/`Ctrl+E` or a click). `Tab`/
`Shift+Tab` walk the fields; when the task picker is focused, `↑`/`↓` move its
selection. `⌘↵`/`Ctrl+↵` saves. A rejected save stays attached to the sheet; a
saved row appears immediately with its `next_run`.
Deleting names the task and cadence, and the row disappears only after the
daemon answers.

Settings (`⌘,`/`Ctrl+,`) is stacked into five cards. **Connection** edits the
daemon address and token in place: `host:port`, `http(s)://…` and full `/rpc`
URLs are accepted, the normalized base URL is previewed before saving, and a bad
address shows the precise reason without touching the live connection. **Test
connection** runs `system.ping` against the draft and reports the round-trip
latency and daemon cwd, or the exact transport error. **Save** rewrites
`gpui.toml` and restarts the transport; **Use defaults** restores
`http://127.0.0.1:7878` and the shared token file. **Agents** is the read-only
`agents.list` roster (availability, command, `acp`/`pty` backend, live sessions).
There is no global session browser: opening a task resolves its own agent
conversation on demand through `tasks.session` and restores it with `agents.load`
when it ended loadable. Restoration never starts a session, sends a prompt or
changes the task row; the replayed conversation appears in the task detail's
Output surface, labelled with its agent and lifecycle state.
**Daemon / global config** edits the daemon's `config.toml` as a schema-backed
form through `config.get`/`config.set`. Controls are generated from the committed
JSON schema, so strings/paths use text inputs, booleans checkboxes, integers
validated numeric inputs with units, enums chips, lists repeatable rows and
`env`/`headers` key/value rows; agents, repository seeds and MCP servers are
add/remove cards. Descriptions and defaults come from the schema, an optional
field can be reset to its default, and a per-field badge marks `FAVETTO_*`
overrides. It is separate from `gpui.toml`; a missing file opens with defaults.

**Advanced / raw TOML** keeps the repair path: comments, unknown keys, client-side
`[tui]` settings and a malformed file are edited as text. Form edits patch the
loaded document rather than reserializing it, so comments, unknown keys and the
file mode survive. Secrets (agent `env`, MCP `env`/`headers`) are masked, an
untouched secret stays "unchanged" and the redaction sentinel is echoed on save so
the daemon restores it; **Clear** removes the key. **Save daemon config**
validates the draft and the startup preflight before an atomic, revision-checked
write; daemon errors are attached to the field they name when possible, and a
successful save reports which sections need a daemon restart (`[tui]` is
client-side). **Appearance** switches System/Dark/Light and Comfortable/Compact
live and persists both, and its **Terminal** rows edit font family, font size,
shell and shell arguments with validation and fallback warnings; **Save
terminal** (`⌘↵` in Appearance) writes the `[terminal]` table and applies it to
the renderer, while new/restarted tabs pick up the saved shell. **Thinking** chooses whether finished reasoning rows are
Expanded or Collapsed; a row that is still streaming always starts expanded and
can be folded per row in the feed. **About** shows the client version, daemon cwd, endpoint,
both config paths and a docs link, and states that no telemetry is collected.
`Tab`/`Shift+Tab` walk form controls, `Enter`/`Space` toggles a checkbox or cycles
an enum, `Enter` on text moves on, `⌘↵` saves, `⌘T` tests.

## Pointing it at a daemon

The connection is configured in `~/.config/favetto/gpui.toml`:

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
# Optional monospace family (default "monospace"); unavailable faces fall back
# to an installed monospace family.
font_family = "monospace"
# Optional size in px, 8–32 (default 13); line height and PTY cell size follow.
font_size = 13
# Optional shell override (validated before spawn); unset uses $SHELL/platform.
# shell = "/bin/zsh"
# args = ["-l"]
```

Without a file the client uses `http://127.0.0.1:7878` and the token at
`~/.local/share/favetto/token` (the same file the TUI uses).
Endpoint input is normalized (Postel's Law): trailing slashes, a pasted `/rpc`
or `/events` path, and a missing scheme are all accepted. An address that cannot
name a host is refused with the specific reason in Settings rather than silently
replaced. A token typed into Settings is written as an override; leaving the
field blank keeps the shared token file.

## Architecture notes

- `src/config.rs` — config/token loading and endpoint normalization.
- `src/transport.rs` — typed `RpcClient` over `favetto-wire` frames, bearer auth,
  and one wrapper per method used by the client (`system.ping`, tasks, catalog,
  agents, workflows, schedules, repos, `events.subscribe`). 401 becomes
  `ClientError::Unauthorized`; malformed frames become typed protocol errors.
- `src/sse.rs` — incremental SSE parser (id/event/data/retry, CRLF, multi-line
  data, UTF-8 split across chunks), monotonic cursor, exponential backoff, and a
  deliberate stop on 401. Frames decode into a typed `Push` value.
- `src/runtime.rs` — a dedicated tokio thread bridged to GPUI with
  `async-channel`: commands in, connection state/cursor/pushes out.
- `src/state.rs` — the single `ClientState` entity; the foreground drain task
  folds updates in and calls `cx.notify()`. It also owns the active route, the
  pushed-detail flag, the shared task snapshot (tasks + sessions + agent
  roster), the single merged Inbox selection, its status filter, search query
  and Needs you lens, the Catalog model, the repo registry/active-repo scope,
  the confirmation dialog and the toast. Inbox derivations are memoized on a
  snapshot revision and shared with `Rc`; action errors use one `copy_text`
  clipboard path.
- `src/repos.rs` — the pure repo model: `repos.list` registry, active-repo
  label, Inbox vs Catalog scoping, the searchable picker (global row, active
  marker, `(missing)` repos, keyboard selection) and the `RepoCheckout`
  resolver used by Files, Changes and the terminal. Unit-tested without a
  window.
- `src/files.rs` — the pure Files tree model: derived directories, directories-
  first natural sorting, case-insensitive path filtering with auto-expanded
  ancestors, session expansion, the virtualized visible-row flattening, the
  selection clamp and each row's resolved icon/MIME. Unit-tested without a
  window.
- `src/file_icons.rs` — the pure deterministic path-to-icon/MIME resolver:
  exact filename/stem matches, compound and case-insensitive extension lookup,
  MIME-family fallback, collapsed/expanded and named directory icons. No GPUI,
  filesystem or content access; unit-tested without a window.
- `src/assets.rs` and `assets/icons/file_icons/` — the embedded monochrome
  16 px SVG file-icon pack served through `gpui::AssetSource` and registered in
  `main.rs` via `Application::with_assets`.
- `src/views/files.rs` — the left-docked navigator: header/footer, filter field,
  32 px virtualized rows with SVG file icons, resize handle and the explicit
  loading, no-repo, unavailable, empty, zero-match and truncated states.
- `src/file_view.rs` — the pure file viewer model: request identity/stale-reply
  rejection, explicit loading/empty/binary/invalid-UTF-8/truncated/unavailable/
  stale/error states, stale detection after Files refreshes and the bounded
  repo/path/content-hash syntax cache. Unit-tested without a window.
- `src/syntax.rs` — path-based language detection, Tree-sitter grammar
  configuration, capture-to-semantic-class mapping and multi-line byte ranges
  split into per-line spans. Unit-tested without a window.
- `src/views/file_viewer.rs` — the read-only viewer surface: repo-qualified
  header, language/Read-only indicators, copy/reload/close controls, explicit
  state panels and the shared `DocumentView` with styled runs.
- `src/load.rs` — `Loadable<T>` with monotonic request ids, stale-reply
  rejection and refresh-without-flicker for repo-scoped reads.
- `src/conversation.rs` — the task-neutral conversation model: feed cursor,
  plan/command snapshots, prompt draft and slash completion, permission and
  elicitation correlation; wrapped by `TaskDetail` and `StandaloneAgent`.
- `src/agent.rs` — the free-standing Agent state: chosen agent and structured
  model selection, per-agent provider-catalog cache, frozen main-checkout cwd,
  session lifecycle and start failures.
- `src/catalog.rs` — the pure Catalog model: repo/folder grouping, fuzzy
  name-only filtering, session-scoped collapse keys, preview state, and the
  launch/one-shot forms with required/type/choice validation. Unit-tested
  without a window.
- `src/inbox.rs` — the pure urgency model: the Needs you queue, the 24-hour
  failure window, oldest-first fair-queue order, status fallbacks and the
  compact duration/cost formatters. Unit-tested without a window.
- `src/tasks.rs` — the pure run-list model: the five-segment filter with
  query-scoped counts, fuzzy matching over the task name, newest-first and
  relevance ordering, and the terminal/cancellable helpers behind `c`/`r`.
  Unit-tested without a window.
- `src/workflow.rs` — the pure Workflows model: roots grouped by
  `root_or_self`, parent edges joined from the cached task rows, the
  deterministic cycle-safe left-to-right layout, graph-ordered selection,
  `done / total` progress and optimistic cancel/retry state. Unit-tested
  without a window.
- `src/schedules.rs` — the pure Schedules model: cron normalization/validation
  with the daemon's parser configuration, plain-language cadence and next-fire
  hints, the sorted table, the create/edit sheet and the delete confirmation.
  Unit-tested without a window.
- `src/detail.rs` — the pure detail model: output-envelope extraction and ANSI
  stripping, usage/cost formatting, event-feed grouping (text, reasoning,
  tools, usage, errors, boundaries), the permission-request resolver, the
  task-scoped conversation restore state, and a tolerant `tasks.events` decoder
  that skips unknown event kinds. Unit-tested without a window.
- `src/settings.rs` — the pure Settings model: the endpoint/token draft, the
  precise normalization preview, the connection-test result and the logical
  Tab order. Unit-tested without a window.
- `src/routes.rs` — the route vocabulary, labels, icons, jump hints and empty
  copy in one place.
- `src/actions.rs` — actions plus the keymap; every shortcut is bound to an
  action in a `key_context`, never matched as a raw key string in a view.
- `src/palette.rs` — pure command-palette model: fuzzy filtering, wrapping
  selection, recents and command execution kinds (unit-tested without a window).
- `src/layout.rs` — the responsive breakpoint helper (the container-query
  equivalent for this GPUI version) and the detail/pane-width clamp helpers.
- `src/resize.rs` — the shared drag-to-resize state behind the detail column,
  Catalog preview and terminal dividers: pointer math, the drag marker and the
  zero-sized drag preview.
- `src/workspace.rs` — the single owner of docked/drawer geometry and panel
  sizing for the Files/terminal surfaces; `content_rect` is what views negotiate
  inside instead of subtracting the rail themselves.
- `src/repos.rs` — the pure repo model: `repos.list` registry, active-repo
  label, Inbox vs Catalog scoping, the searchable picker and the shared
  `active_repo_checkout()` resolver used by the terminal.
- `src/terminal.rs` — the pure terminal panel model: monotonic tab ids, open
  state, height, tab selection, the concise tab-title rule and the no-fallback
  cwd rule (`resolve_cwd`).
- `src/terminal_runtime.rs` — one `alacritty_terminal` PTY/VTE session per tab:
  shell/env setup (validated `[terminal]` shell/args, then `$SHELL`),
  resize/input with font-derived cell dimensions, live cwd/foreground-command
  tracking, exit events, and process-group shutdown/reap.
- `src/term_keys.rs` — the table-tested `Keystroke` → PTY byte encoder and
  bracketed paste.
- `src/motion.rs` — OS reduced-motion detection (GTK settings plus
  `FAVETTO_REDUCE_MOTION`/`GTK_ENABLE_ANIMATIONS`). Motion is limited to
  progress, live-follow and retry states; everything else changes state
  immediately.
- `src/components.rs` — focus ring, keycaps, connection pill, empty state,
  copy-error action, shortcut rows, the shared `file_icon` SVG wrapper and the
  shared spinner/pulse primitives (`animated_icon`, `pulse_dot`, `pulse_glyph`)
  used by the shell and route views. The focus helper enforces the 32 px
  minimum target; `FOLDER_GLYPH`/`FILE_GLYPH` remain fallback text glyphs for
  surfaces that do not render the SVG pack yet.
- `src/views/` — one entity per route plus the shared conversation panel and the
  contextual detail view. The Inbox history and the detail Output feed are
  virtualized.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Deviations from the plan are recorded in this file as the chain progresses
(docs/design/gpui-client.md §5, cross-cutting constraint 4).

### Step 02 deviations / additions

- `config::save_to` exists already (rather than waiting for step 09) so the file
  format has one owner beside `load_from`; Settings will call it.
- The status line also shows the resume cursor and the last decoded push. This is
  temporary diagnostic surface, replaced by the real status bar in step 03.
- `RpcClient` exposes the full set of step-02 required wrappers but does not yet
  have UI call sites for all of them; the module carries a scoped
  `#![allow(dead_code)]` until the views arrive.

### Step 03 deviations / additions

- **No container queries in this GPUI build.** The pinned `gpui 0.2.2` exposes
  no `container_query` primitive, so `layout::container_query` reads the
  full-window viewport width behind one named function. For this shell the root
  container is the window, so the result is equivalent; the breakpoint is
  `theme::NARROW_BREAKPOINT` (1120 px). Below it the detail column becomes a
  pushed page with a Back button.
- **Settings is read-only in this step.** It shows the effective endpoint, token
  source, live connection pill, appearance and a Reconnect action; editing and
  the agent roster land with step 09.
- **Palette input scope.** The palette accepts typed characters and Backspace
  through GPUI key events (`key_char`); full IME marked-text handling via
  `EntityInputHandler` is deferred until search needs non-ASCII composition.
  The palette remembers its last query for the session and keeps five recent
  commands in memory (newest first).
- **Inbox badge wiring.** `ClientState::awaiting_count` and the badge rendering
  path are live; the inbox feed that increments it arrives in step 04.
- **Extra Settings chord.** `⌘,`/`Ctrl+,` opens Settings in addition to the
  required `g` jumps and the palette, because `g s` belongs to Schedules.

### Step 04 deviations / additions

- **History excludes Needs you rows.** A blocked or recently failed run is
  already pinned in the first group; repeating it in the history below would
  make the landing surface look busier and give one run two selection targets.
- **Usage cost comes from live sessions.** `tasks.list` omits the run output and
  the task row carries no usage, so a history row shows a cost only while an
  `agents.list` session for that task reports `cost_usd`. The detail surface
  (step 06) owns persisted per-run usage.
- **Elapsed waiting time is the run clock.** The wire exposes `started_at` but
  not when a prompt first appeared, so the fair-queue order and the elapsed cell
  use `started_at`, falling back to `created_at`.
- **Task detail is still a placeholder.** `Enter` (or a row click) selects the
  run, pushes the detail page on narrow windows and echoes the selected name in
  the wide detail column; the header, tabs and permission controls land in
  step 06 exactly as planned.
- **First-fetch error coverage.** An unauthorized/disconnected transport that
  never reaches `Connected` transitions the Inbox from skeleton to the error
  state with Retry, instead of waiting forever for a first fetch that cannot run.

### Step 05 deviations / additions

- **One shared snapshot.** `tasks.list(500)` + `agents.list` feed the merged
  Inbox, so the loader/command were renamed to `RefreshSnapshot` /
  `SnapshotLoaded` / `SnapshotFailed` and the queue and history share one
  skeleton and error state. A push burst still costs one RPC pair rather than
  two.
- **Pending and cancelled rows stay under All.** The daemon's six states would
  make a six-segment control a filter maze (Hick's Law). The five required
  segments own the control; the other two keep their row label and remain
  visible under All.
- **Counts follow the search.** Each segment's badge is computed over the
  query-matched rows, so "Failed 2" always means *two rows* when Failed is
  selected, even with a query active. The All count is therefore the number of
  search matches, not the whole snapshot; the list header still shows the
  snapshot total.
- **`r` means retry on Inbox.** The generic `r` refresh binding is shadowed on
  the Inbox surface; refresh stays on `F5`, the palette's "Refresh data", the
  toolbar button and error banners. `c`/`r`/`/`/`[`/`]`/`d` are registered in
  an `Inbox` key context, and typed search text switches to a `Search` context,
  so nothing fires while the user is typing a query.
- **Keyboard filter stepping.** The segments are clickable and also reachable
  with `[`/`]`; the root keeps keyboard focus (like the palette input) instead of
  introducing a second focus ring that would compete with the list.
- **Optimistic rollback is guarded.** A failed cancel/retry restores the
  previous row only while the row is still exactly the optimistic snapshot, so a
  newer `task.updated` push wins over a late error response.
- **Task cost is live-session cost.** As in step 04, `tasks.list` carries no
  usage; a row shows a cost only while an `agents.list` session for that task
  reports one. Persisted per-run usage lands with the detail surface.
- **Search input scope.** Like the palette, the field accepts typed characters
  and Backspace through GPUI key events (`key_char`); full IME marked-text
  handling via `EntityInputHandler` is still deferred.
- **Live RPC check.** The typed `tasks.cancel` / `tasks.retry` request encoding
  is unit-tested. Against the running daemon, an unknown id returns a structured
  RPC error (the path behind the toast and rollback), and a scratch
  unknown-name task exercised both success paths: `tasks.retry` returned it to
  `pending`, and `tasks.cancel` then returned it `cancelled`.
- **Selection stays visible.** The Inbox history scrolls the highlight into view
  when ↑/↓, Home/End or PageUp/PageDown move it, without fighting a manual
  scroll (the scroll target only changes when the selected id does).

### Inbox / Tasks merge

- **One run surface.** Inbox now owns both the pinned Needs you queue and the
  full, searchable/filterable run history; the separate Tasks route, view,
  palette command, shortcut section and key context are gone. `g t` and the old
  `GoTasks` action stay as aliases that land on Inbox.
- **A run renders once.** In the default view, rows already pinned in Needs you
  are omitted from the history below. A query or status filter shows one flat
  filtered list (including those rows); the **Needs you** lens isolates the
  queue and clears the query/filter first.
- **`r` means retry.** Refresh moved to `F5`, while the palette's **Refresh
  data** command, toolbar Retry button and error banners still refresh.

### Step 06 deviations / additions

- **Read-only selection is per region.** The pinned `gpui 0.2.2` exposes no
  selectable-text primitive, so the client ships a small read-only element over
  a GPUI-free selection model. Dragging, double-click (word), triple-click
  (paragraph), `Cmd/Ctrl+A` and `Cmd/Ctrl+C` work within the clicked output
  block, and every message, tool card, banner and raw-output pane has a copy
  affordance. Selection cannot span separate paragraph/code elements inside one
  virtualized row; whole-message copy and the code-block buttons cover that
  case. Durable agent prose still renders as Markdown through the shared
  Output/Catalog renderer, and **Copy output** copies the entire run.
- **Run-status labels.** `RunStatus` has two outcomes the task enum does not
  (`interrupted`, `timed_out`); the Runs table renders those labels directly and
  keeps `StatusKind` for the shared icon/color vocabulary.
- **Permission banner sources.** The live `agents.list` session is authoritative
  (it carries `request_id`, options and `allow_always`). If the roster has not
  caught up, the last unresolved `InputRequested` in the feed is the fallback.
  A task whose status says `awaiting_input` but has neither source still gets a
  banner saying the prompt is not yet available, with disabled buttons.
- **Unknown event kinds are skipped in both paths.** Live `agent.event` frames
  decode tolerantly in `sse.rs`; the backfill uses a local `DetailEventsCall`
  whose result drops events this client cannot parse and reports the count.
- **Follow is viewport-driven.** A wheel/trackpad scroll up and any render that
  finds the viewport off the tail pause following; a scroll back to the bottom
  (or the pill/toggle) resumes it. Auto-scroll only reacts to content growth, so
  a deliberate scroll is never yanked back.
- **No periodic detail polling.** Opening a run loads all three parts once; a
  terminal `task.updated` triggers one reconciling reload, and retries are
  per-tab. The one-second clock only refreshes the elapsed label of a live run.
- **Attempt totals are not faked.** The wire carries `attempt` but not a
  configured retry total, so the header says `attempt n`, not `n of m`.

### Step 07 deviations / additions

- **Preview is rendered and selectable; Copy is raw.** The Catalog pane renders
  the TOML front matter and Markdown body through the shared Markdown paint path
  and keeps a **Copy** action for the exact raw source. Because the renderer is
  shared, preview prose is mouse-selectable and every fenced block gets the same
  **Copy code** button as the Output feed.
- **Form editing is append/backspace at the end.** The launch and one-shot
  sheets reuse the shell's typed-character routing (the same model as the
  palette and Inbox search); there is no cursor movement or marked-text IME
  handling yet. Multiline vars use a wrapped, fixed-height text area and Enter
  inserts a newline; Tab/Shift+Tab move between fields.
- **Required vars block the RPC, not the button.** Submit validates every field
  and renders errors inline; the request is only sent when the form is valid.
  Optional blank values are omitted from `input`, and declared types/choices
  are coerced with the same `TaskVar` logic as the TUI.
- **Declared agents are checked against the roster.** Before sending, the
  launch sheet rejects an agent that `agents.list` marks missing or unavailable
  and shows the reason inline. The same check guards the one-shot picker. RPC
  failures still land in the sheet, never in a toast that hides the form.
- **A launch is headless.** `tasks.start` sends `interactive: null` (the daemon
  default), consistent with the other automation clients; the desktop renders
  the run's structured events instead of embedding a terminal. The embedded TUI
  remains a TUI feature.
- **Catalog refresh is coalesced.** A burst of `catalog.updated` pushes collapses
  into one `catalog.list`; the selected definition's source is invalidated and
  re-read after the list lands.
- **The launch sheet is surface-local.** It is an overlay inside the Catalog
  region rather than a window-level modal; navigating away closes it, so it can
  never own the keyboard from a hidden surface.
- **One-shot success opens the task.** The returned task is folded into the
  snapshot, its live session is added to the roster immediately, and the detail
  page opens without waiting for the next `agents.list` poll.

### Step 08 deviations / additions

- **Roots come from the shared snapshot.** There is no `workflow.list` RPC, so
  the Workflows list groups the same `tasks.list` rows the Inbox uses
  by `root_or_self`, newest root first, and keeps only groups with more than one
  task instance. Single-instance roots stay in the Inbox history; the task detail
  hides **View workflow** and `open_workflow_for_task` refuses them. A root whose
  root task fell outside the 500-row window keeps working and is named after its
  first visible instance.
- **The runtime graph replaces the bucket list.** One node per
  `workflow.inspect` instance is placed by longest distance from a graph root,
  then by a preorder walk of the parent/subtree forest with creation-time order
  (`created_at`, then id) among siblings, so a status push never reshuffles the
  picture and children of an earlier parent stay above children of a later one.
  Edges come from `parent_id`; a missing, self-referential
  or cyclic parent is dropped and the node becomes a root, so layout is a forest
  and can never hang. Nodes show their live status as icon + label (never
  color-only), the root chip and a dashed `blocked` marker for a pending
  instance waiting on a `needs` predecessor. The graph scrolls both axes and
  keeps the selected node visible.
- **The graph shows the run, not the future pipeline.** A `needs` successor does
  not exist in `workflow.inspect` until its predecessor finishes and the daemon
  creates it (`start_dependents`), so future catalog nodes are deliberately
  absent.
- **Done means succeeded.** `done / total` and the progress bar count only
  `succeeded` instances. A failed or cancelled root therefore never shows a
  full bar even though every row is terminal; totals are never estimated.
- **Edges join through `tasks.list`.** `workflow.inspect` omits `parent_id`, so
  the parent edge is joined from the cached task rows. A fresh snapshot re-joins
  the open root locally instead of issuing another inspect RPC.
- **Edges point at the child.** Each lineage edge is a horizontal-tangent cubic
  that stops at a filled arrowhead whose tip touches the child card's left
  edge. A fan-out spreads its start points over the parent's right edge, and
  the canvas adds its paint bounds origin so the edges track the cards while
  the graph scrolls. The head is muted with the stroke, or accent when the
  child is selected; its geometry lives in a pure `edge_geometry` helper so it
  is unit-tested without a window.
- **Only failed instances retry from Workflows.** `r` and the detail panel's
  Retry call `workflow.retry` for a `failed` row; succeeded/cancelled rows stay
  retryable from the Inbox surface, which already has the broader terminal rule.
- **Cancel is root-scoped and counted.** `c` (or **Cancel root**) opens a
  confirmation naming the exact non-terminal count. The optimistic write marks
  every non-terminal row terminal; a rejected RPC restores the previous detail,
  and the response's cancelled ids reconcile with any newer push.
- **Live refresh is coalesced.** A `task.updated` for a task in the open root
  folds the row immediately, then marks the view dirty so overlapping pushes
  collapse into one follow-up `workflow.inspect`. The highlight follows the
  task id and survives status changes and any graph re-order.
- **Node detail opens in place.** Clicking a node or `↵` opens the shared
  `DetailView` on the Workflows route: wide windows gain the detail column only
  while a detail is open, narrow windows push the page. Output, events,
  permission/elicitation prompts and Retry are the same components as Inbox and
  Inbox; `Esc` closes the panel, switching roots closes it, and `⇧↵` remains the
  explicit jump to the Inbox route.
- **Direct starts explain themselves.** A run whose snapshot row has no
  `root_id` is its own root (`root_or_self`). When it has spawned or unblocked
  another task the workflow is listed and a banner explains that the run is its
  own root; a lone direct run is not a workflow. A snapshot with no multi-task
  roots shows the route's empty state, never a blank panel.
- **No embedded root graph renderer for the catalog.** The runtime instances are
  a drawn DAG; the catalog definition graph is not rendered in the Workflows
  surface. No Graphviz binary or DOT parser is embedded.

### Step 09 deviations / additions

- **Cron validation matches the daemon.** `schedules.upsert` is registered with
  a seconds-required parser (`dom_and_dow(true)`, UTC), so the client uses the
  daemon's own `favetto-cron` parser. A five-field expression is accepted as a
  convenience and normalized by inserting a zero-seconds field before the RPC,
  so a saved schedule always fires on the cadence the hint describes.
- **Density is a spacing scale, not a second layout.** Comfortable uses the
  documented 4/8/12/16/24 scale; Compact uses 3/6/9/12/18 everywhere the theme
  tokens are read. Fixed row/control heights stay as designed so targets never
  drop below the accessibility minimum (docs §2, Fitts's Law).
- **Theme, density, thinking, editor/document and terminal preferences live in
  `gpui.toml`.** The file carries optional `theme`, `density` and `thinking` keys
  beside `endpoint`/`token`, plus a `[terminal]` table with `font_family`,
  `font_size`, optional `shell` and `args` (also accepted as `shell_args`) and
  an `[editor]` table (also accepted as `[document]`) with the `font_family`
  and `font_size` shared by the file viewer and Changes diff. `System` follows
  the OS; Dark and Light override it. Changing an appearance, editor or terminal
  setting writes the whole settings file, so an edit never drops the connection
  override (and a token sourced from the shared file is never copied into it).
  `thinking` only sets the finished default: a streaming reasoning row stays
  expanded until it completes. Editor font changes invalidate the shaped-row
  cache and apply live to open document/diff views without restarting.
  Invalid stored editor or terminal values warn and fall back to the defaults
  on load; both renderers stay usable.
- **The daemon version is not reported.** `system.ping` carries `pong` and
  `cwd` only; there is no `system.version`/info method in the wire API. The
  About card therefore shows the client version, the daemon cwd and endpoint,
  and says the daemon version is not reported rather than inventing one.
- **A connection edit restarts the transport.** The runtime owns the SSE URL and
  RPC client for one `ClientConfig`, so saving a new endpoint (or using defaults)
  joins the old worker and starts a fresh one from `Connecting`. A validation or
  file-write failure returns before that point, leaving the old connection live.
- **A test uses a throwaway client.** "Test connection" builds a temporary
  `RpcClient` for the draft endpoint/token and pings it; a failure never flips
  the live status pill to Unauthorized/Disconnected.
- **The schedule sheet owns typed text.** While it is open the key context adds
  `Sheet Search`, so spaces in a cron expression and letters such as `r`/`n`
  reach the field instead of refresh/jump shortcuts. The enabled toggle uses
  `⌘E`/`Ctrl+E` (and a click) for the same reason.
- **The cron hint is conservative.** It recognizes scalar, step and wildcard
  time fields plus common day/weekday/month shapes; anything more complex still
  gets the computed next fire under `Custom schedule` rather than a wrong
  description.

### Step 10 deviations / additions

This step added no product features. It made the existing surfaces trustworthy
under keyboard-only use, failure, long lists and reduced-motion preferences.

#### Accessibility

- **Focus traversal is explicit.** The pinned GPUI build does not move focus on
  Tab by itself; the shell now binds `Tab`/`Shift+Tab` to `FocusNext`/`FocusPrev`
  and calls `window.focus_next()`/`focus_prev()` plus `cx.notify()` so the ring
  actually repaints. The palette, Catalog sheets, Schedules sheet and Settings
  keep their own, more specific Tab bindings (logical field focus), which take
  precedence by context depth.
- **Tab order is one scheme.** Top bar `1–2`, sidebar `10–15`, active surface
  `20–30`, detail column `50–67`, status bar `70–77`, overlays `100`. The old
  overlapping 20–35/40–54 range is gone, so Tab follows the visual order on wide
  windows and still follows it when the detail becomes a pushed page.
- **Every focusable control has a ring.** `components::with_focus` reserves a
  2 px border and paints it with the accent color on focus. The same helper now
  enforces the 32 px minimum target; primary actions use the 40 px token from
  `theme::Controls`. Compact density never shrinks either value.
- **Labels are visible, not icon-only.** Search-clear actions say **Clear**,
  the toast says **Dismiss**, and every error action says **Copy error**. The
  one deliberate exception is the status-bar terminal toggle: a solid icon with
  a **Toggle terminal** tooltip, a 32 px target and a non-color open-state
  underline. Status remains icon + label + color everywhere (`✓ succeeded`,
  `✕ failed`, `⚠ awaiting input`, `◐ running`), never color alone; the footer
  ping dot carries an accessible status tooltip instead of footer text. Declared
  choice lists and the theme/density chips mark the selected value with `✓`.
- **Focus returns to the shell** after a nav click, a `g` jump and a confirmed
  action, so Tab always starts from a predictable place. `Enter` on a focused
  button belongs to that button (the shell's list-open action checks the focused
  handle first).
- **Known framework limit.** `gpui 0.2.2` exposes no accessibility tree/AT-SPI
  API. The client therefore guarantees visible labels, focus order and keyboard
  operation, but a screen reader cannot consume widget roles or names from this
  build. This is recorded below as a limitation, not silently claimed as an
  ARIA implementation.

#### States audit

| Surface | Loading | Empty | Error / unauthorized |
|---|---|---|---|
| Inbox | static skeleton, previous rows stay | “No runs yet” vs “No matches” reset, with a calm “nothing needs you” line above the history | full error panel with **Copy error** + Retry; refresh failures keep rows and show a copyable banner; unauthorized names the token path |
| Task detail | per-tab skeleton | terminal vs running output, empty feed, no attempts | per-tab error state with **Copy error** + Retry; a failed refresh keeps the older feed and shows a banner |
| Catalog | skeleton | no definitions vs no search matches | full error panel / banner + preview error with **Copy error** + Retry |
| Workflows | root-list skeleton + inspect skeleton | no multi-task workflows vs root without instances | root-list error and inspect error with **Copy error** + Retry; a stale snapshot keeps the older roots |
| Schedules | skeleton | empty trigger state | table error panel / banner + **Copy error** + Retry; sheet and delete rejections stay attached and copyable |
| Settings | agent roster/session-history loading line | explicit no-agents / no-persisted-sessions copy | connection pill + token path, reconnect/copyable connection notice, roster error with Retry, copyable test/save errors; past-session load failures stay inline and retryable |

No view renders a bare network error or a blank panel: each failure has a title,
the daemon/transport message, a next action and a copy control. Network and
persisted data are never `unwrap`/`expect`ed (the only `expect` is the initial
window creation, which is not network data).

#### Reduced motion

The shell reads the OS setting through `motion::prefers_reduced_motion()`:
`FAVETTO_REDUCE_MOTION` first, then `GTK_ENABLE_ANIMATIONS`, then
`gtk-enable-animations` in the GTK 3/GTK 4 `settings.ini`. Motion is reserved
for three meanings: a running status glyph turns continuously (a canvas
half-disc at display refresh, ~520 ms per revolution), an armed Follow dot on a
live run pulses, and the connection retry ring / Settings "Testing…" spinner
turn while the client is actually retrying or testing. The 140 ms toast fade is
the only one-shot transition. Reduced motion renders every final state
immediately — including the static `◐` instead of the rotating disc — and
requests no frames; skeleton rows stay static, terminal glyphs never move, and
no message is conveyed by motion alone.

#### Performance

- `ClientState` memoizes the Needs you queue, the filtered run list and the
  de-duplicated history on a snapshot revision plus query/filter, and returns
  `Rc` handles. A render no longer re-groups or clones the 500-row snapshot.
- The Inbox history is a `uniform_list` (38 px rows); only the visible range is
  measured and painted, and keyboard selection reveals the row.
- The detail Output feed is GPUI's variable-height `list`, rebuilt only when the
  selected source (event feed or summary fallback) or its revision changes. A
  paused reader keeps their logical position; a following reader stays at the
  tail.
- The live feed is capped at `MAX_RETAINED_EVENTS = 2_000`; the oldest frames
  are trimmed first, so the newest permission/error frames survive.

#### Keyboard-only pass (X11, live daemon)

Run on the local daemon with the pointer used only to give the window focus:

1. `g i` (or legacy `g t`) → Inbox; `↑`/`↓`, `Home`/`End`, `PageUp`/`PageDown`
   move the highlight across Needs you and the history; `↵` opened a run; Tab
   reached the detail tabs and header actions.
2. `g c` → Catalog; `↓` changed the definition; `↵` opened the launch sheet;
   `Tab` moved through the declared vars; `←`/`→` toggled the `supervise` /
   `escalate` choice; `Esc` closed the sheet without sending anything. `h`
   collapsed the highlighted folder and the selection moved to the next visible
   definition.
3. `g w` → Workflows; `]` changed the root (progress and graph updated);
   `↑`/`↓` moved the node highlight and kept it in view; `↵` opened the node
   detail in place and `Esc` returned to the graph; `c` opened the root-cancel
   confirmation and `Esc` backed out.
4. `g s` → Schedules; `n` opened the sheet; `Tab` moved focus to the task
   picker; `↓` moved the selection through the catalog; `⌘E` toggles enabled;
   `Esc` closed the sheet without writing.
5. `⌘,` → Settings; `Tab` moved the logical focus through Endpoint, Token,
   Test, Defaults, Save, Reconnect, Theme and Density; `⌘T` ran the connection
   test and showed latency + daemon cwd; `⌘↵` is the save chord.
6. `?` opened the shortcut sheet; `Esc` closed it; `⌘K` opened the palette and
   `Esc` returned to the list.

The live daemon had no blocked agent prompt at the time, so the permission
banner was verified through the existing `pending_request` unit tests and its
focusable 40 px reply buttons. Cancel/retry confirmations were opened and
dismissed without applying an RPC to a real run; the optimistic apply/rollback
path remains covered by the step-05 live RPC check and its unit tests.

#### Laws of UX design-review walk

| # | Question | Finding | Fix in this step |
|---|---|---|---|
| 1 | What decision is the user making, and how many options compete? | Inbox has one primary action; Catalog separates launch from one-shot. Selected filter/chips were color-only. | Added `✓` markers to selected filters, choices, theme and density; kept one primary per surface. |
| 2 | What must the user remember? | The detail header, palette recents and catalog collapse were already persistent. | Memoized derivations and kept the selection/scroll position across live refreshes. |
| 3 | Are related things grouped and unrelated separated? | Three regions and cards were sound; error actions were scattered as text. | Copy + Retry now form one action cluster on every failure surface; spacing follows `theme.rs`. |
| 4 | Is the primary action the most distinct thing? | Launch/Save were 40 px, but the Catalog “Start with variables” and permission buttons were smaller and quieter. | Raised both to the 40 px primary token; danger remains the only danger-colored action. |
| 5 | What is seen in the first 400 ms and while waiting? | Optimistic actions and skeletons existed; motion was limited to a toast and a node pulse. | Kept static skeletons, added the running spinner / live-follow pulse / retry ring vocabulary, and preserved optimistic reconciliation. |
| 6 | Does the flow match conventions? | `g` jumps and arrows did, but Tab did nothing because GPUI has no built-in traversal. | Added explicit `FocusNext`/`FocusPrev`, visible rings and shell focus after navigation. |
| 7 | What happens at the peak and the end, especially after error? | The outcome block existed, but a failure could end in a bare string. | Every failure now ends with Copy error + Retry; the transport keeps the older feed. |
| 8 | What input might be rejected unnecessarily? | Endpoint forms and typed values were liberal; choice-only vars required typing an exact string. | `←`/`→` cycles declared choices; the schedule task picker uses `↑`/`↓`. |
| 9 | Which 20% carries 80% of the value? | Inbox → detail is the core loop; large snapshots were re-rendered. | Virtualized the task and event lists and cached the derivations. |
| 10 | Are we reducing complexity or moving it to the user? | SSE reconnect, resume cursors and rollback are absorbed by the client; Workflows exposes the raw complexity only as a laid-out graph, counts and progress. | Kept that model; added copyable diagnostics rather than more controls. |

#### Known limitations

- **No accessibility tree in this GPUI build.** Widget roles/names are not
  exposed to AT-SPI; the guarantees are visual labels, focus order, keyboard
  operation and target sizes.
- **Selection is per rendered region.** Output, source and errors are
  selectable, and copy buttons exist for whole messages, code blocks and error
  banners. A drag cannot span two separate Markdown blocks or an off-screen row
  in the virtualized feed; use the message/code copy controls for those cases.
- **Restored transcripts are previews.** Settings caps the replayed text at
  4,000 characters; the TUI Agent panel is the full interactive transcript.
  A session whose daemon stopped before recording an ACP id remains `loading`
  and cannot be restored.
- **No IME marked-text composition.** Typed characters are appended at the end;
  cursor movement inside a field is not implemented.
- **No embedded Graphviz.** The Workflows graph is drawn by the client from
  `workflow.inspect`; the catalog's raw DOT is not rendered.
- **No daemon version.** `system.ping` does not report one; Settings says so.
- **No container queries.** The responsive breakpoint reads the window width.
- **Scrollbars are drawn by the client.** The pinned `gpui 0.2.2` paints no
  scrollbar track or thumb (`scrollbar_width` only reserves layout space), so
  `components::vertical_scrollbar` overlays its own slim bar on the Catalog
  `SOURCE` pane, the detail Output feed/raw transcript and the Runs list. It is
  not a native widget: the bar is a fixed overlay that does not reflow the
  rendered text, it is hidden while the content fits, and a track click jumps
  the thumb to the pointer (the thumb centres under it rather than paging).
  Wheel and keyboard scrolling are unchanged; the thumb follows every source of
  scrolling and dragging pauses/resumes detail follow like a wheel-up.
- **The Workflows graph and root list are not virtualized.** They are derived
  from the same 500-row snapshot; the first 500 roots are still painted. The
  graph itself paints one card per instance (roots are tens, not thousands).
  The Inbox history and the detail Output feed, which are the long scroll
  surfaces, are virtualized.
- **Motion is limited to live state.** The toast fade, the running glyph
  spinner, the armed Follow dot, the connection retry ring and the Settings
  test spinner are the only animations. All call
  `motion::prefers_reduced_motion()` and preserve the final-state information;
  the spinner and pulse attach to the small glyph or dot, never the row (and so
  never its layout), and reduced motion renders the static icon immediately.
