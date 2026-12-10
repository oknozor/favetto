# Copy this file to the tasks root and rename it to `<name>.md`.
# The header is TOML up to the first `---`; the body below is the prompt.
# Docs: the favetto-task-authoring skill references/ directory.

# agent = "opencode"              # an [agents.*] entry; overrides the default
# provider = "my-provider"        # model provider; only used with `model`
# model = "my-model"              # model id; selects the agent's ACP model option
# cwd = "/path/to/checkout"       # working directory for the run
# kind = "action"                 # "action" runs a built-in step; no agent/session
# mcp = ["files"]                 # MCP servers to forward (absent = all approved)
# permission = "ask"              # "ask" | "allow" | "deny" for tool requests
# schedule = "0 0 8 * * *"        # recurring (mutually exclusive with `needs`)
# needs = "other/task:finished"   # dependency (mutually exclusive with `schedule`)
# spawn = "other/child"           # enqueue children from `spawn_file`
# spawn_file = ".favetto/handoff.json"
# spawn_new_root = false          # each spawn child gets its own workflow root
# sign = "off"                    # "off" | "ssh" | "gpg"
# worktree = false                # read-only tasks: no worktree or branch

# For kind = "action", replace the agent keys above with an [action] block and
# keep `spawn`/`spawn_file`; `[action.when]` gates the spawn. See
# references/task-format.md (Action tasks).
#
# [action]
# id = "http.request"
# [action.params]
# url = "https://api.example.com/items"
# [action.when]
# path = "items"
# op = "not_empty"

# [[vars]]
# name = "input_name"             # [a-zA-Z0-9_]+, unique, never `_prev`
# prompt = "Ask the user"
# default = "prefilled"
# required = false
# multiline = false
# type = "string"                 # "string" | "int" | "bool"
# choices = ["a", "b"]
---
You are an agent. Do the work described here and reply with a short summary.

Referenced inputs render with {{ input.input_name }}.
