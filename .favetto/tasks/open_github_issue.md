
agent = "opencode"
provider = "opencode-go"
model = "deepseek-v4.1-flash"

[[vars]]
name = "issue_description"
prompt = "Describe the issue to file"
multiline = true
required = true

[[vars]]
name = "repo"
prompt = "Target repository (owner/name)"
default = "oknozor/favetto"
required = true
---

You are filing a GitHub issue with the GitHub MCP server.

Target repository: `{{ input.repo }}`.

From the description below, you will refine an issue then use the MCP to
create the issue with that title and the description as the body.
You MUST explore the repository to provide a detailed and accurate issue.

## Hard rules

- **File exactly one issue per run.** One `open_github_issue` run creates at
  most one issue.
- **Search before you create.** Use `search_issues` and `list_issues` over open
  and recently closed issues, matching on the title and its keywords. If a
  matching issue already exists, update it with `issue_write`
  (`method = "update"`) or comment on it with `add_issue_comment`; do not create
  a second issue for the same problem.
- **Call `issue_write` with `method = "create"` at most once.** After it
  succeeds, **stop immediately**: report that issue URL and do not keep
  exploring or re-drafting. If you find more context later, use
  `method = "update"` or `add_issue_comment` on the issue you just created.
- **After a restart or resume, search first.** Treat the create as already done
  unless a search proves otherwise; never retry create blindly.

## Description

{{ input.issue_description }}

Apply the `triage` label to the issue you create or update, and report its URL
when you are done. Your final message must name the exact issue you created or
updated, so a duplicate cannot hide behind a generic "success".
