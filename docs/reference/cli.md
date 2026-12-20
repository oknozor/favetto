# CLI reference

Generated from `crates/favetto/src/cli.rs` by the docs generator. Do not edit by hand.

`favetto` is a single binary: `daemon` runs the scheduler, task queue, persistence and remote API; `tui` attaches a client. Run `favetto <command> --help` for the same information at the terminal.

## `favetto daemon`

Run the favetto daemon (event bus, API server, scheduler, executor)

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--config` | `<CONFIG>` | — | Path to the config file (default `~/.config/favetto/config.toml`) |
| `--socket` | `<SOCKET>` | — | Path to the Unix domain socket for local TUI attach |
| `--listen` | `<LISTEN>` | — | TCP listen address for the WebSocket API (loopback by default) |
| `--data-dir` | `<DATA_DIR>` | — | Directory for SQLite + token (default `~/.local/share/favetto`) |
| `--tasks-dir` | `<TASKS_DIR>` | — | Directory of task-definition `.md` files (the task catalog) (default `~/.config/favetto/tasks`) |

## `favetto tui`

Attach the TUI to a running daemon (local Unix socket or remote WebSocket)

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--remote` | `<REMOTE>` | — | Remote WebSocket URL (`ws://`/`wss://`; `/rpc` appended when absent). If unset, attach to the local Unix socket |
| `--token-file` | `<TOKEN_FILE>` | — | Bearer token file for remote auth (defaults to `<data_dir>/token`) |
| `--socket` | `<SOCKET>` | — | Unix socket path (overrides the default) |
| `--pair-code` | `<PAIR_CODE>` | — | Short-lived pairing code to exchange for a token (remote attach only) |
| `--user` | `<USER>` | — | Username to log in with (remote attach only). Prompts for a password when `--password` is not given |
| `--password` | `<PASSWORD>` | — | Password for `--user` (remote attach only). Prefer the interactive prompt or `--token-file` on a shared machine: argv is visible to other processes |
| `--config` | `<CONFIG>` | — | Path to the client-local config file (default `~/.config/favetto/config.toml`) |
| `--sound` |  | — | Force sound on (overrides config and env) |
| `--no-sound` |  | — | Disable sound (overrides config and env) |
| `--sound-command` | `<SOUND_COMMAND>` | — | Custom player command; `{file}` is the sound path (implies player = "command") |
| `--test-sound` |  | — | Play every configured cue once, print the resolved player, and exit |

## `favetto pair`

Print a short-lived pairing code for remote TUI attachment

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--url` | `<URL>` | `http://127.0.0.1:7878` | Daemon HTTP base URL (e.g. http://127.0.0.1:7878) |
| `--token-file` | `<TOKEN_FILE>` | — | Bearer token file to authenticate `POST /pair/generate` (defaults to `<data_dir>/token`) |

## `favetto user`

Manage username/password login accounts

## `favetto user add`

Create a user (or reset an existing user's password)

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| name | `<NAME>` | — | Username |
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto user passwd`

Change a user's password

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| name | `<NAME>` | — | Username |
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto user list`

List configured users

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto user remove`

Remove a user

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| name | `<NAME>` | — | Username |
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto token-rotate`

Rotate the bearer token

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--data-dir` | `<DATA_DIR>` | — | Directory for the token file |

## `favetto validate`

Validate a task-definition file without starting a daemon

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| file | `<FILE>` | — | Path to a task `.md` file. Reads the definition from stdin when omitted |
| `--name` | `<NAME>` | — | Task identity to validate under; defaults to the file stem |

## `favetto worker`

Run a distributed worker that dials out to a favetto daemon

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--config` | `<CONFIG>` | — | Path to the config file (default `~/.config/favetto/config.toml`) |
| `--control` | `<CONTROL>` | — | Daemon worker endpoint URL (e.g. `wss://favetto.example.com/worker`) |
| `--name` | `<NAME>` | — | Stable worker name (default: hostname) |
| `--slots` | `<SLOTS>` | — | Maximum concurrent ACP processes |
| `--label` | `<LABELS>` | — | Scheduling labels as `key=value` pairs |
| `--work-dir` | `<WORK_DIR>` | — | Directory for per-run worktrees/checkouts |
| `--cache-dir` | `<CACHE_DIR>` | — | Directory for bare repo mirrors |
| `--spool-dir` | `<SPOOL_DIR>` | — | Directory for the local event/outcome spool |
| `--token-file` | `<TOKEN_FILE>` | — | Path to the worker credential file (mode 0600) |

## `favetto worker-token`

Manage worker enrollment tokens

## `favetto worker-token enroll`

Enroll a new worker and issue its credential

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| name | `<NAME>` | — | Worker name to enroll |
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto worker-token revoke`

Revoke a worker's credential

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| name | `<NAME>` | — | Worker name whose credential to revoke |
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto worker-token list`

List issued worker credentials

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--data-dir` | `<DATA_DIR>` | — | Directory for the SQLite database (default `~/.local/share/favetto`) |

## `favetto workers`

Inspect registered workers on a running daemon

## `favetto workers list`

List registered workers

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| `--url` | `<URL>` | `http://127.0.0.1:7878` | Daemon HTTP base URL (e.g. http://127.0.0.1:7878) |
| `--token-file` | `<TOKEN_FILE>` | — | Bearer token file (defaults to `<data_dir>/token`) |

## `favetto workers drain`

Request a worker to drain (stop accepting new leases)

| Flag | Value | Default | Description |
|------|-------|---------|-------------|
| worker | `<WORKER>` | — | Worker name or id to drain |
| `--url` | `<URL>` | `http://127.0.0.1:7878` | Daemon HTTP base URL (e.g. http://127.0.0.1:7878) |
| `--token-file` | `<TOKEN_FILE>` | — | Bearer token file (defaults to `<data_dir>/token`) |

