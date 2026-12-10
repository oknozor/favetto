# Environment variables

favetto reads a small set of environment variables for paths, client behaviour,
integration secrets and operational overrides. Every other setting lives in
`config.toml`; see the [configuration reference](./config).

## Paths and config

| Variable | Used by | Description |
|----------|---------|-------------|
| `FAVETTO_CONFIG` | daemon, TUI | Path to the config file. Overrides the default `~/.config/favetto/config.toml`; `--config` overrides both. |
| `FAVETTO_DATA_DIR` | daemon, TUI | Directory for SQLite and the bearer token. Defaults to `~/.local/share/favetto`. |
| `FAVETTO_TASKS_DIR` | daemon | Overrides the task-catalog directory. Defaults to `~/.config/favetto/tasks`. |
| `FAVETTO__SECTION__KEY` | daemon, TUI | Override any config key, e.g. `FAVETTO__DAEMON__LISTEN=127.0.0.1:9000`. The separator is a double underscore. |
| `FAVETTO_URL` | TUI | Default remote WebSocket URL used when `--remote` is not given. A base URL (`ws://HOST:PORT`) targets the daemon's `/rpc` path. |

## Client behaviour

| Variable | Used by | Description |
|----------|---------|-------------|
| `FAVETTO_THEME` | TUI | `dark` or `light`. Overrides `[tui].theme_mode` (the system/auto detection). |
| `FAVETTO_THEME_NAME` | TUI | Overrides `[tui].theme` (a built-in or user theme name). |
| `FAVETTO_THEME_DIR` | TUI | Overrides the user-theme directory (defaults to `~/.config/favetto/themes`). |
| `NO_COLOR` | TUI | When set, disables colour and uses a colourless theme. |
| `FAVETTO_PLAIN_ICONS` | TUI | Set to `1` for an ASCII fallback when the default folder/file emoji render double-width. |
| `FAVETTO_SOUND` | TUI | `1/true/on/yes` or `0/false/off/no/none`; overrides `[tui.sound].enabled`. |
| `FAVETTO_SOUND_DIR` | TUI | Overrides `[tui.sound].sound_dir`. |
| `FAVETTO_SOUND_COMMAND` | TUI | Overrides the sound player command. |
| `FAVETTO_REDUCE_MOTION` | GPUI | `1/true/yes/on` forces reduced motion, the inverse values force full motion. When unset, the desktop's GTK animation setting decides. |
| `FAVETTO_NO_AGENT_WRAP` | daemon | Set to skip the `favetto __agent-exec` supervisor wrapper and launch agents directly (debugging only). |

## Operational overrides

| Variable | Used by | Description |
|----------|---------|-------------|
| `FAVETTO_ACP_SETUP_TIMEOUT_MS` | daemon | Startup deadline for one ACP session in milliseconds (default 30000). Prompt turns are never bounded by this timeout. |

## Secrets and integrations

| Variable | Used by | Description |
|----------|---------|-------------|
| `OPENCODE_MODELS_URL` | daemon | Overrides the model catalog URL (`https://models.dev/api.json`). Its `cost` data prices runs whose ACP agent reports no cost. |
| `FAVETTO_NO_PRICING_NETWORK` | daemon | Set to skip fetching the model-pricing catalog, for hermetic tests or offline deployments. Existing cached pricing is still used. |

`[git].passphrase_env` names any variable of your choosing that holds a signing
passphrase; the docs use `FAVETTO_GIT_SIGNING_PASSPHRASE` as the example. The
value is read from the daemon's environment and forwarded to the agent.

## Logging

| Variable | Used by | Description |
|----------|---------|-------------|
| `RUST_LOG` | all | `tracing` filter, e.g. `RUST_LOG=favetto=debug`. Defaults to `favetto=info`. |
