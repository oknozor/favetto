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

/// Every Markdown file under `docs/`, excluding `node_modules` and build output.
fn docs_markdown() -> Vec<(PathBuf, String)> {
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
    walk(&repo_root().join("docs"), &mut out);
    out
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
        "agent", "agents", "auth", "daemon", "executor", "git", "repos", "tui",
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

/// Every Rust source that can read an environment variable.
fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Every `FAVETTO_*` name that appears in a Rust source line.
fn favetto_env_names() -> BTreeSet<String> {
    let mut sources = Vec::new();
    rust_sources(&repo_root().join("crates"), &mut sources);
    rust_sources(&repo_root().join("gpui/src"), &mut sources);

    let mut names = BTreeSet::new();
    for path in sources {
        let Ok(body) = fs::read_to_string(&path) else {
            continue;
        };
        for line in body.lines() {
            let mut rest = line;
            while let Some(offset) = rest.find("FAVETTO") {
                let tail = &rest[offset..];
                let end = tail
                    .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                    .unwrap_or(tail.len());
                let name = &tail[..end];
                if name.starts_with("FAVETTO_")
                    && name.len() > "FAVETTO_".len()
                    // `FAVETTO__SECTION__KEY` and friends are generic config
                    // overrides, not distinct variables.
                    && !name.contains("__")
                    && !name.starts_with("FAVETTO_TEST_")
                    && name != "FAVETTO_INTEROP_AGENT"
                {
                    names.insert(name.to_string());
                }
                rest = &tail[end..];
            }
        }
    }
    names
}

/// Field names declared in the parser's private `Header` struct.
fn task_header_fields() -> BTreeSet<String> {
    let source = read("crates/favetto-core/src/tasks.rs");
    let start = source
        .find("struct Header {")
        .expect("tasks.rs must declare `struct Header`");
    let end = source[start..]
        .find("\n}")
        .map(|offset| start + offset)
        .expect("the `Header` struct must have a closing brace");
    source[start..end]
        .lines()
        .filter_map(|line| {
            let (name, _) = line.trim().split_once(':')?;
            let name = name.trim();
            if name.starts_with('#') || name.is_empty() {
                return None;
            }
            Some(name.to_string())
        })
        .collect()
}

fn inline_code_spans(line: &str) -> Vec<&str> {
    let mut spans = Vec::new();
    let mut parts = line.split('`');
    let _before = parts.next();
    while let (Some(span), Some(_after)) = (parts.next(), parts.next()) {
        spans.push(span);
    }
    spans
}

/// Every Markdown file under `root`, recursively.
fn markdown_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// Markdown pages that make current-state claims: the manual, the top-level
/// guides, and the bundled skills. `docs/design/` pages marked as historical
/// snapshots are intentionally exempt (their vocabulary records the past).
fn current_docs_pages() -> Vec<(PathBuf, String)> {
    let mut pages: Vec<(PathBuf, String)> = docs_markdown()
        .into_iter()
        .filter(|(_, body)| !body.to_lowercase().contains("historical snapshot"))
        .collect();
    for page in ["AGENT.md", "README.md", "config.example.toml"] {
        pages.push((repo_root().join(page), read(page)));
    }
    for path in markdown_files(&repo_root().join("skills")) {
        if let Ok(body) = fs::read_to_string(&path) {
            pages.push((path, body));
        }
    }
    pages
}

#[test]
fn workspace_members_are_in_the_layout_docs() {
    let manifest: toml::Value =
        toml::from_str(&read("Cargo.toml")).expect("Cargo.toml must parse as TOML");
    let members = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("members"))
        .and_then(|members| members.as_array())
        .expect("Cargo.toml must list workspace members");

    let readme = read("README.md");
    let agent = read("AGENT.md");
    let architecture = read("docs/reference/architecture.md");

    for member in members {
        let member = member
            .as_str()
            .expect("workspace members must be path strings");
        let short = member.strip_prefix("crates/").unwrap_or(member);
        assert!(
            readme.contains(member) || readme.contains(short),
            "README.md workspace layout is missing `{member}`"
        );
        assert!(
            agent.contains(member),
            "AGENT.md workspace layout is missing `{member}`"
        );
        assert!(
            architecture.contains(short),
            "docs/reference/architecture.md layout is missing `{short}`"
        );
    }
    let client = "gpui";
    assert!(
        readme.contains(client) && agent.contains(client) && architecture.contains(client),
        "the workspace docs must mention the `{client}` client"
    );
}

#[test]
fn user_facing_env_vars_are_referenced() {
    let environment = read("docs/reference/environment.md");
    let names = favetto_env_names();
    assert!(!names.is_empty(), "expected to find FAVETTO_* variables");
    let missing: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| !environment.contains(name))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/reference/environment.md is missing user-facing variables: {missing:?}"
    );
}

#[test]
fn task_header_reference_matches_the_parser() {
    let expected: BTreeSet<String> = [
        "action",
        "agent",
        "cwd",
        "kind",
        "mcp",
        "model",
        "needs",
        "permission",
        "provider",
        "schedule",
        "sign",
        "spawn",
        "spawn_file",
        "spawn_new_root",
        "vars",
        "worktree",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let parsed = task_header_fields();
    assert_eq!(
        parsed, expected,
        "`Header` gained or lost a field; update this guard and the documented keys"
    );

    for page in [
        "docs/reference/tasks.md",
        "skills/favetto-task-authoring/references/task-format.md",
    ] {
        let body = read(page);
        for field in &parsed {
            let documented =
                body.contains(&format!("`{field}`")) || body.contains(&format!("[[{field}]]"));
            assert!(
                documented,
                "{page} does not document the `{field}` header key"
            );
        }
        let lower = body.to_lowercase();
        assert!(
            lower.contains("unknown") && lower.contains("ignored"),
            "{page} must state that unknown header keys are ignored"
        );
        assert!(
            !lower.contains("unknown or invalid key makes the whole file fail"),
            "{page} still claims unknown keys are rejected"
        );
    }
}

#[test]
fn current_docs_avoid_retired_pty_vocabulary() {
    let retired = [
        "run_args",
        "headless_args",
        "interactive_model_args",
        "favetto-owned pty",
        "pty session",
        "live pty",
        "raw pty",
        "keystroke-driven",
        "real tui",
        "forwards every key",
        "forward every key",
        "live terminal",
        "embedded terminal",
        "embedded-agent",
        "embedded agent",
        "embedded as a live pty",
        "embeds the agent",
    ];

    for (path, body) in current_docs_pages() {
        let lower = body.to_lowercase();
        for phrase in retired {
            assert!(
                !lower.contains(phrase),
                "{} contains retired PTY vocabulary `{phrase}`; update it or mark the page as a historical snapshot",
                path.display()
            );
        }
    }
}

#[test]
fn backticked_docs_paths_resolve() {
    let mut pages = current_docs_pages();
    for (path, body) in docs_markdown() {
        if !pages.iter().any(|(seen, _)| seen == &path) {
            pages.push((path, body));
        }
    }

    for (path, body) in pages {
        for line in body.lines() {
            if line.trim_start().starts_with("```") {
                continue;
            }
            for span in inline_code_spans(line) {
                let target = span.split('#').next().unwrap_or(span);
                if !target.starts_with("docs/") || !target.ends_with(".md") || target.contains('*')
                {
                    continue;
                }
                assert!(
                    repo_root().join(target).is_file(),
                    "{} references missing `{target}`",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn config_example_and_schema_cover_the_same_sections() {
    let raw = read("docs/public/favetto-schema.json");
    let schema: serde_json::Value =
        serde_json::from_str(&raw).expect("favetto-schema.json must parse as JSON");
    let schema_sections: BTreeSet<&str> = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .expect("schema must have top-level properties")
        .keys()
        .map(String::as_str)
        .collect();

    let example_text = read("config.example.toml");
    for section in &schema_sections {
        assert!(
            example_text.contains(&format!("[{section}]"))
                || example_text.contains(&format!("[{section}.")),
            "config.example.toml does not document the `{section}` section"
        );
    }

    let example: toml::Value =
        toml::from_str(&example_text).expect("config.example.toml must parse as TOML");
    let example_sections = example
        .as_table()
        .expect("config.example.toml must be a TOML table");
    for section in example_sections.keys() {
        assert!(
            schema_sections.contains(section.as_str()),
            "config.example.toml documents `{section}`, which is not in the config schema"
        );
    }
}
