# Catalog

The catalog is the set of task files the daemon knows about. You add, edit, and
remove files on disk; the running daemon picks the changes up automatically. This
page is about *organising and finding* tasks — for the file syntax see the
[task file format reference](../reference/tasks).

## Organise tasks into folders

Put task files anywhere under the tasks directory (default
`~/.config/favetto/tasks`, set with `--tasks-dir` or `[daemon].tasks_dir`). The
daemon loads them **recursively**:

```text
~/.config/favetto/tasks/
  triage.md              →  task "triage"
  release/
    changelog.md         →  task "release/changelog"
    publish.md           →  task "release/publish"
```

A task's **identity** is its path relative to the tasks root, without the `.md`
extension, with `/` separators. Use that identity everywhere a task is named:

- starting a task from the TUI or `tasks.start`,
- `catalog.get` for the preview,
- `needs` and `spawn`,
- `catalog:<name>` schedule ids,
- <span v-pre>`{{ task.name }}`</span> in a prompt.

Because the identity is the relative path, two files named `plan.md` in different
folders are distinct tasks.

## Agent and model per launch

A task's `agent`, `provider`, and `model` headers are defaults for every run. A
manual launch can override them for one run without editing the file: use the
agent and model controls in the GPUI or TUI launch surfaces, or pass
`agent`, `provider`, and `model` to `tasks.start`. The override is stored on the
task row, so a retry keeps it, and the effective agent/model is recorded on the
attempt's run history. `provider`/`model` are one pair: overriding either never
mixes it with the definition's other half. Action tasks (`kind = "action"`) never
launch an agent, so they reject these overrides.

The resolution order is **launch override → task definition → global
`[agent].default`** for the agent, and **launch override → definition → the
agent's default** for the model. Overriding the agent also drops the definition's
pinned provider/model unless the launch pins its own, so a model is never paired
with the wrong provider.

::: warning Renaming is a new task
Moving `triage.md` to `pipeline/triage.md` changes its identity from `triage` to
`pipeline/triage`. The old `catalog:triage` schedule is dropped and recreated,
and any `needs`/`spawn` that named `triage` must be updated.
:::

## Agent tasks and action tasks

Every task is either an **agent task** or an **action task**, chosen by the
`kind` header key:

- `kind = "agent"` (the default) launches an external coding-agent CLI, driven by
  the task's `prompt`.
- `kind = "action"` runs a deterministic built-in step in the daemon — today an
  [HTTP request](../reference/tasks#http-request) — with no agent, session, or
  worktree. An `[action.when]` predicate can then gate the task's `spawn`, so a
  scheduled poller only starts the next task when there is something to do.

```md
kind = "action"
schedule = "0 */15 * * * *"
spawn = "triage_issues"
spawn_file = ".favetto/gates/{{ task.id }}/handoff.json"

[action]
id = "http.request"
[action.params]
url = "https://api.github.com/repos/oknozor/favetto/issues"
[action.when]
path = "items"
op = "not_empty"
---
```

See [Action tasks](../reference/tasks#action-tasks-kind-action) for the full
header and the `http.request` parameters.

## Repository-local tasks

A repository can ship its own catalog in `<repo>/.favetto/tasks/`, using exactly
the same file format and recursive discovery as the global tasks directory:

```text
my-repo/
  .favetto/
    tasks/
      triage.md            →  task "repo:my-repo/triage"
      pipelines/
        plan.md            →  task "repo:my-repo/pipelines/plan"
```

Register the repository with the daemon by its **daemon-host path** (the machine
running `favetto daemon`) and give it a name (defaulting to the directory
basename):

- **TUI**: `Ctrl+P → Add repo`, then `Ctrl+P → Switch repo` to pick the active
  one. The active repo is shown in the status bar (`repo: my-repo`, or
  `repo: global`).
- **Config** (`~/.config/favetto/config.toml`): seed the registry with
  [`[repos]`](./configuration#repos).
- **RPC**: `repos.add`, `repos.remove`, `repos.activate`, `repos.list`.

### Scan a base directory

Instead of registering checkouts one by one, point the daemon at a directory
that contains them:

```toml
[repos]
base_dir = "~/code"   # ~-expanded; any child with a .favetto/ is registered
depth = 1             # 1 = immediate children; 2 also scans org/repo nesting
```

On startup — and whenever a directory is created or removed under `base_dir` —
the daemon scans it for children carrying a `.favetto/` directory, registers
each one with a sanitized, de-duplicated name derived from its basename (the
same rules as `repos.add`), and loads its catalog. A directory that disappears is
deregistered, and if the *active* repo vanishes the daemon falls back to the
global catalog. Hidden directories (`.foo`) and symlinked checkouts are skipped;
use a `[[repos.known]]` seed for those.

Repos discovered this way report `source = "scanned"` on `repos.list`. They can
be pinned by adding the same path explicitly (a `[[repos.known]]` seed or
`repos.add`), which promotes them to `source = "manual"`; only scanned repos are
deregistered, so pinned repos survive their directory vanishing. `repos.remove`
refuses a scanned repo (delete its directory instead), and `repos.refresh`
forces an on-demand re-scan.

Repo-local tasks are namespaced as **`repo:<name>/<relative-path>`** (for
example `repo:my-repo/triage`), so two repositories' `triage` tasks never
collide. Global tasks keep their bare relative identity. Because the
`repo:` prefix is reserved, a global task path may not start with it.

Two checkouts of the same project (for example `~/code/favetto` and
`~/code/favetto-gpui-shots`) can both be registered, for instance by the
base-directory scan. The daemon compares each repo's normalized `origin` remote
and loads the shared catalog once per origin, preferring a manual/pinned repo,
then the active repo, then the lexicographically first name. The ignored
checkout stays registered — so you can still remove it or pin a different one —
but it contributes no catalog tasks while a preferred checkout with the same
origin is present, and the choice is logged. Repos without an origin, or with
different origins, load independently.

As a second guard, when a completion arrives the daemon also collapses
repo-local dependents that share a `needs` value and relative task path: when a
repo-qualified `needs` source names `repo:<name>/<task>`, only the dependent
from that same repo is started, and any duplicate definition is logged as
ignored. A cross-repo dependent still starts when the source repo does not
define a same-named task.

Everything that names a task accepts the qualified identity: `tasks.start`,
`catalog.get`/`catalog.add`/`catalog.update`, schedules, `needs`, `spawn`, and <span v-pre>`{{ task.name }}`</span>. Inside a repo-local task a
bare `needs`/`spawn` that matches another task in *the same repo* is resolved
automatically; a cross-repo reference must be written in full.

A repo-local task defaults its working directory to the repository root, so
worktree isolation and the per-directory lock target that checkout unless the
task sets its own `cwd`.

Only the *active* repo scopes the default target of a task added through the TUI
form. The active repo also scopes the **Catalog**: with a specific repo selected,
the TUI and GPUI catalogs list that repo's local tasks together with the global
(unscoped) ones, hiding every other repo. With no active repo (the global view)
the full catalog is listed, grouped under a `repo:<name>` folder; a repo with no
local tasks contributes only its global tasks, with no empty folder. The active
repo also scopes the TUI **Tasks** and **Events** tabs, which label every row with
its repo (or `global`): with a specific repo active, only that repo's runs and
events are listed, and switching back to `global` restores the full lists. See
[Repo scoping](./tui#repo-scoping).

The repo directory must exist on the daemon host and contain a `.favetto/tasks/`
directory for its tasks to load. A repo whose checkout is missing stays
registered but contributes no tasks until it reappears (the TUI marks it
`(missing)`); the daemon watches every available repo's catalog live.

## Browse and start tasks in the TUI

The **Catalog** tab renders the catalog as a collapsible tree. Each subfolder is
a folder row (`📂` expanded, `📁` collapsed) and each task is a file row (`📄`),
indented by depth.

- `↑`/`↓` move the selection and load the preview for the new task.
- `Space`, or a click on a folder row, folds or unfolds it.
- `Enter` on a folder only folds/unfolds — it never starts a task.
- `Enter` on a task starts it; a task that declares `[[vars]]` opens its form
  first. Clicking a task twice does the same.

Collapse state lasts for the session and survives live reloads. On terminals
where the emoji render double-width, set `FAVETTO_PLAIN_ICONS=1` for an ASCII
fallback (`[-]`/`[+]`/`-`).

## Edit a task

Press **`e`** on a selected task to open its `.md` file in an editor. The TUI
suspends (leaves the alternate screen and restores your terminal), runs the
editor, and restores itself when the editor exits. On save the file is validated
and written back through `catalog.update`, then the catalog and preview refresh;
a malformed save is rejected with an error in the log and the file on disk is
left untouched. Folder rows are a no-op.

The editor is resolved in this order:

1. `[tui].editor` from the config file, when set,
2. `$VISUAL`,
3. `$EDITOR`,
4. `vi`.

The value may contain arguments (for example `code --wait` or `nvim -f`). The
editor runs on the machine running `favetto tui`, so this works with a remote
daemon too.

## Preview a task

The right side of the Catalog tab previews the highlighted task: its raw `.md`
source with the TOML header highlighted and the prompt rendered as Markdown
(headings, lists, blockquotes, fenced code, inline formatting, and links). The
tree and preview split the width **50/50**. Moving the selection with `↑`/`↓`
updates the preview; selecting a folder row clears it. Scroll the preview with
`PageUp`/`PageDown` or the mouse wheel.

Press **`p`** to show or hide the preview pane. When hidden the tree takes the
full width and no preview is fetched; showing it again loads the selected task
lazily. On terminals narrower than 100 columns there is no room for a usable
side-by-side split, so the tree stays full-width and the preview is drawn as a
centered floating window instead. The window stays scrollable but does not take
the keyboard, so you can keep navigating the tree behind it.

## Live reload

The daemon watches the tasks directory and its subfolders (`notify`, 200 ms
debounce). Adding, editing, or removing a `.md` file reloads the catalog on the
fly and pushes `catalog.updated` so attached TUIs re-fetch the list and refresh
the preview.

```text
# in another terminal, while the daemon runs
echo 'agent = "opencode"
---
Summarise the open issues.' > ~/.config/favetto/tasks/summarise.md
# → the new task appears in the Catalog tab immediately
```

Two safety behaviours make editing calm:

- A file that fails to parse **keeps its previous definition**, so a half-written
  edit never drops a task. Fix the file and the new definition takes over.
- Recurring tasks derived from `schedule` headers are re-synced: a changed cron
  is re-registered, a removed header deletes its `catalog:<name>` schedule, and
  manually created schedules are left alone.

Runs already in flight keep the definition they were dispatched with; a queued
task picks up the freshly loaded definition when it starts.

## Add a task from the TUI

The Ctrl+P menu's **Add task to catalog** writes a new `.md` file (it does not
run it). The name may contain `/` to place the file in a subfolder — for example
`release/notes` creates `release/notes.md` under the tasks root (by default
`~/.config/favetto/tasks/release/notes.md`). Files written this way appear in the
catalog through the same live reload described above.

Next: [Variables and prompts](./variables-and-prompts).
