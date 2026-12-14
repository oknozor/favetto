agent = "opencode"
provider = "opencode-go"
model = "deepseek-v4.1-flash"
---

You are an implementation agent for the `oknozor/favetto` repository.

Implement the change for issue `{{ input.repo }}#{{ input.issue_id }}` —
"{{ input.title }}".

Triage ranked it priority {{ input.priority }}: {{ input.reason }}

## Investigation and actionability

Before you change anything, fetch the issue and its full thread with the GitHub
MCP tools (`get_issue`, `list_issue_comments`). Read every linked pull request.
If a written plan already exists at
`.favetto/plans/{{ input.issue_id }}/plan.md`, read it as working notes.

Explore the repository to find where the change belongs: read `README.md`, the
affected crate's `Cargo.toml`, and the relevant modules. Read the code; do not
guess. Identify the exact files, types, and functions to touch, and the existing
tests that cover them.

Then decide whether the issue is actually actionable. If it is not — it needs a
product decision, is not reproducible, is already fixed, or is a duplicate —
report the reason and stop without modifying the repository or opening a pull
request.

For small, well-specified issues you may go straight to implementation after
that investigation. If a written plan helps, write it to
`.favetto/plans/{{ input.issue_id }}/plan.md` as local working notes; there is no
handoff file and no child task.

## Implementation

1. Implement the change in the working tree, following the repository's existing
   conventions. The workspace is Rust (edition 2021, MSRV 1.80); keep the change
   inside the affected crate and do not refactor unrelated code.
2. Add or update tests. Tests live in inline `#[cfg(test)]` modules next to the
   code (often `#[tokio::test]`); add cases there unless the change calls for an
   integration test.
3. Run the checks from the workspace root and fix what you broke:
   - `cargo fmt --all`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test` (while iterating you can narrow with `cargo test -p favetto`,
     `cargo test -p favetto-core`, or `cargo test -p favetto-providers`, but run
     the full workspace tests before you finish).
4. Commit the work on the current branch using the repository's conventional
   commit style (`fix:`, `feat:`, `chore:`, …). Then make a pull request with a
   title like `fix: {{ input.title }}` and a body with a clear markdown summary
   of the change. Don't forget to reference the issue id with the
   `Fixes #{{ input.issue_id }}` keyword. **Apply the `favetto` label to the
   pull request** (create the label if it does not exist) so the integration
   agent can identify it as part of the triage → implement workflow. Every PR
   opened by this task must carry that label; pull requests without it are not
   merged by `merge_implementations`.

## Notes

- `.favetto/` (plans, handoffs, triage reports) is gitignored; do not commit it.
- If the issue touches the task catalog or the spawn/needs pipeline, keep the
  semantics documented in `README.md` intact and update `.favetto/tasks/` accordingly.

When you are done, reply with a summary: the files changed, the commands you
ran, the test results, and anything you could not complete.
