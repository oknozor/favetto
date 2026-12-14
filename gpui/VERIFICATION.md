# GPUI desktop client — end-to-end verification

Date: 2026-11-20
Base commit: `9d95794` (step 10 polish)
Workspace: `/code/favetto/gpui`
Toolchain: `rustc 1.96.0` / `cargo 1.96.0`

This is the step-11 verification pass. No product features were added. The only
code change was a test-lint fix required for a clean `clippy --all-targets`
run.

## Automated checks

Every command was run from `gpui/`, in this order, against the final tree.

| Command | Result |
|---|---|
| `cargo fmt --check` | Pass |
| `cargo clippy --all-targets -- -D warnings` | Pass |
| `cargo test` | Pass — **136 passed**, 0 failed, 0 ignored |
| `cargo build` | Pass (debug) |

The first clippy run found one `clippy::cloned_ref_to_slice_refs` warning in a
test at `src/detail.rs:1212`. It was fixed by passing
`std::slice::from_ref(&session)` instead of cloning into a one-element slice,
then the complete list above was re-run from the start.

The test suite covers framing/transport, SSE parsing and reconnection rules,
URL/token config, Inbox/history/Catalog/detail/workflow/schedule models, status
derivation, action scoping, theme/density, and the no-window detail feed.

## Shared workspace integration (#651)

Date: 2026-12-14

The Files panel, Changes surface and terminal panel were verified together on
the shared workspace geometry. The added headless tests render the real
`RootView` (using `ClientState::test_instance` so no daemon runtime starts) and
cover:

- Files + Detail, Files + Terminal, Files + Agent Sessions, and Files + Changes
  + Terminal at wide (1920), normal (1280/1440) and minimum (900x600) windows.
- The Files dock/drawer thresholds, the terminal height floor (280 px default,
  120 px minimum, 160 px route floor), and the Detail, Catalog preview and
  conversation minimums.
- Focus return after closing Files, the terminal, palette, repository picker
  and other overlays, including closing a panel while another surface owns the
  keyboard.
- Key precedence for focused Files, Changes and terminal surfaces, typed-text
  suppression (including the Files filter), `!Terminal` exclusions and the
  terminal palette alias.
- All shortcut sheet sections and palette commands for the new surfaces.

The pure `workspace::tests` matrix covers the shared geometry combinations and
the generated remote API/schema stays unchanged (no wire change in this pass).

## Live smoke run

The client was built and run from `gpui/target/debug/favetto-gpui` against the
live daemon at `http://127.0.0.1:7878`, using the shared token at
`~/.local/share/favetto/token`. To avoid changing the user's desktop settings,
the app used temporary `XDG_CONFIG_HOME` directories; the real
`~/.config/favetto/gpui.toml` was not written. The display was X11
(`DISPLAY=:0`); `xdotool` was used only to send navigation keys and clicks, and
screenshots were captured for the checks below.

At the time of the run `repos.list` reported active repo `favetto`, while
`system.ping` reported the daemon process cwd as `/home/okno`.

### Read-only flows

| Check | Observed result |
|---|---|
| Connect | Status pill **● Connected**; status bar showed the endpoint and a green ping-status dot whose tooltip reported a 0 ms round trip and the daemon cwd. |
| Inbox load | Inbox showed **86 Needs you** rows (recent failures), with the sidebar badge matching. |
| List runs | `g i` (and legacy `g t`) opened the merged Inbox; the history loaded **500 runs**, with filter counts All 500 / Running 1 / Awaiting input 0 / Failed 99 / Succeeded 397 at capture time. |
| Open a task | `Enter` (and a row click) opened the highlighted `gpui/11-verify` run. The pinned header showed status `running`, `repo favetto`, `agent opencode`, `attempt 1` and elapsed time. |
| Switch tabs | Output → Runs both rendered. Output showed the merged live/durable feed (including tool-use rows, or its explicit "No structured output yet" state); Runs showed attempt 1 as running. |
| Catalog preview | `g c` (and the command palette) opened Catalog with **73 definitions** grouped by repo. The selected `repo:bookman/fx_pr_conflict` preview highlighted its TOML front matter, drew the `---` separator and rendered the Markdown body (headings, lists and fenced code); **Copy** still supplied the raw source. No launch sheet was submitted. |
| Settings | `Ctrl+,` opened Settings on the **Connection** section; the rail listed Connection, Daemon config, Agents, Appearance and About, and each section showed only its own card. **Test connection** (`Ctrl+T`) reported `✓ http://127.0.0.1:7878 answered in 1 ms · cwd /home/okno`. Agents listed claude/opencode/pi/vibe as available. |

This was the one safe action used: a draft `system.ping` from Settings. No
`tasks.start`, `tasks.start_oneshot`, `tasks.cancel`, `tasks.retry`,
`workflow.cancel`, `workflow.retry`, schedule or agent-reply RPC was sent. The
live task rows (including the currently running `gpui/11-verify` run) were only
selected and opened.

### Degradation checks

To avoid stopping the user's long-lived daemon for the outage test, the
stop/restart check used a disposable daemon on `127.0.0.1:7979` with its own
`--data-dir` and token. The wrong-token check used the live daemon.

| Check | Observed result |
|---|---|
| Wrong token | A temporary `gpui.toml` with `token = "definitely-wrong-token"` produced the pill **● Unauthorized**, the Inbox error panel naming the token file, **Copy error** + **Retry**, and the same Unauthorized label in the status bar. |
| Daemon stopped | After `SIGTERM` to the disposable daemon, within ~3 s the pill changed to **◌ Reconnecting (2)** and the status bar showed `Reconnecting (attempt 2, retry in 2s)`. The loaded list stayed visible. |
| Daemon restarted | Restarting the same daemon and data dir recovered automatically: within ~8 s the pill returned to **● Connected**, the status bar returned to the green ping-status dot, and the Inbox loaded again. No manual Reconnect was needed. |

Screenshots were kept only in `/tmp/favetto-gpui-verify/shots/` and were not
added to the repository.

## Manual checklist (repeatable)

1. Start the daemon and put its token in `~/.local/share/favetto/token`.
2. From `gpui/`: `cargo build`, then run `./target/debug/favetto-gpui`.
3. Confirm the connection pill is **● Connected**; the status bar shows the endpoint and a green ping-status dot with a latency/cwd tooltip, no event or cursor counter, a vertically centered **Reconnect**, a small separator and an icon-only terminal toggle with a **Toggle terminal** tooltip.
4. In Inbox: `↑`/`↓` moves the highlight across Needs you and the history;
   `Enter` or a row click opens the run.
5. On the same Inbox: `Home`/`End` and `PageUp`/`PageDown` jump; `[`/`]` cycle
   the filters; `/` focuses search; the **Needs you** lens isolates the queue;
   `Enter` opens the run. Do not press `c`/`r`.
6. In the open detail: switch Output/Runs; the header stays pinned and Follow
   stays on unless the viewport is scrolled away from the tail. On a terminal
   run, confirm the durable log renders as the same styled feed; a run with
   only a plain persisted output renders that blob as Markdown messages and
   tool cards, with no separate raw view.
7. On Catalog: `/` searches, `↑`/`↓` changes the definition, `h` collapses a
   folder, and the preview pane shows the selected TOML front matter and
   rendered Markdown body with its raw source still on **Copy**. Do not submit
   the launch sheet.
8. In Settings: use the rail (or `Ctrl+Tab` / `Ctrl+Shift+Tab`) to visit all five
   sections; confirm only the selected card renders, the scroll resets, and an
   unsaved endpoint/daemon edit survives leaving and returning. Test the current
   connection; edit an endpoint without saving to see the normalized preview;
   `Esc` leaves the fields.
9. Wrong token: replace `token` in `gpui.toml` with a bad value, relaunch, and
   confirm **Unauthorized** plus the token path.
10. Outage: stop the daemon and confirm **Reconnecting**; start it again and
    confirm **Connected** without pressing Reconnect.

## Known limitations

These are framework or current-scope limits, not regressions from this pass:

- **No accessibility tree/AT-SPI** in the pinned `gpui 0.2.2`. The client
  guarantees labels, focus order, keyboard operation and 32/40 px targets, but a
  screen reader cannot consume widget roles from this build
  (`src/components.rs`, `src/motion.rs`; README step 10).
- **Read-only selection spans one rendered document (a feed row or Markdown
  body), not the whole window; no IME marked-text composition.** Output, source
  and errors are mouse-selectable and copyable through explicit buttons; typed
  text is append/backspace only (`src/selectable_text.rs`, `src/selection.rs`,
  `src/views/settings.rs`).
- **No embedded Graphviz.** The runtime graph is drawn by the client's own
  layout from `workflow.inspect`; the catalog's raw DOT is not rendered
  (`src/views/workflows.rs`, `src/workflow.rs`).
- **No daemon version.** `system.ping` does not report one; Settings says so
  (`src/views/settings.rs`).
- **No container queries.** The responsive breakpoint reads the window width
  (`src/layout.rs`, `src/theme.rs`).
- **Workflows roots are not virtualized.** The Inbox history and the detail
  Output feed are;
  the runtime graph paints one node per inspected instance (`gpui/README.md`).
- **No live permission-banner pass in this smoke run.** The live daemon had no
  `awaiting_input` run at the time (Failed 99, Awaiting input 0). The banner and
  exact `request_id` correlation remain covered by the `detail` model tests and
  the step-10 keyboard pass (`src/detail.rs`, `src/views/detail.rs`).

## Follow-up work

The headless workspace integration suite above now covers the Files, Changes and
terminal geometry, focus-return and key-precedence checks; the manual passes
below remain useful for visual and live-daemon confirmation.

1. **Exercise a real permission reply when one exists.** The model path is
   tested, but a live `awaiting_input` session would confirm the banner, the
   disabled-in-flight state and the `agents.reply` round trip end to end
   (`src/state.rs::reply_to_pending`, `src/views/detail.rs::banner`).
2. **Revisit list virtualization for Workflows/Schedules** if those surfaces
   routinely exceed the 500-row snapshot; the same lazy-window approach used by
   the Inbox history and the detail Output feed applies (`src/views/inbox.rs`,
   `src/views/detail.rs`).
3. **Keep this check repeatable.** The commands and the disposable-daemon setup
   above assume a live local daemon; a future verification step could wrap the
   stop/restart portion in a script under `gpui/` without changing the client.
4. **Exercise the terminal panel against a real shell.** Press `Ctrl+backtick`
   (or `Ctrl+²` on AZERTY, or the status-bar terminal icon button)
   on every route and confirm the panel sits above the status bar, shrinks the
   route instead of covering it, and restores focus after a modal. Run the user's
   shell (`bash`/`zsh`/`fish`), check prompt/colors/cursor, run `vim`, `less`,
   `htop`, `fzf` and `cargo`, scroll the scrollback, resize the window and drag
   the top border within its clamp, and type `g i`, `r`, `?`, `Enter`, `Esc`,
   `Tab` and arrows to prove no app action fires. Create several tabs with
   `Ctrl+~` (or `Ctrl+³`), switch with `Ctrl+PageDown`/`Ctrl+PageUp`, close with `Ctrl+Shift+W`
   and confirm closing the last tab hides the panel. Exit a shell and use
   **Restart**; make the cwd unavailable and confirm the error/Retry state.
   Check a `repo: global` empty state and a daemon-only checkout path, then
   switch the active repo and verify existing tabs keep their cwd while a new
   tab uses the new checkout. Copy/paste with `Ctrl+Shift+C`/`Ctrl+Shift+V`, and
   confirm `Ctrl+C` still interrupts. Repeat in light/dark and reduced motion.
5. **Exercise the Agent session panel against real history.** Open **Agent**
   (`g a`) and verify the panel is docked and open on a wide window and appears
   as a drawer on a narrow one. Check that its divider drags within the clamp,
   that a live row attaches, an ended loadable row loads, a failed row explains
   its reason, and that the panel stays open with the previous feed and composer
   draft intact when switching away and back. Focus the title filter with `/`,
   type a case-insensitive fragment of a real live row's rendered title and
   confirm only matching Live/History rows remain, with the heading counts and
   empty groups following the filter; search for a title with no matches and
   use **Clear search** to restore the full list. Confirm the query survives an
   `r` history refresh while the panel is open, clears on close/reopen, and
   that `Esc` clears it before dismissing the narrow drawer. While filtered,
   open a visible row and verify the current session and conversation are
   unchanged; filtered-out rows must not be openable. Confirm `r` and a
   start/close/exit refresh history without hiding the old rows, and that
   `n`/`i`/`x` still work while the panel is visible but unfocused. A task
   launched from the panel must leave the selected feed unchanged
   (`src/session_menu.rs`, `src/agent.rs`, `src/state.rs`, `src/views/agent.rs`).
6. **Exercise the Files panel locally and against a remote daemon.** With an
   active repository, press `⇧⌘E`, the top-bar **Files** button and the palette
   command; the panel must open on the far left and survive route changes.
   Verify the tree lists gitignore-respecting files, directories sort first,
   `file2` precedes `file10`, and the root starts expanded while deeper
   directories start collapsed. Confirm rows show distinct 16 px themed icons
   for representative paths (`src/main.rs` Rust, `Cargo.toml` TOML,
   `Dockerfile` Docker, `README.md` Markdown, `assets/logo.png` image,
   `archive.tar.gz` archive, `unknown.xyz` generic), with distinct collapsed and
   expanded folder icons and named directory icons; confirm they render in both
   light and dark themes without changing the 32 px row height, indentation,
   truncation, selection, filter or keyboard behaviour. Exercise `↑`/`↓`,
   Home/End, PgUp/PgDn, `→`/`←`, `⌘→`/`⌘←`, Enter/Space and `c`; activating a
   file opens it in the read-only viewer and `c` copies its repo-relative path
   and shows the standard toast. Type a filter (`/`) that matches a nested path,
   confirm predecessors auto-expand and the match count updates, then clear it
   and confirm the prior expansion returns. Switch the top-bar repository and
   confirm the tree refreshes with no stale expansion; choose `repo: global`,
   open a registered repo with a missing checkout, and confirm the no-repo and
   unavailable states name the repo and offer the right action. Resize the
   divider and shrink the window below the breakpoint and beside an open Inbox
   detail, a Catalog preview and the Agent Sessions panel; the Files panel must
   become a drawer rather than squeeze those surfaces. A daemon error must
   expose **Retry** and **Copy error**
   (`src/files.rs`, `src/file_icons.rs`, `src/assets.rs`,
   `src/views/files.rs`, `src/state.rs`, `src/app.rs`).
