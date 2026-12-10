//! Daemon-side context discovery for the composer's `@` and `/skills`
//! pickers.
//!
//! The checkout lives on the daemon (which may be remote from the GPUI client),
//! so both the repository file snapshot and skill discovery run here against a
//! session's frozen working directory. The client only receives the bounded
//! result and filters it in memory.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use favetto_core::rpc::{ContextFile, ContextListResult, ContextSkill, ContextSkillScope};

use ignore::WalkBuilder;

/// The largest file snapshot returned for one session. A monorepo cannot stall
/// the composer by making the daemon walk and transfer an unbounded tree.
pub const MAX_CONTEXT_FILES: usize = 20_000;

/// How many directory levels below a skill source are searched.
pub const MAX_SKILL_DEPTH: usize = 6;

/// Build the `context.list` result for one session checkout.
///
/// `home` is passed explicitly so the caller (and tests) control which global
/// skill sources are visible. Missing sources are skipped; unreadable ones add
/// a warning instead of failing the whole picker.
pub fn list(
    cwd: &Path,
    home: Option<&Path>,
    query: Option<&str>,
    limit: Option<u64>,
) -> ContextListResult {
    let limit = limit
        .unwrap_or(MAX_CONTEXT_FILES as u64)
        .min(MAX_CONTEXT_FILES as u64) as usize;
    let (mut files, mut warnings) = scan_files(cwd, limit);
    let (mut skills, skill_warnings) = discover_skills(cwd, home);
    warnings.extend(skill_warnings);

    if let Some(query) = query.map(str::trim).filter(|query| !query.is_empty()) {
        let folded = query.to_lowercase();
        files.retain(|file| file.path.to_lowercase().contains(&folded));
        skills.retain(|skill| {
            skill.id.to_lowercase().contains(&folded)
                || skill.name.to_lowercase().contains(&folded)
                || skill
                    .description
                    .as_deref()
                    .is_some_and(|description| description.to_lowercase().contains(&folded))
        });
    }

    ContextListResult {
        files,
        skills,
        warnings,
    }
}

/// Walk a checkout with the same ignore rules as `git ls-files` (nested
/// `.gitignore`, hidden paths, no symlink traversal) and return slash-separated
/// relative file paths.
pub fn scan_files(cwd: &Path, limit: usize) -> (Vec<ContextFile>, Vec<String>) {
    let mut warnings = Vec::new();
    if limit == 0 {
        return (Vec::new(), warnings);
    }
    if !cwd.is_dir() {
        warnings.push(format!(
            "context files: checkout '{}' is not readable",
            cwd.display()
        ));
        return (Vec::new(), warnings);
    }

    let mut builder = WalkBuilder::new(cwd);
    builder
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            name != "target" && name != "node_modules" && name != ".git"
        });

    let mut files = Vec::new();
    for result in builder.build() {
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => {
                warnings.push(format!("context files: {error}"));
                continue;
            }
        };
        if !entry
            .file_type()
            .is_some_and(|file_type| file_type.is_file())
            || entry.path_is_symlink()
        {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(cwd) else {
            continue;
        };
        let path = relative.to_string_lossy().replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        files.push(ContextFile { path });
        if files.len() >= limit {
            break;
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    (files, warnings)
}

/// One skill source root and the scope/display label it contributes.
struct SkillSource {
    root: std::path::PathBuf,
    display: String,
    scope: ContextSkillScope,
}

/// Discover skills from the documented project and global directories.
///
/// Sources are processed from lowest to highest precedence, so a project skill
/// supersedes a global one with the same id and `.opencode` supersedes the
/// repository's own `skills/` copy.
pub fn discover_skills(cwd: &Path, home: Option<&Path>) -> (Vec<ContextSkill>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut skills: BTreeMap<String, ContextSkill> = BTreeMap::new();

    let mut sources = Vec::new();
    match home {
        Some(home) => {
            for relative in [
                ".config/opencode/skills",
                ".claude/skills",
                ".agents/skills",
            ] {
                sources.push(SkillSource {
                    root: home.join(relative),
                    display: format!("~/{relative}"),
                    scope: ContextSkillScope::Global,
                });
            }
        }
        None => warnings
            .push("global skills: the daemon host's home directory is unavailable".to_string()),
    }
    for relative in [
        "skills",
        ".agents/skills",
        ".claude/skills",
        ".opencode/skills",
    ] {
        sources.push(SkillSource {
            root: cwd.join(relative),
            display: relative.to_string(),
            scope: ContextSkillScope::Project,
        });
    }

    for source in sources {
        if !source.root.exists() {
            continue;
        }
        if !source.root.is_dir() {
            warnings.push(format!(
                "skills: '{}' is not a directory",
                source.root.display()
            ));
            continue;
        }
        scan_skill_source(
            &source.root,
            source.scope,
            &source.display,
            &mut skills,
            &mut warnings,
        );
    }

    (skills.into_values().collect(), warnings)
}

/// Recursively scan one source. A directory containing `SKILL.md` is a skill
/// and is not searched further; root-level `*.md` files are standalone skills.
fn scan_skill_source(
    root: &Path,
    scope: ContextSkillScope,
    display: &str,
    skills: &mut BTreeMap<String, ContextSkill>,
    warnings: &mut Vec<String>,
) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((directory, depth)) = stack.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                warnings.push(format!(
                    "skills: could not read '{}': {error}",
                    directory.display()
                ));
                continue;
            }
        };
        let mut paths: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        paths.sort();

        for path in paths {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            let Ok(file_type) = path.symlink_metadata().map(|metadata| metadata.file_type()) else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth >= MAX_SKILL_DEPTH {
                    continue;
                }
                let skill_file = path.join("SKILL.md");
                if skill_file.is_file() {
                    insert_skill(&skill_file, name, scope, display, skills, warnings);
                } else {
                    stack.push((path, depth + 1));
                }
            } else if depth == 0
                && file_type.is_file()
                && path.extension().is_some_and(|extension| extension == "md")
            {
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                insert_skill(&path, stem, scope, display, skills, warnings);
            }
        }
    }
}

/// Read one skill file and insert it by its path-derived id.
fn insert_skill(
    path: &Path,
    id: &str,
    scope: ContextSkillScope,
    source: &str,
    skills: &mut BTreeMap<String, ContextSkill>,
    warnings: &mut Vec<String>,
) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            warnings.push(format!(
                "skills: could not read '{}': {error}",
                path.display()
            ));
            return;
        }
    };
    let (name, description) = parse_frontmatter(&text);
    let name = name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.to_string());
    let description = description.filter(|description| !description.trim().is_empty());
    skills.insert(
        id.to_string(),
        ContextSkill {
            id: id.to_string(),
            name,
            description,
            source: source.to_string(),
            scope,
        },
    );
}

/// Parse the optional `name`/`description` keys from a leading YAML
/// frontmatter block. Malformed or absent frontmatter simply yields `None`.
fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return (None, None);
    }
    let mut body = Vec::new();
    for line in lines {
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            break;
        }
        body.push(line);
    }

    let mut name = None;
    let mut description = None;
    let mut index = 0;
    while index < body.len() {
        let line = body[index];
        let Some((key, raw_value)) = line.split_once(':') else {
            index += 1;
            continue;
        };
        let key = key.trim();
        if key != "name" && key != "description" {
            index += 1;
            continue;
        }
        let raw_value = raw_value.trim();
        let value = if matches!(raw_value, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            let folded = raw_value.starts_with('>');
            let mut block = String::new();
            index += 1;
            while index < body.len()
                && (body[index].starts_with(' ') || body[index].starts_with('\t'))
            {
                let content = body[index].trim_start();
                if !block.is_empty() {
                    block.push(if folded { ' ' } else { '\n' });
                }
                block.push_str(content);
                index += 1;
            }
            block.trim().to_string()
        } else {
            unquote(raw_value)
        };
        if !value.is_empty() {
            if key == "name" {
                name = Some(value);
            } else {
                description = Some(value);
            }
        }
        index += 1;
    }
    (name, description)
}

/// Remove one matching pair of YAML quotes and resolve the common escapes.
fn unquote(raw: &str) -> String {
    let raw = raw.trim();
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        return serde_json::from_str::<String>(raw)
            .unwrap_or_else(|_| raw[1..raw.len() - 1].to_string());
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw[1..raw.len() - 1].replace("''", "'");
    }
    raw.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "favetto-context-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn file_scan_honours_gitignore_and_skips_heavy_directories() {
        let dir = temp_dir("files");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("target/debug")).unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]").unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(dir.join("src/generated.rs"), "ignored").unwrap();
        fs::write(dir.join("target/debug/app"), "binary").unwrap();
        fs::write(dir.join("node_modules/pkg/index.js"), "js").unwrap();
        fs::write(dir.join(".hidden/secret"), "secret").unwrap();
        fs::write(dir.join(".gitignore"), "src/generated.rs\n").unwrap();

        let (files, warnings) = scan_files(&dir, MAX_CONTEXT_FILES);
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, vec!["Cargo.toml", "src/main.rs"]);
        assert!(warnings.is_empty(), "{warnings:?}");

        let (limited, _) = scan_files(&dir, 1);
        assert_eq!(limited.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skills_load_from_nested_and_root_level_files_with_frontmatter() {
        let dir = temp_dir("skills-layout");
        let skills = dir.join("skills");
        fs::create_dir_all(skills.join("task-authoring")).unwrap();
        fs::create_dir_all(skills.join("nested/deeper")).unwrap();
        fs::write(
            skills.join("task-authoring/SKILL.md"),
            "---\nname: Task Authoring\ndescription: >\n  Write favetto\n  task files\n---\nbody",
        )
        .unwrap();
        fs::write(
            skills.join("review.md"),
            "---\nname: 'Code Review'\ndescription: \"Review a change\"\n---\nbody",
        )
        .unwrap();
        fs::write(skills.join("nested/deeper/SKILL.md"), "# no frontmatter").unwrap();
        fs::write(skills.join("nested/notes.md"), "not a skill").unwrap();

        let (skills, warnings) = discover_skills(&dir, None);
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("home directory")));
        let by_id: BTreeMap<_, _> = skills
            .iter()
            .map(|skill| (skill.id.as_str(), skill))
            .collect();
        assert_eq!(by_id["task-authoring"].name, "Task Authoring");
        assert_eq!(
            by_id["task-authoring"].description.as_deref(),
            Some("Write favetto task files")
        );
        assert_eq!(by_id["review"].name, "Code Review");
        assert_eq!(by_id["deeper"].name, "deeper");
        assert!(
            !by_id.contains_key("notes"),
            "only root-level md files are skills"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_depth_is_bounded_and_hidden_or_node_modules_dirs_are_skipped() {
        let dir = temp_dir("skills-depth");
        let skills = dir.join("skills");
        fs::create_dir_all(skills.join("one/two/three/four/five/six/seven")).unwrap();
        fs::create_dir_all(skills.join(".hidden")).unwrap();
        fs::create_dir_all(skills.join("node_modules/pkg")).unwrap();
        fs::write(
            skills.join("one/two/three/four/five/SKILL.md"),
            "---\nname: five\n---",
        )
        .unwrap();
        fs::write(
            skills.join("one/two/three/four/five/six/seven/SKILL.md"),
            "---\nname: seven\n---",
        )
        .unwrap();
        fs::write(skills.join(".hidden/SKILL.md"), "---\nname: hidden\n---").unwrap();
        fs::write(
            skills.join("node_modules/pkg/SKILL.md"),
            "---\nname: pkg\n---",
        )
        .unwrap();

        let (skills, _) = discover_skills(&dir, None);
        let ids: Vec<&str> = skills.iter().map(|skill| skill.id.as_str()).collect();
        assert!(ids.contains(&"five"), "{ids:?}");
        assert!(!ids.contains(&"seven"), "depth limit must stop at six");
        assert!(!ids.contains(&"hidden"));
        assert!(!ids.contains(&"pkg"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_skills_override_global_ones_with_the_same_id() {
        let dir = temp_dir("skills-precedence");
        let home = dir.join("home");
        let cwd = dir.join("repo");
        fs::create_dir_all(home.join(".claude/skills/review")).unwrap();
        fs::create_dir_all(cwd.join("skills/review")).unwrap();
        fs::write(
            home.join(".claude/skills/review/SKILL.md"),
            "---\nname: Global Review\n---",
        )
        .unwrap();
        fs::write(
            cwd.join("skills/review/SKILL.md"),
            "---\nname: Project Review\n---",
        )
        .unwrap();

        let (skills, _) = discover_skills(&cwd, Some(&home));
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].id, "review");
        assert_eq!(skills[0].name, "Project Review");
        assert_eq!(skills[0].scope, ContextSkillScope::Project);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_returns_a_sorted_bounded_snapshot_and_filters_the_query() {
        let dir = temp_dir("list");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("README.md"), "readme").unwrap();
        fs::write(dir.join("src/lib.rs"), "lib").unwrap();
        fs::create_dir_all(dir.join("skills/one")).unwrap();
        fs::write(
            dir.join("skills/one/SKILL.md"),
            "---\nname: One\ndescription: first skill\n---",
        )
        .unwrap();

        let all = list(&dir, None, None, None);
        assert_eq!(
            all.files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            vec!["README.md", "skills/one/SKILL.md", "src/lib.rs"]
        );
        assert_eq!(all.skills[0].id, "one");

        let filtered = list(&dir, None, Some("lib"), Some(10));
        assert_eq!(filtered.files.len(), 1);
        assert_eq!(filtered.files[0].path, "src/lib.rs");

        let _ = fs::remove_dir_all(&dir);
    }
}
