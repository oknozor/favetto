# GPUI desktop client — UX plan and implementation chain

Status: proposed (implemented through the `gpui/*` task chain)
Scope: a **native desktop client** for a running favetto daemon.
Non-goals: replacing the TUI, embedding an editor, or re-implementing the
agent runtime.

GPUI is a GPU-accelerated Rust UI framework (the one behind Zed). This client is
a second presentation layer over the existing daemon API: the MessagePack RPC
for commands and the authenticated SSE stream for pushes.

---

## 1. Product shape

The daemon already defines the vocabulary. The GPUI client mirrors it rather
than inventing a new one, so users can move between the TUI and the desktop app
without relearning the product.

```
┌────────────────────────────────────────────────────────────────────────────┐
│  favetto      repo: favetto     ⇧⌘E Files     ● connected     ⌘K  ⚙        │
├──────────┬───────────┬─────────────────────────────────┬───────────────────┤
│ Inbox  ! │ FILES     │  Needs you (2)                  │  Task detail      │
│ Agent    │ favetto   │  ┌───────────────────────────┐  │  name / status    │
│ Catalog  │  ▾ src    │  │ opencode · repo:favetto   │  │  agent  attempt   │
│ Workflows│    main.rs│  │ awaiting permission  ▶    │  │  ── tabs ──       │
│ Schedules│    state.rs│  └───────────────────────────┘  │  Output           │
│ Settings │  README   │  Run history (search + filters) │  Runs             │
│          │           │  …                              │  [Cancel] [Delete]│
└──────────┴───────────┴─────────────────────────────────┴───────────────────┘
```

- **Navigation order** (Inbox → Changes → Agent → Catalog → Workflows →
  Schedules → Settings) follows the **Serial Position Effect**: the working
  surfaces users need most (what needs me now and what ran, what did I change,
  what am I talking to) come first; configuration is last.
- **Four regions** — navigation, the Files navigator, the working list and the
  detail column — use the **Law of Common Region** and **Law of Proximity** to
  keep related controls inside one visual boundary. The Files panel is a global
  left dock: it survives route changes, never moves right and never becomes a
  tab. The detail column always belongs to the Inbox run list; Workflows gains
  it only while a graph node's detail is open, and Agent, Catalog, Schedules and
  Settings use the full width. On narrow windows the detail becomes a pushed
  page and the Files panel becomes an overlay drawer (GPUI `container_query`);
  on wide windows the detail/list boundary is a resizable divider, and the
  Catalog's source pane has the same left-edge divider. Both are session-scoped:
  a pane can grow until its divider stops an 8 px grab gap short of the
  navigation rail, and the list beside it collapses to that gap.
- **One geometry owner** (`gpui/src/workspace.rs`): every dock and drawer
  negotiates through the same content rectangle. A dock narrows the working
  area; a drawer floats over it. Files docks at 280 px (240 px minimum) only
  while the working area, the Detail column, the Catalog preview and the Agent
  conversation keep their minimums; otherwise it becomes a drawer. Two left
  panels never overflow the window. The terminal docks in the workspace below
  the route at 280 px (120 px minimum) and leaves at least 160 px of route
  height; below the narrow breakpoint it keeps the workspace width and scrolls
  its tabs. Closing a panel or modal returns focus to the surface that owned
  the keyboard before it opened.
- **One primary action per view** (**Hick's Law**, **Choice Overload**). Inbox
  rows: *open*. Task detail: *answer permission* when blocked, otherwise
  *cancel* while live and *retry/delete* once terminal. Everything else lives
  behind the command palette or a menu.
- **Delete is terminal-only and confirmed.** A finished run's detail header
  exposes a danger-styled **Delete run** action, separated from the
  non-destructive controls. Live, pending and awaiting-input runs never show it
  (the daemon rejects them too), and confirming permanently removes the row, its
  attempts and its dependency edges after an explicit, named warning.
- **Keyboard first** (**Fitts's Law**): every list is operable with ↑/↓/Enter;
  `⌘K` (Ctrl+K) opens a searchable command palette; `⌘P` (Ctrl+P) opens a
  quick-launch picker scoped to the active repo plus the global tasks, reusing
  the Catalog's fuzzy search and launch sheet; `g`-prefixed jumps
  (`g i`, `g a`, `g c`, `g w`, `g s`) mirror the TUI's muscle memory
  (**Jakob's Law**). The old `g t` still lands on Inbox as a migration alias.

### Surfaces

| Surface | Job | Primary action |
|---|---|---|
| **Inbox** | "What needs me now, and every run" — urgency queue plus searchable history | Open detail; cancel/retry |
| **Files** | A left-docked navigator for the active checkout's discoverable files, with a read-only Tree-sitter viewer | Browse; open a file read-only; copy a repo-relative path |
| **Changes** | A read-only, repo-scoped diff review surface over refs and worktrees with a side-by-side (or unified) diff | Compare targets; review diff; copy path/patch |
| **Terminal** | A bottom-docked local shell with per-tab PTY/VTE state | Run commands in the active checkout |
| **Agent** | A free-standing ACP conversation | Start, steer, interrupt, close |
| **Task detail** | Understand and steer one run | Answer permission, cancel, retry, delete |
| **Catalog** | Find and launch a definition | Start with variables |
| **Workflows** | One root's DAG and progress | Inspect; cancel root / retry node |
| **Schedules** | Recurring triggers | Create/edit/delete |
| **Settings** | Connection, daemon config, agents, appearance, about | Test connection; edit/save the daemon config form |

The task detail and the Agent surface share one conversation implementation
(`gpui/src/conversation.rs` for the model and `gpui/src/views/conversation.rs`
for the feed, plan, composer, permission/elicitation banners, auth banner and
session-option strip). `TaskDetail` adds only the task row, attempts, tabs and
task-scoped restore; the standalone Agent state adds only the start form, the
frozen main-checkout cwd and the session lifecycle. The Agent route starts a
session with `agents.start` and **no** `task_id`, using the active repo's
`RepoInfo.path` as `cwd`; it never uses the daemon cwd or a task worktree.

ACP auth actions are gated by `gpui/src/agent_auth.rs` to mirror the daemon:
sign-in is offered only for `required`/`failed` sessions and sign-out only for a
`not_required` session whose agent advertises logout. The Settings Agents card
reports auth status read-only and never emits per-session actions.

Settings is one surface split into five sub-sections (Connection, Daemon config,
Agents, Appearance, About). Wide windows use a vertical section rail left of the
content; below the narrow breakpoint the rail becomes a wrapping row of tabs
under the header. Exactly one card renders in the shared scroll area, the
selected section persists for the session, and switching resets the scroll to
the top and moves focus to the section's first visible control. The connection
and daemon drafts live outside the view, so edits, dirty/invalid state and test
results survive every switch. Nav items carry glyph + word status (connection,
daemon draft, agent count) rather than colour alone, and `Ctrl+Tab` /
`Ctrl+Shift+Tab` step through the sections without stealing typing, `Tab`,
`⌘↵` or `Ctrl+T`.

---

## 2. Law-backed design decisions

Each row names the element, the change, and the expected effect.

| Law | Decision | Tradeoff |
|---|---|---|
| **Jakob's Law** | Same IA, terminology and status badges as the TUI (`awaiting input`, `repo:<name>/<task>`, `attempt`). | Less freedom for novel layouts; no learning cost. |
| **Hick's Law** | One primary button per screen; secondary actions in a `⋯` menu or the palette. | Advanced actions are one step deeper. |
| **Choice Overload** | Catalog groups by repo and filters by text; the launch form only shows declared `[[vars]]`. | Users can't launch with ad-hoc JSON (intentional). |
| **Fitts's Law** | Rows ≥ 32 px high, primary buttons ≥ 40 px, destructive actions separated by ≥ 8 px; keyboard equivalents for every command. | Slightly airier lists. |
| **Doherty Threshold** | Every RPC gets an immediate local state change (optimistic cancel/retry) and a spinner within 100 ms; the connection banner appears after a single failed heartbeat. | Optimistic state must be reconciled on error. |
| **Peak-End Rule** | Task detail ends with a clear outcome block (succeeded/failed/cancelled + duration + usage); errors carry a copyable message and a retry action. | More vertical space in the detail pane. |
| **Law of Common Region** | Sidebar, Files, working list and detail are bounded surfaces with 1 px separators and consistent 12/16 px insets. | Less "edge-to-edge" density. |
| **Law of Proximity** | Status, agent and repo form one metadata cluster; actions are separated by a spacer. | Requires consistent spacing tokens. |
| **Miller's Law / Chunking** | Inbox pins a short "Needs you" queue above the full run history, with a lens to isolate it; task detail uses two tabs (Output, Runs) because the live feed and the durable run log are the same view; settings split into Connection / Daemon config / Agents / Appearance / About. | Some content is one click away. |
| **Von Restorff** | Awaiting-input rows use an accent stripe + icon; destructive buttons are the only danger-colored control on screen. | Accent must remain accessible in both themes. |
| **Goal-Gradient** | Workflows show `done / total` and a progress bar; the task header shows `attempt n of m` when retries are configured. | Progress must not be faked when totals are unknown. |
| **Working Memory** | The detail header stays pinned with name, status, agent, repo and elapsed time; the Files tree keeps its expansion, selection and filter for the session; the palette remembers the last query per session. | Slightly taller header. |
| **Jakob's Law / Common Region (Files)** | The Files panel follows Zed's Project Panel: directories first with natural order, 32 px rows, `→`/`←` expand/collapse, `/` filters, and a persistent 1 px divider with an 8 px grab handle. | A familiar tree costs a little vertical chrome. |
| **Postel's Law** | Connection settings accept `host:port`, `http(s)://…`, or a full `/rpc` URL; tokens are trimmed; errors say what to fix. | More normalization code. |
| **Tesler's Law** | The client absorbs SSE reconnection, event ordering and resume cursors; the user only sees "reconnecting…" and a retry count. | Hidden complexity; must be tested. |
| **Aesthetic-Usability** | A small, consistent token set (spacing, radii, type scale, two themes) applied everywhere. | Visual polish must not substitute for state coverage. |

Accessibility is a constraint, not a tradeoff: focus rings are always visible,
status is never color-only (icon + label), all interactive elements are
keyboard-reachable, and motion respects the OS "reduce motion" setting.

**Motion policy.** Animate only progress, live-follow and retry states: the
running status glyph turns continuously (a canvas half-disc at ~520 ms per
revolution), the armed Follow dot on a live run, the connection retry ring and
the Settings connection test. Everything else changes immediately —
terminal glyphs, skeletons, progress bars, focus rings, selected rows and
workflow edges stay still. Reduced motion always wins: every animation returns
its static state, and the icon, label and color keep carrying the meaning. A
repeating animation never receives a zero duration (the pinned GPUI build
divides by it); the helper early-returns instead.

---

## 3. Visual system

- **Tokens** in one module: spacing 4/8/12/16/24, radii 4/8/12, type scale
  11/13/15/20/28, two themes (dark/light) flipped by the OS appearance.
- **Semantic colors**: `bg`, `surface`, `border`, `text`, `muted`, `accent`
  (running/open), `warning` (awaiting input), `danger` (failed), `success`.
- **Rendered text**: agent prose and Catalog task prompts share one Markdown
  paint path. The Catalog splits the TOML front matter at the first `---` line,
  highlights it with the `syntax` palette, then renders the Markdown body;
  **Copy** always returns the exact raw source.
- **Status model**: icon + label + color, never color alone. `pending`,
  `running`, `awaiting input`, `succeeded`, `failed`, `cancelled`.
- **Motion vocabulary**: two primitives in `components.rs` — a continuously
  rotating half-disc (`◐` at rest, ~520 ms per turn) for `Running`, and a 1.2 s
  opacity pulse for live/attention states. The spinner is painted on a canvas
  at display refresh rather than stepping through text frames, while reduced
  motion falls back to the static `◐`. Both keep a fixed-width slot so labels
  do not jitter, both call `motion::prefers_reduced_motion()`, and both take a
  stable per-task/tool element id so a re-render keeps the phase while
  virtualized rows never inherit another row's animation.
- **Separators and header bands**: one convention lives in
  `theme.rs` + `components.rs`. Structural horizontal rules are 1 px
  full-bleed `theme.colors.border`; primary headers (route headers, docked
  panel headers, detail headers/tabs) use the shared 56 px `header_band` /
  `panel_header_band` height, secondary control/filter rows use the 44 px
  `subheader_band` / `panel_subheader_band` height, and footers use the shared
  `overlay_footer` / `panel_footer_band` padding rhythm. Side-by-side columns
  therefore meet at the same rule baseline in comfortable and compact density.
  Overlay pickers put the 1 px divider on `overlay_search_header`, never on the
  input's own focus border; a focused input draws its accent ring inset.
  Markdown rules and table/code borders use the secondary `content_rule`
  token (`CONTENT_RULE_OPACITY`) rather than hard-coded opacity.
- **Density**: comfortable by default (32 px rows), compact at < 900 px height.

---

## 4. Architecture

`gpui/` is a **standalone cargo workspace**, excluded from the root workspace
so the daemon's native `clippy`/`nextest` gates stay fast.

```
gpui/
  Cargo.toml            # [workspace] + crate deps (gpui, favetto-wire, reqwest…)
  src/main.rs           # Application::new().run(open window)
  src/app.rs            # root view, routing, command palette, global state
  src/transport.rs      # MessagePack RPC over POST /rpc
  src/sse.rs            # incremental SSE parser + reconnect/backoff
  src/runtime.rs        # tokio thread ⇄ GPUI channel bridge
  src/state.rs          # ClientState entity: tasks, sessions, catalog, files, events
  src/theme.rs          # tokens + light/dark
  src/workspace.rs      # one dock/drawer geometry owner
  src/repos.rs          # repo registry + checkout resolver
  src/file_ref.rs       # repo-qualified OpenFile/RevealFile vocabulary
  src/files.rs          # pure Files tree: sorting, filter, expansion, selection
  src/file_view.rs      # pure file viewer state: stale replies, states, syntax cache
  src/syntax.rs         # language detection + Tree-sitter spans for the viewer
  src/load.rs           # Loadable<T> with stale-reply protection
  src/views/{inbox,task_detail,catalog,workflows,schedules,settings,files,file_viewer,document,diff}.rs
  src/components/{…}    # rows, badges, buttons, banners, empty states, shared tree glyphs
```

- **Transport**: reuse the `favetto-wire` types. `POST /rpc` carries one
  MessagePack `Frame::Request`; the response is one `Frame::Response`. `GET
  /events` is SSE with `Last-Event-ID` resume (the same protocol the TUI
  uses).
- **Concurrency**: a dedicated `tokio` runtime on a background thread owns
  `reqwest`. The UI talks to it through `async-channel`; a GPUI background task
  drains updates and calls `cx.notify()` on the foreground.
- **State**: one `ClientState` entity holds the connection, the task list, the
  session map, the catalog and the feed cursors. Views are entities that read
  it; no global mutable statics.
- **Auth**: token from `~/.local/share/favetto/token` by default, overridable in
  Settings (persisted in `~/.config/favetto/gpui.toml`).
- **Tests**: pure units for framing, SSE parsing, URL normalization and status
  derivation; GPUI `TestAppContext` for the palette and list navigation.

---

## 5. Delivery chain

Each step is one favetto catalog task under `.favetto/tasks/gpui/`, chained with
`needs = "<previous>:succeeded"`, `worktree = false` (changes accumulate in the
same checkout) and `permission = "allow"` (unattended edits). Firing
`gpui/01-scaffold` starts the whole chain.

| Task | Deliverable | Definition of done |
|---|---|---|
| `01-scaffold` | Standalone workspace, window, tokens, empty shell, README | `cargo check` in `gpui/`; root workspace unchanged |
| `02-transport` | RPC + SSE + config/token + connection state | unit tests for framing/SSE; connects to a live daemon |
| `03-shell` | Sidebar, status bar, palette skeleton, shortcuts | every route reachable by keyboard |
| `04-inbox` | Grouped inbox, live updates, open task | blocked runs appear within one SSE tick |
| `05-tasks` | List, search, filters, cancel/retry | optimistic actions reconcile on error |
| `06-task-detail` | Header, tabs, event feed, permission replies | a blocked run can be answered without leaving the app |
| `07-catalog` | Browse/search/preview, vars form, launch | launching a catalog task succeeds end to end |
| `08-workflows` | Roots + runtime DAG, progress, node detail, bulk actions | root cancel, node retry and in-place node detail work |
| `09-schedules-settings` | Schedules CRUD + settings | connection test + agent list work |
| `10-polish` | A11y, empty/error/loading, reduced motion, performance | keyboard-only pass; no known UX gaps |
| `11-verify` | Full checks, live smoke run, verification note | `cargo fmt/clippy/test` clean; documented results |

### Cross-cutting constraints for every step

1. Use the daemon API only; never read SQLite or the filesystem for product
   data (the token/config files are the exception). The Files panel follows
   this: `repos.files` resolves a registered repository name on the daemon and
   returns repo-relative paths; the client never joins the display-only `cwd`
   or reads the checkout itself. Opening a file (`OpenFile` or Files activation)
   reads it through the repo-scoped, bounded read-only `repos.read_file` RPC and
   paints it in the read-only Tree-sitter viewer; `c` / **Copy path** remains
   the explicit copy-path shortcut. Tree-sitter parsing runs in the GPUI process
   off the UI frame and is cached by repo/path/content hash.
2. Keep the existing TUI and daemon crates untouched except for the documented
   `gpui/` additions and the root `exclude` list.
3. Run `cargo fmt --check`, `cargo clippy -- -D warnings` and `cargo test` in
   `gpui/` before declaring a step done.
4. Record any deviation from this plan in `gpui/README.md`.

---

## 6. Risks

- **GPUI churn**: pin the `gpui` version and isolate framework-specific code in
  `src/views`; upgrading is a contained change.
- **First build cost**: GPUI compiles a large dependency graph once; CI should
  cache the `gpui/` target directory.
- **SSE ordering**: the resume cursor must never move backwards; test with
  duplicated and out-of-order events.
- **Permission semantics**: permission requests are session-scoped; the detail
  view must correlate `request_id` exactly and never guess.
- **Scope**: this is a desktop client, not an agent terminal emulator. Agent
  sessions are rendered as structured events, not ANSI frames. The client does
  include a local user shell terminal (PTY + VTE) in the bottom dock; it is
  independent of the ACP surfaces, and a daemon-hosted terminal remains a
  separate, authenticated feature.
