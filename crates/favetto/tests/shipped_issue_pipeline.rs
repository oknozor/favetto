//! Guard test for the shipped issue pipeline.
//!
//! The repository-local pipeline must stay a single-run design: `triage_issues`
//! spawns `implement_issue` directly, that task does its own investigation and
//! actionability check, and `merge_implementations` fans in on
//! `implement_issue:all_finished`. A reintroduced `plan_issue` task would add a
//! second agent run and a handoff format that can drift, which is exactly what
//! issue #568 removed.

use std::fs;
use std::path::{Path, PathBuf};

use favetto::tasks::{parse_task_md, TaskDef};

const TRIAGE: &str = ".favetto/tasks/triage_issues.md";
const IMPLEMENT: &str = ".favetto/tasks/implement_issue.md";
const MERGE: &str = ".favetto/tasks/merge_implementations.md";

/// Repository root: `<manifest dir>/crates/favetto` → up two levels.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/favetto always has a repository root two levels up")
        .to_path_buf()
}

fn parse_shipped(relative: &str) -> TaskDef {
    let path = repo_root().join(relative);
    let md = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    parse_task_md(relative, &md)
        .unwrap_or_else(|err| panic!("{} failed to parse: {err}", path.display()))
}

#[test]
fn shipped_issue_pipeline_is_triage_implement_merge() {
    let triage = parse_shipped(TRIAGE);
    assert_eq!(
        triage.spawn.as_deref(),
        Some("repo:favetto/implement_issue"),
        "{TRIAGE} must fan out directly to implement_issue"
    );
    assert!(
        triage.spawn_file.is_some(),
        "{TRIAGE} must still write a spawn manifest"
    );

    let implement = parse_shipped(IMPLEMENT);
    assert_eq!(
        implement.spawn, None,
        "{IMPLEMENT} must not spawn a child task"
    );
    assert_eq!(
        implement.spawn_file, None,
        "{IMPLEMENT} must not consume a handoff file"
    );
    assert!(
        implement.agent.is_some(),
        "{IMPLEMENT} must still run an agent"
    );

    for field in ["repo", "issue_id", "title", "priority", "reason"] {
        let placeholder = format!("{{{{ input.{field} }}}}");
        assert!(
            implement.prompt.contains(&placeholder),
            "{IMPLEMENT} must consume the triage manifest field {placeholder}"
        );
    }
    assert!(
        implement.prompt.contains("actionable"),
        "{IMPLEMENT} must keep the actionability check from the old plan_issue task"
    );
    assert!(
        implement.prompt.contains("Fixes #{{ input.issue_id }}"),
        "{IMPLEMENT} must reference the issue id in the pull request"
    );
    assert!(
        implement.prompt.contains("`favetto` label"),
        "{IMPLEMENT} must label the pull request as part of the workflow"
    );
    for stale in [
        "{{ input.plan_path }}",
        "{{ input.summary }}",
        "{{ input.issue }}",
    ] {
        assert!(
            !implement.prompt.contains(stale),
            "{IMPLEMENT} still uses the stale handoff placeholder {stale}"
        );
    }

    let merge = parse_shipped(MERGE);
    assert_eq!(
        merge.needs.as_deref(),
        Some("repo:favetto/implement_issue:all_finished"),
        "{MERGE} must fan in on implement_issue:all_finished"
    );
    assert!(
        merge.prompt.contains("`favetto`"),
        "{MERGE} must restrict integration to favetto-labelled workflow PRs"
    );
    assert!(
        !merge.prompt.contains("Decide whether to continue"),
        "{MERGE} must continue the pipeline to completion instead of deciding whether to stop"
    );
    assert!(
        merge.prompt.contains("Always write `[{}]`"),
        "{MERGE} must relaunch triage automatically for the next round"
    );

    assert!(
        !repo_root().join(".favetto/tasks/plan_issue.md").exists(),
        "plan_issue.md must stay deleted"
    );
}

#[test]
fn shipped_catalog_has_no_plan_issue_references() {
    let tasks_dir = repo_root().join(".favetto/tasks");
    for entry in fs::read_dir(&tasks_dir)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", tasks_dir.display()))
    {
        let path = entry.expect("failed to read catalog entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let md = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        assert!(
            !md.contains("plan_issue"),
            "{} still references the removed plan_issue task",
            path.display()
        );
    }
}
