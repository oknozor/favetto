# Agent guide

This is the canonical guide for AI coding agents — and new contributors —
working in `oknozor/favetto`. It records the checks that must pass **before you
push** and the commit rules that are enforced on every push and pull request.
The same rules also live in `.github/workflows/ci.yml`, `cog.toml`, the README's
[Checks](README.md#checks) section, and the
[releasing guide](docs/guide/releasing.md); this file is the single place to read
first.

## Pre-push gates

Run these from the workspace root. They match CI exactly and must all pass before
you push.

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo nextest run --locked --workspace   # install: cargo install cargo-nextest
cargo deny check                         # install: cargo install cargo-deny --locked
```

The generated reference is also checked by CI and must not drift. Regenerate it,
then fail if the committed output changed:

```bash
cargo run --locked -p favetto -- __doc
git diff --exit-code -- docs/reference docs/public/favetto-schema.json
cargo nextest run --locked -p favetto --test docs_site
```

The last command runs the documentation drift guards: workspace members and
`FAVETTO_*` variables must be documented, task-header and config references must
match the source, retired PTY vocabulary must not return, and repo-relative
`docs/**.md` references must resolve.

The documentation site build is the final gate; it fails on dead internal links:

```bash
cd docs && npm ci && npm run docs:check
```

> While iterating you can run a single gate on its own, but run the full workspace
> commands above before you finish. CI uses `--locked` everywhere, so keep
> `Cargo.lock` in sync.

**Panic safety.** The daemon crate denies `clippy::unwrap_used`,
`clippy::expect_used`, `clippy::panic`, `clippy::unreachable`, `clippy::todo`
and `clippy::unimplemented` in its non-test build (scoped with
`cfg_attr(not(test))`, so test modules are exempt). New production panic sites
must be fixed or carry a reasoned `#[allow(..., reason = ...)]`; the inventory,
the output bound and the guard tests live in
[`docs/design/panic-safety.md`](docs/design/panic-safety.md).

## Documentation changes (mandatory)

Docs are part of the interface, and drift is a bug. Any pull request that changes
one of these must update the matching guide/reference in the same PR:

- CLI flags or subcommands → `docs/reference/cli.md` (regenerated).
- Config structs/fields → `config.example.toml`, the source doc comments, and
  `docs/reference/config.md` / `docs/public/favetto-schema.json` (regenerated).
- Event kinds → `docs/reference/events.md` (regenerated).
- RPC methods or payloads → `docs/reference/remote-api.md` (regenerated).
- Task header keys or parser behaviour → `docs/reference/tasks.md` and the
  bundled `skills/favetto-task-authoring/`.
- Environment variables → `docs/reference/environment.md`.
- Workspace members, clients or architecture → `README.md`, this file and
  `docs/reference/architecture.md`.
- Keybindings or client UI → `docs/guide/tui.md` / `docs/guide/desktop-client.md`.

Prefer one canonical statement per fact and link to it from the other pages. The
`docs_site` guards fail the build when these lists fall out of sync; do not
weaken a guard to make a stale page pass.

## Commit conventions (mandatory)

History must follow [Conventional Commits](https://www.conventionalcommits.org/).
cocogitto derives the next version from the commits since the last tag, and CI
enforces the format on every push and pull request.

Install the shareable commit-msg hook once per clone (hooks under `.git/hooks`
are not versioned):

```bash
cog install-hook --all
```

The hook runs `cog verify` on the message and `cog check` over the history, then
the formatting and lint gates from above. You can run them by hand at any time:

```bash
cog verify --file <message-file>   # a single commit message
cog check                          # the whole history
cog changelog                      # preview the unreleased changelog
```

### Bump table

| Commit | Bump |
|--------|------|
| `fix:` | patch (`0.1.0` → `0.1.1`) |
| `feat:` | minor (`0.1.0` → `0.2.0`) |
| `feat!:` / `BREAKING CHANGE:` | major (`0.1.0` → `1.0.0`) |

`chore:` and `test:` commits are kept out of the changelog, and merge commits are
ignored. Only `main` receives version bumps (`branch_whitelist = ["main"]` in
`cog.toml`), and the version is never edited by hand — it lives in
`[workspace.package] version` and is written during a release.

## Workspace and toolchain

- Workspace members:
  - `crates/favetto-wire` — platform-free shared wire/domain types (serde/MessagePack); re-exported by `favetto-core`.
  - `crates/favetto-core` — config/tasks/workflow; re-exports the `favetto-wire` types (no HTTP/DB/LLM).
  - `crates/favetto-cron` — the cron-expression parser used by the scheduler.
  - `crates/favetto-providers` — provider/model catalog (opencode auth + models.dev).
  - `crates/favetto-tui` — the dependency-light terminal client binary.
  - `crates/favetto-mcp` — the stdio MCP supervisor server for the workflow plane.
  - `crates/favetto` — the daemon binary and doc generator.
- `gpui/` — the native GPUI desktop client. It is a standalone cargo workspace,
  excluded from the root workspace (`exclude = ["gpui"]`), with its own
  `cargo fmt`/`clippy`/`test` gates. The supported clients are the TUI and GPUI
  desktop app.
- Rust edition 2021, `rust-version = 1.94`, workspace resolver `2`.
- Tests are inline `#[cfg(test)]` modules next to the code they cover, often
  using `#[tokio::test]`; add cases there.
- Tasks live in `tasks/` — `*.md` files with a TOML header followed by the prompt.
- Documentation is a VitePress site under `docs/`; the reference pages are
  generated by `cargo run -p favetto -- __doc`.

Keep changes focused on the affected crate and do not refactor unrelated code.
`.favetto/` (plans, handoffs, triage reports) is gitignored and must not be
committed, with one exception: a repo's committable task catalog lives in
`.favetto/tasks/` (see `.gitignore`).
