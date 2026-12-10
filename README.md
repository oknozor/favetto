# favetto

A long-running, LLM-driven agent orchestrator with a **remote-TUI-first** design.
Two clients are supported: the terminal UI (`crates/favetto-tui`) and the native
GPUI desktop app (`gpui/`).
It schedules and runs declarative tasks by delegating to external coding agents
over the **Agent Client Protocol (ACP)** — the orchestrator never implements its
own agent loop, and there are no per-vendor adapters.

```
┌───────────────────────────────────────────────────────────────┐
│         TUI (ratatui) · GPUI desktop client                   │
│   local attach  ─► unix:///tmp/favetto.sock                   │
│   remote attach ─► ws://host:7878/rpc?token=…                 │
│   (same MessagePack wire protocol over both)                  │
└───────────────────────────────────────────────────────────────┘
                             │
┌───────────────────────────────────────────────────────────────┐
│                  Favetto Daemon                               │
│   Scheduler ─► Task Queue ─► ACP Sessions ─► ACP agent servers │
│   Event Bus · Notification Bus                                │
│   Persistence (SQLite/sqlx) · Remote API (axum)               │
└───────────────────────────────────────────────────────────────┘
```

> **Documentation:** <https://oknozor.github.io/favetto/> — the full manual:
> a task-oriented guide and a complete CLI/config/task/event/API reference.

## Screenshots

The native GPUI desktop client (`gpui/`), connected to a live daemon:

| | | |
|---|---|---|
| ![Inbox — what needs you now](docs/public/screenshots/gpui-inbox.png) | ![Tasks — every run](docs/public/screenshots/gpui-tasks.png) | ![Agent — free-standing ACP session](docs/public/screenshots/gpui-agent.png) |
| **Inbox** `g i` | **Tasks** `g t` | **Agent** `g a` |
| ![Catalog — task definitions](docs/public/screenshots/gpui-catalog.png) | ![Workflows — DAG and progress](docs/public/screenshots/gpui-workflows.png) | ![Schedules — recurring triggers](docs/public/screenshots/gpui-schedules.png) |
| **Catalog** `g c` | **Workflows** `g w` | **Schedules** `g s` |
| ![Command palette](docs/public/screenshots/gpui-palette.png) | ![Keyboard shortcuts](docs/public/screenshots/gpui-shortcuts.png) | ![Settings — connection and agents](docs/public/screenshots/gpui-settings.png) |
| **Command palette** `ctrl-k` | **Shortcuts** `?` | **Settings** `ctrl-,` |

## Install

```bash
git clone https://github.com/oknozor/favetto
cd favetto
cargo build --release
cargo install --path crates/favetto --bin favetto
```

You also need an agent CLI (for example opencode) on your `PATH`. See the
[installation guide](https://oknozor.github.io/favetto/guide/installation).

To run the daemon as a systemd user service, `./scripts/install.sh` installs the
binary, seeds `~/.config/favetto/config.toml`, and enables the unit (see
[installation](https://oknozor.github.io/favetto/guide/installation#run-as-a-systemd-user-service)).

## Quickstart

```bash
# terminal 1 — the daemon
./target/debug/favetto daemon

# terminal 2 — the TUI (local attach over the unix socket)
./target/debug/favetto tui

# or attach remotely over WebSocket (token auto-created in ~/.local/share/favetto/token)
./target/debug/favetto tui --remote ws://127.0.0.1:7878/rpc \
    --token-file ~/.local/share/favetto/token
```

Write a task in `~/.config/favetto/tasks/hello.md` (a TOML header, then a Markdown prompt):

```md
agent = "opencode"
---
Create a file named hello.txt containing the single line `hello from favetto`.
```

Then start it from the **Catalog** tab. The
[first-task walkthrough](https://oknozor.github.io/favetto/guide/first-task)
covers this end to end.

A task file is a TOML header followed by the prompt. Check one without starting a
daemon:

```sh
favetto validate ~/.config/favetto/tasks/hello.md
```

## Documentation

The published site is the manual:

| Page | Covers |
|------|--------|
| [Guide](https://oknozor.github.io/favetto/guide/installation) | Install, first task, catalog, variables, agents, schedules, worktrees, signing, remote access, TUI. |
| [CLI reference](https://oknozor.github.io/favetto/reference/cli) | Every subcommand and flag, generated from clap. |
| [Configuration reference](https://oknozor.github.io/favetto/reference/config) | Every config section and field, generated from the Rust types. |
| [Task file format](https://oknozor.github.io/favetto/reference/tasks) | Header keys, `[[vars]]`, and prompt templates. |
| [Agent skill](https://oknozor.github.io/favetto/guide/agent-skill) | The bundled skill for authoring tasks with an agent. |
| [Event kinds](https://oknozor.github.io/favetto/reference/events) | Every event on the bus, generated from the enum. |
| [Remote API](https://oknozor.github.io/favetto/reference/remote-api) | Methods, pushes, and error codes, generated from the RPC constants. |
| [Architecture](https://oknozor.github.io/favetto/reference/architecture) | Design and milestones. |
| [GPUI desktop client](https://oknozor.github.io/favetto/guide/desktop-client) | Building, running, and pointing the native desktop client at a daemon. |

The [annotated `config.example.toml`](config.example.toml) is the canonical
starting configuration.

## Workspace layout

```
crates/
  favetto-wire/          platform-free shared wire + domain types (serde/MessagePack)
  favetto-core/          config/tasks/workflow; re-exports favetto-wire (no HTTP/DB/LLM)
  favetto-cron/          cron-expression parser used by the scheduler
  favetto-providers/     provider/model catalog (opencode auth + models.dev)
  favetto-tui/           dependency-light terminal client binary
  favetto-mcp/           MCP supervisor server (stdio)
  favetto/               daemon binary + doc generator
gpui/                    GPUI desktop client, standalone workspace
tasks/                   task catalog: `*.md` files with TOML header + prompt
skills/                  portable agent skills (e.g. favetto-task-authoring)
docs/                    VitePress site (guide + generated reference)
```

## Checks

CI runs the same gates locally:

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo nextest run --locked --workspace   # install: cargo install cargo-nextest
cargo deny check                         # install: cargo install cargo-deny --locked

# regenerate the reference and fail if it drifts
cargo run --locked -p favetto -- __doc
git diff --exit-code -- docs/reference docs/public/favetto-schema.json

# documentation drift guards (paths, env vars, task headers, retired vocabulary)
cargo nextest run --locked -p favetto --test docs_site

# build the site (fails on dead internal links)
cd docs && npm ci && npm run docs:check
```

### Fuzzing

The wire decoder ships a [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) target
under `fuzz/`. It needs a nightly toolchain and is not part of CI:

```bash
cargo install cargo-fuzz
cd fuzz
cargo +nightly fuzz run decode
```

The stable property tests above run in CI instead.

## Releasing

Releases are cut from `main` with [cocogitto](https://github.com/cocogitto/cocogitto)
(Conventional Commits + SemVer). Run the **Release** GitHub Actions workflow and
choose a bump (`auto` is the default); it runs the CI gates, bumps
`[workspace.package] version`, updates `CHANGELOG.md`, tags `vX.Y.Z`, and opens a
GitHub release. See the [releasing guide](https://oknozor.github.io/favetto/guide/releasing)
or `docs/guide/releasing.md`.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
