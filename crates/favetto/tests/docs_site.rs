//! Dependency-free guard tests for the VitePress documentation site.
//!
//! These keep the published site's wiring from silently regressing: the project
//! Pages `base`, the local search provider, the page set that mirrors the
//! README, the README's link back to the site, the generated reference, the
//! placeholder assets, and the deploy workflow.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Repository root: `<manifest dir>/crates/favetto` → up two levels.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/favetto always has a repository root two levels up")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

/// Every Markdown file under `dir`, excluding `node_modules`, `.vitepress` and
/// build output. Paths are absolute; contents are returned alongside.
fn markdown_files(dir: &Path) -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // `docs/.vitepress` holds config and generated build state only.
                if path.file_name().is_some_and(|n| n == ".vitepress") {
                    continue;
                }
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
                if let Ok(contents) = fs::read_to_string(&path) {
                    out.push((path, contents));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out
}

/// Every Markdown file under `docs/`, excluding `node_modules` and build output.
fn docs_markdown() -> Vec<(PathBuf, String)> {
    markdown_files(&repo_root().join("docs"))
}

/// Repository source paths named by a document: every `crates/…` token that
/// ends in a Rust/TOML file or a directory separator.
fn crate_source_paths(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut paths = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = body[cursor..].find("crates/") {
        let start = cursor + offset;
        let mut end = start + "crates/".len();
        while end < bytes.len() {
            let c = bytes[end] as char;
            if c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.') {
                end += 1;
            } else {
                break;
            }
        }
        let token = &body[start..end];
        if token.ends_with(".rs") || token.ends_with(".toml") || token.ends_with('/') {
            paths.push(token);
        }
        cursor = end.max(start + 1);
    }
    paths
}

/// The path named in a generated page's `Generated from \`…\`` provenance line.
fn generated_source<'a>(page: &str, body: &'a str) -> &'a str {
    let marker = "Generated from `";
    let start = body
        .find(marker)
        .unwrap_or_else(|| panic!("{page} is missing its `Generated from` provenance line"))
        + marker.len();
    let end = body[start..]
        .find('`')
        .unwrap_or_else(|| panic!("{page} has an unclosed provenance path"));
    &body[start..start + end]
}

#[test]
fn vitepress_site_targets_the_project_pages_base() {
    let config = read("docs/.vitepress/config.mts");
    assert!(
        config.contains(r#"base: "/favetto/""#),
        "docs/.vitepress/config.mts must set base: \"/favetto/\" for the project Pages site"
    );
    assert!(
        config.contains("provider: \"local\""),
        "docs/.vitepress/config.mts must enable the built-in local search provider"
    );
}

#[test]
fn docs_pages_cover_the_manual() {
    let pages = [
        "docs/index.md",
        "docs/guide/installation.md",
        "docs/guide/getting-started.md",
        "docs/guide/first-task.md",
        "docs/guide/catalog.md",
        "docs/guide/variables-and-prompts.md",
        "docs/guide/agents.md",
        "docs/guide/schedules-and-dependencies.md",
        "docs/guide/parallel-worktrees.md",
        "docs/guide/git-signing.md",
        "docs/guide/remote-access.md",
        "docs/guide/desktop-client.md",
        "docs/guide/configuration.md",
        "docs/guide/tui.md",
        "docs/guide/troubleshooting.md",
        "docs/reference/architecture.md",
        "docs/reference/cli.md",
        "docs/reference/config.md",
        "docs/reference/tasks.md",
        "docs/reference/events.md",
        "docs/reference/environment.md",
        "docs/reference/remote-api.md",
    ];

    let missing: Vec<&str> = pages
        .iter()
        .copied()
        .filter(|page| !repo_root().join(page).is_file())
        .collect();
    assert!(
        missing.is_empty(),
        "missing documentation pages: {missing:?}"
    );
}

#[test]
fn readme_links_the_published_site() {
    let readme = read("README.md");
    assert!(
        readme.contains("https://oknozor.github.io/favetto/"),
        "README.md must link to the published documentation site"
    );
}

#[test]
fn readme_drops_stale_task_references() {
    let readme = read("README.md");
    for stale in ["triage_favetto_issues", "triage_cocogitto_issues"] {
        assert!(
            !readme.contains(stale),
            "README.md still references the removed task `{stale}`"
        );
    }
}

#[test]
fn pages_workflow_exists() {
    let workflow = repo_root().join(".github/workflows/deploy-docs.yml");
    assert!(
        workflow.is_file(),
        "expected the GitHub Pages deploy workflow at {}",
        workflow.display()
    );
}

#[test]
fn deploy_workflow_watches_reference_sources() {
    let workflow = read(".github/workflows/deploy-docs.yml");
    assert!(
        workflow.contains("\"crates/**\""),
        "the deploy workflow must rebuild when crates/** changes"
    );
    assert!(
        workflow.contains("__doc"),
        "the deploy workflow must regenerate the reference before building"
    );
}

#[test]
fn logo_and_screenshot_placeholders_exist() {
    let root = repo_root();
    assert!(
        root.join("docs/public/logo.png").is_file(),
        "docs/public/logo.png is missing"
    );
    assert!(
        root.join("docs/public/screenshots").is_dir(),
        "docs/public/screenshots/ is missing"
    );

    // Every image referenced from a page must resolve to a real file.
    for (path, contents) in docs_markdown() {
        let mut rest = contents.as_str();
        while let Some(idx) = rest.find("/screenshots/") {
            rest = &rest[idx + "/screenshots/".len()..];
            let end = rest
                .find(|c: char| c == ')' || c == '"' || c == '\'' || c.is_whitespace())
                .unwrap_or(rest.len());
            let file = repo_root()
                .join("docs/public/screenshots")
                .join(&rest[..end]);
            assert!(
                file.is_file(),
                "{} references missing screenshot {}",
                path.display(),
                file.display()
            );
        }
    }
}

#[test]
fn generated_schema_lists_every_section() {
    let raw = read("docs/public/favetto-schema.json");
    let schema: serde_json::Value =
        serde_json::from_str(&raw).expect("favetto-schema.json must parse as JSON");
    let properties = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .expect("schema must have top-level properties");
    for section in [
        "agent", "agents", "auth", "daemon", "executor", "git", "mcp", "repos", "tui",
    ] {
        assert!(
            properties.contains_key(section),
            "schema is missing the `{section}` section"
        );
    }
}

#[test]
fn generated_reference_is_present() {
    for page in [
        "docs/reference/cli.md",
        "docs/reference/config.md",
        "docs/reference/events.md",
        "docs/reference/remote-api.md",
    ] {
        let body = read(page);
        assert!(
            body.contains("Generated from") && body.contains("Do not edit by hand"),
            "{page} does not look generated"
        );
    }
}

#[test]
fn generated_reference_names_existing_sources() {
    for page in [
        "docs/reference/cli.md",
        "docs/reference/config.md",
        "docs/reference/events.md",
        "docs/reference/remote-api.md",
    ] {
        let body = read(page);
        let source = generated_source(page, &body);
        assert!(
            repo_root().join(source).exists(),
            "{page} claims to be generated from `{source}`, which does not exist"
        );
    }
}

#[test]
fn current_docs_reference_existing_source_paths() {
    // `docs/design/` holds historical design snapshots that deliberately keep
    // their original (now stale) paths, so only the current manual is guarded.
    let design = repo_root().join("docs/design");
    let mut pages: Vec<(PathBuf, String)> = docs_markdown()
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&design))
        .collect();
    for page in ["AGENT.md", "README.md"] {
        pages.push((repo_root().join(page), read(page)));
    }

    for (path, body) in pages {
        for source in crate_source_paths(&body) {
            assert!(
                repo_root().join(source).exists(),
                "{} references `{source}`, which does not exist",
                path.display()
            );
        }
    }
}

#[test]
fn documented_task_files_exist() {
    // Any `tasks/favetto/<name>.md` path mentioned in a page must exist.
    for (path, contents) in docs_markdown() {
        let mut rest = contents.as_str();
        while let Some(idx) = rest.find("tasks/favetto/") {
            rest = &rest[idx..];
            let end = rest.find(['`', ')', '"', '\'']).unwrap_or(rest.len());
            let relative = &rest[..end];
            if relative.ends_with(".md") {
                assert!(
                    repo_root().join(relative).is_file(),
                    "{} references missing task file {relative}",
                    path.display()
                );
            }
            rest = &rest[end..];
        }
    }
}

/// The workspace members declared in the root `Cargo.toml`.
fn workspace_members() -> Vec<String> {
    let manifest = read("Cargo.toml");
    let start = manifest
        .find("members = [")
        .expect("Cargo.toml must declare workspace members")
        + "members = [".len();
    let end = start
        + manifest[start..]
            .find(']')
            .expect("the members array must be closed");
    manifest[start..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .filter_map(|path| path.rsplit('/').next())
        .map(str::to_string)
        .collect()
}

#[test]
fn workspace_members_are_in_the_layout_docs() {
    let members = workspace_members();
    assert!(
        members.len() >= 7,
        "expected the root workspace to list its members, got {members:?}"
    );
    for page in ["README.md", "AGENT.md", "docs/reference/architecture.md"] {
        let body = read(page);
        for member in &members {
            assert!(
                body.contains(&format!("{member}/")) || body.contains(&format!("crates/{member}`")),
                "{page} omits workspace member `{member}` from its layout"
            );
        }
        assert!(
            body.contains("gpui/") || body.contains("gpui`"),
            "{page} omits the GPUI desktop client from its layout"
        );
    }
}

/// Every `.rs` file under `crates/` and `gpui/`, with its contents.
fn rust_sources() -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                if let Ok(contents) = fs::read_to_string(&path) {
                    out.push((path, contents));
                }
            }
        }
    }
    let mut out = Vec::new();
    for root in ["crates", "gpui"] {
        walk(&repo_root().join(root), &mut out);
    }
    out
}

/// The `FAVETTO_*` names that appear in Rust source.
fn env_var_names(body: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut rest = body;
    while let Some(offset) = rest.find("FAVETTO_") {
        rest = &rest[offset..];
        let end = rest
            .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(rest.len());
        names.insert(rest[..end].to_string());
        rest = &rest[end..];
    }
    names
}

/// Variables read only by tests, fixtures or internal sentinels, plus the
/// generic `FAVETTO__SECTION__KEY` placeholder documented as an override form.
fn is_internal_env(name: &str) -> bool {
    name.starts_with("FAVETTO_TEST_")
        || matches!(
            name,
            "FAVETTO_INTEROP_AGENT"
                | "FAVETTO_DAEMON__RETENTION__DAYS"
                | "FAVETTO__DAEMON__LISTEN"
                | "FAVETTO_REDACTED__"
        )
}

#[test]
fn user_facing_env_vars_are_documented() {
    let reference = read("docs/reference/environment.md");
    let mut missing = Vec::new();
    for (path, body) in rust_sources() {
        for name in env_var_names(&body) {
            if !is_internal_env(&name) && !reference.contains(&name) {
                missing.push(format!(
                    "{name} (in {})",
                    path.strip_prefix(repo_root())
                        .unwrap_or(path.as_path())
                        .display()
                ));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "user-facing environment variables are missing from docs/reference/environment.md: {missing:?}"
    );
}

/// The field names of the task `Header` struct, i.e. every accepted header key.
fn task_header_keys() -> Vec<String> {
    let source = read("crates/favetto-core/src/tasks.rs");
    let start = source
        .find("struct Header {")
        .expect("tasks.rs must define the Header struct")
        + "struct Header {".len();
    let body = &source[start..];
    let end = body.find("\n}").expect("the Header struct must be closed");
    body[..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("#["))
        .filter_map(|line| {
            let key = line.trim_start_matches("pub ").split(':').next()?.trim();
            (!key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                .then(|| key.to_string())
        })
        .collect()
}

#[test]
fn task_reference_covers_every_header_key() {
    let keys = task_header_keys();
    assert!(
        keys.len() >= 15,
        "the Header parser should expose all task keys, got {keys:?}"
    );
    let reference = read("docs/reference/tasks.md");
    for key in keys {
        let token = if key == "vars" {
            "[[vars]]".to_string()
        } else {
            key.clone()
        };
        assert!(
            reference.contains(&format!("| `{token}` |")),
            "docs/reference/tasks.md does not document the `{key}` header key"
        );
    }
    assert!(
        reference.contains("Unknown header keys are silently ignored"),
        "docs/reference/tasks.md must state that unknown header keys are ignored"
    );
    assert!(
        !reference.contains("unknown or invalid key makes"),
        "docs/reference/tasks.md still claims an unknown key fails the parse"
    );
}

/// The retired PTY-era vocabulary that must not describe the current runtime.
const RETIRED_TERMS: [&str; 13] = [
    "run_args",
    "headless_args",
    "favetto-owned pty",
    "embedded agent",
    "embedded-agent",
    "real tui",
    "keystroke-driven",
    "pty quiet",
    "agent pty",
    "screen-detected",
    "terminal-frame",
    "interactive tui",
    "live embedded",
];

#[test]
fn current_manual_has_no_retired_pty_vocabulary() {
    // `docs/design/` holds historical snapshots and deliberately keeps them.
    let design = repo_root().join("docs/design");
    let mut pages: Vec<(PathBuf, String)> = docs_markdown()
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&design))
        .collect();
    for page in ["README.md", "AGENT.md", "config.example.toml"] {
        pages.push((repo_root().join(page), read(page)));
    }
    pages.extend(markdown_files(&repo_root().join("skills")));

    for (path, body) in pages {
        let lower = body.to_lowercase();
        for term in RETIRED_TERMS {
            assert!(
                !lower.contains(term),
                "{} still uses the retired PTY-era term `{term}`; describe the ACP runtime instead",
                path.display()
            );
        }
    }
}

#[test]
fn backticked_docs_paths_resolve() {
    let design = repo_root().join("docs/design");
    let mut pages: Vec<(PathBuf, String)> = docs_markdown()
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&design))
        .collect();
    for page in ["README.md", "AGENT.md"] {
        pages.push((repo_root().join(page), read(page)));
    }
    pages.extend(markdown_files(&repo_root().join("skills")));

    for (path, body) in pages {
        let mut rest = body.as_str();
        while let Some(offset) = rest.find("`docs/") {
            rest = &rest[offset + 1..];
            let end = rest
                .find('`')
                .unwrap_or_else(|| panic!("{} has an unclosed backticked path", path.display()));
            let reference = &rest[..end];
            if reference.ends_with(".md") && !reference.contains('*') {
                assert!(
                    repo_root().join(reference).is_file(),
                    "{} references `{reference}`, which does not exist",
                    path.display()
                );
            }
            rest = &rest[end..];
        }
    }
}

/// Top-level section names in the schema, e.g. `daemon` for `daemon.retention`.
fn schema_sections() -> BTreeSet<String> {
    let raw = read("docs/public/favetto-schema.json");
    let schema: serde_json::Value =
        serde_json::from_str(&raw).expect("favetto-schema.json must parse as JSON");
    schema
        .get("properties")
        .and_then(|value| value.as_object())
        .expect("schema must have top-level properties")
        .keys()
        .cloned()
        .collect()
}

/// Top-level section names in `config.example.toml`, including commented blocks.
fn config_example_sections() -> BTreeSet<String> {
    let mut sections = BTreeSet::new();
    for line in read("config.example.toml").lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("# [").or_else(|| line.strip_prefix('[')) else {
            continue;
        };
        // Array-of-tables (`[[...]]`) are rows, not config sections.
        if rest.starts_with('[') {
            continue;
        }
        let Some(end) = rest.find(']') else {
            continue;
        };
        if let Some(section) = rest[..end].split('.').next() {
            sections.insert(section.trim().to_string());
        }
    }
    sections
}

#[test]
fn config_example_covers_every_schema_section() {
    let schema = schema_sections();
    let example = config_example_sections();
    assert_eq!(
        schema, example,
        "config.example.toml and the generated schema must expose the same top-level sections"
    );

    let body = read("config.example.toml");
    for removed in ["detect_awaiting_input", "awaiting_input_quiet_ms"] {
        assert!(
            !body.contains(removed),
            "config.example.toml still documents the dead `{removed}` setting"
        );
    }
}
