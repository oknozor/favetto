# Shared GPUI workspace foundation

Status: implemented and verified end to end (#646, #648, #650, #651).
Scope: the shared workspace geometry, repository checkout, file-reference,
read-only document, load-state and repo-read modules used by the Files panel
(#635), the Changes surface (#633) and the terminal panel (#637).
Non-goals: a full editor, a daemon-hosted terminal, a task-detail Changes tab,
or TUI parity for the new surfaces.

This note is the contract for the foundation slices. The three feature issues
implement against it; they do not reopen its decisions. Product code lands in
the child issues, not in the planning pull request that introduces this file.

---

## 1. Why one foundation

Three open issues add overlapping surfaces to the GPUI client:

- **#635** — a left-docked filesystem navigator for the active repository.
- **#633** — a repo-scoped, read-only diff review surface (`Changes`).
- **#637** — a bottom-docked local shell terminal.

If each lands independently it will refactor the same six boundaries:

1. **Shell geometry.** Every current clamp subtracts only `SIDEBAR_WIDTH`
   (`gpui/src/layout.rs:44-57`, `:113-127`, `:186-203`). A left dock and a
   bottom dock invalidate those calculations, and the Agent panel computes its
   own available width in `gpui/src/views/agent.rs`.
2. **Active repository checkout.** #635 lists it, #637 spawns a shell in it and
   #633 runs git against it. `active_repo_path()` currently gates on
   `RepoInfo.available`, which only means `<repo>/.favetto/tasks/` exists
   (`gpui/src/state.rs:3319-3324`, `crates/favetto/src/repos.rs:34-43`). That
   flag is catalog availability, not checkout availability.
3. **File identity and routing.** #635 activates paths, #633 shows paths and
   hunks, and terminal hyperlinks are a later goal. All three need one
   repo-qualified reference and one open/reveal contract.
4. **Text rendering.** #633 needs a monospace, line-numbered, horizontally
   scrollable, selectable document with per-line diff decorations. #635 may
   reuse it for a read-only preview. #637 must not: a terminal needs a real VTE
   grid.
5. **Async request state.** #635 and #633 both need request ids, stale-reply
   rejection, refresh without flicker, error/retry states and typed unavailable
   states.
6. **Shell hot spots.** `gpui/src/app.rs`, `layout.rs`, `resize.rs`,
   `actions.rs`, `palette.rs`, `state.rs`, `runtime.rs` and `transport.rs` will
   be edited by more than one issue.

A shared foundation first is cheaper than three competing refactors, and it
keeps the existing UI behavior unchanged until a feature panel is wired in.

---

## 2. Shell model

The shell keeps four fixed elements and gains three negotiable docks:

```text
┌ top bar ───────────────────────────────────────────────────────────┐
├ nav rail ┬ files dock ┬ working area ─────────────────┬ detail ────┤
│          │            │  route content / Changes      │  column    │
│          │            │                               │            │
│          │            ├ terminal dock ────────────────┴────────────┤
├──────────┴────────────┴─────────────────────────────────────────────┤
│ status bar                                                          │
└─────────────────────────────────────────────────────────────────────┘
```

- **Fixed:** top bar (`TOP_BAR_HEIGHT`), navigation rail (`SIDEBAR_WIDTH`),
  status bar (`STATUS_BAR_HEIGHT`).
- **Workspace:** everything right of the rail and between the top and status
  bars.
- **Bottom dock:** spans the full workspace width. It reduces the height
  available to the Files dock, the route content and the Detail column; it does
  **not** sit under the navigation rail.
- **Left dock:** the Files panel, inside the workspace, immediately right of the
  navigation rail and above the terminal dock.
- **Right dock:** the existing Detail column, inside the workspace and above the
  terminal dock.
- **Drawer:** a dock that cannot fit is painted as an overlay over the working
  area. It does not subtract from the content rectangle.

The bottom dock is resolved before the horizontal docks:

```text
workspace  = window - top bar - status bar - nav rail
vertical   = workspace - bottom dock (if docked)
content    = vertical - left dock (if docked) - right dock (if docked)
```

The navigation rail remains the outermost chrome on every route. The Files
panel never moves to the right or becomes a tab; the terminal never replaces a
route.

---

## 3. `WorkspaceGeometry`

`gpui/src/workspace.rs` is the single source for docked/drawer geometry. It
replaces every `viewport - SIDEBAR_WIDTH` shortcut; existing helpers in
`layout.rs` become thin wrappers or delegate to it.

```rust
pub struct WorkspaceGeometry {
    pub viewport: Size,
    pub left: Option<PanelSizing>,
    pub right: Option<PanelSizing>,
    pub bottom: Option<PanelSizing>,
}

pub enum DockSide {
    Left,
    Right,
    Bottom,
}

pub struct PanelSizing {
    pub size: f32,
    pub min: f32,
    pub max: f32,
    pub user_set: bool,
}

pub enum DockDecision {
    Docked(f32),
    Drawer(f32),
}

impl WorkspaceGeometry {
    pub fn new(viewport: Size) -> Self;
    pub fn with_left(self, panel: PanelSizing) -> Self;
    pub fn with_right(self, panel: PanelSizing) -> Self;
    pub fn with_bottom(self, panel: PanelSizing) -> Self;
    pub fn content_rect(&self) -> Rect;
    pub fn dock_or_drawer(&self, side: DockSide, desired: f32) -> DockDecision;
}
```

`PanelSizing` reuses the model already proven by `DetailWidth` and
`CatalogPreviewWidth`: a default that follows the viewport until the first drag,
then a pinned user choice clamped on every resize. A drag to the floor still
counts as user-set.

### Tokens

| Token | Value | Owner |
|---|---:|---|
| `FILES_PANEL_WIDTH` / `FILES_PANEL_MIN_WIDTH` | 280 / 240 | `theme.rs` |
| `TERMINAL_PANEL_HEIGHT` / `TERMINAL_PANEL_MIN_HEIGHT` | 280 / 120 | `theme.rs` |
| `WORKING_AREA_MIN_WIDTH` | 420 (currently `CONVERSATION_MIN_WIDTH`) | `theme.rs` |
| `WORKING_AREA_MIN_HEIGHT` | 160 | `theme.rs` |
| `DETAIL_MIN_WIDTH`, `CATALOG_PREVIEW_MIN_WIDTH` | 280 | existing tokens |
| `SESSION_PANEL_MIN_WIDTH` | 240 | existing token |
| `PANE_MIN_GAP` | 8 | existing token |

### Dock and drawer rules

- A left or right dock is docked only when the remaining working width is at
  least `WORKING_AREA_MIN_WIDTH` after its minimum and `PANE_MIN_GAP`.
- The Files dock must also leave room for an open/reserved Detail column. If
  both cannot fit, the Files dock becomes the drawer rather than forcing Detail
  below `DETAIL_MIN_WIDTH`.
- The Agent Sessions panel uses the width left after the Files dock. If the
  conversation would fall below `CONVERSATION_MIN_WIDTH`, Sessions becomes the
  drawer. Two docked left panels never overflow the window.
- The terminal is docked at its minimum when the remaining working height is at
  least `WORKING_AREA_MIN_HEIGHT`; otherwise it is not opened (a bottom drawer
  is not useful because it would cover the route).
- Below `NARROW_BREAKPOINT`, the Files dock and the Agent Sessions panel render
  as drawers. The terminal keeps the full workspace width and scrolls its tabs.
- `dock_or_drawer` never returns a negative or non-finite size.

### Resize

`gpui/src/resize.rs` keeps the horizontal pointer maths and gains one vertical
variant, so there is one drag implementation:

```rust
impl ResizeStart {
    pub fn new_top_docked(pointer_y: f32, height: f32) -> Self;
    pub fn requested_height_top_docked(&self, pointer_y: f32) -> f32;
}
```

The terminal grabs its top border; moving the pointer up grows the panel.
`ResizeDrag` and `ResizePreview` are reused unchanged. Every panel clamps on
window resize and when another panel opens or closes, so the geometry is
recomputed from the current viewport rather than from stale widths.

### Migration order

1. Add `workspace.rs` and tests without changing any call site.
2. Move Detail, Catalog preview and Agent Sessions onto `content_rect`.
3. Keep `layout.rs` tests green; update expected values only where the content
   rectangle genuinely differs (it must not at this stage).
4. Wire the first feature panel only after the refactor has landed.

---

## 4. Repository checkout

`gpui/src/repos.rs` is the pure repo model; it gains the checkout type rather
than a second `repo.rs` module.

```rust
pub struct RepoCheckout {
    pub name: String,
    pub path: PathBuf,
}

pub fn repo_checkout(repos: &[RepoInfo], active: Option<&str>) -> Option<RepoCheckout>;
```

Rules:

- Resolve the active name through the registry and require a non-empty `path`.
- **Ignore `RepoInfo.available`.** That flag only reports whether
  `.favetto/tasks/` exists; a browsable checkout without a task catalog must
  still work.
- Never fall back to the daemon cwd, the GPUI process cwd, a task worktree or
  `$HOME`.
- A path is daemon-host absolute. Files and Changes never read it on the
  client; they send the repo **name** and let the daemon resolve the path.
- The terminal is local-only, so it additionally requires
  `RepoCheckout.path.is_dir()` **on the client host** before spawning. A remote
  daemon path produces a typed "checkout is not local" state, not a fallback.
- Existing tabs keep their cwd when the active repo changes; only a new tab
  reads the new checkout.

**Agent compatibility.** `ClientState::active_repo_path()` and its
`RepoInfo.available` gate stay in place for the Agent panel in this program, so
the existing Agent behavior does not change silently. The new resolver is the
only source used by Files, Changes and the terminal. Migrating the Agent panel
is a separate, explicit change.

---

## 5. File references and routing

`gpui/src/file_ref.rs` defines one repo-qualified vocabulary:

```rust
pub struct RepoPath {
    pub repo: String,
    pub path: String,
}

pub struct FileRef {
    pub repo: String,
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

pub enum OpenFileRequest {
    RepoPath(RepoPath),
    FileRef(FileRef),
}

pub enum RevealFileRequest {
    RepoPath(RepoPath),
    FileRef(FileRef),
}
```

- A path is always repo-relative, `/`-separated and never absolute. The repo
  name is mandatory, so a reference cannot silently apply to another checkout.
- `OpenFile` is "activate this file in the default surface": the read-only
  file viewer (#671) handles it and opens the repo-qualified path. `RevealFile`
  is "show this file in the Files panel" and never opens a viewer.
- Routing order: an open document viewer handles `OpenFile`; otherwise the
  Files panel selects the path and confirms the repo-relative path. `RevealFile`
  always prefers the Files panel.
- Activating a file in the Files tree (Enter/Space, double-click or click
  activation) opens the same viewer; `c` / **Copy path** is the explicit
  copy-path action and directory activation is unchanged.
- Navigating to any route (sidebar, top-bar Settings, palette, `g`-jump or an
  internal state transition) closes the read-only viewer and invalidates its
  in-flight read, so the destination renders instead of the viewer and a late
  reply cannot reopen it. This includes re-selecting the active route.
- The terminal may emit a `FileRef` later without knowing which surface opens
  it; hyperlinks are out of scope for #637.
- The handler must not join the path to a client root or read the file. The
  daemon validates paths against a revision or a bounded read (`repos.read_file`)
  for the viewer.

The copy fallback remains only for callers with no viewer surface available;
the file viewer itself is strictly read-only and never mutates the checkout.

---

## 6. Read-only document view

`gpui/src/document.rs` is the pure model; `gpui/src/views/document.rs` is the
element. It is the shared text surface, not an editor and not a terminal.

```rust
pub struct Document {
    pub lines: Vec<DocumentLine>,
    pub truncated: bool,
}

pub struct DocumentLine {
    pub number: Option<u32>,
    pub text: String,
    pub decoration: LineDecoration,
    pub spans: Vec<SyntaxSpan>, // byte ranges into `text`, purely visual
}

pub enum LineDecoration {
    None,
    Context,
    Added,
    Removed,
    HunkHeader,
    Future(Diagnostic),
}

pub struct DocumentState {
    pub scroll_y: f32,
    pub scroll_x: f32,
    pub selection: Option<Selection>,
}
```

- Monospace text with a line-number gutter, horizontal scrolling, selection and
  copy.
- Lazy per-visible-row shaping, cached by row revision. Never shape the whole
  document on every update.
- Decorations carry a glyph **and** a color for added/removed/context/hunk
  lines, so status is never color-only.
- Calm empty, loading, error and truncated states.
- The model is editor-ready (lines and selection are separate), but this
  program adds no mutation, save, undo, cursor placement, LSP or editor.
- The read-only file viewer (#671) extends each row with cached `SyntaxSpan`
  byte ranges and shapes visible rows as theme-coloured runs. Tree-sitter
  parsing runs off the UI frame in the GPUI process once per repo/path/content
  revision; the cache is keyed by content hash and invalidated on reload,
  file-path change or repo switch. Selection and copy still use the exact raw
  source text; syntax styling never changes offsets, line numbers, horizontal
  scrolling or truncation. Unknown, binary and unparseable files stay plain
  monospace. Changes paints its side-by-side split diff (below) with the same
  monospace row surface.
- Changes builds its two-column diff layout in the pure `gpui/src/diff.rs`
  model (`SplitDiff`/`SplitDiffRow`, no GPUI types): context lines align on both
  sides, contiguous removed/added runs pair row-by-row with filler cells on the
  shorter side, hunk headers span the full width, and no-newline markers keep
  their own aligned row. The base/old column is painted on the left and the
  compare/new column on the right, each with its own line-number gutter and
  `+`/`-`/context decoration, while vertical and horizontal scrolling are shared
  across both columns. The unified `Document` and `file_patch` output remain
  intact for **Copy patch** and an optional **Unified** toggle.
- The viewer's own header and state surface expose explicit loading, empty,
  binary, invalid-UTF-8, truncated, error/Retry/Copy-error, unavailable,
  missing, permission-denied and stale states, plus **Copy path**, **Copy
  file** / **Copy selection**, **Reload** and **Close**. It has no editable
  buffer: paste and editing shortcuts are no-ops.
- The terminal does **not** use this view. It needs `alacritty_terminal`'s VTE
  grid, cursor, scrollback and ANSI palette.
- Reuse the existing selection/text-measurement primitives where they fit;
  avoid a third selectable-text implementation.

---

## 7. Load state

`gpui/src/load.rs` provides one request state for Files and Changes:

```rust
pub struct RequestId(u64);

pub enum Loadable<T> {
    Idle,
    Loading { request_id: RequestId, previous: Option<T> },
    Refreshing { request_id: RequestId, data: T },
    Ready(T),
    Error { request_id: RequestId, message: String, previous: Option<T> },
}
```

Rules:

- A request gets a monotonically increasing id. A reply is accepted only when
  its id is current; stale replies are dropped without touching the state.
- Refresh keeps the previous data visible (`Refreshing`) so the surface does
  not flicker.
- An error keeps the previous data and exposes Retry and Copy error.
- A repo switch, a revision change or a panel close invalidates the in-flight
  request.
- The terminal's PTY status is its own state machine (`Starting`, `Running`,
  `Exited`, `Failed`) and does not use `Loadable`.

Runtime loaders coalesce bursts through a trigger channel, matching the
existing `spawn_repo_loader` / `spawn_context_files` patterns. No polling.

---

## 8. Repo-scoped daemon reads

`crates/favetto/src/repo_read.rs` (or a small addition beside `repos.rs` and
`context.rs`) owns resolution, validation and bounded discovery for every
repo-scoped read.

```rust
pub struct RepoAvailability {
    pub available: bool,
    pub reason: Option<String>,
}

pub struct RepoRead {
    pub name: String,
    pub cwd: PathBuf,
    pub availability: RepoAvailability,
}
```

Rules:

- The client sends a registered repo **name** (or omits it for the daemon active
  repo). It never sends a path, cwd, command or ref.
- Resolve through `crate::repos::resolve`; unknown names and a missing active
  repo are typed `InvalidParams` errors.
- A missing directory, a non-directory path, a non-git directory or a bare
  repository is a typed `available: false` result with a reason, not an
  internal error.
- Do not gate on `RepoInfo.available`.
- File discovery reuses `context::discover_files` and `FILE_LIMIT = 20_000`:
  tracked plus untracked-not-ignored files, `.gitignore` respected,
  `.git`/`target`/`node_modules` skipped, symlinks not followed, `truncated`
  reported.
- Git-backed discovery and diff work run under `tokio::task::spawn_blocking`
  with a per-request timeout.
- Paths returned to the client are repo-relative and `/`-separated; absolute
  daemon paths are display-only and are never joined by the client.

The Files RPC, the bounded file-read RPC and the diff RPC add their payloads on
top of these helpers; this foundation slice adds no feature method.

### Bounded file reads (`repos.read_file`)

`crates/favetto/src/repo_read.rs` also owns `read_repo_file`, called by
`repos.read_file` on the blocking pool under a per-request timeout. The client
sends a registered repo name plus a repo-relative `/`-separated path; the daemon
never accepts an absolute/client filesystem path or a cwd.

- Resolve through `read_repo`: unknown names and a missing active repo are
  `InvalidParams`, while an unavailable checkout returns a typed `unavailable`
  status instead of an internal error.
- Validate every path component: reject empty, absolute, `.`, `..`, `.git`,
  backslash and NUL components; walk components with `symlink_metadata` so
  symlinks are never followed; reject directories and special files; confirm
  the resolved path stays inside the checkout and read only regular files.
- Bound reads by bytes (`FILE_READ_MAX_BYTES`) and lines
  (`FILE_READ_MAX_LINES`) and report `truncated: true` with the readable prefix
  instead of streaming an unbounded file. A byte-cap boundary that splits a
  UTF-8 character is trimmed to the valid prefix, not reported as invalid UTF-8.
- Classify binary (NUL byte), invalid UTF-8, missing, permission-denied,
  not-a-file, symlink and invalid-path results with the typed `RepoFileStatus`
  enum and display `reason`; content is empty for non-`ok` statuses.
- Reads open files read-only and never write to the checkout. Tests cover
  traversal, absolute/`.git` paths, symlinks, special files, missing paths,
  binary/NUL, invalid UTF-8, byte/line truncation, unavailable checkouts and
  the blocking-pool timeout.

---

## 9. Wire conventions

New repo-scoped methods live beside `REPOS_*` in
`crates/favetto-wire/src/rpc/mod.rs`:

1. Add the method constant.
2. Add the one-line description to `CLIENT_METHODS`.
3. Add the typed call to `rpc_calls!` in
   `crates/favetto-wire/src/rpc/messages.rs`.
4. Add the params/result types next to the existing repo types.
5. Add the server dispatch in `crates/favetto/src/server.rs` beside
   `repos.list` / `files.list`.
6. Add the GPUI typed call in `gpui/src/transport.rs`.
7. Regenerate `docs/reference/remote-api.md` and
   `docs/public/favetto-schema.json`; never edit them by hand.

The Files viewer adds `repos.read_file` (`ReposReadFileParams` /
`ReposReadFileResult`) beside `repos.files`; `repos.files` still returns paths
only, and all file contents flow through the bounded read method above.

Shared shapes:

- `RepoScope { repo: Option<String> }` — absent means the daemon active repo;
  the client always passes the name it is rendering so a repo switch mid-flight
  cannot return the wrong checkout.
- `RepoAvailability { available, reason }` — used by both Files and Changes.
- Paths are repo-relative; statuses are explicit enums; optional fields are
  `#[serde(default, skip_serializing_if = "Option::is_none")]`.

No new method accepts a client path. No method writes to a checkout.

---

## 10. Focus and key precedence

The key model stays in `gpui/src/actions.rs`; views never compare raw key
strings.

Precedence, most specific last:

1. `Root` and the active route (`Tasks`, `Agent`, `Catalog`, `Workflows`,
   `Schedules`, `Settings`, `Changes`).
2. Typed-text suppression: `Search`, `TextField`, `Multiline`.
3. Panel contexts attached to the focused element: `Files`, `FileViewer`,
   `Changes`, `Terminal`, `Sessions`.
4. Modals and sheets: `Palette`, `Shortcuts`, `RepoPicker`, `Confirm`,
   `Launch`, `Oneshot`, `Sheet`, `Elicitation`.

Rules:

- The global single-key bindings (`g i`, `g t`, `g a`, `g c`, `g w`, `g s`, `r`,
  `?`, `Enter`, `Esc`, arrows, Tab, PageUp/PageDown) gain an explicit
  `!Terminal` exclusion. A focused terminal owns shell input.
- The root plain-character path that inserts typed text into the active text
  target gains a `Terminal` guard; a test types `g i`, `r`, `?`, Enter and Esc
  into a shell and asserts that no app action fires.
- `Ctrl+K` and `Ctrl+P` reach the shell while it is focused. Add
  `Ctrl+Shift+P` (and `Cmd+Shift+P`) as a global palette alias so the palette
  stays one chord away.
- Modals always win. When a modal closes, focus returns to the surface that
  owned it before the modal opened, which may be the terminal.
- Panel toggles are unavailable while a modal overlay owns the keyboard,
  matching the existing `QuickLaunchTask` guards (`gpui/src/actions.rs:269-275`).
- Closing a Files/Changes/terminal panel returns focus to the route content or
  the top-bar control that opened it. Closing the read-only file viewer with
  **Close**/`Esc` returns focus to the Files tree when the panel is open,
  otherwise to the shell; route navigation closes it with focus on the
  destination shell. Closing the terminal or hiding the panel does not kill a
  shell.
- `Tab`/`Shift+Tab` are shell input in the terminal, not focus traversal.
  Leaving the terminal is by click, another shortcut or hiding the panel.

The shortcut sheet, palette and sidebar labels are updated in the same feature
PR that adds a surface, and the accessibility rules hold: visible focus rings,
no color-only state, every action keyboard-reachable.

---

## 11. Dependency graph and backlog

The tracking issue is #639. Every child is one issue and one pull request.

| Key | Issue | Slice | Depends on |
|---|---|---|---|
| P0 | #639 | This design note and the child backlog | — |
| F1 | #640 | Shared workspace geometry and resize primitives | none |
| F2 | #642 | Repo checkout, file references and load state | F1 |
| F3 | #643 | Read-only document view | F1 |
| F4 | #644 | Shared repo-scoped daemon read helpers | none (parallel, daemon only) |
| A1 | #646 | `repos.files`, tree model and Files panel (#635) | F1, F2, F4 |
| B1 | #647 | Repo-scoped git diff backend (#633) | F4 |
| B2 | #648 | `Changes` diff review surface (#633) | B1, F1, F2, F3 |
| C1 | #649 | Local terminal model and runtime (#637) | none (parallel) |
| C2 | #650 | Terminal bottom panel (#637) | C1, F1, F2 |
| I1 | #651 | Cross-surface integration and verification | A1, B2, C2 |

```text
P0 ──► F1 ──► F2 ──► A1 ──┐
        │      │           │
        └────► F3 ──► B2 ──┼──► I1
F4 ──► B1 ─────────► B2    │
F4 ─────────────────► A1    │
C1 ──► C2 ────────────────┘
F1 + F2 ──► C2
```

Land order for the foundation: **F1 → F2 → F3**, with **F4** in parallel
(daemon crate). **C1** may also run in parallel because it is a local model and
runtime. Feature tracks A, B and C may run in parallel once their listed
dependencies are closed.

Issue mapping:

- **#635** closes with A1 (#646).
- **#633** closes with B2 (#648), after B1 (#647).
- **#637** closes with C2 (#650), after C1 (#649).
- **#639** remains open as the checklist and closes with I1 (#651).

Triage excludes blocked issues through the `**Depends on:**` lines. The
foundation issues carry `triage`; none carries `favetto:planned` or
`favetto:in-progress`. The tracking issue carries `favetto:planned` so triage
does not select it again.

---

## 12. Conflict hotspots and merge rules

| Area | Owner first | Feature use |
|---|---|---|
| `gpui/src/app.rs` | F1/F2 | A1/B2/C2 rebase on the foundation; add only their panel and key context |
| `gpui/src/workspace.rs`, `layout.rs`, `resize.rs` | F1 | Feature PRs consume helpers; they do not add ad-hoc viewport arithmetic |
| `gpui/src/actions.rs`, `palette.rs` | F2 | Each feature adds its actions and panel-scoped contexts; `!Terminal` exclusions stay central |
| `gpui/src/state.rs`, `runtime.rs`, `transport.rs` | F2 | Features add typed calls beside existing patterns and use `Loadable` |
| `crates/favetto/src/repos.rs`, `context.rs`, `repo_read.rs`, `server.rs` | F4 | A1/B1 add handlers; validation stays shared |
| `crates/favetto-wire/src/rpc/mod.rs`, `messages.rs` | F4 | Each feature adds its methods and types; only shared types are foundational |

Rules:

- One child = one PR. Keep unrelated refactors out.
- Rebase-only integration on `origin/main`; no squash or merge commits.
- No feature PR starts before F1 and F2 have landed. F4 and C1 are the only
  slices that may start in parallel with the GPUI foundation.
- Do not merge the three features into one branch or one PR.
- Keep the existing UI behavior unchanged until a feature panel is wired in;
  existing tests stay green.

---

## 13. Testing strategy

- **Geometry:** pure unit tests for every clamp, dock/drawer decision, resize
  pin and combination (Files + Detail, Files + Agent Sessions, Detail +
  Terminal, all three, minimum window).
- **Repo/checkout/file refs/load state:** pure model tests, including
  `available: false` with a valid path, global view, unknown repo, stale reply
  and refresh-without-flicker.
- **Document view:** model tests plus `TestAppContext` for empty/loading/error,
  selection/copy, horizontal scroll, decorations and lazy shaping.
- **Daemon reads:** temp repositories and directories; active/named/unknown
  repos, missing paths, non-git/bare repos, ignore rules, cap/truncation and
  `spawn_blocking`.
- **Diff engine:** temp repos with branches, tags, remote-tracking refs and
  linked worktrees; dirty/detached/unborn/prunable worktrees; rename, mode,
  symlink, submodule, binary, non-UTF-8 and no-EOF-newline cases; read-only
  assertions.
- **Terminal:** model tests, a table-driven key encoder, `#[cfg(unix)]` PTY
  integration with `sh`, and close/quit reaping. Headless GPUI tests prove that
  shell input does not trigger app actions.
- **Integration:** Files + Detail, Files + Terminal, Files + Agent Sessions and
  all three surfaces at wide, narrow and 900×600; focus return and key
  precedence.

Gates:

- Root: `cargo fmt --all -- --check`,
  `cargo clippy --locked --workspace --all-targets -- -D warnings`,
  `cargo nextest run --locked --workspace`, `cargo deny check`, the `__doc`
  drift check and `docs_site`.
- GPUI: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
  `cargo test` in `gpui/`; `cargo deny` for the GPUI workspace when a
  dependency is added.
- Docs: regenerate the remote API and schema; update `docs/design/gpui-client.md`,
  `docs/guide/desktop-client.md`, `gpui/README.md` and `gpui/VERIFICATION.md`
  in the feature PRs that ship behavior.

---

## 14. Non-goals and decisions

- The document view is read-only. No editing, saving, undo, cursor placement,
  IME composition, LSP, diagnostics, folding, minimap, multiple editor tabs or
  full IDE. The file viewer adds whole-file Tree-sitter syntax highlighting
  (#671) but tree-sitter injections beyond basic highlighting and binary/image
  previews remain out of scope. Checkout changes reach Files, the viewer and
  Changes through the daemon's debounced, repo-scoped `repo.changed` push
  (#687); the client still never reads the filesystem itself.
- #635 remains a navigator: no preview, `@path` insertion, mutations, git
  status, diagnostics, drag-and-drop or multi-select.
- #637 remains a local client terminal: no daemon/remote terminal, no ACP
  terminal frames and no hyperlinks in this program.
- #633 remains review-only: no staging, revert, commit, branch creation or
  merge-base rewriting. Its read-only views refresh live on `repo.changed`.
- No TUI parity, GitHub/GitLab integration, new database tables, worktree
  snapshots, hidden refs, retention changes or executor changes.
- Panel open state and widths are session-scoped; nothing is persisted across
  launches in this program.
- The terminal is local to the GPUI process; a remote daemon checkout produces
  an honest local-path error, not a silent `$HOME` fallback.
- The Agent panel keeps its existing `active_repo_path()` semantics until a
  separate, explicit change; the new resolver is used by Files, Changes and the
  terminal.
- GPUI 0.2.2 has no container-query primitive and no terminal widget. Geometry
  reads the viewport behind one named function; the terminal uses
  `alacritty_terminal` (Apache-2.0), not Zed's GPL terminal crates.
